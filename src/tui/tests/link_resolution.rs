//! ID, anchor, heading, revision and directory links, and related paths.

use super::support::{drawn_link_targets, finish_classified_link_job};
use crate::navigation_target::InitialTarget;
use crate::tui::App;
use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use std::path::Path;

#[test]
fn internal_links_find_ids_custom_ids_anchors_and_headings() {
    let source = "* Start\n[[id:org:next][next]]\n* Next\n:PROPERTIES:\n:ID: org:next\n:CUSTOM_ID: next-custom\n:END:\n<<target>>\n* Final\n";
    for (link, line) in [
        ("id:org:next", 3),
        ("#next-custom", 3),
        ("target", 9),
        ("*Final", 9),
        ("file:a.org::*Final", 9),
    ] {
        let target = match crate::tui::internal_link(source, Path::new("a.org"), link)
            .unwrap()
            .unwrap()
        {
            crate::tui::InternalLink::Here(InitialTarget::Jump(target)) => target,
            _ => panic!("expected local target for {link}"),
        };
        let mut app = App::new(source, Path::new("a.org"), 80, 24);
        app.apply_initial_target(&InitialTarget::Jump(target))
            .unwrap();
        assert_eq!(app.view.source_lines[app.cursor], Some(line), "{link}");
    }
    assert!(matches!(
        crate::tui::internal_link(source, Path::new("a.org"), "id:org:elsewhere").unwrap(),
        Some(crate::tui::InternalLink::IdElsewhere(_))
    ));
    assert!(crate::tui::internal_link(source, Path::new("a.org"), "#missing").is_err());
}

#[test]
fn failed_document_links_report_distinct_reasons_for_enter_and_click() {
    use crate::tui::{
        LinkActivation, MessageLog, Navigation, Overlay, ScreenSize, activate_document_link,
        org_enter_link, run_org_enter,
    };
    let path = Path::new("links.org");
    let cases = [
        ("#missing-anchor", "custom ID or anchor"),
        ("file:", "file path is empty"),
        ("nosuchscheme:target", "unsupported link type"),
    ];
    for (target, reason) in cases {
        let source = format!("* Origin\n[[{target}][broken target]]\n");
        let document =
            crate::document::OutlineDocument::from_source(&crate::mode::ORG_MODE, &source, path);
        for enter in [true, false] {
            let mut app = App::new(&source, path, 80, 24);
            let hit = app.link_hits().into_iter().next().unwrap();
            app.set_point_row(hit.row);
            let mut nav = Navigation::new(app, None, false, path.to_owned());
            let activation = if enter {
                assert!(org_enter_link(&nav.app).is_some());
                run_org_enter(
                    &mut nav,
                    &document,
                    &mut MessageLog::default(),
                    &mut Overlay::None,
                    ScreenSize {
                        width: 80,
                        height: 24,
                    },
                );
                None
            } else {
                let layout = nav.app.frame_layout();
                let body =
                    layout.body_input(crate::tui::window::MouseTarget::Window(layout.window));
                let mouse = MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    column: hit.start as u16,
                    row: nav.app.screen_row(hit.row) as u16,
                    modifiers: KeyModifiers::NONE,
                };
                let selected = nav.app.link_hit_at_in(mouse, body).unwrap();
                Some(LinkActivation {
                    link: selected.target,
                    prepared_offset: selected.prepared_offset,
                    external: false,
                    pointer: Some((mouse, body)),
                })
            };
            if let Some(activation) = activation {
                assert!(
                    activate_document_link(
                        &mut nav,
                        &document,
                        activation,
                        &mut MessageLog::default(),
                        &mut Overlay::None,
                        ScreenSize {
                            width: 80,
                            height: 24,
                        },
                    )
                    .is_none()
                );
            }
            let message = nav.app.echo_message.as_deref().unwrap();
            assert!(message.contains(reason), "{target}: {message}");
        }
    }
}

#[test]
fn malformed_link_regex_is_an_error_not_a_literal_search() {
    let error = crate::tui::search_line_in_bytes(b"[unclosed\n", "/[unclosed/").unwrap_err();
    assert!(
        error
            .to_string()
            .contains("invalid link regular expression")
    );
    assert!(error.to_string().contains("unclosed character class"));
    assert!(!error.to_string().contains('\n'));
    assert!(crate::tui::search_line_in_bytes(b"source_marker\n", "/source_marker/").is_ok());
    let Err(error) = crate::target_selection::org_file_search_target(
        "text\n",
        Path::new("x.org"),
        "/[unclosed/",
    ) else {
        panic!("malformed expression resolved as a target");
    };
    assert!(
        error
            .to_string()
            .contains("invalid link regular expression")
    );
}

