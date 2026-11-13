use super::*;
use crate::tui::keymap::registry::prepare_fixture_registration;

#[test]
fn registration_publication_rejects_obsolete_and_foreign_snapshots_whole() {
    let fixture = Fixture::new("registration-publication");
    let mut runtime = session(&fixture, 100);
    let ready = prepare_fixture_registration(runtime.frame.input.keymap.registration_source());
    let obsolete = prepare_fixture_registration(runtime.frame.input.keymap.registration_source());
    let foreign = prepare_fixture_registration(Keymap::document_defaults().registration_source());
    let old = runtime.registry.clone();
    assert!(runtime.publish_registration(foreign).is_err());
    assert!(std::sync::Arc::ptr_eq(&old, &runtime.registry));
    runtime.publish_registration(ready).unwrap();
    let current = runtime.registry.clone();
    assert!(runtime.publish_registration(obsolete).is_err());
    assert!(std::sync::Arc::ptr_eq(&current, &runtime.registry));
    assert!(std::sync::Arc::ptr_eq(
        &current,
        &runtime.navigation.registry
    ));
    assert!(std::sync::Arc::ptr_eq(
        &current,
        runtime.frame.input.keymap.registry()
    ));
    assert!(old.lookup("ext/hello").is_none());
    assert!(current.lookup("ext/hello").is_some());
    let old_command = current.lookup("ext/hello").unwrap();
    let mut next_command = keymap::registry::spec("hello");
    next_command.namespace = &["next"];
    let next = runtime
        .frame
        .input
        .keymap
        .registration_source()
        .prepare_registration("next", &[next_command], Vec::new())
        .unwrap();
    runtime.publish_registration(next).unwrap();
    assert!(commands::registered(&mut runtime, old_command).is_ok());
    assert_eq!(keymap::registry::native_runs(&runtime), 1);
}

#[test]
fn registration_publication_keeps_current_prefix_and_captured_load_catalog() {
    use crate::tui::preview::{Landing, Request, Target};
    let fixture = Fixture::new("registration-captured-load");
    let mut runtime = session(&fixture, 100);
    let path = fixture.path("sample.derived");
    std::fs::write(&path, "* Heading\nText.\n").unwrap();
    let request = Request {
        registry: runtime.registry.clone(),
        target: Target {
            key: (path.clone(), None),
            landing: Landing::Start,
            text: None,
            preparation: None,
            search: None,
        },
        width: 100,
        height: 30,
        picker: buffer::PickerRows {
            rows: 0,
            contents_only: true,
            current_line: true,
        },
    };
    let old_mode = runtime.navigation.major_mode();
    let old_catalog = runtime.navigation.app.buffer.runtime().catalog().clone();
    let source = runtime.frame.input.keymap.registration_source();
    let (prepared, ready) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel();
    let pending = crate::worker::WorkerJob::spawn("Held registration", move |permit| {
        let pending = prepare_fixture_registration(source);
        prepared.send(()).unwrap();
        released.recv().unwrap();
        permit.check()?;
        Ok(pending)
    });
    ready.recv_timeout(Duration::from_secs(10)).unwrap();
    // Input/focus changes happen after preparation. Publication installs data
    // only, so it cannot restore the worker's obsolete window state.
    let left = WindowId::at(0);
    let right = WindowId::at(1);
    let keymap = &mut runtime.frame.input.keymap;
    keymap.set_modes(&crate::mode::ORG_MODE, &[keymap::Mode::Tree], &[]);
    keymap.select_window(left, right);
    keymap.set_modes(&crate::mode::RUST_MODE, &[], &[]);
    assert_eq!(
        keymap.feed(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE)),
        keymap::Resolution::Prefix
    );
    let before = keymap.which_key_choices().unwrap().prefix;
    release.send(()).unwrap();
    runtime
        .publish_registration(pending.wait_result().unwrap())
        .unwrap();
    assert_eq!(
        runtime
            .frame
            .input
            .keymap
            .which_key_choices()
            .unwrap()
            .prefix,
        before
    );
    assert_eq!(runtime.navigation.major_mode(), old_mode);
    assert!(std::sync::Arc::ptr_eq(
        &old_catalog,
        runtime.navigation.app.buffer.runtime().catalog()
    ));
    assert_eq!(
        runtime.frame.input.keymap.active_major_mode(),
        Some(crate::mode::RUST_MODE.name)
    );
    runtime.frame.input.keymap.select_window(right, left);
    assert_eq!(
        runtime.frame.input.keymap.active_major_mode(),
        Some(crate::mode::ORG_MODE.name)
    );
    let permit = crate::worker::WorkerPermit::for_test();
    let old_loaded = navigation::load_preview(&permit, &request).unwrap();
    let new_request = Request {
        registry: runtime.registry.clone(),
        ..request
    };
    let new_loaded = navigation::load_preview(&permit, &new_request).unwrap();
    assert_ne!(old_loaded.major_mode(), new_loaded.major_mode());
    assert_eq!(new_loaded.major_mode().name.local, "org-mode");
    assert_eq!(new_loaded.major_mode().name.namespace.segments(), &["ext"]);
    let mode = new_loaded.major_mode();
    let visit = runtime.navigation.set_major_mode(mode, 100, 30);
    runtime.navigation.finish_visit_for_test(visit, 100, 30);
    assert_eq!(runtime.navigation.major_mode(), mode);
    assert!(std::sync::Arc::ptr_eq(
        &runtime.registry.modes,
        runtime.navigation.app.buffer.runtime().catalog()
    ));
}
