use super::*;
use crate::glyph_width::visible_width;

fn source<'a>(path: &'a Path, resource: &'a Arc<ResourceData>, target: &'a str) -> Target<'a> {
    static EMPTY: std::sync::OnceLock<Arc<pere_core::mode::Catalog>> = std::sync::OnceLock::new();
    source_in(
        path,
        resource,
        target,
        EMPTY.get_or_init(crate::test_fixtures::catalog),
    )
}
fn source_in<'a>(
    path: &'a Path,
    resource: &'a Arc<ResourceData>,
    target: &'a str,
    catalog: &'a Arc<pere_core::mode::Catalog>,
) -> Target<'a> {
    Target {
        window: WindowRef::PRIMARY,
        source: Source {
            target,
            path,
            resource,
            document: None,
            offset: None,
        },
        catalog,
    }
}
fn settle(controller: &mut Controller, target: Target<'_>) {
    controller.poll(Some(target));
    controller.wait_ready();
    controller.poll(Some(target));
}

#[test]
fn title_arrives_without_removing_target_and_refreshes_only_on_reentry() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[
        ("origin.org", b"* Origin\n"),
        ("target.org", b"#+title: First title\n* Target\n"),
    ]);
    let path = fixture.path().join("origin.org");
    let resource = ResourceData::from_file(b"* Origin\n".to_vec(), None, &path);
    let target = source(&path, &resource, "file:target.org");
    let mut controller = Controller::default();
    controller.poll(Some(target));
    assert!(
        controller
            .echo(Some(target), 54)
            .unwrap()
            .plain
            .starts_with("file:target.org")
    );
    controller.wait_ready();
    controller.poll(Some(target));
    let echo = controller.echo(Some(target), 54).unwrap();
    assert_eq!(echo.plain, "file:target.org — First title");
    assert_eq!(pere_text::strip_ansi(echo.styled.unwrap()), echo.plain);
    std::fs::write(
        fixture.path().join("target.org"),
        "#+title: New title after rewrite\n",
    )
    .unwrap();
    assert!(!controller.poll(Some(target)));
    assert_eq!(
        controller.echo(Some(target), 54).unwrap().plain,
        "file:target.org — First title"
    );
    assert!(controller.job.is_none(), "a held hover does not revalidate");
    controller.poll(None);
    settle(&mut controller, target);
    assert_eq!(
        controller.echo(Some(target), 100).unwrap().plain,
        "file:target.org — New title after rewrite"
    );
    assert_eq!(controller.cache.lock().unwrap().len(), 1);
}

#[test]
fn failures_and_absent_titles_stay_target_only_and_old_results_are_rejected() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[
        ("origin.org", b"* Origin\n"),
        ("untitled.org", b"* Target\n"),
        ("target.org", b"#+title: Title\n"),
        ("not-org.rs", b"// #+title: Not an Org title\n"),
    ]);
    let path = fixture.path().join("origin.org");
    let resource = ResourceData::from_file(b"* Origin\n".to_vec(), None, &path);
    let mut controller = Controller::default();
    for label in [
        "file:missing.org",
        "file:untitled.org",
        "file:.",
        "file:not-org.rs",
        "https://example.com",
    ] {
        let target = source(&path, &resource, label);
        settle(&mut controller, target);
        assert_eq!(controller.echo(Some(target), 54).unwrap().plain, label);
        assert!(controller.title.is_none());
    }
    let target = source(&path, &resource, "file:target.org");
    controller.poll(Some(target));
    controller.job = Some(WorkerJob::spawn("Queued hover fixture", |_| {
        Ok(Some(Arc::<str>::from("old title")))
    }));
    controller.wait_ready();
    controller.poll(None);
    assert!(controller.echo(Some(target), 54).is_none());
    assert!(controller.title.is_none());
}

#[test]
fn title_cache_is_bounded_and_theme_changes_only_restyle_cached_text() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[("origin.org", b"* Origin\n")]);
    let path = fixture.path().join("origin.org");
    let resource = ResourceData::from_file(b"* Origin\n".to_vec(), None, &path);
    let mut controller = Controller::default();
    for index in 0..33 {
        let name = format!("target-{index}.org");
        std::fs::write(fixture.path().join(&name), "#+title: Cache entry\n").unwrap();
        let label = format!("file:{name}");
        settle(&mut controller, source(&path, &resource, &label));
    }
    assert_eq!(controller.cache.lock().unwrap().len(), 32);
    assert!(
        controller
            .cache
            .lock()
            .unwrap()
            .iter()
            .all(|entry| !entry.path.ends_with("target-0.org"))
    );
    let target = source(&path, &resource, "file:target-32.org");
    controller.echo(Some(target), 100);
    let generation = controller.style_key.unwrap().1;
    use crate::faces;
    faces::activate(&[&faces::Theme {
        name: "hover-title-test".to_owned(),
        faces: vec![(
            faces::LINK_TARGET_TITLE,
            faces::FaceAttributes {
                fg: Some(Some([1, 2, 3])),
                ..Default::default()
            },
        )],
        ..Default::default()
    }]);
    let echo = controller.echo(Some(target), 100).unwrap();
    let mut canvas = super::super::canvas::Canvas::new(100, 1);
    canvas
        .region(super::super::canvas::Rect {
            x: 0,
            y: 0,
            width: 100,
            height: 1,
        })
        .text(0, 0, echo.styled.unwrap(), 100);
    let text = canvas.row_text(0);
    let column = visible_width(&text[..text.find("Cache entry").unwrap()]);
    let expected = canvas.palette.rgb([1, 2, 3]);
    assert_eq!(canvas.surface().cells()[column].fg, expected);
    assert_ne!(controller.style_key.unwrap().1, generation);
    assert!(controller.job.is_none());
    assert_eq!(controller.cache.lock().unwrap().len(), 32);
}

