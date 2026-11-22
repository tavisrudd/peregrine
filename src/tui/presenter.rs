//! The terminal presenter: the only code that writes to the terminal. It
//! stages a drawn canvas in an `pere_render::FrameComposer`, diffs its cells
//! against what the terminal last showed, and encodes the changed cells
//! inside a synchronized update. Canvas cells hold no control characters or
//! escape sequences: the canvas decodes styled text when it is written.

use super::{
    ScreenSize,
    async_open::{WorkerJob, WorkerPermit},
    canvas::{self, Canvas, Style},
    external,
};
use crossterm::{
    cursor::Hide,
    event::Event,
    queue,
    terminal::{self, Clear, ClearType},
};
use pere_render::{FrameComposer, StyledCell};
#[cfg(target_os = "linux")]
use std::os::fd::AsRawFd;
use std::{
    cell::RefCell,
    fs::File,
    io::{self, BufWriter, Write},
    os::fd::AsFd,
    process::Command,
    rc::Rc,
    time::{Duration, Instant},
};

mod row_compare {
    use super::StyledCell;
    use std::ops::Range;

    type Trim = unsafe fn(&[StyledCell], &[StyledCell]) -> Option<Range<usize>>;

    #[derive(Clone, Copy)]
    pub(super) struct RowComparator {
        trim: Trim,
        #[cfg(test)]
        name: &'static str,
    }

    impl Default for RowComparator {
        fn default() -> Self {
            Self::detect()
        }
    }

    impl RowComparator {
        pub(super) fn detect() -> Self {
            #[cfg(target_arch = "x86_64")]
            if std::is_x86_feature_detected!("avx512f") {
                return Self {
                    trim: avx512,
                    #[cfg(test)]
                    name: "avx512",
                };
            }
            Self::portable()
        }

        fn portable() -> Self {
            Self {
                trim: portable,
                #[cfg(test)]
                name: "portable",
            }
        }

        pub(super) fn changed(
            self,
            front: &[StyledCell],
            back: &[StyledCell],
        ) -> Option<Range<usize>> {
            // This is also the bounds check for the vector backend's loads.
            assert_eq!(
                front.len(),
                back.len(),
                "row comparison needs matching lengths"
            );
            // SAFETY: detect selects AVX-512 only on a supporting CPU; the
            // alternative has no CPU requirements. The slices have equal length.
            unsafe { (self.trim)(front, back) }
        }
    }

