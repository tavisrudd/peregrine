use super::*;
use crate::alloc_count::count_allocations;
use crate::document::OrgCapabilities as _;
use crate::document::mode::{MARKDOWN_MODE, ORG_MODE};
use crate::mode::ModeCapabilities as _;
use crate::mode::{DIRECTORY_MODE, builtin_modes};
use crate::tui::entry_view::EntryCapabilities;
use crate::tui::keymap::Resolution;
use crate::tui::keymap::{BUILTIN_MINOR_MODES, Keymap, Scope};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use pere_lang::modes::RUST_MODE;

mod major_bindings;
pub(super) mod registration;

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
    let keymap = Keymap::document_defaults(crate::test_fixtures::catalog());
    let registry = keymap.registry();
    let mut missing = Vec::new();
    for scope in [Scope::Global, Scope::Override] {
        for (keys, command) in keymap.bindings(scope) {
            if !owns(GLOBAL, command) && !unregistered_by_design(command) {
                missing.push(format!("{scope:?} {keys} {command:?}"));
            }
        }
    }
    for mode in builtin_modes() {
        for (keys, command) in keymap.bindings(Scope::Major(mode.name)) {
            let registered =
                registry.major_rows(mode).any(|rows| owns(rows, command)) || owns(GLOBAL, command);
            if !registered && !unregistered_by_design(command) {
                missing.push(format!("{} {keys} {command:?}", mode.name.local));
            }
        }
    }
    for &mode in BUILTIN_MINOR_MODES {
        for (keys, command) in keymap.bindings(Scope::Minor(mode)) {
            let registered = owns(registry.minor_rows(mode), command)
                || mode.edits_in_minibuffer()
                    && owns(registry.minor_rows(Mode::Minibuffer), command)
                || mode == Mode::EntrySearch
                    && registry
                        .major_rows(&DIRECTORY_MODE)
                        .any(|rows| owns(rows, command))
                || owns(GLOBAL, command);
            if !registered && !unregistered_by_design(command) {
                missing.push(format!("{} {keys} {command:?}", mode.name().local));
            }
        }
    }
    assert!(missing.is_empty(), "bound but not registered: {missing:#?}");
}

/// The qualified name of a command whose name is `<ns>/<cmd>` or
/// `<ns>/<mode>-<cmd>`, as a mode descriptor names it.
pub(in crate::tui) fn name_of(command: Command) -> Name {
    let id = command.identity();
    let local = match id.mode {
        None => id.short,
        Some(mode) => Box::leak(format!("{}-{}", mode.stem(), id.short).into_boxed_str()),
    };
    Name::new(id.namespace, local)
}

/// Every built-in mode's keys and commands name commands the session
/// knows, and an unknown name is a registration error that names it.
#[test]
fn builtin_mode_names_resolve_and_unknown_names_are_refused() {
    let registry = Registry::default();
    for mode in builtin_modes() {
        let label = mode.name.render(NameDisplay::Qualified);
        registry.resolve_keys(&label, mode.keys).unwrap();
        registry.mode_rows(&label, mode.commands).unwrap();
    }
    for (package, bindings) in crate::test_fixtures::CATALOG.global_bindings() {
        registry.resolve_keys(package, bindings).unwrap();
    }
    let refused = registry
        .resolve_keys(
            "core/org-mode",
            &[("C-c x", CommandRef::new(Name::core("no-such-command")))],
        )
        .err()
        .unwrap();
    assert!(refused.contains("core/org-mode C-c x"), "{refused}");
    assert!(refused.contains("core/no-such-command"), "{refused}");
    assert!(
        registry
            .mode_rows("core/org-mode", &[Name::core("no-such-command")])
            .is_err()
    );
    // An argument reaches only a command that takes one.
    assert_eq!(
        registry.resolve(CommandRef::new(Name::core("outline-show-levels")).with_argument(3)),
        Ok(Command::FoldLevel(3))
    );
    assert!(
        registry
            .resolve(CommandRef::new(Name::core("kill-buffer")).with_argument(3))
            .is_err()
    );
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
    context.minor.companion = document;
    context.minor.window = mode.entries().is_some().then_some(Mode::EntrySearch);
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
    tree.minor.tree_focused = true;
    out.push(("tree", tree));
    if mode.offered_minor_modes().next().is_some() {
        let mut survey = open_context(mode);
        survey.minor.buffer = crate::tui::survey::tests::survey_on();
        survey.minor.tree_focused = true;
        out.push(("survey under tree", survey));
    }
    for search in [Mode::Isearch, Mode::HeadingSearch, Mode::TreeSearch] {
        let mut context = open_context(mode);
        context.window_input = false;
        context.minor.window = Some(search);
        out.push(("search", context));
    }
    let mut hosted = open_context(mode);
    hosted.window_input = false;
    hosted.hosted_entries = Some(EntryCapabilities::NARROWING);
    hosted.minor.overlay = Some(Mode::Zoxide);
    hosted.minor.overlay_hosts = true;
    out.push(("zoxide menu", hosted));
    if mode.entries().is_some() {
        for (name, selection, pick) in [
            ("selection", true, false),
            ("single pick", false, true),
            ("pick", true, true),
        ] {
            let mut context = open_context(mode);
            context.minor.picker = selection;
            context.pick_invocation = pick;
            out.push((name, context));
        }
    }
    out
}

