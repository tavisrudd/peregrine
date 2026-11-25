use super::*;
use crate::glyph_width::visible_width;
use std::time::Duration;
#[test]
fn choices_are_only_zoxide_paths_and_preserve_raw_lookup_spelling() {
    let snapshot = Snapshot::from_output(
        Path::new("/origin"),
        b"/a directory\n/a/link/../x\n/a directory\n",
        &WorkerPermit::for_test(),
    )
    .unwrap();
    let all = snapshot
        .prepare(
            "",
            30,
            None,
            Some(&crate::test_fixtures::CATALOG),
            &WorkerPermit::for_test(),
        )
        .unwrap();
    assert_eq!(all.matched, 2);
    assert!(all.rows.iter().any(|row| {
        row.target
            .as_ref()
            .is_some_and(|(path, _)| path.as_os_str() == Path::new("/a/link/../x").as_os_str())
    }));
    let projection = snapshot
        .prepare(
            "directory",
            30,
            None,
            Some(&crate::test_fixtures::CATALOG),
            &WorkerPermit::for_test(),
        )
        .unwrap();
    assert_eq!(projection.rows.len(), 1);
    assert_eq!(
        projection.rows[0].target,
        Some((PathBuf::from("/a directory"), true))
    );
    assert_eq!(projection.keyboard_start_row, 0);
}
#[test]
fn malformed_and_empty_choices_are_explicit_errors() {
    let permit = WorkerPermit::for_test();
    for bytes in [b"".as_slice(), b"relative\n", b"/bad\0name\n"] {
        assert!(Snapshot::from_output(Path::new("/origin"), bytes, &permit).is_err());
    }
}

#[test]
fn choice_limit_keeps_the_ranked_prefix() {
    let permit = WorkerPermit::for_test();
    let mut output = String::new();
    for index in 0..CHOICE_LIMIT {
        output.push_str(&format!("/choice-{index:04}\n"));
    }
    let exact = Snapshot::from_output(Path::new("/origin"), output.as_bytes(), &permit).unwrap();
    assert_eq!(exact.source_notice(), None);
    assert_eq!(
        exact
            .prepare(
                "",
                CHOICE_LIMIT + 10,
                None,
                Some(&crate::test_fixtures::CATALOG),
                &permit
            )
            .unwrap()
            .matched,
        CHOICE_LIMIT
    );
    output.push_str("/choice-4096\ninvalid tail\n");
    let limited = Snapshot::from_output(Path::new("/origin"), output.as_bytes(), &permit).unwrap();
    assert_eq!(
        limited.source_notice(),
        Some("Limited to best 4,096 choices")
    );
    let all = limited
        .prepare(
            "",
            CHOICE_LIMIT + 10,
            None,
            Some(&crate::test_fixtures::CATALOG),
            &permit,
        )
        .unwrap();
    assert_eq!(all.matched, CHOICE_LIMIT);
    assert_eq!(
        limited
            .prepare(
                "choice-4095",
                10,
                None,
                Some(&crate::test_fixtures::CATALOG),
                &permit
            )
            .unwrap()
            .matched,
        1
    );
    assert_eq!(
        limited
            .prepare(
                "choice-4096",
                10,
                None,
                Some(&crate::test_fixtures::CATALOG),
                &permit
            )
            .unwrap()
            .matched,
        0
    );
}
#[test]
fn invalid_query_retains_no_false_matches() {
    let snapshot = Snapshot::from_output(
        Path::new("/origin"),
        b"/one\n/two\n",
        &WorkerPermit::for_test(),
    )
    .unwrap();
    assert!(
        snapshot
            .prepare(
                "one /[/",
                30,
                None,
                Some(&crate::test_fixtures::CATALOG),
                &WorkerPermit::for_test()
            )
            .is_err()
    );
}
#[test]
fn compact_rows_match_hidden_full_paths_and_retain_exact_targets() {
    let permit = WorkerPermit::for_test();
    let path = "/long-parent/界/target-directory";
    let snapshot = Snapshot::from_output(
        Path::new("/origin"),
        format!("{path}\n").as_bytes(),
        &permit,
    )
    .unwrap();
    for query in ["long-parent", "target"] {
        let projection = snapshot.project(query, 8, 26, None, &permit).unwrap();
        let row = &projection.rows[0];
        let text = pere_text::strip_ansi(&row.text);
        assert!(text.starts_with(" …"));
        assert!(text.ends_with("target-directory/"));
        assert!(visible_width(&text) <= 26);
        assert_eq!(
            row.target.as_ref().unwrap().0.as_os_str(),
            Path::new(path).as_os_str()
        );
        for &(start, end) in &row.highlights {
            assert!(start < end && end <= text.chars().count());
        }
    }
}

#[test]
fn menu_applicability_borrows_registered_and_fallback_identity() {
    let path = PathBuf::from("/zoxide-origin-with-a-long-界-name.org");
    let mut nav = Navigation::new(
        super::super::App::new("* Host\n", &path, 100, 30),
        None,
        false,
        path.clone(),
    );
    let mut menu = menu(Snapshot::empty(path.clone()), &SOURCE);
    menu.origin = nav.key();
    menu.owner = nav.selected_window_ref();
    menu.capture_origin(&nav);
    assert!(menu.admission_applicable(&nav));
    let original = nav.displayed_identity.take().unwrap();
    nav.displayed_identity = Some(super::super::buffer_store::ProviderIdentity::provisional(
        nav.key().into(),
    ));
    assert!(
        !menu.admission_applicable(&nav),
        "a replacement runtime cannot inherit admission"
    );
    nav.displayed_identity = Some(original);
    for fallback in [false, true] {
        if fallback {
            let id = nav
                .displayed_identity
                .as_ref()
                .unwrap()
                .runtime()
                .unwrap()
                .buffer;
            nav.store.kill(id).unwrap();
            assert!(
                nav.entry_origin_key(
                    ScreenSize {
                        width: 100,
                        height: 30
                    },
                    nav.major_mode()
                )
                .is_none()
            );
        }
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                assert!(menu.applicable(&nav));
            }
        });
        assert_eq!(allocations, 0);
        nav.current_revision = Some("changed".into());
        if fallback {
            assert!(!menu.applicable(&nav));
        } else {
            assert!(menu.applicable(&nav), "registry remains authoritative");
        }
        nav.current_revision = None;
    }
    menu.owner.frame = super::super::window::FrameId(menu.owner.frame.0 + 1);
    assert!(!menu.applicable(&nav));
    menu.owner = nav.selected_window_ref();
    menu.origin.0.push("different");
    assert!(!menu.applicable(&nav));
}

