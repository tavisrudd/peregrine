//! A mode family from a crate of its own (`pere-sample-mode`, which only the
//! tests depend on) joins the application's catalog without an edit to
//! `pere-core`, this library or another package: its file opens in its major
//! mode, its command runs through `execute`, and its minor mode switches on
//! in one window and runs its key's command there (C1253).

use super::{Locals, echo, keyed, named};
use crate::tui::frame_state::{Fixture, SessionRuntime, session};
use crate::tui::input_orchestration::activate_key_modes;
use crate::tui::keymap::{Command, Keymap, Resolution};
use crate::tui::navigation::{DocumentBuffer, Navigation};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use pere_core::command_name::NameDisplay;
use pere_core::mode::Catalog;
use pere_sample_mode::{EXTENSION, GREETING, SAMPLE, SAMPLE_MODE, STAMP};
use std::sync::Arc;

/// The application's packages followed by the sample package, as the
/// binary's list would be with one more entry.
fn catalog() -> Catalog {
    let mut packages = crate::test_fixtures::APPLICATION_PACKAGES.to_vec();
    packages.push(&SAMPLE);
    Catalog::new(Box::leak(packages.into_boxed_slice()))
}

/// A session showing a sample file, whose mode the catalog's loader chose
/// and whose keymap and registry are built from that catalog.
fn sample_session(fixture: &Fixture) -> SessionRuntime {
    let catalog = catalog();
    let path = fixture.path(&format!("notes.{EXTENSION}"));
    let text = "A sample line\nAnother line\n";
    std::fs::write(&path, text).unwrap();
    let mode = catalog.mode_for(&path);
    assert_eq!(mode, &SAMPLE_MODE, "the loader picks the sample mode");
    let document = crate::document::OutlineDocument::from_source(mode, text, &path);
    let app = crate::tui::App::from_document(&document, &path, 100, 30);
    let navigation = Navigation::new(
        DocumentBuffer::new(app, document).app,
        None,
        false,
        path.clone(),
    );
    // Show the sample file in the standard session's frame.
    let mut runtime = session(fixture, 100);
    runtime.navigation = navigation;
    runtime.navigation.current_path = path;
    let mut keymap = Keymap::document_defaults(Arc::new(catalog));
    keymap.set_modes(runtime.navigation.major_mode(), &[]);
    runtime.registry = keymap.registry().clone();
    runtime.navigation.registry = runtime.registry.clone();
    runtime
        .navigation
        .app
        .configure_registry(runtime.registry.clone());
    runtime.frame.input.keymap = keymap;
    runtime
}

#[test]
fn the_sample_family_opens_runs_and_toggles_without_a_core_edit() {
    let fixture = Fixture::new("sample-mode-family");
    let path = fixture.path(&format!("notes.{EXTENSION}"));
    assert_ne!(
        crate::test_fixtures::CATALOG.mode_for(&path),
        &SAMPLE_MODE,
        "the application's own catalog does not know the sample mode"
    );
    let mut runtime = sample_session(&fixture);
    assert_eq!(runtime.navigation.major_mode(), &SAMPLE_MODE);

    // The major mode's command runs through the executor.
    let greet = runtime.registry.lookup("sample/sample-greet").unwrap();
    assert!(matches!(greet, Command::Registered(_)));
    // `M-x` drops only the `core` root, so the sample name shows qualified.
    assert_eq!(
        greet.identity().render(NameDisplay::DropCore),
        "sample/sample-greet"
    );
    assert!(greet.available(&crate::tui::command_context(&runtime)));
    let mut locals = Locals::new(&runtime);
    locals.run(&mut runtime, greet, named()).unwrap();
    assert_eq!(echo(&runtime).as_deref(), Some(GREETING));

    // The minor mode has its own toggle command, and its key's command
    // belongs to the window that switched it on.
    let toggle = runtime.registry.lookup("sample/sample-marks-mode").unwrap();
    let stamp = runtime
        .registry
        .lookup("sample/sample-marks-stamp")
        .unwrap();
    locals
        .run(&mut runtime, Command::SplitWindowRight, named())
        .unwrap();
    let first = runtime.frame.selection.selected();
    let press = |runtime: &mut SessionRuntime| {
        let maps = &mut runtime.frame.input;
        activate_key_modes(&runtime.navigation, &maps.overlay, &mut maps.keymap);
        let keymap = &mut runtime.frame.input.keymap;
        keymap.feed(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        keymap.feed(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE))
    };
    assert_ne!(press(&mut runtime), Resolution::Command(stamp));
    locals.run(&mut runtime, toggle, named()).unwrap();
    assert_eq!(
        echo(&runtime).as_deref(),
        Some("sample/sample-marks-mode enabled in this window")
    );
    assert_eq!(press(&mut runtime), Resolution::Command(stamp));
    locals
        .run(&mut runtime, stamp, keyed(KeyCode::Char('s')))
        .unwrap();
    assert_eq!(echo(&runtime).as_deref(), Some(STAMP));

    locals
        .run(&mut runtime, Command::OtherWindow, named())
        .unwrap();
    assert_ne!(runtime.frame.selection.selected(), first);
    assert_ne!(press(&mut runtime), Resolution::Command(stamp));
}
