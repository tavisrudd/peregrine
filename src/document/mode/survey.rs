//! `core/survey-mode`: answering the checkbox list items of an Org buffer
//! with yes, no or other, written to the file at once (window plan,
//! `decision-survey-writes`). The Org package declares the buffer-local
//! minor mode and its commands; their bodies read the questions
//! ([`crate::org_scan::survey_facts`]) and answer through the effect
//! contract: a file edit that the viewer's guarded file writer saves, a
//! prompt for the other answer, or a move to an unanswered question.

use crate::org_scan::{SURVEY_ARROW, SurveyFacts, survey_facts, survey_keyword};
use pere_core::command_effect::{CommandInput, FileEdit, NativeAnswer, NativeCommand, Replacement};
use pere_core::command_name::{CommandRef, Name, Requirement};
use pere_core::mode::MinorMode;

/// The survey's buffer-local minor mode: Org buffers offer it, a file with
/// `#+pere_survey: t` starts in it, and its keys answer the question at
/// point.
pub(crate) static SURVEY_MODE: MinorMode = MinorMode {
    name: Name::core("survey-mode"),
    doc: Some(
        "Toggle core/survey-mode in this Org buffer: answer the checkbox list items with y, n or o, written to the file at once. A file with #+pere_survey: t turns it on when it opens.",
    ),
    keys: &[
        ("y", CommandRef::new(Name::core("survey-yes"))),
        ("n", CommandRef::new(Name::core("survey-no"))),
        ("o", CommandRef::new(Name::core("survey-other"))),
        ("u", CommandRef::new(Name::core("survey-clear"))),
        ("N", CommandRef::new(Name::core("survey-next-unanswered"))),
        (
            "P",
            CommandRef::new(Name::core("survey-previous-unanswered")),
        ),
    ],
    buffer_local: true,
    starts_on: Some(survey_keyword),
    requires: &[Requirement::Document, Requirement::WholeFile],
    help: Some((
        "Survey mode",
        "core/survey-mode answers the checkbox list items of an Org buffer and writes each answer to the file at once: the checkbox is ticked, → yes, → no or → other: TEXT ends the item's text and the heading's [n/m] or [n%] cookie is updated. A file with #+pere_survey: t starts in it; M-x core/survey-mode toggles it. The modeline shows Survey with the answered and total questions. Links work as usual.",
    )),
    hint: Some("y yes, n no, o other, u clear, N/P unanswered"),
    lighter: Some(lighter),
    ..MinorMode::BASE
};

/// What an answer needs: a whole local file the writer may replace.
const ANSWER: &[Requirement] = &[
    Requirement::WindowInput,
    Requirement::Document,
    Requirement::FileEdit,
];
/// What a move needs: the file as written, so its bytes are the buffer's.
const MOVE: &[Requirement] = &[
    Requirement::WindowInput,
    Requirement::Document,
    Requirement::WholeFile,
];

const fn command(
    local: &'static str,
    doc: &'static str,
    requires: &'static [Requirement],
    body: pere_core::command_effect::NativeBody,
) -> NativeCommand {
    NativeCommand {
        namespace: &["core"],
        local,
        owner: Some(&SURVEY_MODE),
        doc,
        requires,
        waits_for_edits: true,
        body,
    }
}

/// The survey's commands, in the order `*help*` lists them.
pub(crate) static COMMANDS: [NativeCommand; 6] = [
    command(
        "yes",
        "Answer yes to the question at point: tick its checkbox, end its text with → yes, update the heading's cookie, save the file and move to the next unanswered question.",
        ANSWER,
        yes,
    ),
    command(
        "no",
        "Answer no to the question at point, written as → no; otherwise as core/survey-yes.",
        ANSWER,
        no,
    ),
    command(
        "other",
        "Answer the question at point with your own text, read in the minibuffer (prefilled with an earlier other answer) and written as → other: TEXT.",
        ANSWER,
        other,
    ),
    command(
        "clear",
        "Clear the answer of the question at point: untick its checkbox, remove its marker and save the file.",
        ANSWER,
        clear,
    ),
    command(
        "next-unanswered",
        "Move point to the next question without an answer.",
        MOVE,
        next_unanswered,
    ),
    command(
        "previous-unanswered",
        "Move point to the previous question without an answer.",
        MOVE,
        previous_unanswered,
    ),
];

