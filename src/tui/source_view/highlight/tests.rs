use super::*;
use crate::faces::SyntaxFaces;
use crate::mode::mode_for;
use crate::syntax_assets::default_syntax_theme;
use std::ptr;

#[test]
fn source_theme_shares_the_document_default_and_preserves_bat_lookup() {
    let default = theme(None);
    let shared = default_syntax_theme();
    assert!(ptr::eq(default, shared));
    let bat = HighlightingAssets::from_binary();
    assert_eq!(
        theme(Some(SyntaxTheme::named("Nord"))),
        bat.get_theme("Nord")
    );
    assert_eq!(
        theme(Some(SyntaxTheme::named("peregrine-unknown-theme-test"))),
        bat.get_theme("")
    );
}

#[test]
fn named_mode_syntax_tokens_exist_in_the_shipped_assets() {
    let assets = Assets::load();
    for mode in crate::test_fixtures::CATALOG.mode_commands() {
        if let Some(token) = mode.highlight().syntax() {
            assert!(
                assets
                    .shared
                    .syntax_set
                    .find_syntax_by_token(token)
                    .or_else(|| { find_extra_syntax(token).map(|(_, found)| found) })
                    .is_some(),
                "{} requests unavailable syntax {token}",
                mode.name
                    .render(crate::command_name::NameDisplay::Qualified)
            );
        }
    }
}

#[test]
fn content_selected_mode_owns_syntax_even_with_a_conflicting_filename() {
    let source = b"# -*- python -*-\ndef answer():\n    return True\n";
    let assets = Assets::load();
    let reference = assets
        .highlighter(source, Path::new("reference.py"), Some("Python"), None)
        .unwrap()
        .highlight(0, true, false)
        .unwrap()
        .unwrap()
        .rows;
    for path in [Path::new("script.rs"), Path::new("script")] {
        let mode = crate::mode::mode_for_content(path, source);
        assert_eq!(mode, &pere_lang::modes::PYTHON_MODE);
        let actual = assets
            .highlighter(source, path, mode.highlight().syntax(), None)
            .unwrap()
            .highlight(0, true, false)
            .unwrap()
            .unwrap()
            .rows;
        assert_eq!(actual, reference);
    }
    let filename_only = assets
        .highlighter(source, Path::new("script.rs"), None, None)
        .unwrap()
        .highlight(0, true, false)
        .unwrap()
        .unwrap()
        .rows;
    assert_ne!(
        reference, filename_only,
        "fixture distinguishes Python from filename-selected Rust"
    );
}

#[test]
fn generic_config_fallback_colors_tokens_and_preserves_exact_preview_text() {
    let source = b"# a comment\nname = \"quoted value\"\ncount = 42\n";
    let path = Path::new("ordinary.conf");
    let assets = Assets::load();
    let mode = crate::mode::mode_for(path);
    let mut highlighter = assets
        .highlighter_with_fallback(
            source,
            None,
            path,
            mode.highlight().syntax(),
            mode.highlight().fallback_syntax(),
            None,
        )
        .unwrap();
    let chunk = highlighter.highlight(0, true, true).unwrap().unwrap();
    let rows: Vec<_> = chunk
        .rows
        .iter()
        .map(|row| pere_text::strip_ansi(row))
        .collect();
    assert_eq!(
        rows,
        ["# a comment", "name = \"quoted value\"", "count = 42"]
    );
    assert!(
        chunk.typed.as_ref().unwrap().row(1).unwrap().runs.len() > 1,
        "quoted values have a distinct token style"
    );
    let excerpt = highlight_excerpt(
        "name = \"quoted value\"",
        path,
        None,
        mode_for(path),
        None,
        &crate::worker::WorkerPermit::for_test(),
    )
    .unwrap();
    assert_eq!(pere_text::strip_ansi(&excerpt), "name = \"quoted value\"");
    assert_eq!(excerpt, chunk.rows[1]);
}

#[test]
fn generic_config_repeated_lines_keep_consistent_faces() {
    let source = b"set $name value\n# note\nset $name value\n### Section\n# note\nset $name value\n# note\nname = \"quoted value\"\n";
    let assets = Assets::load();
    for path in [Path::new("ordinary.conf"), Path::new("config")] {
        let mode = mode_for(path);
        let mut highlighter = assets
            .highlighter_with_fallback(
                source,
                None,
                path,
                mode.highlight().syntax(),
                mode.highlight().fallback_syntax(),
                None,
            )
            .unwrap();
        let chunk = highlighter.highlight(0, true, true).unwrap().unwrap();
        let typed = chunk.typed.as_ref().unwrap();
        let face = |row| typed.row(row).unwrap().runs[0].face;
        assert_eq!(face(0), face(2), "repeated keywords: {path:?}");
        assert_eq!(face(0), face(5), "repeated keywords: {path:?}");
        for row in [3, 4, 6] {
            assert_eq!(face(1), face(row), "comment row {row}: {path:?}");
        }
        assert_ne!(face(1), face(0), "comments have a distinct face: {path:?}");
        assert!(
            typed.row(7).unwrap().runs.len() > 1,
            "quoted value: {path:?}"
        );
    }
}

#[test]
fn config_fallback_preserves_existing_specialized_grammars() {
    let assets = Assets::load();
    for (name, text) in [
        ("example.ini", "[section]\nkey = value\n"),
        ("example.properties", "key = value\n"),
        ("example.service", "[Service]\nExecStart=/bin/true\n"),
        ("nginx.conf", "server {\n    listen 80;\n}\n"),
        (
            "/etc/nginx/sites-enabled/test.conf",
            "server { listen 80; }\n",
        ),
        (".gitconfig", "[core]\n    editor = emacs\n"),
        (".env", "TOKEN=\"quoted value\"\n"),
    ] {
        let path = Path::new(name);
        let expected = assets
            .highlighter(text.as_bytes(), path, None, None)
            .unwrap()
            .highlight(0, true, false)
            .unwrap()
            .unwrap()
            .rows;
        let actual = assets
            .highlighter_with_fallback(text.as_bytes(), None, path, None, Some("DotENV"), None)
            .unwrap()
            .highlight(0, true, false)
            .unwrap()
            .unwrap()
            .rows;
        assert_eq!(actual, expected, "{name}");
    }
}
use bat::{Input, PrettyPrinter};

#[test]
fn normalized_excerpt_text_falls_back_without_shifting_match_offsets() {
    let text = "\u{feff}fn matched() {}";
    let styled = highlight_excerpt(
        text,
        Path::new("example.rs"),
        None,
        mode_for(Path::new("example.rs")),
        None,
        &crate::worker::WorkerPermit::for_test(),
    );
    assert!(
        styled
            .as_ref()
            .is_none_or(|value| pere_text::strip_ansi(value) == text)
    );
}

#[test]
fn bounded_excerpts_keep_text_and_use_the_requested_syntax_theme() {
    let source = "let needle = 123;";
    let path = Path::new("source.rs");
    let permit = crate::worker::WorkerPermit::for_test();
    let default = highlight_excerpt(source, path, None, mode_for(path), None, &permit).unwrap();
    let (themes, problems) =
        crate::tui::theme::parse_faces_file("[themes.nord]\nsyntax-theme = \"Nord\"\n");
    assert!(problems.is_empty());
    let nord = highlight_excerpt(
        source,
        path,
        themes.themes["nord"].settings.syntax_theme,
        mode_for(path),
        None,
        &permit,
    )
    .unwrap();
    assert_eq!(pere_text::strip_ansi(&default), source);
    assert_eq!(pere_text::strip_ansi(&nord), source);
    assert_ne!(default, nord);
    assert!(
        highlight_excerpt(&"x".repeat(1025), path, None, mode_for(path), None, &permit).is_none()
    );
    assert!(
        highlight_excerpt("first\nsecond", path, None, mode_for(path), None, &permit).is_none()
    );
}

#[test]
fn tree_excerpts_obey_admission_and_cancellation() {
    let path = Path::new("misleading.txt");
    let (mode, colours) = (&pere_lang::modes::RUST_MODE, Some(SyntaxColours::default()));
    let permit = crate::worker::WorkerPermit::for_test();
    for text in [
        "",
        "first\nsecond",
        "first\rsecond",
        "\x1b[31mtext",
        &"x".repeat(1025),
    ] {
        assert!(highlight_excerpt(text, path, None, mode, colours, &permit).is_none());
    }
    let text = "x".repeat(1024);
    let styled = highlight_excerpt(&text, path, None, mode, colours, &permit).unwrap();
    assert_eq!(pere_text::strip_ansi(&styled), text);
    let normalized = "\u{feff}fn answer()";
    assert!(
        highlight_excerpt(normalized, path, None, mode, colours, &permit)
            .as_ref()
            .is_none_or(|styled| pere_text::strip_ansi(styled) == normalized)
    );

    let (started, ready) = std::sync::mpsc::channel();
    let (release, wait) = std::sync::mpsc::channel();
    let job = crate::worker::WorkerJob::spawn("cancel excerpt", move |permit| {
        started.send(()).unwrap();
        wait.recv().unwrap();
        Ok(highlight_excerpt(
            "fn answer()",
            path,
            None,
            mode,
            colours,
            permit,
        ))
    });
    ready.recv().unwrap();
    job.cancel();
    release.send(()).unwrap();
    assert_eq!(job.wait_result().unwrap(), None);
}

