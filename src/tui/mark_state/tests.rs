use super::*;
use crate::document::{OutlineDocument, mode};
use crate::tui::App;
use crate::tui::buffer::CommandEffects;
use crate::tui::frame_state::{Fixture, rust_session};

fn document_end(mode: &'static pere_core::mode::MajorMode, name: &str, text: &str) {
    let fixture = Fixture::new("whole-buffer-end");
    let path = fixture.path(name);
    let document = OutlineDocument::from_source(mode, text, &path);
    let mut view = App::from_document(&document, &path, 100, 30);
    assert_end(&mut view, text.len());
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
fn whole_buffer_end_rust() {
    let fixture = Fixture::new("whole-buffer-end");
    let mut runtime = rust_session(&fixture, 100);
    let view = runtime.navigation.selected_view_mut();
    let end = view.command_source().unwrap().0.len();
    assert_end(view, end);
}

fn assert_end(view: &mut dyn SelectedView, expected: usize) {
    run(view, Command::MarkWholeBuffer, false);
    run(view, Command::ExchangePointAndMark, false);
    let (_, byte, _) = view.command_source().unwrap();
    assert_eq!(byte, expected);
}
