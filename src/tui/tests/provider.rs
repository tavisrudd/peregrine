//! Borrowed provider defaults and the ignored provider harness.

use crate::document::literals::Literals;
use crate::document::prepared_text::Projection;
use std::{path::Path, time::Duration};

#[test]
fn borrowing_session_navigation_defaults_does_not_allocate() {
    let messages = crate::tui::MessageLog::default();
    let keymap = crate::tui::keymap::Keymap::document_defaults(crate::test_fixtures::catalog());
    let defaults = std::sync::Arc::new(crate::resource::NavigationContext {
        directory: "/session-launch".into(),
        project_root: None,
    });
    let _ = super::support::generated_session(
        &messages,
        &keymap,
        &crate::document::mode::ORG_MODE,
        &defaults,
    );
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            let session = super::support::generated_session(
                &messages,
                &keymap,
                &crate::document::mode::ORG_MODE,
                &defaults,
            );
            assert!(std::sync::Arc::ptr_eq(
                session.navigation.unwrap(),
                &defaults
            ));
        }
    });
    assert_eq!(allocations, 0);
}

/// Run this retained test executable in a private PTY, wait for the
/// "Delivered while idle" heading, then quit with q. No keyboard input
/// is needed for the scheduled provider deadline or shared publication.
#[test]
#[ignore = "interactive generic provider acceptance"]
fn mode_provider_idle_harness() {
    use crate::document::OutlineDocument;
    use crate::tui::run;
    use std::borrow::Cow;
    let path = Path::new("__c296_idle.org");
    let resource = crate::resource::ResourceData::new(b"* Waiting for update\n".to_vec(), None);
    let prepared = OutlineDocument::prepare_resource(
        &crate::document::mode::runtime::test_provider::MODE,
        resource.clone(),
        path,
        crate::document::Escapes::Dropped,
        &crate::test_fixtures::catalog(),
    )
    .unwrap();
    let text = "* Delivered while idle\nNo key was needed to publish this update.\n";
    let content = crate::document::mode::runtime::Content {
        resource,
        projection: Projection {
            anchors: Default::default(),
            appearance: Vec::new(),
            actions: Default::default(),
            text: Cow::Owned(text.to_owned()),
            literals: Literals::default(),
            source_spans: Vec::new(),
            origins: Some(crate::document::origins::Origins::new(text, Vec::new()).unwrap()),
        },
        diagnostics: Default::default(),
    };
    crate::document::mode::runtime::test_provider::fixture(path)
        .schedule(Duration::from_millis(800), content);
    run(
        &prepared,
        path,
        None,
        None,
        false,
        crate::tui::FileStartup {
            result_file: None,
            duplicate: None,
            extra_files: &[],
            fps: None,
            escape_time: None,
            early: None,
            full_usage: None,
            catalog: &crate::test_fixtures::catalog(),
            build: crate::BuildIdentity::DEV,
        },
    )
    .unwrap();
}