#[test]
fn malformed_source_link_regex_reaches_the_open_error_for_enter_and_click() {
    use crate::tui::{
        LinkActivation, MessageLog, Navigation, Overlay, ScreenSize, activate_document_link,
        run_org_enter,
    };
    let root = std::env::temp_dir().join(format!(
        "pere-invalid-link-regex-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("bad.rs"), "fn source_marker() {}\n").unwrap();
    let path = root.join("links.org");
    let source = "* Origin\n[[file:bad.rs::/[unclosed/][invalid regex]]\n";
    let document =
        crate::document::OutlineDocument::from_source(&crate::mode::ORG_MODE, source, &path);
    for enter in [true, false] {
        let mut app = App::new(source, &path, 80, 24);
        let hit = app.link_hits().into_iter().next().unwrap();
        app.set_point_row(hit.row);
        let mut nav = Navigation::new(app, None, false, path.clone());
        let mut messages = MessageLog::default();
        let mut overlay = Overlay::None;
        let job = if enter {
            run_org_enter(
                &mut nav,
                &document,
                &mut messages,
                &mut overlay,
                ScreenSize {
                    width: 80,
                    height: 24,
                },
            )
        } else {
            let layout = nav.app.frame_layout();
            let body = layout.body_input(crate::tui::window::MouseTarget::Window(layout.window));
            let mouse = MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: hit.start as u16,
                row: nav.app.screen_row(hit.row) as u16,
                modifiers: KeyModifiers::NONE,
            };
            let selected = nav.app.link_hit_at_in(mouse, body).unwrap();
            activate_document_link(
                &mut nav,
                &document,
                LinkActivation {
                    link: selected.target,
                    prepared_offset: selected.prepared_offset,
                    external: false,
                    pointer: Some((mouse, body)),
                },
                &mut messages,
                &mut overlay,
                ScreenSize {
                    width: 80,
                    height: 24,
                },
            )
        }
        .expect("following the file link starts an open job");
        let Err(error) = finish_classified_link_job(
            &mut nav,
            &mut messages,
            &mut overlay,
            job,
            ScreenSize {
                width: 80,
                height: 24,
            },
        ) else {
            panic!("invalid regex opened successfully");
        };
        assert!(error.contains("invalid link regular expression"), "{error}");
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn markdown_link_to_a_repeated_heading_lands_on_that_copy() {
    let raw = "# Top\n## Dup\ntext\n## Dup\ntext\n[b](#dup-1)\n";
    let source = crate::document::OutlineDocument::from_source(
        crate::mode::mode_for(Path::new("x.md")),
        raw,
        Path::new("x.md"),
    );
    let source: &str = &source;
    assert!(source.contains("[[line:4][b]]"), "{source}");
    let Some(crate::tui::InternalLink::Here(target)) =
        crate::tui::internal_link(source, Path::new("x.md"), "line:4").unwrap()
    else {
        panic!("expected a local target");
    };
    let mut app = App::new(raw, Path::new("x.md"), 80, 24);
    app.apply_initial_target(&target).unwrap();
    assert_eq!(app.view.source_lines[app.cursor], Some(4));
    assert!(crate::tui::internal_link(source, Path::new("x.md"), "line:0").is_err());
}

#[test]
fn pandoc_named_targets_resolve_above_links_with_colons() {
    let source = "<<prop:deep-holes-conic>>\n*Proposition 16\nText.\n\n*Corollary 17\nProof: [[#prop:deep-holes-conic][16]].\n";
    for link in [
        "#prop:deep-holes-conic",
        "prop:deep-holes-conic",
        "file:a.org::#prop:deep-holes-conic",
    ] {
        let Some(crate::tui::InternalLink::Here(target)) =
            crate::tui::internal_link(source, Path::new("a.org"), link).unwrap()
        else {
            panic!("named target did not resolve: {link}");
        };
        let mut app = App::new(source, Path::new("a.org"), 80, 24);
        app.apply_initial_target(&target).unwrap();
        assert!(
            app.plain_rows()[app.cursor].contains("Proposition 16"),
            "{link}: {:?}",
            app.plain_rows()[app.cursor]
        );
        app.pulse_link_target(link);
        assert_eq!(app.link_flash.as_ref().unwrap().needle, "", "{link}");
    }
}

#[test]
fn org_code_reference_links_target_literal_block_lines() {
    let source = "* Walkthrough\n(ref:outside)\n#+BEGIN_SRC sh -n -r\nif today; then # (ref:is_on_sample_day)\n  echo yes\nfi\n#+END_SRC\nSee [[(is_on_sample_day)]].\n#+begin_example\nA second line (ref:example_line)\n#+end_example\n";
    let path = Path::new("example.org");
    assert_eq!(drawn_link_targets(source), vec!["(is_on_sample_day)"]);
    for (link, line) in [("(is_on_sample_day)", 4), ("(example_line)", 10)] {
        let target = crate::target_selection::org_file_search_target(source, path, link).unwrap();
        let mut app = App::new(source, path, 80, 24);
        app.reveal_link_target(&target);
        app.apply_initial_target(&target).unwrap();
        assert_eq!(app.view.source_lines[app.cursor], Some(line), "{link}");
    }
    assert!(crate::tui::internal_link(source, path, "(outside)").is_err());
    assert!(crate::target_selection::org_file_search_target(source, path, "(missing)").is_err());
}

#[test]
fn file_links_resolve_relative_paths_and_revision_fallbacks() {
    let current = Path::new("/tmp/project/notes/card.org");
    let plain = crate::tui::file_link_target(current, "file:../src/main.rs::42").unwrap();
    assert_eq!(plain.path, Path::new("/tmp/project/src/main.rs"));
    assert_eq!(plain.line, Some(42));
    assert!(plain.revision.is_none());
    let revision =
        crate::tui::file_link_target(current, "file-rev:abc1234:../src/main.rs").unwrap();
    assert_eq!(revision.revision.as_deref(), Some("abc1234"));
    if let Some(home) = std::env::var_os("HOME") {
        let home_path = Path::new(&home).join("src/example.rs");
        let tilde = crate::tui::file_link_target(current, "file:~/src/example.rs::line:7").unwrap();
        assert_eq!(tilde.path, home_path);
        assert_eq!(tilde.line, Some(7));
        let tilde_revision =
            crate::tui::file_link_target(current, "file-rev:abc1234:~/src/example.rs").unwrap();
        assert_eq!(tilde_revision.path, home_path);
    }
    assert!(crate::tui::file_link_target(current, "file-rev:--help:src/main.rs").is_none());
}

#[test]
fn missing_org_relative_link_tries_project_root_before_revision() {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("pere-root-links-{}-{nonce}", std::process::id()));
    std::fs::create_dir_all(root.join("notes")).unwrap();
    std::fs::create_dir(root.join(".git")).unwrap();
    std::fs::write(root.join("target.rs"), "fn target() {}\n").unwrap();
    let current = root.join("notes/card.org");
    let link = crate::tui::file_link_target(&current, "file:target.rs::line:1").unwrap();
    assert_eq!(link.path, root.join("target.rs"));
    assert_eq!(link.line, Some(1));
    let revision = crate::tui::file_link_target(&current, "file-rev:abc1234:target.rs").unwrap();
    assert_eq!(revision.path, root.join("target.rs"));
    assert_eq!(revision.revision.as_deref(), Some("abc1234"));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn file_rev_current_files_use_normal_paths_and_buffer_identity() {
    let root = std::env::temp_dir().join(format!(
        "pere-current-rev-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(root.join("notes")).unwrap();
    let target = root.join("current.org");
    std::fs::write(&target, "* Current\n<<anchor>>\n").unwrap();
    let current = root.join("notes/index.org");
    let mut filenames = vec!["../current.org".to_owned(), target.display().to_string()];
    if let Some(home) = std::env::var_os("HOME") {
        let depth = Path::new(&home)
            .components()
            .filter(|part| matches!(part, std::path::Component::Normal(_)))
            .count();
        filenames.push(format!(
            "~/{}{}",
            "../".repeat(depth),
            target.strip_prefix("/").unwrap().display()
        ));
    }
    for filename in filenames {
        let ordinary =
            crate::tui::file_link_target(&current, &format!("file:{filename}::anchor")).unwrap();
        let revision = crate::tui::file_link_target(
            &current,
            &format!("file-rev:deadbeef:{filename}::anchor"),
        )
        .unwrap();
        assert_eq!(revision.path, ordinary.path);
        assert_eq!(revision.revision.as_deref(), Some("deadbeef"));
        let classified = crate::tui::classify_file_link(
            &crate::worker::WorkerPermit::for_test(),
            revision,
            (current.clone(), None),
            crate::tui::window::WindowRef::PRIMARY,
            false,
        )
        .unwrap();
        let crate::tui::navigation::LinkDestination::File {
            link: current_file, ..
        } = classified
        else {
            panic!("the working-tree file remains a file destination");
        };
        assert!(current_file.revision.is_none());
        let (app, contents, identity) =
            crate::tui::open_org_file_link(&current_file, 80, 24).unwrap();
        assert!(contents.contains("Current"));
        assert!(identity.is_none());
        assert_eq!(app.view.source_lines[app.cursor], Some(2));
    }
    let missing = crate::tui::file_link_target(&current, "file-rev:deadbeef:missing.org").unwrap();
    assert!(crate::tui::open_org_file_link(&missing, 80, 24).is_err());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn source_local_search_keeps_the_historical_resource_when_a_current_file_exists() {
    use crate::tui::navigation::{Buffer, Leave};
    use crate::tui::{FileLink, MessageLog, Overlay, ScreenSize};

    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "pere-historical-source-local-link-{}-{nonce}",
        std::process::id()
    ));
    std::fs::create_dir_all(&root).unwrap();
    let path = root.join("source.rs");
    std::fs::write(&path, "fn historical_marker() {}\n").unwrap();
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    git(&["init", "-q"]);
    git(&["add", "source.rs"]);
    git(&[
        "-c",
        "commit.gpgsign=false",
        "-c",
        "user.name=Ov Test",
        "-c",
        "user.email=pere@example.test",
        "commit",
        "-q",
        "-m",
        "historical source",
    ]);
    let revision = git(&["rev-parse", "--short", "HEAD"]);
    let revision = revision.trim().to_owned();
    std::fs::write(&path, "fn working_tree_only() {}\n").unwrap();

    let historical = crate::tui::SourceView::open(
        &FileLink {
            path: path.clone(),
            revision: Some(revision.clone()),
            line: None,
            search: None,
            column: None,
        },
        80,
        24,
    )
    .unwrap();
    let mut historical = historical;
    historical.wait_for_outline();
    assert!(
        historical
            .buffer
            .resource()
            .text()
            .unwrap()
            .contains("historical_marker")
    );
    let app = App::new("", &path, 80, 24);
    let mut nav = crate::tui::navigation::Navigation::new(app, None, false, path.clone());
    nav.switch_buffer(
        (path.clone(), Some(revision.clone())),
        Buffer::Source(Box::new(historical)),
        Leave::BACK,
    );
    let mut messages = MessageLog::default();
    let mut overlay = Overlay::None;
    let job = crate::tui::activate_source_link(
        &mut nav,
        &mut messages,
        &mut overlay,
        &path,
        "historical_marker",
        false,
        ScreenSize {
            width: 80,
            height: 24,
        },
    );
    assert!(
        job.is_none(),
        "the existing historical source view handles its link"
    );
    assert_eq!(nav.current_revision.as_deref(), Some(revision.as_str()));
    let source = nav
        .source_view
        .as_ref()
        .unwrap()
        .buffer
        .resource()
        .text()
        .unwrap();
    assert!(source.contains("historical_marker"));
    assert!(!source.contains("working_tree_only"));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn file_link_classifier_prefers_current_org_directories_even_when_pinned() {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "pere-current-directory-link-{}-{nonce}",
        std::process::id()
    ));
    std::fs::create_dir_all(root.join("notes/catalog.org")).unwrap();
    std::fs::write(root.join("notes/catalog.org/child.org"), "* Child\n").unwrap();
    // Link-root discovery only needs the marker; this fixture is about
    // candidate order, not Git history.
    std::fs::create_dir(root.join(".git")).unwrap();
    let origin = root.join("notes/index.org");
    let link = crate::tui::file_link_target(&origin, "file-rev:deadbeef:catalog.org").unwrap();
    assert_eq!(link.path, root.join("notes/catalog.org"));
    assert_eq!(link.revision.as_deref(), Some("deadbeef"));
    let destination = crate::tui::classify_file_link(
        &crate::worker::WorkerPermit::for_test(),
        link,
        (origin.clone(), None),
        crate::tui::window::WindowRef::PRIMARY,
        false,
    )
    .unwrap();
    let crate::tui::navigation::LinkDestination::Directory { path, .. } = destination else {
        panic!("a current .org directory is a directory destination");
    };
    assert_eq!(path, root.join("notes/catalog.org"));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn file_rev_missing_paths_classify_historical_trees_but_not_blobs() {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "pere-historical-destination-{}-{nonce}",
        std::process::id()
    ));
    std::fs::create_dir_all(root.join("archive.org")).unwrap();
    std::fs::write(root.join("archive.org/index.org"), "* Archived\n").unwrap();
    std::fs::write(root.join("gone.org"), "* Historical blob\n").unwrap();
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    git(&["init", "-q"]);
    git(&["add", "archive.org", "gone.org"]);
    git(&[
        "-c",
        "commit.gpgsign=false",
        "-c",
        "user.name=Ov Test",
        "-c",
        "user.email=pere@example.test",
        "commit",
        "-q",
        "-m",
        "fixture",
    ]);
    let revision = git(&["rev-parse", "--short", "HEAD"]);
    let revision = revision.trim();
    std::fs::remove_dir_all(root.join("archive.org")).unwrap();
    std::fs::remove_file(root.join("gone.org")).unwrap();
    let origin = root.join("index.org");
    let permit = crate::worker::WorkerPermit::for_test();
    let tree = crate::tui::classify_file_link(
        &permit,
        crate::tui::file_link_target(&origin, &format!("file-rev:{revision}:archive.org")).unwrap(),
        (origin.clone(), None),
        crate::tui::window::WindowRef::PRIMARY,
        false,
    )
    .unwrap();
    assert!(matches!(
        tree,
        crate::tui::navigation::LinkDestination::HistoricalDirectory {
            ref path,
            revision: ref pinned,
            ..
        } if path == &root.join("archive.org") && pinned == revision
    ));
    let blob = crate::tui::classify_file_link(
        &permit,
        crate::tui::file_link_target(&origin, &format!("file-rev:{revision}:gone.org")).unwrap(),
        (origin.clone(), None),
        crate::tui::window::WindowRef::PRIMARY,
        false,
    )
    .unwrap();
    assert!(matches!(
        blob,
        crate::tui::navigation::LinkDestination::File { ref link, .. }
            if link.revision.as_deref() == Some(revision)
    ));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn nested_link_finds_project_root_directory_before_historical_candidate() {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "pere-root-directory-link-{}-{nonce}",
        std::process::id()
    ));
    std::fs::create_dir_all(root.join("notes/nested")).unwrap();
    std::fs::create_dir_all(root.join("catalog.org")).unwrap();
    std::fs::write(root.join("catalog.org/child.org"), "* Child\n").unwrap();
    std::fs::create_dir(root.join(".git")).unwrap();
    let origin = root.join("notes/nested/index.org");
    let link = crate::tui::file_link_target(&origin, "file-rev:deadbeef:catalog.org").unwrap();
    assert_eq!(link.path, root.join("catalog.org"));
    let destination = crate::tui::classify_file_link(
        &crate::worker::WorkerPermit::for_test(),
        link,
        (origin.clone(), None),
        crate::tui::window::WindowRef::PRIMARY,
        false,
    )
    .unwrap();
    assert!(matches!(
        destination,
        crate::tui::navigation::LinkDestination::Directory { ref path, .. }
            if path == &root.join("catalog.org")
    ));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn stale_directory_results_leave_overlays_and_other_windows_alone() {
    use crate::tui::window::{FrameId, WindowId, WindowRef};
    use crate::tui::{FilePicker, MessageLog, Overlay, ScreenSize};

    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "pere-stale-directory-link-{}-{nonce}",
        std::process::id()
    ));
    std::fs::create_dir_all(&root).unwrap();
    let origin = root.join("origin.org");
    let app = App::new("* Origin\n", &origin, 80, 24);
    let mut nav = crate::tui::navigation::Navigation::new(app, None, false, origin.clone());
    let mut messages = MessageLog::default();
    let screen = ScreenSize {
        width: 80,
        height: 24,
    };
    let mut newer_picker = FilePicker::from_directory(&root, nav.key());
    newer_picker.query = "newer query".to_owned();
    let mut overlay = Overlay::FilePicker(Box::new(newer_picker));
    let mut pending = None;
    let result = crate::tui::navigation::LinkDestination::Directory {
        path: root.clone(),
        origin: nav.key(),
        window: nav.selected_window_ref(),
    };
    crate::tui::finish_link_destination(
        &mut nav,
        &mut messages,
        &mut overlay,
        &mut pending,
        result,
        screen,
        None,
    );
    assert!(pending.is_none(), "a newer overlay prevents directory work");
    let Overlay::FilePicker(picker) = &overlay else {
        panic!("a newer picker remains installed");
    };
    assert_eq!(picker.query, "newer query");

    overlay = Overlay::None;
    let result = crate::tui::navigation::LinkDestination::Directory {
        path: root.clone(),
        origin: nav.key(),
        window: WindowRef {
            frame: FrameId(0),
            window: WindowId::at(8),
        },
    };
    crate::tui::finish_link_destination(
        &mut nav,
        &mut messages,
        &mut overlay,
        &mut pending,
        result,
        screen,
        None,
    );
    assert!(
        overlay.is_none(),
        "a result for another window is discarded"
    );
    let result = crate::tui::navigation::LinkDestination::Directory {
        path: root.clone(),
        origin: (root.join("another.org"), None),
        window: nav.selected_window_ref(),
    };
    crate::tui::finish_link_destination(
        &mut nav,
        &mut messages,
        &mut overlay,
        &mut pending,
        result,
        screen,
        None,
    );
    assert!(
        overlay.is_none(),
        "a result for another buffer is discarded"
    );
    assert!(
        pending.is_none(),
        "stale owners cannot schedule directory work"
    );
    let newer_root = root.join("newer");
    std::fs::create_dir(&newer_root).unwrap();
    pending = crate::tui::entry_view::Opening::reroot(
        &mut nav,
        crate::mode::Catalog::default().launcher(),
        newer_root.clone(),
        None,
        screen,
    );
    let result = crate::tui::navigation::LinkDestination::Directory {
        path: root.clone(),
        origin: nav.key(),
        window: nav.selected_window_ref(),
    };
    crate::tui::finish_link_destination(
        &mut nav,
        &mut messages,
        &mut overlay,
        &mut pending,
        result,
        screen,
        None,
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while pending.is_some() {
        crate::tui::entry_view::Opening::poll_or_cancel(&mut pending, &mut nav, false);
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert_eq!(nav.app.entries.as_ref().unwrap().root(), newer_root);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn org_file_search_options_reach_anchors_headings_and_text() {
    let source = "* First\n:PROPERTIES:\n:CUSTOM_ID: custom\n:END:\nBody.\n<<anchor>>\n* Second\nUnique phrase.\n";
    let path = Path::new("x.org");
    for (search, line) in [
        ("#custom", 1),
        ("anchor", 6),
        ("<<anchor>>", 6),
        ("*Second", 7),
        ("Unique phrase", 8),
        ("8", 8),
    ] {
        let target = crate::target_selection::org_file_search_target(source, path, search).unwrap();
        let mut app = App::new(source, path, 80, 24);
        app.reveal_link_target(&target);
        app.apply_initial_target(&target).unwrap();
        assert_eq!(app.view.source_lines[app.cursor], Some(line), "{search}");
        if matches!(search, "anchor" | "<<anchor>>") {
            assert_eq!(
                app.source_point().unwrap().byte(),
                source.find("<<anchor>>").unwrap()
            );
            assert_eq!(app.editor_origin().unwrap().line_column(), (6, 1));
        }
    }
    assert!(
        crate::target_selection::org_file_search_target(source, path, "missing anchor").is_err()
    );
}

#[test]
fn missing_file_rev_org_link_opens_historical_content() {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let directory =
        std::env::temp_dir().join(format!("pere-file-rev-{}-{nonce}", std::process::id()));
    std::fs::create_dir(&directory).unwrap();
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(&directory)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    git(&["init", "-q"]);
    let old = directory.join("old.org");
    std::fs::write(&old, "* Historical\n<<target>>\n").unwrap();
    git(&["add", "old.org"]);
    git(&[
        "-c",
        "commit.gpgsign=false",
        "-c",
        "user.name=Ov Test",
        "-c",
        "user.email=pere@example.test",
        "commit",
        "-q",
        "-m",
        "fixture",
    ]);
    let sha = git(&["rev-parse", "--short", "HEAD"]);
    std::fs::remove_file(&old).unwrap();
    let link = crate::tui::file_link_target(
        &directory.join("index.org"),
        &format!("file-rev:{}:old.org::target", sha.trim()),
    )
    .unwrap();
    let (app, source, revision) = crate::tui::open_org_file_link(&link, 80, 24).unwrap();
    assert_eq!(revision.as_deref(), Some(sha.trim()));
    assert!(source.contains("Historical"));
    assert_eq!(app.view.source_lines[app.cursor], Some(2));
    std::fs::create_dir(directory.join("notes")).unwrap();
    let root_relative = crate::tui::file_link_target(
        &directory.join("notes/index.org"),
        &format!("file-rev:{}:old.org::target", sha.trim()),
    )
    .unwrap();
    assert_eq!(root_relative.path, old);
    assert!(crate::tui::open_org_file_link(&root_relative, 80, 24).is_ok());
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn file_rev_link_finds_enclosing_current_file_before_reading_the_revision() {
    let root = std::env::temp_dir().join(format!(
        "pere-nested-repos-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(root.join("src")).unwrap();
    let git = |directory: &Path, args: &[&str]| {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(directory)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    git(&root, &["init", "-q"]);
    let target = root.join("src/target.org");
    std::fs::write(&target, "* Old revision\n").unwrap();
    git(&root, &["add", "src/target.org"]);
    git(
        &root,
        &[
            "-c",
            "commit.gpgsign=false",
            "-c",
            "user.name=Ov Test",
            "-c",
            "user.email=pere@example.test",
            "commit",
            "-q",
            "-m",
            "fixture",
        ],
    );
    let revision = git(&root, &["rev-parse", "--short", "HEAD"]);
    std::fs::write(&target, "* Current revision\n").unwrap();
    let notes = root.join(".claude/notes");
    std::fs::create_dir_all(notes.join("review")).unwrap();
    git(&notes, &["init", "-q"]);
    let link = crate::tui::file_link_target(
        &notes.join("review/index.org"),
        &format!("file-rev:{}:src/target.org", revision.trim()),
    )
    .unwrap();
    assert_eq!(link.path, target);
    let classified = crate::tui::classify_file_link(
        &crate::worker::WorkerPermit::for_test(),
        link,
        (notes.join("review/index.org"), None),
        crate::tui::window::WindowRef::PRIMARY,
        false,
    )
    .unwrap();
    let crate::tui::navigation::LinkDestination::File {
        link: current_file, ..
    } = classified
    else {
        panic!("the current file takes precedence over its revision pin");
    };
    assert_eq!(current_file.revision, None);
    assert_eq!(
        crate::tui::file_link_bytes(&current_file).unwrap(),
        b"* Current revision\n"
    );
    let (_, _, opened_revision) = crate::tui::open_org_file_link(&current_file, 80, 24).unwrap();
    assert!(opened_revision.is_none());
    let sibling = notes.join("review/src/target.org");
    std::fs::create_dir_all(sibling.parent().unwrap()).unwrap();
    std::fs::write(&sibling, "* Adjacent current file\n").unwrap();
    let adjacent = crate::tui::file_link_target(
        &notes.join("review/index.org"),
        &format!("file-rev:{}:src/target.org", revision.trim()),
    )
    .unwrap();
    assert_eq!(adjacent.path, sibling);
    assert_eq!(adjacent.revision.as_deref(), Some(revision.trim()));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn related_map_near_current_file_resolves_repo_and_host_paths() {
    let root = std::env::temp_dir().join(format!(
        "pere-related-map-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let notes = root.join("notes");
    let other = root.join("other");
    std::fs::create_dir_all(notes.join("review")).unwrap();
    std::fs::create_dir_all(other.join("src")).unwrap();
    let git = |directory: &Path, args: &[&str]| {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(directory)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    git(&notes, &["init", "-q"]);
    git(&other, &["init", "-q"]);
    let target = other.join("src/target.org");
    std::fs::write(&target, "* Related revision\n").unwrap();
    git(&other, &["add", "src/target.org"]);
    git(
        &other,
        &[
            "-c",
            "commit.gpgsign=false",
            "-c",
            "user.name=Ov Test",
            "-c",
            "user.email=pere@example.test",
            "commit",
            "-q",
            "-m",
            "fixture",
        ],
    );
    let revision = git(&other, &["rev-parse", "--short", "HEAD"]);
    std::fs::write(
        notes.join("review/.pere-related-map"),
        "# One entry per line\nrepo ../../other\nmap /Users/tavis/other => ../../other\n",
    )
    .unwrap();
    let current = notes.join("review/index.org");
    for filename in ["src/target.org", "/Users/tavis/other/src/target.org"] {
        let link = crate::tui::file_link_target(
            &current,
            &format!("file-rev:{}:{filename}", revision.trim()),
        )
        .unwrap();
        assert_eq!(link.path, target, "{filename}");
        assert_eq!(
            crate::tui::file_link_bytes(&link).unwrap(),
            b"* Related revision\n"
        );
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn link_fixture_exposes_tilde_project_relative_and_revision_links() {
    let source = include_str!("../../../examples/link-test/links.org");
    let links = drawn_link_targets(source);
    for target in [
        "id:pere-link-local",
        "file:examples/link-test/other.org::*Remote target",
        "file:~/src/peregrine/examples/link-test/other.org::*Remote target",
        "file-rev:c18f6569:historical.org::archived-anchor",
        "file:source.rs::line:7",
        "file:source.rs::*source_marker",
        "file:source.rs::symbol:graph/algorithms/shortest_route",
        "file:source.rs::symbol:protocol/decode",
    ] {
        assert!(links.iter().any(|link| link == target), "missing {target}");
    }
}

#[test]
fn directory_file_links_use_shared_entry_opening_and_retained_back_history() {
    use crate::tui::{
        LinkActivation, MessageLog, Navigation, Overlay, ScreenSize, entry_view, navigation,
    };
    use std::time::{Duration, Instant};
    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .unwrap();
    let root = home
        .join(".cache/peregrine/scratch")
        .join(format!("c576-dir-link-{}", std::process::id()));
    let target = root.join("directory with spaces.org");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::write(target.join("child.org"), "* Child\n").unwrap();
    let origin = root.join("origin.org");
    let relative = "file:directory with spaces.org".to_owned();
    let home_relative = format!("file:~/{}", target.strip_prefix(&home).unwrap().display());
    let mut targets = vec![relative, home_relative];
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&target, root.join("alias")).unwrap();
        targets.push("file:alias".to_owned());
    }
    for width in [100, 54] {
        for link in &targets {
            let source = format!("* Origin\nRetained origin contents.\n[[{link}][directory]]\n");
            let document = crate::document::OutlineDocument::from_source(
                &crate::mode::ORG_MODE,
                &source,
                &origin,
            );
            let mut nav = Navigation::new(
                App::from_document(&document, &origin, width, 30),
                None,
                false,
                origin.clone(),
            );
            let window = nav.selected_window_ref();
            let mut messages = MessageLog::default();
            let mut overlay = Overlay::None;
            let screen = ScreenSize { width, height: 30 };
            let hit = nav.app.link_hits().into_iter().next().unwrap();
            let job = crate::tui::activate_document_link(
                &mut nav,
                &document,
                LinkActivation {
                    link: link.clone(),
                    prepared_offset: hit.prepared_offset,
                    external: false,
                    pointer: None,
                },
                &mut messages,
                &mut overlay,
                screen,
            )
            .expect("link resolution is worker owned");
            let deadline = Instant::now() + Duration::from_secs(5);
            let completion = loop {
                if let Some(result) = job.poll() {
                    let navigation::Opened::LinkResolved(completion) = result.unwrap() else {
                        panic!("shared link transaction");
                    };
                    break completion;
                }
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(1));
            };
            let destination =
                crate::tui::link_transaction::admit(&mut nav, &mut messages, *completion).unwrap();
            let mut pending = None;
            assert!(
                crate::tui::finish_link_destination(
                    &mut nav,
                    &mut messages,
                    &mut overlay,
                    &mut pending,
                    destination,
                    screen,
                    None
                )
                .is_none()
            );
            assert!(
                overlay.is_none(),
                "directory links use the buffer provider, not an overlay"
            );
            assert_eq!(
                nav.current_path, origin,
                "the accepted origin remains until preparation finishes"
            );
            while pending.is_some() {
                entry_view::Opening::poll_or_cancel(&mut pending, &mut nav, false);
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(1));
            }
            assert_eq!(nav.major_mode(), &crate::mode::DIRECTORY_MODE);
            assert_eq!(
                nav.app
                    .entries
                    .as_ref()
                    .unwrap()
                    .root()
                    .canonicalize()
                    .unwrap(),
                target.canonicalize().unwrap()
            );
            assert_eq!(nav.selected_window_ref(), window);
            let visit = nav.bury_buffer(width, 30).unwrap();
            nav.finish_visit_for_test(visit, width, 30);
            assert_eq!(nav.current_path, origin);
            assert!(nav.app.source.contains("Retained origin contents"));
        }
    }
    std::fs::remove_dir_all(root).unwrap();
}