fn bat_rows(source: &[u8], path: &Path) -> Vec<String> {
    let mut printer = PrettyPrinter::new();
    printer
        .line_numbers(false)
        .grid(false)
        .header(false)
        .snip(false)
        .theme("Nord")
        .input(Input::from_bytes(source).name(path))
        .term_width(100);
    let mut rendered = String::new();
    printer.print_with_writer(Some(&mut rendered)).unwrap();
    rendered
        .lines()
        .map(|line| line.trim_end_matches('\r').to_owned())
        .collect()
}

fn chunked_rows(source: &[u8], path: &Path, order: &[usize]) -> Vec<String> {
    let assets = Assets::load();
    let mut highlighter = assets.highlighter(source, path, None, nord()).unwrap();
    let count = highlighter.chunk_count();
    let mut chunks = vec![None; count];
    for &chunk in order.iter().filter(|chunk| **chunk < count) {
        while highlighter.reachable() <= chunk {
            let next = highlighter.reachable() - 1;
            highlighter.highlight(next, false, false).unwrap();
        }
        chunks[chunk] = Some(
            highlighter
                .highlight(chunk, true, false)
                .unwrap()
                .unwrap()
                .rows,
        );
    }
    for (chunk, rows) in chunks.iter_mut().enumerate() {
        if rows.is_none() {
            *rows = Some(
                highlighter
                    .highlight(chunk, true, false)
                    .unwrap()
                    .unwrap()
                    .rows,
            );
        }
    }
    chunks.into_iter().flatten().flatten().collect()
}

fn embedded_chunked_rows(
    source: &[u8],
    path: &Path,
    regions: Vec<pere_syntax::highlight::EmbeddedRegion>,
    order: &[usize],
) -> Vec<String> {
    let assets = Assets::load();
    let mut highlighter = assets.highlighter(source, path, None, nord()).unwrap();
    highlighter.set_embedded_regions(regions).unwrap();
    let mut chunks = vec![None; highlighter.chunk_count()];
    let count = chunks.len();
    for &chunk in order.iter().filter(|chunk| **chunk < count) {
        while highlighter.reachable() <= chunk {
            let next = highlighter.reachable() - 1;
            highlighter.highlight(next, false, false).unwrap();
        }
        chunks[chunk] = Some(
            highlighter
                .highlight(chunk, true, false)
                .unwrap()
                .unwrap()
                .rows,
        );
    }
    for (chunk, rows) in chunks.iter_mut().enumerate() {
        if rows.is_none() {
            *rows = Some(
                highlighter
                    .highlight(chunk, true, false)
                    .unwrap()
                    .unwrap()
                    .rows,
            );
        }
    }
    chunks.into_iter().flatten().flatten().collect()
}

#[test]
#[ignore = "manual cold source context attribution"]
fn source_context_profile() {
    use std::hash::{Hash, Hasher};
    let path = std::env::var("PERE_CONTEXT_FILE").expect("PERE_CONTEXT_FILE fixture");
    let source = std::fs::read(&path).unwrap();
    let total = source.split_inclusive(|byte| *byte == b'\n').count();
    let target = total * 2 / 3;
    let chunk = target / super::super::CHUNK;
    let start = target % super::super::CHUNK;
    let offsets: Vec<_> = (start..(start + 30).min(super::super::CHUNK)).collect();
    let assets = Assets::load();
    for round in 1..=3 {
        let wall = std::time::Instant::now();
        let cpu = crate::alloc_count::thread_cpu_time();
        let ((highlighted, parsed), allocations) = crate::alloc_count::count_allocations(|| {
            let mut highlighter = assets
                .highlighter(&source, Path::new(&path), None, None)
                .unwrap();
            let rows = highlighter
                .highlight_visible(chunk, &offsets, true)
                .unwrap();
            (rows, highlighter.parsed_lines)
        });
        let cpu = crate::alloc_count::thread_cpu_time() - cpu;
        let elapsed = wall.elapsed();
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        highlighted.rows.hash(&mut hash);
        println!(
            "context bytes={} lines={total} target={} round={round} parsed={parsed} allocations={allocations} wall_us={} cpu_us={} hash={:x}",
            source.len(),
            target + 1,
            elapsed.as_micros(),
            cpu.as_micros(),
            hash.finish()
        );
    }
}

#[test]
fn context_advancement_does_not_collect_discarded_row_regions() {
    let assets = Assets::load();
    for (path, text) in [
        ("x.txt", "ordinary contents\n"),
        ("x.rs", "let value = 42;\n"),
    ] {
        for count in [32, 64] {
            let source = text.repeat(count + 2);
            let mut counts = [0; 2];
            for (index, collect) in [false, true].into_iter().enumerate() {
                let mut highlighter = assets
                    .highlighter(source.as_bytes(), Path::new(path), None, None)
                    .unwrap();
                // Keep checkpoint cloning outside this per-line work count.
                highlighter.chunk = count + 3;
                let mut state = highlighter.state_at(0).unwrap();
                highlighter
                    .run_rows(0..1, &mut state, collect, true, |_, _, _| {})
                    .unwrap();
                let mut visited = 0;
                let ((), allocations) = crate::alloc_count::count_allocations(|| {
                    highlighter
                        .run_rows(
                            1..count + 1,
                            &mut state,
                            collect,
                            true,
                            |line, regions, _| {
                                assert_eq!(line, text);
                                assert_eq!(regions.is_empty(), !collect);
                                visited += 1;
                            },
                        )
                        .unwrap();
                });
                assert_eq!(visited, count);
                counts[index] = allocations;
            }
            assert!(
                counts[1] >= counts[0] + count as u64,
                "{path}: omitted/collected {:?} for {count} lines",
                counts
            );
            if path == "x.txt" {
                // Syntect still makes five parser-operation allocations per
                // plain row. This ceiling excludes the removed region
                // owner.
                assert!(
                    counts[0] <= 5 * count as u64,
                    "legacy plain parser debt: {:?}",
                    counts
                );
            }
        }
    }
}

#[test]
fn partial_context_progress_uses_the_nearest_saved_state() {
    let source: String = (0..1200).map(|i| format!("fn f{i}() {{}}\n")).collect();
    let assets = Assets::load();
    let mut highlighter = assets
        .highlighter(source.as_bytes(), Path::new("x.rs"), None, None)
        .unwrap();
    highlighter.highlight_visible(0, &[0, 1, 2], true).unwrap();
    highlighter.highlight(0, false, false).unwrap();
    assert_eq!(highlighter.parsed_lines, super::super::CHUNK);
    highlighter.highlight_visible(1, &[2, 3], true).unwrap();
    assert_eq!(highlighter.parsed_lines, super::super::CHUNK + 4);
    for chunk in 1..7 {
        highlighter.highlight(chunk, false, false).unwrap();
    }
    highlighter.highlight_visible(0, &[0, 1], true).unwrap();
    let before = highlighter.parsed_lines;
    highlighter.highlight(6, true, true).unwrap();
    assert_eq!(
        highlighter.parsed_lines - before,
        super::super::CHUNK,
        "an earlier cursor must not bypass a closer checkpoint"
    );
}

#[test]
fn source_workers_share_assets_but_keep_independent_parser_state() {
    let assets = Assets::load();
    let identity = assets.shared as *const SharedAssets as usize;
    let worker = std::thread::spawn(|| Assets::load().shared as *const SharedAssets as usize);
    assert_eq!(worker.join().unwrap(), identity);
    let path = Path::new("x.rs");
    let mut comment = assets
        .highlighter(b"/* open\nstill comment\n", path, None, None)
        .unwrap();
    comment.highlight_visible(0, &[0, 1], true).unwrap();
    let source = b"fn fresh() {}\n";
    let mut fresh = assets.highlighter(source, path, None, nord()).unwrap();
    let row = fresh.highlight_visible(0, &[0], true).unwrap();
    assert_eq!(row.rows[0], bat_rows(source, path)[0]);
}

