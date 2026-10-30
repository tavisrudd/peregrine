//! Ignored isearch and relayout benchmark harnesses.

use crate::tui::{App, Canvas, FoldLanding};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::path::Path;

fn typed_query_prefixes(query: &str) -> impl Iterator<Item = (char, &str)> + '_ {
    query
        .char_indices()
        .map(move |(start, character)| (character, &query[..start + character.len_utf8()]))
}

#[test]
fn typed_query_prefixes_handle_accented_characters() {
    assert_eq!(
        typed_query_prefixes("é").collect::<Vec<_>>(),
        vec![('é', "é")]
    );
}

#[test]
fn typed_query_prefixes_handle_cjk_characters() {
    assert_eq!(
        typed_query_prefixes("日本").collect::<Vec<_>>(),
        vec![('日', "日"), ('本', "日本")]
    );
}

#[test]
fn typed_query_prefixes_handle_combining_marks() {
    assert_eq!(
        typed_query_prefixes("e\u{301}").collect::<Vec<_>>(),
        vec![('e', "e"), ('\u{301}', "e\u{301}")]
    );
}

/// What typing an isearch query costs per key on a large document: each
/// key's `edit_search` and the frame after it, and the pieces of a key.
/// `PERE_ISEARCH_FILE=FILE [PERE_ISEARCH_QUERY=heading] [PERE_ISEARCH_OVERVIEW=1] cargo test --release
/// isearch_keystroke_harness -- --ignored --nocapture`.
#[test]
#[ignore = "manual isearch benchmark"]
fn isearch_keystroke_harness() {
    let path = std::env::var_os("PERE_ISEARCH_FILE").expect("PERE_ISEARCH_FILE names an Org file");
    let query = std::env::var("PERE_ISEARCH_QUERY").unwrap_or_else(|_| "heading 2999".to_owned());
    let text = std::fs::read_to_string(&path).unwrap();
    let mut app = App::new(&text, Path::new(&path), 100, 30);
    let mut canvas = Canvas::new(100, 30);
    app.draw(&mut canvas).unwrap();
    if std::env::var_os("PERE_ISEARCH_OVERVIEW").is_some() {
        // `S-TAB`: every heading folded, as `#+STARTUP: overview` opens.
        let (folded, _) = app.global_cycle_folds().unwrap();
        app.apply_folds(folded, FoldLanding::Heading);
        app.draw(&mut canvas).unwrap();
    }
    app.start_search(1);
    let typed = std::time::Instant::now();
    for (index, (character, prefix)) in typed_query_prefixes(&query).enumerate() {
        let typed_at = std::time::Instant::now();
        app.edit_search(KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE));
        let edit = typed_at.elapsed();
        let drawn_at = std::time::Instant::now();
        canvas.begin_frame(100, 30);
        app.draw(&mut canvas).unwrap();
        let draw = drawn_at.elapsed();
        let (matches, scan) = {
            let started = std::time::Instant::now();
            let matches = app.matches(prefix);
            (matches.len(), started.elapsed())
        };
        let reveal = {
            let started = std::time::Instant::now();
            let folds = app.folded.clone();
            app.reveal_line_matches(prefix, &crate::worker::WorkerPermit::for_test());
            app.folded = folds;
            started.elapsed()
        };
        eprintln!(
            "key {index} {character:?}: edit={edit:?} draw={draw:?} matches()={scan:?} ({matches} rows) reveal={reveal:?} staged={}",
            app.stage_start.is_some()
        );
    }
    eprintln!("bytes={} total={:?}", text.len(), typed.elapsed());
}

/// What a relayout costs (a fold, resize or theme change lays the
/// window out again: the render, the rows search reads and the link
/// hits): opens the document once, then lays it out `PERE_RELAYOUT_REPS`
/// times. Two runs at N and 2N repetitions difference out the open.
/// `PERE_RELAYOUT_FILE=FILE [PERE_RELAYOUT_COLS=100] [PERE_RELAYOUT_REPS=4]
/// cargo test --release relayout_harness -- --ignored --nocapture`.
#[test]
#[ignore = "manual relayout benchmark"]
fn relayout_harness() {
    let path = std::env::var_os("PERE_RELAYOUT_FILE").expect("PERE_RELAYOUT_FILE names a file");
    let number = |name: &str, default: usize| {
        std::env::var(name)
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(default)
    };
    let width = number("PERE_RELAYOUT_COLS", 100);
    let reps = number("PERE_RELAYOUT_REPS", 4);
    let text = std::fs::read_to_string(&path).unwrap();
    let mut app = App::new(&text, Path::new(&path), width, 30);
    let started = std::time::Instant::now();
    for _ in 0..reps {
        app.reflow(width, 30);
    }
    eprintln!(
        "file={} bytes={} cols={width} reps={reps} rows={} links={} total={:?}",
        path.to_string_lossy(),
        text.len(),
        app.view.source_lines.len(),
        app.link_hits().len(),
        started.elapsed()
    );
}