    /// Exact portable blocks; only the two boundary blocks inspect individual
    /// cells. A separate whole-row equality pass would repeat the prefix work.
    fn portable(front: &[StyledCell], back: &[StyledCell]) -> Option<Range<usize>> {
        let mut prefix = 0;
        while prefix < front.len() {
            let end = (prefix + 4).min(front.len());
            if front[prefix..end] != back[prefix..end] {
                break;
            }
            prefix = end;
        }
        if prefix == front.len() {
            return None;
        }
        let first = prefix
            + front[prefix..(prefix + 4).min(front.len())]
                .iter()
                .zip(&back[prefix..(prefix + 4).min(back.len())])
                .position(|(a, b)| a != b)
                .expect("the prefix block differs");
        let mut end = front.len();
        loop {
            let start = end.saturating_sub(4).max(first);
            if front[start..end] != back[start..end] {
                let last = front[start..end]
                    .iter()
                    .zip(&back[start..end])
                    .rposition(|(a, b)| a != b)
                    .expect("the suffix block differs");
                return Some(first..start + last + 1);
            }
            end = start;
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[inline]
    #[target_feature(enable = "avx512f")]
    fn mismatch(front: &[StyledCell; 4], back: &[StyledCell; 4]) -> u16 {
        use std::arch::x86_64::{_mm512_cmpeq_epi32_mask, _mm512_maskz_loadu_epi32};
        // SAFETY: each array has four initialized cells. The unaligned loads
        // read exactly sixteen 32-bit lanes; layout assertions exclude padding.
        let (a, b) = unsafe {
            (
                _mm512_maskz_loadu_epi32(u16::MAX, front.as_ptr().cast()),
                _mm512_maskz_loadu_epi32(u16::MAX, back.as_ptr().cast()),
            )
        };
        !_mm512_cmpeq_epi32_mask(a, b)
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx512f")]
    fn avx512(front: &[StyledCell], back: &[StyledCell]) -> Option<Range<usize>> {
        let (front_blocks, front_tail) = front.as_chunks::<4>();
        let (back_blocks, back_tail) = back.as_chunks::<4>();
        let mut first = None;
        for (index, (a, b)) in front_blocks.iter().zip(back_blocks).enumerate() {
            let mask = mismatch(a, b);
            if mask != 0 {
                first = Some(index * 4 + mask.trailing_zeros() as usize / 4);
                break;
            }
        }
        let first = match first {
            Some(first) => first,
            None => {
                front_tail.iter().zip(back_tail).position(|(a, b)| a != b)? + front_blocks.len() * 4
            }
        };
        let (front_tail, front_blocks) = front[first..].as_rchunks::<4>();
        let (back_tail, back_blocks) = back[first..].as_rchunks::<4>();
        for (index, (a, b)) in front_blocks.iter().zip(back_blocks).rev().enumerate() {
            let mask = mismatch(a, b);
            if mask != 0 {
                let start = front.len() - (index + 1) * 4;
                return Some(first..start + (15 - mask.leading_zeros() as usize) / 4 + 1);
            }
        }
        let last = front_tail
            .iter()
            .zip(back_tail)
            .rposition(|(a, b)| a != b)
            .expect("the suffix contains the first changed cell");
        Some(first..first + last + 1)
    }

    #[cfg(test)]
    mod tests;
}

pub(super) fn pointer_shape_sequence(hand: bool, tmux: bool) -> &'static str {
    match (hand, tmux) {
        (true, true) => "\x1bPtmux;\x1b\x1b]22;pointer\x1b\x1b\\\x1b\\",
        (false, true) => "\x1bPtmux;\x1b\x1b]22;\x1b\x1b\\\x1b\\",
        (true, false) => "\x1b]22;pointer\x1b\\",
        (false, false) => "\x1b]22;\x1b\\",
    }
}

/// The largest OSC 52 payload, base64 encoded, the presenter sends. Some
/// terminals and multiplexers drop longer sequences silently (tmux's limit
/// is about 1 MiB, older xterm's 100 KB), so stay well below them.
pub(super) const CLIPBOARD_LIMIT: usize = 64 * 1024;

/// `text` as standard base64 with padding, for OSC 52.
pub(crate) fn base64(text: &[u8]) -> Vec<u8> {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = Vec::with_capacity(text.len().div_ceil(3) * 4);
    for chunk in text.chunks(3) {
        let bytes = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let group = u32::from(bytes[0]) << 16 | u32::from(bytes[1]) << 8 | u32::from(bytes[2]);
        for index in 0..4 {
            if index <= chunk.len() {
                out.push(ALPHABET[(group >> (18 - 6 * index) & 0x3f) as usize]);
            } else {
                out.push(b'=');
            }
        }
    }
    out
}

/// The OSC 52 sequence that sets the system clipboard to `text`:
/// `ESC ] 52 ; c ; BASE64 BEL`, or `None` when the encoded text is longer
/// than [`CLIPBOARD_LIMIT`]. Inside tmux the sequence goes to tmux itself,
/// which sets its paste buffer and the outer terminal's clipboard when its
/// `set-clipboard` option is `on`.
pub(super) fn clipboard_sequence(text: &str) -> Option<Vec<u8>> {
    let encoded = base64(text.as_bytes());
    if encoded.len() > CLIPBOARD_LIMIT {
        return None;
    }
    let mut sequence = Vec::with_capacity(encoded.len() + 8);
    sequence.extend_from_slice(b"\x1b]52;c;");
    sequence.extend_from_slice(&encoded);
    sequence.push(b'\x07');
    Some(sequence)
}

/// The session's UI destination. Picker results retain standard output while
/// all terminal traffic uses the separately opened controlling terminal.
enum Transport {
    Stdout(io::Stdout),
    Tty(Rc<RefCell<BufWriter<File>>>),
    #[cfg(test)]
    Memory(Rc<RefCell<super::tests::support::TestOutput>>),
}

pub(super) struct UiOutput {
    pub(super) tmux: bool,
    transport: Transport,
    presentation: Rc<RefCell<super::terminal_region::Presentation>>,
    output_position: Option<Rc<RefCell<OutputPosition>>>,
    // PTY writability can change asynchronously between test observations.
    #[cfg(test)]
    decoration_ready_override: Option<bool>,
}

struct OutputPosition {
    epoch: Rc<str>,
    written: u64,
    flushed: Option<u64>,
}
impl Default for OutputPosition {
    fn default() -> Self {
        Self {
            epoch: crate::frontend::discriminator("o").into(),
            written: 0,
            flushed: None,
        }
    }
}

impl UiOutput {
    fn terminal_snapshot(&self) -> io::Result<crate::worker::TerminalSnapshot> {
        match &self.transport {
            #[cfg(test)]
            Transport::Memory(_) => Err(io::Error::other("memory transport has no terminal")),
            Transport::Stdout(stdout) => crate::worker::TerminalSnapshot::capture(stdout.as_fd()),
            Transport::Tty(tty) => {
                crate::worker::TerminalSnapshot::capture(tty.borrow().get_ref().as_fd())
            }
        }
    }
    #[cfg(test)]
    pub(super) fn memory(output: Rc<RefCell<super::tests::support::TestOutput>>) -> Self {
        output.borrow_mut().capture_frames = true;
        Self {
            tmux: false,
            transport: Transport::Memory(output),
            presentation: Rc::default(),
            output_position: Some(Rc::default()),
            decoration_ready_override: Some(true),
        }
    }
    #[cfg(test)]
    pub(super) fn is_memory(&self) -> bool {
        matches!(self.transport, Transport::Memory(_))
    }

    pub(super) fn stdout() -> Self {
        Self {
            tmux: false,
            transport: Transport::Stdout(io::stdout()),
            presentation: Rc::default(),
            output_position: crate::frontend::active().map(|_| Rc::default()),
            #[cfg(test)]
            decoration_ready_override: None,
        }
    }

    /// Bind input before starting the hangup watcher or crossterm reader.
    pub(super) fn controlling_terminal() -> io::Result<Self> {
        let tty = File::options()
            .read(true)
            .write(true)
            .open("/dev/tty")
            .map_err(|error| {
                io::Error::new(
                    error.kind(),
                    format!("picker needs a controlling terminal: {error}"),
                )
            })?;
        super::key_input::use_terminal_input(&tty)?;
        Ok(Self::from_tty(tty))
    }

    fn from_tty(tty: File) -> Self {
        Self {
            tmux: false,
            transport: Transport::Tty(Rc::new(RefCell::new(BufWriter::new(tty)))),
            presentation: Rc::default(),
            output_position: if cfg!(test) || crate::frontend::active().is_some() {
                Some(Rc::default())
            } else {
                None
            },
            #[cfg(test)]
            decoration_ready_override: None,
        }
    }

    fn clone_transport(&self) -> Self {
        let transport = match &self.transport {
            #[cfg(test)]
            Transport::Memory(output) => Transport::Memory(Rc::clone(output)),
            Transport::Stdout(_) => Transport::Stdout(io::stdout()),
            Transport::Tty(tty) => Transport::Tty(Rc::clone(tty)),
        };
        Self {
            tmux: self.tmux,
            transport,
            presentation: Rc::clone(&self.presentation),
            output_position: self.output_position.clone(),
            #[cfg(test)]
            decoration_ready_override: self.decoration_ready_override,
        }
    }

    pub(super) fn with_presentation<T>(
        &mut self,
        body: impl FnOnce(&mut Self, &mut super::terminal_region::Presentation) -> io::Result<T>,
    ) -> io::Result<T> {
        let presentation = Rc::clone(&self.presentation);
        let mut policy = presentation.borrow_mut();
        body(self, &mut policy)
    }

    pub(super) fn request_height(&mut self, height: Option<super::terminal_region::Height>) {
        self.presentation.borrow_mut().requested = height;
        if height.is_some() {
            super::key_input::invalidate_terminal_region();
        }
    }

    pub(super) fn origin(&self) -> usize {
        self.presentation.borrow().origin()
    }

    pub(super) fn inline(&self) -> bool {
        self.presentation.borrow().inline.is_some()
    }

    pub(super) fn region_changed(&self) -> bool {
        self.presentation.borrow().changed
    }

    pub(super) fn output_witness(&self) -> Option<(Rc<str>, u64)> {
        let position = self.output_position.as_ref()?.borrow();
        position
            .flushed
            .map(|through| (position.epoch.clone(), through))
    }

    /// Diagnostics may wait; ordinary frame publication keeps its I/O policy.
    fn decoration_ready(&self) -> bool {
        #[cfg(test)]
        if let Some(ready) = self.decoration_ready_override {
            return ready;
        }
        #[cfg(all(target_os = "wasi", target_vendor = "wasmer"))]
        {
            true
        }
        #[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
        {
            fn ready(fd: std::os::fd::BorrowedFd<'_>) -> bool {
                #[cfg(target_os = "linux")]
                {
                    let mut queued = 0i32;
                    // SAFETY: fd remains borrowed and queued is writable storage.
                    if unsafe { libc::ioctl(fd.as_raw_fd(), libc::TIOCOUTQ, &mut queued) } == 0
                        && queued > 0
                    {
                        return false;
                    }
                }
                let mut descriptor = [crate::platform::poll::Slot::new(Some(fd), libc::POLLOUT)];
                crate::platform::poll::poll(&mut descriptor, 0).is_ok_and(|n| n > 0)
                    && descriptor[0].revents & libc::POLLOUT != 0
            }
            match &self.transport {
                #[cfg(test)]
                Transport::Memory(_) => true,
                Transport::Stdout(stdout) => ready(stdout.as_fd()),
                Transport::Tty(tty) => ready(tty.borrow().get_ref().as_fd()),
            }
        }
    }

    pub(super) fn mark_presented(&mut self, cursor: Option<(usize, usize)>) {
        let mut presentation = self.presentation.borrow_mut();
        presentation.changed = false;
        presentation.cursor_row = cursor.map(|(_, row)| row.saturating_add(presentation.origin()));
    }

    pub(super) fn size(&mut self) -> io::Result<(u16, u16)> {
        let physical = self.physical_size()?;
        let changed =
            self.with_presentation(|output, presentation| presentation.resize(output, physical))?;
        if changed {
            super::key_input::invalidate_terminal_region();
        }
        Ok(self.presentation.borrow().frame_size(physical))
    }

    #[cfg(all(target_os = "wasi", target_vendor = "wasmer"))]
    fn physical_size(&self) -> io::Result<(u16, u16)> {
        // The browser runtime owns the process terminal; WASIX has no winsize
        // ioctl on a separately opened host controlling-terminal descriptor.
        terminal::size()
    }

    #[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
    fn physical_size(&self) -> io::Result<(u16, u16)> {
        #[cfg(test)]
        if let Transport::Memory(output) = &self.transport {
            return Ok(output.borrow().size);
        }
        let Transport::Tty(tty) = &self.transport else {
            return terminal::size();
        };
        let tty = tty.borrow();
        let size = rustix::termios::tcgetwinsize(tty.get_ref())?;
        if size.ws_col == 0 || size.ws_row == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "terminal has no size",
            ));
        }
        Ok((size.ws_col, size.ws_row))
    }
}