#[test]
fn viewport_rows_stop_at_the_last_visible_line_and_keep_syntax_context() {
    let source: String = (0..400)
        .map(|i| match i % 7 {
            0 => "/* comment\n".to_owned(),
            1 => "still comment */\n".to_owned(),
            _ => format!("let v{i} = \"{i}\";\n"),
        })
        .collect();
    let assets = Assets::load();
    let path = Path::new("viewport.rs");
    let expected = bat_rows(source.as_bytes(), path);
    let mut highlighter = assets
        .highlighter(source.as_bytes(), path, None, nord())
        .unwrap();
    for offsets in [vec![0, 1, 2, 3, 4], vec![5, 6, 7, 8], vec![12, 13, 20]] {
        let result = highlighter.highlight_visible(0, &offsets, true).unwrap();
        assert_eq!(highlighter.parsed_lines, offsets.last().unwrap() + 1);
        let typed = result.typed.unwrap();
        for (offset, row) in result.rows.iter().enumerate() {
            if offsets.contains(&offset) {
                assert_eq!(row, &expected[offset]);
                assert!(typed.row(offset).is_some());
            } else {
                assert!(row.is_empty(), "offscreen row {offset} was emitted");
                assert!(typed.row(offset).is_none());
            }
        }
    }
    let full = highlighter.highlight(0, true, true).unwrap().unwrap();
    assert_eq!(full.rows, expected[..super::super::CHUNK]);
    let earlier = highlighter.highlight_visible(0, &[2, 3], true).unwrap();
    assert_eq!(earlier.rows[2], expected[2]);
    assert_eq!(earlier.rows[3], expected[3]);
}

#[test]
fn chunked_rows_match_bat_in_any_request_order() {
    use crate::test_fixtures::fixture;
    // Embedded, so the test does not read the checkout it was built in.
    let mut cases: Vec<(std::path::PathBuf, Vec<u8>)> = [
        fixture!("src/tui/source_view.rs"),
        fixture!("crates/pere-lang/src/outline/elisp.rs"),
        fixture!("Cargo.toml"),
        fixture!("README.md"),
        fixture!("tests/corpus/agents-guide.md"),
    ]
    .iter()
    .map(|(name, source)| (name.into(), source.to_vec()))
    .collect();
    cases.push((
        "x.py".into(),
        b"#!/usr/bin/env python3\nclass A:\n    '''doc\n    string'''\n    def f(self):\n        return 1\n"
            .to_vec(),
    ));
    cases.push((
        "noext".into(),
        b"#!/bin/sh\necho \"hi\" # comment\n".to_vec(),
    ));
    cases.push((
        "x.go".into(),
        b"package main\n\n/* open\ncomment */\nfunc (a A) String() string {\n\treturn \"a\"\r\n}"
            .to_vec(),
    ));
    cases.push(("long.rs".into(), {
        let mut long = b"// long\nlet s = \"".to_vec();
        long.extend(std::iter::repeat_n(b'x', LONG_LINE + 10));
        long.extend_from_slice(b"\";\nfn after() {}\n");
        long
    }));
    cases.push((
        "bom.rs".into(),
        "\u{feff}fn main() {}\n".as_bytes().to_vec(),
    ));
    for (path, source) in cases {
        let expected = bat_rows(&source, &path);
        assert_eq!(
            chunked_rows(&source, &path, &[]),
            expected,
            "{}",
            path.display()
        );
        assert_eq!(
            chunked_rows(&source, &path, &[9, 3, 0, 20, 1]),
            expected,
            "{}",
            path.display()
        );
    }
}

#[test]
fn embedded_shell_regions_keep_yaml_and_source_text_intact() {
    let source =
        b"run: |\n  # shell comment\n  echo \"$HOME\"\n  printf '%s\\n' done\nafter: true\n";
    let path = Path::new("block.yaml");
    let expected = bat_rows(source, path);
    let embedded = embedded_chunked_rows(
        source,
        path,
        vec![pere_syntax::highlight::EmbeddedRegion {
            lines: 1..4,
            indent: 2,
            syntax: Some("sh"),
        }],
        &[],
    );
    assert_eq!(embedded.len(), expected.len());
    assert_eq!(embedded[0], expected[0], "the YAML header keeps its style");
    assert_eq!(embedded[4], expected[4], "the YAML body resumes afterward");
    assert_eq!(
        embedded
            .iter()
            .map(|row| pere_text::strip_ansi(row))
            .collect::<Vec<_>>(),
        expected
            .iter()
            .map(|row| pere_text::strip_ansi(row))
            .collect::<Vec<_>>(),
        "syntax composition preserves every source byte"
    );
    assert_ne!(
        embedded[1], expected[1],
        "shell comments replace scalar color"
    );
    assert_ne!(
        embedded[2], expected[2],
        "shell syntax applies to each body row"
    );
    assert_eq!(embedded[4], expected[4], "the adjacent scalar stays YAML");

    let assets = Assets::load();
    let mut typed = assets.highlighter(source, path, None, None).unwrap();
    typed
        .set_embedded_regions(vec![pere_syntax::highlight::EmbeddedRegion {
            lines: 1..4,
            indent: 2,
            syntax: Some("sh"),
        }])
        .unwrap();
    let typed = typed
        .highlight_visible(0, &[1, 2, 3], true)
        .unwrap()
        .typed
        .unwrap();
    assert!(!typed.row(1).unwrap().runs.is_empty());
    assert!(!typed.row(2).unwrap().runs.is_empty());
    assert!(!typed.row(3).unwrap().runs.is_empty());
}

#[test]
fn embedded_state_survives_chunk_boundaries_and_out_of_order_requests() {
    let mut source = String::new();
    for index in 0..super::super::CHUNK - 2 {
        writeln!(source, "before_{index}: value").unwrap();
    }
    source.push_str("run: |\n  # shell comment\n  cat <<'EOF'\n  body\n  EOF\nafter: true\n");
    let path = Path::new("block.yaml");
    let first = super::super::CHUNK - 1;
    let regions = vec![pere_syntax::highlight::EmbeddedRegion {
        lines: first..first + 4,
        indent: 2,
        syntax: Some("sh"),
    }];
    let ordered = embedded_chunked_rows(source.as_bytes(), path, regions.clone(), &[]);
    let sparse = embedded_chunked_rows(source.as_bytes(), path, regions, &[3, 1, 0, 2]);
    assert_eq!(sparse, ordered);
    let base = bat_rows(source.as_bytes(), path);
    assert_eq!(ordered[first - 1], base[first - 1]);
    assert_eq!(ordered[first + 4], base[first + 4]);
    assert_ne!(ordered[first], base[first]);
}

#[test]
fn embedded_sparse_checkpoints_survive_retheme_and_far_first_access() {
    let source = format!(
        "run: |\n{}",
        (0..super::super::CHUNK * 24)
            .map(|line| format!("  # shell comment {line}\n"))
            .collect::<String>()
    );
    let path = Path::new("block.yaml");
    let region = pere_syntax::highlight::EmbeddedRegion {
        lines: 1..super::super::CHUNK * 24 + 1,
        indent: 2,
        syntax: Some("sh"),
    };
    let assets = Assets::load();
    let (themes, problems) =
        crate::tui::theme::parse_faces_file("[themes.nord]\nsyntax-theme = \"Nord\"\n");
    assert!(problems.is_empty());
    let nord = themes.themes["nord"].settings.syntax_theme;
    let theme_assets = Assets::load();

    let mut dense = assets
        .highlighter(source.as_bytes(), path, None, None)
        .unwrap();
    dense.set_embedded_regions(vec![region.clone()]).unwrap();
    dense.retheme(theme_assets.theme(nord));
    let expected: Vec<_> = (0..dense.chunk_count())
        .map(|chunk| dense.highlight(chunk, true, false).unwrap().unwrap().rows)
        .collect();

    let mut sparse = assets
        .highlighter(source.as_bytes(), path, None, None)
        .unwrap()
        .with_max_checkpoints(4);
    sparse.set_embedded_regions(vec![region]).unwrap();
    while sparse.reachable() <= 20 {
        let next = sparse.reachable() - 1;
        sparse.highlight(next, false, false).unwrap();
    }
    sparse.retheme(theme_assets.theme(nord));
    for chunk in [20, 1, 17, 0, 23, 4] {
        while sparse.reachable() <= chunk {
            let next = sparse.reachable() - 1;
            sparse.highlight(next, false, false).unwrap();
        }
        let rows = sparse.highlight(chunk, true, false).unwrap().unwrap().rows;
        assert_eq!(rows, expected[chunk], "chunk {chunk}");
    }
    assert!(sparse.checkpoints.len() <= 4);
}

