use super::*;
use crate::document::{OutlineDocument, mode};
use crate::position::SnapshotPosition;
use crate::tui::App;
use crate::tui::buffer::CommandEffects;
use crate::tui::frame_state::{Fixture, rust_session};
use crate::tui::keymap::{Resolution, Scope};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use pere_lang::modes::RUST_MODE;

fn document_end(mode: &'static pere_core::mode::MajorMode, name: &str, text: &str) {
    let fixture = Fixture::new("whole-buffer-end");
    let path = fixture.path(name);
    let document = OutlineDocument::from_source(mode, text, &path);
    let mut view = App::from_document(&document, &path, 100, 30);
    assert_end(&mut view, document.body_range().end, Some(text.len()));
}

#[test]
fn whole_buffer_without_a_point_reports_no_mark() {
    let mut view = App::new("", std::path::Path::new("empty.org"), 100, 30);
    run(&mut view, Command::MarkWholeBuffer, false);
    assert_eq!(view.echo_message().unwrap().0, "No mark set in this buffer");
}

#[test]
fn whole_buffer_end_org() {
    document_end(&mode::ORG_MODE, "note.org", "* Heading\nLast paragraph λ");
}

#[test]
fn whole_buffer_end_markdown() {
    document_end(
        &mode::MARKDOWN_MODE,
        "note.md",
        "# Heading\nLast paragraph λ",
    );
}

#[test]
fn whole_buffer_respects_narrowed_org_range() {
    let text = "* Before\nBefore text\n* Target\nTarget text\n* After\nAfter text\n";
    let mut view = App::new(text, std::path::Path::new("narrow.org"), 100, 30);
    let start = text.find("* Target").unwrap();
    let end = text.find("* After").unwrap();
    view.select_heading(start);
    view.zoom_content().unwrap();
    run(&mut view, Command::MarkWholeBuffer, false);
    assert_eq!(view.command_source().unwrap().1, start);
    assert_eq!(view.narrowed_source_range(), start..end);
    run(&mut view, Command::ExchangePointAndMark, false);
    assert_eq!(view.command_source().unwrap().1, end);
    assert_eq!(view.narrowed_source_range(), start..end);
}

#[test]
fn whole_buffer_end_org_with_trailing_newline() {
    document_end(&mode::ORG_MODE, "note.org", "* Heading\nLast paragraph λ\n");
}

#[test]
fn whole_buffer_end_org_with_trailing_blank_line() {
    document_end(
        &mode::ORG_MODE,
        "note.org",
        "* Heading\nLast paragraph λ\n\n",
    );
}

#[test]
fn whole_buffer_end_org_with_title_and_trailing_newline() {
    document_end(
        &mode::ORG_MODE,
        "note.org",
        "#+title: Title\n* Heading\nLast paragraph λ\n",
    );
}

#[test]
fn pop_end_mark_reveals_folded_last_heading() {
    let text = "* One\nalpha\n* Two\nbeta\ngamma\n";
    let mut view = App::new(text, std::path::Path::new("fold.org"), 100, 30);
    run(&mut view, Command::MarkWholeBuffer, false);
    let two = text.find("* Two").unwrap();
    view.folded.set(two, Some(crate::folds::Fold::Subtree));
    view.reflow(100, 30);
    assert!(pop(&mut view));
    assert_eq!(view.folded.get(two), None);
    assert_eq!(view.command_source().unwrap().1, text.len());
}

#[test]
fn exchange_end_mark_reveals_folded_last_narrowed_child() {
    let text = "* Target\n** Child\nbeta\ngamma\n* After\nafter\n";
    let mut view = App::new(text, std::path::Path::new("narrow.org"), 100, 30);
    let end = text.find("* After").unwrap();
    let child = text.find("** Child").unwrap();
    view.select_heading(0);
    view.zoom_content().unwrap();
    run(&mut view, Command::MarkWholeBuffer, false);
    view.folded.set(child, Some(crate::folds::Fold::Subtree));
    view.reflow(100, 30);
    run(&mut view, Command::ExchangePointAndMark, false);
    assert_eq!(view.folded.get(child), None);
    assert_eq!(view.command_source().unwrap().1, end);
    assert_eq!(view.narrowed_source_range(), 0..end);
}

#[test]
fn whole_buffer_end_rust() {
    let fixture = Fixture::new("whole-buffer-end");
    let mut runtime = rust_session(&fixture, 100);
    let view = runtime.navigation.selected_view_mut();
    let end = view.command_source().unwrap().0.len();
    assert_end(view, end, None);
}

fn assert_end(view: &mut dyn SelectedView, expected: usize, source_end: Option<usize>) {
    run(view, Command::MarkWholeBuffer, false);
    run(view, Command::ExchangePointAndMark, false);
    let (_, byte, _) = view.command_source().unwrap();
    assert_eq!(byte, expected);
    let mark = view.command_mark().unwrap();
    if let Some(source_end) = source_end {
        let position = mark
            .exact
            .as_ref()
            .and_then(SnapshotPosition::prepared)
            .expect("document EOF retains its prepared position");
        assert_eq!(position.copied_origin().unwrap().offset, source_end);
    }
}

#[test]
fn source_session_pop_mark_uses_the_rebound_command() {
    let fixture = Fixture::new("pop-mark-rebound");
    let mut runtime = rust_session(&fixture, 100);
    let view = runtime.navigation.selected_view_mut();
    let origin = view.command_mark();
    edge(view, Move::End);
    assert_ne!(view.command_mark(), origin);
    let map = &mut runtime.frame.input.keymap;
    map.set_modes(&RUST_MODE, &[]);
    map.bind_kbd_in(Scope::Major(RUST_MODE.name), "b", Command::Recenter)
        .unwrap();
    map.bind_kbd_in(Scope::Major(RUST_MODE.name), "B", Command::PopMark)
        .unwrap();
    assert_eq!(
        map.resolve_single(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE)),
        Resolution::Command(Command::Recenter)
    );
    let Resolution::Command(command) =
        map.resolve_single(KeyEvent::new(KeyCode::Char('B'), KeyModifiers::NONE))
    else {
        panic!("rebound pop-mark did not resolve")
    };
    assert!(
        runtime
            .navigation
            .selected_view_mut()
            .selected_named_command(command)
    );
    assert_eq!(runtime.navigation.selected_view().command_mark(), origin);
}
