use super::*;
use crate::mode::mode_for;

fn help_for(path: &str) -> String {
    help_source(
        &Keymap::document_defaults(crate::test_fixtures::catalog()),
        mode_for(Path::new(path)),
    )
    .text
    .into_owned()
}

#[test]
fn interaction_statistics_help_lists_snapshot_and_refresh_command() {
    let help = help_for(crate::mode::INTERACTION_STATS_PATH);
    assert!(help.contains("core/interaction-stats"));
    assert!(help.contains("core/interaction-stats-dump"));
    assert!(help.contains("refresh its frozen snapshot"));
    assert!(help.contains("Select an existing statistics window"));
    assert!(help.contains("core/interaction-stats-refresh-or-recenter"));
    assert!(help.contains("core/interaction-stats-mode"));
}

#[test]
fn directory_help_groups_entry_commands_without_org_bindings() {
    let help = help_for("*directory*.org");
    assert!(help.contains("* Directory trees"));
    for command in [
        Command::EntrySearch,
        Command::EntryNextMatch,
        Command::EntryPreviousMatch,
        Command::EntrySelectOrAcceptRow,
        Command::EntryParent,
        Command::EntryFollowLink,
        Command::EntryToggleRoot,
        Command::EntryHistoryBack,
        Command::EntryHistoryForward,
        Command::EntryRefresh,
        Command::EntryHidden,
        Command::EntryIgnore,
        Command::EntryContentScope,
        Command::EntryContentView,
        Command::EntryCycleKinds,
    ] {
        assert!(help.contains(&command.identity().render(NameDisplay::Qualified)));
        assert!(
            Listing::new(&Keymap::document_defaults(crate::test_fixtures::catalog()))
                .order(command)
                < usize::MAX
        );
    }
    assert!(!help.contains("* core/org-mode"));
}

/// Doc strings are free text: `*log*` and `*help*` keep their stars.
#[test]
fn doc_strings_show_as_typed() {
    let path = Path::new(crate::mode::HELP_PATH);
    let document = crate::document::OutlineDocument::from_projection(
        mode_for(path),
        help_source(
            &Keymap::document_defaults(crate::test_fixtures::catalog()),
            mode_for(Path::new("a.org")),
        ),
    )
    .unwrap();
    let app = super::super::App::from_document(&document, path, 300, 40);
    let text: Vec<String> = app
        .rows()
        .iter()
        .map(|line| pere_text::strip_ansi(line))
        .collect();
    assert!(text.iter().any(|row| row.contains("*help*")), "{text:#?}");
}

#[test]
fn back_and_completion_help_comes_from_bindings() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    map.bind_kbd_in(
        Scope::Minor(Mode::Isearch),
        "M-c",
        Command::IsearchCompleteWord,
    )
    .unwrap();
    let text = help_source(&map, &crate::document::mode::ORG_MODE);
    assert!(text.contains("M-/"));
    assert!(text.contains("core/isearch-complete-word"));
    assert!(text.contains("M-c"));
    assert!(text.contains(Command::IsearchCompleteWord.doc()));
    assert!(
        OTHER_INPUT
            .iter()
            .all(|line| !line.contains("TAB") && !line.contains("M-/"))
    );
}

/// Every bound command, in every scope, is listed with its keys and
/// its doc string, so `*help*` cannot drift from the bindings.
#[test]
fn help_lists_every_binding_with_its_doc() {
    let keymap = Keymap::document_defaults(crate::test_fixtures::catalog());
    for path in ["a.org", "a.md", "src/main.rs", crate::mode::LOG_PATH] {
        let mode = mode_for(Path::new(path));
        let text = help_source(&keymap, mode);
        for (_, command, _) in effective_bindings(&keymap, mode) {
            assert!(text.contains(command.doc()), "{path}: {command:?}");
        }
        for minor in keymap.minor_modes() {
            for (_, command) in keymap.bindings(Scope::Minor(minor)) {
                assert!(text.contains(command.doc()), "{path}: {command:?}");
            }
        }
    }
}

