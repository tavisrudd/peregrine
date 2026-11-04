use super::*;
use crate::alloc_count::count_allocations;
use crate::mode::{DIRECTORY_MODE, MARKDOWN_MODE, MODES, ORG_MODE, RUST_MODE};
use crate::tui::entry_view::EntryCapabilities;
use crate::tui::keymap::{CommandContext, Keymap, Scope};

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

fn owns(rows: &[Registered], command: Command) -> bool {
    rows.iter().any(|row| row.command.is_same_command(command))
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
                || mode == Mode::EntrySearch && owns(DIRECTORY_COMMANDS, command)
                || owns(GLOBAL, command);
            if !registered && !unregistered_by_design(command) {
                missing.push(format!("{} {keys} {command:?}", mode.name().local));
            }
        }
    }
    assert!(missing.is_empty(), "bound but not registered: {missing:#?}");
}

#[test]
fn minor_mode_list_names_every_built_in_mode() {
    // Exhaustive: a new minor mode must be added to `MINOR_MODES`.
    let listed = |mode: Mode| match mode {
        Mode::Tree
        | Mode::Picker
        | Mode::Zoxide
        | Mode::EntrySearch
        | Mode::Isearch
        | Mode::HeadingSearch
        | Mode::TreeSearch
        | Mode::MarkSearch
        | Mode::FindFile
        | Mode::BufferSearch
        | Mode::CommandPalette
        | Mode::Xref
        | Mode::ChoiceList
        | Mode::WhichKey
        | Mode::Minibuffer
        | Mode::Confirm
        | Mode::Survey
        | Mode::Card
        | Mode::CompanionPreview => true,
        Mode::Custom(_) => false,
    };
    let built_in = [
        Mode::Tree,
        Mode::Picker,
        Mode::Zoxide,
        Mode::EntrySearch,
        Mode::Isearch,
        Mode::HeadingSearch,
        Mode::TreeSearch,
        Mode::MarkSearch,
        Mode::FindFile,
        Mode::BufferSearch,
        Mode::CommandPalette,
        Mode::Xref,
        Mode::ChoiceList,
        Mode::WhichKey,
        Mode::Minibuffer,
        Mode::Confirm,
        Mode::Survey,
        Mode::Card,
        Mode::CompanionPreview,
    ];
    assert!(built_in.iter().all(|mode| listed(*mode)));
    assert_eq!(MINOR_MODES, built_in);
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
    let mut lost = Vec::new();
    let mut checked = 0;
    for &mode in MODES {
        for (state, context) in contexts(mode) {
            let stack = context.stack();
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
    let rust = CommandStack::new(&RUST_MODE, StackFacts::default());
    let org = CommandStack::new(&ORG_MODE, StackFacts::default());
    let markdown = CommandStack::new(&MARKDOWN_MODE, StackFacts::default());
    let directory = CommandStack::new(&DIRECTORY_MODE, StackFacts::default());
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
    let survey = CommandStack::new(
        &ORG_MODE,
        StackFacts {
            survey: true,
            tree_focused: true,
            ..StackFacts::default()
        },
    );
    assert!(survey.registers(Command::SurveyYes) && survey.registers(Command::CancelTree));
}

#[test]
fn route_lookup_finds_the_owner_body_without_allocating() {
    let facts = StackFacts {
        survey: true,
        native_search: Some(Mode::Isearch),
        ..StackFacts::default()
    };
    // The routed list is built once, on first use.
    assert!(routed(Command::SurveyYes));
    let ((stack, found), allocations) = count_allocations(|| {
        let stack = CommandStack::new(&ORG_MODE, facts);
        let found = [
            routed(Command::SurveyMode) && !routed(Command::ForwardChar),
            stack.route(Command::SurveyYes).is_some(),
            stack.route(Command::ForwardChar).is_none(),
            CommandStack::new(&RUST_MODE, StackFacts::default())
                .route(Command::SurveyMode)
                .is_none(),
        ];
        (stack, found)
    });
    assert_eq!(allocations, 0);
    assert_eq!(found, [true; 4]);
    assert!(stack.route(Command::OrgLinkPreviewMode).is_some());
    assert!(stack.route(Command::ClosePreview).is_some());
}

#[test]
fn owner_names_the_registrar_of_a_mode_command() {
    let name = |command| owner(command).map(|name| name.local);
    assert_eq!(name(Command::IsearchCompleteWord), Some("isearch-mode"));
    assert_eq!(name(Command::SurveyMode), Some("org-mode"));
    assert_eq!(name(Command::OrgCycle), Some("outline-mode"));
    assert_eq!(name(Command::PickerAccept), Some("directory-mode"));
    assert_eq!(name(Command::ForwardChar), None);
}