#[test]
fn hosted_input_passes_unsupported_commands_and_completes_once() {
    use super::super::keymap::{CommandContext, Keymap, Mode, Resolution};
    let mut menu = menu(Snapshot::empty(PathBuf::from("/zoxide-idle")), &SOURCE);
    let mut keymap = Keymap::document_defaults(crate::test_fixtures::catalog());
    keymap.set_modes(
        &crate::document::mode::ORG_MODE,
        &[Mode::Minibuffer, Mode::Zoxide],
    );
    let mut context = CommandContext::for_mode(&crate::document::mode::ORG_MODE);
    context.window_input = false;
    context.hosted_entries = Some(menu.capabilities());
    context.minor.overlay = Some(Mode::Zoxide);
    context.minor.overlay_hosts = true;
    assert!(Command::EntryParent.available(&context));
    assert!(Command::EntryRefresh.available(&context));
    assert!(Command::ZoxideProjects.available(&context));
    context.pick_invocation = true;
    assert!(Command::ZoxideProjects.available(&context));
    context.pick_invocation = false;
    assert!(!Command::SplitWindowRight.available(&context));
    for command in [Command::EntrySelectRow, Command::EntrySelectOrAcceptRow] {
        assert!(menu.capabilities().supports_hosted(command));
        assert!(!command.available(&context));
    }
    assert_eq!(
        keymap.feed(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL)),
        Resolution::Command(Command::EntryParent)
    );
    let mut palette =
        super::super::command_palette::CommandPalette::for_context(&keymap, &context, &[]);
    for query in ["zoxide-select-row", "directory-search-select-or-accept-row"] {
        palette.set_query(query);
        palette.refresh();
        assert!(palette.selected_command().is_none(), "{query}");
    }
    palette.set_query("directory-parent");
    palette.refresh();
    assert_eq!(palette.selected_command(), Some(Command::EntryParent));
    palette.set_query("directory-refresh");
    palette.refresh();
    assert_eq!(palette.selected_command(), Some(Command::EntryRefresh));
    let help = super::super::help::help_source_for(
        &keymap,
        &crate::document::mode::ORG_MODE,
        context.hosted_entries,
        context.hosted_mode(),
        false,
    );
    assert!(
        help.text
            .lines()
            .any(|line| line.contains("core/directory-parent") && line.contains("C-l"))
    );
    assert!(help.text.contains("core/directory-refresh"));
    assert!(help.text.contains("core/zoxide-select-row"));
    assert!(!help.text.contains("core/split-window-right"));
    context.pick_invocation = true;
    assert!(!Command::SearchHeadings.available(&context));
    let picker_help = super::super::help::help_source_for(
        &keymap,
        &crate::document::mode::ORG_MODE,
        context.hosted_entries,
        context.hosted_mode(),
        true,
    );
    assert!(!picker_help.text.contains("core/consult-outline"));
    menu.validation_error = Some("retained".to_owned());
    assert!(matches!(
        menu.command(Command::Help, Some(null_key())),
        entry_view::Action::Pass
    ));
    assert_eq!(menu.validation_error.as_deref(), Some("retained"));
    assert!(matches!(
        menu.command(
            Command::InputSelfInsert,
            Some(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE))
        ),
        entry_view::Action::Handled
    ));
    assert!(menu.validation_error.is_none());
    assert!(matches!(
        menu.command(Command::InputDeleteBackward, None),
        entry_view::Action::Handled
    ));
    assert!(menu.take_completion().is_none());
    assert!(matches!(
        menu.command(Command::EntryParent, Some(null_key())),
        entry_view::Action::Handled
    ));
    assert!(menu.take_completion().is_none());
    assert!(matches!(
        menu.command(Command::MenuCancel, Some(null_key())),
        entry_view::Action::Handled
    ));
    assert!(matches!(
        menu.take_completion(),
        Some((Action::Cancel, None, false))
    ));
    assert!(menu.take_completion().is_none());
}

#[test]
fn settled_menu_retires_unowned_collection_work() {
    let mut menu = menu(Snapshot::empty(PathBuf::from("/zoxide-idle")), &SOURCE);
    let layout = menu.layout(ScreenSize {
        width: 100,
        height: 30,
    });
    menu.entries.fit(layout);
    wait_for(&mut menu, |menu| !menu.pending_work());
    let before = menu.entries.admissions_for_test();
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            assert!(!menu.pending_work());
            assert!(!menu.poll());
        }
    });
    assert_eq!(allocations, 0);
    assert_eq!(menu.entries.admissions_for_test(), before);
}

#[test]
fn menu_construction_does_not_probe_label_filesystem() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let count = Arc::new(AtomicUsize::new(0));
    let observed = count.clone();
    crate::paths::with_display_path_filesystem_probe(
        Arc::new(move || {
            observed.fetch_add(1, Ordering::Relaxed);
        }),
        || {
            let _menu = Menu::new(
                crate::test_fixtures::CATALOG.launcher(),
                PathBuf::from("/unopened-界-root"),
                ("origin.org".into(), None),
                WindowRef {
                    frame: super::super::window::FrameId(0),
                    window: super::super::window::WindowId::FIRST,
                },
                None,
                ScreenSize {
                    width: 100,
                    height: 30,
                },
                String::new(),
            );
            assert_eq!(count.load(Ordering::Relaxed), 0);
        },
    );
}

fn menu(snapshot: Snapshot, source: &'static dyn EntrySource) -> Menu {
    let mut entries = EntryWindow::from_snapshot(
        source,
        crate::test_fixtures::CATALOG.launcher(),
        OwnedSnapshot::new(Arc::new(snapshot)),
        EntryPolicy::default(),
        None,
    );
    entries.show_root_preview();
    entries.set_registry(Arc::new(super::super::keymap::registry::Registry::default()));
    Menu {
        previous: None,
        cancel_pick: false,
        origin: ("/origin".into(), None),
        owner: WindowRef {
            frame: super::super::window::FrameId(0),
            window: super::super::window::WindowId::FIRST,
        },
        origin_witness: None,
        entries,
        validation: None,
        ready: None,
        choice: Choice::Continue,
        listing_requested: false,
        validation_error: None,
    }
}
fn wait_for(menu: &mut Menu, predicate: impl Fn(&Menu) -> bool) {
    while !predicate(menu) {
        let mut waited = menu.entries.wait_ready();
        if let Some(job) = menu.validation.as_mut() {
            job.wait_ready();
            waited = true;
        }
        menu.poll();
        assert!(waited || predicate(menu), "no pending menu facts to await");
    }
}
#[test]
fn preparation_allocations_have_a_linear_ceiling() {
    // Theme initialization is process-wide, not projection work.
    let _ = crate::faces::current();
    for count in [16, 256] {
        let output: String = (0..count)
            .map(|index| format!("/zoxide-choice-{index}\n"))
            .collect();
        let permit = WorkerPermit::for_test();
        let snapshot =
            Snapshot::from_output(Path::new("/origin"), output.as_bytes(), &permit).unwrap();
        // Exclude one-time matcher initialization from projection allocations.
        snapshot
            .prepare(
                "choice",
                count,
                None,
                Some(&crate::test_fixtures::CATALOG),
                &permit,
            )
            .unwrap();
        let (projection, allocations) = crate::alloc_count::count_allocations(|| {
            snapshot
                .prepare(
                    "choice",
                    count,
                    None,
                    Some(&crate::test_fixtures::CATALOG),
                    &permit,
                )
                .unwrap()
        });
        assert_eq!(projection.matched, count);
        // Each worker row owns its label, styled path, path and match ranges.
        // Fixed query parsing and geometrically growing row storage have a
        // separate cap.
        assert!(
            allocations <= (count as u64) * 16 + 128,
            "{count}: {allocations}"
        );
    }
}
#[test]
fn narrowing_restores_queries_focus_and_rejects_stale_double_enter() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[
        ("src/b/one/first/file.org", b"* First"),
        ("src/b/one/second/file.org", b"* Second"),
        ("src/b/two/file.org", b"* Two"),
        ("src/a/file.org", b"* Other"),
    ]);
    let root = fixture.path();
    let snapshot = snapshot_for(
        root,
        &["src/b/one/first", "src/a", "src/b/two", "src/b/one/second"],
    );
    let mut menu = menu(snapshot, &SOURCE);
    let layout = menu.layout(ScreenSize {
        width: 100,
        height: 30,
    });
    menu.entries.fit(layout);
    wait_for(&mut menu, |menu| {
        menu.entries.selected_target().is_some() && menu.entries.acceptance_ready()
    });
    assert_eq!(menu.entries.selected_target().unwrap().0, root.join("src"));
    menu.paste("b/");
    wait_for(&mut menu, |menu| menu.entries.acceptance_ready());
    menu.command(Command::SelectionStart, Some(null_key()));
    assert_eq!(
        menu.entries.selected_target().unwrap().0,
        root.join("src/b")
    );
    menu.command(Command::MenuAccept, Some(null_key()));
    assert_eq!(menu.minibuffer_prompt().unwrap().query, "");
    assert!(menu.take_action().is_none());
    // Editing and then Enter narrows again; it must not choose the old root.
    menu.paste("one");
    wait_for(&mut menu, |menu| menu.entries.acceptance_ready());
    menu.command(Command::SelectionStart, Some(null_key()));
    menu.command(Command::MenuNext, Some(null_key()));
    menu.command(Command::MenuAccept, Some(null_key()));
    wait_for(&mut menu, |menu| menu.entries.acceptance_ready());
    assert_eq!(
        menu.entries.selected_target().unwrap().0,
        root.join("src/b/one")
    );
    assert!(menu.validation.is_none());
    menu.command(Command::EntryParent, Some(null_key()));
    wait_for(&mut menu, |menu| menu.entries.acceptance_ready());
    assert_eq!(menu.minibuffer_prompt().unwrap().query, "one");
    // The shared scope restore brings back the cursor and the focus too.
    assert_eq!(menu.minibuffer_prompt().unwrap().cursor_byte, 3);
    assert_eq!(
        menu.entries.selected_target().unwrap().0,
        root.join("src/b/one")
    );
    menu.command(Command::EntryParent, Some(null_key()));
    wait_for(&mut menu, |menu| menu.entries.acceptance_ready());
    assert_eq!(menu.minibuffer_prompt().unwrap().query, "b/");
    assert_eq!(
        menu.entries.selected_target().unwrap().0,
        root.join("src/b")
    );
    // The second Enter can arrive before the first projection settles.
    menu.command(Command::MenuAccept, Some(null_key()));
    menu.command(Command::MenuAccept, Some(null_key()));
    wait_for(&mut menu, |menu| {
        matches!(menu.ready, Some(Action::Accept { .. }))
    });
    let Some(Action::Accept { root: accepted, .. }) = menu.take_action() else {
        unreachable!()
    };
    assert_eq!(accepted, root.join("src/b"));
}