/// `Command::all()` is built from the seed inventory, so it cannot notice a
/// variant dropped from `GLOBAL`. The enum's own declaration is the
/// independent list: every variant it declares is in the inventory or is
/// keyed, registered at run time, or a loader-made major or minor mode
/// command.
#[test]
fn every_declared_command_variant_is_in_the_seed_inventory() {
    let source = include_str!("../../keymap.rs");
    let body = source
        .split("pub(crate) enum Command {\n")
        .nth(1)
        .and_then(|rest| rest.split("\n}\n").next())
        .expect("the Command enum declaration");
    let declared: Vec<&str> = body
        .lines()
        .filter(|line| line.starts_with("    ") && !line.starts_with("     "))
        .filter(|line| {
            line.trim_start()
                .starts_with(|c: char| c.is_ascii_uppercase())
        })
        .map(|line| line.trim().split(['(', ',']).next().unwrap())
        .collect();
    assert!(declared.len() > 100, "{declared:?}");
    let name = |command: Command| format!("{command:?}");
    let seeded: Vec<String> = builtin_commands()
        .map(name)
        .map(|debug| debug.split('(').next().unwrap().to_owned())
        .collect();
    let missing: Vec<_> = declared
        .iter()
        .filter(|variant| !matches!(**variant, "SetMajorMode" | "ToggleMinorMode" | "Registered"))
        .filter(|variant| !seeded.iter().any(|seeded| seeded == **variant))
        .collect();
    assert!(missing.is_empty(), "declared but not seeded: {missing:?}");
}