#[test]
fn embedded_unknown_syntax_uses_plain_body_style() {
    let source = b"run: |\n  ambiguous words\nafter: true\n";
    let path = Path::new("block.yaml");
    let base = bat_rows(source, path);
    let plain = embedded_chunked_rows(
        source,
        path,
        vec![pere_syntax::highlight::EmbeddedRegion {
            lines: 1..2,
            indent: 2,
            syntax: None,
        }],
        &[],
    );
    assert_eq!(
        pere_text::strip_ansi(&plain[1]),
        pere_text::strip_ansi(&base[1])
    );
    assert_ne!(
        plain[1], base[1],
        "unknown scalar bodies are not YAML strings"
    );
}

#[test]
fn embedded_python_preserves_tabs_unicode_and_crlf() {
    let source = "code: |\r\n\tprint(\"café\")\r\n\tvalue = 2\r\nafter: yes\r\n";
    let path = Path::new("block.yaml");
    let rows = embedded_chunked_rows(
        source.as_bytes(),
        path,
        vec![pere_syntax::highlight::EmbeddedRegion {
            lines: 1..3,
            indent: 1,
            syntax: Some("python"),
        }],
        &[],
    );
    assert_eq!(
        rows.iter()
            .map(|row| pere_text::strip_ansi(row))
            .collect::<Vec<_>>(),
        bat_rows(source.as_bytes(), path)
            .iter()
            .map(|row| pere_text::strip_ansi(row))
            .collect::<Vec<_>>()
    );
    assert_ne!(rows[1], rows[2]);
}

#[test]
fn embedded_chunk_styling_has_a_bounded_allocation_delta() {
    const REGION_ROWS: usize = 6;
    let source = b"run: |\n  echo first\n  echo second\n  echo third\n  echo fourth\n  echo fifth\n  echo sixth\nafter: true\n";
    let path = Path::new("block.yaml");
    let assets = Assets::load();
    let mut ordinary = assets.highlighter(source, path, None, None).unwrap();
    let mut embedded = assets.highlighter(source, path, None, None).unwrap();
    let shell_source =
        b"echo first\necho second\necho third\necho fourth\necho fifth\necho sixth\n";
    let mut standalone = assets
        .highlighter(shell_source, Path::new("body.sh"), Some("sh"), None)
        .unwrap();
    embedded
        .set_embedded_regions(vec![pere_syntax::highlight::EmbeddedRegion {
            lines: 1..1 + REGION_ROWS,
            indent: 2,
            syntax: Some("sh"),
        }])
        .unwrap();

    // The syntax parsers compile their regular expressions lazily on the
    // first pass. Warm the actual YAML and embedded-language paths before
    // measuring repeated chunk rebuilds from their initial checkpoints.
    ordinary.highlight(0, true, false).unwrap();
    embedded.highlight(0, true, false).unwrap();
    standalone.highlight(0, true, false).unwrap();

    let (_, ordinary_allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..3 {
            ordinary.highlight(0, true, false).unwrap();
        }
    });
    let (_, embedded_allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..3 {
            embedded.highlight(0, true, false).unwrap();
        }
    });
    let (_, standalone_allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..3 {
            standalone.highlight(0, true, false).unwrap();
        }
    });
    assert!(
        embedded_allocations
            <= ordinary_allocations + standalone_allocations + (REGION_ROWS * 2 * 3) as u64,
        "composed allocations {embedded_allocations}; ordinary YAML {ordinary_allocations}; standalone shell {standalone_allocations}"
    );
}

#[test]
fn earlier_chunks_restart_from_checkpoints_without_reparsing() {
    let source: String = (0..1200)
        .map(|i| format!("let v{i} = \"{i}\";\n"))
        .collect();
    let assets = Assets::load();
    let mut highlighter = assets
        .highlighter(source.as_bytes(), Path::new("x.rs"), None, None)
        .unwrap();
    while highlighter.reachable() <= 8 {
        let next = highlighter.reachable() - 1;
        assert!(highlighter.highlight(next, false, false).unwrap().is_none());
    }
    assert_eq!(highlighter.parsed_lines, 8 * super::super::CHUNK);
    let late = highlighter.highlight(8, true, true).unwrap().unwrap();
    let early = highlighter.highlight(2, true, true).unwrap().unwrap();
    assert_eq!(highlighter.parsed_lines, 10 * super::super::CHUNK);
    assert!(pere_text::strip_ansi(&late.rows[0]).starts_with("let v1024 "));
    assert!(pere_text::strip_ansi(&early.rows[0]).starts_with("let v256 "));
    assert!(late.typed.unwrap().row(0).is_some());
}

#[test]
fn approximate_rows_leave_the_exact_parse_untouched() {
    let source: String = (0..1200)
        .map(|i| format!("let v{i} = \"{i}\";\n"))
        .collect();
    let assets = Assets::load();
    let mut highlighter = assets
        .highlighter(source.as_bytes(), Path::new("x.rs"), None, None)
        .unwrap();
    let approximate = highlighter.highlight_approximate(8, true).unwrap();
    assert_eq!(highlighter.reachable(), 1);
    assert_eq!(highlighter.checkpoints.len(), 1);
    assert!(highlighter.cursor.is_none());
    assert!(highlighter.parsed_lines <= APPROXIMATE_CONTEXT + super::super::CHUNK);
    while highlighter.reachable() <= 8 {
        let next = highlighter.reachable() - 1;
        highlighter.highlight(next, false, false).unwrap();
    }
    let exact = highlighter.highlight(8, true, true).unwrap().unwrap();
    // Context-free lines come out the same either way.
    assert_eq!(approximate.rows, exact.rows);
    assert!(approximate.typed.unwrap().row(3).is_some());
}

#[test]
fn adjacent_approximate_chunks_continue_without_a_fresh_start() {
    let source: String = (0..1200)
        .map(|i| format!("let v{i} = \"{i}\";\n"))
        .collect();
    let assets = Assets::load();
    let mut highlighter = assets
        .highlighter(source.as_bytes(), Path::new("x.rs"), None, None)
        .unwrap();
    highlighter.highlight_approximate(6, false).unwrap();
    let after_first = highlighter.parsed_lines;
    let below = highlighter.highlight_approximate(7, false).unwrap();
    assert_eq!(highlighter.parsed_lines - after_first, super::super::CHUNK);
    assert!(pere_text::strip_ansi(&below.rows[0]).starts_with("let v896 "));
    // A chunk that does not adjoin the last one starts afresh.
    let before_far = highlighter.parsed_lines;
    highlighter.highlight_approximate(5, false).unwrap();
    assert!(highlighter.parsed_lines - before_far > super::super::CHUNK);
    assert!(highlighter.cursor.is_none());
}

#[test]
fn sparse_checkpoints_stay_bounded_and_keep_rows_exact() {
    let source: String = (0..3000)
        .map(|i| {
            if i % 7 == 0 {
                "/* a comment\n".to_owned()
            } else if i % 7 == 1 {
                "   still comment */\n".to_owned()
            } else {
                format!("let v{i} = \"{i}\";\n")
            }
        })
        .collect();
    let path = Path::new("x.rs");
    let assets = Assets::load();
    let mut dense = assets
        .highlighter(source.as_bytes(), path, None, None)
        .unwrap();
    let count = dense.chunk_count();
    let expected: Vec<_> = (0..count)
        .map(|chunk| dense.highlight(chunk, true, false).unwrap().unwrap().rows)
        .collect();
    let mut sparse = assets
        .highlighter(source.as_bytes(), path, None, None)
        .unwrap()
        .with_max_checkpoints(4);
    for chunk in [20, 3, 17, 0, 23, 11, 12, 5] {
        while sparse.reachable() <= chunk {
            let next = sparse.reachable() - 1;
            sparse.highlight(next, false, false).unwrap();
        }
        let rows = sparse.highlight(chunk, true, false).unwrap().unwrap().rows;
        assert_eq!(rows, expected[chunk], "chunk {chunk}");
    }
    assert!(
        sparse.checkpoints.len() <= 4,
        "{}",
        sparse.checkpoints.len()
    );
    assert!(count.div_ceil(MAX_CHECKPOINTS) >= 1);
}

#[test]
fn mjs_uses_the_typescript_grammar() {
    let source = b"export const x = 1;\nfunction hello(name) { return `Hi ${name}`; }\n";
    let path = Path::new("x.mjs");
    let syntax = mode_for(path).highlight().syntax();
    assert_eq!(syntax, Some("TypeScript"));
    let assets = Assets::load();
    let mut highlighter = assets.highlighter(source, path, syntax, None).unwrap();
    let rows = highlighter.highlight(0, true, false).unwrap().unwrap().rows;
    assert!(rows[0].contains("\x1b["));
    assert!(pere_text::strip_ansi(&rows[1]).contains("hello"));
}

