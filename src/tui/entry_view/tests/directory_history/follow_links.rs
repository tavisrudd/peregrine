//! Follow real project links through the re-root and directory-history owner.
use super::*;
use crate::mode::DIRECTORY_MODE;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::symlink;

fn project() -> (FileFixture, PathBuf, PathBuf) {
    let fixture = FileFixture::new();
    let project = fixture.join("project");
    let dotfiles = fixture.join("dotfiles");
    fs::create_dir_all(project.join(".git")).unwrap();
    fs::create_dir_all(dotfiles.join(".git")).unwrap();
    fs::create_dir_all(dotfiles.join("docs")).unwrap();
    fs::write(dotfiles.join("docs/guide-a.org"), "* Additional guide\n").unwrap();
    fs::write(dotfiles.join("docs/guide.org"), "* User guide\n").unwrap();
    fs::write(project.join("README.md"), "# Project\n").unwrap();
    symlink("../dotfiles/docs", project.join("docs")).unwrap();
    symlink("../dotfiles/docs/guide.org", project.join("guide.org")).unwrap();
    symlink("../dotfiles/docs/guide.org", project.join("notes.org")).unwrap();
    symlink("../dotfiles/missing", project.join("broken")).unwrap();
    symlink("loop-b", project.join("loop-a")).unwrap();
    symlink("loop-a", project.join("loop-b")).unwrap();
    symlink("profile-17-link", project.join("profile")).unwrap();
    symlink("../dotfiles/docs", project.join("profile-17-link")).unwrap();
    (fixture, project, dotfiles)
}

fn follow(nav: &mut Navigation, path: PathBuf) {
    let opening = Opening::follow_link(
        nav,
        Follow {
            link: path,
            from_end: 0,
        },
        SIZE,
    );
    install(nav, opening);
}

#[test]
fn directory_follow_keeps_query_cursor_and_restores_departure() {
    let (_fixture, project, dotfiles) = project();
    let mut nav = directory_navigation(&project, SIZE);
    search(&mut nav, "docs", 2);
    select(&mut nav, &project.join("docs"));
    let before = state(&mut nav);
    follow(&mut nav, project.join("docs"));
    let target = dotfiles.join("docs").canonicalize().unwrap();
    assert_eq!(state(&mut nav).0, target);
    assert_eq!(
        (
            entries(&mut nav).query.clone(),
            entries(&mut nav).input_cursor
        ),
        ("docs".to_owned(), 2)
    );
    assert_eq!(state(&mut nav).3, target);
    assert!(entries(&mut nav).root_zoomed);
    assert_eq!(
        entries(&mut nav)
            .root_policy()
            .unwrap()
            .project_root
            .as_deref(),
        Some(dotfiles.canonicalize().unwrap().as_path())
    );
    let opening = Opening::toggle_root(&mut nav, None, SIZE).unwrap();
    install(&mut nav, opening);
    assert_eq!(state(&mut nav).0, dotfiles.canonicalize().unwrap());
    back(&mut nav).unwrap();
    back(&mut nav).unwrap();
    let after = state(&mut nav);
    assert_eq!(
        (&after.0, &after.1, after.2, &after.3),
        (&before.0, &before.1, before.2, &before.3)
    );
}

#[test]
fn file_follow_selects_the_resolved_file_and_keeps_pending_edits() {
    let (_fixture, project, dotfiles) = project();
    let mut nav = directory_navigation(&project, SIZE);
    search(&mut nav, "guide", 2);
    select(&mut nav, &project.join("guide.org"));
    let opening = Opening::follow_link(
        &mut nav,
        Follow {
            link: project.join("guide.org"),
            from_end: 0,
        },
        SIZE,
    )
    .unwrap();
    search(&mut nav, "guide ", 3);
    install(&mut nav, Some(opening));
    assert_eq!(
        state(&mut nav).0,
        dotfiles.join("docs").canonicalize().unwrap()
    );
    assert_eq!(
        state(&mut nav).3,
        dotfiles.join("docs/guide.org").canonicalize().unwrap()
    );
    assert_eq!(
        (
            entries(&mut nav).query.clone(),
            entries(&mut nav).input_cursor
        ),
        ("guide ".to_owned(), 3)
    );
    back(&mut nav).unwrap();
    assert_eq!(state(&mut nav).0, project);
    assert_eq!(
        (
            entries(&mut nav).query.clone(),
            entries(&mut nav).input_cursor
        ),
        ("guide ".to_owned(), 3)
    );
}