impl Write for UiOutput {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let result = match &mut self.transport {
            #[cfg(test)]
            Transport::Memory(output) => output.borrow_mut().write(bytes),
            Transport::Stdout(output) => output.write(bytes),
            Transport::Tty(output) => output.borrow_mut().write(bytes),
        };
        let Some(position) = self.output_position.as_ref() else {
            return result;
        };
        let mut position = position.borrow_mut();
        match result {
            Ok(n) => {
                position.written = position
                    .written
                    .checked_add(n as u64)
                    .ok_or_else(|| io::Error::other("terminal output position overflow"))?;
                Ok(n)
            }
            Err(error) => {
                position.flushed = None;
                Err(error)
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        let result = match &mut self.transport {
            #[cfg(test)]
            Transport::Memory(output) => output.borrow_mut().flush(),
            Transport::Stdout(output) => output.flush(),
            Transport::Tty(output) => output.borrow_mut().flush(),
        };
        let Some(position) = self.output_position.as_ref() else {
            return result;
        };
        let mut position = position.borrow_mut();
        position.flushed = result.as_ref().ok().map(|_| position.written);
        result
    }
}

/// Terminal facts used by the complete-frame transaction. The transport keeps
/// inline-region ownership; tests can inject output failures at the same seam.
pub(super) trait FrameOutput: Write {
    fn origin(&self) -> usize;
    fn inline(&self) -> bool;
    fn region_changed(&self) -> bool;
    fn mark_presented(&mut self, cursor: Option<(usize, usize)>);
    fn output_witness(&self) -> Option<(Rc<str>, u64)> {
        None
    }
    #[cfg(test)]
    fn capture_frame(&mut self, _canvas: &Canvas) {}
}

impl FrameOutput for UiOutput {
    fn output_witness(&self) -> Option<(Rc<str>, u64)> {
        UiOutput::output_witness(self)
    }
    fn origin(&self) -> usize {
        UiOutput::origin(self)
    }
    fn inline(&self) -> bool {
        UiOutput::inline(self)
    }
    fn region_changed(&self) -> bool {
        UiOutput::region_changed(self)
    }
    fn mark_presented(&mut self, cursor: Option<(usize, usize)>) {
        UiOutput::mark_presented(self, cursor);
    }
    #[cfg(test)]
    fn capture_frame(&mut self, canvas: &Canvas) {
        if let Transport::Memory(output) = &self.transport {
            output.borrow_mut().capture_frame(canvas);
        }
    }
}

pub(super) struct TerminalGuard {
    output: UiOutput,
    snapshot: Option<crate::worker::TerminalSnapshot>,
    active: bool,
}

impl TerminalGuard {
    pub(super) fn new(output: &UiOutput) -> io::Result<Self> {
        Ok(Self {
            output: output.clone_transport(),
            snapshot: Some(output.terminal_snapshot()?),
            active: true,
        })
    }

    /// Complete cleanup before admitting picker output. Drop still covers
    /// unwinding, while this path preserves any restoration/write failure.
    pub(super) fn finish(mut self) -> io::Result<()> {
        crate::worker::kill_child_groups();
        self.active = false;
        // Reclaim before any cleanup escape writes. A failed foreground
        // restoration cannot authorize output to a different terminal owner.
        if let Some(snapshot) = self.snapshot.take() {
            snapshot.restore()?;
        }
        external::leave_terminal(&mut self.output)
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        if self.active {
            crate::worker::kill_child_groups();
            if let Some(snapshot) = self.snapshot.take()
                && snapshot.restore().is_err()
            {
                return;
            }
            let _ = external::leave_terminal(&mut self.output);
        }
    }
}

/// Startup-resolved terminal behavior, shared with the presenter.
#[derive(Clone, Copy, Default)]
pub(super) struct TerminalCapabilities {
    pub(super) tmux: bool,
    pub(super) scroll_regions: bool,
    pub(super) focus_preservation: crate::platform::FocusPreservation,
}

#[derive(Default)]
pub(super) struct ScreenPresenter {
    /// Presentation-only diagnostic storage, absent while disabled.
    damage: Option<Box<DamageOverlay>>,
    composer: Option<FrameComposer>,
    comparison: row_compare::RowComparator,
    /// Whether each row the terminal shows holds a cluster.
    front_clusters: Vec<bool>,
    id_generation: u64,
    presentation_serial: u64,
    accepted_serial: Option<u64>,
    initialized: bool,
    /// The pointer shape the terminal shows.
    pointer_hand: bool,
    /// The pointer shape the next frame should leave the terminal showing.
    pointer_wanted: bool,
    /// Whether the viewer runs inside tmux, resolved once at construction;
    /// it selects the passthrough form of the pointer sequence.
    tmux: bool,
    scroll_regions: bool,
    focus_preservation: crate::platform::FocusPreservation,
    /// A failed frame may leave the terminal parser or scroll margins unknown.
    recovery_needed: bool,
    #[cfg(test)]
    last_terminal_scroll: bool,
    cursor: Option<(usize, usize)>,
    cursor_known: bool,
    /// One complete encoded update, reused across frames.
    bytes: Vec<u8>,
    /// Rows and bytes the last `present` wrote, for frame reports.
    written: Written,
    /// Physical terminal row of local canvas row zero; windows stay local.
    origin: usize,
    inline: bool,
}

/// What one `present` wrote to the terminal.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Written {
    pub(super) rows: usize,
    pub(super) bytes: usize,
}

/// Callbacks describe actual transport boundaries; the no-op presenter path
/// performs no timing work or clock reads for these observations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PresentationEvent {
    Encoded,
    Flushed { changed: bool },
}