/// Tree-sitter rows for `source` in `path`'s mode, in the default
/// colours; `whole` says whether a whole parse's runs are coming.
pub(super) fn tree_highlighter<'a>(
    source: &'a [u8],
    path: &Path,
    whole: bool,
) -> TreeHighlighter<'a> {
    TreeHighlighter::new(
        source,
        None,
        crate::mode::mode_for(path)
            .highlight()
            .tree_sitter()
            .unwrap(),
        Default::default(),
        whole,
    )
}

/// The colour runs of `source`'s whole parse in `path`'s mode.
fn whole_runs(source: &[u8], path: &Path) -> Arc<ColourRuns> {
    let mode = crate::mode::mode_for(path);
    let starts = crate::resource::line_starts(source);
    let mut runs = None;
    parse_whole(
        mode.highlight().tree_sitter().unwrap(),
        mode,
        source,
        &starts,
        None,
        &mut |built| runs = built,
        &crate::worker::WorkerPermit::for_test(),
    )
    .unwrap();
    Arc::new(runs.expect("the source parses"))
}

fn exact_chunk(assets: &Assets, source: &[u8], path: &Path, chunk: usize) -> Vec<String> {
    let mut highlighter = assets.highlighter(source, path, None, None).unwrap();
    while highlighter.reachable() <= chunk {
        let next = highlighter.reachable() - 1;
        highlighter.highlight(next, false, false).unwrap();
    }
    highlighter
        .highlight(chunk, true, false)
        .unwrap()
        .unwrap()
        .rows
}

#[test]
fn viewport_rows_parse_only_through_the_viewport_and_match_the_chunk() {
    let short = (0..160)
        .map(|i| format!("fn item_{i}() {{ let value = {i}; }}\n"))
        .collect::<String>();
    let long = format!(
        "fn long() {{\n{}\n}}\nfn next() {{}}\n",
        "    let value = 42;\n".repeat(140).trim_end()
    );
    let cases = [("short", short, 3, true), ("long", long, 142, false)];
    let offsets = [0, 2];
    let path = Path::new("fixture.rs");
    for (name, source, expected_end, short_case) in cases {
        let mut viewport = tree_highlighter(source.as_bytes(), path, true);
        let rows = viewport.visible_rows(0, &offsets, true).unwrap();
        let mut chunk = tree_highlighter(source.as_bytes(), path, true);
        let whole = chunk.rows(0, true).unwrap();
        assert_eq!(viewport.window_end(), expected_end, "{name} window end");
        assert_eq!(rows.rows.len(), whole.rows.len(), "{name} row count");
        let lines: Vec<_> = source.lines().collect();
        for (offset, row) in rows.rows.iter().enumerate() {
            if offsets.contains(&offset) {
                assert_eq!(
                    pere_text::strip_ansi(row),
                    lines[offset],
                    "{name} row {offset}"
                );
                // Decode both rows with one canvas and palette before comparing cells.
                let mut canvas = crate::tui::canvas::Canvas::new(80, 2);
                canvas.text(0, 0, row, 80);
                canvas.text(1, 0, &whole.rows[offset], 80);
                assert_eq!(canvas.row(0), canvas.row(1), "{name} row {offset}");
            } else {
                assert!(row.is_empty(), "{name} unrequested row {offset}");
            }
        }
        if short_case {
            assert!(viewport.window_end() < chunk.window_end());
        }
    }
}

#[test]
fn tree_sitter_approximate_rows_see_a_comment_opened_far_above() {
    let source = comment_closing_in_chunk();
    let path = Path::new("deep.rs");
    let assets = Assets::load();
    let mut highlighter = tree_highlighter(source.as_bytes(), path, true);
    assert!(!highlighter.exact(), "rows wait for the whole parse");
    let approximate = highlighter.rows(22, true).unwrap();
    assert_eq!(highlighter.window_parses(), 1);
    let lookback = assets
        .highlighter(source.as_bytes(), path, None, None)
        .unwrap()
        .highlight_approximate(22, false)
        .unwrap()
        .rows;
    let exact = exact_chunk(&assets, source.as_bytes(), path, 22);
    let lines: Vec<&str> = source.lines().skip(22 * super::super::CHUNK).collect();
    for (offset, row) in approximate.rows.iter().enumerate() {
        assert_eq!(pere_text::strip_ansi(row), lines[offset], "row {offset}");
    }
    // Lines 2,816 to 2,830 are inside the comment.
    for offset in 0..15 {
        assert_eq!(
            approximate.rows[offset], exact[offset],
            "comment row {offset}"
        );
        assert_ne!(
            lookback[offset], exact[offset],
            "syntect's lookback starts inside the comment (row {offset})"
        );
    }
    let typed = approximate.typed.unwrap();
    assert!((0..super::super::CHUNK).all(|offset| typed.row(offset).is_some()));
}

#[test]
fn whole_parse_runs_make_the_exact_rows_without_a_window() {
    let source = comment_closing_in_chunk();
    let path = Path::new("deep.rs");
    let mut window = tree_highlighter(source.as_bytes(), path, true);
    let approximate = window.rows(22, true).unwrap();
    let mut whole = tree_highlighter(source.as_bytes(), path, true);
    whole.install(Some(whole_runs(source.as_bytes(), path)));
    assert!(whole.exact());
    let exact = whole.rows(22, true).unwrap();
    assert_eq!(whole.window_parses(), 0, "exact rows parsed a window");
    // The window grew past the comment's opening: no colour changes
    // when the exact rows replace the approximate ones.
    assert_eq!(approximate.rows, exact.rows);
    assert!(exact.typed.unwrap().row(20).unwrap().runs.len() > 1);
}

#[test]
fn a_failed_or_skipped_whole_parse_colours_from_window_parses() {
    let source = comment_closing_in_chunk();
    let path = Path::new("deep.rs");
    let mut failed = tree_highlighter(source.as_bytes(), path, true);
    failed.install(None);
    let mut large = tree_highlighter(source.as_bytes(), path, false);
    assert!(failed.exact() && large.exact());
    let rows = large.rows(22, true).unwrap();
    assert_eq!(failed.rows(22, true).unwrap().rows, rows.rows);
    assert_eq!(large.window_parses(), 1);
    let mut whole = tree_highlighter(source.as_bytes(), path, true);
    whole.install(Some(whole_runs(source.as_bytes(), path)));
    assert_eq!(whole.rows(22, false).unwrap().rows, rows.rows);
}

#[test]
fn a_mode_without_tree_sitter_colouring_keeps_syntect_approximate_rows() {
    let source = comment_closing_in_chunk();
    let path = Path::new("deep.c");
    assert!(
        crate::mode::mode_for(path)
            .highlight()
            .tree_sitter()
            .is_none()
    );
    let assets = Assets::load();
    let mut highlighter = assets
        .highlighter(source.as_bytes(), path, None, None)
        .unwrap();
    highlighter.highlight_approximate(22, false).unwrap();
    assert!(highlighter.parsed_lines > 0, "syntect's lookback ran");
}

fn nord() -> Option<SyntaxTheme> {
    let (themes, problems) =
        crate::tui::theme::parse_faces_file("[themes.nord]\nsyntax-theme = \"Nord\"\n");
    assert!(problems.is_empty());
    themes.themes["nord"].settings.syntax_theme
}

#[test]
fn tree_sitter_retheme_restyles_rows_without_reparsing() {
    let sources = [
        ("deep.rs", comment_closing_in_chunk()),
        (
            "deep.py",
            "def example(value: int):\n    return len(value)\n".repeat(1500),
        ),
    ];
    for (name, source) in &sources {
        let path = Path::new(name);
        for whole in [false, true] {
            let mut highlighter = tree_highlighter(source.as_bytes(), path, true);
            if whole {
                highlighter.install(Some(whole_runs(source.as_bytes(), path)));
            }
            let before = highlighter.rows(22, true).unwrap();
            highlighter.retheme(crate::faces::SyntaxColours {
                theme: nord(),
                faces: Default::default(),
            });
            let after = highlighter.rows(22, true).unwrap();
            assert_eq!(
                highlighter.window_parses(),
                usize::from(!whole),
                "{name}: the covering window was parsed again"
            );
            for (old, new) in before.rows.iter().zip(&after.rows) {
                assert_eq!(pere_text::strip_ansi(old), pere_text::strip_ansi(new));
            }
            assert_ne!(
                before.rows, after.rows,
                "{name}: the new theme changed no colour"
            );
        }
    }
}

/// The syntax faces `faces` (a `[faces]` table body) set.
fn syntax_faces(faces: &str) -> SyntaxFaces {
    let (file, problems) = crate::tui::theme::parse_faces_file(&format!("[faces]\n{faces}"));
    assert!(problems.is_empty(), "{problems:?}");
    crate::faces::activate(&[&file.faces]);
    let faces = crate::faces::syntax_colours().faces;
    crate::faces::activate(&[]);
    faces
}