#[test]
fn leaf_projects_accept_once_even_with_preview_children() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[
        ("src/ergodis-private/.git/config", b""),
        ("src/ergodis-private/child/file.org", b"* Child"),
        ("src/ergodis/.git/config", b""),
        ("src/ergodis-dev/.git/config", b""),
        ("src/ergodis-public/.git/config", b""),
    ]);
    let root = fixture.path();
    for width in [100, 54] {
        for projects_only in [false, true] {
            let snapshot = snapshot_for(
                root,
                &[
                    "src/ergodis-private",
                    "src/ergodis",
                    "src/ergodis-dev",
                    "src/ergodis-public",
                ],
            );
            let mut menu = menu(snapshot, &SOURCE);
            let layout = menu.layout(ScreenSize { width, height: 30 });
            menu.entries.fit(layout);
            wait_for(&mut menu, |menu| menu.entries.acceptance_ready());
            if projects_only {
                menu.command(Command::ZoxideProjects, Some(null_key()));
                wait_for(&mut menu, |menu| menu.entries.acceptance_ready());
            } else {
                assert_eq!(menu.entries.selected_target().unwrap().0, root.join("src"));
                menu.command(Command::MenuNext, Some(null_key()));
            }
            assert_eq!(
                menu.entries.selected_target().unwrap().0,
                root.join("src/ergodis-private")
            );
            menu.command(Command::MenuAccept, Some(null_key()));
            wait_for(&mut menu, |menu| {
                matches!(menu.ready, Some(Action::Accept { .. }))
            });
            let Some(Action::Accept { root: accepted, .. }) = menu.take_action() else {
                unreachable!()
            };
            assert_eq!(accepted, root.join("src/ergodis-private"));
        }
    }
}

/// C1320: with `Choice::Accept`, Enter finishes on a shared stem with no
/// narrowing and `M-RET` continues into the listing; `Choice::Continue` keeps
/// the picker's narrowing and listing steps.
#[test]
fn accepting_menu_finishes_on_enter_and_continues_on_meta_enter() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[
        ("src/b/one/file.org", b"* One"),
        ("src/b/two/file.org", b"* Two"),
    ]);
    let root = fixture.path();
    let stem = root.join("src/b");
    let outcome = |choice: Choice, command: Command| {
        let mut menu = menu(snapshot_for(root, &["src/b/one", "src/b/two"]), &SOURCE);
        menu.set_choice(choice);
        let layout = menu.layout(ScreenSize {
            width: 100,
            height: 30,
        });
        menu.entries.fit(layout);
        wait_for(&mut menu, |menu| menu.entries.acceptance_ready());
        assert_eq!(menu.entries.selected_target().unwrap().0, stem);
        menu.command(command, Some(null_key()));
        wait_for(&mut menu, |menu| menu.ready.is_some());
        (
            menu.take_action().unwrap(),
            menu.entries.selected_target().cloned(),
        )
    };
    let (action, _) = outcome(Choice::Accept, Command::MenuAccept);
    assert!(matches!(action, Action::Finish { root, .. } if root == stem));
    let (action, _) = outcome(Choice::Accept, Command::ZoxideOpenListing);
    assert!(matches!(action, Action::Accept { root, .. } if root == stem));
    let (action, _) = outcome(Choice::Continue, Command::ZoxideOpenListing);
    assert!(matches!(action, Action::Accept { root, .. } if root == stem));
    // The picker's menu narrows the shared stem first and accepts on the second Enter.
    let mut menu = menu(snapshot_for(root, &["src/b/one", "src/b/two"]), &SOURCE);
    let layout = menu.layout(ScreenSize {
        width: 100,
        height: 30,
    });
    menu.entries.fit(layout);
    wait_for(&mut menu, |menu| menu.entries.acceptance_ready());
    menu.command(Command::MenuAccept, Some(null_key()));
    assert!(menu.ready.is_none() && menu.validation.is_none());
}

#[test]
fn deferred_enter_accepts_a_new_leaf_after_narrowing_a_shared_stem() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[
        ("src/one/file.org", b"* One"),
        ("src/two/file.org", b"* Two"),
    ]);
    let root = fixture.path();
    let snapshot = snapshot_for(root, &["src/one", "src/two"]);
    let mut menu = menu(snapshot, &SOURCE);
    let layout = menu.layout(ScreenSize {
        width: 100,
        height: 30,
    });
    menu.entries.fit(layout);
    wait_for(&mut menu, |menu| menu.entries.acceptance_ready());
    menu.command(Command::MenuAccept, Some(null_key()));
    assert!(
        menu.validation.is_none(),
        "shared stem narrows on first Enter"
    );
    menu.paste("two");
    menu.command(Command::MenuAccept, Some(null_key()));
    wait_for(&mut menu, |menu| {
        matches!(menu.ready, Some(Action::Accept { .. }))
    });
    let Some(Action::Accept { root: accepted, .. }) = menu.take_action() else {
        unreachable!()
    };
    assert_eq!(accepted, root.join("src/two"));
}

