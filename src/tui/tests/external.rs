//! Relative and stdin links, and Git and delta subprocess behavior.

use crate::tui::motion::PointMotion;
use crate::tui::{strip_ansi, App};
use std::path::Path;

#[test]
fn strip_ansi_ends_every_escape_at_its_own_end() {
    assert_eq!(strip_ansi("\x1b[0Kabc m x"), "abc m x");
    assert_eq!(strip_ansi("\x1b[1;31mred\x1b[0m plain"), "red plain");
    assert_eq!(
        strip_ansi("a\x1b]8;;file:///x\x1b\\link\x1b]8;;\x07b"),
        "alinkb"
    );
    assert_eq!(strip_ansi("lone\x1b"), "lone");
    assert_eq!(strip_ansi("é\x1bé"), "éé");
}

#[test]
fn bare_relative_paths_resolve_links_from_the_working_directory() {
    // `..` exists below every working directory; a named subdirectory
    // would tie the test to running from the checkout.
    let cwd = std::env::current_dir().unwrap().canonicalize().unwrap();
    assert_eq!(crate::tui::link_directory(Path::new("x.org")).unwrap(), cwd);
    assert_eq!(
        crate::tui::link_directory(Path::new("../x.org")).unwrap(),
        cwd.parent().unwrap_or(&cwd)
    );
}