/// Every row names its command the way `M-x` does, not by a label.
#[test]
fn source_help_lists_fold_depth_keys() {
    let help = help_for("src/main.rs");
    assert!(help.contains("f 0 to f 5 set the fold depth"));
    assert!(help.contains("core/outline-show-levels"));
    for digit in 0..=5 {
        assert!(help.contains(&format!("f {digit}")), "missing f {digit}");
    }
}

#[test]
fn help_rows_show_command_names() {
    let org = help_for("a.org");
    for command in [
        Command::LineDown,
        Command::PageDown,
        Command::OrgCycle,
        Command::OrgEnter,
        Command::OpenLinkOtherWindow,
        Command::MouseFollowLink,
        Command::KillBuffer,
        Command::BuryBuffer,
        Command::Quit,
        Command::MenuAccept,
        Command::SelectionStart,
        Command::SelectionEnd,
        Command::FindFileToggleRoot,
        Command::NarrowToSubtreeToggle,
        Command::Widen,
        Command::InputBackwardWord,
        Command::InputForwardWord,
    ] {
        let row = format!(
            "{} — {}",
            command.identity().render(NameDisplay::Qualified),
            command.doc()
        );
        assert!(org.contains(&row), "{command:?}: {org}");
    }
    assert!(org.contains("C-<left>"), "{org}");
    assert!(org.contains("C-<right>"), "{org}");
    assert!(!org.contains("C-v"), "{org}");
    assert!(!org.contains("M-v"), "{org}");
    assert!(org.contains("core/scroll-up-half-command"), "{org}");
    assert!(org.contains("core/scroll-down-half-command"), "{org}");
}

#[test]
fn every_command_has_a_doc_sentence() {
    for listed in Listing::new(&Keymap::document_defaults(crate::test_fixtures::catalog())).0 {
        for command in listed {
            let doc = command.doc();
            assert!(doc.ends_with('.'), "{command:?}: {doc}");
        }
    }
}

/// Each bound command belongs to an area, so none falls into Other by
/// accident.
#[test]
fn every_bound_command_has_an_area() {
    let keymap = Keymap::document_defaults(crate::test_fixtures::catalog());
    let listing = Listing::new(&keymap);
    let mut scopes = vec![Scope::Override, Scope::Global];
    scopes.extend(
        keymap
            .registry()
            .modes
            .modes()
            .map(|mode| Scope::Major(mode.name)),
    );
    scopes.extend(keymap.minor_modes().into_iter().map(Scope::Minor));
    for scope in scopes {
        for (keys, command) in keymap.bindings(scope) {
            assert!(
                listing.area_of(command).is_some(),
                "{keys} runs {command:?}, which no area lists"
            );
        }
    }
}

#[test]
fn the_mode_section_lists_the_buffers_own_keys() {
    let org = help_for("a.org");
    assert!(org.contains("* Org mode\n"), "{org}");
    assert!(org.contains("| TAB | core/org-cycle — "), "{org}");
    // Help lists the directory search's C-h alias beside the global key.
    assert!(
        org.contains("| ?, C-h | core/describe-bindings — "),
        "{org}"
    );
    // `k` is Org's next item, so the movement row keeps only the arrow.
    assert!(org.contains("| <down> | core/next-line — "), "{org}");
    assert!(org.contains("| k | core/next-item-or-heading"), "{org}");

    let rust = help_for("src/main.rs");
    assert!(rust.contains("* Rust mode\n"), "{rust}");
    assert!(rust.contains("core/rust-mode and the modes it derives from add no keys of their own"));
    assert!(rust.contains("| k, <down> | core/next-line — "), "{rust}");
    assert!(
        !rust.contains("| TAB | core/outline-next-visible-heading"),
        "{rust}"
    );

    let log = help_for(crate::mode::LOG_PATH);
    assert!(log.contains("** core/log-mode\n") && log.contains("** core/org-mode\n"));
    assert!(log.contains("| C-g, ESC | core/kill-buffer — "), "{log}");
}

