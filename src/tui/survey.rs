//! `core/survey-mode`: answering the checkbox list items of a buffer with
//! yes, no or other, written to the file at once (window plan,
//! `decision-survey-writes`). The major mode only says where its questions
//! and heading cookies are ([`crate::mode::Survey`]); the edit, the guarded
//! write and the landing after reload are written once here.
//!
//! Every function here runs from a command or a finished reload, never per
//! frame: the per-input work is the [`active`] lookup.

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
pub(super) fn write_guarded(path: &Path, expected: &[u8], text: &str) -> Result<(), String> {
    let target = std::fs::canonicalize(path).map_err(|error| format!("Cannot save: {error}"))?;
    let on_disk = std::fs::read(&target).map_err(|error| format!("Cannot save: {error}"))?;
    if on_disk != expected {
        return Err("File changed on disk; C-l reloads it before answering".to_owned());
    }
    let permissions = std::fs::metadata(&target)
        .map_err(|error| format!("Cannot save: {error}"))?
        .permissions();
    let directory = target.parent().unwrap_or(Path::new("."));
    let name = target
        .file_name()
        .map_or_else(|| "survey".into(), |name| name.to_string_lossy());
    let temporary = directory.join(format!(".{name}.ov-survey-{}", std::process::id()));
    let written = (|| {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        file.write_all(text.as_bytes())?;
        file.set_permissions(permissions)?;
        file.sync_all()?;
        std::fs::rename(&temporary, &target)
    })();
    written.map_err(|error| {
        let _ = std::fs::remove_file(&temporary);
        format!("Cannot save: {error}")
    })
}

/// The session's survey state: the buffers where `core/survey-mode` was
/// toggled by hand, and the landing that waits for a write's reload.
#[derive(Default)]
pub(in crate::tui) struct SurveyState {
    toggled: HashMap<BufferId, bool>,
    landing: Option<Landing>,
    /// Survey commands typed while a write's reload was in flight, run in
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

/// Most survey commands kept while a reload is in flight.
const MAX_QUEUED: usize = 32;

/// Where point goes once the buffer shows the text a survey write saved.
struct Landing {
    buffer: Option<BufferId>,
    /// The resource the write replaced: still displayed means the reload
    /// has not landed (or was cancelled by input).
    before: Arc<crate::resource::ResourceData>,
    text: String,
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
    /// The file was written: reload it.
    Reload,
}

/// Run a `core/survey-mode` command, or the toggle, on the buffer on screen.
pub(super) fn run(nav: &mut Navigation, command: Command) -> Outcome {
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
    if nav.survey.landing.is_some() {
        if nav.survey.queued.len() < MAX_QUEUED {
            nav.survey.queued.push_back(command);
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
    if let Err(message) = write_guarded(&path, source.as_bytes(), &text) {
        nav.echo(message);
        return Outcome::Done;
    }
    let (answered, total) = tally(&after);
    let message = if answered == total {
        format!("Saved; all {total} questions answered")
    } else {
        format!("Saved; {answered} of {total} answered")
    };
    nav.echo(message.clone());
    nav.survey.landing = Some(Landing {
        buffer: nav.selected_id,
        before: resource,
        text,
        target,
        retries: 0,
        message,
    });
    Outcome::Reload
}

/// Run a survey command from a key or `M-x` and carry out what it leaves:
/// open the minibuffer, or reload the written file.
pub(super) fn dispatch(
    nav: &mut Navigation,
    overlay: &mut Overlay,
    command: Command,
    size: ScreenSize,
    pending: &mut Option<PendingVisit>,
) {
    match run(nav, command) {
        Outcome::Done => {}
        Outcome::Prompt(prompt) => {
            TextPrompt::open(&mut nav.app, &mut nav.source_view);
            *overlay = Overlay::TextPrompt(prompt);
        }
        Outcome::Reload => reload(nav, size, pending),
    }
}

/// The minibuffer's text for `purpose` was accepted.
pub(super) fn prompt_accepted(
    nav: &mut Navigation,
    purpose: Purpose,
    text: &str,
    size: ScreenSize,
    pending: &mut Option<PendingVisit>,
) {
    let Purpose::SurveyOther { question } = purpose else {
        return;
    };
    let text = one_line(text);
    if text.is_empty() {
        nav.echo("No answer given; the question is unchanged".to_owned());
        return;
    }
    if let Outcome::Reload = save(nav, question, Some(Answer::Other(text))) {
        reload(nav, size, pending);
    }
}

/// Reload the buffer through the existing reload path after a write.
pub(super) fn reload(nav: &mut Navigation, size: ScreenSize, pending: &mut Option<PendingVisit>) {
    match nav.reload(size.width, size.height) {
        Some(visit) => nav.settle(visit, Return::Reload, pending),
        None => {
            nav.survey.landing = None;
            nav.survey.queued.clear();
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
/// buffer now shows the text the survey wrote, and return the next survey
/// command typed meanwhile, for the event loop to run.
pub(super) fn after_reload(nav: &mut Navigation) -> Option<Command> {
    let landing = nav.survey.landing.take()?;
    if landing.buffer != nav.selected_id
        || nav.source_view.is_some()
        || nav.app.buffer.resource().text().ok() != Some(landing.text.as_str())
    {
        nav.survey.queued.clear();
        return None;
    }
    land(&mut nav.app, &landing.text, landing.target);
    nav.echo(landing.message);
    nav.survey.queued.pop_front()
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
    let waiting = landing.buffer == selected
        && shown.is_some_and(|resource| Arc::ptr_eq(&landing.before, &resource));
    if !waiting {
        nav.survey.landing = None;
        nav.survey.queued.clear();
        return false;
    }
    landing.retries += 1;
    if landing.retries > 3 {
        nav.survey.landing = None;
        nav.survey.queued.clear();
        nav.echo("Saved; C-l shows the new text".to_owned());
        return false;
    }
    true
}

/// Whether a written answer still waits for its reload.
pub(super) fn landing_pending(nav: &Navigation) -> bool {
    nav.survey.landing.is_some()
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
            write_guarded(&path, b"older text", &text),
            Err("File changed on disk; C-l reloads it before answering".to_owned())
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), SURVEY);
        write_guarded(&path, SURVEY.as_bytes(), &text).unwrap();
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