/// Previews ordinary directories only after its gate opens.
struct GatedPreviewSource {
    open: std::sync::atomic::AtomicBool,
}
impl EntrySource for GatedPreviewSource {
    fn load(
        &self,
        root: &Path,
        policy: EntryPolicy,
        permit: &WorkerPermit,
    ) -> Result<Arc<dyn EntrySnapshot>, String> {
        SOURCE.load(root, policy, permit)
    }
    fn load_preview(
        &self,
        root: &Path,
        policy: EntryPolicy,
        rows: usize,
        permit: &WorkerPermit,
    ) -> Result<Arc<dyn EntrySnapshot>, String> {
        while !self.open.load(std::sync::atomic::Ordering::SeqCst) {
            permit.check()?;
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        SOURCE.load_preview(root, policy, rows, permit)
    }
    fn selection_metadata(&self) -> bool {
        true
    }
}
fn preview_text(menu: &mut Menu, layout: FrameLayout) -> (String, String) {
    let pair = menu.entries.allocations(layout);
    let mut canvas = Canvas::new(100, 30);
    canvas.begin_frame(layout.rects.total.width, layout.rects.total.height);
    menu.draw(&mut canvas, layout).unwrap();
    let text = |rect: super::super::canvas::Rect| {
        (rect.y..rect.y + rect.height)
            .map(|row| {
                canvas
                    .row_text(row)
                    .chars()
                    .skip(rect.x)
                    .take(rect.width)
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    (text(pair.entries), text(pair.preview))
}
#[test]
fn tree_publishes_before_its_asynchronous_preview_and_keeps_the_layout() {
    static GATED: GatedPreviewSource = GatedPreviewSource {
        open: std::sync::atomic::AtomicBool::new(false),
    };
    let fixture = crate::test_fixtures::FixtureDir::new(&[
        ("one/first-child.org", b"* First"),
        ("two/second-child.org", b"* Second"),
    ]);
    let root = fixture.path();
    for width in [100, 54] {
        let snapshot = snapshot_for(root, &["one", "two"]);
        let mut synchronous = menu(snapshot, &GATED);
        synchronous
            .entries
            .set_preview_readiness_for_test(super::super::preview::PreviewReadiness::Synchronous);
        let snapshot = snapshot_for(root, &["one", "two"]);
        let mut asynchronous = menu(snapshot, &GATED);
        asynchronous.entries.load_preview_asynchronously();
        let layout = asynchronous.layout(ScreenSize { width, height: 30 });
        for menu in [&mut synchronous, &mut asynchronous] {
            menu.entries.fit(layout);
            wait_for(menu, |menu| {
                menu.entries.selected_target().is_some() && menu.entries.acceptance_ready()
            });
            assert!(
                menu.wait_interval().is_some(),
                "the gated preview is still loading"
            );
        }
        // The explicit synchronous control keeps the preview inside both barriers.
        assert!(synchronous.interaction_pending());
        assert!(synchronous.interaction_task_pending());
        assert!(synchronous.entries.holding_preview_frame());
        // The zoxide option publishes the tree and settles the interaction.
        assert!(!asynchronous.interaction_pending());
        assert!(!asynchronous.interaction_task_pending());
        assert!(!asynchronous.entries.holding_preview_frame());
        assert_eq!(
            asynchronous.wait_interval().unwrap(),
            asynchronous.entries.poll_interval()
        );
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..64 {
                assert!(!asynchronous.interaction_pending());
                assert!(!asynchronous.interaction_task_pending());
                assert!(!asynchronous.entries.holding_preview_frame());
                asynchronous.wait_interval().unwrap();
                asynchronous.poll();
            }
        });
        assert_eq!(allocations, 0);
        let before = asynchronous.entries.allocations(layout);
        assert!(before.preview.width > 0 && before.preview.height > 0);
        let (rows, preview) = preview_text(&mut asynchronous, layout);
        assert!(rows.contains("one") && rows.contains("two"), "{rows}");
        // The pane keeps its ordinary border; nothing is drawn inside it.
        let border = |c: char| ('\u{2500}'..='\u{257f}').contains(&c);
        assert!(
            preview.chars().all(|c| c == ' ' || c == '\n' || border(c)),
            "an unready preview is plain empty space: {preview:?}"
        );
        let frame_of = |text: &str| -> String {
            text.chars()
                .map(|c| if border(c) || c == '\n' { c } else { ' ' })
                .collect()
        };
        let empty_frame = frame_of(&preview);
        GATED.open.store(true, std::sync::atomic::Ordering::SeqCst);
        for menu in [&mut synchronous, &mut asynchronous] {
            settle_preview(menu);
        }
        let after = asynchronous.entries.allocations(layout);
        assert_eq!(
            (before.entries, before.preview),
            (after.entries, after.preview)
        );
        // The shared ancestor is focused first; its preview lists both.
        assert_eq!(
            asynchronous
                .entries
                .selected_target()
                .unwrap()
                .0
                .as_os_str(),
            root.as_os_str()
        );
        let (_, preview) = preview_text(&mut asynchronous, layout);
        assert!(preview.contains("two"), "{preview}");
        assert_eq!(
            frame_of(&preview).lines().next(),
            empty_frame.lines().next(),
            "filling the pane does not move its border"
        );
        // Moving the selection keeps the complete previous preview until
        // its replacement is ready, without a frame hold or an interaction.
        GATED.open.store(false, std::sync::atomic::Ordering::SeqCst);
        asynchronous.command(Command::MenuNext, Some(null_key()));
        wait_for(&mut asynchronous, |menu| menu.entries.acceptance_ready());
        assert_eq!(
            asynchronous.entries.selected_target().unwrap().0,
            root.join("one")
        );
        assert!(asynchronous.wait_interval().is_some());
        assert!(!asynchronous.interaction_pending());
        assert!(!asynchronous.entries.holding_preview_frame());
        let (_, retained) = preview_text(&mut asynchronous, layout);
        assert_eq!(retained, preview);
        GATED.open.store(true, std::sync::atomic::Ordering::SeqCst);
        settle_preview(&mut asynchronous);
        let (_, preview) = preview_text(&mut asynchronous, layout);
        assert!(preview.contains("first-child"), "{preview}");
        GATED.open.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

/// The production configuration: `Menu::new` loads previews asynchronously.
/// A menu over the zoxide choices `choices` under `root`, fitted 100 wide,
/// with its rows and focus settled.
pub(in crate::tui) fn settled_menu(root: &Path, choices: &[&str]) -> Box<Menu> {
    let mut menu = menu(snapshot_for(root, choices), &SOURCE);
    let layout = menu.layout(ScreenSize {
        width: 100,
        height: 30,
    });
    menu.entries.fit(layout);
    wait_for(&mut menu, |menu| {
        menu.entries.selected_target().is_some() && menu.entries.acceptance_ready()
    });
    Box::new(menu)
}

/// `TAB` in the menu is `core/selection-dwim`, available over it as over
/// the `x d` listing.
#[test]
fn tab_selects_in_the_menu() {
    use super::super::keymap::{CommandContext, Keymap, Mode, Resolution};
    let menu = menu(Snapshot::empty(PathBuf::from("/zoxide-tab")), &SOURCE);
    let mut keymap = Keymap::document_defaults(crate::test_fixtures::catalog());
    keymap.set_modes(
        &crate::document::mode::ORG_MODE,
        &[Mode::Minibuffer, Mode::Zoxide],
    );
    assert_eq!(
        keymap.feed(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE)),
        Resolution::Command(Command::SelectionDwim)
    );
    let mut context = CommandContext::for_mode(&crate::document::mode::ORG_MODE);
    context.window_input = false;
    context.hosted_entries = Some(menu.capabilities());
    assert!(Command::SelectionDwim.available(&context));
}

fn asynchronous_menu(snapshot: Snapshot, source: &'static dyn EntrySource) -> Menu {
    let mut menu = menu(snapshot, source);
    menu.entries.load_preview_asynchronously();
    menu
}
/// The zoxide snapshot listing `choices`, relative to `root`, in order.
fn snapshot_for(root: &Path, choices: &[&str]) -> Snapshot {
    let output: String = choices
        .iter()
        .map(|choice| format!("{}/{choice}\n", root.display()))
        .collect();
    Snapshot::from_output(root, output.as_bytes(), &WorkerPermit::for_test()).unwrap()
}
fn zoxide_fixture(
    files: &[(&str, &[u8])],
    choices: &[&str],
) -> (crate::test_fixtures::FixtureDir, Snapshot) {
    let fixture = crate::test_fixtures::FixtureDir::new(files);
    let snapshot = snapshot_for(fixture.path(), choices);
    (fixture, snapshot)
}
struct GateGuard(&'static GatedPreviewSource);
impl Drop for GateGuard {
    fn drop(&mut self) {
        self.0.open.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}
struct FittedGatedFixture {
    _gate: GateGuard,
    menu: Menu,
    files: crate::test_fixtures::FixtureDir,
}
fn fitted_gated_fixture(
    files: &[(&str, &[u8])],
    choices: &[&str],
    gate: &'static GatedPreviewSource,
    width: usize,
) -> FittedGatedFixture {
    let guard = GateGuard(gate);
    let (files, snapshot) = zoxide_fixture(files, choices);
    let mut menu = asynchronous_menu(snapshot, gate);
    let layout = menu.layout(ScreenSize { width, height: 30 });
    menu.entries.fit(layout);
    FittedGatedFixture {
        _gate: guard,
        menu,
        files,
    }
}
fn settle_preview(menu: &mut Menu) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while menu.wait_interval().is_some() {
        menu.poll();
        assert!(std::time::Instant::now() < deadline, "preview did not load");
        std::thread::sleep(Duration::from_millis(1));
    }
}
const SHORT: Duration = Duration::from_millis(1);

#[test]
fn asynchronous_poll_interval_is_short_only_within_the_preview_grace() {
    static GATED: GatedPreviewSource = GatedPreviewSource {
        open: std::sync::atomic::AtomicBool::new(false),
    };
    let mut gated = fitted_gated_fixture(
        &[("one/first.org", b"* One"), ("two/second.org", b"* Two")],
        &["one", "two"],
        &GATED,
        100,
    );
    let (fixture, menu) = (&gated.files, &mut gated.menu);
    wait_for(menu, |menu| {
        menu.entries.selected_target().is_some() && menu.entries.acceptance_ready()
    });
    assert!(menu.wait_interval().is_some());
    let started = menu.entries.preview_load_started_for_test().unwrap();
    assert_eq!(menu.entries.asynchronous_poll_interval(started), SHORT);
    assert_eq!(
        menu.entries
            .asynchronous_poll_interval(started + super::super::preview::ASYNCHRONOUS_POLL_GRACE),
        entry_view::ENTRY_WORK_POLL,
        "a load outlasting its grace stops waking the loop every millisecond"
    );
    // Progressive discovery keeps the ordinary work interval.
    let discovery = menu.entries.hold_discovery_for_test(true);
    assert_eq!(
        menu.entries.asynchronous_poll_interval(started),
        entry_view::ENTRY_WORK_POLL
    );
    menu.entries.hold_discovery_for_test(false);
    drop(discovery);
    assert_eq!(menu.entries.asynchronous_poll_interval(started), SHORT);
    // Validation keeps the ordinary work interval.
    menu.command(Command::MenuNext, Some(null_key()));
    wait_for(menu, |menu| menu.entries.acceptance_ready());
    assert_eq!(
        menu.entries.selected_target().unwrap().0,
        fixture.path().join("one")
    );
    menu.command(Command::MenuAccept, Some(null_key()));
    assert!(menu.validation.is_some());
    assert_eq!(menu.wait_interval(), Some(entry_view::ENTRY_WORK_POLL));
    wait_for(menu, |menu| {
        matches!(menu.ready, Some(Action::Accept { .. }))
    });
    assert!(
        menu.wait_interval().is_some(),
        "acceptance does not wait for the preview"
    );
    GATED.open.store(true, std::sync::atomic::Ordering::SeqCst);
    settle_preview(menu);
    assert!(menu.entries.preview_load_started_for_test().is_none());
    assert_eq!(
        menu.entries.asynchronous_poll_interval(started),
        entry_view::ENTRY_WORK_POLL
    );
    assert!(menu.wait_interval().is_none());
}

#[test]
fn asynchronous_enter_validates_and_accepts_while_the_first_preview_loads() {
    static GATED: GatedPreviewSource = GatedPreviewSource {
        open: std::sync::atomic::AtomicBool::new(false),
    };
    let mut gated = fitted_gated_fixture(
        &[("one/first.org", b"* One"), ("two/second.org", b"* Two")],
        &["one", "two"],
        &GATED,
        54,
    );
    let (fixture, menu) = (&gated.files, &mut gated.menu);
    wait_for(menu, |menu| menu.entries.acceptance_ready());
    // A failed validation keeps the menu while the preview still loads.
    menu.command(Command::MenuNext, Some(null_key()));
    wait_for(menu, |menu| menu.entries.acceptance_ready());
    let one = fixture.path().join("one");
    assert_eq!(menu.entries.selected_target().unwrap().0, one);
    std::fs::rename(&one, fixture.path().join("moved")).unwrap();
    menu.command(Command::MenuAccept, Some(null_key()));
    assert!(menu.interaction_pending(), "validation is foreground work");
    wait_for(menu, |menu| menu.validation_error.is_some());
    assert!(menu.take_action().is_none());
    assert!(
        menu.wait_interval().is_some(),
        "the gated preview is still loading"
    );
    assert!(!menu.interaction_pending());
    // Enter before the query's rows exist is deferred, then accepted.
    menu.paste("two");
    menu.command(Command::MenuAccept, Some(null_key()));
    wait_for(menu, |menu| {
        matches!(menu.ready, Some(Action::Accept { .. }))
    });
    let Some(Action::Accept { root: accepted, .. }) = menu.take_action() else {
        unreachable!()
    };
    assert_eq!(accepted, fixture.path().join("two"));
    assert!(
        menu.wait_interval().is_some(),
        "the gated preview is still loading"
    );
    assert!(!menu.interaction_pending());
    GATED.open.store(true, std::sync::atomic::Ordering::SeqCst);
    settle_preview(menu);
    assert!(!menu.interaction_pending());
}

#[test]
fn asynchronous_projects_toggle_settles_without_the_preview() {
    static GATED: GatedPreviewSource = GatedPreviewSource {
        open: std::sync::atomic::AtomicBool::new(false),
    };
    let mut gated = fitted_gated_fixture(
        &[
            ("plain/file.org", b"* Plain"),
            ("project/.git/config", b""),
            ("project/file.org", b"* Project"),
        ],
        &["plain", "project"],
        &GATED,
        100,
    );
    let (fixture, menu) = (&gated.files, &mut gated.menu);
    wait_for(menu, |menu| menu.entries.acceptance_ready());
    menu.command(Command::ZoxideProjects, Some(null_key()));
    wait_for(menu, |menu| menu.entries.acceptance_ready());
    assert!(menu.entries.projects_only());
    assert_eq!(
        menu.entries.selected_target().unwrap().0,
        fixture.path().join("project")
    );
    assert!(menu.wait_interval().is_some());
    assert!(!menu.interaction_pending());
    assert!(!menu.interaction_task_pending());
    assert!(!menu.entries.holding_preview_frame());
    menu.command(Command::ZoxideProjects, Some(null_key()));
    wait_for(menu, |menu| menu.entries.acceptance_ready());
    assert!(!menu.entries.projects_only());
    GATED.open.store(true, std::sync::atomic::Ordering::SeqCst);
    settle_preview(menu);
}

#[test]
fn late_selected_preview_publication_keeps_its_cause_and_exact_target() {
    use crate::event_trace::{Context, context_guard, new_event_id};
    static GATED: GatedPreviewSource = GatedPreviewSource {
        open: std::sync::atomic::AtomicBool::new(false),
    };
    let (_fixture, snapshot) = zoxide_fixture(
        &[("one/first.org", b"* One"), ("two/second.org", b"* Two")],
        &["one", "two"],
    );
    let host_path = std::env::temp_dir().join("c739-zoxide-host.org");
    let nav = Navigation::new(
        super::super::App::new("* Host\n", &host_path, 100, 30),
        None,
        false,
        host_path,
    );
    let owner = nav
        .displayed_identity
        .as_ref()
        .unwrap()
        .runtime()
        .unwrap()
        .buffer;
    let jump = Context::root(new_event_id());
    let mut menu = {
        let _context = context_guard(jump);
        asynchronous_menu(snapshot, &GATED)
    };
    let layout = menu.layout(ScreenSize {
        width: 100,
        height: 30,
    });
    menu.entries.fit(layout);
    wait_for(&mut menu, |menu| {
        menu.entries.selected_target().is_some() && menu.entries.acceptance_ready()
    });
    let mut serial = 0;
    let mut flush = |menu: &mut Menu| {
        serial += 1;
        let mut canvas = Canvas::new(100, 30);
        canvas.begin_frame(100, 30);
        menu.draw(&mut canvas, layout).unwrap();
        menu.entries.stage_preview_paint(owner, layout);
        menu.entries
            .commit_preview_paint(Some(serial), std::time::Instant::now());
    };
    // Rows publish first; the preview record stays pending under M-z.
    flush(&mut menu);
    assert_eq!(menu.entries.pending_preview_publication(), Some(jump));
    GATED.open.store(true, std::sync::atomic::Ordering::SeqCst);
    settle_preview(&mut menu);
    flush(&mut menu);
    assert_eq!(
        menu.entries.pending_preview_publication(),
        None,
        "the late preview publishes under the completed M-z cause"
    );
    // A retained previous preview never publishes for a new selection.
    GATED.open.store(false, std::sync::atomic::Ordering::SeqCst);
    let step = Context::root(new_event_id());
    {
        let _context = context_guard(step);
        menu.command(Command::MenuNext, Some(null_key()));
    }
    wait_for(&mut menu, |menu| menu.entries.acceptance_ready());
    assert!(menu.wait_interval().is_some());
    flush(&mut menu);
    assert_eq!(menu.entries.pending_preview_publication(), Some(step));
    GATED.open.store(true, std::sync::atomic::Ordering::SeqCst);
    settle_preview(&mut menu);
    flush(&mut menu);
    assert_eq!(menu.entries.pending_preview_publication(), None);
}

#[test]
fn idle_menu_poll_allocates_nothing() {
    let mut menu = menu(Snapshot::empty("/origin".into()), &SOURCE);
    menu.poll();
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..128 {
            menu.poll();
        }
    });
    assert_eq!(allocations, 0);
}
struct FailedSource;
impl EntrySource for FailedSource {
    fn load(
        &self,
        _root: &Path,
        _policy: EntryPolicy,
        _permit: &WorkerPermit,
    ) -> Result<Arc<dyn EntrySnapshot>, String> {
        Err("Zoxide fixture query failed".to_owned())
    }
}
#[test]
fn shared_loader_failure_keeps_the_menu_and_reports_its_error() {
    static FAILED: FailedSource = FailedSource;
    let mut menu = menu(Snapshot::empty("/origin".into()), &FAILED);
    menu.entries.command(Command::EntryRefresh, null_key());
    wait_for(&mut menu, |menu| menu.error().is_some());
    assert_eq!(menu.error(), Some("Zoxide fixture query failed"));
    assert!(menu.take_action().is_none());
    assert!(menu.entries.selected_target().is_none());
}
#[cfg(unix)]
#[test]
fn acceptance_enforces_the_captured_symlink_policy() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[("real/file.org", b"* Real")]);
    let real = fixture.path().join("real");
    let link = fixture.path().join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let permit = WorkerPermit::for_test();
    let followed = validate_destination(link.clone(), false, &permit).unwrap();
    assert_eq!(followed.root, link);
    assert_eq!(followed.policy.invocation_directory, link);
    assert_eq!(
        validate_destination(link.clone(), true, &permit).err(),
        Some("Selected zoxide path is not a directory".to_owned())
    );
    assert_eq!(
        validate_destination(real.clone(), true, &permit)
            .unwrap()
            .root,
        real
    );
    assert!(
        validate_destination(fixture.path().join("missing"), false, &permit)
            .err()
            .unwrap()
            .starts_with("Directory unavailable")
    );
}
#[test]
fn same_directory_has_a_shared_preview_and_validated_fresh_root_policy() {
    if !crate::test_fixtures::run_isolated(
        "tui::zoxide::tests::same_directory_has_a_shared_preview_and_validated_fresh_root_policy",
        |_| {},
    ) {
        return;
    }
    let fixture = crate::test_fixtures::FixtureDir::new(&[
        ("dir/child.org", b"* Child\n"),
        ("zoxide/db.txt", b""),
    ]);
    let root = fixture.path().join("dir");
    std::fs::write(
        fixture.path().join("zoxide/db.txt"),
        format!("0\t1\t{}\n", root.display()),
    )
    .unwrap();
    capture_startup_settings(Arc::new(Settings::from_environment(
        |name| (name == "_ZO_DATA_DIR").then(|| fixture.path().join("zoxide").into_os_string()),
        Some(fixture.path().to_owned()),
    )));
    let nav = Navigation::new(
        super::super::App::new("* Origin\n", &fixture.path().join("origin.org"), 100, 30),
        None,
        false,
        fixture.path().join("origin.org"),
    );
    let mut menu = Menu::new(
        crate::test_fixtures::CATALOG.launcher(),
        root.clone(),
        nav.key(),
        nav.selected_window_ref(),
        None,
        ScreenSize {
            width: 100,
            height: 30,
        },
        String::new(),
    );
    assert!(
        menu.entries.registry().is_none(),
        "construction has no test-default session"
    );
    menu.capture_origin(&nav);
    assert!(Arc::ptr_eq(menu.entries.registry().unwrap(), &nav.registry));
    let layout = menu.layout(ScreenSize {
        width: 100,
        height: 30,
    });
    menu.entries.fit(layout);
    wait_for(&mut menu, |menu| {
        menu.entries.selected_target().is_some() && menu.entries.acceptance_ready()
    });
    assert!(menu.entries.allocations(layout).preview.width > 0);
    assert!(matches!(
        menu.command(Command::MenuAccept, Some(null_key())),
        entry_view::Action::Handled
    ));
    wait_for(&mut menu, |menu| {
        matches!(menu.ready, Some(Action::Accept { .. }))
    });
    let Some(Action::Accept {
        root: accepted,
        policy,
    }) = menu.take_action()
    else {
        panic!("expected directory acceptance");
    };
    assert_eq!(accepted.as_os_str(), root.as_os_str());
    assert_eq!(policy.invocation_directory.as_os_str(), root.as_os_str());
}
#[test]
fn failed_destination_validation_keeps_choices_and_can_be_cancelled() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[("file", b"ordinary file")]);
    let path = fixture.path().join("file");
    let snapshot = Snapshot::from_output(
        fixture.path(),
        format!("{}\n", path.display()).as_bytes(),
        &WorkerPermit::for_test(),
    )
    .unwrap();
    let mut menu = menu(snapshot, &SOURCE);
    let layout = menu.layout(ScreenSize {
        width: 100,
        height: 30,
    });
    menu.entries.fit(layout);
    wait_for(&mut menu, |menu| {
        menu.entries.selected_target().is_some() && menu.entries.acceptance_ready()
    });
    menu.command(Command::MenuAccept, Some(null_key()));
    wait_for(&mut menu, |menu| menu.validation_error.is_some());
    assert!(menu.take_action().is_none());
    assert_eq!(
        menu.entries.selected_target().unwrap().0.as_os_str(),
        path.as_os_str()
    );
    assert!(matches!(
        menu.command(Command::MenuCancel, Some(null_key())),
        entry_view::Action::Handled
    ));
}