/// Registration only filters: in every major mode and window state, each
/// command `M-x` may run is registered by the window's stack.
#[test]
fn registration_hides_no_command_m_x_can_run() {
    let registry = Registry::default();
    let mut lost = Vec::new();
    let mut checked = 0;
    for mode in builtin_modes() {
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
    let toggle = Command::ToggleMinorMode(&crate::document::mode::survey::SURVEY_MODE);
    let yes = crate::tui::survey::tests::survey_command(&registry, "yes");
    let stack = |mode| CommandStack::new(&CommandContext::for_mode(mode), &registry);
    let (rust, org) = (stack(&RUST_MODE), stack(&ORG_MODE));
    let (markdown, directory) = (stack(&MARKDOWN_MODE), stack(&DIRECTORY_MODE));
    for command in [
        Command::OrgCycle,
        toggle,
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
    assert!(org.registers(toggle));
    assert!(!markdown.registers(toggle));
    assert!(directory.registers(Command::PickerAccept));
    assert!(!directory.registers(Command::OrgCycle));
    // Global commands stay registered everywhere.
    assert!(rust.registers(Command::ForwardChar) && directory.registers(Command::Help));
    // A buffer-local minor mode's commands are registered while it is on,
    // even when the focused tree's keymap wins.
    assert!(!org.registers(yes));
    let mut survey = CommandContext::for_mode(&ORG_MODE);
    survey.minor.buffer = crate::tui::survey::tests::survey_on();
    survey.minor.tree_focused = true;
    let survey = CommandStack::new(&survey, &registry);
    assert!(survey.registers(yes) && survey.registers(Command::CancelTree));
}

#[test]
fn route_lookup_finds_each_body_without_allocating() {
    let (found, allocations) = count_allocations(|| {
        [
            route(Command::InspectAction).is_some(),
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
    let registry = Registry::default();
    let name = |command| owner(command, &registry);
    assert_eq!(
        name(Command::IsearchCompleteWord).as_deref(),
        Some("core/isearch-mode")
    );
    assert_eq!(
        name(Command::ToggleMinorMode(
            &crate::document::mode::survey::SURVEY_MODE
        ))
        .as_deref(),
        Some("core/org-mode")
    );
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
        minor_mode: None,
        doc: "Run the registered test command.",
        interactive: InteractiveSpec::default(),
        help_group: None,
        body: CommandBody::Native(native_echo),
        binding: None,
    }
}

pub(in crate::tui) fn registered_keymap(spec: CommandSpec<'_>) -> (Keymap, Command) {
    let mut keymap = Keymap::document_defaults(crate::test_fixtures::catalog());
    let owner = keymap.claim_namespace("ext").unwrap();
    let command = keymap.register_commands(&owner, &[spec]).unwrap()[0];
    (keymap, command)
}

/// A native body may answer with a file edit or a prompt, so only a mode
/// package registers one; an extension's namespace authority cannot.
#[test]
fn an_extension_cannot_register_a_native_body() {
    let mut keymap = Keymap::document_defaults(crate::test_fixtures::catalog());
    let owner = keymap.claim_namespace("ext").unwrap();
    let mut native = spec("native");
    native.body = CommandBody::Effects(&PACKAGE_MINOR_COMMANDS[0]);
    let refused = keymap.register_commands(&owner, &[native]).unwrap_err();
    assert!(refused.contains("only a mode package"), "{refused}");
    assert!(keymap.registry().lookup("ext/native").is_none());
}

#[test]
fn whole_registration_is_atomic_for_names_and_bindings() {
    let mut keymap = Keymap::document_defaults(crate::test_fixtures::catalog());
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
    let original = keymap.bindings(Scope::Global);
    let commands = keymap.registry().commands().count();
    let modes = keymap.registry().modes.modes().count();
    for (namespace, local) in [
        (&["ext"][..], "hello"),
        (&["ext"][..], "bad/name"),
        (&["other"][..], "mode"),
        (&["ext", ""][..], "mode"),
    ] {
        let mut mode = mode_spec(local, &ORG_MODE, &[]);
        mode.namespace = namespace;
        assert!(keymap.register_mode(&owner, mode).is_err());
        assert_eq!(keymap.registry().commands().count(), commands);
        assert_eq!(keymap.registry().modes.modes().count(), modes);
        assert_eq!(keymap.bindings(Scope::Global), original);
    }
    let mut hidden = mode_spec("hidden", &ORG_MODE, &[]);
    hidden.namespace = &["ext"];
    hidden.doc = None;
    keymap.register_mode(&owner, hidden).unwrap();
    assert!(keymap.register_commands(&owner, &[spec("hidden")]).is_err());
    let mut collision = mode_spec("hidden", &ORG_MODE, &[]);
    collision.namespace = &["ext"];
    assert!(keymap.register_mode(&owner, collision).is_err());
    let mut other = Keymap::document_defaults(crate::test_fixtures::catalog());
    assert!(other.register_commands(&owner, &[]).is_err());
    assert!(
        other
            .register_mode(&owner, mode_spec("mode", &ORG_MODE, &[]))
            .is_err()
    );
}

#[test]
fn namespace_handles_enforce_unique_roots_and_session_ownership() {
    let mut keymap = Keymap::document_defaults(crate::test_fixtures::catalog());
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
    let mut other = Keymap::document_defaults(crate::test_fixtures::catalog());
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
    let next = keymap
        .registration_source()
        .prepare_registration("next", &[], Vec::new())
        .unwrap();
    keymap.publish_registration(next);
    let context = CommandContext::for_mode(&ORG_MODE);
    keymap.set_modes(&ORG_MODE, &[]);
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
        Requirement::WholeFile,
        Requirement::FileEdit,
        Requirement::Reload,
        Requirement::Editor,
        Requirement::FileInfo,
    ] {
        assert!(interactive_available(
            &InteractiveSpec {
                requires: vec![requirement],
                standalone_pick: false,
                shift_select: false
            },
            &context
        ));
    }
    for requirement in [
        Requirement::ModeUpdate,
        Requirement::MultipleWindows,
        Requirement::CanSplit,
        Requirement::Narrowed,
        Requirement::TreeVisible,
    ] {
        assert!(!interactive_available(
            &InteractiveSpec {
                requires: vec![requirement],
                standalone_pick: false,
                shift_select: false
            },
            &context
        ));
    }
    context.window_input = false;
    assert!(!interactive_available(
        &InteractiveSpec::default(),
        &context
    ));
    context = CommandContext::for_mode(&RUST_MODE);
    assert!(!interactive_available(
        &InteractiveSpec {
            requires: vec![Requirement::Document],
            standalone_pick: false,
            shift_select: false
        },
        &context
    ));
}

fn mode_spec<'a>(
    local: &'a str,
    parent: &'static MajorMode,
    rules: &'a [pere_core::rules::Pattern<'a>],
) -> ModeSpec<'a> {
    ModeSpec {
        namespace: &["derived"],
        local,
        descriptor: MajorMode::derived(parent, "", None),
        label: "Derived Org",
        doc: Some("Use the derived Org interpretation."),
        rules,
    }
}