#[test]
fn metadata_prefix_and_title_retention_are_bounded() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[("origin.org", b"* Origin\n")]);
    let path = fixture.path().join("origin.org");
    let resource = ResourceData::from_file(b"* Origin\n".to_vec(), None, &path);
    let mut controller = Controller::default();
    for (name, contents, has_title) in [
        (
            "large.org",
            "#+title: Near start\n".to_owned() + &"body\n".repeat(20000),
            true,
        ),
        ("late.org", "\n".repeat(256) + "#+title: Too late\n", false),
        (
            "late-byte.org",
            "x".repeat(65536) + "\n#+title: Too late\n",
            false,
        ),
        (
            "long.org",
            "#+title: ".to_owned() + &"界".repeat(1000) + "\n",
            true,
        ),
        (
            "unsafe.org",
            "#+title: Safe\x1b[2J label\n".to_owned(),
            true,
        ),
    ] {
        std::fs::write(fixture.path().join(name), contents).unwrap();
        let label = format!("file:{name}");
        settle(&mut controller, source(&path, &resource, &label));
        assert_eq!(controller.title.is_some(), has_title, "{name}");
        if let Some(title) = &controller.title {
            assert!(title.len() <= 2048);
            assert!(!title.contains('\x1b'));
        }
    }
}

#[cfg(unix)]
#[test]
fn unreadable_file_is_silently_target_only() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = crate::test_fixtures::FixtureDir::new(&[("target.org", b"#+title: Private\n")]);
    let path = fixture.path().join("origin.org");
    let resource = ResourceData::from_file(b"* Origin\n".to_vec(), None, &path);
    let private = fixture.path().join("target.org");
    std::fs::set_permissions(&private, std::fs::Permissions::from_mode(0o0)).unwrap();
    let target = source(&path, &resource, "file:target.org");
    let mut controller = Controller::default();
    settle(&mut controller, target);
    std::fs::set_permissions(&private, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert!(controller.title.is_none());
    assert_eq!(
        controller.echo(Some(target), 54).unwrap().plain,
        "file:target.org"
    );
}

#[test]
fn warm_hover_and_echo_are_allocation_free_and_narrow_labels_keep_both_parts() {
    let fixture =
        crate::test_fixtures::FixtureDir::new(&[("target.org", b"#+title: A target title\n")]);
    let path = fixture.path().join("origin.org");
    let resource = ResourceData::from_file(b"* Origin\n".to_vec(), None, &path);
    let target = source(&path, &resource, "file:target.org");
    let mut controller = Controller::default();
    settle(&mut controller, target);
    controller.echo(Some(target), 54);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..32 {
            assert!(!controller.poll(Some(target)));
            assert!(controller.echo(Some(target), 54).unwrap().styled.is_some());
        }
    });
    assert_eq!(allocations, 0);
    let text = pere_text::strip_ansi(controller.echo(Some(target), 16).unwrap().styled.unwrap());
    assert!(text.contains(" — "));
    assert!(visible_width(&text) <= 16);
}

#[test]
fn titles_come_from_the_mode_the_session_catalog_selects() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[
        ("origin.org", b"* Origin\n"),
        ("doc.derived", b"#+title: Registered title\n* Target\n"),
    ]);
    let path = fixture.path().join("origin.org");
    let resource = ResourceData::from_file(b"* Origin\n".to_vec(), None, &path);
    let (registered, _) = crate::tui::keymap::registry::registered_catalog(
        crate::tui::keymap::registry::DerivedMode::of(&crate::document::mode::ORG_MODE),
    );
    let builtin = crate::test_fixtures::catalog();
    for (catalog, expected) in [
        (&registered, "file:doc.derived — Registered title"),
        (&builtin, "file:doc.derived"),
    ] {
        let target = source_in(&path, &resource, "file:doc.derived", catalog);
        let mut controller = Controller::default();
        settle(&mut controller, target);
        assert_eq!(controller.echo(Some(target), 100).unwrap().plain, expected);
    }
}

#[test]
fn id_link_titles_resolve_through_the_session_catalog() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[
        ("origin.org", b"* Origin\n"),
        (
            "note.derived",
            b"#+title: Found by ID\n:PROPERTIES:\n:ID: registered-id\n:END:\n* Note\n",
        ),
    ]);
    let path = fixture.path().join("origin.org");
    let resource = ResourceData::from_file(b"* Origin\n".to_vec(), None, &path);
    let (registered, _) = crate::tui::keymap::registry::registered_catalog(
        crate::tui::keymap::registry::DerivedMode::of(&crate::document::mode::ORG_MODE),
    );
    let builtin = crate::test_fixtures::catalog();
    // The shared link preparation's ID lookup and the title both use it.
    for (catalog, expected) in [
        (&registered, "id:registered-id — Found by ID"),
        (&builtin, "id:registered-id"),
    ] {
        let target = source_in(&path, &resource, "id:registered-id", catalog);
        let mut controller = Controller::default();
        settle(&mut controller, target);
        assert_eq!(controller.echo(Some(target), 100).unwrap().plain, expected);
    }
}