#[test]
fn tree_stage_records_nodes_and_project_probes() {
    use crate::event_trace::{self as trace, AttributeValue, Context, Record};
    use std::time::Instant;
    if !crate::test_fixtures::run_isolated(
        "tui::zoxide::tests::tree_stage_records_nodes_and_project_probes",
        |_| {},
    ) {
        return;
    }
    let mut reader = trace::start_session(
        trace::DEFAULT_CAPTURE_CAPACITY,
        trace::DEFAULT_QUEUED_BATCHES,
        Instant::now(),
    )
    .unwrap();
    let context = Context::root(trace::new_event_id());
    let _guard = trace::context_guard(context);
    Snapshot::from_paths(
        Path::new("/"),
        vec!["/a/b".into(), "/a/c".into()],
        &WorkerPermit::for_test(),
    )
    .unwrap();
    trace::flush();
    let mut records = Vec::new();
    while let Ok(batch) = reader.try_recv() {
        records.extend(batch.records[..batch.len].iter().flatten().copied());
    }
    let stage = records
        .iter()
        .find_map(|record| match record {
            Record::Attribute {
                context,
                key: "pere.stage.name",
                value: AttributeValue::Text("zoxide-path-tree"),
            } => Some(*context),
            _ => None,
        })
        .expect("tree stage");
    for key in ["pere.path_tree.nodes", "pere.path_tree.project_probes"] {
        assert!(
            records.iter().any(|record| matches!(record,
                Record::Attribute { context, key: actual, value: AttributeValue::U64(4) }
                if *context == stage && *actual == key
            )),
            "missing {key} on tree stage"
        );
    }
}