pub(in crate::tui) fn registered_mode_keymap() -> (Keymap, Command, &'static MajorMode) {
    registered_mode_keymap_for(&ORG_MODE)
}

pub(in crate::tui) fn registered_mode_keymap_for(
    parent: &'static MajorMode,
) -> (Keymap, Command, &'static MajorMode) {
    registered_mode_keymap_with(DerivedMode::of(parent))
}

/// One derived-mode registration for the shared fixture: its parent, its
/// file rules and the descriptor slots it sets itself (an icon, a special
/// buffer, an xref family).
#[derive(Clone, Copy)]
pub(crate) struct DerivedMode {
    pub parent: &'static MajorMode,
    pub rules: &'static [pere_core::rules::Pattern<'static>],
    pub adjust: fn(&mut MajorMode),
}

impl DerivedMode {
    /// The parent's interpretation for the `.derived` suffix.
    pub(crate) const fn of(parent: &'static MajorMode) -> Self {
        fn unchanged(_: &mut MajorMode) {}
        Self {
            parent,
            rules: &[pere_core::rules::Pattern::Extension("derived")],
            adjust: unchanged,
        }
    }
}

pub(in crate::tui) fn registered_mode_keymap_with(
    derived: DerivedMode,
) -> (Keymap, Command, &'static MajorMode) {
    let (mut keymap, command) = registered_keymap(spec("hello"));
    let owner = keymap.claim_namespace("derived").unwrap();
    let mut mode = mode_spec(derived.parent.name.local, derived.parent, derived.rules);
    mode.descriptor.keys =
        Box::leak(vec![("C-c h", CommandRef::new(name_of(command)))].into_boxed_slice());
    (derived.adjust)(&mut mode.descriptor);
    let mode = keymap.register_mode(&owner, mode).unwrap();
    (keymap, command, mode)
}

/// The session catalog of [`registered_mode_keymap_with`], for owners
/// outside the viewer that receive only the catalog.
pub(crate) fn registered_catalog(
    derived: DerivedMode,
) -> (std::sync::Arc<pere_core::mode::Catalog>, &'static MajorMode) {
    let (keymap, _, mode) = registered_mode_keymap_with(derived);
    (keymap.registry().modes.clone(), mode)
}

#[test]
fn registered_modes_use_the_real_loader_and_inherit_capabilities() {
    use crate::tui::{FileLink, frame_state::Fixture};
    let (keymap, command, mode) = registered_mode_keymap();
    let context = keymap.registry().clone();
    let fixture = Fixture::new("registered-mode-loader");
    let path = fixture.path("sample.derived");
    std::fs::write(&path, "* Heading\nText.\n").unwrap();
    let link = FileLink {
        path: path.clone(),
        revision: None,
        line: None,
        search: None,
        column: None,
    };
    let envelope = context.load_resource_envelope(&link, None, 100).unwrap();
    assert_eq!(envelope.mode, mode);
    let request = crate::tui::preview::Request {
        registry: context.clone(),
        target: crate::tui::preview::Target {
            key: (path.clone(), None),
            landing: crate::tui::preview::Landing::Start,
            text: None,
            preparation: None,
            search: None,
        },
        width: 100,
        height: 30,
        picker: crate::tui::buffer::PickerRows {
            rows: 0,
            contents_only: true,
            current_line: true,
        },
    };
    let preview =
        crate::tui::navigation::load_preview(&crate::worker::WorkerPermit::for_test(), &request)
            .unwrap();
    assert_eq!(preview.major_mode(), mode);

    assert!(std::ptr::eq(
        mode.document().unwrap(),
        ORG_MODE.document().unwrap()
    ));
    assert!(
        mode.offered_minor_modes()
            .any(|offered| offered == &crate::document::mode::survey::SURVEY_MODE)
    );
    assert_eq!(
        context.lookup("derived/org-mode"),
        Some(Command::SetMajorMode(mode))
    );
    assert!(
        context
            .modes
            .mode_for_content(&path, b"# -*- core/python-mode -*-\n")
            == &pere_lang::modes::PYTHON_MODE
    );
    assert_eq!(
        context.modes.mode_for_content(
            std::path::Path::new("plain"),
            b"# -*- derived/org-mode -*-\n"
        ),
        mode
    );
    let mut map = keymap;
    map.set_modes(mode, &[]);
    assert_eq!(
        map.feed(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char('c'),
            crossterm::event::KeyModifiers::CONTROL
        )),
        super::super::Resolution::Prefix
    );
    assert_eq!(
        map.feed(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char('h'),
            crossterm::event::KeyModifiers::NONE
        )),
        super::super::Resolution::Command(command)
    );
    let (_, allocations) = count_allocations(|| {
        for _ in 0..100 {
            assert_eq!(
                context.modes.mode_for_content(
                    std::path::Path::new("plain"),
                    b"# -*- derived/org-mode -*-\n"
                ),
                mode
            );
        }
    });
    assert_eq!(allocations, 0);
    assert_eq!(
        crate::test_fixtures::CATALOG.mode_for(&path),
        &pere_syntax::prog::FUNDAMENTAL_MODE
    );
}