#[test]
fn tree_row_visitor_preserves_framing_and_matches_viewer() {
    let path = Path::new("visitor.rs");
    let mode = crate::mode::mode_for(path);
    let colour = mode.highlight().tree_sitter().unwrap();
    let permit = crate::worker::WorkerPermit::for_test();
    for source in [
        &b""[..],
        &b"fn main() {}"[..],
        &b"fn main() {}\n"[..],
        &b"\xef\xbb\xbffn a() {}\r\n\tlet a = 1;\n"[..],
        &b"fn a() {}\n\xff\n"[..],
    ] {
        let mut output = Vec::new();
        visit_tree_rows(
            source,
            mode,
            colour,
            SyntaxColours::default(),
            &permit,
            |row, ending| {
                output.push((row.to_owned(), ending.to_vec()));
                Ok(())
            },
        )
        .unwrap();
        let mut viewer = tree_highlighter(source, path, true);
        viewer.install(Some(whole_runs(source, path)));
        let expected = viewer.rows(0, false).unwrap().rows;
        assert_eq!(
            output.iter().map(|row| &row.0).collect::<Vec<_>>(),
            expected.iter().collect::<Vec<_>>()
        );
        let plain = output
            .iter()
            .map(|(row, ending)| {
                let mut text = pere_text::strip_ansi(row).into_bytes();
                text.extend_from_slice(ending);
                text
            })
            .collect::<Vec<_>>()
            .concat();
        let without_bom = source.trim_prefix(b"\xef\xbb\xbf");
        assert_eq!(
            String::from_utf8_lossy(&plain),
            String::from_utf8_lossy(without_bom)
        );
    }
}

#[test]
fn tree_row_visitor_propagates_output_failure_and_cancellation() {
    let mode = crate::mode::mode_for(Path::new("visitor.rs"));
    let colour = mode.highlight().tree_sitter().unwrap();
    let permit = crate::worker::WorkerPermit::for_test();
    let mut visits = 0;
    let failure = visit_tree_rows(
        b"fn first() {}\nfn second() {}\n",
        mode,
        colour,
        SyntaxColours::default(),
        &permit,
        |_, _| {
            visits += 1;
            Err(std::io::Error::from(std::io::ErrorKind::BrokenPipe))
        },
    )
    .unwrap_err();
    assert_eq!(failure.kind(), std::io::ErrorKind::BrokenPipe);
    assert_eq!(visits, 1);

    let (started, ready) = std::sync::mpsc::channel();
    let (release, wait) = std::sync::mpsc::channel();
    let job = crate::worker::WorkerJob::spawn("cancel visitor", move |permit| {
        started.send(()).unwrap();
        wait.recv().unwrap();
        let mut visited = false;
        let result = visit_tree_rows(
            b"fn first() {}",
            mode,
            colour,
            SyntaxColours::default(),
            permit,
            |_, _| {
                visited = true;
                Ok(())
            },
        );
        Ok((result.is_err(), visited))
    });
    ready.recv().unwrap();
    job.cancel();
    release.send(()).unwrap();
    assert_eq!(job.wait_result().unwrap(), (true, false));
}

#[test]
fn tree_row_visitor_warm_allocation_ceiling() {
    let mode = crate::mode::mode_for(Path::new("alloc.rs"));
    let colour = mode.highlight().tree_sitter().unwrap();
    let source = "fn example() { let value = 1; }\n".repeat(super::super::CHUNK);
    let permit = crate::worker::WorkerPermit::for_test();
    let sweep = || {
        visit_tree_rows(
            source.as_bytes(),
            mode,
            colour,
            SyntaxColours::default(),
            &permit,
            |_, _| Ok(()),
        )
        .unwrap();
    };
    sweep();
    let (_, allocations) = crate::alloc_count::count_allocations(sweep);
    assert!(
        allocations <= 3354,
        "warm visitor allocated {allocations} times"
    );
}

#[test]
fn tree_row_visitor_keeps_large_source_in_window_policy() {
    let mode = crate::mode::mode_for(Path::new("large.rs"));
    let colour = mode.highlight().tree_sitter().unwrap();
    let mut source = vec![b'x'; WHOLE_PARSE_BYTES + 1];
    source.push(b'\n');
    let mut visited = 0;
    visit_tree_rows(
        &source,
        mode,
        colour,
        SyntaxColours::default(),
        &crate::worker::WorkerPermit::for_test(),
        |row, ending| {
            visited += 1;
            assert_eq!(pere_text::strip_ansi(row).len(), WHOLE_PARSE_BYTES + 1);
            assert_eq!(ending, b"\n");
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(visited, 1);
}

#[cfg(target_os = "linux")]
#[test]
fn source_print_matches_tree_sitter_viewer_colours() {
    use std::process::Command;

    let sandbox = tempfile::tempdir().unwrap();
    let face = "syntax-keyword = { fg = \"#ff0000\", bold = true }";
    let face_path = sandbox.path().join("faces.toml");
    std::fs::write(
        &face_path,
        format!("[faces]\nsyntax-theme = \"Nord\"\n{face}\n"),
    )
    .unwrap();
    for (name, source) in [
        (
            "fixture.rs",
            &b"fn first() {\n    let text = \"hello\";\n}\n"[..],
        ),
        (
            "fixture.py",
            &b"def first():\n    text = \"hello\"\n    return len(text)\n"[..],
        ),
    ] {
        let path = sandbox.path().join(name);
        std::fs::write(&path, source).unwrap();
        let mut viewer = tree_highlighter(source, &path, true);
        viewer.retheme(crate::faces::SyntaxColours {
            theme: nord(),
            faces: syntax_faces(face),
        });
        viewer.install(Some(whole_runs(source, &path)));
        let rows = viewer.rows(0, false).unwrap().rows;
        for flags in [&["--print", "--pretty"][..], &["--pretty"][..]] {
            // Reuse the CLI fixture in this test executable, avoiding a stale binary.
            let mut arguments = vec!["pere", path.to_str().unwrap()];
            arguments.extend_from_slice(flags);
            let output = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "cli::tests::non_tui_commands_never_start_listener_detect_wait_or_change_affinity",
                    "--nocapture",
                ])
                .env(
                    "PERE_TEST_NON_TUI_ARGUMENTS",
                    serde_json::to_string(&arguments).unwrap(),
                )
                .env("PERE_FACES", &face_path)
                .env("XDG_CONFIG_HOME", sandbox.path().join("config"))
                .env("XDG_STATE_HOME", sandbox.path().join("state"))
                .env("XDG_CACHE_HOME", sandbox.path().join("cache"))
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let printed = String::from_utf8(output.stdout).unwrap();
            let printed = &printed[printed.find("\x1b[").expect("styled CLI output")..];
            let printed: Vec<_> = printed.lines().take(rows.len()).collect();
            assert_eq!(printed.len(), rows.len());
            for width in [100, 54] {
                for (actual, expected) in printed.iter().zip(&rows) {
                    let mut canvas = crate::tui::canvas::Canvas::new(width, 2);
                    canvas.text(0, 0, actual, width);
                    canvas.text(1, 0, expected, width);
                    assert_eq!(canvas.row(0), canvas.row(1), "{name} {flags:?} at {width}");
                }
            }
        }
    }
}

#[test]
fn a_syntax_face_colours_its_captures_over_the_syntax_theme() {
    let source = b"fn first() {\n    let s = \"text\";\n    if s.is_empty() { return; }\n}\n";
    let path = Path::new("faces.rs");
    let runs = whole_runs(source, path);
    let rows = |faces: SyntaxFaces| {
        let mut highlighter = tree_highlighter(source, path, true);
        highlighter.retheme(crate::faces::SyntaxColours { theme: None, faces });
        highlighter.install(Some(runs.clone()));
        highlighter.rows(0, false).unwrap().rows
    };
    let red = "\x1b[38;2;255;0;0m";
    let blue = "\x1b[38;2;0;0;255m";
    let plain = rows(SyntaxFaces::default());
    assert!(!plain.concat().contains(red));
    // `fn` and `let` are storage keywords; `if` and `return` keywords.
    let storage = rows(syntax_faces(
        "syntax-keyword-storage = { fg = \"#ff0000\", bold = true }",
    ));
    assert!(storage[0].starts_with("\x1b[1;38;2;255;0;0mfn"));
    assert!(storage[1].contains("1;38;2;255;0;0mlet"));
    assert!(!storage[2].contains(red), "{:?}", storage[2]);
    assert_eq!(storage[2], plain[2]);
    // The family face reaches every keyword; the narrower one wins.
    let family = rows(syntax_faces(
        "syntax-keyword = { fg = \"#ff0000\" }\nsyntax-keyword-storage = { fg = \"#0000ff\" }",
    ));
    assert!(family[0].starts_with(&format!("{blue}fn")));
    assert!(family[2].contains(&format!("{red}if")));
    assert!(family[2].contains(&format!("{red}return")));
    for (row, plain) in family.iter().zip(&plain) {
        assert_eq!(pere_text::strip_ansi(row), pere_text::strip_ansi(plain));
    }
    // A face that sets only an attribute keeps the theme's colour.
    let bold = rows(syntax_faces("syntax-string = { bold = true }"));
    let string_colour = plain[1]
        .split("\x1b[")
        .find(|part| part.ends_with("m\"text\""))
        .unwrap()
        .to_owned();
    assert!(bold[1].contains(&format!("\x1b[1;{string_colour}")));
}