type AnimationDeadline = (Instant, &'static str, crate::event_trace::EventClass);

/// One mode selection per pass, with independently timed deadline queries.
pub(super) struct DamagePass {
    pulse: fn(&ScreenPresenter, &mut Option<AnimationDeadline>),
    input: fn(&ScreenPresenter, &mut Option<Instant>),
}

impl DamagePass {
    const OFF: Self = Self::new::<false>();
    const ON: Self = Self::new::<true>();

    const fn new<const ENABLED: bool>() -> Self {
        Self {
            pulse: merge_damage_deadline::<ENABLED, AnimationDeadline>,
            input: merge_damage_deadline::<ENABLED, Instant>,
        }
    }

    #[inline]
    pub(super) fn merge_pulse(
        &self,
        presenter: &ScreenPresenter,
        ordinary: &mut Option<AnimationDeadline>,
    ) {
        (self.pulse)(presenter, ordinary);
    }

    #[inline]
    pub(super) fn merge_input(&self, presenter: &ScreenPresenter, ordinary: &mut Option<Instant>) {
        (self.input)(presenter, ordinary);
    }
}

trait DamageDeadline: Copy {
    fn time(self) -> Instant;
    fn restore(at: Instant) -> Self;
}

impl DamageDeadline for Instant {
    fn time(self) -> Instant {
        self
    }
    fn restore(at: Instant) -> Self {
        at
    }
}

impl DamageDeadline for AnimationDeadline {
    fn time(self) -> Instant {
        self.0
    }
    fn restore(at: Instant) -> Self {
        (
            at,
            "damage-overlay",
            crate::event_trace::EventClass::Animation,
        )
    }
}

fn merge_damage_deadline<const ENABLED: bool, T: DamageDeadline>(
    presenter: &ScreenPresenter,
    ordinary: &mut Option<T>,
) {
    if ENABLED
        && let Some(due) = presenter.damage_deadline()
        && ordinary.is_none_or(|old| due < old.time())
    {
        *ordinary = Some(T::restore(due));
    }
}

impl ScreenPresenter {
    pub(super) fn cycle_damage(&mut self) -> &'static str {
        match self.damage.as_deref_mut() {
            None => {
                self.damage = Some(Box::new(DamageOverlay::new()));
                "Damage overlay: differ"
            }
            Some(overlay) if overlay.mode == DamageMode::Off => {
                // Another command can arrive before the restoring frame.
                overlay.mode = DamageMode::Differ;
                "Damage overlay: differ"
            }
            Some(overlay) if overlay.mode == DamageMode::Differ => {
                overlay.mode = DamageMode::Compositor;
                "Damage overlay: compositor"
            }
            Some(overlay) => {
                overlay.mode = DamageMode::Off;
                overlay.due = None;
                if overlay.cells.iter().all(Option::is_none) {
                    self.damage = None;
                }
                "Damage overlay: off"
            }
        }
    }

    #[inline]
    pub(super) fn damage_enabled(&self) -> bool {
        self.damage.is_some()
    }

    #[inline]
    pub(super) fn damage_pass(
        &mut self,
        output: &mut UiOutput,
        now: Instant,
        screen: ScreenSize,
    ) -> io::Result<&'static DamagePass> {
        if self.damage_enabled() {
            self.prepare_damage_output(output);
            self.tick_damage_on_screen(output, now, screen)?;
            Ok(&DamagePass::ON)
        } else {
            Ok(&DamagePass::OFF)
        }
    }

    pub(super) fn prepare_damage_output(&mut self, output: &UiOutput) {
        if let Some(overlay) = self.damage.as_deref_mut() {
            overlay.output_ready = output.decoration_ready();
        }
    }

    pub(super) fn damage_deadline(&self) -> Option<Instant> {
        self.damage.as_deref().and_then(|overlay| overlay.due)
    }

    /// A pending resize must be admitted before replaying the accepted image.
    /// Query the terminal only for a due decoration, never on the off path.
    pub(super) fn tick_damage_on_screen(
        &mut self,
        output: &mut UiOutput,
        now: Instant,
        screen: ScreenSize,
    ) -> io::Result<()> {
        if !self.damage_deadline().is_some_and(|due| now >= due) {
            return Ok(());
        }
        if output.size()? != (screen.width as u16, screen.height as u16) || output.region_changed()
        {
            // Retaining an overdue fade here would make its zero-duration
            // wait repeatedly continue before missed-resize recovery can run.
            self.invalidate();
            return Ok(());
        }
        if output.decoration_ready() {
            self.tick_damage(output, now)?;
        } else if let Some(overlay) = self.damage.as_deref_mut() {
            overlay.due = Some(now + DAMAGE_STEP);
        }
        Ok(())
    }

    /// Fade only terminal decorations: no composition, diff, commit, proof
    /// publication, or interaction damage is created by this idle tick.
    pub(super) fn tick_damage(&mut self, output: &mut impl Write, now: Instant) -> io::Result<()> {
        let Some(overlay) = self.damage.as_deref_mut() else {
            return Ok(());
        };
        if !overlay.due.is_some_and(|due| now >= due) {
            return Ok(());
        }
        self.bytes.clear();
        self.bytes.extend_from_slice(b"\x1b[?2026h\x1b[?7l");
        overlay.now = now;
        if !overlay.paint(self.origin, &mut self.bytes) {
            return Ok(());
        }
        restore_cursor(&mut self.bytes, self.cursor, self.origin);
        self.bytes.extend_from_slice(b"\x1b[0m\x1b[?7h\x1b[?2026l");
        let flush_started = Instant::now();
        let result = output.write_all(&self.bytes).and_then(|()| output.flush());
        overlay.last_flush_slow = flush_started.elapsed() > DAMAGE_SLOW_FLUSH;
        if let Err(error) = result {
            self.invalidate();
            return Err(error);
        }
        Ok(())
    }

    /// C760 can report terminal-shifted output here before recording the
    /// newly painted gap. Real paint wins where the two sources overlap.
    #[allow(dead_code)] // Admission hook for C760; no terminal shifting exists yet.
    pub(super) fn record_shifted_damage(&mut self, region: pere_render::Rect) {
        if let Some(overlay) = self.damage.as_deref_mut()
            && overlay.mode != DamageMode::Off
        {
            overlay.now = Instant::now();
            overlay.mark(region, DamageKind::Shift);
        }
    }
    /// A presenter with the startup-captured transport policy.
    pub(super) fn with_capabilities(capabilities: TerminalCapabilities) -> Self {
        Self {
            tmux: capabilities.tmux,
            scroll_regions: capabilities.scroll_regions,
            focus_preservation: capabilities.focus_preservation,
            ..Self::default()
        }
    }

    #[cfg(test)]
    pub(super) fn new(tmux: bool) -> Self {
        Self::with_capabilities(TerminalCapabilities {
            tmux,
            scroll_regions: tmux,
            ..TerminalCapabilities::default()
        })
    }

    #[cfg(test)]
    fn with_tmux(tmux: bool) -> Self {
        Self {
            tmux,
            ..Self::default()
        }
    }

    /// Authority of the last complete terminal image; failed writes invalidate it.
    pub(super) fn presented_serial(&self) -> Option<u64> {
        self.accepted_serial
    }
    #[cfg(test)]
    pub(super) fn last_terminal_scroll(&self) -> bool {
        self.last_terminal_scroll
    }

    /// Rows and bytes the last `present` wrote.
    pub(super) fn last_written(&self) -> Written {
        self.written
    }

    #[cfg(all(test, debug_assertions))]
    pub(super) fn debug_row_work(&self) -> (usize, usize, usize) {
        self.composer
            .as_ref()
            .expect("a frame was staged")
            .debug_row_work()
    }

    /// Whether the accepted image can supply cells of `canvas`'s next frame:
    /// a committed image of its size whose colour and cluster identities
    /// are still the canvas's.
    pub(super) fn keeps_image(&self, canvas: &Canvas) -> bool {
        self.composer.as_ref().is_some_and(|composer| {
            self.accepted_serial.is_some()
                && composer.presented()
                && composer.size() == (canvas.width(), canvas.height())
                && self.id_generation == canvas.generation()
        })
    }

    /// Carry accepted proofs for same-row retained bodies. Shifted body
    /// proofs and surface cells are staged during canvas planning.
    pub(super) fn keep_presented_body(&self, canvas: &mut Canvas) {
        if self.keeps_image(canvas) {
            canvas.keep_presented_body();
        }
    }

    /// The accepted terminal image with `canvas`'s accepted cell proofs, as
    /// tests compare it with a full repaint.
    #[cfg(test)]
    pub(super) fn presented_image(&self, canvas: &Canvas) -> super::canvas::FrameImage {
        let composer = self.composer.as_ref().expect("a frame was presented");
        let (width, height) = composer.size();
        let (cursor, cursor_point) = canvas.positions.accepted_cursor_point();
        assert_eq!(cursor, self.cursor, "accepted cursor");
        super::canvas::FrameImage {
            cells: (0..height)
                .flat_map(|row| composer.presented_row(row)[..width].iter().copied())
                .collect(),
            clusters: self.front_clusters.clone(),
            cursor,
            cursor_point,
            proofs: canvas.positions.proofs(true),
        }
    }

    pub(super) fn set_region(&mut self, origin: usize, inline: bool) {
        if self.origin != origin || self.inline != inline {
            self.origin = origin;
            self.inline = inline;
            self.invalidate();
        }
    }

    /// A focus event preserves authority only when the backend promises it
    /// and the accepted image still corresponds to this canvas.
    pub(super) fn focus_gained(&mut self, canvas: &Canvas) {
        if self.focus_preservation != crate::platform::FocusPreservation::Preserved
            || !self.keeps_image(canvas)
        {
            self.invalidate();
        }
    }

    pub(super) fn invalidate(&mut self) {
        self.accepted_serial = None;
        self.initialized = false;
        self.cursor_known = false;
        if let Some(overlay) = self.damage.as_deref_mut() {
            // The terminal no longer owns that image. Its next full real
            // publication restores all cells and supplies fresh damage.
            overlay.cells.fill(None);
            overlay.due = None;
        }
        if let Some(composer) = &mut self.composer {
            composer.terminal_state_unknown();
        }
    }

    /// Forget everything the terminal showed, after another program had it.
    fn forget_terminal(&mut self) {
        self.invalidate();
        self.pointer_hand = false;
    }

    /// Record the pointer shape the next frame leaves the terminal showing.
    /// The sequence is written inside that frame's synchronized update, and
    /// only when the shape differs from the one the terminal shows.
    pub(super) fn set_pointer_shape(&mut self, hand: bool) {
        self.pointer_wanted = hand;
    }

    #[cfg(test)]
    pub(in crate::tui) fn pointer_is_hand(&self) -> bool {
        self.pointer_hand
    }

    /// Put `text` on the system clipboard with OSC 52, between frames.
    /// `Ok(false)` when it is too long to send (see [`clipboard_sequence`]).
    /// The terminal does not answer, so success means only that the
    /// sequence was written.
    pub(super) fn set_clipboard(
        &mut self,
        output: &mut impl Write,
        text: &str,
    ) -> io::Result<bool> {
        let Some(sequence) = clipboard_sequence(text) else {
            return Ok(false);
        };
        output.write_all(&sequence)?;
        output.flush()?;
        Ok(true)
    }

    /// Write the cells of `canvas` that differ from what the terminal shows,
    /// inside one synchronized update. The terminal's image advances only
    /// when the whole write succeeds. The canvas retains its surface; only
    /// painted rows are staged and committed in the composer.
    #[cfg(test)]
    pub(super) fn present(
        &mut self,
        output: &mut impl Write,
        canvas: &mut Canvas,
    ) -> io::Result<()> {
        self.present_observed(output, canvas, |_| {})
    }

    pub(super) fn present_observed(
        &mut self,
        output: &mut impl Write,
        canvas: &mut Canvas,
        observe: impl FnMut(PresentationEvent),
    ) -> io::Result<()> {
        self.accepted_serial = None;
        canvas.positions.failed();
        let (width, height) = (canvas.width(), canvas.height());
        let composer = match &mut self.composer {
            Some(composer) if composer.size() == (width, height) => composer,
            slot => {
                self.front_clusters.clear();
                slot.insert(
                    FrameComposer::new(width, height, height.max(1))
                        .map_err(|_| io::Error::other("frame too large"))?,
                )
            }
        };
        if self.id_generation != canvas.generation() {
            self.id_generation = canvas.generation();
            composer.terminal_state_unknown();
        }
        composer.reserve_spans(canvas.damage_capacity());
        composer
            .stage_spans(canvas.surface(), canvas.damage())
            .map_err(|_| io::Error::other("canvas does not fit the frame"))?;
        self.written = Written::default();
        let scroll = if self.scroll_regions
            && !self.inline
            && self.damage.is_none()
            && !composer.requires_full_output()
        {
            canvas.terminal_scroll()
        } else {
            None
        };
        let controls = FrameControls {
            scroll,
            recovery: self.recovery_needed,
            comparison: self.comparison,
            clear: !self.initialized,
            origin: self.origin,
            inline: self.inline,
            cursor_changed: !self.cursor_known || self.cursor != canvas.cursor(),
            cursor_visible: !self.cursor_known || self.cursor.is_some(),
            pointer: (self.pointer_hand != self.pointer_wanted)
                .then(|| pointer_shape_sequence(self.pointer_wanted, self.tmux)),
            observe,
        };
        // The disabled instantiation has no decoration traversal or per-run
        // branch; the no-op observer is eliminated at compile time.
        let written = if let Some(overlay) = self.damage.as_deref_mut() {
            let result = write_decorated_frame(
                output,
                composer,
                canvas,
                &self.front_clusters,
                controls,
                (&mut self.bytes, &mut self.written),
                overlay,
            );
            if result.is_ok() && overlay.mode == DamageMode::Off {
                self.damage = None;
            }
            result
        } else {
            write_frame(
                output,
                composer,
                canvas,
                &self.front_clusters,
                controls,
                (&mut self.bytes, &mut self.written),
                &mut (),
            )
        };
        if written.is_err() {
            self.recovery_needed = true;
            canvas.positions.failed();
            composer.discard_pending();
            composer.terminal_state_unknown();
            self.cursor_known = false;
            // The live caller exits on error, so make the recovery attempt here.
            // It never grants source or composer authority to the failed frame.
            if composer
                .stage_spans(canvas.surface(), canvas.damage())
                .is_ok()
            {
                let recovery = FrameControls {
                    scroll: None,
                    recovery: true,
                    comparison: self.comparison,
                    clear: false,
                    origin: self.origin,
                    inline: self.inline,
                    cursor_changed: true,
                    cursor_visible: true,
                    pointer: None,
                    observe: |_| {},
                };
                let recovered = write_frame(
                    output,
                    composer,
                    canvas,
                    &self.front_clusters,
                    recovery,
                    (&mut self.bytes, &mut self.written),
                    &mut (),
                )
                .is_ok();
                composer.discard_pending();
                if recovered {
                    self.recovery_needed = false;
                }
            }
            return written;
        }
        self.recovery_needed = false;
        composer.commit();
        #[cfg(test)]
        {
            self.last_terminal_scroll = scroll.is_some();
        }
        self.pointer_hand = self.pointer_wanted;
        canvas
            .positions
            .record_cursor(canvas.cursor(), canvas.cursor_point());
        canvas.accept_surface();
        canvas.positions.completed();
        self.presentation_serial = self.presentation_serial.wrapping_add(1);
        self.accepted_serial = Some(self.presentation_serial);
        self.initialized = true;
        self.cursor = canvas.cursor();
        self.cursor_known = true;
        self.front_clusters.clear();
        self.front_clusters
            .extend((0..height).map(|row| canvas.has_cluster(row)));
        Ok(())
    }
}