#[test]
fn chain_and_root_follow_resolve_all_links_and_physical_parents() {
    let (_fixture, project, dotfiles) = project();
    let mut nav = directory_navigation(&project, SIZE);
    follow(&mut nav, project.join("profile"));
    assert_eq!(
        state(&mut nav).0,
        dotfiles.join("docs").canonicalize().unwrap()
    );
    let Action::Root(parent) = entries(&mut nav).named_command(Command::EntryParent) else {
        panic!("C-l climbs the real parent")
    };
    assert_eq!(parent, dotfiles.canonicalize().unwrap());
    let mut nav = directory_navigation(&project.join("docs"), SIZE);
    follow(&mut nav, project.join("docs"));
    assert_eq!(
        state(&mut nav).0,
        dotfiles.join("docs").canonicalize().unwrap()
    );
    back(&mut nav).unwrap();
    assert_eq!(state(&mut nav).0, project.join("docs"));
}

#[test]
fn broken_loop_and_non_link_refuse_without_changing_history() {
    let (_fixture, project, _dotfiles) = project();
    let mut nav = directory_navigation(&project, SIZE);
    for (name, reason) in [
        ("broken", "broken link"),
        ("loop-a", "link loop"),
        ("README.md", "not a symbolic link"),
    ] {
        select(&mut nav, &project.join(name));
        let before = state(&mut nav);
        nav.clear_echo();
        follow(&mut nav, project.join(name));
        assert_eq!(state(&mut nav), before);
        let expected = if name == "README.md" {
            "Selected row is not a symbolic link".to_owned()
        } else {
            format!("Cannot follow {}: {reason}", project.join(name).display())
        };
        assert_eq!(
            nav.echo_message().map(|(text, _)| text),
            Some(expected.as_str())
        );
    }
    let row = entries(&mut nav)
        .projection
        .rows
        .iter()
        .find(|row| {
            row.target
                .as_ref()
                .is_some_and(|target| target.0 == project.join("broken"))
        })
        .unwrap();
    assert!(
        matches!(row.selects, RowSelects::Nothing),
        "a broken row is navigable but cannot collect a file"
    );
}

#[test]
fn unlisted_resolved_file_echoes_and_keeps_the_new_root() {
    let (_fixture, project, dotfiles) = project();
    fs::write(dotfiles.join("docs/.private.org"), "* Private\n").unwrap();
    symlink("../dotfiles/docs/.private.org", project.join("private.org")).unwrap();
    let mut nav = directory_navigation(&project, SIZE);
    follow(&mut nav, project.join("private.org"));
    assert_eq!(
        state(&mut nav).0,
        dotfiles.join("docs").canonicalize().unwrap()
    );
    assert!(
        nav.echo_message()
            .unwrap()
            .0
            .contains("not in the new listing")
    );
}

#[test]
fn pending_follow_refuses_toggle_and_back_cancels_it() {
    let (_fixture, project, dotfiles) = project();
    let mut nav = directory_navigation(&project, SIZE);
    let mut pending = Opening::follow_link(
        &mut nav,
        Follow {
            link: project.join("docs"),
            from_end: 0,
        },
        SIZE,
    );
    assert!(matches!(
        Opening::toggle_root(&mut nav, pending.as_ref(), SIZE),
        Err("Cannot toggle roots while following a link")
    ));
    Opening::travel(&mut nav, &mut pending, HistoryDirection::Back, SIZE).unwrap();
    assert!(pending.is_none());
    assert_eq!(state(&mut nav).0, project);
    assert_eq!(state(&mut nav).4, (0, 1));
    forward(&mut nav).unwrap();
    assert_eq!(
        state(&mut nav).0,
        dotfiles.join("docs").canonicalize().unwrap()
    );
}