#[test]
fn excessive_expansion_reports_entry_failure() {
    let path = PathBuf::from(format!("/{}end", "a/".repeat(4_097)));
    let result = Snapshot::from_paths(Path::new("/"), vec![path], &WorkerPermit::for_test());
    assert!(matches!(result, Err(error) if error.contains("Path tree exceeds")));
}

#[test]
fn refresh_tree_limit_retains_installed_choices_and_recovers() {
    use std::sync::atomic::{AtomicBool, Ordering};
    struct RefreshSource(AtomicBool);
    impl EntrySource for RefreshSource {
        fn load(
            &self,
            root: &Path,
            _: EntryPolicy,
            permit: &WorkerPermit,
        ) -> Result<Arc<dyn EntrySnapshot>, String> {
            let paths = if self.0.load(Ordering::SeqCst) {
                vec![PathBuf::from(format!("/{}end", "a/".repeat(4_097)))]
            } else {
                vec![root.join("one"), root.join("two")]
            };
            Ok(Arc::new(Snapshot::from_paths(root, paths, permit)?))
        }
    }
    static REFRESH_SOURCE: RefreshSource = RefreshSource(AtomicBool::new(false));
    let (fixture, _) = zoxide_fixture(&[], &["one", "two"]);
    for width in [100, 54] {
        let mut paths = vec![fixture.path().join("one"), fixture.path().join("two")];
        paths.extend((0..CHOICE_LIMIT - 1).map(|i| fixture.path().join(format!("extra-{i}"))));
        let mut menu = asynchronous_menu(
            Snapshot::from_paths(fixture.path(), paths, &WorkerPermit::for_test()).unwrap(),
            &REFRESH_SOURCE,
        );
        menu.entries
            .set_refresh_failure_policy(entry_view::RefreshFailurePolicy::RetainInstalled);
        let layout = menu.layout(ScreenSize { width, height: 30 });
        menu.entries.fit(layout);
        wait_for(&mut menu, |menu| {
            menu.entries.selected_target().is_some() && menu.entries.acceptance_ready()
        });
        assert!(
            menu.entries
                .minibuffer_notice()
                .unwrap()
                .text
                .contains("4,096 choices")
        );
        assert!(menu.error().is_none());
        assert!(menu.echo().unwrap().contains("4,096 choices"));
        menu.paste("no-such-choice");
        wait_for(&mut menu, |menu| menu.entries.acceptance_ready());
        let notice = menu.entries.minibuffer_notice().unwrap().text;
        assert!(notice.contains("0 matches") && notice.contains("4,096 choices"));
        menu.command(Command::ZoxideProjects, Some(null_key()));
        wait_for(&mut menu, |menu| menu.entries.acceptance_ready());
        assert!(
            menu.entries
                .minibuffer_notice()
                .unwrap()
                .text
                .contains("4,096 choices")
        );
        menu.command(Command::ZoxideProjects, Some(null_key()));
        wait_for(&mut menu, |menu| menu.entries.acceptance_ready());
        assert!(!menu.entries.projects_only());
        menu.command(Command::InputKillAll, Some(null_key()));
        wait_for(&mut menu, |menu| menu.entries.acceptance_ready());
        menu.paste("one");
        wait_for(&mut menu, |menu| {
            menu.entries.selected_target().is_some() && menu.entries.acceptance_ready()
        });
        let selected = menu
            .entries
            .selected_target()
            .cloned()
            .expect("matching query has a selected target");
        assert_eq!(selected.0, fixture.path().join("one"));
        REFRESH_SOURCE.0.store(true, Ordering::SeqCst);
        menu.entries.command(Command::EntryRefresh, null_key());
        wait_for(&mut menu, |menu| menu.entries.acceptance_ready());
        assert!(
            menu.error()
                .is_some_and(|error| error.contains("Path tree exceeds"))
        );
        let notice = menu.entries.minibuffer_notice().unwrap().text;
        assert!(notice.contains("Path tree exceeds"));
        assert!(!notice.contains("4,096 choices"));
        assert!(menu.echo().unwrap().contains("Path tree exceeds"));
        assert_eq!(menu.entries.selected_target(), Some(&selected));
        REFRESH_SOURCE.0.store(false, Ordering::SeqCst);
        menu.entries.command(Command::EntryRefresh, null_key());
        wait_for(&mut menu, |menu| menu.entries.acceptance_ready());
        assert_eq!(menu.error(), None);
        assert_eq!(menu.entries.selected_target(), Some(&selected));
    }
}