#[test]
fn the_file_picker_area_lists_the_modes_commands_with_their_keys() {
    let org = help_for("a.org");
    let area = org.split("* File picker\n").nth(1).unwrap();
    let area = area.split("\n* ").next().unwrap();
    assert!(
        area.contains("| M-. | core/find-file-toggle-root — "),
        "{area}"
    );
    let registry = Registry::default();
    for &command in registry.minor_rows(Mode::FindFile) {
        assert!(area.contains(command.doc()), "{command:?}");
    }
    assert!(
        area.contains("| M-1, M-2, M-3, M-4, M-o | core/find-file-child-directory — "),
        "{area}"
    );
}

#[test]
fn minor_mode_keys_say_where_they_work() {
    let org = help_for("a.org");
    assert!(org.contains(
        "| C-l | core/find-file-parent-directory — Search from the parent directory. (In core/find-file-mode.) |"
    ));
    assert!(org.contains("core/menu-next — Select the next result."));
    assert!(org.contains("<directory-row> <wheel-down>"));
    assert!(org.contains("<directory-row> <wheel-up>"));
    let menu_row = org
        .lines()
        .find(|line| line.contains("core/menu-next —"))
        .unwrap();
    assert!(
        menu_row.contains("C-n") && menu_row.contains("<down>"),
        "{menu_row}"
    );
    assert!(org.contains(
        "| C-a | core/minibuffer-start-of-input — Move to the start of the input. (In core/minibuffer-mode.) |"
    ));
    let keymap = Keymap::document_defaults(crate::test_fixtures::catalog());
    for area in areas(keymap.registry()) {
        assert!(
            org.contains(&format!("* {}\n", area.title)),
            "{}",
            area.title
        );
        assert!(org.contains(&format!("[[*{0}][{0}]]", area.title)));
    }
}

/// The text is Org the help mode renders: headings in the outline, and
/// every row fits at phone width without losing text.
#[test]
fn help_renders_as_an_org_buffer_at_phone_width() {
    let text = help_for("a.org");
    let path = Path::new(crate::mode::HELP_PATH);
    for width in [100, 54, 30] {
        let app = crate::tui::App::new(&text, path, width, 30);
        let titles: Vec<_> = app.outline.iter().map(|item| item.path.as_str()).collect();
        assert!(titles.contains(&"Movement"), "{titles:?}");
        assert!(titles.contains(&"Org mode"), "{titles:?}");
        for line in &app.plain_rows() {
            assert!(
                unicode_width::UnicodeWidthStr::width(line.as_str()) <= width,
                "{width}: {line}"
            );
        }
        if width >= 54 {
            // The description reads on across its wrapped rows.
            let plain = app.plain_rows().join(" ").replace(['│', '↪'], " ");
            let words: Vec<_> = plain.split_whitespace().collect();
            assert!(
                words.join(" ").contains("Move point down a line"),
                "{width}"
            );
        }
    }
}

