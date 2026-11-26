//! The survey writer: the one guarded owner of file edits (window plan,
//! `decision-survey-writes` and `decision-effect-file-edit-prompt`). A
//! native command answers with a [`FileEdit`] (survey mode's answers,
//! [`crate::document::mode::survey`]); the writer saves it through a guarded write on
//! its worker, reloads the buffer and lands on the edit's landing, while
//! commands that read the edited text wait in its queue. It also opens a
//! native command's prompt and checks, when the prompt is accepted, that
//! the window still shows what the command saw.
//!
//! Filesystem operations run on the writer's worker. The event loop collects
//! only a pending pipeline; an idle frame checks optional state fields.

use super::buffer_store::BufferId;
use crate::retirement::Retired;

use super::keymap::{Command, Mode};
use super::quit_wait::PendingSave;
use super::text_prompt::{Purpose, TextPrompt};
use super::*;
use crate::resource::ResourceData;
use pere_core::command_effect::{FileEdit, Prompt};

/// Replace the file at `path` with `text`, provided its bytes on disk are
/// still `expected` (the buffer's source). The new text goes to a temporary
/// file in the same directory, with the original's permissions, and is
/// renamed over it, so a reader never sees half a file.
pub(super) fn write_guarded(
    permit: &WorkerPermit,
    path: &Path,
    expected: &[u8],
    text: &str,
) -> Result<(), String> {
    write_guarded_with(permit, path, expected, text, |_| Ok(()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WriteStep {
    Create,
    Write,
    Sync,
    Replace,
}

fn write_guarded_with(
    permit: &WorkerPermit,
    path: &Path,
    expected: &[u8],
    text: &str,
    mut step: impl FnMut(WriteStep) -> io::Result<()>,
) -> Result<(), String> {
    permit.check()?;
    let target = std::fs::canonicalize(path).map_err(|error| format!("Cannot save: {error}"))?;
    let compare = || -> Result<(), String> {
        let on_disk = std::fs::read(&target).map_err(|error| format!("Cannot save: {error}"))?;
        if on_disk != expected {
            return Err("File changed on disk; C-l reloads it before answering".to_owned());
        }
        Ok(())
    };
    compare()?;
    let permissions = std::fs::metadata(&target)
        .map_err(|error| format!("Cannot save: {error}"))?
        .permissions();
    let directory = target.parent().unwrap_or(Path::new("."));
    let name = target
        .file_name()
        .map_or_else(|| "survey".into(), |name| name.to_string_lossy());
    let temporary = directory.join(format!(".{name}.pere-survey-{}", std::process::id()));
    // Only a successfully created temporary belongs to this attempt.
    step(WriteStep::Create).map_err(|error| format!("Cannot save: {error}"))?;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .map_err(|error| format!("Cannot save: {error}"))?;
    let written = (|| -> Result<(), String> {
        use std::io::Write;
        let io_error = |error| format!("Cannot save: {error}");
        step(WriteStep::Write).map_err(io_error)?;
        file.write_all(text.as_bytes()).map_err(io_error)?;
        file.set_permissions(permissions).map_err(io_error)?;
        step(WriteStep::Sync).map_err(io_error)?;
        file.sync_all().map_err(io_error)?;
        step(WriteStep::Replace).map_err(io_error)?;
        permit.check()?;
        compare()?;
        std::fs::rename(&temporary, &target).map_err(io_error)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    written
}

#[derive(Clone)]
struct Origin {
    buffer: Option<BufferId>,
    window: window::WindowRef,
    resource: Arc<ResourceData>,
    mode: &'static pere_core::mode::MajorMode,
    identity: Option<super::buffer_store::IdentityWitness>,
    /// The minor mode of the command that started the pipeline, which must
    /// still be on in the buffer.
    owner: Option<Mode>,
}
impl Origin {
    fn capture(nav: &Navigation, owner: Option<Mode>) -> Self {
        Self {
            buffer: nav.selected_id,
            window: nav.selected_window_ref(),
            resource: nav.app.buffer.resource().clone(),
            mode: nav.app.buffer.major_mode(),
            identity: nav
                .displayed_identity
                .as_ref()
                .map(|identity| identity.witness()),
            owner,
        }
    }
    fn matches(&self, nav: &Navigation) -> bool {
        self.buffer == nav.selected_id
            && self.window == nav.selected_window_ref()
            && nav.source_view.is_none()
            && self.owner_on(nav)
            && std::ptr::eq(self.mode, nav.app.buffer.major_mode())
            && Arc::ptr_eq(&self.resource, nav.app.buffer.resource())
            && match (&self.identity, &nav.displayed_identity) {
                (Some(witness), Some(identity)) => witness.matches(identity),
                (None, None) => true,
                _ => false,
            }
    }
    fn owner_on(&self, nav: &Navigation) -> bool {
        self.owner
            .is_none_or(|owner| nav.buffer_minor_modes().contains(owner))
    }
}

struct WritePending {
    landing: Landing,
    // The commit acknowledgement is separate from WorkerJob's deadline result:
    // a timed-out poll must never forget an in-progress filesystem replacement.
    _job: WorkerJob<()>,
    result: crate::worker::UiReceiver<(Result<(), String>, Option<crate::resource::FileStamp>)>,
}
impl WritePending {
    fn spawn(
        landing: Landing,
        work: impl FnOnce(&WorkerPermit) -> (Result<(), String>, Option<crate::resource::FileStamp>)
        + Send
        + 'static,
    ) -> Self {
        let (send, result) = crate::worker::ui_channel(crate::wake::WORKER_RESULTS);
        let job = WorkerJob::spawn_waking("Survey save", move |permit| {
            let outcome = work(permit);
            let _ = send.publish(outcome);
            Ok(())
        });
        Self {
            landing,
            _job: job,
            result,
        }
    }
}

/// The session's file writer state: the single write/reload pipeline, the
/// prompt it waits for and its ordered commands.
#[derive(Default)]
pub(in crate::tui) struct SurveyState {
    landing: Option<Landing>,
    writing: Option<WritePending>,
    origin: Option<Origin>,
    prompt_origin: Option<Origin>,
    /// A save failed since the quit wait last asked.
    quit_failure: bool,
    replaying: bool,
    retained_notice: Option<String>,
    diagnostic: Option<String>,
    discarded: Discarded,
    /// Commands that read the edited text, typed while a write, its reload
    /// or a prompt was in flight, run in order once it lands, so quick
    /// answers are not lost.
    queued: std::collections::VecDeque<Command>,
}

#[derive(Default)]
struct Discarded {
    answers: usize,
    commands: usize,
}

/// Maximum commands kept while a write or reload is in flight.
const MAX_QUEUED: usize = 32;

/// Where point goes once the buffer shows the text a write saved.
struct Landing {
    origin: Origin,
    /// The resource the write replaced: still displayed means the reload
    /// has not landed (or was cancelled by input). It and the written text
    /// are released on a worker, as the replaced bulk text they are.
    before: Retired<Arc<crate::resource::ResourceData>>,
    text: Retired<Arc<str>>,
    /// The edit's landing, a byte of the written text.
    target: usize,
    retries: u8,
    /// What the echo area says once the new text is shown.
    message: String,
}

/// Whether the buffer on screen shows a whole file as written, and whether
/// the writer may replace that file.
#[derive(Default)]
pub(super) struct Support {
    pub whole_file: bool,
    pub file_edit: bool,
}
impl Support {
    fn for_document(
        mode: &'static pere_core::mode::MajorMode,
        document: &OutlineDocument,
        resource: &Arc<ResourceData>,
    ) -> Self {
        let whole_file = !mode.is_special() && document.copies_whole_resource(resource);
        Self {
            whole_file,
            file_edit: whole_file
                && resource.revision.is_none()
                && resource.authority.is_none()
                && resource.backing_path.is_some(),
        }
    }
}
pub(super) fn support(nav: &Navigation) -> Support {
    if nav.source_view.is_some() {
        return Support::default();
    }
    Support::for_document(
        nav.app.buffer.major_mode(),
        nav.app.buffer.prepared_document(),
        nav.app.buffer.resource(),
    )
}

/// The resource of the buffer on screen and its text, when the prepared
/// text is that file (no includes or projection), so source bytes and
/// prepared positions agree.
fn whole_file(app: &App) -> Result<Arc<ResourceData>, String> {
    let resource = app.buffer.resource().clone();
    let source = resource
        .text()
        .map_err(|_| "Saving needs UTF-8 text".to_owned())?;
    if &**app.buffer.prepared_document() != source {
        return Err("Saving needs a file without includes".to_owned());
    }
    Ok(resource)
}

/// The resource's text; [`whole_file`] has checked it is UTF-8.
fn text_of(resource: &ResourceData) -> &str {
    resource.text().unwrap_or_default()
}

/// A window's buffer-local minor-mode lighter and what it was computed
/// for: the modes on and the buffer's resource.
#[derive(Default)]
pub(in crate::tui) struct Lighter {
    key: Option<(keymap::EnabledModes, usize)>,
    pub(in crate::tui) text: Option<String>,
}

/// Keep the modeline lighter of the window in step with its buffer-local
/// modes and the buffer's text: the lighter of the first mode on that has
/// one ([`pere_core::mode::MinorMode::lighter`]), from the file's text.
/// Recomputed only when the buffer, its text or its modes change, so an
/// unchanged frame pays two comparisons.
pub(super) fn refresh_lighter(nav: &mut Navigation) {
    let modes = nav.buffer_minor_modes();
    let key = (modes, Arc::as_ptr(nav.app.buffer.resource()) as usize);
    if nav.app.buffer_lighter.key != Some(key) {
        let text = modes.iter().find_map(|mode| {
            let lighter = mode.record().lighter?;
            Some(lighter(
                whole_file(&nav.app).ok().as_deref().map_or("", text_of),
            ))
        });
        nav.app.buffer_lighter = Lighter {
            key: Some(key),
            text,
        };
    }
}

/// Before a command that reads the edited text runs
/// ([`pere_core::command_effect::NativeCommand::waits_for_edits`]): whether
/// it runs now. While a write, its reload, a prompt or earlier queued
/// commands are pending for the window, it joins the queue instead, or is
/// refused when the queue is full or the pending work is another window's.
pub(super) fn admit(nav: &mut Navigation, command: Command) -> bool {
    if !nav.survey.replaying {
        nav.survey.retained_notice = None;
        if !pending(nav) {
            nav.survey.discarded = Discarded::default();
        }
    }
    if !(busy(nav)
        || nav.survey.prompt_origin.is_some()
        || (!nav.survey.queued.is_empty() && !nav.survey.replaying))
    {
        return true;
    }
    if nav
        .survey
        .origin
        .as_ref()
        .is_some_and(|origin| origin.matches(nav))
    {
        if nav.survey.queued.len() < MAX_QUEUED {
            nav.survey.queued.push_back(command);
        } else {
            let notice = "Survey queue full; command refused (32 already queued)".to_owned();
            nav.survey.retained_notice = Some(notice.clone());
            nav.survey.diagnostic = Some(notice.clone());
            nav.echo(notice);
        }
    } else {
        nav.echo("A survey save for another origin is still pending; command refused".to_owned());
    }
    false
}

/// Save `edit` of the buffer on screen, for a command `owner` owns. The
/// applier has checked the edit is [`FileEdit::valid`] for the buffer's
/// command source, a prefix of the whole file this checks it shows, so the
/// edited text is built here once.
pub(super) fn save(nav: &mut Navigation, owner: Option<Mode>, edit: FileEdit) {
    save_with(nav, owner, edit, write_guarded);
}

pub(super) fn save_with(
    nav: &mut Navigation,
    owner: Option<Mode>,
    mut edit: FileEdit,
    writer: impl FnOnce(&WorkerPermit, &Path, &[u8], &str) -> Result<(), String> + Send + 'static,
) {
    if busy(nav) {
        nav.echo("Survey save already pending; answer refused".to_owned());
        return;
    }
    let app = &nav.app;
    let resource = match whole_file(app) {
        Ok(found) => found,
        Err(message) => {
            nav.echo(message);
            return;
        }
    };
    if resource.revision.is_some() || resource.authority.is_some() {
        nav.echo("Survey answers are written only to local files".to_owned());
        return;
    }
    let Some(path) = resource.backing_path.clone() else {
        nav.echo("This buffer has no file to save".to_owned());
        return;
    };
    let body_start = app.buffer.prepared_document().body_range().start;
    if edit.landing < body_start
        || edit
            .replacements
            .iter()
            .any(|replacement| replacement.range.start < body_start)
    {
        nav.echo("Saving needs file body text".to_owned());
        return;
    }
    for replacement in &mut edit.replacements {
        replacement.range.start -= body_start;
        replacement.range.end -= body_start;
    }
    edit.landing -= body_start;
    let origin = Origin::capture(nav, owner);
    let text: Arc<str> = edit.apply_valid(text_of(&resource)).into();
    let landing = Landing {
        origin: origin.clone(),
        before: Retired::new(resource.clone()),
        text: Retired::new(text.clone()),
        target: edit.landing,
        retries: 0,
        message: edit.saved,
    };
    nav.survey.discarded = Discarded::default();
    nav.survey.origin = Some(origin);
    nav.survey.writing = Some(WritePending::spawn(landing, move |permit| {
        let result = writer(permit, &path, text_of(&resource).as_bytes(), &text);
        let stamp = std::fs::metadata(&path)
            .ok()
            .map(|metadata| crate::resource::FileStamp::from_metadata(&metadata));
        (result, stamp)
    }));
    nav.echo("Saving survey answer…".to_owned());
}

/// Open a native command's prompt in the minibuffer: accepting it runs
/// `command` again at the prompt's byte with the text, while the window
/// still shows what the command saw ([`take_prompt_origin`]).
pub(super) fn open_prompt(
    nav: &mut Navigation,
    overlay: &mut Overlay,
    command: Command,
    prompt: Prompt,
) {
    let origin = Origin::capture(nav, command.identity().mode);
    nav.survey.origin = Some(origin.clone());
    nav.survey.prompt_origin = Some(origin);
    TextPrompt::open(nav.selected_view_mut());
    *overlay = Overlay::TextPrompt(TextPrompt::new(
        prompt.label,
        prompt.initial,
        Purpose::Argument {
            command,
            byte: prompt.byte,
        },
    ));
}

/// The minibuffer's text for a command's prompt was accepted: whether the
/// window still shows what the command saw, so it may run with the text.
/// When it does not, queued commands are discarded with a notice.
pub(super) fn take_prompt_origin(nav: &mut Navigation) -> bool {
    let valid = nav
        .survey
        .prompt_origin
        .take()
        .is_some_and(|origin| origin.matches(nav));
    if !valid {
        abort_queue(
            nav,
            "Survey prompt changed",
            Some("Answer not written"),
            false,
        );
    }
    valid
}

/// Reload the buffer through the existing reload path after a write.
pub(super) fn reload(nav: &mut Navigation, size: ScreenSize, pending: &mut Option<PendingVisit>) {
    match nav.reload(size.width, size.height) {
        Some(visit) => nav.settle(visit, Return::Reload, pending),
        None => {
            reload_failed(nav, "reload is unavailable");
        }
    }
}

/// After a reload landed: put point on the write's landing when the buffer
/// now shows the text the writer saved. Collection can then replay the
/// next queued command against that accepted text and landing.
pub(super) fn after_reload(nav: &mut Navigation) {
    let Some(landing) = nav.survey.landing.take() else {
        return;
    };
    if landing.origin.buffer != nav.selected_id
        || landing.origin.window != nav.selected_window_ref()
        || nav.source_view.is_some()
        || !landing.origin.owner_on(nav)
        || !std::ptr::eq(landing.origin.mode, nav.app.buffer.major_mode())
        || nav.app.buffer.resource().text().ok() != Some(landing.text.as_ref())
    {
        abort_queue(
            nav,
            "Saved; reload superseded",
            Some("C-l shows the new text"),
            true,
        );
        return;
    }
    nav.selected_view_mut().command_move(landing.target, false);
    nav.echo(
        nav.survey
            .retained_notice
            .clone()
            .unwrap_or(landing.message),
    );
    nav.survey.origin = Some(Origin::capture(nav, landing.origin.owner));
}

/// Whether a queued command would have edited the file: an answer.
fn answer_command(command: &Command) -> bool {
    matches!(command, Command::Registered(descriptor)
        if descriptor.interactive.requires.contains(&keymap::registry::Requirement::FileEdit))
}
fn abort_queue(nav: &mut Navigation, summary: &str, detail: Option<&str>, fail_quit: bool) {
    let answers = nav
        .survey
        .queued
        .iter()
        .filter(|command| answer_command(command))
        .count();
    let commands = nav.survey.queued.len();
    nav.survey.discarded.answers += answers;
    nav.survey.discarded.commands += commands;
    let answers = nav.survey.discarded.answers;
    let commands = nav.survey.discarded.commands;
    nav.survey.queued.clear();
    let noun = if answers == 1 { "answer" } else { "answers" };
    let mut notice = format!("{summary}; {answers} {noun} discarded ({commands} commands)");
    if let Some(detail) = detail {
        notice.push_str(": ");
        notice.push_str(detail);
    }
    nav.survey.diagnostic = Some(notice);
    let notice = format!("{summary}; {answers} {noun} discarded");
    nav.survey.retained_notice = Some(notice.clone());
    // A quit waiting for this save fails (`PendingSave::take_failure`).
    nav.survey.quit_failure |= fail_quit;
    nav.echo(notice);
}
pub(super) fn reload_failed(nav: &mut Navigation, message: &str) {
    if nav.survey.landing.take().is_some() {
        abort_queue(
            nav,
            "Saved; reload failed",
            Some(&format!("{message}; C-l shows the saved text")),
            true,
        );
    }
}
pub(super) fn prompt_cancelled(nav: &mut Navigation, purpose: Purpose) {
    if matches!(purpose, Purpose::Argument { .. }) {
        nav.survey.prompt_origin = None;
        crate::wake::result_ready();
    }
}
fn busy(nav: &Navigation) -> bool {
    nav.survey.writing.is_some() || nav.survey.landing.is_some()
}
/// The writer's saves are saves a quit waits for: a write, its reload or
/// queued commands. A late one keeps the viewer open, and a failed one
/// fails the waiting quit.
impl PendingSave for SurveyState {
    fn saving(&self) -> bool {
        self.writing.is_some() || self.landing.is_some() || !self.queued.is_empty()
    }
    fn notice(&self) -> &'static str {
        "Saving survey answers…"
    }
    fn late(&mut self) -> Option<String> {
        let notice = "Survey save wait timed out; viewer stays open and saving continues";
        self.retained_notice = Some(notice.to_owned());
        Some(notice.to_owned())
    }
    fn take_failure(&mut self) -> bool {
        std::mem::take(&mut self.quit_failure)
    }
    fn quit_requested(&mut self) {
        self.retained_notice = None;
    }
}
pub(super) fn pending(nav: &Navigation) -> bool {
    nav.survey.origin.is_some()
}
pub(super) fn take_diagnostic(nav: &mut Navigation) -> Option<String> {
    nav.survey.diagnostic.take()
}
pub(super) fn input_started(nav: &mut Navigation) {
    nav.survey.retained_notice = None;
}

/// One nonblocking collection at the existing owner readiness phase:
/// whether to redraw, and the queued command to replay now, if any. The
/// caller replays it (with [`replaying`] set) and then calls [`settle`].
pub(super) fn poll(
    nav: &mut Navigation,
    overlay: &Overlay,
    size: ScreenSize,
    pending: &mut Option<PendingVisit>,
) -> (bool, Option<Command>) {
    let mut redraw = false;
    if nav
        .survey
        .origin
        .as_ref()
        .is_some_and(|origin| !origin.matches(nav))
    {
        if !nav.survey.queued.is_empty() {
            abort_queue(nav, "Survey origin changed", None, true);
            redraw = true;
        }
        if nav.survey.landing.take().is_some() {
            nav.echo("Saved for the previous survey origin; C-l shows its new text".to_owned());
            redraw = true;
        }
    }
    let outcome = nav
        .survey
        .writing
        .as_ref()
        .and_then(|writing| match writing.result.try_recv() {
            Ok(outcome) => Some(outcome),
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                Some((Err("Survey writer stopped".to_owned()), None))
            }
        });
    if let Some((result, stamp)) = outcome {
        let writing = nav.survey.writing.take().unwrap();
        if let Some(stamp) = stamp {
            writing
                .landing
                .origin
                .resource
                .observe_disk(&crate::resource::DiskState::Present(stamp));
        }
        match result {
            Err(error) => {
                let path = writing
                    .landing
                    .before
                    .backing_path
                    .as_deref()
                    .unwrap_or(Path::new("survey"));
                abort_queue(
                    nav,
                    "Survey write failed",
                    Some(&format!("{}: {error}", path.display())),
                    true,
                );
            }
            Ok(()) if writing.landing.origin.matches(nav) => {
                nav.survey.landing = Some(writing.landing);
                reload(nav, size, pending);
            }
            Ok(()) => nav.echo(
                "Saved answer for the previous survey origin; C-l shows its new text".to_owned(),
            ),
        }
        redraw = true;
    }
    let replay = if !busy(nav)
        && nav.survey.prompt_origin.is_none()
        && overlay.is_none()
        && pending.is_none()
    {
        nav.survey.queued.pop_front()
    } else {
        None
    };
    (redraw || replay.is_some(), replay)
}

/// Mark the replay of a queued command around running it, so it is not
/// queued again behind the commands after it.
pub(super) fn replaying(nav: &mut Navigation, replaying: bool) {
    nav.survey.replaying = replaying;
    if !replaying && !nav.survey.queued.is_empty() {
        crate::wake::result_ready();
    }
}

/// End a collection: forget the origin once nothing is pending, and keep a
/// retained notice in the echo area after a redraw. Whether to redraw.
pub(super) fn settle(nav: &mut Navigation, redraw: bool) -> bool {
    if !busy(nav) && nav.survey.queued.is_empty() && nav.survey.prompt_origin.is_none() {
        nav.survey.origin = None;
    }
    if redraw && let Some(error) = nav.survey.retained_notice.clone() {
        nav.echo(error);
    }
    redraw
}

/// Whether a written answer's reload must be asked for again: input
/// cancels a reload in flight, leaving the replaced text on screen.
pub(super) fn reload_again(nav: &mut Navigation) -> bool {
    let selected = nav.selected_id;
    let shown = nav
        .source_view
        .is_none()
        .then(|| nav.app.buffer.resource().clone());
    let Some(landing) = &mut nav.survey.landing else {
        return false;
    };
    let waiting = landing.origin.buffer == selected
        && shown.is_some_and(|resource| Arc::ptr_eq(&*landing.before, &resource));
    if !waiting {
        nav.survey.landing = None;
        abort_queue(
            nav,
            "Saved; reload superseded",
            Some("C-l shows the saved text"),
            true,
        );
        return false;
    }
    landing.retries += 1;
    if landing.retries > 3 {
        nav.survey.landing = None;
        abort_queue(
            nav,
            "Saved; reload cancelled",
            Some("C-l shows the new text"),
            true,
        );
        return false;
    }
    true
}

/// A file change is news unless it is the writer's own write, whose reload
/// follows, or a retained notice still owns the echo area.
pub(super) fn file_change_is_news(nav: &Navigation) -> bool {
    !busy(nav) && nav.survey.retained_notice.is_none()
}

#[cfg(test)]
pub(super) mod tests;
