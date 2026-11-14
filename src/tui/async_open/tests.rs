use super::*;
use std::{
    path::PathBuf,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

#[test]
fn failed_open_returns_an_error_without_blocking_the_caller() {
    let link = FileLink {
        path: PathBuf::from("/nonexistent/pere-async-open-test.rs"),
        revision: None,
        line: None,
        search: None,
        column: None,
    };
    let job = OpenJob::start(
        link,
        80,
        24,
        std::sync::Arc::new(crate::tui::keymap::registry::Registry::default()),
    );
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if let Some(result) = job.poll() {
            assert!(matches!(result, Err(error) if error.contains("pere-async-open-test.rs")));
            break;
        }
        assert!(Instant::now() < deadline, "open worker stopped responding");
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn automatic_source_open_detects_shebang_and_routes_document_cookie() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[
        ("script", b"#!/usr/bin/env python3\nprint(42)\n"),
        ("notes", b"# -*- org -*-\n* Heading\n"),
    ]);
    let link = |name: &str| FileLink {
        path: fixture.path().join(name),
        revision: None,
        line: None,
        search: None,
        column: None,
    };
    let source = OpenJob::start(
        link("script"),
        80,
        24,
        std::sync::Arc::new(crate::tui::keymap::registry::Registry::default()),
    )
    .inner
    .wait_result()
    .unwrap()
    .into_source();
    assert!(source.first_viewport_has_syntax_color());
    assert!(matches!(
        OpenJob::start(
            link("notes"),
            80,
            24,
            std::sync::Arc::new(crate::tui::keymap::registry::Registry::default())
        )
        .inner
        .wait_result()
        .unwrap(),
        Opened::Resolved(_)
    ));
}

#[test]
fn opened_source_has_its_first_syntax_viewport_ready() {
    let path = std::env::temp_dir().join(format!("pere-syntax-open-{}.rs", std::process::id()));
    std::fs::write(&path, "fn highlighted() { let value = 1; }\n").unwrap();
    let link = FileLink {
        path: path.clone(),
        revision: None,
        line: Some(1),
        search: None,
        column: None,
    };
    let job = OpenJob::start(
        link,
        80,
        24,
        std::sync::Arc::new(crate::tui::keymap::registry::Registry::default()),
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    let view = loop {
        if let Some(result) = job.poll() {
            break result.unwrap().into_source();
        }
        assert!(
            Instant::now() < deadline,
            "initial syntax viewport was not ready"
        );
        thread::sleep(Duration::from_millis(1));
    };
    assert!(view.first_viewport_ready());
    std::fs::remove_file(path).unwrap();
}

#[test]
fn prepared_mjs_mark_is_styled_at_its_restored_viewport() {
    let path = std::env::temp_dir().join(format!("pere-mark-preview-{}.mjs", std::process::id()));
    let mut content = String::new();
    for index in 0..300 {
        content.push_str(&format!(
            "export const item{index} = /sample/.test('sample');\n"
        ));
    }
    std::fs::write(&path, content).unwrap();
    let job = prepared_source(
        FileLink {
            path: path.clone(),
            revision: None,
            line: None,
            search: None,
            column: None,
        },
        crate::mode::mode_for(&path),
        SourceMark {
            exact: None,
            line: 250,
            column: 1,
            screen_offset: 4,
        },
        80,
        24,
        Some(6),
        None,
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    let view = loop {
        if let Some(result) = job.poll() {
            break result.unwrap().into_source();
        }
        assert!(Instant::now() < deadline, "mjs mark preview did not finish");
        thread::sleep(Duration::from_millis(1));
    };
    assert_eq!(view.mark().line, 250);
    assert!(view.first_viewport_ready());
    assert!(view.first_viewport_has_syntax_color());
    std::fs::remove_file(path).unwrap();
}

#[test]
fn prepared_source_uses_exact_captured_bytes_after_deletion() {
    let path = std::env::temp_dir().join(format!("pere-deleted-source-{}.rs", std::process::id()));
    let text = "fn retained() {}\n";
    std::fs::write(&path, text).unwrap();
    let resource = crate::resource::ResourceData::from_file(text.as_bytes().to_vec(), None, &path);
    let modified = resource.modified;
    std::fs::remove_file(&path).unwrap();
    let link = FileLink {
        path: path.clone(),
        revision: None,
        line: None,
        search: None,
        column: None,
    };
    assert!(captured_resource_is_usable(
        &link,
        &resource,
        &WorkerPermit::for_test()
    ));
    let job = prepared_source(
        link,
        crate::mode::mode_for(&path),
        SourceMark {
            exact: None,
            line: 1,
            column: 1,
            screen_offset: 0,
        },
        80,
        24,
        None,
        Some((resource, modified)),
    );
    let view = job.wait_result().unwrap().into_source();
    assert!(
        view.buffer
            .resource()
            .text()
            .unwrap()
            .contains("fn retained")
    );
}

#[test]
fn captured_source_does_not_hide_other_metadata_errors() {
    let root = std::env::temp_dir().join(format!("pere-unreadable-source-{}", std::process::id()));
    let parent = root.join("parent");
    std::fs::create_dir_all(&parent).unwrap();
    let path = parent.join("code.rs");
    std::fs::write(&path, "fn retained() {}\n").unwrap();
    let resource =
        crate::resource::ResourceData::from_file(b"fn retained() {}\n".to_vec(), None, &path);
    std::fs::remove_dir_all(&parent).unwrap();
    std::fs::write(&parent, "not a directory").unwrap();
    let link = FileLink {
        path,
        revision: None,
        line: None,
        search: None,
        column: None,
    };
    assert!(!captured_resource_is_usable(
        &link,
        &resource,
        &WorkerPermit::for_test()
    ));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn open_deadline_names_the_target() {
    let (inner, _send) = WorkerJob::expired_for_test();
    let job = OpenJob {
        inner: inner.into(),
        request: OpenRequest::Ordinary,
        target: "src/example.rs".to_owned(),
        file: None,
        note: None,
    };
    assert_eq!(job.opening_status(), "Opening src/example.rs…");
    assert!(
        matches!(job.poll(), Some(Err(error)) if error.contains("src/example.rs") && error.contains("timed out"))
    );
}

#[test]
fn queued_unpolled_borrowed_result_disposes_after_actual_send() {
    use crate::tui::buffer_store::{
        Availability, BufferStore, IdentityError, Provisional, ResourceKey,
    };
    struct DropProbe(mpsc::Sender<()>);
    impl Drop for DropProbe {
        fn drop(&mut self) {
            let _ = self.0.send(());
        }
    }
    let (signal, dropped) = mpsc::channel();
    let mut store = BufferStore::default();
    let registered = store
        .register(
            Provisional {
                key: ResourceKey(PathBuf::from("queued.org"), None),
                payload: DropProbe(signal),
            },
            &crate::mode::ORG_MODE,
        )
        .unwrap();
    let runtime = registered.lease.runtime();
    let borrowed = registered.begin_work().ok().unwrap();
    let job = WorkerJob::spawn("Queued lease disposal", move |_| Ok(borrowed));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !job.finished() {
        assert!(
            Instant::now() < deadline,
            "worker must finish its real send"
        );
        std::thread::yield_now();
    }
    assert_eq!(store.validate(runtime), Ok(Availability::CheckedOut));
    drop(job);
    dropped.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(store.validate(runtime), Err(IdentityError::InvalidBuffer));
}