#[test]
fn mode_registration_validates_before_publishing_and_replaces_ordinary_rules() {
    struct Preamble;
    impl pere_core::mode::OutlinePresentation for Preamble {
        fn front_matter_label(&self) -> &'static str {
            "Introduction"
        }
    }
    static PREAMBLE: Preamble = Preamble;
    let (mut keymap, _) = registered_keymap(spec("hello"));
    let owner = keymap.claim_namespace("derived").unwrap();
    let mut invalid = mode_spec("bad", &ORG_MODE, &[]);
    invalid.descriptor.keys = const { &[("C-", CommandRef::new(Name::core("help")))] };
    assert!(keymap.register_mode(&owner, invalid).is_err());
    assert!(keymap.registry().lookup("derived/bad").is_none());
    // A name the session does not know refuses the mode, in its keys or its
    // commands, before anything is published.
    let mut unknown = mode_spec("unknown", &ORG_MODE, &[]);
    unknown.descriptor.keys =
        const { &[("C-c u", CommandRef::new(Name::core("no-such-command")))] };
    let refused = keymap.register_mode(&owner, unknown).err().unwrap();
    assert!(refused.contains("core/no-such-command"), "{refused}");
    let mut unknown = mode_spec("unknown", &ORG_MODE, &[]);
    unknown.descriptor.commands = const { &[Name::core("no-such-command")] };
    assert!(keymap.register_mode(&owner, unknown).is_err());
    assert!(keymap.registry().lookup("derived/unknown").is_none());
    let mut base = mode_spec("base-mode", &crate::document::mode::OUTLINE_MODE, &[]);
    base.doc = None;
    base.descriptor.commands = const { &[Name::core("confirm-yes")] };
    let base = keymap.register_mode(&owner, base).unwrap();
    let mut derived = mode_spec(
        "custom-mode",
        base,
        &[pere_core::rules::Pattern::Extension("org")],
    );
    derived.descriptor.outline_presentation = Some(&PREAMBLE);
    let derived = keymap.register_mode(&owner, derived).unwrap();
    assert_eq!(
        derived.outline_presentation().front_matter_label(),
        "Introduction"
    );
    assert!(derived.document().is_none()); // The outline base supplies facts, not Org parsing.
    assert!(
        keymap
            .register_mode(&owner, mode_spec("custom-mode", base, &[]))
            .is_err()
    );
    let context = keymap.registry();
    assert_eq!(
        context.modes.mode_for(std::path::Path::new("a.org")),
        derived
    );
    assert_eq!(
        context
            .modes
            .mode_for(std::path::Path::new(crate::mode::HELP_PATH)),
        &crate::mode::HELP_MODE
    );
    assert_eq!(
        super::owner(Command::ConfirmYes, context),
        Some("derived/custom-mode".to_owned())
    );
    let mut other = Keymap::document_defaults(crate::test_fixtures::catalog());
    let other_owner = other.claim_namespace("derived").unwrap();
    assert!(
        other
            .register_mode(&owner, mode_spec("foreign-owner", &ORG_MODE, &[]))
            .is_err()
    );
    assert!(
        other
            .register_mode(&other_owner, mode_spec("foreign-parent", base, &[]))
            .is_err()
    );
    assert!(other.registry().lookup("derived/foreign-parent").is_none());
}

