use super::*;
use crate::alloc_count::count_allocations;
use crate::mode::{DIRECTORY_MODE, MARKDOWN_MODE, MODES, ORG_MODE, RUST_MODE};
use crate::tui::entry_view::EntryCapabilities;
use crate::tui::keymap::{Keymap, Scope};

/// The minor modes whose map sits above the minibuffer's editing map.
fn under_minibuffer(mode: Mode) -> bool {
    matches!(
        mode,
        Mode::EntrySearch
            | Mode::Zoxide
            | Mode::Isearch
            | Mode::HeadingSearch
            | Mode::TreeSearch
            | Mode::MarkSearch
            | Mode::FindFile
            | Mode::BufferSearch
            | Mode::CommandPalette
            | Mode::Xref
            | Mode::ChoiceList
    )
}

fn owns(rows: &[Command], command: Command) -> bool {
    rows.iter().any(|owned| owned.is_same_command(command))
}

/// A key-only command or a mode entry needs no registrar.
fn unregistered_by_design(command: Command) -> bool {
    matches!(command, Command::SetMajorMode(_))
        || Command::KEYED
            .iter()
            .any(|keyed| keyed.is_same_command(command))
}

/// Every key binding names a command its map's owner registers: the major
/// mode or one it derives from, the minor mode (with the minibuffer under a
/// search, and the directory listing under the directory search), or
/// `GLOBAL`.
#[test]
fn every_binding_is_registered_by_its_map_owner_lineage_or_global() {
    let keymap = Keymap::document_defaults();
    let mut missing = Vec::new();
    for scope in [Scope::Global, Scope::Override] {
        for (keys, command) in keymap.bindings(scope) {
            if !owns(GLOBAL, command) && !unregistered_by_design(command) {
                missing.push(format!("{scope:?} {keys} {command:?}"));
            }
        }
    }
    for mode in MODES {
        for (keys, command) in keymap.bindings(Scope::Major(mode.name)) {
            let registered =
                mode.registered().any(|rows| owns(rows, command)) || owns(GLOBAL, command);
            if !registered && !unregistered_by_design(command) {
                missing.push(format!("{} {keys} {command:?}", mode.name.local));
            }
        }
    }
    for &mode in MINOR_MODES {
        for (keys, command) in keymap.bindings(Scope::Minor(mode)) {
            let registered = owns(mode.rows(), command)
                || under_minibuffer(mode) && owns(Mode::Minibuffer.rows(), command)
                || mode == Mode::EntrySearch && owns(DIRECTORY_MODE.commands, command)
                || owns(GLOBAL, command);
            if !registered && !unregistered_by_design(command) {
                missing.push(format!("{} {keys} {command:?}", mode.name().local));
            }
        }
    }
    assert!(missing.is_empty(), "bound but not registered: {missing:#?}");
}

/// A context in which every capability the mode could offer is on. Link
/// previews and anchors exist only in document views, and a directory
/// window always shows its live listing, as at run time.
fn open_context(mode: &'static MajorMode) -> CommandContext {
    let mut context = CommandContext::for_mode(mode);
    let document = mode.document().is_some() && mode.entries().is_none();
    context.update_supported = true;
    context.anchor_supported = document;
    context.link_preview_supported = document;
    context.explicit_preview = document;
    context.entries_live = mode.entries().is_some();
    context.multiple_windows = true;
    context.can_split = true;
    context.narrowed = true;
    context.tree_visible = true;
    context
}