/// Emit each changed row of `composer` from its first to its last changed
/// cell. A row holding a cluster, now or on the terminal, is written whole
/// from its first column: a terminal may give a cluster a different width,
/// and only a whole-row write keeps the rest of that row where it was.
/// Trailing default blanks at the row end become one erase in line.
struct FrameControls<F> {
    scroll: Option<(super::canvas::Rect, super::cell_map::BodyOverlap)>,
    recovery: bool,
    comparison: row_compare::RowComparator,
    clear: bool,
    origin: usize,
    inline: bool,
    cursor_changed: bool,
    cursor_visible: bool,
    /// A pointer-shape sequence to send with this frame.
    pointer: Option<&'static str>,
    observe: F,
}

// Diagnostic setup must not change normal publication's inlining budget.
#[cold]
#[inline(never)]
fn write_decorated_frame(
    output: &mut impl Write,
    composer: &FrameComposer,
    canvas: &Canvas,
    front_clusters: &[bool],
    controls: FrameControls<impl FnMut(PresentationEvent)>,
    buffers: (&mut Vec<u8>, &mut Written),
    overlay: &mut DamageOverlay,
) -> io::Result<()> {
    overlay.begin(canvas);
    overlay.full_repaint = composer.requires_full_output();
    overlay.staged_damage(canvas, composer.staged_damage());
    write_frame(
        output,
        composer,
        canvas,
        front_clusters,
        controls,
        buffers,
        overlay,
    )
}

