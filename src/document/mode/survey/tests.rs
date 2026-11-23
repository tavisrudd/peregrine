use super::*;

pub(crate) const SURVEY: &str = "#+pere_survey: t\n\
* Closes [0/2]\n\
- [ ] C123: close as delivered? [[file:../C123/index.org][card]]\n\
- [ ] C108: close?\n  second line of C108 [[file:x.org][x]]\n  - [ ] nested sub-question\n\
* Parks [50%]\n\
- [X] C59: park? → other: keep only code-block styles\n\
- [ ] C60: park?\n";

/// `source` with question `index` answered, or cleared for `None`.
pub(crate) fn answered(source: &str, index: usize, answer: Option<Answer>) -> String {
    let edit = edit(&survey_facts(source), index, answer.as_ref());
    assert!(edit.valid(source));
    edit.apply_valid(source)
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
    assert!(!crate::org_scan::survey_keyword("* H\n#+pere_survey: t\n"));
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
    let before = survey_facts(SURVEY);
    assert_eq!(landing_after(&before, 0, true), before.questions[1].start);
    // The last open question wraps to the first; a clear stays put.
    assert_eq!(landing_after(&before, 4, true), before.questions[0].start);
    assert_eq!(landing_after(&before, 3, false), before.questions[3].start);
    let text = answered(SURVEY, 0, Some(Answer::Yes));
    let facts = survey_facts(&text);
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

/// An edit's landing and saved message, worked out from the unedited
/// source, are those of the edited text: across a cookie that grows
/// ([50%] to [100%]) and one that shrinks back.
#[test]
fn landing_and_message_match_the_edited_text() {
    let mut text = SURVEY.to_owned();
    for (index, answer) in [
        (4, Some(Answer::Yes)),
        (4, None),
        (0, Some(Answer::Other("é".to_owned()))),
        (1, Some(Answer::No)),
        (2, Some(Answer::Yes)),
    ] {
        let facts = survey_facts(&text);
        let edit = edit(&facts, index, answer.as_ref());
        let edited = edit.apply_valid(&text);
        let after = survey_facts(&edited);
        let open: Vec<_> = (0..after.questions.len())
            .filter(|&other| !after.questions[other].checked)
            .collect();
        let target = match answer {
            Some(_) => open
                .iter()
                .find(|&&other| other > index)
                .or(open.first())
                .copied()
                .unwrap_or(index),
            None => index,
        };
        let expected = after.questions[target].start;
        assert_eq!(edit.landing, expected, "{index} {answer:?}");
        let (answered, total) = tally(&after);
        assert!(
            edit.saved.contains(&format!("{answered} of {total}"))
                || edit.saved == format!("Saved; all {total} questions answered"),
            "{}",
            edit.saved
        );
        text = edited;
    }
}

#[test]
fn other_text_is_one_line() {
    assert_eq!(one_line("  keep\nthis\tone "), "keep this one");
}