/// The window states a buffer in `mode` can be in when `M-x` opens.
fn contexts(mode: &'static MajorMode) -> Vec<(&'static str, CommandContext)> {
    let mut out = vec![("plain", open_context(mode))];
    let mut tree = open_context(mode);
    tree.tree_focused = true;
    out.push(("tree", tree));
    if mode.survey().is_some() {
        let mut survey = open_context(mode);
        survey.survey_active = true;
        survey.tree_focused = true;
        out.push(("survey under tree", survey));
    }
    for search in [Mode::Isearch, Mode::HeadingSearch, Mode::TreeSearch] {
        let mut context = open_context(mode);
        context.window_input = false;
        context.native_search = Some(search);
        out.push(("search", context));
    }
    let mut hosted = open_context(mode);
    hosted.window_input = false;
    hosted.hosted_entries = Some(EntryCapabilities::NARROWING);
    hosted.hosted_mode = Some(Mode::Zoxide);
    out.push(("zoxide menu", hosted));
    if mode.entries().is_some() {
        for (name, selection, pick) in [
            ("selection", true, false),
            ("single pick", false, true),
            ("pick", true, true),
        ] {
            let mut context = open_context(mode);
            context.picker_active = selection;
            context.pick_invocation = pick;
            out.push((name, context));
        }
    }
    out
}

/// Registration only filters: in every major mode and window state, each
/// command `M-x` may run is registered by the window's stack.
#[test]
fn registration_hides_no_command_m_x_can_run() {
    let registry = Registry::default();
    let mut lost = Vec::new();
    let mut checked = 0;
    for &mode in MODES {
        for (state, context) in contexts(mode) {
            let stack = CommandStack::new(&context, &registry);
            for command in Command::all() {
                if command.available(&context) && !unregistered_by_design(command) {
                    checked += 1;
                    if !stack.registers(command) {
                        lost.push(format!("{} ({state}): {command:?}", mode.name.local));
                    }
                }
            }
        }
    }
    assert!(checked > 1000, "{checked}");
    assert!(lost.is_empty(), "available but not registered: {lost:#?}");
}

#[test]
fn foreign_major_mode_commands_are_not_registered() {
    let registry = Registry::default();
    let stack = |mode| CommandStack::new(&CommandContext::for_mode(mode), &registry);
    let (rust, org) = (stack(&RUST_MODE), stack(&ORG_MODE));
    let (markdown, directory) = (stack(&MARKDOWN_MODE), stack(&DIRECTORY_MODE));
    for command in [
        Command::OrgCycle,
        Command::SurveyMode,
        Command::ToggleDrawers,
        Command::OrgLinkPreviewMode,
        Command::EntrySearch,
        Command::PickerMode,
        Command::RefreshInteractionStats,
    ] {
        assert!(!rust.registers(command), "{command:?}");
    }
    for command in [Command::OrgCycle, Command::OrgLinkPreviewMode] {
        assert!(org.registers(command) && markdown.registers(command));
    }
    assert!(org.registers(Command::SurveyMode));
    assert!(!markdown.registers(Command::SurveyMode));
    assert!(directory.registers(Command::PickerAccept));
    assert!(!directory.registers(Command::OrgCycle));
    // Global commands stay registered everywhere.
    assert!(rust.registers(Command::ForwardChar) && directory.registers(Command::Help));
    // A buffer-local minor mode's commands are registered while it is on,
    // even when the focused tree's keymap wins.
    assert!(!org.registers(Command::SurveyYes));
    let mut survey = CommandContext::for_mode(&ORG_MODE);
    survey.survey_active = true;
    survey.tree_focused = true;
    let survey = CommandStack::new(&survey, &registry);
    assert!(survey.registers(Command::SurveyYes) && survey.registers(Command::CancelTree));
}

#[test]
fn route_lookup_finds_each_body_without_allocating() {
    let (found, allocations) = count_allocations(|| {
        [
            route(Command::SurveyMode).is_some(),
            route(Command::OrgLinkPreviewMode).is_some(),
            route(Command::ClosePreview).is_some(),
            route(Command::ForwardChar).is_none(),
        ]
    });
    assert_eq!(allocations, 0);
    assert_eq!(found, [true; 4]);
}