/// An answer to one question.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Answer {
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
pub(crate) fn question_at(source: &str, facts: &SurveyFacts, offset: usize) -> Option<usize> {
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
pub(crate) fn unanswered_from(facts: &SurveyFacts, from: usize, forward: bool) -> Option<usize> {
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

/// Where point goes after question `index` is answered (`ticked`) or
/// cleared, as a byte of the unedited source: after an answer the next
/// question without one, else the first, else the answered question; after
/// a clear the question itself.
pub(crate) fn landing_after(facts: &SurveyFacts, index: usize, ticked: bool) -> usize {
    let answered = facts.questions[index].start;
    if !ticked {
        return answered;
    }
    let mut open = facts
        .questions
        .iter()
        .enumerate()
        .filter(|&(other, question)| other != index && !question.checked)
        .map(|(_, question)| question.start);
    let first = open.clone().next();
    open.find(|&start| start > answered)
        .or(first)
        .unwrap_or(answered)
}

/// Where byte `offset` of the source lands in the text `replacements`
/// make: later by what each replacement that ends at or before it adds.
fn shifted(replacements: &[Replacement], offset: usize) -> usize {
    let (added, removed) = replacements
        .iter()
        .filter(|replacement| replacement.range.end <= offset)
        .fold((0, 0), |(added, removed), replacement| {
            (
                added + replacement.text.len(),
                removed + replacement.range.len(),
            )
        });
    offset + added - removed
}

/// Answered and total questions.
pub(crate) fn tally(facts: &SurveyFacts) -> (usize, usize) {
    (
        facts.questions.iter().filter(|q| q.checked).count(),
        facts.questions.len(),
    )
}

/// The edit that answers question `index` of the source `facts` describe
/// (or clears its answer when `answer` is `None`) and updates its heading's
/// cookie, with the landing and the saved message of the edited text. Pure:
/// the one edit every question gets.
pub(crate) fn edit(facts: &SurveyFacts, index: usize, answer: Option<&Answer>) -> FileEdit {
    let question = &facts.questions[index];
    let mut replacements = vec![
        Replacement {
            range: question.checkbox.clone(),
            text: if answer.is_some() { "[X]" } else { "[ ]" }.to_owned(),
        },
        Replacement {
            range: question
                .answer
                .clone()
                .unwrap_or(question.own_end..question.own_end),
            text: answer.map_or_default(Answer::marker),
        },
    ];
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
        replacements.push(Replacement {
            range: cookie.range.clone(),
            text,
        });
    }
    // The edited text's landing and tally follow from the source's facts,
    // so the edited text is built once, by the writer.
    let landing = shifted(&replacements, landing_after(facts, index, answer.is_some()));
    let (answered, total) = tally(facts);
    let answered = answered - usize::from(question.checked) + usize::from(answer.is_some());
    FileEdit {
        replacements,
        landing,
        saved: if answered == total {
            format!("Saved; all {total} questions answered")
        } else {
            format!("Saved; {answered} of {total} answered")
        },
    }
}

/// The text of an earlier other answer, to prefill the minibuffer.
pub(crate) fn other_text(source: &str, facts: &SurveyFacts, index: usize) -> String {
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
pub(crate) fn one_line(text: &str) -> String {
    text.chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect::<String>()
        .trim()
        .to_owned()
}

/// The modeline lighter: `Survey 3/10`.
fn lighter(text: &str) -> String {
    let (answered, total) = tally(&survey_facts(text));
    format!("Survey {answered}/{total}")
}

/// The question at point, or a message saying there is none.
fn question(input: &CommandInput<'_>, answer: &mut NativeAnswer) -> Option<(SurveyFacts, usize)> {
    let facts = survey_facts(input.text);
    match question_at(input.text, &facts, input.byte) {
        Some(index) => Some((facts, index)),
        None => {
            answer.message("No survey question at point", 0);
            None
        }
    }
}

fn answer_with(input: &CommandInput<'_>, answer: &mut NativeAnswer, given: Option<Answer>) {
    if let Some((facts, index)) = question(input, answer) {
        answer.edit_file(edit(&facts, index, given.as_ref()));
    }
}

fn yes(input: &CommandInput<'_>, answer: &mut NativeAnswer) {
    answer_with(input, answer, Some(Answer::Yes));
}

fn no(input: &CommandInput<'_>, answer: &mut NativeAnswer) {
    answer_with(input, answer, Some(Answer::No));
}

fn clear(input: &CommandInput<'_>, answer: &mut NativeAnswer) {
    answer_with(input, answer, None);
}

/// Without an argument, read it in the minibuffer at the question's start;
/// with one, write it as the other answer.
fn other(input: &CommandInput<'_>, answer: &mut NativeAnswer) {
    let Some((facts, index)) = question(input, answer) else {
        return;
    };
    match input.argument {
        None => answer.prompt(
            "Other answer:",
            other_text(input.text, &facts, index),
            facts.questions[index].start,
        ),
        Some(text) => {
            let text = one_line(text);
            if text.is_empty() {
                answer.message("No answer given; the question is unchanged", 0);
            } else {
                answer.edit_file(edit(&facts, index, Some(&Answer::Other(text))));
            }
        }
    }
}

fn next_unanswered(input: &CommandInput<'_>, answer: &mut NativeAnswer) {
    unanswered(input, answer, true);
}

fn previous_unanswered(input: &CommandInput<'_>, answer: &mut NativeAnswer) {
    unanswered(input, answer, false);
}

/// Move to the start of the line of the next (or previous) unanswered
/// question, from the question at point or point itself.
fn unanswered(input: &CommandInput<'_>, answer: &mut NativeAnswer, forward: bool) {
    let facts = survey_facts(input.text);
    let from = question_at(input.text, &facts, input.byte)
        .map_or(input.byte, |index| facts.questions[index].start);
    match unanswered_from(&facts, from, forward) {
        Some(start) => {
            let line = input.text[..start].rfind('\n').map_or(0, |at| at + 1);
            answer.move_point(line, false, false);
        }
        None => answer.message(
            if forward {
                "No unanswered question after point"
            } else {
                "No unanswered question before point"
            },
            0,
        ),
    }
}

#[cfg(test)]
pub(crate) mod tests;