#[test]
fn recorded_commands_round_trip_names_and_arguments_without_session_addresses() {
    let (first, hello, mode) = registered_mode_keymap();
    let (second, second_hello, second_mode) = registered_mode_keymap();
    for command in Command::all().chain([
        hello,
        Command::SetMajorMode(mode),
        Command::FoldLevel(4),
        Command::FindFileChildDirectory(3),
    ]) {
        let record = first.registry().encode(command).unwrap();
        let json = serde_json::to_string(&record).unwrap();
        assert!(json.contains(&record.name));
        let record: RecordedCommand = serde_json::from_str(&json).unwrap();
        assert_eq!(first.registry().decode(&record).unwrap(), command);
        let expected = match command {
            Command::Registered(_) => second_hello,
            Command::SetMajorMode(candidate) if candidate == mode => {
                Command::SetMajorMode(second_mode)
            }
            other => other,
        };
        assert_eq!(second.registry().decode(&record).unwrap(), expected);
    }
    assert!(first.registry().encode(second_hello).is_err());
    assert!(
        first
            .registry()
            .encode(Command::SetMajorMode(second_mode))
            .is_err()
    );
    assert!(
        Registry::default()
            .decode(&RecordedCommand::named("ext/hello".into()))
            .is_err()
    );
    assert!(
        first
            .registry()
            .decode(&RecordedCommand::named("missing/command".into()))
            .is_err()
    );
    assert!(
        first
            .registry()
            .decode(&RecordedCommand {
                name: "ext/hello".into(),
                argument: Some(1)
            })
            .is_err()
    );
}

#[test]
fn conflicting_help_groups_reject_the_whole_batch() {
    let (mut keymap, _) = registered_keymap(spec("hello"));
    let owner = keymap.claim_namespace("other").unwrap();
    let mut first = spec("first");
    first.namespace = &["other"];
    first.binding = Some("C-c h");
    first.help_group = Some(HelpGroup {
        title: "Example commands",
        intro: "One introduction.",
    });
    let mut second = spec("second");
    second.namespace = &["other"];
    second.help_group = Some(HelpGroup {
        title: "Example commands",
        intro: "Another introduction.",
    });
    let bindings = keymap.bindings(Scope::Global);
    assert!(keymap.register_commands(&owner, &[first, second]).is_err());
    assert_eq!(keymap.bindings(Scope::Global), bindings);
    assert!(keymap.registry().lookup("other/first").is_none());
    assert!(keymap.registry().lookup("other/second").is_none());
}

static PACKAGE_MINOR: MinorMode = MinorMode {
    name: Name::core("demo-mode"),
    doc: Some("A package's minor mode."),
    keys: &[("C-c d", CommandRef::new(Name::core("demo-run")))],
    ..MinorMode::BASE
};

fn package_run(
    _: &pere_core::command_effect::CommandInput<'_>,
    effects: &mut pere_core::command_effect::NativeAnswer,
) {
    effects.message("Package minor command", 0);
}

static PACKAGE_MINOR_COMMANDS: [pere_core::command_effect::NativeCommand; 1] =
    [pere_core::command_effect::NativeCommand {
        namespace: &["core"],
        local: "run",
        owner: Some(&PACKAGE_MINOR),
        doc: "Run the package minor mode's command.",
        requires: &[],
        waits_for_edits: false,
        body: package_run,
    }];

/// The package lists no minor mode: its command's owner installs one.
static MINOR_PACKAGE: pere_core::mode::ModePackage = pere_core::mode::ModePackage {
    name: "test/minor",
    commands: &PACKAGE_MINOR_COMMANDS,
    ..pere_core::mode::ModePackage::EMPTY
};

/// The application's catalog with a package that declares a minor mode, a
/// command it owns and a key in its map, as a mode crate would (C1253).
fn minor_package_keymap() -> Keymap {
    let mut packages = crate::test_fixtures::APPLICATION_PACKAGES.to_vec();
    packages.push(&MINOR_PACKAGE);
    let catalog = pere_core::mode::Catalog::new(Box::leak(packages.into_boxed_slice()));
    Keymap::document_defaults(Arc::new(catalog))
}