#[test]
fn kept_query_reports_a_hidden_target_separately_from_an_unlisted_file() {
    let (_fixture, project, dotfiles) = project();
    let mut nav = directory_navigation(&project, SIZE);
    search(&mut nav, "notes", 2);
    select(&mut nav, &project.join("notes.org"));
    nav.clear_echo();
    follow(&mut nav, project.join("notes.org"));
    let entries = entries(&mut nav);
    assert_eq!(
        entries.root(),
        dotfiles.join("docs").canonicalize().unwrap()
    );
    assert_eq!((&*entries.query, entries.input_cursor), ("notes", 2));
    assert!(entries.selected_target().is_none());
    assert_eq!(
        nav.echo_message().map(|(text, _)| text),
        Some("Query hides guide.org")
    );
    back(&mut nav).unwrap();
    assert_eq!(state(&mut nav).3, project.join("notes.org"));
}

#[test]
fn broken_row_preview_and_ret_report_failure_without_opening_or_waiting() {
    let (_fixture, project, _dotfiles) = project();
    let mut nav = directory_navigation(&project, SIZE);
    for name in ["broken", "loop-a"] {
        select(&mut nav, &project.join(name));
        let before = state(&mut nav);
        let entries = entries(&mut nav);
        entries.preview.clear();
        assert!(matches!(
            entries.named_command(Command::MenuAccept),
            Action::Handled
        ));
        settle(entries);
        let error = entries
            .preview
            .error()
            .expect("a fresh preview failure")
            .to_owned();
        assert!(!error.is_empty());
        assert_eq!(
            entries
                .minibuffer_notice()
                .expect("echo the preview failure")
                .text,
            error
        );
        assert!(entries.take_accept(SIZE.width, SIZE.height).is_none());
        assert!(!entries.accepting && !entries.pending_accept);
        assert!(!entries.preview.waiting());
        assert!(entries.preview.frame_layout().is_none());
        assert_eq!(state(&mut nav), before);
    }
}

#[test]
fn non_link_follow_is_refused_before_opening() {
    let (_fixture, project, _) = project();
    let mut nav = directory_navigation(&project, SIZE);
    select(&mut nav, &project.join("README.md"));
    let entries = entries(&mut nav);
    assert!(matches!(
        entries.named_command(Command::EntryFollowLink),
        Action::Handled
    ));
    assert_eq!(
        entries.minibuffer_notice().map(|notice| notice.text),
        Some("Selected row is not a symbolic link")
    );
}

#[test]
fn hidden_follow_target_leaves_the_full_body_for_the_listing() {
    let (_fixture, project, _dotfiles) = project();
    for width in [100, 54] {
        let size = ScreenSize { width, height: 20 };
        let mut nav = directory_navigation(&project, size);
        search(&mut nav, "notes", 2);
        select(&mut nav, &project.join("notes.org"));
        let opening = Opening::follow_link(
            &mut nav,
            Follow {
                link: project.join("notes.org"),
                from_end: 0,
            },
            size,
        );
        install(&mut nav, opening);
        let layout = nav.app.frame_layout();
        let entries = entries(&mut nav);
        assert!(entries.preview_target().is_none());
        assert_eq!(entries.allocations(layout).entries, layout.rects.body);
        assert_eq!(entries.allocations(layout).preview.width, 0);
    }
}

fn follow_segment(nav: &mut Navigation, link: PathBuf, from_end: usize) -> Opening {
    Opening::reroot_selecting(
        nav,
        &DIRECTORY_MODE,
        RootRequest::Follow(Follow { link, from_end }),
        None,
        None,
        SIZE,
    )
    .unwrap()
}