#[test]
fn completed_path_results_narrow_with_full_projection_parity() {
    let permit = WorkerPermit::for_test();
    let paths = (0..500)
        .map(|n| format!("/workspace/entry-{n:04}\n"))
        .collect::<String>();
    let snapshot =
        Arc::new(Snapshot::from_output(Path::new("/origin"), paths.as_bytes(), &permit).unwrap());
    let options = EntrySearchOptions::default();
    let base = snapshot
        .clone()
        .prepare_scoped_from("=entry-00", options, None, &[], None, &permit)
        .unwrap()
        .unwrap();
    assert_eq!(base.candidate_visits(), Some(500));
    for query in ["=entry-001", "entry-00 | entry-04", "!entry-001"] {
        let narrowed = snapshot
            .clone()
            .prepare_scoped_from(
                query,
                options,
                None,
                &[Some(("=entry-00", base.as_ref()))],
                None,
                &permit,
            )
            .unwrap()
            .unwrap();
        let fresh = snapshot
            .clone()
            .prepare_scoped_from(query, options, None, &[], None, &permit)
            .unwrap()
            .unwrap();
        assert_eq!(narrowed.candidate_indices(), fresh.candidate_indices());
        assert_eq!(
            narrowed.candidate_visits(),
            Some(if query == "=entry-001" {
                base.candidate_indices().unwrap().len()
            } else {
                500
            })
        );
        for width in [54, 100] {
            let left = narrowed
                .project(
                    600,
                    width,
                    None,
                    Some(&crate::test_fixtures::CATALOG),
                    &permit,
                )
                .unwrap();
            let right = fresh
                .project(
                    600,
                    width,
                    None,
                    Some(&crate::test_fixtures::CATALOG),
                    &permit,
                )
                .unwrap();
            assert_eq!(left.selected, right.selected);
            assert_eq!(left.matched, right.matched);
            assert_eq!(
                left.rows
                    .iter()
                    .map(|r| (&r.target, &r.text, &r.highlights))
                    .collect::<Vec<_>>(),
                right
                    .rows
                    .iter()
                    .map(|r| (&r.target, &r.text, &r.highlights))
                    .collect::<Vec<_>>()
            );
        }
    }
}

fn listed(snapshot: &Arc<Snapshot>, query: &str) -> (Vec<PathBuf>, Option<PathBuf>, Vec<usize>) {
    let permit = WorkerPermit::for_test();
    let prepared = Arc::clone(snapshot)
        .prepare_scoped_query(query, EntrySearchOptions::default(), None, &permit)
        .unwrap()
        .unwrap();
    let projection = prepared.project(64, 100, None, None, &permit).unwrap();
    let levels = projection.rows.iter().map(|row| row.level).collect();
    let targets = projection
        .rows
        .iter()
        .filter_map(|row| row.target.as_ref().map(|(path, _)| path.clone()))
        .collect();
    (targets, projection.selected.clone(), levels)
}

#[test]
fn path_queries_list_real_subdirectories_outside_zoxide_history() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[
        ("indexed/file.org", b"* Indexed"),
        ("other/deep/file.org", b"* Deep"),
        ("other/plain/file.org", b"* Plain"),
        ("other/.hidden/file.org", b"* Hidden"),
        ("other/notes.org", b"* A file, not a directory"),
    ]);
    let root = fixture.path();
    std::os::unix::fs::symlink(root.join("indexed"), root.join("other/linked")).unwrap();
    let snapshot = Arc::new(snapshot_for(root, &["indexed"]));
    let other = root.join("other");
    // The directory itself first, then its subdirectories; files and hidden
    // names stay out, and every row is a flat leaf.
    let (targets, selected, levels) = listed(&snapshot, "./other/");
    assert_eq!(
        targets,
        [
            &other,
            &other.join("deep"),
            &other.join("linked"),
            &other.join("plain")
        ]
        .map(|path| path.to_owned())
    );
    assert_eq!(selected.as_deref(), Some(other.as_path()));
    assert!(levels.iter().all(|&level| level == 0));
    // The listed directory keeps its full path; each child shows its name.
    let permit = WorkerPermit::for_test();
    let projection = Arc::clone(&snapshot)
        .prepare_scoped_query("./other/", EntrySearchOptions::default(), None, &permit)
        .unwrap()
        .unwrap()
        .project(64, 200, None, None, &permit)
        .unwrap();
    let labels: Vec<_> = projection
        .rows
        .iter()
        .map(|row| pere_text::strip_ansi(&row.text))
        .collect();
    // Rows keep the tree's marker column, as directory rows do.
    assert_eq!(
        labels[0],
        format!(" {}/", crate::paths::display_home_path(&other))
    );
    assert_eq!(labels[1..], [" deep/", " linked/", " plain/"]);
    // The text after the last slash filters names only, never the directory.
    let (targets, selected, _) = listed(&snapshot, "./other/de");
    assert_eq!(targets, [other.join("deep")]);
    assert_eq!(selected, Some(other.join("deep")));
    assert_eq!(listed(&snapshot, "./other/ther").0, Vec::<PathBuf>::new());
    // A leading dot admits hidden names, as in a shell glob.
    assert_eq!(listed(&snapshot, "./other/.h").0, [other.join(".hidden")]);
    // Absolute and parent spellings name the same directory lexically.
    let absolute = format!("{}/", other.display());
    assert_eq!(listed(&snapshot, &absolute).0.len(), 4);
    assert_eq!(
        listed(&snapshot, "./indexed/../other/pl").0,
        [other.join("plain")]
    );
    // Missing directories list nothing; other queries keep the zoxide choices.
    assert!(listed(&snapshot, "./missing/").0.is_empty());
    assert!(
        listed(&snapshot, "indexed")
            .0
            .contains(&root.join("indexed"))
    );
}

#[test]
fn path_query_spelling_is_lexical_and_requires_a_path_prefix() {
    let base = Path::new("/base/dir");
    for (query, directory, filter) in [
        ("/", "/", ""),
        ("/usr/lo", "/usr", "lo"),
        ("./", "/base/dir", ""),
        ("../sib/x y", "/base/sib", "x y"),
        ("../../../..//etc/", "/etc", ""),
        ("../../../x/", "/x", ""),
        ("./a/./b/", "/base/dir/a/b", ""),
    ] {
        assert_eq!(
            path_query(base, query),
            Some((PathBuf::from(directory), filter)),
            "{query}"
        );
    }
    if let Some(home) = crate::paths::home_dir() {
        assert_eq!(path_query(base, "~/src"), Some((home.to_path_buf(), "src")));
    }
    for query in ["", "src", "~", ".", "..", ".config", "~user/x", "a/b"] {
        assert_eq!(path_query(base, query), None, "{query}");
    }
}

