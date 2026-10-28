//! The terminal presenter: the only code that writes to the terminal. It
//! stages a drawn canvas in an `ov_render::FrameComposer`, diffs its cells
//! against what the terminal last showed, and encodes the changed cells
//! inside a synchronized update. Canvas cells hold no control characters or
//! escape sequences: the canvas decodes styled text when it is written.

use super::{
    async_open::spawn_named,
    canvas::{self, Canvas, Style},
    external, ScreenSize,
};
use crossterm::{
    cursor::Hide,
    event::Event,
    queue,
    terminal::{self, Clear, ClearType},
};
use ov_render::{FrameComposer, StyledCell};
#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
use std::os::fd::AsRawFd;
use std::{
    cell::RefCell,
    fs::File,
    io::{self, BufWriter, Write},
    os::fd::AsFd,
    process::{Command, Stdio},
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

    fn bytes(cells: &[StyledCell]) -> &[u8] {
        // SAFETY: cell.rs asserts every field's offset, size and alignment.
        // StyledCell contains only integer fields, with no padding or uninitialized
        // bytes. This shared byte view cannot mutate cells and has the same lifetime.
        unsafe { std::slice::from_raw_parts(cells.as_ptr().cast(), std::mem::size_of_val(cells)) }
    }

    /// Exact portable blocks; only the two boundary blocks inspect individual
    /// cells. A separate whole-row equality pass would repeat the prefix work.
    fn portable(front: &[StyledCell], back: &[StyledCell]) -> Option<Range<usize>> {
        let mut prefix = 0;
        while prefix < front.len() {
            let end = (prefix + 4).min(front.len());
            if bytes(&front[prefix..end]) != bytes(&back[prefix..end]) {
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
            if bytes(&front[start..end]) != bytes(&back[start..end]) {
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
    unsafe fn mismatch(front: *const StyledCell, back: *const StyledCell, count: usize) -> u16 {
        use std::arch::x86_64::{_mm512_cmpeq_epi32_mask, _mm512_maskz_loadu_epi32};
        debug_assert!((1..=4).contains(&count));
        // Four 32-bit lanes per cell; masked-off lanes are never read. A 32-bit
        // shift also handles the full sixteen-lane block without overflowing.
        let lanes = ((1u32 << (count * 4)) - 1) as u16;
        // SAFETY: the caller supplies count initialized cells in each slice.
        // These unaligned loads touch exactly their enabled lanes. cell.rs
        // asserts 16-byte cells with no padding; all bits participate in Eq.
        let (a, b) = unsafe {
            (
                _mm512_maskz_loadu_epi32(lanes, front.cast()),
                _mm512_maskz_loadu_epi32(lanes, back.cast()),
            )
        };
        !_mm512_cmpeq_epi32_mask(a, b) & lanes
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx512f")]
    unsafe fn avx512(front: &[StyledCell], back: &[StyledCell]) -> Option<Range<usize>> {
        let mut prefix = 0;
        let first;
        loop {
            if prefix == front.len() {
                return None;
            }
            let count = (front.len() - prefix).min(4);
            // SAFETY: equal slice lengths were checked by changed; prefix is
            // in bounds and count does not exceed either remaining slice.
            let mask =
                unsafe { mismatch(front.as_ptr().add(prefix), back.as_ptr().add(prefix), count) };
            if mask != 0 {
                first = prefix + mask.trailing_zeros() as usize / 4;
                if prefix + count == front.len() {
                    return Some(first..prefix + (15 - mask.leading_zeros() as usize) / 4 + 1);
                }
                break;
            }
            prefix += count;
        }
        let mut end = front.len();
        loop {
            let start = end.saturating_sub(4).max(first);
            // SAFETY: first is a known differing cell, so start < end.
            // The selected one-to-four cells are within both equal-length slices.
            let mask = unsafe {
                mismatch(
                    front.as_ptr().add(start),
                    back.as_ptr().add(start),
                    end - start,
                )
            };
            if mask != 0 {
                return Some(first..start + (15 - mask.leading_zeros() as usize) / 4 + 1);
            }
            end = start;
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use ov_render::FrameComposer;
        use std::hint::black_box;

        fn reference(front: &[StyledCell], back: &[StyledCell]) -> Option<Range<usize>> {
            let mut changed: Option<Range<usize>> = None;
            for (index, (a, b)) in front.iter().zip(back).enumerate() {
                if a != b {
                    if let Some(range) = &mut changed {
                        range.end = index + 1;
                    } else {
                        changed = Some(index..index + 1);
                    }
                }
            }
            changed
        }

        fn check(front: &[StyledCell], back: &[StyledCell]) {
            let expected = reference(front, back);
            for backend in [RowComparator::portable(), RowComparator::detect()] {
                assert_eq!(backend.changed(front, back), expected, "{}", backend.name);
            }
        }

        const CAPACITY: usize = 407;

        #[test]
        #[should_panic(expected = "row comparison needs matching lengths")]
        fn row_compare_rejects_mismatched_lengths_before_vector_loads() {
            RowComparator::detect().changed(&[StyledCell::default()], &[]);
        }

        #[repr(align(64))]
        struct Aligned([std::mem::MaybeUninit<u8>; CAPACITY * 16 + 64]);

        impl Aligned {
            fn new() -> Self {
                Self([std::mem::MaybeUninit::uninit(); CAPACITY * 16 + 64])
            }

            fn cells(&mut self, alignment: usize, len: usize) -> &mut [StyledCell] {
                assert!(alignment < 16 && len <= CAPACITY);
                // SAFETY: offsets 0,4,...60 cover every valid StyledCell
                // alignment modulo 64. The buffer has sufficient room, owns
                // these bytes exclusively, and lives as long as the result.
                // Zero initializes every integer field to a valid value.
                unsafe {
                    let ptr = self.0.as_mut_ptr().add(alignment * 4).cast::<StyledCell>();
                    ptr.write_bytes(0, len);
                    std::slice::from_raw_parts_mut(ptr, len)
                }
            }
        }

        #[test]
        fn row_compare_all_alignments_lengths_and_short_change_masks() {
            let mut front = Aligned::new();
            let mut back = Aligned::new();
            for a in 0..16 {
                for b in 0..16 {
                    // Exhaust every change mask across two vector blocks,
                    // including holes and adjacent boundary changes.
                    for len in 0..=8 {
                        let front = front.cells(a, len);
                        let back = back.cells(b, len);
                        for mask in 0..1usize << len {
                            for (index, cell) in back.iter_mut().enumerate() {
                                cell.glyph = ((mask >> index) & 1) as u32;
                            }
                            check(front, back);
                        }
                    }
                    // Exhaust every length through the large-frame width plus
                    // tails; through 129 also exhaust each changed position.
                    for len in 0..=CAPACITY {
                        let front = front.cells(a, len);
                        let back = back.cells(b, len);
                        check(front, back);
                        if len <= 129 {
                            for index in 0..len {
                                back[index].glyph = 1;
                                check(front, back);
                                back[index].glyph = 0;
                            }
                        } else {
                            for index in [0, 1, 3, 4, 7, 8, len / 2, len - 4, len - 1] {
                                back[index].glyph = 1;
                                check(front, back);
                                back[index].glyph = 0;
                            }
                        }
                    }
                    for len in [169, 170, 171, 399, 400, 401, CAPACITY] {
                        let front = front.cells(a, len);
                        let back = back.cells(b, len);
                        let edges = [0, 1, 3, 4, 7, 8, 63, 64, 127, 128, len - 4, len - 1];
                        for &first in &edges {
                            for &last in &edges {
                                back[first].glyph = 1;
                                back[last].flags = StyledCell::ERASED;
                                check(front, back);
                                back[first].glyph = 0;
                                back[last].flags = 0;
                            }
                        }
                    }
                }
            }
        }

        fn flip(cell: &mut StyledCell, bit: usize) {
            use ov_render::GlyphArenaId;
            match bit {
                0..32 => cell.glyph ^= 1 << bit,
                32..48 => cell.arena = GlyphArenaId::from_parts(1 << (bit - 32), 0),
                48..64 => cell.arena = GlyphArenaId::from_parts(0, 1 << (bit - 48)),
                64..80 => cell.fg ^= 1 << (bit - 64),
                80..96 => cell.bg ^= 1 << (bit - 80),
                96..112 => cell.attrs ^= 1 << (bit - 96),
                112..128 => cell.flags ^= 1 << (bit - 112),
                _ => unreachable!(),
            }
        }

        #[test]
        fn row_compare_every_field_bit_and_wide_or_combining_cells() {
            let front = [StyledCell::default(); 129];
            for index in [0, 1, 3, 4, 7, 8, 63, 64, 128] {
                for bit in 0..128 {
                    let mut back = front;
                    flip(&mut back[index], bit);
                    check(&front, &back);
                }
            }
            let mut canvas = crate::tui::canvas::Canvas::new(40, 1);
            canvas.text(0, 0, "a界e\u{301}🙂x", 40);
            assert!(canvas.has_cluster(0));
            let front = canvas.surface().cells();
            assert!(front.iter().any(|cell| cell.is_wide_lead()));
            assert!(front.iter().any(|cell| cell.is_wide_continuation()));
            // The comparator returns exact cell bounds. Composer integration
            // retains responsibility for widening them to old/new glyph edges
            // and preserving the presenter's whole-row cluster fallback.
            for start in 0..front.len() {
                for end in start..=front.len() {
                    let front = &front[start..end];
                    let mut back = front.to_vec();
                    check(front, &back);
                    for index in 0..back.len() {
                        for bit in [0, 31, 32, 63, 64, 79, 80, 95, 96, 111, 112, 127] {
                            back.copy_from_slice(front);
                            flip(&mut back[index], bit);
                            check(front, &back);
                        }
                    }
                }
            }
        }

        #[test]
        fn row_compare_warm_backends_allocate_nothing() {
            let front = [StyledCell::default(); 400];
            let mut back = front;
            back[17].bg = 1;
            back[370].flags = StyledCell::WIDE_CONTINUATION;
            for backend in [RowComparator::portable(), RowComparator::detect()] {
                backend.changed(&front, &back);
                let ((), allocations) = crate::alloc_count::count_allocations(|| {
                    for _ in 0..256 {
                        assert_eq!(
                            backend.changed(black_box(&front), black_box(&back)),
                            Some(17..371)
                        );
                        assert_eq!(backend.changed(black_box(&front), black_box(&front)), None);
                    }
                });
                assert_eq!(allocations, 0);
            }
        }

        #[cfg(target_os = "linux")]
        #[test]
        fn row_compare_guard_pages_bound_both_ends() {
            struct Guarded {
                ptr: *mut libc::c_void,
                page: usize,
            }

            impl Guarded {
                fn new() -> Self {
                    // SAFETY: sysconf requires no pointer arguments. Each
                    // mapping is private, and only its middle page is readable.
                    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
                    assert!(page > 0);
                    let page = page as usize;
                    // SAFETY: mmap chooses a fresh three-page mapping; no
                    // existing mapping or file descriptor is supplied.
                    let ptr = unsafe {
                        libc::mmap(
                            std::ptr::null_mut(),
                            page * 3,
                            libc::PROT_NONE,
                            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                            -1,
                            0,
                        )
                    };
                    assert_ne!(ptr, libc::MAP_FAILED);
                    let mapping = Self { ptr, page };
                    // SAFETY: this page-aligned middle page belongs to mapping.
                    assert_eq!(
                        unsafe {
                            libc::mprotect(ptr.add(page), page, libc::PROT_READ | libc::PROT_WRITE)
                        },
                        0
                    );
                    mapping
                }

                fn cells(&mut self, len: usize, at_end: bool) -> &mut [StyledCell] {
                    let bytes = len * std::mem::size_of::<StyledCell>();
                    assert!(bytes <= self.page);
                    let offset = self.page + if at_end { self.page - bytes } else { 0 };
                    // SAFETY: the selected cell-aligned range lies entirely in
                    // the writable middle page. Zeroed integer fields are valid,
                    // and the borrow prevents overlapping mutable slices.
                    unsafe {
                        let ptr = self.ptr.add(offset).cast::<StyledCell>();
                        ptr.write_bytes(0, len);
                        std::slice::from_raw_parts_mut(ptr, len)
                    }
                }
            }

            impl Drop for Guarded {
                fn drop(&mut self) {
                    // SAFETY: this object uniquely owns the complete mapping.
                    assert_eq!(unsafe { libc::munmap(self.ptr, self.page * 3) }, 0);
                }
            }

            let mut front = Guarded::new();
            let mut back = Guarded::new();
            for front_end in [false, true] {
                for back_end in [false, true] {
                    for len in 0..=129 {
                        let front = front.cells(len, front_end);
                        let back = back.cells(len, back_end);
                        check(front, back);
                        for index in 0..len {
                            back[index].glyph = 1;
                            check(front, back);
                            back[index].glyph = 0;
                        }
                    }
                }
            }
        }

        fn frame_fixture(case: &str, width: usize, height: usize) -> FrameComposer {
            use ov_render::WindowSurface;
            let mut canvas = WindowSurface::new(width, height).unwrap();
            let ink = width * 3 / 4;
            for y in 0..height {
                for x in 0..ink {
                    canvas.cells_mut()[y * width + x].glyph = (1 + y * 53 + x % 51) as u32;
                }
            }
            let mut frame = FrameComposer::new(width, height, height).unwrap();
            frame.stage_rows(&canvas, &vec![true; height]).unwrap();
            frame.commit();
            let mut painted = vec![false; height];
            if case != "noop" {
                painted[0] = true;
                painted[height - 2] = true;
                painted[height - 1] = true;
            }
            match case {
                "noop" => {}
                "cursor-lr" => painted[height / 2] = true,
                "cursor-ud" => {
                    for y in [height / 2, height / 2 + 1] {
                        painted[y] = true;
                        for cell in &mut canvas.cells_mut()[y * width..(y + 1) * width] {
                            cell.bg = 7;
                        }
                    }
                }
                "scroll" => {
                    painted.fill(true);
                    for y in 1..height - 2 {
                        for x in 0..ink {
                            canvas.cells_mut()[y * width + x].glyph =
                                (1 + (y + 1) * 53 + x % 51) as u32;
                        }
                    }
                }
                "full" => {
                    painted.fill(true);
                    frame.terminal_state_unknown();
                }
                other => panic!("unknown case {other}"),
            }
            frame.stage_rows(&canvas, &painted).unwrap();
            frame
        }

        #[inline(never)]
        fn consume_frame(frame: &FrameComposer, backend: RowComparator) -> (usize, usize) {
            let mut rows = 0;
            let mut cells = 0;
            let trim = |a: &[StyledCell], b: &[StyledCell]| backend.changed(a, b);
            for run in black_box(frame).diff_with(&trim) {
                rows += 1;
                cells += black_box(run.cells).len();
            }
            (rows, cells)
        }

        #[test]
        fn bulk_frame_diff_repeated_iterations_allocate_nothing() {
            for (width, height) in [(170, 48), (400, 100)] {
                for case in ["noop", "cursor-lr", "cursor-ud", "scroll", "full"] {
                    let frame = frame_fixture(case, width, height);
                    let backend = RowComparator::detect();
                    let expected = consume_frame(&frame, backend);
                    let ((), allocations) = crate::alloc_count::count_allocations(|| {
                        for _ in 0..16 {
                            assert_eq!(consume_frame(black_box(&frame), backend), expected);
                        }
                    });
                    assert_eq!(allocations, 0);
                }
            }
        }

        #[test]
        #[ignore = "C871 frame diff microbenchmark; cycles/time need quiet-host approval"]
        fn frame_diff_harness() {
            let width: usize = std::env::var("C871_DIFF_WIDTH").unwrap().parse().unwrap();
            let height = match width {
                170 => 48,
                400 => 100,
                _ => panic!("unknown width"),
            };
            let case = std::env::var("C871_DIFF_CASE").unwrap();
            let iterations: usize = std::env::var("C871_DIFF_ITERS").unwrap().parse().unwrap();
            let frame = frame_fixture(&case, width, height);
            let backend = RowComparator::detect();
            let expected = match case.as_str() {
                "noop" | "cursor-lr" => (0, 0),
                "cursor-ud" => (2, width * 2),
                "scroll" => (height - 3, (width * 3 / 4) * (height - 3)),
                "full" => (height, width * height),
                _ => unreachable!(),
            };
            assert_eq!(consume_frame(&frame, backend), expected);
            let mut checksum = 0usize;
            for _ in 0..100 {
                checksum ^= consume_frame(&frame, backend).1;
            }
            let start = std::time::Instant::now();
            for _ in 0..iterations {
                let (rows, cells) = consume_frame(&frame, backend);
                checksum = checksum.wrapping_add(black_box(rows ^ cells));
            }
            let elapsed = start.elapsed().as_nanos();
            println!(
                "{} {width} {height} {iterations} {elapsed} {checksum}",
                case
            );
        }

        #[test]
        #[ignore = "C871 isolated comparator microbenchmark; cycles/time need quiet-host approval"]
        fn row_compare_harness() {
            // Read configuration once, outside the measured loop.
            let backend = match std::env::var("C871_DIFF_BACKEND").as_deref() {
                Ok("portable") => RowComparator::portable(),
                Ok("reference") => RowComparator {
                    trim: reference,
                    name: "reference",
                },
                Ok("avx512") => {
                    let backend = RowComparator::detect();
                    assert_eq!(backend.name, "avx512");
                    backend
                }
                Ok("auto") | Err(_) => RowComparator::detect(),
                Ok(other) => panic!("unknown backend {other}"),
            };
            let width: usize = std::env::var("C871_DIFF_WIDTH")
                .unwrap_or_else(|_| "170".into())
                .parse()
                .unwrap();
            assert!([170, 400].contains(&width));
            let iterations: usize = std::env::var("C871_DIFF_ITERS")
                .unwrap_or_else(|_| "100000".into())
                .parse()
                .unwrap();
            let case = std::env::var("C871_DIFF_CASE").unwrap_or_else(|_| "equal".into());
            let front = vec![StyledCell::default(); width];
            let mut back = front.clone();
            match case.as_str() {
                "equal" => {}
                "first" => back[0].glyph = 1,
                "last" => back[width - 1].glyph = 1,
                "sparse" => {
                    back[width / 4].glyph = 1;
                    back[width * 3 / 4].glyph = 1;
                }
                "dense" => back.fill(StyledCell {
                    bg: 1,
                    ..StyledCell::default()
                }),
                other => panic!("unknown case {other}"),
            }
            assert_eq!(backend.changed(&front, &back), reference(&front, &back));
            for _ in 0..100 {
                black_box(backend.changed(black_box(&front), black_box(&back)));
            }
            let start = std::time::Instant::now();
            let mut checksum = 0;
            for _ in 0..iterations {
                if let Some(range) = black_box(backend).changed(black_box(&front), black_box(&back))
                {
                    checksum ^= range.start.wrapping_add(range.end);
                }
            }
            let elapsed = start.elapsed().as_nanos();
            println!("backend={} width={width} case={case} iterations={iterations} elapsed_ns={elapsed} checksum={checksum}", backend.name);
        }
    }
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
}

pub(super) struct UiOutput {
    pub(super) tmux: bool,
    transport: Transport,
    presentation: Rc<RefCell<super::terminal_region::Presentation>>,
    // PTY writability can change asynchronously between test observations.
    #[cfg(test)]
    decoration_ready_override: Option<bool>,
}

impl UiOutput {
    fn terminal_snapshot(&self) -> io::Result<crate::worker::TerminalSnapshot> {
        match &self.transport {
            Transport::Stdout(stdout) => crate::worker::TerminalSnapshot::capture(stdout.as_fd()),
            Transport::Tty(tty) => {
                crate::worker::TerminalSnapshot::capture(tty.borrow().get_ref().as_fd())
            }
        }
    }
    pub(super) fn stdout() -> Self {
        Self {
            tmux: false,
            transport: Transport::Stdout(io::stdout()),
            presentation: Rc::default(),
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
            #[cfg(test)]
            decoration_ready_override: None,
        }
    }

    fn clone_transport(&self) -> Self {
        let transport = match &self.transport {
            Transport::Stdout(_) => Transport::Stdout(io::stdout()),
            Transport::Tty(tty) => Transport::Tty(Rc::clone(tty)),
        };
        Self {
            tmux: self.tmux,
            transport,
            presentation: Rc::clone(&self.presentation),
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
            let fd = match &self.transport {
                Transport::Stdout(stdout) => stdout.as_raw_fd(),
                Transport::Tty(tty) => tty.borrow().get_ref().as_raw_fd(),
            };
            #[cfg(target_os = "linux")]
            {
                let mut queued = 0i32;
                // SAFETY: fd remains open and queued is writable ioctl storage.
                if unsafe { libc::ioctl(fd, libc::TIOCOUTQ, &mut queued) } == 0 && queued > 0 {
                    return false;
                }
            }
            let mut descriptor = libc::pollfd {
                fd,
                events: libc::POLLOUT,
                revents: 0,
            };
            // SAFETY: one initialized pollfd, inspected synchronously without waiting.
            (unsafe { libc::poll(&mut descriptor, 1, 0) > 0 })
                && descriptor.revents & libc::POLLOUT != 0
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
        let Transport::Tty(tty) = &self.transport else {
            return terminal::size();
        };
        let tty = tty.borrow();
        let mut size = libc::winsize {
            ws_row: 0,
            ws_col: 0,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: the terminal descriptor is open and size is a valid writable
        // winsize for the duration of this ioctl.
        if unsafe { libc::ioctl(tty.get_ref().as_raw_fd(), libc::TIOCGWINSZ, &mut size) } < 0 {
            return Err(io::Error::last_os_error());
        }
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
        match &mut self.transport {
            Transport::Stdout(output) => output.write(bytes),
            Transport::Tty(output) => output.borrow_mut().write(bytes),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match &mut self.transport {
            Transport::Stdout(output) => output.flush(),
            Transport::Tty(output) => output.borrow_mut().flush(),
        }
    }
}

/// Terminal facts used by the complete-frame transaction. The transport keeps
/// inline-region ownership; tests can inject output failures at the same seam.
pub(super) trait FrameOutput: Write {
    fn origin(&self) -> usize;
    fn inline(&self) -> bool;
    fn region_changed(&self) -> bool;
    fn mark_presented(&mut self, cursor: Option<(usize, usize)>);
}

impl FrameOutput for UiOutput {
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
            if let Some(snapshot) = self.snapshot.take() {
                if snapshot.restore().is_err() {
                    return;
                }
            }
            let _ = external::leave_terminal(&mut self.output);
        }
    }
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
    if ENABLED {
        if let Some(due) = presenter.damage_deadline() {
            if ordinary.is_none_or(|old| due < old.time()) {
                *ordinary = Some(T::restore(due));
            }
        }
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
    pub(super) fn record_shifted_damage(&mut self, region: ov_render::Rect) {
        if let Some(overlay) = self.damage.as_deref_mut() {
            if overlay.mode != DamageMode::Off {
                overlay.now = Instant::now();
                overlay.mark(region, DamageKind::Shift);
            }
        }
    }
    /// A presenter with the startup-captured transport policy.
    pub(super) fn new(tmux: bool) -> Self {
        Self::with_tmux(tmux)
    }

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
        let controls = FrameControls {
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
            canvas.positions.failed();
            composer.discard_pending();
            composer.terminal_state_unknown();
            self.cursor_known = false;
            return written;
        }
        composer.commit();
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
    let mut last_row = None;
    let mut hide_before_paint = !controls.clear && controls.cursor_visible;
    let mut flush = |row: usize, from: usize, to: usize| {
        let whole = canvas.has_cluster(row) || front_clusters.get(row).copied().unwrap_or(false);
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
    for run in composer.diff_with(&trim) {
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
    // Row encoding moves the terminal cursor too. Restore the frame's point
    // after all cells, inside the same synchronized update, even when point
    // itself did not move. An unchanged warm frame needs no cursor output.
    if controls.cursor_changed || written.rows != 0 || decorated {
        let start = bytes.len();
        restore_cursor(bytes, canvas.cursor(), controls.origin);
        // Diagnostic bytes, including their own cursor restoration, are
        // excluded from the real frame's write accounting.
        if controls.cursor_changed || written.rows != 0 {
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
        changed: controls.clear || controls.cursor_changed || written.rows != 0,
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

    fn staged_damage(&mut self, canvas: &Canvas, spans: &[ov_render::Rect]) {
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
                    ov_render::Rect::new(from, y, to - from, 1),
                    DamageKind::Paint,
                );
            }
        }
    }

    fn mark(&mut self, rect: ov_render::Rect, kind: DamageKind) {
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
                ov_render::Rect::new(from, row, to - from, 1),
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
                ov_render::Rect::new(0, self.size.1.saturating_sub(2), self.size.0, 1),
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
            let glyph = end - canvas.glyph(cell, &mut scratch).map_or(0, str::len);
            let reversed = cell.attrs & ov_render::Face::REVERSE != 0;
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
                slot.map_or(0, |tint| self.level(tint))
            };
            let background = slot.filter(|_| level != 0).map(|tint| {
                super::faces::damage_background(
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
    if let Ok((width, height)) = output.size() {
        if (width as usize, height as usize) != (screen.width, screen.height) {
            *deferred_event = Some(super::interaction_input::InputEvent::synthetic(
                Event::Resize(width, height),
            ));
        }
    }
}

pub(super) fn refresh_tmux_clients(pane: Option<&std::ffi::OsStr>) {
    // A resumed client may have lost its own display while tmux still holds
    // the complete pane. Repainting the pane alone may not refresh that client.
    let Some(pane) = pane.map(std::ffi::OsStr::to_owned) else {
        return;
    };
    spawn_named("ov-tmux-refresh", move || {
        let Ok(clients) = Command::new("tmux")
            .arg("list-clients")
            .arg("-t")
            .arg(pane)
            .arg("-F")
            .arg("#{client_tty}")
            .output()
        else {
            return;
        };
        if !clients.status.success() {
            return;
        }
        for tty in String::from_utf8_lossy(&clients.stdout).lines() {
            if tty.is_empty() {
                continue;
            }
            let _ = Command::new("tmux")
                .arg("refresh-client")
                .arg("-t")
                .arg(tty)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn terminal_pair(width: u16, height: u16) -> (File, UiOutput) {
        use std::os::fd::FromRawFd;
        let mut master = -1;
        let mut slave = -1;
        let mut size = libc::winsize {
            ws_row: height,
            ws_col: width,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: the output descriptors and winsize point to valid storage;
        // null name/termios request the system defaults.
        assert_eq!(
            unsafe {
                libc::openpty(
                    &mut master,
                    &mut slave,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::addr_of_mut!(size),
                )
            },
            0
        );
        // SAFETY: openpty returned fresh descriptors, each owned exactly once.
        unsafe {
            (
                File::from_raw_fd(master),
                UiOutput::from_tty(File::from_raw_fd(slave)),
            )
        }
    }

    #[test]
    fn ui_transport_uses_its_terminal_for_size_and_cloned_writes() {
        use std::io::Read;
        for (width, height) in [(100, 30), (54, 24)] {
            let (mut master, mut output) = terminal_pair(width, height);
            assert_eq!(output.size().unwrap(), (width, height));
            let mut cleanup_output = output.clone_transport();
            output.write_all(b"frame").unwrap();
            cleanup_output.write_all(b"cleanup").unwrap();
            cleanup_output.flush().unwrap();
            let mut bytes = [0; 12];
            master.read_exact(&mut bytes).unwrap();
            assert_eq!(&bytes, b"framecleanup");
        }
    }

    #[test]
    fn warm_ui_transport_writes_allocate_nothing() {
        use std::io::Read;
        let (mut master, mut output) = terminal_pair(54, 24);
        output.write_all(b"a").unwrap();
        let ((), allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..256 {
                output.write_all(b"x").unwrap();
            }
        });
        assert_eq!(allocations, 0);
        output.flush().unwrap();
        let mut bytes = [0; 257];
        master.read_exact(&mut bytes).unwrap();
        assert_eq!(bytes[0], b'a');
        assert!(bytes[1..].iter().all(|byte| *byte == b'x'));
    }

    #[test]
    fn clipboard_sequence_is_osc_52_with_padded_base64() {
        assert_eq!(base64(b""), b"");
        assert_eq!(base64(b"f"), b"Zg==");
        assert_eq!(base64(b"fo"), b"Zm8=");
        assert_eq!(base64(b"foo"), b"Zm9v");
        assert_eq!(base64(b"foob"), b"Zm9vYg==");
        assert_eq!(base64("[[id:x][é]]".as_bytes()), b"W1tpZDp4XVvDqV1d");
        assert_eq!(
            clipboard_sequence("[[file:~/a.org]]").unwrap(),
            b"\x1b]52;c;W1tmaWxlOn4vYS5vcmddXQ==\x07"
        );
        let mut output = Vec::new();
        assert!(ScreenPresenter::default()
            .set_clipboard(&mut output, "hi")
            .unwrap());
        assert_eq!(output, b"\x1b]52;c;aGk=\x07");
    }

    #[test]
    fn clipboard_text_past_the_limit_is_not_sent() {
        let fits = "x".repeat(CLIPBOARD_LIMIT / 4 * 3);
        assert_eq!(
            clipboard_sequence(&fits).unwrap().len(),
            CLIPBOARD_LIMIT + 8
        );
        let long = "x".repeat(CLIPBOARD_LIMIT / 4 * 3 + 1);
        assert!(clipboard_sequence(&long).is_none());
        let mut output = Vec::new();
        assert!(!ScreenPresenter::default()
            .set_clipboard(&mut output, &long)
            .unwrap());
        assert!(output.is_empty());
    }

    fn frame(rows: &[&str], width: usize, height: usize) -> Canvas {
        let mut canvas = Canvas::new(width, height);
        for (row, text) in rows.iter().enumerate() {
            canvas.text(row, 0, text, width);
        }
        canvas
    }

    fn present(presenter: &mut ScreenPresenter, mut canvas: Canvas) -> Vec<u8> {
        let mut output = Vec::new();
        presenter.present(&mut output, &mut canvas).unwrap();
        output
    }

    fn plain(bytes: &[u8]) -> String {
        ov_text::strip_ansi(std::str::from_utf8(bytes).unwrap())
    }

    #[test]
    fn damage_pass_helpers_read_live_deadlines_without_allocating() {
        use crate::event_trace::EventClass::{Animation, Interaction};
        let now = Instant::now();
        let due = now + DAMAGE_FADE;
        let screen = ScreenSize {
            width: 54,
            height: 1,
        };
        let (_master, mut output) = terminal_pair(54, 1);
        output.decoration_ready_override = Some(false);
        let mut presenter = ScreenPresenter::default();
        let off = presenter.damage_pass(&mut output, now, screen).unwrap();
        presenter.cycle_damage();
        let on = presenter.damage_pass(&mut output, now, screen).unwrap();
        // Publication can create a deadline after the pass has selected its mode.
        presenter.damage.as_mut().unwrap().due = Some(due);
        let cases = [
            (None, Some((due, "damage-overlay", Animation))),
            (
                Some((now, "ordinary", Interaction)),
                Some((now, "ordinary", Interaction)),
            ),
            (
                Some((due, "ordinary", Interaction)),
                Some((due, "ordinary", Interaction)),
            ),
            (
                Some((due + DAMAGE_STEP, "ordinary", Interaction)),
                Some((due, "damage-overlay", Animation)),
            ),
        ];
        let ((), allocations) = crate::alloc_count::count_allocations(|| {
            for (ordinary, expected) in cases {
                let mut pulse = ordinary;
                off.merge_pulse(&presenter, &mut pulse);
                assert_eq!(pulse, ordinary);
                let mut input = ordinary.map(|entry| entry.0);
                off.merge_input(&presenter, &mut input);
                assert_eq!(input, ordinary.map(|entry| entry.0));
                on.merge_pulse(&presenter, &mut pulse);
                assert_eq!(pulse, expected);
                on.merge_input(&presenter, &mut input);
                assert_eq!(input, expected.map(|entry| entry.0));
            }
        });
        assert_eq!(allocations, 0);
        // Storage can retire after a restoring publication in this same pass.
        presenter.damage = None;
        let mut pulse = None;
        on.merge_pulse(&presenter, &mut pulse);
        assert!(pulse.is_none());
        let mut input = None;
        on.merge_input(&presenter, &mut input);
        assert!(input.is_none());
    }

    #[test]
    fn damage_commands_cycle_before_any_frame_is_published() {
        let mut presenter = ScreenPresenter::default();
        for _ in 0..3 {
            assert_eq!(presenter.cycle_damage(), "Damage overlay: differ");
            assert_eq!(presenter.cycle_damage(), "Damage overlay: compositor");
            assert_eq!(presenter.cycle_damage(), "Damage overlay: off");
            assert!(presenter.damage_deadline().is_none());
        }
        let mut canvas = frame(&["abc"], 3, 1);
        presenter.cycle_damage();
        presenter.present(&mut Vec::new(), &mut canvas).unwrap();
        presenter.cycle_damage();
        presenter.cycle_damage();
        assert!(
            presenter.damage.is_some(),
            "the restoring frame still owns tints"
        );
        assert_eq!(presenter.cycle_damage(), "Damage overlay: differ");
    }

    #[test]
    fn damage_sources_distinguish_paint_from_terminal_changes() {
        let mut presenter = ScreenPresenter::default();
        let mut canvas = frame(&["unchanged"], 12, 1);
        presenter.present(&mut Vec::new(), &mut canvas).unwrap();
        presenter.cycle_damage();
        presenter.present(&mut Vec::new(), &mut canvas).unwrap();
        assert_eq!(presenter.last_written().rows, 0);
        assert!(presenter.damage_deadline().is_none());
        assert!(presenter
            .damage
            .as_ref()
            .unwrap()
            .cells
            .iter()
            .all(Option::is_none));
        presenter.cycle_damage();
        presenter.present(&mut Vec::new(), &mut canvas).unwrap();
        assert_eq!(presenter.last_written().rows, 0);
        assert_eq!(presenter.last_written().bytes, 0);
        assert!(presenter.damage_deadline().is_some());
        assert!(presenter
            .damage
            .as_ref()
            .unwrap()
            .cells
            .iter()
            .all(Option::is_some));
    }

    #[test]
    fn damage_tick_skips_an_image_whose_terminal_size_changed() {
        let mut presenter = ScreenPresenter::default();
        let mut canvas = frame(&["resize"], 100, 1);
        presenter.cycle_damage();
        presenter.present(&mut Vec::new(), &mut canvas).unwrap();
        let due = presenter.damage_deadline().unwrap();
        let after_fade = due + DAMAGE_FADE;
        let screen = ScreenSize {
            width: 100,
            height: 1,
        };
        let (_master, mut resized) = terminal_pair(54, 1);
        presenter
            .tick_damage_on_screen(&mut resized, after_fade, screen)
            .unwrap();
        assert!(presenter.damage_deadline().is_none());
        assert!(presenter.presented_serial().is_none());
        presenter.present(&mut Vec::new(), &mut canvas).unwrap();
        let (_master, mut current) = terminal_pair(100, 1);
        presenter
            .tick_damage_on_screen(&mut current, after_fade, screen)
            .unwrap();
        assert!(presenter.damage_deadline().is_none());
        assert!(presenter
            .damage
            .as_ref()
            .unwrap()
            .cells
            .iter()
            .all(Option::is_none));
    }

    #[test]
    fn damage_fade_restores_wide_clusters_without_feedback() {
        let mut presenter = ScreenPresenter::default();
        let mut canvas = frame(&["a漢e\u{301}"], 4, 1);
        let before = canvas.row(0).to_vec();
        let generation = canvas.generation();
        presenter.cycle_damage();
        presenter.present(&mut Vec::new(), &mut canvas).unwrap();
        // A real follow-up present reads the clock. Keep its age independent
        // of scheduler load while explicit ticks below drive test time.
        let future = Instant::now() + Duration::from_secs(3600);
        for slot in &mut presenter.damage.as_mut().unwrap().cells {
            slot.as_mut().unwrap().started = future;
        }
        let stamps: Vec<_> = presenter
            .damage
            .as_ref()
            .unwrap()
            .cells
            .iter()
            .map(|slot| slot.unwrap().started)
            .collect();
        let serial = presenter.presented_serial();
        let mut output = Vec::new();
        presenter
            .tick_damage(&mut output, stamps[0] + DAMAGE_STEP)
            .unwrap();
        assert!(output.is_empty(), "no intermediate fade output");
        assert_eq!(
            presenter.presented_serial(),
            serial,
            "tints publish no cell authority"
        );
        assert_eq!(canvas.row(0), before);
        assert_eq!(canvas.generation(), generation);
        presenter.present(&mut Vec::new(), &mut canvas).unwrap();
        assert_eq!(
            presenter.last_written().rows,
            0,
            "overlay never enters the differ"
        );
        assert_eq!(
            presenter
                .damage
                .as_ref()
                .unwrap()
                .cells
                .iter()
                .map(|slot| slot.unwrap().started)
                .collect::<Vec<_>>(),
            stamps
        );
        output.clear();
        presenter
            .tick_damage(&mut output, stamps[0] + DAMAGE_FADE)
            .unwrap();
        assert_eq!(plain(&output), "a漢e\u{301}");
        let mut decoded = Canvas::new(4, 1);
        decoded.text(0, 0, std::str::from_utf8(&output).unwrap(), 4);
        assert_eq!(decoded.row_text(0), canvas.row_text(0));
        assert!(decoded
            .row(0)
            .iter()
            .all(|cell| cell.bg == canvas::DEFAULT_COLOR));
        assert!(presenter.damage_deadline().is_none());
        output.clear();
        presenter
            .tick_damage(&mut output, stamps[0] + DAMAGE_FADE * 2)
            .unwrap();
        assert!(output.is_empty(), "the last fade retires its wake-up");
    }

    #[test]
    fn damage_idle_restore_uses_the_accepted_image_during_private_composition() {
        let mut presenter = ScreenPresenter::default();
        let mut canvas = frame(&["\x1b[48;2;20;30;40mOLD"], 3, 1);
        presenter.cycle_damage();
        presenter.present(&mut Vec::new(), &mut canvas).unwrap();
        let at = presenter.damage.as_ref().unwrap().now;
        let accepted = presenter
            .composer
            .as_ref()
            .unwrap()
            .presented_row(0)
            .to_vec();
        canvas.begin_frame(3, 1);
        canvas.text(0, 0, "\x1b[48;2;220;230;240mNEW", 3);
        let mut output = Vec::new();
        presenter
            .tick_damage(&mut output, at + DAMAGE_FADE)
            .unwrap();
        assert_eq!(plain(&output), "OLD");
        let mut restored = Canvas::new(3, 1);
        restored.text(0, 0, std::str::from_utf8(&output).unwrap(), 3);
        for cell in restored.row(0) {
            assert_eq!(restored.palette.rgb_of(cell.bg), Some([20, 30, 40]));
        }
        assert_eq!(canvas.row_text(0), "NEW");
        assert_eq!(
            presenter.composer.as_ref().unwrap().presented_row(0),
            accepted
        );
    }

    #[test]
    fn damage_cluster_fade_replays_untinted_neighbours_without_admitting_damage() {
        let mut presenter = ScreenPresenter::default();
        let mut canvas = frame(&["e\u{301}KEEP"], 5, 1);
        presenter.cycle_damage();
        presenter.present(&mut Vec::new(), &mut canvas).unwrap();
        let overlay = presenter.damage.as_mut().unwrap();
        overlay.cells.fill(None);
        overlay.mark(ov_render::Rect::new(0, 0, 1, 1), DamageKind::Paint);
        overlay.paint(0, &mut Vec::new());
        let at = overlay.now;
        let mut output = Vec::new();
        presenter
            .tick_damage(&mut output, at + DAMAGE_FADE)
            .unwrap();
        assert_eq!(plain(&output), "e\u{301}KEEP");
        let overlay = presenter.damage.as_ref().unwrap();
        assert!(overlay.cells.iter().all(Option::is_none));
        presenter.present(&mut Vec::new(), &mut canvas).unwrap();
        assert_eq!(presenter.last_written().rows, 0);
    }

    #[test]
    fn damage_terminal_invalidation_retires_the_old_fade_deadline() {
        let mut presenter = ScreenPresenter::default();
        let mut canvas = frame(&["old"], 3, 1);
        presenter.cycle_damage();
        presenter.present(&mut Vec::new(), &mut canvas).unwrap();
        assert!(presenter.damage_deadline().is_some());
        presenter.invalidate();
        assert!(presenter.damage_deadline().is_none());
        assert!(presenter
            .damage
            .as_ref()
            .unwrap()
            .cells
            .iter()
            .all(Option::is_none));
        let mut output = Vec::new();
        presenter
            .tick_damage(&mut output, Instant::now() + DAMAGE_FADE)
            .unwrap();
        assert!(output.is_empty());
        presenter.present(&mut output, &mut canvas).unwrap();
        assert!(
            presenter.damage_deadline().is_some(),
            "full retry supplies fresh damage"
        );
    }

    #[test]
    fn damage_off_mid_fade_restores_cells_and_retires_storage() {
        let mut presenter = ScreenPresenter::default();
        let mut canvas = frame(&["abc"], 3, 1);
        presenter.cycle_damage();
        presenter.present(&mut Vec::new(), &mut canvas).unwrap();
        presenter.cycle_damage();
        presenter.cycle_damage();
        assert!(
            presenter.damage_deadline().is_none(),
            "off never registers a timer"
        );
        let mut output = Vec::new();
        presenter.present(&mut output, &mut canvas).unwrap();
        assert_eq!(plain(&output), "abc");
        assert_eq!(presenter.last_written().rows, 0);
        assert!(presenter.damage.is_none());
        let mut decoded = Canvas::new(3, 1);
        decoded.text(0, 0, std::str::from_utf8(&output).unwrap(), 3);
        assert!(decoded
            .row(0)
            .iter()
            .all(|cell| cell.bg == canvas::DEFAULT_COLOR));
    }

    #[test]
    fn damage_restart_only_extends_the_newly_painted_cell() {
        let mut overlay = DamageOverlay::new();
        let canvas = frame(&["ab"], 2, 1);
        overlay.begin(&canvas);
        let start = overlay.now;
        overlay.mark(ov_render::Rect::new(0, 0, 2, 1), DamageKind::Paint);
        overlay.now = start + Duration::from_millis(200);
        overlay.mark(ov_render::Rect::new(1, 0, 1, 1), DamageKind::Paint);
        overlay.now = start + DAMAGE_FADE;
        overlay.encode(&canvas, 0, &mut Vec::new());
        assert!(overlay.cells[0].is_none());
        assert!(overlay.cells[1].is_some());
        overlay.now = start + Duration::from_millis(520);
        overlay.encode(&canvas, 0, &mut Vec::new());
        assert!(overlay.cells.iter().all(Option::is_none));
        assert!(overlay.due.is_none());
    }

    #[test]
    fn damage_disabled_and_warm_enabled_ticks_allocate_nothing() {
        for width in [100, 54] {
            let mut presenter = ScreenPresenter::default();
            let mut canvas = frame(&["stable"], width, 2);
            presenter.present(&mut io::sink(), &mut canvas).unwrap();
            let ((), allocations) = crate::alloc_count::count_allocations(|| {
                for _ in 0..64 {
                    presenter.present(&mut io::sink(), &mut canvas).unwrap();
                    presenter
                        .tick_damage(&mut io::sink(), Instant::now())
                        .unwrap();
                    assert!(presenter.damage_deadline().is_none());
                }
            });
            assert_eq!(allocations, 0);
            presenter.cycle_damage();
            presenter.cycle_damage(); // Warm the worst case: all staged cells.
            canvas.begin_frame(width, 2);
            canvas.text(0, 0, "changed", width);
            presenter.present(&mut io::sink(), &mut canvas).unwrap();
            let ((), allocations) = crate::alloc_count::count_allocations(|| {
                for _ in 0..64 {
                    presenter.present(&mut io::sink(), &mut canvas).unwrap();
                }
            });
            assert_eq!(allocations, 0, "warm enabled frame snapshots");
            let start = presenter.damage.as_ref().unwrap().now;
            let ((), allocations) = crate::alloc_count::count_allocations(|| {
                for step in 1..=8 {
                    presenter
                        .tick_damage(&mut io::sink(), start + DAMAGE_STEP * step)
                        .unwrap();
                }
            });
            assert_eq!(allocations, 0);
            assert!(presenter.damage_deadline().is_none());
        }
    }

    #[test]
    fn damage_idle_output_stops_after_full_resize_damage() {
        for mode in [DamageMode::Differ, DamageMode::Compositor] {
            let mut presenter = ScreenPresenter::default();
            presenter.cycle_damage();
            if mode == DamageMode::Compositor {
                presenter.cycle_damage();
            }
            for width in [100, 54, 100, 54] {
                presenter.invalidate();
                let mut canvas = frame(&["cards list"], width, 29);
                presenter.present(&mut io::sink(), &mut canvas).unwrap();
                let at = presenter.damage.as_ref().unwrap().now;
                let serial = presenter.presented_serial();
                let modeline = 27;
                assert!(presenter
                    .damage
                    .as_ref()
                    .unwrap()
                    .cells
                    .iter()
                    .enumerate()
                    .all(|(index, tint)| tint.is_none() || index / width == modeline));
                let mut restores = 0;
                for step in 1..=32 {
                    let mut output = Vec::new();
                    presenter
                        .tick_damage(&mut output, at + DAMAGE_STEP * step)
                        .unwrap();
                    assert!(output.len() <= width + 256, "only modeline restoration");
                    restores += usize::from(!output.is_empty());
                }
                assert_eq!(restores, 1, "one restore, no fade stream");
                assert!(presenter.damage_deadline().is_none());
                let mut output = Vec::new();
                for step in 33..=96 {
                    presenter
                        .tick_damage(&mut output, at + DAMAGE_STEP * step)
                        .unwrap();
                }
                assert!(output.is_empty(), "settled overlay must be silent");
                assert_eq!(presenter.presented_serial(), serial);
            }
        }
    }

    #[test]
    fn damage_coalesces_neighbouring_cells_and_skips_unchanged_levels() {
        let mut presenter = ScreenPresenter::default();
        let text = "x".repeat(100);
        let mut canvas = frame(&[&text], 100, 1);
        presenter.cycle_damage();
        presenter.present(&mut io::sink(), &mut canvas).unwrap();
        let at = presenter.damage.as_ref().unwrap().now;
        let mut output = Vec::new();
        presenter
            .tick_damage(&mut output, at + DAMAGE_FADE)
            .unwrap();
        assert_eq!(plain(&output), text);
        assert!(
            output.len() < 256,
            "one styled run, not a style/CUP per cell"
        );
        output.clear();
        presenter
            .tick_damage(&mut output, at + DAMAGE_FADE + Duration::from_millis(1))
            .unwrap();
        assert!(output.is_empty());
    }

    #[test]
    fn damage_byte_budget_defers_work_and_still_retires_every_tint() {
        let mut presenter = ScreenPresenter::default();
        let mut canvas = Canvas::new(54, 100);
        let row = "\x1b[48;2;20;30;40ma\x1b[48;2;50;60;70mb".repeat(27);
        for y in 0..100 {
            canvas.text(y, 0, &row, 54);
        }
        presenter.cycle_damage();
        presenter.present(&mut io::sink(), &mut canvas).unwrap();
        let at = presenter.damage.as_ref().unwrap().now;
        let mut writes = 0;
        for step in 1..=64 {
            let mut output = Vec::new();
            presenter
                .tick_damage(&mut output, at + DAMAGE_STEP * step)
                .unwrap();
            assert!(output.len() <= DAMAGE_BYTE_LIMIT);
            writes += usize::from(!output.is_empty());
        }
        assert!(writes > 0);
        assert!(presenter.damage_deadline().is_none());
        assert!(presenter
            .damage
            .as_ref()
            .unwrap()
            .cells
            .iter()
            .all(Option::is_none));
    }

    #[test]
    fn damage_quarter_screen_budget_uses_only_the_full_repaint_indicator() {
        let canvas = Canvas::new(20, 8);
        for mode in [DamageMode::Differ, DamageMode::Compositor] {
            let mut overlay = DamageOverlay::new();
            overlay.mode = mode;
            overlay.begin(&canvas);
            if mode == DamageMode::Differ {
                overlay.written(0, 0, 20);
                overlay.written(1, 0, 20);
                assert!(!overlay.full_repaint);
                overlay.written(2, 0, 1);
            } else {
                overlay.staged_damage(&canvas, &[ov_render::Rect::new(0, 0, 20, 3)]);
            }
            assert!(overlay.full_repaint);
            overlay.encode(&canvas, 0, &mut Vec::new());
            assert!(overlay
                .cells
                .iter()
                .enumerate()
                .all(|(index, tint)| tint.is_none() || index / 20 == 6));
        }
    }

    #[test]
    fn damage_slow_flush_suppresses_new_overlay_writes() {
        let mut presenter = ScreenPresenter::default();
        let mut canvas = frame(&["body"], 20, 8);
        presenter.present(&mut io::sink(), &mut canvas).unwrap();
        presenter.cycle_damage();
        presenter.damage.as_mut().unwrap().last_flush_slow = true;
        canvas.text(0, 0, "Body", 4);
        presenter.present(&mut io::sink(), &mut canvas).unwrap();
        assert!(presenter.damage_deadline().is_none());
        assert!(presenter
            .damage
            .as_ref()
            .unwrap()
            .cells
            .iter()
            .all(Option::is_none));
    }

    #[test]
    fn damage_backpressure_defers_a_tick_without_writing() {
        let (_master, mut output) = terminal_pair(54, 1);
        // A full nonblocking PTY can become writable as its kernel worker
        // moves queued bytes. Hold readiness fixed, rather than racing it.
        output.decoration_ready_override = Some(false);
        assert!(!output.decoration_ready());
        let mut presenter = ScreenPresenter::default();
        let mut canvas = frame(&["backpressure"], 54, 1);
        presenter.cycle_damage();
        presenter.present(&mut io::sink(), &mut canvas).unwrap();
        let now = presenter.damage_deadline().unwrap();
        presenter.bytes.clear();
        presenter
            .tick_damage_on_screen(
                &mut output,
                now,
                ScreenSize {
                    width: 54,
                    height: 1,
                },
            )
            .unwrap();
        assert_eq!(presenter.damage_deadline(), Some(now + DAMAGE_STEP));
        assert!(presenter.bytes.is_empty(), "blocked ticks encode no output");
        let Transport::Tty(tty) = &output.transport else {
            unreachable!()
        };
        assert!(tty.borrow().buffer().is_empty());
        assert!(presenter
            .damage
            .as_ref()
            .unwrap()
            .cells
            .iter()
            .any(Option::is_some));

        // With the same accepted image, becoming ready must restore the tint
        // and retire the deadline. Advance the supplied clock, without sleeping.
        output.decoration_ready_override = Some(true);
        presenter
            .tick_damage_on_screen(
                &mut output,
                now + DAMAGE_STEP,
                ScreenSize {
                    width: 54,
                    height: 1,
                },
            )
            .unwrap();
        assert!(presenter.damage_deadline().is_none());
        assert!(!presenter.bytes.is_empty(), "ready ticks restore the image");
        assert!(presenter
            .damage
            .as_ref()
            .unwrap()
            .cells
            .iter()
            .all(Option::is_none));
    }

    #[test]
    fn shifted_damage_hook_keeps_newly_painted_gap_red() {
        let mut presenter = ScreenPresenter::default();
        let mut canvas = frame(&["rows"], 8, 4);
        presenter.cycle_damage();
        presenter.present(&mut Vec::new(), &mut canvas).unwrap();
        presenter.damage.as_mut().unwrap().begin(&canvas);
        presenter.record_shifted_damage(ov_render::Rect::new(0, 0, 4, 1));
        let overlay = presenter.damage.as_mut().unwrap();
        overlay.written(0, 0, 1);
        assert!(matches!(overlay.cells[0].unwrap().kind, DamageKind::Paint));
        assert!(overlay.cells[1..4]
            .iter()
            .all(|slot| matches!(slot.unwrap().kind, DamageKind::Shift)));
    }

    fn contains(output: &[u8], part: &[u8]) -> bool {
        output.windows(part.len()).any(|window| window == part)
    }

    #[test]
    fn presentation_authority_advances_only_after_successful_writes() {
        struct Disconnected;
        impl Write for Disconnected {
            fn write(&mut self, _bytes: &[u8]) -> io::Result<usize> {
                Err(io::Error::other("disconnected"))
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let mut presenter = ScreenPresenter::default();
        assert_eq!(presenter.presented_serial(), None);
        present(&mut presenter, frame(&["body"], 20, 4));
        let first = presenter.presented_serial().unwrap();
        // An unchanged body or an echo-only update still has complete authority.
        present(&mut presenter, frame(&["body"], 20, 4));
        assert_eq!(presenter.presented_serial(), Some(first + 1));
        assert!(presenter
            .present(&mut Disconnected, &mut frame(&["new body"], 20, 4))
            .is_err());
        assert_eq!(presenter.presented_serial(), None);
        present(&mut presenter, frame(&["new body"], 20, 4));
        assert_eq!(presenter.presented_serial(), Some(first + 2));
        presenter.invalidate();
        assert_eq!(presenter.presented_serial(), None);
    }

    #[test]
    fn observed_boundaries_surround_the_actual_successful_transport() {
        use std::cell::Cell;
        struct ObservedOutput<'a> {
            encoded: &'a Cell<bool>,
            flushed: &'a Cell<bool>,
            flush_called: &'a Cell<bool>,
            fail_flush: bool,
        }
        impl Write for ObservedOutput<'_> {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                assert!(self.encoded.get(), "encoded boundary must precede write");
                assert!(!self.flushed.get(), "successful flush is still pending");
                Ok(bytes.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                assert!(self.encoded.get());
                assert!(!self.flushed.get());
                self.flush_called.set(true);
                if self.fail_flush {
                    Err(io::Error::other("injected flush failure"))
                } else {
                    Ok(())
                }
            }
        }
        for fail_flush in [false, true] {
            let encoded = Cell::new(false);
            let flushed = Cell::new(false);
            let flush_called = Cell::new(false);
            let mut output = ObservedOutput {
                encoded: &encoded,
                flushed: &flushed,
                flush_called: &flush_called,
                fail_flush,
            };
            let mut presenter = ScreenPresenter::default();
            let mut canvas = frame(&["body"], 20, 4);
            canvas.set_cursor(Some((1, 0)));
            let result =
                presenter.present_observed(&mut output, &mut canvas, |event| match event {
                    PresentationEvent::Encoded => {
                        assert!(!encoded.replace(true));
                    }
                    PresentationEvent::Flushed { changed } => {
                        assert!(flush_called.get());
                        assert!(changed);
                        assert!(!flushed.replace(true));
                    }
                });
            assert_eq!(result.is_err(), fail_flush);
            assert!(encoded.get());
            assert_eq!(flushed.get(), !fail_flush);
        }
    }

    #[test]
    fn dirty_rows_never_move_a_visible_paint_cursor_even_with_split_delivery() {
        // Deliberately ignore synchronized-update support: SSH/tmux delivery
        // may expose any prefix. Feed individual bytes, retaining only a CSI
        // parser's state, and require every painting CUP to run while hidden.
        fn check(bytes: &[u8], mut visible: bool, final_visible: bool) {
            let mut sequence = Vec::new();
            let mut synchronized = false;
            let mut moves = 0;
            for &byte in bytes {
                if sequence.is_empty() {
                    if byte == 0x1b {
                        sequence.push(byte);
                    }
                    continue;
                }
                sequence.push(byte);
                if sequence.len() < 3 || !(0x40..=0x7e).contains(&byte) {
                    continue;
                }
                match sequence.as_slice() {
                    b"\x1b[?2026h" => synchronized = true,
                    b"\x1b[?2026l" => synchronized = false,
                    b"\x1b[?25l" => {
                        assert!(synchronized);
                        visible = false;
                    }
                    b"\x1b[?25h" => {
                        assert!(synchronized);
                        visible = true;
                    }
                    _ if byte == b'H' => {
                        assert!(synchronized);
                        assert!(!visible, "painting CUP exposed a visible cursor");
                        moves += 1;
                    }
                    _ => {}
                }
                sequence.clear();
            }
            assert!(moves > 0);
            assert!(!synchronized);
            assert_eq!(visible, final_visible);
        }
        for inline in [false, true] {
            let mut presenter = ScreenPresenter::default();
            presenter.set_region(if inline { 8 } else { 0 }, inline);
            let at = |text: &str, cursor| {
                let mut canvas = frame(&[text, "second row"], 20, 4);
                canvas.set_cursor(cursor);
                canvas
            };
            check(
                &present(&mut presenter, at("first row", Some((2, 1)))),
                true,
                true,
            );
            // Both an old and a new highlight row can change without scrolling.
            let dirty = present(&mut presenter, at("changed row", Some((4, 1))));
            check(&dirty, true, true);
            assert_eq!(
                dirty
                    .windows(b"\x1b[?25l".len())
                    .filter(|s| *s == b"\x1b[?25l")
                    .count(),
                1
            );
            // An isolated point move has no painting cursor to hide.
            let cursor_only = present(&mut presenter, at("changed row", Some((6, 1))));
            assert!(!contains(&cursor_only, b"\x1b[?25l"));
            assert!(contains(&cursor_only, b"\x1b[?25h"));
            check(
                &present(&mut presenter, at("hidden point", None)),
                true,
                false,
            );
            check(
                &present(&mut presenter, at("still hidden", None)),
                false,
                false,
            );
        }
    }

    #[test]
    fn dirty_frames_submit_cursor_and_damage_together_without_warm_allocations() {
        struct CountWrites {
            writes: usize,
            flushes: usize,
        }
        impl Write for CountWrites {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                self.writes += 1;
                // Visibility is changed only inside the complete update.
                assert!(bytes.starts_with(b"\x1b[?2026h"));
                assert!(bytes.ends_with(b"\x1b[?2026l"));
                let hide = bytes.windows(6).position(|s| s == b"\x1b[?25l").unwrap();
                let show = bytes.windows(6).position(|s| s == b"\x1b[?25h").unwrap();
                assert!(hide < show);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                self.flushes += 1;
                Ok(())
            }
        }
        for inline in [false, true] {
            let mut presenter = ScreenPresenter::default();
            presenter.set_region(if inline { 8 } else { 0 }, inline);
            let mut canvas = Canvas::new(54, 30);
            let mut output = CountWrites {
                writes: 0,
                flushes: 0,
            };
            let draw = |canvas: &mut Canvas, row| {
                canvas.begin_frame(54, 30);
                for line in 0..28 {
                    canvas.text(line, 0, "ordinary buffer contents", 54);
                }
                canvas.text(row, 0, "changed current row", 54);
                canvas.set_cursor(Some((4, row)));
            };
            // Warm both dirty row alternatives and the full encoded buffer.
            for row in [1, 2, 1] {
                draw(&mut canvas, row);
                presenter.present(&mut output, &mut canvas).unwrap();
            }
            let ((), allocations) = crate::alloc_count::count_allocations(|| {
                for row in [2, 1, 2, 1] {
                    draw(&mut canvas, row);
                    presenter.present(&mut output, &mut canvas).unwrap();
                }
            });
            assert_eq!(allocations, 0);
            assert_eq!((output.writes, output.flushes), (7, 7));
        }
    }

    #[test]
    fn failed_paint_after_hiding_cursor_retries_a_complete_frame() {
        #[derive(Default)]
        struct FailAfterHide {
            bytes: Vec<u8>,
        }
        impl Write for FailAfterHide {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                if self.bytes.ends_with(b"\x1b[?25l") {
                    return Err(io::Error::other("disconnected after hiding cursor"));
                }
                let end = bytes
                    .windows(6)
                    .position(|part| part == b"\x1b[?25l")
                    .map_or(bytes.len(), |start| start + 6);
                self.bytes.extend_from_slice(&bytes[..end]);
                Ok(end)
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let mut presenter = ScreenPresenter::default();
        let at = |text| {
            let mut canvas = frame(&[text], 20, 4);
            canvas.set_cursor(Some((2, 0)));
            canvas
        };
        present(&mut presenter, at("original body"));
        let mut output = FailAfterHide::default();
        assert!(presenter
            .present(&mut output, &mut at("changed body"))
            .is_err());
        assert!(output.bytes.ends_with(b"\x1b[?25l"));
        assert!(!presenter.cursor_known);
        assert_eq!(presenter.presented_serial(), None);
        let recovered = present(&mut presenter, at("changed body"));
        assert!(contains(&recovered, b"changed body"));
        assert!(contains(&recovered, b"\x1b[1;3H\x1b[?25h"));
        assert!(presenter.cursor_known);
        assert!(presenter.presented_serial().is_some());
    }

    #[test]
    fn cursor_motion_commits_with_the_frame_and_retries_after_failed_flush() {
        struct FailedFlush;
        impl Write for FailedFlush {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                Ok(bytes.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Err(io::Error::other("disconnected"))
            }
        }
        let frame_at = |column| {
            let mut canvas = frame(&["header", "a界é body"], 20, 4);
            canvas.set_cursor(Some((column, 1)));
            canvas
        };
        let mut presenter = ScreenPresenter::default();
        let first = present(&mut presenter, frame_at(1));
        assert!(contains(&first, b"\x1b[2;2H\x1b[?25h"));
        assert_eq!(presenter.cursor, Some((1, 1)));
        // Cursor-only movement emits no body cells and retains its viewport cell.
        let moved = present(&mut presenter, frame_at(4));
        assert!(!contains(&moved, "body".as_bytes()));
        assert!(contains(&moved, b"\x1b[2;5H\x1b[?25h"));
        assert_eq!(presenter.cursor, Some((4, 1)));
        assert!(!contains(
            &present(&mut presenter, frame_at(4)),
            b"\x1b[?25h"
        ));
        let mut rejected = frame_at(6);
        assert!(presenter.present(&mut FailedFlush, &mut rejected).is_err());
        assert!(!presenter.cursor_known);
        assert_eq!(presenter.cursor, Some((4, 1)));
        let recovered = present(&mut presenter, frame_at(6));
        assert!(contains(&recovered, b"body"));
        assert!(contains(&recovered, b"\x1b[2;7H\x1b[?25h"));
        assert_eq!(presenter.cursor, Some((6, 1)));
        let hidden = present(&mut presenter, frame(&["header", "a界é body"], 20, 4));
        assert!(contains(&hidden, b"\x1b[?25l"));
        assert_eq!(presenter.cursor, None);
    }

    #[test]
    fn warm_cursor_motion_does_not_allocate() {
        for inline in [false, true] {
            let mut canvas = frame(&["header", "cursor movement"], 20, 4);
            let mut presenter = ScreenPresenter::default();
            presenter.set_region(if inline { 8 } else { 0 }, inline);
            let mut output = Vec::with_capacity(4096);
            for _ in 0..2 {
                canvas.begin_frame(20, 4);
                canvas.text(1, 0, "cursor movement", 20);
                canvas.set_cursor(Some((1, 1)));
                output.clear();
                presenter.present(&mut output, &mut canvas).unwrap();
            }
            let ((), allocations) = crate::alloc_count::count_allocations(|| {
                for column in 0..20 {
                    canvas.begin_frame(20, 4);
                    canvas.text(1, 0, "cursor movement", 20);
                    canvas.set_cursor(Some((column, 1)));
                    output.clear();
                    presenter.present(&mut output, &mut canvas).unwrap();
                }
            });
            assert_eq!(allocations, 0);
        }
    }

    #[test]
    fn only_changed_cells_reach_the_terminal() {
        let mut presenter = ScreenPresenter::default();
        let canvas = || frame(&["header", "body", "footer"], 10, 4);
        let output = present(&mut presenter, canvas());
        assert!(contains(&output, b"\x1b[2J"));
        assert!(contains(&output, b"header") && contains(&output, b"footer"));
        let output = present(&mut presenter, canvas());
        assert!(!contains(&output, b"\x1b[2J"));
        assert!(!contains(&output, b"header") && !contains(&output, b"body"));
        let changed = frame(&["header", "bodY", "footer"], 10, 4);
        let output = present(&mut presenter, changed);
        assert!(
            contains(&output, b"\x1b[2;4H\x1b[0mY"),
            "{:?}",
            String::from_utf8_lossy(&output)
        );
        assert!(!contains(&output, b"header"));
        // A new size repaints every row without clearing the screen.
        let wider = frame(&["header", "bodY", "footer"], 11, 4);
        let output = present(&mut presenter, wider);
        assert!(!contains(&output, b"\x1b[2J"));
        assert!(contains(&output, b"header") && contains(&output, b"footer"));
    }

    #[test]
    fn escapes_in_text_never_reach_the_terminal() {
        let mut presenter = ScreenPresenter::default();
        let canvas = frame(
            &[
                "evil\x1b]2;PWNED\x07name",
                "\x1b[31mbody\x1b[6n\x1b[0m",
                "modeline\u{9b}2J",
            ],
            40,
            4,
        );
        let output = present(&mut presenter, canvas);
        assert!(!contains(&output, b"\x1b]"));
        assert!(!output.contains(&0x07));
        assert!(!contains(&output, b"\xc2\x9b"));
        assert!(!contains(&output, b"\x1b[6n"));
        assert!(contains(&output, b"evilname"));
        assert!(contains(&output, b"modeline2J"));
        assert!(contains(&output, b"\x1b[0m\x1b[38;5;1mbody"));
    }

    #[test]
    fn invalidating_presenter_repaints_unchanged_rows_after_terminal_reset() {
        let mut presenter = ScreenPresenter::default();
        let canvas = || frame(&["header", "body", "modeline"], 20, 4);
        present(&mut presenter, canvas());
        assert!(!contains(&present(&mut presenter, canvas()), b"body"));
        presenter.invalidate();
        let output = present(&mut presenter, canvas());
        assert!(contains(&output, b"\x1b[2J"));
        assert!(contains(&output, b"body"));
    }

    #[test]
    fn trailing_blanks_become_one_erase_and_cluster_rows_are_written_whole() {
        let mut presenter = ScreenPresenter::default();
        present(&mut presenter, frame(&["abc", "x❤\u{fe0f}yz"], 40, 3));
        let output = present(&mut presenter, frame(&["abC", "x❤\u{fe0f}yZ"], 40, 3));
        let text = String::from_utf8_lossy(&output);
        assert!(text.contains("\x1b[1;3H\x1b[0mC"), "{text:?}");
        // The row with a cluster starts at its first column.
        assert!(
            text.contains("\x1b[2;1H\x1b[0mx❤\u{fe0f}yZ\x1b[0m\x1b[K"),
            "{text:?}"
        );
        assert!(!text.contains("  "));
    }

    #[test]
    fn an_unchanged_cluster_row_emits_nothing() {
        let mut presenter = ScreenPresenter::default();
        let rows = ["x❤\u{fe0f}y e\u{301}", "plain"];
        present(&mut presenter, frame(&rows, 20, 3));
        let output = present(&mut presenter, frame(&rows, 20, 3));
        assert!(
            !contains(&output, "❤".as_bytes()),
            "{:?}",
            String::from_utf8_lossy(&output)
        );
        assert!(!contains(&output, b"plain"));
    }

    #[test]
    fn a_filled_emoji_row_never_writes_past_the_terminal_width() {
        use unicode_width::UnicodeWidthStr;
        let mut presenter = ScreenPresenter::default();
        let hearts = "// ".to_owned() + &"❤\u{fe0f}".repeat(20);
        let mut canvas = frame(&[hearts.as_str(), "fn x() {}"], 30, 3);
        canvas.fill_background(0, 0, 29, [38, 38, 38]);
        let output = present(&mut presenter, canvas);
        let text = String::from_utf8(output).unwrap();
        assert!(text.contains("\x1b[?7l") && text.contains("\x1b[?7h"));
        // Row 1 is everything between its cursor move and the next one.
        let row = text.split("\x1b[1;1H").nth(1).unwrap();
        let row = row.split("\x1b[2;1H").next().unwrap();
        let shown = ov_text::strip_ansi(row);
        assert!(shown.width() <= 30, "{} columns: {shown:?}", shown.width());
        assert!(text.contains("fn x() {}"));
    }

    #[test]
    fn wide_glyph_changes_rewrite_the_whole_glyph() {
        let mut presenter = ScreenPresenter::default();
        present(&mut presenter, frame(&["a漢b"], 10, 2));
        let output = present(&mut presenter, frame(&["a字b"], 10, 2));
        let text = String::from_utf8_lossy(&output);
        assert!(text.contains("\x1b[1;2H\x1b[0m字"), "{text:?}");
    }

    #[derive(Default)]
    struct CountingOutput {
        bytes: Vec<u8>,
        writes: usize,
        flushes: usize,
    }
    impl Write for CountingOutput {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.writes += 1;
            self.bytes.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            self.flushes += 1;
            Ok(())
        }
    }

    fn count(output: &[u8], part: &str) -> usize {
        let part = part.as_bytes();
        output.windows(part.len()).filter(|w| *w == part).count()
    }

    #[test]
    fn terminal_pointer_hint_changes_only_with_hover_state() {
        for tmux in [false, true] {
            let mut presenter = ScreenPresenter::with_tmux(tmux);
            let mut canvas = Canvas::default();
            let mut frames = Vec::new();
            for hand in [true, true, false, false] {
                canvas.begin_frame(10, 2);
                canvas.text(0, 0, "link", 10);
                presenter.set_pointer_shape(hand);
                let mut output = CountingOutput::default();
                presenter.present(&mut output, &mut canvas).unwrap();
                assert_eq!((output.writes, output.flushes), (1, 1));
                frames.push(output.bytes);
            }
            let on = pointer_shape_sequence(true, tmux);
            let off = pointer_shape_sequence(false, tmux);
            assert_eq!(count(&frames[0], on), 1);
            assert_eq!(count(&frames[1], on) + count(&frames[1], off), 0);
            assert_eq!(count(&frames[2], off), 1);
            assert_eq!(count(&frames[3], on) + count(&frames[3], off), 0);
            // The sequence sits inside the synchronized update.
            for (frame, sequence) in [(&frames[0], on), (&frames[2], off)] {
                let text = String::from_utf8_lossy(frame);
                let at = text.find(sequence).unwrap();
                assert!(text.find("\x1b[?2026h").unwrap() < at);
                assert!(at < text.rfind("\x1b[?2026l").unwrap());
                assert!(text.ends_with("\x1b[?2026l"));
            }
        }
        assert_eq!(
            pointer_shape_sequence(true, true),
            "\x1bPtmux;\x1b\x1b]22;pointer\x1b\x1b\\\x1b\\"
        );
        assert_eq!(pointer_shape_sequence(true, false), "\x1b]22;pointer\x1b\\");
    }

    #[test]
    fn a_pointer_change_allocates_nothing() {
        let mut presenter = ScreenPresenter::with_tmux(true);
        let mut canvas = Canvas::default();
        let mut output = CountingOutput::default();
        let mut frame = |presenter: &mut ScreenPresenter, hand: bool| {
            canvas.begin_frame(10, 2);
            canvas.text(0, 0, "link", 10);
            presenter.set_pointer_shape(hand);
            output.bytes.clear();
            presenter.present(&mut output, &mut canvas).unwrap();
        };
        for hand in [true, false, true] {
            frame(&mut presenter, hand);
        }
        let ((), allocations) = crate::alloc_count::count_allocations(|| {
            for hand in [false, true, false] {
                frame(&mut presenter, hand);
            }
        });
        assert_eq!(allocations, 0);
    }
}