#[test]
fn readme_is_found_beside_the_executable_before_the_checkout() {
    let root = std::env::temp_dir().join(format!("pere-readme-{}", std::process::id()));
    let bin = root.join("pkg/bin");
    let doc = root.join("pkg/share/doc/peregrine");
    let checkout = root.join("checkout");
    for dir in [&bin, &doc, &checkout] {
        std::fs::create_dir_all(dir).unwrap();
    }
    // Only the checkout has one: it is the fallback.
    std::fs::write(checkout.join("README.md"), "checkout").unwrap();
    let found = find_readme(Some(&bin), &checkout).unwrap();
    assert_eq!(found, checkout.join("README.md"));
    // Once installed, the installed copy wins.
    std::fs::write(doc.join("README.md"), "installed").unwrap();
    let found = find_readme(Some(&bin), &checkout).unwrap();
    assert_eq!(std::fs::read_to_string(found).unwrap(), "installed");
    // No executable directory: the checkout again; neither: nothing.
    assert_eq!(
        find_readme(None, &checkout).unwrap(),
        checkout.join("README.md")
    );
    assert!(find_readme(Some(&bin), &root.join("gone")).is_some());
    std::fs::remove_file(doc.join("README.md")).unwrap();
    assert!(find_readme(Some(&bin), &root.join("gone")).is_none());
    std::fs::remove_dir_all(&root).unwrap();
}
#[test]
fn help_lists_bound_and_unbound_collector_commands() {
    let map = Keymap::document_defaults(crate::test_fixtures::catalog());
    let text = help_source(&map, &crate::mode::DIRECTORY_MODE)
        .text
        .into_owned();
    assert!(text.contains("Selections"));
    for name in [
        "core/picker-mode",
        "core/selection-dwim",
        "core/picker-collect-file",
        "core/picker-clear-selection",
        "core/picker-review-selection",
    ] {
        assert!(text.contains(name), "{name}");
    }
    assert!(text.contains("M-x core/picker-clear-selection"));
}
#[test]
fn help_reads_fallback_rebinding_and_removal_from_the_map() {
    let mut map = Keymap::default();
    static TEST: pere_core::mode::MinorMode = pere_core::mode::MinorMode {
        name: Name::new(
            crate::command_name::Namespace::new(&["test"]),
            "fallback-mode",
        ),
        ..pere_core::mode::MinorMode::BASE
    };
    let mode = Mode::Record(&TEST);
    map.set_typing_command(mode, Some(Command::InputEnd));
    let source = help_source(&map, &crate::document::mode::ORG_MODE);
    let row = source
        .text
        .lines()
        .find(|line| line.contains("core/minibuffer-end-of-input —"))
        .unwrap();
    assert!(row.contains("Printable fallback"));
    assert!(row.contains("test/fallback-mode"));
    assert!(map.bindings(Scope::Minor(mode)).is_empty());
    map.set_typing_command(mode, None);
    let source = help_source(&map, &crate::document::mode::ORG_MODE);
    assert!(!source.text.contains("Printable fallback"));
}

#[test]
fn help_exposes_printable_fallback_without_fabricating_a_key() {
    let map = Keymap::document_defaults(crate::test_fixtures::catalog());
    let source = help_source(&map, &crate::document::mode::ORG_MODE);
    let row = source
        .text
        .lines()
        .find(|line| line.contains("core/minibuffer-self-insert —"))
        .expect("self-insert fallback has a help row");
    assert!(row.contains("Printable fallback"));
    assert_eq!(
        source.text.matches("core/minibuffer-self-insert —").count(),
        1
    );
    assert!(!source.text.contains("core/entry-search-self-insert"));
    for mode in [Mode::EntrySearch, Mode::Isearch, Mode::Zoxide] {
        assert!(
            !map.bindings(Scope::Minor(mode))
                .iter()
                .any(|(key, _)| key.contains("Printable"))
        );
    }
}

#[test]
fn help_exposes_zoxide_jump_with_qualified_name() {
    let text = help_for("a.org");
    assert!(text.contains("Zoxide directories"));
    assert!(text.contains("core/zoxide-jump"));
    assert!(text.contains("M-z"));
}

/// `*help*` lists the commands of the buffer's own mode lineage and the
/// global ones, and every minor mode's, but not another major mode's.
#[test]
fn help_leaves_out_foreign_major_mode_commands() {
    let rust = help_for("main.rs");
    let org = help_for("a.org");
    for name in [
        "core/org-cycle",
        "core/toggle-drawers",
        "core/survey-mode",
        "core/picker-mode",
        "core/interaction-stats-refresh-or-recenter",
        "core/org-link-preview-mode",
    ] {
        assert!(!rust.contains(&format!("{name} —")), "{name}");
    }
    for name in ["core/org-cycle", "core/survey-mode", "core/toggle-drawers"] {
        assert!(org.contains(&format!("{name} —")), "{name}");
    }
    assert!(!org.contains("core/picker-mode —"));
    // Minor modes are entered from any buffer: their rows stay.
    for help in [&rust, &org] {
        assert!(help.contains("core/survey-yes —"));
        assert!(help.contains("core/isearch-complete-word —"));
        assert!(help.contains("core/bury-buffer —"));
    }
}