/// A package's minor mode registers through the catalog: its command is
/// named after it and owned by it, the mode's own command switches it, and
/// its key resolves only while it is on, with no allocation once warm.
#[test]
fn package_minor_modes_register_toggle_and_bind_without_warm_allocation() {
    use crate::tui::input_orchestration::{ActiveFor, MinorModeFacts, active_minor_modes};
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let mut keymap = minor_package_keymap();
    let run = keymap.registry().lookup("core/demo-run").unwrap();
    let mode = Mode::of(&PACKAGE_MINOR);
    assert_eq!(mode, Mode::Record(&PACKAGE_MINOR));
    assert_eq!(run.identity().mode, Some(mode));
    assert_eq!(
        keymap.registry().lookup("core/demo-mode"),
        Some(Command::ToggleMinorMode(&PACKAGE_MINOR))
    );
    assert_eq!(keymap.registry().minor_rows(mode), [run]);
    assert_eq!(
        owner(run, keymap.registry()).as_deref(),
        Some("core/demo-mode")
    );
    let mut context = CommandContext::for_mode(&ORG_MODE);
    assert!(!run.available(&context));
    context.minor.enabled = keymap.enabled_minor_modes();
    assert!(!CommandStack::new(&context, keymap.registry()).registers(run));

    assert_eq!(keymap.toggle_minor_mode(mode), Ok(true));
    context.minor.enabled = keymap.enabled_minor_modes();
    assert!(run.available(&context));
    assert!(CommandStack::new(&context, keymap.registry()).registers(run));
    let press = |keymap: &mut Keymap| {
        let facts = MinorModeFacts {
            enabled: keymap.enabled_minor_modes(),
            ..Default::default()
        };
        keymap.set_modes(&ORG_MODE, &active_minor_modes(&facts, ActiveFor::Keys));
        keymap.feed(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        keymap.feed(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE))
    };
    assert_eq!(press(&mut keymap), super::super::Resolution::Command(run));
    let (_, allocations) = count_allocations(|| {
        for _ in 0..100 {
            assert_eq!(press(&mut keymap), super::super::Resolution::Command(run));
        }
    });
    assert_eq!(allocations, 0);

    assert_eq!(keymap.toggle_minor_mode(mode), Ok(false));
    assert_ne!(press(&mut keymap), super::super::Resolution::Command(run));
}

/// A buffer-local minor mode: offered by [`LOCAL_ORG`] buffers only, on
/// when the text asks for it, switched per buffer.
static LOCAL: MinorMode = MinorMode {
    name: Name::core("local-test-mode"),
    doc: Some("A buffer-local test mode."),
    buffer_local: true,
    starts_on: Some(|text| text.starts_with("#+local: t")),
    requires: &[pere_core::command_name::Requirement::Document],
    hint: Some("C-c l pokes"),
    ..MinorMode::BASE
};

static LOCAL_ORG: pere_core::mode::MajorMode = pere_core::mode::MajorMode {
    name: Name::core("local-org-mode"),
    label: "Local Org",
    parent: Some(&ORG_MODE),
    minor_modes: &[&LOCAL],
    ..pere_core::mode::MajorMode::BASE
};

static LOCAL_PACKAGE: pere_core::mode::ModePackage = pere_core::mode::ModePackage {
    name: "test/local",
    modes: &[&LOCAL_ORG],
    ..pere_core::mode::ModePackage::EMPTY
};