#[test]
fn owner_names_where_a_mode_command_works() {
    let name = |command| owner(command);
    assert_eq!(
        name(Command::IsearchCompleteWord).as_deref(),
        Some("core/isearch-mode")
    );
    assert_eq!(name(Command::SurveyMode).as_deref(), Some("core/org-mode"));
    // A base that is no command is named by the modes derived from it.
    assert_eq!(
        name(Command::OrgCycle).as_deref(),
        Some("core/org-mode or core/markdown-mode")
    );
    // Major modes come before the minor modes that host the same commands.
    assert_eq!(
        name(Command::EntrySearch).as_deref(),
        Some("core/directory-mode")
    );
    assert_eq!(
        name(Command::EntryContentScope).as_deref(),
        Some("core/directory-search-mode")
    );
    assert_eq!(
        name(Command::RefreshInteractionStats).as_deref(),
        Some("core/interaction-stats-mode")
    );
    assert_eq!(name(Command::ForwardChar), None);
}

/// A minor mode with one routed command routes them all: its commands run
/// one body, so none falls through to the executor's shared match.
#[test]
fn every_row_of_a_routed_minor_mode_has_a_route() {
    let mut routed_modes = 0;
    for &mode in MINOR_MODES {
        let rows = mode.rows();
        if rows.iter().any(|&command| route(command).is_some()) {
            routed_modes += 1;
            let missing: Vec<_> = rows
                .iter()
                .filter(|&&command| route(command).is_none())
                .collect();
            assert!(missing.is_empty(), "{mode:?}: {missing:?}");
        }
    }
    assert!(routed_modes > 0);
    for command in [Command::SurveyYes, Command::SurveyPreviousUnanswered] {
        assert!(route(command).is_some(), "{command:?}");
    }
}

pub(in crate::tui) fn native_runs(runtime: &SessionRuntime) -> usize {
    runtime
        .messages
        .entries()
        .filter(|entry| {
            matches!(&entry.kind, crate::tui::message_log::EntryKind::Notice { text }
            if text.starts_with("Registered run "))
        })
        .count()
}

fn native_echo(runtime: &mut SessionRuntime, _: Command) -> routes::Executed {
    let text = format!("Registered run {}", native_runs(runtime) + 1);
    runtime.messages.push(text.clone());
    runtime.navigation.echo(text);
    Ok(Some(crate::tui::frame_state::Turn::Redraw))
}

pub(in crate::tui) fn spec(local: &str) -> CommandSpec<'_> {
    CommandSpec {
        namespace: &["ext"],
        local,
        doc: "Run the registered test command.",
        interactive: InteractiveSpec::default(),
        body: CommandBody::Native(native_echo),
        binding: None,
    }
}

pub(in crate::tui) fn registered_keymap(spec: CommandSpec<'_>) -> (Keymap, Command) {
    let mut keymap = Keymap::document_defaults();
    let owner = keymap.claim_namespace("ext").unwrap();
    let command = keymap.register_commands(&owner, &[spec]).unwrap()[0];
    (keymap, command)
}

#[test]
fn whole_registration_is_atomic_for_names_and_bindings() {
    let mut keymap = Keymap::document_defaults();
    let owner = keymap.claim_namespace("ext").unwrap();
    let original = keymap.bindings(Scope::Global);
    let initial = keymap.registry().commands().count();
    for (local, binding) in [
        ("ok", "C-"),
        ("hello", "C-c n"),
        ("bad/name", "C-c n"),
        ("bad name", "C-c n"),
        ("ok", ""),
        ("ok", "C-c h"),
    ] {
        let mut first = spec("hello");
        first.binding = Some("C-c h");
        let mut bad = spec(local);
        bad.binding = Some(binding);
        assert!(keymap.register_commands(&owner, &[first, bad]).is_err());
        assert!(keymap.registry().lookup("ext/hello").is_none());
        assert_eq!(keymap.registry().commands().count(), initial);
        assert_eq!(keymap.bindings(Scope::Global), original);
    }
    let mut first = spec("hello");
    first.binding = Some("C-c h");
    let hello = keymap.register_commands(&owner, &[first]).unwrap()[0];
    assert_eq!(keymap.registry().lookup("ext/hello"), Some(hello));
    assert!(keymap.register_commands(&owner, &[spec("hello")]).is_err());
    assert_eq!(keymap.registry().lookup("ext/hello"), Some(hello));
}