#[test]
fn clicked_prefixes_resolve_raw_components_and_keep_history() {
    let (_fixture, project, dotfiles) = project();
    fs::create_dir_all(dotfiles.join("docs/sub")).unwrap();
    symlink("../dotfiles/docs", project.join("portal")).unwrap();
    // The parent after a symlink is its physical parent, not project/.
    symlink("portal/../docs/sub", project.join("physical")).unwrap();
    symlink(dotfiles.join("docs/guide.org"), project.join("absolute")).unwrap();
    let raw = OsStr::from_bytes(b"raw-\n");
    fs::create_dir(project.join(raw)).unwrap();
    symlink(Path::new(raw).join("missing"), project.join("raw-link")).unwrap();
    symlink("./../dotfiles/docs", project.join("dots")).unwrap();
    symlink(
        Path::new(OsStr::from_bytes(b"../dotfiles/\xffmissing/guide.org")),
        project.join("raw-target"),
    )
    .unwrap();
    for (name, from_end, expected) in [
        ("docs", 2, project.parent().unwrap().to_owned()),
        ("docs", 1, dotfiles.clone()),
        ("physical", 1, dotfiles.join("docs")),
        ("broken", 1, dotfiles.clone()),
        (
            "absolute",
            dotfiles.components().count() + 1,
            PathBuf::from("/"),
        ),
        ("raw-link", 1, project.join(raw)),
        ("raw-target", 2, dotfiles.clone()),
        ("dots", 3, project.clone()),
    ] {
        let mut nav = directory_navigation(&project, SIZE);
        search(&mut nav, "notes", 2);
        let opening = follow_segment(&mut nav, project.join(name), from_end);
        install(&mut nav, Some(opening));
        assert_eq!(
            entries(&mut nav).root().to_owned(),
            expected.canonicalize().unwrap(),
            "{name}"
        );
        assert_eq!(
            (
                entries(&mut nav).query.clone(),
                entries(&mut nav).input_cursor
            ),
            ("notes".to_owned(), 2)
        );
        back(&mut nav).unwrap();
        assert_eq!(entries(&mut nav).root().to_owned(), project);
        forward(&mut nav).unwrap();
        assert_eq!(
            entries(&mut nav).root().to_owned(),
            expected.canonicalize().unwrap()
        );
    }
    symlink("README.md", project.join("file-link")).unwrap();
    symlink("file-link/x", project.join("file-prefix")).unwrap();
    let mut nav = directory_navigation(&project, SIZE);
    let before = state(&mut nav);
    let opening = follow_segment(&mut nav, project.join("file-prefix"), 1);
    install(&mut nav, Some(opening));
    assert_eq!(state(&mut nav), before);
    assert_eq!(
        nav.echo_message().unwrap().0,
        "Link segment is not a directory"
    );
}

#[test]
fn clicked_prefix_refuses_a_retarget_with_too_few_components() {
    let (_fixture, project, _) = project();
    let mut nav = directory_navigation(&project, SIZE);
    fs::remove_file(project.join("docs")).unwrap();
    symlink("README.md", project.join("docs")).unwrap();
    let before = state(&mut nav);
    let opening = follow_segment(&mut nav, project.join("docs"), 2);
    install(&mut nav, Some(opening));
    assert_eq!(state(&mut nav), before);
    assert!(nav.echo_message().unwrap().0.contains("fewer components"));
}

#[test]
fn pending_clicked_prefix_replays_the_component_after_back() {
    let (_fixture, project, dotfiles) = project();
    let mut nav = directory_navigation(&project, SIZE);
    let mut pending = Some(follow_segment(&mut nav, project.join("docs"), 1));
    assert!(Opening::toggle_root(&mut nav, pending.as_ref(), SIZE).is_err());
    Opening::travel(&mut nav, &mut pending, HistoryDirection::Back, SIZE).unwrap();
    assert!(pending.is_none());
    forward(&mut nav).unwrap();
    assert_eq!(state(&mut nav).0, dotfiles.canonicalize().unwrap());
}
