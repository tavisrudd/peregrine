//! `core/survey-mode`: answering the checkbox list items of a buffer with
//! yes, no or other, written to the file at once (window plan,
//! `decision-survey-writes`). The major mode only says where its questions
//! and heading cookies are ([`crate::mode::Survey`]); the edit, the guarded
//! write and the landing after reload are written once here.
//!
//! Filesystem operations run on the survey worker. The event loop collects
//! only a pending pipeline; an idle frame checks optional state fields.

use super::buffer_store::BufferId;
use super::keymap::Command;
use super::text_prompt::{Purpose, TextPrompt};
use super::*;
use crate::navigation_target::{InitialTarget, JumpTarget};
use crate::org_scan::{SurveyFacts, SURVEY_ARROW};
use crate::resource::ResourceData;

/// An answer to one question.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Answer {
    Yes,
    No,
    Other(String),
}

impl Answer {
    /// The marker that ends the item's text, arrow included.
    fn marker(&self) -> String {
        match self {
            Self::Yes => format!("{SURVEY_ARROW}yes"),
            Self::No => format!("{SURVEY_ARROW}no"),
            Self::Other(text) => format!("{SURVEY_ARROW}other: {text}"),
        }
    }
}

/// The question at `offset`: the innermost one whose own text holds it,
/// else the first that starts later on the same line.
pub(super) fn question_at(source: &str, facts: &SurveyFacts, offset: usize) -> Option<usize> {
    let containing = facts
        .questions
        .iter()
        .enumerate()
        .rev()
        .find(|(_, question)| question.start <= offset && offset <= question.own_end)
        .map(|(index, _)| index);
    containing.or_else(|| {
        let line_end = source
            .get(offset..)?
            .find('\n')
            .map_or(source.len(), |newline| offset + newline);
        facts
            .questions
            .iter()
            .position(|question| question.start >= offset && question.start <= line_end)
    })
}

/// The next (or previous) question without an answer, after (or before)
/// the one that starts at `from`, without wrapping.
pub(super) fn unanswered_from(facts: &SurveyFacts, from: usize, forward: bool) -> Option<usize> {
    let open = |question: &&crate::org_scan::SurveyQuestion| !question.checked;
    if forward {
        facts
            .questions
            .iter()
            .filter(open)
            .find(|question| question.start > from)
            .map(|question| question.start)
    } else {
        facts
            .questions
            .iter()
            .filter(open)
            .rev()
            .find(|question| question.start < from)
            .map(|question| question.start)
    }
}

/// Where point goes after an answer: the next question without one, else
/// the first, else the answered question itself.
pub(super) fn landing_after(facts: &SurveyFacts, answered: usize) -> usize {
    unanswered_from(facts, answered, true)
        .or_else(|| {
            facts
                .questions
                .iter()
                .find(|question| !question.checked)
                .map(|question| question.start)
        })
        .unwrap_or(answered)
}

/// Answered and total questions.
pub(super) fn tally(facts: &SurveyFacts) -> (usize, usize) {
    (
        facts.questions.iter().filter(|q| q.checked).count(),
        facts.questions.len(),
    )
}

/// `source` with question `index` answered (or its answer cleared when
/// `answer` is `None`) and its heading's cookie updated. Pure: the one
/// edit every mode's questions get.
pub(super) fn edit(
    source: &str,
    facts: &SurveyFacts,
    index: usize,
    answer: Option<&Answer>,
) -> String {
    let question = &facts.questions[index];
    let mut replacements: Vec<(std::ops::Range<usize>, String)> = Vec::new();
    replacements.push((
        question.checkbox.clone(),
        if answer.is_some() { "[X]" } else { "[ ]" }.to_owned(),
    ));
    let marker = answer.map(Answer::marker).unwrap_or_default();
    replacements.push((
        question
            .answer
            .clone()
            .unwrap_or(question.own_end..question.own_end),
        marker,
    ));
    if let Some(cookie) = facts
        .cookies
        .iter()
        .find(|cookie| Some(cookie.heading) == question.heading)
    {
        let mut done = 0;
        let mut total = 0;
        for (other_index, other) in facts.questions.iter().enumerate() {
            if other.heading == question.heading {
                total += 1;
                let checked = if other_index == index {
                    answer.is_some()
                } else {
                    other.checked
                };
                done += usize::from(checked);
            }
        }
        let text = if cookie.percent {
            format!("[{}%]", (done * 100).checked_div(total).unwrap_or(0))
        } else {
            format!("[{done}/{total}]")
        };
        replacements.push((cookie.range.clone(), text));
    }
    replacements.sort_by_key(|(range, _)| std::cmp::Reverse(range.start));
    let mut text = source.to_owned();
    for (range, replacement) in replacements {
        text.replace_range(range, &replacement);
    }
    text
}

/// The text of an earlier other answer, to prefill the minibuffer.
pub(super) fn other_text(source: &str, facts: &SurveyFacts, index: usize) -> String {
    facts.questions[index]
        .answer
        .clone()
        .and_then(|range| {
            source[range]
                .strip_prefix(SURVEY_ARROW)?
                .strip_prefix("other:")
                .map(|text| text.trim().to_owned())
        })
        .unwrap_or_default()
}