/// The `M-x` rows (commands without a key) of the `*help*` buffer for a
/// buffer at `path`, read from the rendered, ANSI-stripped rows.
fn unbound_rows(path: &str) -> Vec<String> {
    let help = Path::new(crate::mode::HELP_PATH);
    let document = crate::document::OutlineDocument::from_projection(
        mode_for(help),
        help_source(
            &Keymap::document_defaults(crate::test_fixtures::catalog()),
            mode_for(Path::new(path)),
        ),
    )
    .unwrap();
    let app = super::super::App::from_document(&document, help, 400, 40);
    let mut names: Vec<String> = app
        .rows()
        .iter()
        .map(|row| pere_text::strip_ansi(row))
        .filter_map(|row| {
            let (_, rest) = row.split_once("│ M-x core/")?;
            Some(format!("core/{}", rest.split_whitespace().next()?))
        })
        .collect();
    names.sort();
    names.dedup();
    names
}

/// The commands each buffer's `*help*` lists by `M-x` alone: its mode
/// lineage's and the global commands without a key, and every minor mode's
/// (the picker's, and the zoxide menu's directory commands, in a Rust
/// buffer too), but no other major mode's.
#[test]
fn unbound_rows_of_org_rust_and_directory_help() {
    let common = [
        "copy-region-visible",
        "directory-refresh",
        "directory-search",
        "disable-theme",
        "enable-theme",
        "find-project-file",
        "interaction-stats-dump",
        "interaction-stats-memory-sampling-start",
        "interaction-stats-memory-sampling-stop",
        "line-wrap-reset",
        "load-theme",
        "outline-hide-entry",
        "outline-narrow-to-subtree",
        "outline-show-entry",
        "picker-clear-selection",
        "picker-review-selection",
        "reload-buffer",
        // Reached through M-x and x b, with no global key (C1321).
        "selections",
        "set-frame-rate",
        "shrink-window",
        // Unbound so that C-z stays free (C1152).
        "suspend-frame",
        "toggle-damage-overlay",
        "toggle-line-wrap",
        "update-mode-content",
    ];
    let expected = |own: &[&str]| {
        let mut names: Vec<String> = common
            .iter()
            .chain(own)
            .map(|name| format!("core/{name}"))
            .collect();
        names.sort();
        names
    };
    assert_eq!(unbound_rows("main.rs"), expected(&[]));
    assert_eq!(
        unbound_rows("a.org"),
        expected(&[
            "fill-column-reset",
            "org-cycle",
            "org-cycle-keyword-markers",
            "org-enter",
            "org-link-preview-mode",
            "org-shifttab",
            "org-toggle-level-numbers",
            "outline-toggle-ids",
            "set-fill-column",
            "survey-mode",
            "toggle-drawers",
        ])
    );
    assert_eq!(
        unbound_rows("*directory*.org"),
        expected(&[
            "org-enter",
            "picker-accept",
            "picker-cancel",
            "picker-mode",
            "recenter-or-reload",
        ])
    );
}

/// At phone width the long mouse keys of the binding tables yield to the
/// descriptions, which keep a readable width; on a desktop frame the key
/// column is as wide as before.
#[test]
fn help_descriptions_keep_a_minimum_width_at_phone_width() {
    let text = help_for("a.org");
    assert!(text.contains(&format!(
        "{}\n| Keys | Command |",
        crate::render::KEY_COLUMN_ATTRIBUTE
    )));
    let path = Path::new(crate::mode::HELP_PATH);
    let cells = |width| {
        let app = crate::tui::App::new(&text, path, width, 30);
        app.plain_rows()
            .iter()
            .filter(|line| line.matches('│').count() == 3)
            .map(|line| {
                let parts: Vec<_> = line.split('│').collect();
                (
                    unicode_width::UnicodeWidthStr::width(parts[1]),
                    unicode_width::UnicodeWidthStr::width(parts[2]),
                )
            })
            .collect::<Vec<_>>()
    };
    let phone = cells(54);
    assert!(!phone.is_empty());
    for (key, description) in &phone {
        // The cells hold one space of padding on each side; a table under a
        // second-level heading has one cell less.
        assert!(*description >= 27 + 2, "{key} {description}");
    }
    // The minimum key column holds a mouse event whole.
    let app = crate::tui::App::new(&text, path, 54, 30);
    assert!(
        app.plain_rows()
            .iter()
            .any(|line| line.contains("<down-mouse-1>")),
        "{:?}",
        app.plain_rows()
    );
    let desktop = cells(100);
    assert!(desktop.iter().any(|(key, _)| *key > 16 + 2), "{desktop:?}");
}