#[test]
fn enter_on_a_path_query_row_chooses_that_unindexed_directory() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[
        ("indexed/file.org", b"* Indexed"),
        ("other/deep/file.org", b"* Deep"),
        ("other/plain/file.org", b"* Plain"),
    ]);
    let root = fixture.path();
    for width in [100, 54] {
        let snapshot = snapshot_for(root, &["indexed"]);
        let mut menu = menu(snapshot, &SOURCE);
        menu.entries
            .fit(menu.layout(ScreenSize { width, height: 30 }));
        wait_for(&mut menu, |menu| menu.entries.acceptance_ready());
        menu.paste("./other/");
        wait_for(&mut menu, |menu| menu.entries.acceptance_ready());
        assert_eq!(
            menu.entries.selected_target().unwrap().0,
            root.join("other")
        );
        menu.command(Command::MenuNext, Some(null_key()));
        assert_eq!(
            menu.entries.selected_target().unwrap().0,
            root.join("other/deep")
        );
        // A listing row is a leaf: one Enter chooses it.
        menu.command(Command::MenuAccept, Some(null_key()));
        wait_for(&mut menu, |menu| {
            matches!(menu.ready, Some(Action::Accept { .. }))
        });
        let Some(Action::Accept { root: accepted, .. }) = menu.take_action() else {
            unreachable!()
        };
        assert_eq!(accepted, root.join("other/deep"));
    }
}

/// A path query's listing says so when the `x d` scan stopped at its limit,
/// with the notice `x d` uses (C1305).
#[test]
fn path_listing_over_the_scan_limit_shows_the_partial_notice() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[
        ("indexed/file.org", b"* Indexed"),
        ("many/a/f", b"x"),
        ("many/b/f", b"x"),
        ("many/c/f", b"x"),
        ("many/d/f", b"x"),
    ]);
    let root = fixture.path();
    for width in [100, 54] {
        let mut snapshot = snapshot_for(root, &["indexed"]);
        snapshot.listing_limits.nodes = 3;
        let mut menu = menu(snapshot, &SOURCE);
        menu.entries
            .fit(menu.layout(ScreenSize { width, height: 30 }));
        wait_for(&mut menu, |menu| menu.entries.acceptance_ready());
        menu.paste("./many/");
        wait_for(&mut menu, |menu| menu.entries.acceptance_ready());
        assert!(
            menu.echo().unwrap().contains("limited scan"),
            "{:?}",
            menu.echo()
        );
        assert!(menu.error().is_none());
    }
}

/// A listing within the limit carries no partial notice (C1305).
#[test]
fn path_listing_within_the_scan_limit_has_no_partial_notice() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[
        ("indexed/file.org", b"* Indexed"),
        ("few/a/f", b"x"),
    ]);
    let root = fixture.path();
    let snapshot = snapshot_for(root, &["indexed"]);
    let mut menu = menu(snapshot, &SOURCE);
    menu.entries.fit(menu.layout(ScreenSize {
        width: 100,
        height: 30,
    }));
    wait_for(&mut menu, |menu| menu.entries.acceptance_ready());
    menu.paste("./few/");
    wait_for(&mut menu, |menu| menu.entries.acceptance_ready());
    assert!(!menu.echo().unwrap_or_default().contains("limited scan"));
}

/// An unreadable directory reports its error instead of looking empty (C1305).
#[test]
fn path_listing_of_an_unreadable_directory_reports_the_error() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = crate::test_fixtures::FixtureDir::new(&[
        ("indexed/file.org", b"* Indexed"),
        ("locked/a/f", b"x"),
    ]);
    let root = fixture.path();
    let locked = root.join("locked");
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    let readable = std::fs::read_dir(&locked).is_ok();
    let snapshot = snapshot_for(root, &["indexed"]);
    let mut menu = menu(snapshot, &SOURCE);
    menu.entries.fit(menu.layout(ScreenSize {
        width: 100,
        height: 30,
    }));
    wait_for(&mut menu, |menu| menu.entries.acceptance_ready());
    menu.paste("./locked/");
    wait_for(&mut menu, |menu| {
        menu.error().is_some() || menu.entries.acceptance_ready()
    });
    let error = menu.error().map(str::to_owned);
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    if readable {
        return; // running as a user the mode does not bind
    }
    let error = error.expect("an unreadable directory reports an error");
    assert!(error.contains("Directory unreadable"), "{error}");
    assert!(error.contains("locked"), "{error}");
}

/// The match count belongs to the prompt row; the frame's top row must not
/// repeat it (C1307).
#[test]
fn match_count_is_not_painted_in_the_header_row() {
    let (fixture, _) = zoxide_fixture(&[], &["one", "two"]);
    for width in [100, 54] {
        let mut menu = asynchronous_menu(
            Snapshot::from_paths(
                fixture.path(),
                vec![fixture.path().join("one"), fixture.path().join("two")],
                &WorkerPermit::for_test(),
            )
            .unwrap(),
            &SOURCE,
        );
        let layout = menu.layout(ScreenSize { width, height: 30 });
        menu.entries.fit(layout);
        wait_for(&mut menu, |menu| menu.entries.acceptance_ready());
        menu.paste("o");
        wait_for(&mut menu, |menu| menu.entries.acceptance_ready());
        let notice = menu.entries.minibuffer_notice().unwrap().text;
        assert!(notice.contains("matches"), "{notice}");
        let mut canvas = Canvas::new(width, 30);
        canvas.begin_frame(width, 30);
        menu.draw(&mut canvas, layout).unwrap();
        let header = canvas.row_text(layout.rects.header.y);
        assert!(!header.contains("matches"), "header @{width}: {header:?}");
    }
}

#[test]
fn installed_zoxide_rows_match_the_stable_tree_allocation() {
    let permit = WorkerPermit::for_test();
    let path = format!("/workspace/{}-architecture", "long-name-".repeat(12));
    let short = "/workspace/config";
    let snapshot = Snapshot::from_output(
        Path::new("/origin"),
        format!("{path}\n{short}\n").as_bytes(),
        &permit,
    )
    .unwrap();
    let mut menu = menu(snapshot, &SOURCE);
    let layout = menu.layout(ScreenSize {
        width: 120,
        height: 30,
    });
    menu.entries.fit(layout);
    wait_for(&mut menu, |menu| menu.entries.acceptance_ready());
    let width = menu.entries.allocations(layout).entries.width;
    assert!(width > layout.rects.body.width / 5 * 2);
    let (size, projection) = menu.entries.projection_for_test();
    assert_eq!(size.0, width);
    let row = projection
        .rows
        .iter()
        .find(|row| row.target.as_ref().is_some_and(|t| t.0 == Path::new(&path)))
        .unwrap();
    let text = pere_text::strip_ansi(&row.text);
    assert!(text.ends_with('…'));
    assert!(visible_width(&text) <= width);
    menu.paste("config");
    wait_for(&mut menu, |menu| menu.entries.acceptance_ready());
    assert_eq!(menu.entries.allocations(layout).entries.width, width);
    assert_eq!(menu.entries.projection_for_test().0.0, width);
    for _ in 0.."config".len() {
        menu.command(Command::InputDeleteBackward, Some(null_key()));
    }
    wait_for(&mut menu, |menu| menu.entries.acceptance_ready());
    assert_eq!(menu.minibuffer_prompt().unwrap().query, "");
    assert_eq!(menu.entries.allocations(layout).entries.width, width);
    assert_eq!(menu.entries.projection_for_test().0.0, width);
}

#[test]
fn path_listing_keeps_unfiltered_width_and_end_elides() {
    let fixture = crate::test_fixtures::FixtureDir::existing();
    let long = format!("{}-configuration", "directory-".repeat(10));
    std::fs::create_dir(fixture.path().join(&long)).unwrap();
    let snapshot = Arc::new(Snapshot::empty(fixture.path().to_owned()));
    let permit = WorkerPermit::for_test();
    let base = format!("{}/", fixture.path().display());
    let mut widths = Vec::new();
    for suffix in ["", "directory", "directory-"] {
        let query = snapshot
            .clone()
            .prepare_query(
                &format!("{base}{suffix}"),
                EntrySearchOptions::default(),
                &permit,
            )
            .unwrap()
            .unwrap();
        widths.push(query.desired_listing_width());
        let projection = query.project(20, 35, None, None, &permit).unwrap();
        let row = projection
            .rows
            .iter()
            .find(|row| {
                row.target
                    .as_ref()
                    .is_some_and(|target| target.0 == fixture.path().join(&long))
            })
            .unwrap();
        let text = pere_text::strip_ansi(&row.text);
        assert!(text.contains("directory-directory"));
        assert!(text.ends_with('…'));
    }
    assert!(widths[0] > 35);
    assert!(widths.windows(2).all(|pair| pair[0] == pair[1]));
}
