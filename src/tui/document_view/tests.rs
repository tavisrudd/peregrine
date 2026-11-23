use super::App;
use super::reload::{Map, State};
use crate::document::mode::{Document, ORG_MODE};
use crate::document::{OrgDocument, OutlineDocument};
use crate::folds::StartupVisibility;
use crate::worker::WorkerPermit;
use pere_core::{capability::Entry, mode::MajorMode};
use std::{
    path::Path,
    sync::atomic::{AtomicUsize, Ordering},
};

struct CountingDocument {
    queries: AtomicUsize,
}

impl Document for CountingDocument {
    fn org_source(&self) -> bool {
        true
    }

    fn startup_visibility(&self, text: &str) -> StartupVisibility {
        self.queries.fetch_add(1, Ordering::Relaxed);
        OrgDocument.startup_visibility(text)
    }
}

#[test]
fn startup_visibility_queries_follow_preparation_and_section_boundaries() {
    let document_mode = Box::leak(Box::new(CountingDocument {
        queries: AtomicUsize::new(0),
    }));
    let capabilities = Box::leak(Box::new([Entry::leaked::<dyn Document>(document_mode)]));
    let mode = Box::leak(Box::new(MajorMode {
        parent: Some(&ORG_MODE),
        capabilities,
        ..MajorMode::BASE
    }));
    let path = Path::new("test.org");
    let text = "#+STARTUP: overview\n* First\nbody\n* Second\nbody\n";
    let whole = OutlineDocument::from_source(mode, text, path);
    let mut app = App::from_document(&whole, path, 80, 24);
    assert_eq!(document_mode.queries.load(Ordering::Relaxed), 1);
    assert!(!app.folded.is_empty());
    let _second = App::from_document(&whole, path, 80, 24);
    assert_eq!(document_mode.queries.load(Ordering::Relaxed), 1);

    let fresh = OutlineDocument::from_source(mode, text, path);
    let start = text.find("* Second").unwrap();
    let _section = App::from_document(&fresh.section(start..text.len()), path, 80, 24);
    assert_eq!(document_mode.queries.load(Ordering::Relaxed), 3);

    let state = State::capture(&mut app, false);
    let replacement =
        OutlineDocument::from_source(mode, "#+STARTUP: showeverything\n* First\nbody\n", path);
    let mut reloaded = App::from_document(&replacement, path, 80, 24);
    assert_eq!(document_mode.queries.load(Ordering::Relaxed), 4);
    assert!(reloaded.show_drawers);
    assert!(reloaded.folded.is_empty());
    let permit = WorkerPermit::for_test();
    let map = Map::new(&state, &replacement, &[], &permit).unwrap();
    state
        .restore_with_map(&mut reloaded, &map, &permit, true)
        .unwrap();
    assert_eq!(document_mode.queries.load(Ordering::Relaxed), 4);
    let _reused = App::from_document(&replacement, path, 80, 24);
    assert_eq!(document_mode.queries.load(Ordering::Relaxed), 4);
}

#[test]
fn section_keeps_its_own_startup_visibility() {
    let text = "#+STARTUP: overview\n* First\nbody\n* Second\nbody\n** Child\nchild body\n";
    let document = OutlineDocument::org(text);
    let start = text.find("* Second").unwrap();
    let section = document.section(start..text.len());
    let app = App::from_document(&section, Path::new("test.org"), 80, 24);
    assert!(app.folded.is_empty());
    assert!(!app.show_drawers);

    let text = "#+STARTUP: showeverything\n* First\nbody\n* Second\nbody\n";
    let document = OutlineDocument::org(text);
    let start = text.find("* Second").unwrap();
    let app = App::from_document(
        &document.section(start..text.len()),
        Path::new("test.org"),
        80,
        24,
    );
    assert!(!app.show_drawers);
    assert!(app.folded.is_empty());
}