#[test]
fn registered_help_groups_share_rows_bindings_and_section_links() {
    use crate::tui::keymap::registry::{HelpGroup, registered_keymap, spec};
    let group = HelpGroup {
        title: "Example commands",
        intro: "Commands supplied by the example extension.",
    };
    let mut bound = spec("bound");
    bound.help_group = Some(group);
    bound.binding = Some("C-c h");
    let (mut keymap, command) = registered_keymap(bound);
    let owner = keymap.claim_namespace("other").unwrap();
    let mut unbound = spec("unbound");
    unbound.namespace = &["other"];
    unbound.help_group = Some(group);
    keymap.register_commands(&owner, &[unbound]).unwrap();
    keymap.bind_kbd("C-c h", Command::Help).unwrap();
    keymap.bind_kbd("C-c j", command).unwrap();
    let help = help_source(&keymap, &crate::document::mode::ORG_MODE).text;
    let group_text = help
        .split("* Example commands\n")
        .nth(1)
        .unwrap()
        .split("\n* ")
        .next()
        .unwrap();
    assert!(group_text.contains(group.intro));
    assert!(group_text.contains("ext/bound") && group_text.contains("C-c j"));
    assert!(!group_text.contains("C-c h"));
    assert!(group_text.contains("other/unbound") && group_text.contains("M-x"));
    assert_eq!(help.matches("* Example commands\n").count(), 1);
    assert!(help.contains("[[*Example commands][Example commands]]"));
}

#[test]
fn help_keeps_shadowing_and_deduplicates_keys_across_maps() {
    let mut keymap = Keymap::document_defaults(crate::test_fixtures::catalog());
    keymap
        .bind_kbd_in(Scope::Global, "C-c z", Command::Help)
        .unwrap();
    keymap
        .bind_kbd_in(Scope::Override, "C-c z", Command::Quit)
        .unwrap();
    keymap
        .bind_kbd_in(Scope::Minor(Mode::Isearch), "C-c y", Command::Help)
        .unwrap();
    keymap
        .bind_kbd_in(Scope::Minor(Mode::Minibuffer), "C-c y", Command::Help)
        .unwrap();
    let bindings = effective_bindings(&keymap, &crate::document::mode::ORG_MODE);
    let matching: Vec<_> = bindings
        .iter()
        .filter(|(keys, _, _)| keys == "C-c z")
        .collect();
    assert_eq!(matching.len(), 1);
    assert_eq!(matching[0].1, Command::Quit);
    let help = help_source(&keymap, &crate::document::mode::ORG_MODE);
    let row = help
        .lines()
        .find(|line| line.contains("core/describe-bindings —"))
        .unwrap();
    assert_eq!(row.matches("C-c y").count(), 1, "{row}");
}