fn write_frame(
    output: &mut impl Write,
    composer: &FrameComposer,
    canvas: &Canvas,
    front_clusters: &[bool],
    mut controls: FrameControls<impl FnMut(PresentationEvent)>,
    buffers: (&mut Vec<u8>, &mut Written),
    decoration: &mut impl FrameDecoration,
) -> io::Result<()> {
    let (bytes, written) = buffers;
    // Autowrap stays off while the frame is written: a glyph the terminal
    // draws wider than the canvas counts it (some emoji sequences) then
    // cannot push text onto the next row.
    bytes.clear();
    if controls.recovery {
        // Cancel any incomplete control string before restoring full margins.
        bytes.extend_from_slice(b"\x18\x1b\\\x1b[r\x1b[?6l");
    }
    bytes.extend_from_slice(b"\x1b[?2026h\x1b[?7l");
    if controls.clear {
        // Inline clearing moves the cursor too. Hide before its first CUP,
        // even when a terminal does not retain the synchronized update.
        queue!(bytes, Hide)?;
        if controls.inline {
            super::terminal_region::clear_rows(bytes, controls.origin, canvas.height())?;
        } else {
            queue!(bytes, Clear(ClearType::All))?;
        }
    }
    let width = canvas.width();
    let mut hide_before_paint = !controls.clear && controls.cursor_visible;
    if let Some((body, overlap)) = controls.scroll {
        if hide_before_paint {
            bytes.extend_from_slice(b"\x1b[?25l");
            hide_before_paint = false;
        }
        let start = bytes.len();
        bytes.extend_from_slice(b"\x1b[0m");
        bytes.extend_from_slice(b"\x1b[");
        canvas::push_decimal(bytes, (body.y + 1) as u32);
        bytes.push(b';');
        canvas::push_decimal(bytes, (body.y + body.height) as u32);
        bytes.push(b'r');
        push_move(bytes, body.y, 0);
        let distance = overlap.accepted.abs_diff(overlap.current);
        if distance == 1 {
            bytes.extend_from_slice(if overlap.accepted > overlap.current {
                b"\x1b[M"
            } else {
                b"\x1b[L"
            });
        } else {
            bytes.extend_from_slice(b"\x1b[");
            canvas::push_decimal(bytes, distance as u32);
            bytes.push(if overlap.accepted > overlap.current {
                b'M'
            } else {
                b'L'
            });
        }
        written.bytes += bytes.len() - start;
    }
    let baseline = |row: usize| match controls.scroll {
        Some((body, overlap)) if row >= body.y && row < body.y + body.height => {
            overlap.source_row(row)
        }
        _ => Some(row),
    };
    let mut last_row = None;
    let mut flush = |row: usize, from: usize, to: usize| {
        let whole = canvas.has_cluster(row)
            || baseline(row)
                .and_then(|row| front_clusters.get(row))
                .copied()
                .unwrap_or(false);
        if whole && last_row == Some(row) {
            return;
        }
        if last_row != Some(row) {
            written.rows += 1;
        }
        last_row = Some(row);
        // A slow transport may expose each row separately. Never let the real
        // cursor follow painting CUPs before its final point is restored.
        if hide_before_paint {
            bytes.extend_from_slice(b"\x1b[?25l");
            hide_before_paint = false;
        }
        let (from, to) = if whole { (0, width) } else { (from, to) };
        decoration.written(row, from, to);
        // Kept columns need not exist in the composer's scratch image.
        // A cluster-safe whole-row write reads the persistent canvas instead.
        let cells = if whole {
            &canvas.row(row)[from..to]
        } else {
            &composer.row(row)[from..to]
        };
        let kept = if to == width {
            cells.len()
                - cells
                    .iter()
                    .rev()
                    .take_while(|cell| is_default_blank(cell))
                    .count()
        } else {
            cells.len()
        };
        let start = bytes.len();
        push_move(bytes, row.saturating_add(controls.origin), from);
        let mut current = None;
        canvas.encode(&cells[..kept], &mut current, bytes);
        if kept < cells.len() {
            bytes.extend_from_slice(b"\x1b[0m\x1b[K");
        }
        written.bytes += bytes.len() - start;
    };
    let spans = canvas.damage();
    let mut span_index = 0;
    let mut pending: Option<(usize, usize, usize, Option<usize>)> = None;
    let trim = |a: &[StyledCell], b: &[StyledCell]| controls.comparison.changed(a, b);
    for run in
        composer.diff_with_baseline(&trim, controls.scroll.is_some().then_some(&baseline as _))
    {
        let end = run.x + run.cells.len();
        while spans
            .get(span_index)
            .is_some_and(|span| span.y < run.y || (span.y == run.y && span.x + span.width <= run.x))
        {
            span_index += 1;
        }
        let owner = spans
            .get(span_index)
            .filter(|span| span.y == run.y && span.x <= run.x && end <= span.x + span.width)
            .map(|_| span_index);
        match &mut pending {
            Some((row, _, to, previous))
                if *row == run.y && owner.is_some() && *previous == owner =>
            {
                *to = end
            }
            _ => {
                if let Some((row, from, to, _)) = pending.take() {
                    flush(row, from, to);
                }
                pending = Some((run.y, run.x, end, owner));
            }
        }
    }
    if let Some((row, from, to, _)) = pending {
        flush(row, from, to);
    }
    let decorated = decoration.encode(canvas, controls.origin, bytes);
    if controls.scroll.is_some() {
        bytes.extend_from_slice(b"\x1b[r");
        written.bytes += 3;
    }
    // Row encoding moves the terminal cursor too. Restore the frame's point
    // after all cells, inside the same synchronized update, even when point
    // itself did not move. An unchanged warm frame needs no cursor output.
    if controls.cursor_changed || written.rows != 0 || decorated || controls.scroll.is_some() {
        let start = bytes.len();
        restore_cursor(bytes, canvas.cursor(), controls.origin);
        // Diagnostic bytes, including their own cursor restoration, are
        // excluded from the real frame's write accounting.
        if controls.cursor_changed || written.rows != 0 || controls.scroll.is_some() {
            written.bytes += bytes.len() - start;
        }
    }
    if let Some(sequence) = controls.pointer {
        bytes.extend_from_slice(sequence.as_bytes());
    }
    bytes.extend_from_slice(b"\x1b[0m\x1b[?7h\x1b[?2026l");
    // Submit cursor hide, damage and cursor restoration together. Encoding
    // never leaves a hidden cursor waiting on another application write.
    (controls.observe)(PresentationEvent::Encoded);
    decoration.start_flush();
    output.write_all(bytes)?;
    output.flush()?;
    decoration.finish_flush();
    (controls.observe)(PresentationEvent::Flushed {
        changed: controls.clear
            || controls.cursor_changed
            || written.rows != 0
            || controls.scroll.is_some(),
    });
    Ok(())
}

const DAMAGE_FADE: Duration = Duration::from_millis(300);
const DAMAGE_STEP: Duration = Duration::from_millis(80);
const DAMAGE_BYTE_LIMIT: usize = 8192;
const DAMAGE_SLOW_FLUSH: Duration = Duration::from_millis(8);

#[derive(Clone, Copy, PartialEq, Eq)]
enum DamageMode {
    Off,
    Differ,
    Compositor,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DamageKind {
    Paint,
    Shift,
}

#[derive(Clone, Copy)]
struct Tint {
    started: Instant,
    kind: DamageKind,
    /// Last physical shade; MAX means ordinary output overwrote the tint.
    level: u8,
}

#[derive(Clone, Copy, Default)]
struct DamageCell {
    start: usize,
    glyph: usize,
    end: usize,
    rgb: Option<[u8; 3]>,
    indexed: Option<u8>,
    reversed: bool,
    width: usize,
}

struct DamageOverlay {
    mode: DamageMode,
    base: Vec<u8>,
    appearance: Vec<DamageCell>,
    clusters: Vec<bool>,
    cells: Vec<Option<Tint>>,
    size: (usize, usize),
    generation: u64,
    now: Instant,
    due: Option<Instant>,
    full_repaint: bool,
    written_cells: usize,
    output_ready: bool,
    last_flush_slow: bool,
    flush_started: Option<Instant>,
}

trait FrameDecoration {
    fn start_flush(&mut self) {}
    fn finish_flush(&mut self) {}
    fn written(&mut self, _row: usize, _from: usize, _to: usize) {}
    fn encode(&mut self, _canvas: &Canvas, _origin: usize, _bytes: &mut Vec<u8>) -> bool {
        false
    }
}
impl FrameDecoration for () {}

impl DamageOverlay {
    fn new() -> Self {
        Self {
            mode: DamageMode::Differ,
            base: Vec::new(),
            appearance: Vec::new(),
            clusters: Vec::new(),
            cells: Vec::new(),
            size: (0, 0),
            generation: 0,
            now: Instant::now(),
            due: None,
            full_repaint: false,
            written_cells: 0,
            output_ready: true,
            last_flush_slow: false,
            flush_started: None,
        }
    }