#[test]
fn namespace_handles_enforce_unique_roots_and_session_ownership() {
    let mut keymap = Keymap::document_defaults();
    for root in ["core", "", "ext/sub", "ext name", "ext\x1b"] {
        assert!(keymap.claim_namespace(root).is_err());
    }
    let owner = keymap.claim_namespace("ext").unwrap();
    assert!(keymap.claim_namespace("ext").is_err());
    for path in [&["core"][..], &["other"][..], &["ext", ""][..]] {
        let mut bad = spec("hello");
        bad.namespace = path;
        assert!(keymap.register_commands(&owner, &[bad]).is_err());
    }
    let mut nested = spec("hello");
    nested.namespace = &["ext", "sub", "core"];
    let command = keymap.register_commands(&owner, &[nested]).unwrap()[0];
    assert_eq!(
        command.identity().render(NameDisplay::Qualified),
        "ext/sub/core/hello"
    );
    let mut other = Keymap::document_defaults();
    assert!(other.register_commands(&owner, &[spec("hello")]).is_err());
    let other_owner = other.claim_namespace("ext").unwrap();
    let other_command = other
        .register_commands(&other_owner, &[spec("hello")])
        .unwrap()[0];
    assert_ne!(command, other_command);
    let snapshot = keymap.registry().clone();
    assert!(keymap.register_commands(&owner, &[spec("later")]).is_err());
    assert!(snapshot.lookup("ext/later").is_none());
    assert!(other.registry().lookup("ext/sub/core/hello").is_none());
}

#[test]
fn registered_keys_and_declared_requirements_allocate_nothing_warm() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    assert_eq!(std::mem::size_of::<Command>(), 16);
    let mut hello = spec("hello");
    hello.binding = Some("C-c h");
    let (mut keymap, hello) = registered_keymap(hello);
    let context = CommandContext::for_mode(&ORG_MODE);
    keymap.set_modes(&ORG_MODE, &[], &[]);
    let mut press = || {
        assert_eq!(
            keymap.feed(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)),
            super::super::Resolution::Prefix
        );
        assert_eq!(
            keymap.feed(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE)),
            super::super::Resolution::Command(hello)
        );
        assert!(hello.available(&context));
        assert!(route(hello).is_some());
    };
    press();
    let (_, allocations) = count_allocations(|| {
        for _ in 0..100 {
            press();
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn interactive_specs_evaluate_existing_capability_facts() {
    let mut context = CommandContext::for_mode(&ORG_MODE);
    for requirement in [
        Requirement::WindowInput,
        Requirement::Document,
        Requirement::Outline,
        Requirement::Links,
        Requirement::SurveyWrite,
        Requirement::Reload,
        Requirement::Editor,
        Requirement::FileInfo,
    ] {
        assert!(InteractiveSpec {
            requires: vec![requirement],
            standalone_pick: false
        }
        .available(&context));
    }
    for requirement in [
        Requirement::ModeUpdate,
        Requirement::MultipleWindows,
        Requirement::CanSplit,
        Requirement::Narrowed,
        Requirement::TreeVisible,
    ] {
        assert!(!InteractiveSpec {
            requires: vec![requirement],
            standalone_pick: false
        }
        .available(&context));
    }
    context.window_input = false;
    assert!(!InteractiveSpec::default().available(&context));
    context = CommandContext::for_mode(&RUST_MODE);
    assert!(!InteractiveSpec {
        requires: vec![Requirement::Document],
        standalone_pick: false
    }
    .available(&context));
}