#[test]
fn tree_sitter_rows_follow_syntect_line_rules() {
    let mut source = "\u{feff}fn first() {}\r\nlet s = \"".as_bytes().to_vec();
    source.extend(std::iter::repeat_n(b'x', LONG_LINE + 10));
    source.extend_from_slice(b"\";\nlet bad = \"\xff\xfe\";\nfn after() -> u8 { 1 }\n");
    let path = Path::new("rules.rs");
    let assets = Assets::load();
    let exact = exact_chunk(&assets, &source, path, 0);
    let strip = |rows: &[String]| {
        rows.iter()
            .map(|row| pere_text::strip_ansi(row))
            .collect::<Vec<_>>()
    };
    let mut window = tree_highlighter(&source, path, true);
    let mut whole = tree_highlighter(&source, path, true);
    whole.install(Some(whole_runs(&source, path)));
    for rows in [window.rows(0, true).unwrap(), whole.rows(0, true).unwrap()] {
        assert_eq!(strip(&rows.rows), strip(&exact));
        assert_eq!(pere_text::strip_ansi(&rows.rows[0]), "fn first() {}");
        assert!(rows.rows[0].contains("\x1b["), "the first row is coloured");
        assert!(
            !rows.rows[1].contains("\x1b[0m\x1b["),
            "a long row is one region"
        );
        assert!(pere_text::strip_ansi(&rows.rows[2]).contains('\u{fffd}'));
        assert!(rows.typed.unwrap().row(3).unwrap().runs.len() > 1);
    }
}

#[test]
fn tree_sitter_rows_allocate_no_more_than_syntect() {
    let source = comment_closing_in_chunk();
    let path = Path::new("deep.rs");
    let assets = Assets::load();
    let mut window = tree_highlighter(source.as_bytes(), path, true);
    let mut whole = tree_highlighter(source.as_bytes(), path, true);
    whole.install(Some(whole_runs(source.as_bytes(), path)));
    let mut syntect = assets
        .highlighter(source.as_bytes(), path, None, None)
        .unwrap();
    // Warm: the window is parsed and the paint buffer sized.
    window.rows(22, true).unwrap();
    whole.rows(22, true).unwrap();
    syntect.highlight_approximate(22, true).unwrap();
    let count = |rows: &mut dyn FnMut()| crate::alloc_count::count_allocations(rows).1;
    let window_allocations = count(&mut || drop(window.rows(22, true).unwrap()));
    let again = count(&mut || drop(window.rows(22, true).unwrap()));
    let whole_allocations = count(&mut || drop(whole.rows(22, true).unwrap()));
    let whole_again = count(&mut || drop(whole.rows(22, true).unwrap()));
    let syntect_allocations = count(&mut || drop(syntect.highlight_approximate(22, true)));
    assert_eq!(window.window_parses(), 1);
    assert_eq!(window_allocations, again, "reused storage grew");
    assert_eq!(whole_allocations, whole_again, "reused storage grew");
    // The run → row path allocates the rows, their strings and the
    // typed chunk only: no more than the window path, which also paints.
    assert!(
        whole_allocations <= window_allocations,
        "whole rows {whole_allocations}, window rows {window_allocations}"
    );
    assert!(
        window_allocations < syntect_allocations,
        "tree-sitter rows {window_allocations}, syntect rows {syntect_allocations}"
    );
}

#[test]
fn a_cancelled_whole_parse_stops_without_colours_or_outline() {
    // About 3 MiB of Rust: long enough that the cancel lands mid-parse.
    let source: String = (0..120_000)
        .map(|i| format!("fn f{i}(value: u32) -> u32 {{ value + {i} }}\n"))
        .collect();
    let (started, wait) = std::sync::mpsc::channel();
    let (done, finished) = std::sync::mpsc::channel();
    let job = crate::worker::WorkerJob::spawn("Whole parse test", move |permit| {
        let mode = &pere_lang::modes::RUST_MODE;
        let starts = crate::resource::line_starts(source.as_bytes());
        started.send(()).unwrap();
        let mut outlined = false;
        let mut coloured = false;
        let result = parse_whole(
            mode.highlight().tree_sitter().unwrap(),
            mode,
            source.as_bytes(),
            &starts,
            Some(&mut |_| outlined = true),
            &mut |_| coloured = true,
            permit,
        );
        done.send((result, outlined, coloured)).unwrap();
        Ok(())
    });
    wait.recv().unwrap();
    drop(job);
    let (result, outlined, coloured) = finished
        .recv_timeout(std::time::Duration::from_secs(30))
        .unwrap();
    assert_eq!(result, Err("cancelled".to_owned()));
    assert!(!outlined && !coloured);
}

/// The outline `parse_whole` walks from its tree, and the one
/// `source_outline::parse` makes (by pieces above 256 KiB).
fn outlines(
    mode: &'static pere_core::mode::MajorMode,
    source: &[u8],
) -> (
    Vec<pere_syntax::outline::Symbol>,
    Vec<pere_syntax::outline::Symbol>,
) {
    let starts = crate::resource::line_starts(source);
    let mut shared = None;
    parse_whole(
        mode.highlight().tree_sitter().unwrap(),
        mode,
        source,
        &starts,
        Some(&mut |symbols| shared = Some(symbols)),
        &mut |_| {},
        &crate::worker::WorkerPermit::for_test(),
    )
    .unwrap();
    (
        shared.unwrap(),
        crate::source_outline::parse(mode, source).unwrap(),
    )
}

#[cfg_attr(
    pere_embed_test_corpus,
    ignore = "source scans require the build checkout"
)]
#[test]
fn the_shared_parse_outline_equals_the_outline_parse() {
    for file in [
        "src/tui/source_view.rs",
        "src/tui.rs",
        "crates/pere-core/src/faces.rs",
        "src/source_outline.rs",
        "src/mode.rs",
    ] {
        let (_, text) = crate::test_fixtures::sources()
            .iter()
            .find(|(path, _)| *path == file)
            .expect("source is in the checkout");
        let (shared, parsed) = outlines(&pere_lang::modes::RUST_MODE, text.as_bytes());
        assert!(!shared.is_empty());
        assert_eq!(shared, parsed, "{file}");
    }
}

/// Each mode's one tree-sitter parse also yields the outline its own
/// outline parse makes.
#[test]
fn shared_parse_keeps_the_mode_outline() {
    for (mode, source) in [
        (
            &pere_lang::modes::PYTHON_MODE,
            "@decorator\nclass Café:\n    def method(self):\n        def nested():\n            return len('x')\n        return nested()\n",
        ),
        (
            &pere_lang::modes::GO_MODE,
            "package main\n\ntype Récepteur struct{ n int }\n\nfunc (r *Récepteur) Método() int {\n\treturn len(\"x\")\n}\n\nfunc main() {\n\tfmt.Println(Récepteur{}.Método())\n}\n",
        ),
    ] {
        let (shared, parsed) = outlines(mode, source.as_bytes());
        assert!(!shared.is_empty(), "{}", mode.label);
        assert_eq!(shared, parsed, "{}", mode.label);
    }
}

#[test]
fn mismatched_outline_parses_its_own_grammar() {
    let mut mode =
        pere_core::mode::MajorMode::derived(&pere_lang::modes::RUST_MODE, "Python outline", None);
    mode.add_capability::<dyn pere_syntax::outline::Symbols>(
        pere_lang::modes::PYTHON_MODE
            .symbols()
            .expect("Python has an outline"),
    );
    let mode = Box::leak(Box::new(mode));
    let source = b"class Example:\n    def method(self):\n        pass\n";
    let (outline, independently_parsed) = outlines(mode, source);
    assert_eq!(outline, independently_parsed);
    assert_eq!(outline.len(), 2);
    assert!(outline[0].label.contains("Example"));
    assert!(outline[1].label.contains("method"));
}