#[test]
fn worker_help_preserves_plain_and_hosted_frozen_inputs() {
    use crate::mode::{Generator, HostedHelp, HostedHelpInput};
    struct Host;
    impl HostedHelp for Host {
        fn snapshot(&self) -> HostedHelpInput {
            std::sync::Arc::new(|keymap, mode, picking| {
                help_source_for(
                    keymap,
                    mode,
                    Some(super::super::entry_view::EntryCapabilities::NARROWING),
                    Some(Mode::Zoxide),
                    picking,
                )
            })
        }
    }
    let keymap = Keymap::document_defaults(crate::test_fixtures::catalog());
    let log = crate::tui::message_log::MessageLog::default();
    let defaults = std::sync::Arc::new(crate::resource::NavigationContext {
        directory: "/captured/startup".into(),
        project_root: None,
    });
    for mode in [
        &crate::document::mode::ORG_MODE,
        &pere_lang::modes::RUST_MODE,
    ] {
        for hosted in [false, true] {
            for picking in [false, true] {
                let session = SessionData {
                    keymap: &keymap,
                    mode,
                    navigation: Some(&defaults),
                    hosted_help: hosted.then_some(&Host as &dyn HostedHelp),
                    hosted_pick_invocation: picking,
                    ..SessionData::with_log(&log)
                };
                let expected = if hosted {
                    Host.snapshot()(&keymap, mode, picking)
                } else {
                    help_source_for(&keymap, mode, None, None, false)
                };
                let (request, allocations) =
                    crate::alloc_count::count_allocations(|| HelpBuffer.request(&session));
                assert_eq!(
                    allocations,
                    if hosted { 2 } else { 1 },
                    "capture hosted context once, plus one formatter owner"
                );
                let actual = request.prepare_for_test();
                assert_eq!(actual.projection.text, expected.text);
                assert_eq!(
                    actual.projection.literal_view().iter().collect::<Vec<_>>(),
                    expected.literal_view().iter().collect::<Vec<_>>()
                );
                assert!(std::sync::Arc::ptr_eq(
                    actual.navigation.as_ref().unwrap(),
                    &defaults
                ));
            }
        }
    }
}

/// A package's buffer-local minor mode that states its help.
static HELPED: pere_core::mode::MinorMode = pere_core::mode::MinorMode {
    name: crate::command_name::Name::core("helped-test-mode"),
    doc: Some("Toggle the helped test mode."),
    buffer_local: true,
    help: Some((
        "Helped test mode",
        "An area no built-in list names, keyed on the mode.",
    )),
    ..pere_core::mode::MinorMode::BASE
};

static HELPED_ORG: MajorMode = MajorMode {
    name: crate::command_name::Name::core("helped-org-mode"),
    label: "Helped Org",
    parent: Some(&crate::document::mode::ORG_MODE),
    minor_modes: &[&HELPED],
    ..MajorMode::BASE
};

static HELPED_PACKAGE: pere_core::mode::ModePackage = pere_core::mode::ModePackage {
    name: "test/helped",
    modes: &[&HELPED_ORG],
    ..pere_core::mode::ModePackage::EMPTY
};

/// Every registered minor mode that states its help gets its own area,
/// whatever its title: its heading, introduction, toggle and contents
/// link, beside the Org package's survey mode.
#[test]
fn every_minor_mode_with_help_has_its_area() {
    let mut packages = crate::test_fixtures::APPLICATION_PACKAGES.to_vec();
    packages.push(&HELPED_PACKAGE);
    let catalog = pere_core::mode::Catalog::new(Box::leak(packages.into_boxed_slice()));
    let keymap = Keymap::document_defaults(std::sync::Arc::new(catalog));
    let org = help_source(&keymap, &HELPED_ORG).text.into_owned();
    for (title, intro) in [
        HELPED.help.unwrap(),
        crate::document::mode::survey::SURVEY_MODE.help.unwrap(),
    ] {
        let area = org
            .split(&format!("\n* {title}\n"))
            .nth(1)
            .unwrap_or_else(|| panic!("no {title} area"));
        let area = area.split("\n* ").next().unwrap();
        assert!(area.contains(intro), "{title}: {area}");
        assert!(org.contains(&format!("[[*{title}][{title}]]")), "{title}");
    }
    let area = org.split("\n* Helped test mode\n").nth(1).unwrap();
    let area = area.split("\n* ").next().unwrap();
    assert!(area.contains("core/helped-test-mode — "), "{area}");
}