#[test]
fn a_stdin_buffer_resolves_relative_links_against_its_directory() {
    let dir = std::env::temp_dir().join(format!("ov-stdin-link-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    std::fs::write(dir.join("sub/other.org"), "* Other\n").unwrap();
    // As `--as DIR/real.md` would: the mode of that name, a real file of
    // that name on disk, and the buffer's own virtual path beside it.
    let real = dir.join("real.md");
    std::fs::write(&real, "# On disk\n").unwrap();
    let path = crate::mode::stdin_path(&dir, crate::mode::mode_for(&real));
    assert_ne!(path, real);
    assert_eq!(crate::mode::mode_for(&path), crate::mode::mode_for(&real));
    let input = format!(
        "# Start\nOpening text.\n\n## Child\nChild text.\n{}\n### Nested\nNested text.\n",
        (0..28)
            .map(|line| format!("Child filler {line}."))
            .collect::<Vec<_>>()
            .join("\n\n")
    );
    let input_bytes = input.as_bytes().to_vec();
    crate::paths::install_stdin_buffer(crate::paths::StdinBuffer::new(
        path.clone(),
        input_bytes.clone(),
    ));
    assert!(crate::paths::is_stdin_buffer(&path));
    assert_eq!(crate::paths::display_path(&path), "*stdin*");
    assert_eq!(
        crate::input_safety::read_text_bytes(&path).unwrap(),
        input_bytes
    );
    assert_eq!(
        crate::tui::resolve_link_path(&path, "sub/other.org", None),
        Some(dir.join("sub/other.org"))
    );
    // A link to the real file of the same name reads the disk, not the buffer.
    assert_eq!(
        crate::tui::resolve_link_path(&path, "real.md", None),
        Some(real.clone())
    );
    assert_eq!(
        crate::input_safety::read_text_bytes(&real).unwrap(),
        b"# On disk\n"
    );
    let document =
        crate::document::OutlineDocument::from_source(crate::mode::mode_for(&path), &input, &path);
    let mut app = crate::tui::App::from_document(&document, &path, 80, 24);
    let nested = app
        .outline
        .iter()
        .find(|item| {
            item.segments
                .last()
                .is_some_and(|(_, title)| title == "Nested")
        })
        .expect("nested heading is in the outline")
        .offset;
    app.folded.insert(nested);
    app.set_point_row(
        app.view
            .text
            .lines()
            .position(|line| line.contains("Child filler 27"))
            .expect("child text is rendered"),
    );
    app.keep_point_visible();
    assert!(app.cursor > 0 && app.top > 0, "test state is nondefault");
    let expected_cursor = app.cursor;
    let expected_top = app.top;
    let key = (path.clone(), None);
    let mut buried = crate::tui::navigation::BufferList::default();
    buried.bury(
        key.clone(),
        crate::tui::navigation::Buffer::Document(Box::new(
            crate::tui::navigation::DocumentBuffer::new(app, document),
        )),
    );
    let restored = buried.take(&key).expect("configured stdin stays virtual");
    let crate::tui::navigation::Buffer::Document(restored) = restored.payload() else {
        panic!("stdin Markdown remains a document buffer");
    };
    assert_eq!(restored.app.cursor, expected_cursor);
    assert_eq!(restored.app.top, expected_top);
    assert!(restored.app.folded.contains(&nested));
    assert_eq!(crate::tui::navigation::modified_now(&key).unwrap(), None);
    let unrelated = (dir.join("missing.md"), None);
    assert_eq!(
        crate::tui::navigation::modified_now(&unrelated)
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::NotFound
    );
    let orphan_resource = crate::resource::ResourceData::new(b"# Orphan\n".to_vec(), None);
    let orphan = crate::document::OutlineDocument::prepare_resource(
        crate::mode::mode_for(&unrelated.0),
        orphan_resource,
        &unrelated.0,
        crate::document::Escapes::Dropped,
    )
    .unwrap();
    let orphan_app = crate::tui::App::from_prepared(&orphan, &unrelated.0, 80, 24);
    let mut unrelated_buffers = crate::tui::navigation::BufferList::default();
    unrelated_buffers.bury(
        unrelated.clone(),
        crate::tui::navigation::Buffer::Document(Box::new(
            crate::tui::navigation::DocumentBuffer::new(orphan_app, orphan.document),
        )),
    );
    assert!(unrelated_buffers.take(&unrelated).is_none());
    let mut info = crate::tui::file_info::FileInfo::open(path.clone(), None);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while info.error().is_none() && std::time::Instant::now() < deadline {
        info.poll();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let error = info.error().expect("file info fails").to_owned();
    assert!(
        error.contains("*stdin*") && error.contains("no file"),
        "{error}"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn missing_delta_falls_back_to_plain_rows() {
    use std::{process::Command, sync::Arc};
    let missing = Command::new("/nonexistent/ov-delta");
    let input = Arc::new(b"commit abc\n+added line\n".repeat(20_000));
    assert_eq!(
        crate::tui::colorize_with_delta(missing, Arc::clone(&input)).unwrap(),
        None
    );
    let cat = Command::new("cat");
    let rows = crate::tui::colorize_with_delta(cat, input)
        .unwrap()
        .unwrap();
    assert_eq!(rows.len(), 40_000);
    assert_eq!(rows[1], "+added line");
}

#[test]
fn git_failures_read_short_and_unknown_ones_keep_gits_words() {
    let missing = b"fatal: path 'a/b.org' does not exist in 'c18f656'\n";
    let error = crate::tui::git_failure(missing, Some("a/b.org"), "c18f656");
    assert_eq!(error.to_string(), "a/b.org not in c18f656");
    let unknown = b"fatal: invalid object name '0000000'.\n";
    let error = crate::tui::git_failure(unknown, Some("a.org"), "0000000");
    assert_eq!(error.to_string(), "unknown revision 0000000");
    let error = crate::tui::git_failure(unknown, None, "0000000");
    assert_eq!(error.to_string(), "unknown revision 0000000");
    let none = b"fatal: not a git repository (or any parent up to mount point /)\nStopping.\n";
    let error = crate::tui::git_failure(none, Some("a.org"), "HEAD");
    assert_eq!(error.to_string(), "not a git repository");
    let other = b"error: something odd\n";
    let error = crate::tui::git_failure(other, Some("a.org"), "HEAD");
    assert_eq!(error.to_string(), "git show failed: error: something odd");
}

#[test]
fn a_shown_git_failure_logs_gits_full_text_and_echoes_the_short_one() {
    let stderr = b"fatal: path 'a/b.org' does not exist in 'c18f656'\n";
    let error = crate::tui::git_failure(stderr, Some("a/b.org"), "c18f656");
    let path = Path::new("/srv/notes/a.org");
    let app = App::from_document(
        &crate::document::OutlineDocument::from_source(&crate::mode::ORG_MODE, "* One\n", path),
        path,
        80,
        24,
    );
    let mut nav = crate::tui::navigation::Navigation::new(app, None, false, path.to_owned());
    let mut messages = crate::tui::message_log::MessageLog::default();
    crate::tui::report_link_failure(&mut nav, &mut messages, &error);
    assert_eq!(
        nav.app.echo_message.as_deref(),
        Some("Link failed: a/b.org not in c18f656")
    );
    let log = messages.org_source().text;
    assert!(
        log.contains("git show failed: fatal: path 'a/b.org' does not exist in 'c18f656'"),
        "{log}"
    );
    // Any other failure adds nothing but the echo.
    let mut messages = crate::tui::message_log::MessageLog::default();
    let other = crate::tui::git_failure(b"error: odd\n", None, "HEAD");
    crate::tui::report_link_failure(&mut nav, &mut messages, &other);
    assert_eq!(messages.entries().count(), 0);
}

#[test]
fn delta_ignores_user_features_from_the_environment() {
    let command = crate::tui::delta_command(80);
    let removed: Vec<_> = command
        .get_envs()
        .filter(|(_, value)| value.is_none())
        .map(|(name, _)| name.to_owned())
        .collect();
    for name in ["DELTA_FEATURES", "DELTA_NAVIGATE", "DELTA_PAGER"] {
        assert!(removed.iter().any(|removed| removed == name), "{name}");
    }
    assert!(command.get_args().any(|arg| arg == "--no-gitconfig"));
}

#[test]
fn delta_hunk_headers_use_the_hunk_header_face() {
    let args: Vec<_> = crate::tui::delta_command(80)
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let [r, g, b] = crate::tui::faces::HUNK_HEADER.fg.unwrap();
    let colour = format!("#{r:02x}{g:02x}{b:02x}");
    for option in [
        "--hunk-header-line-number-style",
        "--hunk-header-file-style",
        "--file-style",
    ] {
        let at = args.iter().position(|arg| arg == option).unwrap();
        assert_eq!(args[at + 1], colour, "{option}");
    }
    let at = args
        .iter()
        .position(|arg| arg == "--hunk-header-decoration-style")
        .unwrap();
    assert_eq!(args[at + 1], format!("{colour} box"));
}