/// The same over the deep-open fixtures (`crate::test_fixtures::deep_open_dir`).
#[test]
#[ignore = "large fixtures; run in release"]
fn the_shared_parse_outline_equals_the_outline_parse_on_fixtures() {
    let dir = crate::test_fixtures::deep_open_dir();
    for name in ["mode.rs", "big.rs", "huge.rs"] {
        let source = std::fs::read(dir.join(name)).unwrap();
        let (shared, parsed) = outlines(&pere_lang::modes::RUST_MODE, &source);
        assert_eq!(shared, parsed, "{name}");
        println!("outline file={name} symbols={}", shared.len());
    }
}

#[test]
fn captured_palettes_share_concurrently_and_separate_styling_inputs() {
    use crate::faces::SyntaxColours;
    static NAMES: &[&str] = &["keyword", "string", "function"];
    static REORDERED: &[&str] = &["string", "keyword", "function"];
    let base = SyntaxColours::default();
    let threads: Vec<_> = (0..8)
        .map(|_| std::thread::spawn(move || capture_palette(NAMES, base)))
        .collect();
    let palettes: Vec<_> = threads.into_iter().map(|t| t.join().unwrap()).collect();
    assert!(palettes.iter().all(|p| Arc::ptr_eq(&palettes[0], p)));
    assert!(!Arc::ptr_eq(
        &palettes[0],
        &capture_palette(REORDERED, base)
    ));
    let other_theme = SyntaxColours {
        theme: nord(),
        ..base
    };
    let other_faces = SyntaxColours {
        faces: syntax_faces("syntax-keyword = { fg = \"#ff0000\" }"),
        ..base
    };
    assert!(!Arc::ptr_eq(
        &palettes[0],
        &capture_palette(NAMES, other_theme)
    ));
    assert!(!Arc::ptr_eq(
        &palettes[0],
        &capture_palette(NAMES, other_faces)
    ));
    assert!(Arc::ptr_eq(&palettes[0], &capture_palette(NAMES, base)));
}

#[test]
fn palette_cache_is_bounded_and_eviction_preserves_borrowed_tables() {
    let mut cache = VecDeque::new();
    let mut held = Vec::new();
    for index in 0..=PALETTE_CACHE_LIMIT {
        let name: &'static str = Box::leak(format!("eviction-test-{index}").into_boxed_str());
        let names: &'static [&'static str] = Box::leak(vec![name].into_boxed_slice());
        held.push((names, cached_palette(&mut cache, names, Default::default())));
    }
    assert_eq!(cache.len(), PALETTE_CACHE_LIMIT);
    assert!(!cache.iter().any(|(_, names, _)| *names == held[0].0));
    let rebuilt = cached_palette(&mut cache, held[0].0, Default::default());
    assert!(!Arc::ptr_eq(&held[0].1, &rebuilt));
    assert_eq!(cache.len(), PALETTE_CACHE_LIMIT);
}

#[test]
fn ordered_rows_parse_prefix_once_and_preserve_multiline_context() {
    let source = b"/* open\nstill comment\n*/\nlet n = 1;\nlet m = 2;\n";
    let path = Path::new("marks.rs");
    let assets = Assets::load();
    let mut highlighter = assets
        .highlighter(source, path, Some("Rust"), nord())
        .unwrap();
    let result = highlighter.ordered_rows(&[2, 4, 5], || Ok(())).unwrap();
    let expected = bat_rows(source, path);
    for (line, row) in result {
        assert_eq!(row, expected[line - 1]);
    }
    assert_eq!(
        highlighter.parsed_lines(),
        5,
        "each prefix row is parsed once"
    );
}

#[test]
fn a_shared_outline_failure_is_propagated_without_empty_publication() {
    struct FailedTree;
    impl pere_syntax::outline::Symbols for FailedTree {
        fn symbols(&self, _: &[u8]) -> pere_syntax::outline::Outcome {
            // Falling back after a shared-parse failure would hide it.
            Ok(Vec::new())
        }
        fn tree_grammar(&self) -> Option<&'static pere_core::mode::Grammar> {
            pere_lang::modes::RUST_MODE.grammar()
        }
        fn tree_symbols(
            &self,
            _: tree_sitter::Node<'_>,
            _: &[u8],
        ) -> Option<pere_syntax::outline::Outcome> {
            Some(Err("shared outline failure".into()))
        }
    }
    static FAILURE: FailedTree = FailedTree;
    let mut mode = pere_core::mode::MajorMode::derived(
        &pere_lang::modes::RUST_MODE,
        "Failed shared outline",
        None,
    );
    mode.add_capability::<dyn pere_syntax::outline::Symbols>(&FAILURE);
    let mode = Box::leak(Box::new(mode));
    let source = b"fn complete() {}\n";
    let mut published = false;
    let error = parse_whole(
        mode.highlight().tree_sitter().unwrap(),
        mode,
        source,
        &crate::resource::line_starts(source),
        Some(&mut |_| published = true),
        &mut |_| {},
        &crate::worker::WorkerPermit::for_test(),
    )
    .unwrap_err();
    assert_eq!(error, "shared outline failure");
    assert!(
        !published,
        "failed tree callback published an empty outline"
    );
}

#[test]
fn singular_files_colour_comments_and_strings() {
    let path = Path::new("example.sing");
    assert_eq!(mode_for(path), &pere_modes::modes::SINGULAR_MODE);
    let permit = crate::worker::WorkerPermit::for_test();
    let styled = |line: &str| {
        let out = highlight_excerpt(line, path, None, mode_for(path), None, &permit).unwrap();
        assert_eq!(pere_text::strip_ansi(&out), line);
        out
    };
    // First SGR sequence of the first non-space token.
    let first_colour = |out: &str| out.split('m').next().unwrap_or("").to_string();
    let plain = styled("ring r=0,(x,y),dp;");
    let line_comment = styled("// a line comment");
    let block_comment = styled("/* a block comment */");
    let string = styled("string s = \"text\";");
    let proc_line = styled("proc square(int n) {");
    assert!(line_comment.contains('\x1b'), "{line_comment:?}");
    assert!(block_comment.contains('\x1b'), "{block_comment:?}");
    assert_eq!(first_colour(&line_comment), first_colour(&block_comment));
    assert_ne!(first_colour(&line_comment), first_colour(&plain));
    // The string literal carries a colour that differs from the comment's.
    let comment_colour = first_colour(&line_comment);
    let string_runs: Vec<&str> = string.split("\x1b[").collect();
    assert!(
        string_runs
            .iter()
            .any(|run| run.contains("text") && !run.starts_with(&comment_colour[2..])),
        "{string:?}"
    );
    let loop_line = styled("for (int i = 1; i <= 3; i++) { return(i); }");
    assert!(loop_line.contains('\x1b'));
    assert!(proc_line.contains('\x1b'));
}

#[test]
fn singular_syntax_colours_keywords_types_proc_names_and_terms() {
    let path = Path::new("example.sing");
    let permit = crate::worker::WorkerPermit::for_test();
    let styled = |line: &str| {
        let out = highlight_excerpt(line, path, None, mode_for(path), None, &permit).unwrap();
        assert_eq!(pere_text::strip_ansi(&out), line);
        out
    };
    // The text of each styled run with its SGR prefix.
    let runs = |out: &str| -> Vec<(String, String)> {
        out.split("\x1b[")
            .skip(1)
            .filter_map(|run| run.split_once('m'))
            .map(|(sgr, text)| (sgr.to_owned(), text.to_owned()))
            .collect()
    };
    let colour_of = |out: &str, text: &str| {
        runs(out)
            .into_iter()
            .find(|(_, run)| run.trim_end() == text)
            .unwrap_or_else(|| panic!("no run {text:?} in {out:?}"))
            .0
    };
    let declaration = styled("ring r=0,(x,y),dp;");
    let keyword = styled("if (n) { return(n); }");
    let proc_line = styled("proc square(int n) {");
    let term = styled("poly f = 3x2y + 2;");
    // A type name and a keyword are coloured, and differently from the
    // plain variable beside them.
    assert_ne!(
        colour_of(&declaration, "ring"),
        colour_of(&declaration, "r")
    );
    assert!(keyword.contains('\x1b'));
    assert_ne!(colour_of(&keyword, "if"), colour_of(&keyword, "n"));
    // The procedure name is not read as a C call: its face differs from the
    // keyword's and the parameter type's.
    assert_ne!(
        colour_of(&proc_line, "square"),
        colour_of(&proc_line, "proc")
    );
    // An implicit product is one coloured token, with its own face.
    assert!(
        runs(&term).iter().any(|(_, run)| run.trim_end() == "3x2y"),
        "{term:?}"
    );
}