/// One line of answer text: line breaks and other controls become spaces.
pub(super) fn one_line(text: &str) -> String {
    text.chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect::<String>()
        .trim()
        .to_owned()
}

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
    let temporary = directory.join(format!(".{name}.ov-survey-{}", std::process::id()));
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
    mode: &'static crate::mode::MajorMode,
    identity: Option<super::buffer_store::IdentityWitness>,
}
impl Origin {
    fn capture(nav: &Navigation) -> Self {
        Self {
            buffer: nav.selected_id,
            window: nav.selected_window_ref(),
            resource: nav.app.buffer.resource().clone(),
            mode: nav.app.buffer.major_mode(),
            identity: nav
                .displayed_identity
                .as_ref()
                .map(|identity| identity.witness()),
        }
    }
    fn matches(&self, nav: &Navigation) -> bool {
        self.buffer == nav.selected_id
            && self.window == nav.selected_window_ref()
            && nav.source_view.is_none()
            && active(nav)
            && std::ptr::eq(self.mode, nav.app.buffer.major_mode())
            && Arc::ptr_eq(&self.resource, nav.app.buffer.resource())
            && match (&self.identity, &nav.displayed_identity) {
                (Some(witness), Some(identity)) => witness.matches(identity),
                (None, None) => true,
                _ => false,
            }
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

/// The session's survey state: the buffers where `core/survey-mode` was
/// toggled by hand, the single write/reload pipeline and its ordered commands.
#[derive(Default)]
pub(in crate::tui) struct SurveyState {
    toggled: HashMap<BufferId, bool>,
    landing: Option<Landing>,
    writing: Option<WritePending>,
    origin: Option<Origin>,
    prompt_origin: Option<Origin>,
    quit_due: Option<Instant>,
    quit_failed: bool,
    replaying: bool,
    retained_notice: Option<String>,
    diagnostic: Option<String>,
    discarded: Discarded,
    /// Survey commands typed while a write or reload was in flight, run in
    /// order once it lands, so quick answers are not lost.
    queued: std::collections::VecDeque<Command>,
}

impl SurveyState {
    /// Drops the hand toggle of a killed buffer, so the table holds only
    /// buffers that still exist.
    pub(in crate::tui) fn forget_buffer(&mut self, id: BufferId) {
        self.toggled.remove(&id);
    }

    #[cfg(test)]
    pub(in crate::tui) fn toggle_for_test(&mut self, id: BufferId, on: bool) {
        self.toggled.insert(id, on);
    }

    #[cfg(test)]
    pub(in crate::tui) fn toggled_for_test(&self) -> Vec<BufferId> {
        self.toggled.keys().copied().collect()
    }
}

#[derive(Default)]
struct Discarded {
    answers: usize,
    commands: usize,
}

/// Maximum survey commands kept while a write or reload is in flight.
const MAX_QUEUED: usize = 32;

/// Where point goes once the buffer shows the text a survey write saved.
struct Landing {
    origin: Origin,
    /// The resource the write replaced: still displayed means the reload
    /// has not landed (or was cancelled by input).
    before: Arc<crate::resource::ResourceData>,
    text: Arc<str>,
    target: usize,
    retries: u8,
    /// What the echo area says once the new text is shown.
    message: String,
}

/// Pure survey support facts, independent of question scans or write attempts.
#[derive(Default)]
pub(super) struct Support {
    pub readable: bool,
    pub writable: bool,
}
impl Support {
    fn for_document(
        mode: &'static crate::mode::MajorMode,
        document: &OutlineDocument,
        resource: &Arc<ResourceData>,
    ) -> Self {
        let readable = mode.survey().is_some()
            && !mode.is_special()
            && document.copies_whole_resource(resource);
        Self {
            readable,
            writable: readable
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

/// Whether `core/survey-mode` is on in the buffer on screen: toggled by
/// hand, else asked for by the file. Cheap: it runs for every input.
pub(super) fn active(nav: &Navigation) -> bool {
    nav.source_view.is_none()
        && nav.app.buffer.major_mode().survey().is_some()
        && nav
            .selected_id
            .and_then(|id| nav.survey.toggled.get(&id).copied())
            .unwrap_or(nav.app.buffer.survey_on_open())
}

/// The resource and facts of the buffer on screen, from its file as
/// written, when the prepared text is that file (no includes or
/// projection), so source bytes and prepared positions agree.
fn buffer_facts(app: &App) -> Result<(Arc<ResourceData>, SurveyFacts), String> {
    let survey = app
        .buffer
        .major_mode()
        .survey()
        .ok_or_else(|| "core/survey-mode needs an Org buffer".to_owned())?;
    let resource = app.buffer.resource().clone();
    let source = resource
        .text()
        .map_err(|_| "core/survey-mode needs UTF-8 text".to_owned())?;
    if &**app.buffer.prepared_document() != source {
        return Err("core/survey-mode needs a file without includes".to_owned());
    }
    let facts = survey.facts(source);
    Ok((resource, facts))
}

/// The resource's text; [`buffer_facts`] has checked it is UTF-8.
fn text_of(resource: &ResourceData) -> &str {
    resource.text().unwrap_or_default()
}

/// The modeline lighter of the buffer on screen: `Survey 3/10`.
pub(super) fn lighter(nav: &Navigation) -> Option<String> {
    if !active(nav) {
        return None;
    }
    let (answered, total) = buffer_facts(&nav.app).map_or((0, 0), |(_, facts)| tally(&facts));
    Some(format!("Survey {answered}/{total}"))
}

/// A window's survey lighter and what it was computed for: the mode's
/// state and the buffer's resource.
#[derive(Default)]
pub(in crate::tui) struct Lighter {
    key: Option<(bool, usize)>,
    pub(in crate::tui) text: Option<String>,
}

/// Keep the modeline lighter of the window in step with the mode and the
/// buffer's text: recomputed only when the buffer, its text or the mode
/// changes, so an unchanged frame pays two comparisons.
pub(super) fn refresh_lighter(nav: &mut Navigation) {
    let key = (active(nav), Arc::as_ptr(nav.app.buffer.resource()) as usize);
    if nav.app.survey_lighter.key != Some(key) {
        let text = lighter(nav);
        nav.app.survey_lighter = Lighter {
            key: Some(key),
            text,
        };
    }
}

/// Point's byte in the buffer's source, for the question at point.
fn point_offset(app: &App) -> Option<usize> {
    let origin = app.editor_origin()?;
    Arc::ptr_eq(&origin.source.resource, app.buffer.resource()).then_some(origin.offset)
}

/// Move point to the line holding `offset`, revealing it.
fn land(app: &mut App, source: &str, offset: usize) {
    let line = source[..offset.min(source.len())].matches('\n').count() + 1;
    let target = InitialTarget::Jump(JumpTarget::Line(line));
    app.reveal_link_target(&target);
    let _ = app.apply_initial_target(&target);
}

/// What a survey command leaves for the event loop to do.
pub(super) enum Outcome {
    Done,
    /// Read the other answer in the minibuffer.
    Prompt(TextPrompt),
}

/// Run a `core/survey-mode` command, or the toggle, on the buffer on screen.
pub(super) fn run(nav: &mut Navigation, command: Command) -> Outcome {
    if !nav.survey.replaying {
        nav.survey.retained_notice = None;
        if !pending(nav) {
            nav.survey.discarded = Discarded::default();
        }
    }
    if command == Command::SurveyMode {
        toggle(nav);
        return Outcome::Done;
    }
    if !active(nav) {
        nav.echo(format!(
            "{} works only in core/survey-mode",
            command.identity().render(NameDisplay::Qualified)
        ));
        return Outcome::Done;
    }
    if busy(nav)
        || nav.survey.prompt_origin.is_some()
        || (!nav.survey.queued.is_empty() && !nav.survey.replaying)
    {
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
            nav.echo(
                "A survey save for another origin is still pending; command refused".to_owned(),
            );
        }
        return Outcome::Done;
    }
    let (resource, facts) = match buffer_facts(&nav.app) {
        Ok(found) => found,
        Err(message) => {
            nav.echo(message);
            return Outcome::Done;
        }
    };
    let source = text_of(&resource);
    let Some(offset) = point_offset(&nav.app) else {
        nav.echo("Point has no source position".to_owned());
        return Outcome::Done;
    };
    match command {
        Command::SurveyNextUnanswered | Command::SurveyPreviousUnanswered => {
            let forward = command == Command::SurveyNextUnanswered;
            let from = question_at(source, &facts, offset)
                .map_or(offset, |index| facts.questions[index].start);
            match unanswered_from(&facts, from, forward) {
                Some(start) => land(&mut nav.app, source, start),
                None => nav.echo(
                    if forward {
                        "No unanswered question after point"
                    } else {
                        "No unanswered question before point"
                    }
                    .to_owned(),
                ),
            }
            Outcome::Done
        }
        _ => {
            let Some(index) = question_at(source, &facts, offset) else {
                nav.echo("No survey question at point".to_owned());
                return Outcome::Done;
            };
            if command == Command::SurveyOther {
                let origin = Origin::capture(nav);
                nav.survey.origin = Some(origin.clone());
                nav.survey.prompt_origin = Some(origin);
                let initial = other_text(source, &facts, index);
                return Outcome::Prompt(TextPrompt::new(
                    "Other answer:",
                    initial,
                    Purpose::SurveyOther {
                        question: facts.questions[index].start,
                    },
                ));
            }
            let answer = match command {
                Command::SurveyYes => Some(Answer::Yes),
                Command::SurveyNo => Some(Answer::No),
                _ => None,
            };
            save(nav, facts.questions[index].start, answer)
        }
    }
}

/// Write `answer` (or clear) to the question that starts at `question`.
pub(super) fn save(nav: &mut Navigation, question: usize, answer: Option<Answer>) -> Outcome {
    save_with(nav, question, answer, write_guarded)
}

fn save_with(
    nav: &mut Navigation,
    question: usize,
    answer: Option<Answer>,
    writer: impl FnOnce(&WorkerPermit, &Path, &[u8], &str) -> Result<(), String> + Send + 'static,
) -> Outcome {
    if busy(nav) {
        nav.echo("Survey save already pending; answer refused".to_owned());
        return Outcome::Done;
    }
    let (resource, facts) = match buffer_facts(&nav.app) {
        Ok(found) => found,
        Err(message) => {
            nav.echo(message);
            return Outcome::Done;
        }
    };
    let source = text_of(&resource);
    let Some(index) = facts.questions.iter().position(|q| q.start == question) else {
        nav.echo("No survey question at point".to_owned());
        return Outcome::Done;
    };
    if resource.revision.is_some() || resource.authority.is_some() {
        nav.echo("Survey answers are written only to local files".to_owned());
        return Outcome::Done;
    }
    let Some(path) = resource.backing_path.clone() else {
        nav.echo("This buffer has no file to save".to_owned());
        return Outcome::Done;
    };
    let text = edit(source, &facts, index, answer.as_ref());
    let after = match nav.app.buffer.major_mode().survey() {
        Some(survey) => survey.facts(&text),
        None => return Outcome::Done,
    };
    let start = facts.questions[index].start;
    let target = match answer {
        Some(_) => landing_after(&after, start),
        None => start,
    };
    let (answered, total) = tally(&after);
    let message = if answered == total {
        format!("Saved; all {total} questions answered")
    } else {
        format!("Saved; {answered} of {total} answered")
    };
    let origin = Origin::capture(nav);
    let text: Arc<str> = text.into();
    let landing = Landing {
        origin: origin.clone(),
        before: resource.clone(),
        text: text.clone(),
        target,
        retries: 0,
        message,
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
    Outcome::Done
}

/// Run a survey command from a key or `M-x` and carry out what it leaves:
/// open the minibuffer or admit the asynchronous save.
pub(super) fn dispatch(
    nav: &mut Navigation,
    overlay: &mut Overlay,
    command: Command,
    _size: ScreenSize,
    _pending: &mut Option<PendingVisit>,
) {
    match run(nav, command) {
        Outcome::Done => {}
        Outcome::Prompt(prompt) => {
            TextPrompt::open(&mut nav.app, &mut nav.source_view);
            *overlay = Overlay::TextPrompt(prompt);
        }
    }
}

/// The minibuffer's text for `purpose` was accepted.
pub(super) fn prompt_accepted(
    nav: &mut Navigation,
    purpose: Purpose,
    text: &str,
    _size: ScreenSize,
    _pending: &mut Option<PendingVisit>,
) {
    let Purpose::SurveyOther { question } = purpose else {
        return;
    };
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
        return;
    }
    let text = one_line(text);
    if text.is_empty() {
        nav.echo("No answer given; the question is unchanged".to_owned());
        return;
    }
    save(nav, question, Some(Answer::Other(text)));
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

fn toggle(nav: &mut Navigation) {
    if nav.source_view.is_some() || nav.app.buffer.major_mode().survey().is_none() {
        nav.echo("core/survey-mode needs an Org buffer".to_owned());
        return;
    }
    let on = !active(nav);
    if let Some(id) = nav.selected_id {
        nav.survey.toggled.insert(id, on);
    }
    nav.echo(
        if on {
            "core/survey-mode on: y yes, n no, o other, u clear, N/P unanswered"
        } else {
            "core/survey-mode off"
        }
        .to_owned(),
    );
}

/// After a reload landed: put point on the survey's landing when the
/// buffer now shows the text the survey wrote. Collection can then replay
/// the next queued command against that accepted text and landing.
pub(super) fn after_reload(nav: &mut Navigation) {
    let Some(landing) = nav.survey.landing.take() else {
        return;
    };
    if landing.origin.buffer != nav.selected_id
        || landing.origin.window != nav.selected_window_ref()
        || nav.source_view.is_some()
        || !active(nav)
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
    land(&mut nav.app, &landing.text, landing.target);
    nav.echo(
        nav.survey
            .retained_notice
            .clone()
            .unwrap_or(landing.message),
    );
    nav.survey.origin = Some(Origin::capture(nav));
}

fn answer_command(command: &Command) -> bool {
    matches!(
        command,
        Command::SurveyYes | Command::SurveyNo | Command::SurveyOther | Command::SurveyClear
    )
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
    if fail_quit {
        nav.survey.quit_failed |= nav.survey.quit_due.is_some();
        nav.survey.quit_due = None;
    }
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
    if matches!(purpose, Purpose::SurveyOther { .. }) {
        nav.survey.prompt_origin = None;
        crate::wake::result_ready();
    }
}
fn busy(nav: &Navigation) -> bool {
    nav.survey.writing.is_some() || nav.survey.landing.is_some()
}
pub(super) fn request_quit(nav: &mut Navigation, now: Instant) -> bool {
    nav.survey.quit_failed = false;
    nav.survey.retained_notice = None;
    continue_quit(nav, now)
}
/// A repeated controller shutdown cannot rearm a failed or expired quit.
pub(super) fn external_quit(nav: &mut Navigation, now: Instant) -> bool {
    !nav.survey.quit_failed && continue_quit(nav, now)
}
fn continue_quit(nav: &mut Navigation, now: Instant) -> bool {
    if !busy(nav) && nav.survey.queued.is_empty() {
        return true;
    }
    if nav.survey.quit_due.is_none() {
        nav.survey.quit_due = Some(now + Duration::from_secs(2));
        nav.echo("Saving survey answers…".to_owned());
    }
    false
}
pub(super) fn exit_waiting_or_failed(nav: &Navigation) -> bool {
    nav.survey.quit_due.is_some() || nav.survey.quit_failed
}
pub(super) fn pending(nav: &Navigation) -> bool {
    nav.survey.origin.is_some() || nav.survey.quit_due.is_some()
}
pub(super) fn has_retained_notice(nav: &Navigation) -> bool {
    nav.survey.retained_notice.is_some()
}
pub(super) fn take_diagnostic(nav: &mut Navigation) -> Option<String> {
    nav.survey.diagnostic.take()
}
pub(super) fn input_started(nav: &mut Navigation) {
    nav.survey.retained_notice = None;
}
pub(super) fn quit_deadline(nav: &Navigation) -> Option<Instant> {
    nav.survey.quit_due
}

/// One nonblocking collection at the existing owner readiness phase.
pub(super) fn poll(
    nav: &mut Navigation,
    overlay: &mut Overlay,
    size: ScreenSize,
    pending: &mut Option<PendingVisit>,
    now: Instant,
) -> (bool, bool) {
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
    if !busy(nav) && nav.survey.prompt_origin.is_none() && overlay.is_none() && pending.is_none() {
        if let Some(command) = nav.survey.queued.pop_front() {
            nav.survey.replaying = true;
            dispatch(nav, overlay, command, size, pending);
            nav.survey.replaying = false;
            if !nav.survey.queued.is_empty() {
                crate::wake::result_ready();
            }
            redraw = true;
        }
    }
    if let Some(due) = nav.survey.quit_due {
        if now >= due {
            nav.survey.quit_due = None;
            nav.survey.quit_failed = true;
            let notice =
                "Survey save wait timed out; viewer stays open and saving continues".to_owned();
            nav.survey.retained_notice = Some(notice.clone());
            nav.echo(notice);
            redraw = true;
        } else if !busy(nav) && nav.survey.queued.is_empty() {
            nav.survey.quit_due = None;
            return (true, true);
        }
    }
    if !busy(nav) && nav.survey.queued.is_empty() && nav.survey.prompt_origin.is_none() {
        nav.survey.origin = None;
    }
    if redraw {
        if let Some(error) = nav.survey.retained_notice.clone() {
            nav.echo(error);
        }
    }
    (redraw, false)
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
        && shown.is_some_and(|resource| Arc::ptr_eq(&landing.before, &resource));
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

/// Whether a written answer still waits for its reload.
pub(super) fn landing_pending(nav: &Navigation) -> bool {
    busy(nav)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::org_scan::survey_facts;

    const SURVEY: &str = "#+ov_survey: t\n\
* Closes [0/2]\n\
- [ ] C123: close as delivered? [[file:../C123/index.org][card]]\n\
- [ ] C108: close?\n  second line of C108 [[file:x.org][x]]\n  - [ ] nested sub-question\n\
* Parks [50%]\n\
- [X] C59: park? → other: keep only code-block styles\n\
- [ ] C60: park?\n";

    fn answered(source: &str, index: usize, answer: Option<Answer>) -> String {
        edit(source, &survey_facts(source), index, answer.as_ref())
    }

    const THREE: &str = "#+ov_survey: t\n* Questions [0/3]\n- [ ] one\n- [ ] two\n- [ ] three\n";

    struct Fixture {
        nav: Navigation,
        path: PathBuf,
        directory: PathBuf,
    }
    impl Fixture {
        fn new(name: &str, width: usize) -> Self {
            let directory = std::env::temp_dir().join(format!(
                "ov-survey-async-{name}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            std::fs::create_dir(&directory).unwrap();
            let path = directory.join("survey.org");
            std::fs::write(&path, THREE).unwrap();
            let resource = ResourceData::from_file(THREE.as_bytes().to_vec(), None, &path);
            let document =
                OutlineDocument::from_resource(&crate::mode::ORG_MODE, resource, &path).unwrap();
            let app = App::from_document(&document, &path, width, 30);
            let mut nav = Navigation::new(app, None, false, path.clone());
            land(&mut nav.app, THREE, survey_facts(THREE).questions[0].start);
            Self {
                nav,
                path,
                directory,
            }
        }
        fn block_first(&mut self, failure: bool) -> std::sync::mpsc::Sender<()> {
            let (release, wait) = std::sync::mpsc::channel();
            let (entered, entering) = std::sync::mpsc::channel();
            let question = survey_facts(THREE).questions[0].start;
            save_with(
                &mut self.nav,
                question,
                Some(Answer::Yes),
                move |permit, path, expected, text| {
                    entered.send(std::thread::current().id()).unwrap();
                    wait.recv()
                        .map_err(|_| "test writer abandoned".to_owned())?;
                    if failure {
                        Err("injected write failure".to_owned())
                    } else {
                        write_guarded(permit, path, expected, text)
                    }
                },
            );
            let worker = entering.recv_timeout(Duration::from_secs(5)).unwrap();
            assert_ne!(worker, std::thread::current().id());
            release
        }
        fn text(&self) -> String {
            std::fs::read_to_string(&self.path).unwrap()
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.directory).unwrap();
        }
    }
    fn drive(
        nav: &mut Navigation,
        overlay: &mut Overlay,
        pending: &mut Option<PendingVisit>,
        size: ScreenSize,
    ) -> bool {
        let until = Instant::now() + Duration::from_secs(10);
        let mut quit = false;
        loop {
            let (_, done) = poll(nav, overlay, size, pending, Instant::now());
            quit |= done;
            if let Some(update) = nav.poll_visit(pending, size) {
                match update {
                    super::super::navigation::VisitUpdate::Reloaded { installed } => {
                        assert!(installed);
                        after_reload(nav);
                    }
                    super::super::navigation::VisitUpdate::Retrying { .. } => {}
                    _ => panic!("unexpected survey reload outcome"),
                }
            }
            if (!busy(nav) && nav.survey.queued.is_empty()) || nav.survey.prompt_origin.is_some() {
                quit |= poll(nav, overlay, size, pending, Instant::now()).1;
                return quit;
            }
            assert!(Instant::now() < until, "survey pipeline did not settle");
            std::thread::yield_now();
        }
    }

    #[test]
    fn delayed_save_fifo_and_quit_drain_publish_each_answer_before_replay() {
        for width in [100, 54] {
            let mut fixture = Fixture::new("fifo", width);
            let release = fixture.block_first(false);
            run(&mut fixture.nav, Command::SurveyNo);
            run(&mut fixture.nav, Command::SurveyYes);
            assert_eq!(fixture.text(), THREE, "the worker is still held");
            assert_eq!(fixture.nav.app.buffer.resource().text().unwrap(), THREE);
            let size = ScreenSize { width, height: 30 };
            let mut overlay = Overlay::None;
            let mut pending = None;
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                for _ in 0..32 {
                    assert_eq!(
                        poll(
                            &mut fixture.nav,
                            &mut overlay,
                            size,
                            &mut pending,
                            Instant::now()
                        ),
                        (false, false)
                    );
                }
            });
            assert_eq!(allocations, 0);
            fixture.nav.app.reflow(width, 28);
            assert!(!request_quit(&mut fixture.nav, Instant::now()));
            assert!(fixture
                .nav
                .app
                .echo_message
                .as_deref()
                .unwrap()
                .contains("Saving survey answers"));
            release.send(()).unwrap();
            assert!(drive(&mut fixture.nav, &mut overlay, &mut pending, size));
            let expected = answered(THREE, 0, Some(Answer::Yes));
            let expected = answered(&expected, 1, Some(Answer::No));
            let expected = answered(&expected, 2, Some(Answer::Yes));
            assert_eq!(fixture.text(), expected);
            assert_eq!(fixture.nav.app.buffer.resource().text().unwrap(), expected);
            let facts = survey_facts(&expected);
            assert_eq!(tally(&facts), (3, 3));
            assert!(expected.contains("[3/3]"));
            assert_eq!(
                question_at(&expected, &facts, point_offset(&fixture.nav.app).unwrap()),
                Some(2)
            );
            assert!(fixture.nav.survey.writing.is_none());
            assert_eq!(lighter(&fixture.nav).as_deref(), Some("Survey 3/3"));
            poll(
                &mut fixture.nav,
                &mut overlay,
                size,
                &mut pending,
                Instant::now(),
            );
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                for _ in 0..32 {
                    assert!(!super::pending(&fixture.nav));
                    assert_eq!(
                        poll(
                            &mut fixture.nav,
                            &mut overlay,
                            size,
                            &mut pending,
                            Instant::now()
                        ),
                        (false, false)
                    );
                }
            });
            assert_eq!(allocations, 0);
        }
    }

    #[test]
    fn quit_timeout_keeps_the_write_and_viewer_alive_then_collects_the_commit() {
        let mut fixture = Fixture::new("timeout", 100);
        let release = fixture.block_first(false);
        let now = Instant::now();
        assert!(!request_quit(&mut fixture.nav, now));
        let size = ScreenSize {
            width: 100,
            height: 30,
        };
        let mut overlay = Overlay::None;
        let mut pending = None;
        assert!(
            !poll(
                &mut fixture.nav,
                &mut overlay,
                size,
                &mut pending,
                now + Duration::from_secs(2)
            )
            .1
        );
        assert!(fixture.nav.survey.writing.is_some());
        assert!(fixture
            .nav
            .app
            .echo_message
            .as_deref()
            .unwrap()
            .contains("timed out"));
        assert_eq!(fixture.text(), THREE);
        release.send(()).unwrap();
        assert!(!drive(&mut fixture.nav, &mut overlay, &mut pending, size));
        assert_eq!(fixture.text(), answered(THREE, 0, Some(Answer::Yes)));
        assert!(fixture
            .nav
            .app
            .echo_message
            .as_deref()
            .unwrap()
            .contains("timed out"));
        assert!(!external_quit(&mut fixture.nav, Instant::now()));
        assert!(request_quit(&mut fixture.nav, Instant::now()));
    }

    #[test]
    fn failed_write_counts_discarded_answers_and_does_not_move_point_or_exit() {
        let mut fixture = Fixture::new("failure", 100);
        let release = fixture.block_first(true);
        for command in [
            Command::SurveyNo,
            Command::SurveyNextUnanswered,
            Command::SurveyOther,
        ] {
            run(&mut fixture.nav, command);
        }
        let next = survey_facts(THREE).questions[1].start;
        land(&mut fixture.nav.app, THREE, next);
        let before = point_offset(&fixture.nav.app);
        assert!(!request_quit(&mut fixture.nav, Instant::now()));
        release.send(()).unwrap();
        assert!(!drive(
            &mut fixture.nav,
            &mut Overlay::None,
            &mut None,
            ScreenSize {
                width: 100,
                height: 30
            }
        ));
        assert_eq!(fixture.text(), THREE);
        assert_eq!(point_offset(&fixture.nav.app), before);
        let message = fixture.nav.app.echo_message.as_deref().unwrap();
        assert!(message.contains("write failed"), "{message}");
        assert!(message.contains("2 answers discarded"), "{message}");
        assert!(fixture.nav.survey.queued.is_empty());
        assert!(fixture.nav.survey.quit_due.is_none());
        let detail = take_diagnostic(&mut fixture.nav).unwrap();
        assert!(detail.contains("2 answers discarded (3 commands)"));
        assert!(detail.contains("injected write failure"));
    }

    #[test]
    fn full_queue_refuses_overflow_and_reports_every_discarded_answer() {
        let mut fixture = Fixture::new("overflow", 100);
        let release = fixture.block_first(true);
        for _ in 0..MAX_QUEUED + 1 {
            run(&mut fixture.nav, Command::SurveyYes);
        }
        assert_eq!(fixture.nav.survey.queued.len(), MAX_QUEUED);
        assert!(fixture
            .nav
            .app
            .echo_message
            .as_deref()
            .unwrap()
            .contains("queue full"));
        release.send(()).unwrap();
        drive(
            &mut fixture.nav,
            &mut Overlay::None,
            &mut None,
            ScreenSize {
                width: 100,
                height: 30,
            },
        );
        assert!(fixture
            .nav
            .app
            .echo_message
            .as_deref()
            .unwrap()
            .contains("32 answers discarded"));
        assert_eq!(fixture.text(), THREE);
    }

    #[test]
    fn navigation_and_mode_changes_never_retarget_an_admitted_write() {
        for change in [0, 1, 2] {
            let mut fixture = Fixture::new("origin", 100);
            let release = fixture.block_first(false);
            run(&mut fixture.nav, Command::SurveyNo);
            if change == 1 {
                run(&mut fixture.nav, Command::SurveyMode);
            } else if change == 2 {
                fixture.nav.displayed_identity =
                    Some(super::super::buffer_store::ProviderIdentity::provisional(
                        fixture.nav.key().into(),
                    ));
            } else {
                fixture.nav.app = App::new("* Another buffer\n", Path::new("another.org"), 100, 30);
            }
            let resource = fixture.nav.app.buffer.resource().clone();
            release.send(()).unwrap();
            drive(
                &mut fixture.nav,
                &mut Overlay::None,
                &mut None,
                ScreenSize {
                    width: 100,
                    height: 30,
                },
            );
            assert_eq!(fixture.text(), answered(THREE, 0, Some(Answer::Yes)));
            assert!(Arc::ptr_eq(&resource, fixture.nav.app.buffer.resource()));
            assert!(fixture.nav.survey.queued.is_empty());
        }
    }

    #[test]
    fn queued_navigation_and_other_prompt_preserve_fifo_and_prompt_identity() {
        let mut fixture = Fixture::new("other", 100);
        let release = fixture.block_first(false);
        for command in [
            Command::SurveyNextUnanswered,
            Command::SurveyPreviousUnanswered,
            Command::SurveyNo,
            Command::SurveyOther,
        ] {
            run(&mut fixture.nav, command);
        }
        release.send(()).unwrap();
        let size = ScreenSize {
            width: 100,
            height: 30,
        };
        let mut overlay = Overlay::None;
        let mut pending = None;
        drive(&mut fixture.nav, &mut overlay, &mut pending, size);
        let prompt = overlay.take_text_prompt().unwrap();
        assert_eq!(tally(&survey_facts(&fixture.text())), (2, 3));
        TextPrompt::close(&mut fixture.nav.app, &mut fixture.nav.source_view);
        prompt_accepted(
            &mut fixture.nav,
            prompt.purpose,
            "maybe",
            size,
            &mut pending,
        );
        drive(&mut fixture.nav, &mut overlay, &mut pending, size);
        assert!(fixture.text().contains("three → other: maybe"));
        let Outcome::Prompt(prompt) = run(&mut fixture.nav, Command::SurveyOther) else {
            panic!("other prompt");
        };
        fixture.nav.app = App::new("* Replacement\n", Path::new("replacement.org"), 100, 30);
        prompt_accepted(
            &mut fixture.nav,
            prompt.purpose,
            "wrong",
            size,
            &mut pending,
        );
        assert!(fixture.nav.survey.writing.is_none());
        assert!(!fixture.text().contains("wrong"));
    }

    #[test]
    fn changed_disk_refuses_the_write_marks_stale_and_reports_zero_discards() {
        let mut fixture = Fixture::new("conflict", 100);
        let release = fixture.block_first(false);
        std::fs::write(&fixture.path, "external edit").unwrap();
        release.send(()).unwrap();
        drive(
            &mut fixture.nav,
            &mut Overlay::None,
            &mut None,
            ScreenSize {
                width: 100,
                height: 30,
            },
        );
        assert_eq!(fixture.text(), "external edit");
        assert_eq!(fixture.nav.app.buffer.resource().text().unwrap(), THREE);
        assert!(fixture.nav.app.buffer.resource().stale());
        let message = fixture.nav.app.echo_message.as_deref().unwrap();
        assert!(
            message.starts_with("Survey write failed; 0 answers discarded"),
            "{message}"
        );
    }

    #[test]
    fn committed_save_reload_failure_is_not_a_failed_or_repeated_write() {
        let mut fixture = Fixture::new("reload-failure", 100);
        let release = fixture.block_first(false);
        run(&mut fixture.nav, Command::SurveyNo);
        assert!(!request_quit(&mut fixture.nav, Instant::now()));
        release.send(()).unwrap();
        let size = ScreenSize {
            width: 100,
            height: 30,
        };
        let mut overlay = Overlay::None;
        let mut pending = None;
        let until = Instant::now() + Duration::from_secs(5);
        while fixture.nav.survey.landing.is_none() {
            assert!(
                !poll(
                    &mut fixture.nav,
                    &mut overlay,
                    size,
                    &mut pending,
                    Instant::now()
                )
                .1
            );
            assert!(Instant::now() < until);
            std::thread::yield_now();
        }
        reload_failed(&mut fixture.nav, "injected reload failure");
        pending = None;
        assert!(
            !poll(
                &mut fixture.nav,
                &mut overlay,
                size,
                &mut pending,
                Instant::now()
            )
            .1
        );
        assert_eq!(fixture.text(), answered(THREE, 0, Some(Answer::Yes)));
        assert_eq!(fixture.nav.app.buffer.resource().text().unwrap(), THREE);
        assert!(fixture.nav.survey.queued.is_empty());
        assert!(fixture.nav.survey.quit_due.is_none());
        let message = fixture.nav.app.echo_message.as_deref().unwrap();
        assert!(
            message.starts_with("Saved; reload failed; 1 answer discarded"),
            "{message}"
        );
        assert!(!message.contains("write failed"));
    }

    #[test]
    fn cancelling_other_resumes_queued_answers_and_clear_uses_the_same_worker() {
        let mut fixture = Fixture::new("cancel-other", 100);
        let release = fixture.block_first(false);
        for command in [Command::SurveyOther, Command::SurveyYes] {
            run(&mut fixture.nav, command);
        }
        release.send(()).unwrap();
        let size = ScreenSize {
            width: 100,
            height: 30,
        };
        let mut overlay = Overlay::None;
        let mut pending = None;
        drive(&mut fixture.nav, &mut overlay, &mut pending, size);
        let prompt = overlay.take_text_prompt().unwrap();
        prompt_cancelled(&mut fixture.nav, prompt.purpose);
        TextPrompt::close(&mut fixture.nav.app, &mut fixture.nav.source_view);
        drive(&mut fixture.nav, &mut overlay, &mut pending, size);
        let expected = answered(THREE, 0, Some(Answer::Yes));
        let expected = answered(&expected, 1, Some(Answer::Yes));
        assert_eq!(fixture.text(), expected);
        let first = survey_facts(&expected).questions[0].start;
        land(&mut fixture.nav.app, &expected, first);
        run(&mut fixture.nav, Command::SurveyClear);
        drive(&mut fixture.nav, &mut overlay, &mut pending, size);
        assert_eq!(fixture.text(), answered(&expected, 0, None));
    }

    #[test]
    fn guarded_worker_failures_preserve_bytes_and_only_remove_owned_temporaries() {
        let fixture = Fixture::new("faults", 100);
        let permit = WorkerPermit::for_test();
        let text = answered(THREE, 0, Some(Answer::Yes));
        for failed in [
            WriteStep::Create,
            WriteStep::Write,
            WriteStep::Sync,
            WriteStep::Replace,
        ] {
            let result =
                write_guarded_with(&permit, &fixture.path, THREE.as_bytes(), &text, |step| {
                    if step == failed {
                        Err(io::Error::other("injected I/O failure"))
                    } else {
                        Ok(())
                    }
                });
            assert!(result.is_err());
            assert_eq!(fixture.text(), THREE);
            assert_eq!(std::fs::read_dir(&fixture.directory).unwrap().count(), 1);
        }
        let temporary = fixture
            .directory
            .join(format!(".survey.org.ov-survey-{}", std::process::id()));
        std::fs::write(&temporary, "foreign temporary").unwrap();
        assert!(write_guarded(&permit, &fixture.path, THREE.as_bytes(), &text).is_err());
        assert_eq!(
            std::fs::read_to_string(&temporary).unwrap(),
            "foreign temporary"
        );
        std::fs::remove_file(temporary).unwrap();
        let result = write_guarded_with(&permit, &fixture.path, THREE.as_bytes(), &text, |step| {
            if step == WriteStep::Replace {
                std::fs::write(&fixture.path, "external edit")?;
            }
            Ok(())
        });
        assert!(result.unwrap_err().contains("changed on disk"));
        assert_eq!(fixture.text(), "external edit");
        assert_eq!(std::fs::read_dir(&fixture.directory).unwrap().count(), 1);
    }

    #[test]
    fn command_support_uses_whole_host_proof_and_preserves_read_only_navigation() {
        use crate::mode::{LOG_MODE, ORG_MODE};
        use crate::resource::{OriginDescriptor, SnapshotAuthority};
        struct Controller;
        impl SnapshotAuthority for Controller {
            fn path(&self) -> &Path {
                Path::new("controller.org")
            }
            fn matches(&self, _: &Path, _: Option<&str>) -> bool {
                true
            }
            fn current(&self) -> Option<bool> {
                Some(true)
            }
            fn read(
                &self,
                _: &crate::worker::WorkerPermit,
                _: bool,
            ) -> io::Result<Arc<ResourceData>> {
                panic!("support query must not read a controller")
            }
        }
        let mut opaque =
            ResourceData::from_backend(SURVEY.as_bytes().to_vec(), None, "version".into());
        Arc::get_mut(&mut opaque).unwrap().authority = Some(Arc::new(Controller));
        assert!(opaque.can_reload());
        assert!(!opaque.has_physical_origin());
        assert!(!super::super::external::editor_source_supported(
            Path::new("opaque:"),
            &opaque
        ));
        assert!(super::super::store_link::source_supported(
            &ORG_MODE,
            Path::new("opaque:"),
            &opaque
        )
        .is_err());
        assert!(!super::super::file_info::FileInfo::supported(&opaque));
        for (revision, controller, writable) in [
            (false, false, true),
            (true, false, false),
            (false, true, false),
        ] {
            let path = Path::new("survey.org");
            let mut resource = ResourceData::from_file(
                SURVEY.as_bytes().to_vec(),
                revision.then(|| "commit".to_owned()),
                path,
            );
            if controller {
                let data = Arc::get_mut(&mut resource).unwrap();
                data.authority = Some(Arc::new(Controller));
                data.origin = Some(Arc::new(OriginDescriptor {
                    path: path.to_owned(),
                    cwd: Path::new(".").to_owned(),
                    repository: None,
                    link_repository: None,
                }));
            }
            let document =
                OutlineDocument::from_resource(&ORG_MODE, resource.clone(), path).unwrap();
            let (support, allocations) = crate::alloc_count::count_allocations(|| {
                Support::for_document(&ORG_MODE, &document, &resource)
            });
            assert!(support.readable);
            assert_eq!(support.writable, writable);
            assert_eq!(allocations, 0);
            let navigation = Navigation::new(
                App::from_document(&document, path, 100, 30),
                None,
                false,
                path.to_owned(),
            );
            let live = super::support(&navigation);
            assert!(live.readable);
            assert_eq!(live.writable, writable);
            assert_eq!(resource.can_reload(), !revision || controller);
            assert_eq!(
                super::super::file_info::FileInfo::supported(&resource),
                !controller
            );
            assert!(super::super::buffer::StorePoint::link_supported(
                &navigation.app
            ));
            assert!(super::super::buffer::StorePoint::editor_supported(
                &navigation.app
            ));
            assert!(!Support::for_document(&LOG_MODE, &document, &resource).readable);
            let expanded = OutlineDocument::from_prepared(
                &ORG_MODE,
                resource.clone(),
                "* Included question\n- [ ] Answer\n".to_owned().into(),
                Default::default(),
            );
            assert!(!Support::for_document(&ORG_MODE, &expanded, &resource).readable);
            let unmapped = Navigation::new(
                App::from_document(&expanded, path, 100, 30),
                None,
                false,
                path.to_owned(),
            );
            assert!(!super::super::buffer::StorePoint::link_supported(
                &unmapped.app
            ));
            assert!(!super::super::buffer::StorePoint::editor_supported(
                &unmapped.app
            ));
            assert!(!Support::for_document(&ORG_MODE, &document.section(0..4), &resource).readable);
        }
    }

    #[test]
    fn questions_are_checkbox_items_with_their_own_text_end() {
        let facts = survey_facts(SURVEY);
        let starts: Vec<_> = facts
            .questions
            .iter()
            .map(|q| SURVEY[q.start..].lines().next().unwrap())
            .collect();
        assert_eq!(
            starts,
            [
                "- [ ] C123: close as delivered? [[file:../C123/index.org][card]]",
                "- [ ] C108: close?",
                "  - [ ] nested sub-question",
                "- [X] C59: park? → other: keep only code-block styles",
                "- [ ] C60: park?",
            ]
        );
        let ends: Vec<_> = facts
            .questions
            .iter()
            .map(|q| SURVEY[..q.own_end].lines().last().unwrap())
            .collect();
        assert_eq!(ends[1], "  second line of C108 [[file:x.org][x]]");
        assert_eq!(ends[2], "  - [ ] nested sub-question");
        assert_eq!(facts.cookies.len(), 2);
        assert!(crate::org_scan::survey_keyword(SURVEY));
        assert!(!crate::org_scan::survey_keyword("* H\n#+ov_survey: t\n"));
    }

    #[test]
    fn item_at_point_is_the_innermost_else_the_next_on_the_line() {
        let facts = survey_facts(SURVEY);
        let at = |text: &str| question_at(SURVEY, &facts, SURVEY.find(text).unwrap());
        assert_eq!(at("C123"), Some(0));
        assert_eq!(at("second line"), Some(1));
        assert_eq!(at("nested"), Some(2));
        assert_eq!(at("C60"), Some(4));
        // A heading line holds no question and none starts on it.
        assert_eq!(at("Closes"), None);
        // Point at the start of an item's line, before its bullet.
        let line = SURVEY.find("  - [ ] nested").unwrap();
        assert_eq!(question_at(SURVEY, &facts, line), Some(2));
    }

    #[test]
    fn answering_ticks_marks_and_updates_the_cookie() {
        let text = answered(SURVEY, 0, Some(Answer::Yes));
        assert!(text.contains(
            "* Closes [1/3]\n- [X] C123: close as delivered? [[file:../C123/index.org][card]] → yes\n"
        ));
        let text = answered(&text, 0, Some(Answer::No));
        assert!(text.contains("[[file:../C123/index.org][card]] → no\n"));
        assert!(!text.contains("→ yes"));
        assert!(text.contains("* Closes [1/3]\n"));
    }

    #[test]
    fn multi_line_and_nested_items_mark_their_own_last_line() {
        let text = answered(SURVEY, 1, Some(Answer::Other("later".into())));
        assert!(text.contains(
            "- [X] C108: close?\n  second line of C108 [[file:x.org][x]] → other: later\n  - [ ] nested sub-question\n"
        ));
        let text = answered(&text, 2, Some(Answer::Yes));
        assert!(text.contains("  - [X] nested sub-question → yes\n* Parks"));
        assert!(text.contains("* Closes [2/3]\n"));
    }

    #[test]
    fn clearing_restores_the_box_and_removes_the_marker() {
        let text = answered(SURVEY, 3, None);
        assert!(text.contains("* Parks [0%]\n- [ ] C59: park?\n- [ ] C60: park?\n"));
        let index = 3;
        assert_eq!(
            other_text(SURVEY, &survey_facts(SURVEY), index),
            "keep only code-block styles"
        );
        let again = answered(&text, 3, Some(Answer::Yes));
        assert!(again.contains("* Parks [50%]\n- [X] C59: park? → yes\n"));
    }

    #[test]
    fn landing_goes_to_the_next_unanswered_question() {
        let text = answered(SURVEY, 0, Some(Answer::Yes));
        let facts = survey_facts(&text);
        let start = facts.questions[0].start;
        assert_eq!(landing_after(&facts, start), facts.questions[1].start);
        assert_eq!(
            unanswered_from(&facts, facts.questions[2].start, true),
            Some(facts.questions[4].start)
        );
        assert_eq!(
            unanswered_from(&facts, facts.questions[1].start, false),
            None
        );
        assert_eq!(tally(&facts), (2, 5));
    }

    #[test]
    fn other_text_is_one_line() {
        assert_eq!(one_line("  keep\nthis\tone "), "keep this one");
    }

    #[test]
    fn writes_are_refused_when_the_file_changed() {
        let directory = std::env::temp_dir().join(format!(
            "ov-survey-test-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("survey.org");
        std::fs::write(&path, SURVEY).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
        }
        let text = answered(SURVEY, 0, Some(Answer::Yes));
        assert_eq!(
            write_guarded(&WorkerPermit::for_test(), &path, b"older text", &text),
            Err("File changed on disk; C-l reloads it before answering".to_owned())
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), SURVEY);
        write_guarded(&WorkerPermit::for_test(), &path, SURVEY.as_bytes(), &text).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o640);
        }
        let entries: Vec<_> = std::fs::read_dir(&directory).unwrap().collect();
        assert_eq!(entries.len(), 1, "no temporary file is left behind");
        std::fs::remove_file(&path).unwrap();
        std::fs::remove_dir(&directory).unwrap();
    }
}