    fn begin(&mut self, canvas: &Canvas) {
        self.now = Instant::now();
        self.full_repaint = false;
        self.written_cells = 0;
        let size = (canvas.width(), canvas.height());
        if size != self.size || self.generation != canvas.generation() {
            self.size = size;
            self.generation = canvas.generation();
            self.cells.clear();
            if self.mode == DamageMode::Off {
                // A replacement image is written in full by the real encoder;
                // there is no old tint left for this disabled overlay to own.
                self.appearance.clear();
                self.clusters.clear();
                self.due = None;
                return;
            }
            self.cells.resize(size.0 * size.1, None);
            self.appearance
                .resize(size.0 * size.1, DamageCell::default());
            self.clusters.resize(size.1, false);
            self.base.clear();
            // Each style has bounded SGR channels/attributes and the canvas
            // caps a grapheme at 32 bytes. Reserve before the enabled loop.
            self.base.reserve(size.0 * size.1 * 160);
            self.due = None;
        }
    }

    fn staged_damage(&mut self, canvas: &Canvas, spans: &[pere_render::Rect]) {
        let area = self.size.0.saturating_mul(self.size.1);
        let staged = spans.iter().fold(0usize, |count, span| {
            count.saturating_add(span.width.saturating_mul(span.height))
        });
        self.full_repaint |= self.mode == DamageMode::Compositor && staged > area / 4;
        if self.mode != DamageMode::Compositor || self.full_repaint {
            return;
        }
        for span in spans {
            for y in span.y..span.y + span.height {
                let row = canvas.row(y);
                let mut from = span.x;
                let mut to = (span.x + span.width).min(self.size.0);
                if from >= to {
                    continue;
                }
                while from > 0 && row[from].is_wide_continuation() {
                    from -= 1;
                }
                while to < self.size.0 && row[to].is_wide_continuation() {
                    to += 1;
                }
                self.mark(
                    pere_render::Rect::new(from, y, to - from, 1),
                    DamageKind::Paint,
                );
            }
        }
    }

    fn mark(&mut self, rect: pere_render::Rect, kind: DamageKind) {
        let (width, height) = self.size;
        for y in rect.y.min(height)..rect.y.saturating_add(rect.height).min(height) {
            for x in rect.x.min(width)..rect.x.saturating_add(rect.width).min(width) {
                let slot = &mut self.cells[y * width + x];
                let level = slot
                    .filter(|tint| tint.kind == kind)
                    .map_or(u8::MAX, |tint| tint.level);
                *slot = Some(Tint {
                    started: self.now,
                    kind,
                    level,
                });
            }
        }
    }
}

impl FrameDecoration for DamageOverlay {
    fn written(&mut self, row: usize, from: usize, to: usize) {
        // Ordinary output owns these cells again, including whole-row cluster
        // fallbacks. Previous diagnostic shades there no longer need restoring.
        for slot in &mut self.cells[row * self.size.0 + from..row * self.size.0 + to] {
            if self.mode == DamageMode::Compositor && !self.full_repaint {
                if let Some(tint) = slot {
                    tint.level = u8::MAX;
                }
            } else {
                *slot = None;
            }
        }
        self.written_cells = self.written_cells.saturating_add(to - from);
        if self.written_cells > self.cells.len() / 4 {
            self.full_repaint = true;
            for slot in &mut self.cells {
                if slot.is_some_and(|tint| tint.level == u8::MAX) {
                    *slot = None;
                }
            }
        }
        if self.mode == DamageMode::Differ && !self.full_repaint {
            self.mark(
                pere_render::Rect::new(from, row, to - from, 1),
                DamageKind::Paint,
            );
        }
    }

    fn start_flush(&mut self) {
        self.flush_started = Some(Instant::now());
    }
    fn finish_flush(&mut self) {
        self.last_flush_slow = self
            .flush_started
            .take()
            .is_some_and(|start| start.elapsed() > DAMAGE_SLOW_FLUSH);
    }

    fn encode(&mut self, canvas: &Canvas, origin: usize, bytes: &mut Vec<u8>) -> bool {
        if self.cells.is_empty() {
            return false;
        }
        if self.full_repaint && self.mode != DamageMode::Off {
            // Frame convention: the echo is last, the bottom modeline above it.
            self.mark(
                pere_render::Rect::new(0, self.size.1.saturating_sub(2), self.size.0, 1),
                DamageKind::Paint,
            );
        }
        if self.mode != DamageMode::Off && (!self.output_ready || self.last_flush_slow) {
            for slot in &mut self.cells {
                if slot.is_some_and(|tint| tint.level == u8::MAX) {
                    *slot = None;
                }
            }
            self.schedule_restore();
            return false;
        }
        // Freeze presentation bytes while this real frame owns the canvas.
        // Pending/private compositions may replace its cells or palette before
        // an idle tick, so ticks must never consult that mutable producer.
        self.base.clear();
        for (row, cluster) in self.clusters.iter_mut().enumerate() {
            *cluster = canvas.has_cluster(row);
        }
        let mut scratch = [0; 4];
        for (index, appearance) in self.appearance.iter_mut().enumerate() {
            let cell = &canvas.row(index / self.size.0)[index % self.size.0];
            let start = self.base.len();
            canvas.encode_background(cell, None, &mut self.base);
            let end = self.base.len();
            let glyph = end - canvas.glyph(cell, &mut scratch).map_or_default(str::len);
            let reversed = cell.attrs & pere_render::Face::REVERSE != 0;
            let color = if reversed { cell.fg } else { cell.bg };
            *appearance = DamageCell {
                start,
                glyph,
                end,
                rgb: canvas.palette.rgb_of(color),
                indexed: canvas.palette.indexed_of(color),
                reversed,
                width: if cell.is_wide_lead() { 2 } else { 1 },
            };
        }
        self.paint(origin, bytes)
    }
}

impl DamageOverlay {
    fn level(&self, tint: Tint) -> u8 {
        if self.mode == DamageMode::Off {
            return 0;
        }
        u8::from(self.now.saturating_duration_since(tint.started) < DAMAGE_FADE)
    }

    fn schedule_restore(&mut self) {
        self.due = self
            .cells
            .iter()
            .flatten()
            .filter(|tint| tint.level != u8::MAX)
            .map(|tint| tint.started + DAMAGE_FADE)
            .min()
            .map(|due| {
                if due <= self.now {
                    self.now + DAMAGE_STEP
                } else {
                    due
                }
            });
    }