/// A buffer-local mode's toggle is a command of the major modes that offer
/// it, not a global one; it is offered where its requirements hold or while
/// the mode is on; and the mode starts from the buffer's text and switches
/// for that buffer.
#[test]
fn buffer_local_minor_modes_follow_their_buffer_and_offering_modes() {
    use crate::tui::input_orchestration::{ActiveFor, MinorModeFacts, active_minor_modes};
    let mut packages = crate::test_fixtures::APPLICATION_PACKAGES.to_vec();
    packages.push(&LOCAL_PACKAGE);
    let catalog = pere_core::mode::Catalog::new(Box::leak(packages.into_boxed_slice()));
    let keymap = Keymap::document_defaults(Arc::new(catalog));
    let toggle = Command::ToggleMinorMode(&LOCAL);
    let mode = Mode::of(&LOCAL);
    assert_eq!(
        keymap.registry().lookup("core/local-test-mode"),
        Some(toggle)
    );
    let org = CommandContext::for_mode(&ORG_MODE);
    assert!(!CommandStack::new(&org, keymap.registry()).registers(toggle));
    assert!(!toggle.available(&org));
    let mut local = CommandContext::for_mode(&LOCAL_ORG);
    assert!(CommandStack::new(&local, keymap.registry()).registers(toggle));
    assert!(toggle.available(&local));
    local.window_input = false;
    assert!(!toggle.available(&local));

    let path = std::env::temp_dir().join("pere-buffer-local.org");
    let navigation = |text: &str| {
        let resource =
            crate::resource::ResourceData::from_file(text.as_bytes().to_vec(), None, &path);
        let document =
            crate::document::OutlineDocument::from_resource(&LOCAL_ORG, resource, &path).unwrap();
        let app = crate::tui::App::from_document(&document, &path, 100, 30);
        crate::tui::navigation::Navigation::new(app, None, false, path.clone())
    };
    let mut asked = navigation("#+local: t\n* A\n");
    assert!(asked.buffer_minor_modes().contains(mode));
    let facts = MinorModeFacts::of(&asked, &crate::tui::Overlay::None, &keymap);
    assert!(active_minor_modes(&facts, ActiveFor::Keys).contains(&mode));
    assert_eq!(asked.toggle_buffer_mode(mode), Some(false));
    assert!(!asked.buffer_minor_modes().contains(mode));
    assert_eq!(asked.toggle_buffer_mode(mode), Some(true));
    let plain = navigation("* A\n");
    assert!(!plain.buffer_minor_modes().contains(mode));
    assert_eq!(
        asked.toggle_buffer_mode(Mode::of(&PACKAGE_MINOR)),
        None,
        "a buffer offers only its major mode's buffer-local modes"
    );
}

/// An extension's minor mode refuses a command or key it does not own, and
/// a command naming a minor mode of another namespace, before publishing.
#[test]
fn extension_minor_modes_validate_before_publishing() {
    let mut keymap = Keymap::document_defaults(crate::test_fixtures::catalog());
    let namespace = keymap.claim_namespace("ext").unwrap();
    let initial = keymap.registry().commands().count();
    let base = MinorModeSpec {
        namespace: &["ext"],
        local: "demo-mode",
        doc: Some("Demonstrate a registered minor mode."),
        keys: &[],
        commands: &[],
    };
    for bad in [
        MinorModeSpec {
            keys: &[("C-c d", "missing")],
            ..base
        },
        MinorModeSpec {
            doc: Some(" "),
            ..base
        },
        MinorModeSpec {
            namespace: &["other"],
            ..base
        },
    ] {
        assert!(keymap.register_minor_mode(&namespace, bad).is_err());
        assert!(keymap.registry().lookup("ext/demo-mode").is_none());
        assert_eq!(keymap.registry().commands().count(), initial);
    }
    let mut foreign = spec("run");
    foreign.minor_mode = Some(&PACKAGE_MINOR);
    assert!(keymap.register_commands(&namespace, &[foreign]).is_err());
    // A mode nobody registered cannot own a command.
    static UNREGISTERED: MinorMode = MinorMode {
        name: Name::new(crate::command_name::Namespace::new(&["ext"]), "loose-mode"),
        ..MinorMode::BASE
    };
    let mut loose = spec("run");
    loose.minor_mode = Some(&UNREGISTERED);
    assert!(keymap.register_commands(&namespace, &[loose]).is_err());
    assert_eq!(keymap.registry().commands().count(), initial);
    let (mode, _) = keymap.register_minor_mode(&namespace, base).unwrap();
    assert!(keymap.register_minor_mode(&namespace, base).is_err());
    // A command registered after its mode joins the mode's rows and names it.
    let mut later = spec("later");
    later.minor_mode = Some(mode.record());
    let later = keymap.register_commands(&namespace, &[later]).unwrap()[0];
    assert_eq!(
        later.identity().render(NameDisplay::Qualified),
        "ext/demo-later"
    );
    assert_eq!(keymap.registry().minor_rows(mode), [later]);
    assert_eq!(
        owner(later, keymap.registry()).as_deref(),
        Some("ext/demo-mode")
    );
}

#[test]
fn shift_selection_registered_commands_read_their_declaration() {
    for eligible in [false, true] {
        let mut declaration = spec("motion");
        declaration.binding = Some("<f5>");
        declaration.interactive.shift_select = eligible;
        let (mut map, command) = registered_keymap(declaration);
        assert_eq!(command.shift_select(), eligible);
        let resolution = map.feed(KeyEvent::new(KeyCode::F(5), KeyModifiers::SHIFT));
        assert_eq!(
            resolution,
            if eligible {
                Resolution::Command(command)
            } else {
                Resolution::Unbound
            }
        );
    }
}