    fn encode_row(&self, row: usize, origin: usize, clear: bool, bytes: &mut Vec<u8>) {
        let start = row * self.size.0;
        let slots = &self.cells[start..start + self.size.0];
        let whole = self.clusters[row];
        let mut next_column = None;
        let mut previous: Option<(usize, usize, Option<[u8; 3]>)> = None;
        for (column, slot) in slots.iter().enumerate() {
            let changed = slot.is_some_and(|tint| {
                if clear {
                    tint.level != u8::MAX
                } else {
                    tint.level != self.level(tint)
                }
            });
            if !whole && !changed {
                continue;
            }
            let cell = &self.appearance[start + column];
            if cell.glyph == cell.end {
                continue;
            }
            if next_column != Some(column) && !whole || next_column.is_none() {
                push_move(
                    bytes,
                    row.saturating_add(origin),
                    if whole { 0 } else { column },
                );
            }
            next_column = Some(column + cell.width);
            let level = if clear {
                0
            } else {
                slot.map_or_default(|tint| self.level(tint))
            };
            let background = slot.filter(|_| level != 0).map(|tint| {
                crate::faces::damage_background(
                    cell.rgb,
                    cell.indexed,
                    matches!(tint.kind, DamageKind::Shift),
                    1.0,
                )
            });
            if previous.is_none_or(|(a, b, color)| {
                color != background || self.base[a..b] != self.base[cell.start..cell.glyph]
            }) {
                bytes.extend_from_slice(&self.base[cell.start..cell.glyph]);
                if let Some(background) = background {
                    Canvas::encode_background_override(background, cell.reversed, bytes);
                }
                previous = Some((cell.start, cell.glyph, background));
            }
            bytes.extend_from_slice(&self.base[cell.glyph..cell.end]);
        }
    }

    fn paint(&mut self, origin: usize, bytes: &mut Vec<u8>) -> bool {
        let initial = bytes.len();
        bytes.extend_from_slice(b"\x1b[?25l");
        let limit = if self.mode == DamageMode::Off {
            usize::MAX
        } else {
            initial + DAMAGE_BYTE_LIMIT - 128
        };
        let mut painted = false;
        for restoring in [true, false] {
            for row in 0..self.size.1 {
                let start = row * self.size.0;
                let expires = self.cells[start..start + self.size.0]
                    .iter()
                    .flatten()
                    .any(|tint| tint.level != u8::MAX && self.level(*tint) == 0);
                if expires != restoring {
                    continue;
                }
                // Cells never tinted need no restoring write after expiry.
                for column in 0..self.size.0 {
                    if self.cells[start + column]
                        .is_some_and(|tint| tint.level == u8::MAX && self.level(tint) == 0)
                    {
                        self.cells[start + column] = None;
                    }
                }
                let slots = &self.cells[start..start + self.size.0];
                if !slots
                    .iter()
                    .flatten()
                    .any(|tint| tint.level != self.level(*tint))
                {
                    continue;
                }
                let row_start = bytes.len();
                self.encode_row(row, origin, false, bytes);
                let mut clear = false;
                if bytes.len() - row_start > DAMAGE_BYTE_LIMIT - 128 {
                    bytes.truncate(row_start);
                    if slots.iter().flatten().all(|tint| tint.level == u8::MAX) {
                        // An unusually expensive cluster/style row is not tinted:
                        // accepting it would make bounded restoration impossible.
                        self.cells[start..start + self.size.0].fill(None);
                        continue;
                    }
                    self.encode_row(row, origin, true, bytes);
                    clear = true;
                }
                if bytes.len() > limit {
                    bytes.truncate(row_start);
                    continue;
                }
                painted |= bytes.len() != row_start;
                for column in 0..self.size.0 {
                    if let Some(tint) = self.cells[start + column] {
                        let level = if clear { 0 } else { self.level(tint) };
                        self.cells[start + column] = (level != 0).then_some(Tint { level, ..tint });
                    }
                }
            }
        }
        // Unshown new tints are dropped, not queued for animation. Only
        // already-visible shades own restore deadlines.
        for slot in &mut self.cells {
            if slot.is_some_and(|tint| tint.level == u8::MAX) {
                *slot = None;
            }
        }
        self.schedule_restore();
        if !painted {
            bytes.truncate(initial);
        }
        painted
    }
}

fn restore_cursor(bytes: &mut Vec<u8>, cursor: Option<(usize, usize)>, origin: usize) {
    if let Some((column, row)) = cursor {
        push_move(bytes, row.saturating_add(origin), column);
        bytes.extend_from_slice(b"\x1b[?25h");
    } else {
        bytes.extend_from_slice(b"\x1b[?25l");
    }
}

fn is_default_blank(cell: &StyledCell) -> bool {
    Style::of(cell) == Style::PLAIN
        && !cell.is_wide_continuation()
        && (cell.glyph == u32::from(b' ')
            || cell.glyph == 0
            || cell.flags & StyledCell::ERASED != 0)
        && cell.flags & canvas::CLUSTER == 0
}

fn push_move(bytes: &mut Vec<u8>, row: usize, column: usize) {
    bytes.extend_from_slice(b"\x1b[");
    canvas::push_decimal(bytes, row as u32 + 1);
    bytes.push(b';');
    canvas::push_decimal(bytes, column as u32 + 1);
    bytes.push(b'H');
}

/// Take the screen back after the terminal was released: repaint every row,
/// and queue a resize when the terminal changed size in the meantime.
pub(super) fn resume_screen(
    presenter: &mut ScreenPresenter,
    screen: ScreenSize,
    deferred_event: &mut Option<super::interaction_input::InputEvent>,
    output: &mut UiOutput,
) {
    presenter.forget_terminal();
    if deferred_event.is_some() {
        return;
    }
    if let Ok((width, height)) = output.size()
        && (width as usize, height as usize) != (screen.width, screen.height)
    {
        *deferred_event = Some(super::interaction_input::InputEvent::synthetic(
            Event::Resize(width, height),
        ));
    }
}

const TMUX_REFRESH_LIMIT: Duration = Duration::from_secs(2);
const TMUX_CLIENT_OUTPUT_LIMIT: usize = 1024 * 1024;

/// One session owns the running refresh and one coalesced follow-up.
#[derive(Default)]
pub(super) struct TmuxRefresh {
    job: Option<WorkerJob<()>>,
    pending: Option<std::ffi::OsString>,
}

impl TmuxRefresh {
    pub(super) fn request(&mut self, pane: Option<&std::ffi::OsStr>) {
        let Some(pane) = pane else { return };
        if self.job.is_some() {
            self.pending = Some(pane.to_owned());
        } else {
            self.start(pane.to_owned());
        }
    }

    fn start(&mut self, pane: std::ffi::OsString) {
        // Collect only a real completion, after the child has been reaped.
        // A synthetic job deadline could admit a second child too early.
        self.job = Some(WorkerJob::spawn_service_waking(
            "tmux client refresh",
            move |permit| {
                refresh_tmux_clients(permit, &pane, TMUX_REFRESH_LIMIT);
                Ok(())
            },
        ));
    }

    pub(super) fn poll(&mut self) {
        if self
            .job
            .as_ref()
            .is_some_and(|job| job.result_ready() && job.poll().is_some())
        {
            self.job = None;
            if let Some(pane) = self.pending.take() {
                self.start(pane);
            }
        }
    }
}

fn refresh_tmux_clients(permit: &WorkerPermit, pane: &std::ffi::OsStr, limit: Duration) {
    // One deadline covers discovery and all clients, including a stalled server.
    let deadline = Instant::now() + limit;
    let Ok(clients) = permit.run(
        Command::new("tmux")
            .arg("list-clients")
            .arg("-t")
            .arg(pane)
            .arg("-F")
            .arg("#{client_tty}"),
        limit,
        TMUX_CLIENT_OUTPUT_LIMIT,
    ) else {
        return;
    };
    if !clients.success() {
        return;
    }
    for tty in String::from_utf8_lossy(&clients.stdout)
        .lines()
        .filter(|tty| !tty.is_empty())
    {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() || permit.cancelled() {
            return;
        }
        let _ = permit.run(
            Command::new("tmux")
                .arg("refresh-client")
                .arg("-t")
                .arg(tty),
            remaining,
            0,
        );
    }
}

#[cfg(test)]
mod tests;
