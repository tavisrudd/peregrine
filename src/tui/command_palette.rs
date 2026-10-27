//! Orderless command completion in the minibuffer panel.

use super::buffer::{PickerPanel, PickerRows};
use super::help::CommandBindings;
use super::keymap::{CommandContext, CommandName, Keymap};
use super::orderless::Candidate;
use super::search_ui;
use super::search_ui::SearchSelection;
use super::window::{FrameLayout, ResponsivePolicy};
use super::{
    canvas::Canvas,
    search_ui::{draw_query_prompt, draw_result},
    selection_counter, App, Orderless, ScreenSize, SourceView, ViewCommand, SEARCH_PROMPT_STYLE,
};
use crate::command_name::{NameDisplay, Namespace};
#[cfg(test)]
use crate::mode::MajorMode;
use crossterm::event::{Event, KeyEventKind};
use std::io;

/// One `M-x` line: everything is read from [`ViewCommand`], its name, its
/// doc and, from the keymap, the first key bound to it in the buffer `M-x`
/// was opened from (as `*help*` names keys).
struct Entry {
    /// The name as `M-x` shows it, without the `core/` prefix for now.
    name: String,
    /// The text the query matches as a name: the name as shown, a space and
    /// the fully qualified name, so typing `core/` finds the built-ins.
    /// Built once when `M-x` opens.
    search_text: String,
    binding: String,
    detail: &'static str,
    command: ViewCommand,
}

/// Every command `M-x` offers: the fixed ones, then each major mode that is
/// a command, which sets the buffer's mode.
fn entries(keymap: &Keymap, context: &CommandContext) -> Vec<Entry> {
    let bindings = CommandBindings::new(keymap, context.mode);
    let modes = crate::mode::commands().map(ViewCommand::SetMajorMode);
    Namespace::CORE
        .commands()
        .chain(modes)
        .filter(|command| command.available(context))
        .map(|command| Entry::new(command, command.identity(), bindings.keys_of(command)))
        .collect()
}

impl Entry {
    /// The line for `command` under the name `identity`. The one place
    /// that chooses how `M-x` shows a name: without the `core/` prefix for
    /// now, and only that prefix.
    fn new(command: ViewCommand, identity: CommandName, binding: String) -> Self {
        Self::with_names(
            identity.render(NameDisplay::DropCore),
            identity.render(NameDisplay::Qualified),
            binding,
            command.doc(),
            command,
        )
    }

    /// The fully qualified name, from the match text.
    #[cfg(test)]
    fn qualified(&self) -> &str {
        &self.search_text[self.name.len() + 1..]
    }

    fn with_names(
        name: String,
        qualified: String,
        binding: String,
        detail: &'static str,
        command: ViewCommand,
    ) -> Self {
        Self {
            search_text: format!("{name} {qualified}"),
            name,
            binding,
            detail,
            command,
        }
    }
}

/// What the event loop does after the palette handled an input.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Action {
    /// The palette stays open.
    Keep,
    /// The palette closed without a command.
    Cancel,
    /// The palette closed; run this command.
    Run(ViewCommand),
}

pub(super) struct CommandPalette {
    entries: Vec<Entry>,
    /// The widest binding and name among `entries`, so the columns line up.
    key_width: usize,
    name_width: usize,
    /// Row text reused by every drawn candidate.
    label: String,
    owner: Option<super::keymap::CommandOwner>,
    pub(super) query: String,
    pub(super) input_cursor: usize,
    matches: Vec<usize>,
    pub(super) selected: usize,
}

impl SearchSelection for CommandPalette {
    fn match_count(&self) -> usize {
        self.matches.len()
    }
    fn selected_index(&self) -> usize {
        self.selected
    }
    fn select_index(&mut self, index: usize) {
        self.selected = index;
    }
}

impl CommandPalette {
    /// The palette for a buffer in `mode`, listing the keys `keymap` binds
    /// there.
    #[cfg(test)]
    pub(super) fn new(keymap: &Keymap, mode: &'static MajorMode) -> Self {
        Self::for_context(keymap, &CommandContext::for_mode(mode))
    }

    pub(super) fn for_context(keymap: &Keymap, context: &CommandContext) -> Self {
        let mut palette = Self {
            matches: Vec::new(),
            entries: Vec::new(),
            key_width: 0,
            name_width: 0,
            label: String::new(),
            owner: context.owner,
            query: String::new(),
            input_cursor: 0,
            selected: 0,
        };
        palette.set_entries(entries(keymap, context));
        palette
    }

    /// Offer `entries`, all matching, and measure their columns once.
    fn set_entries(&mut self, entries: Vec<Entry>) {
        self.key_width = entries
            .iter()
            .map(|entry| entry.binding.len())
            .max()
            .unwrap_or(0);
        self.name_width = entries
            .iter()
            .map(|entry| entry.name.len())
            .max()
            .unwrap_or(0);
        self.matches.clear();
        self.matches.extend(0..entries.len());
        self.entries = entries;
    }

    /// Recheck against the selected owner after the palette releases its panel.
    pub(super) fn accepts(&self, command: ViewCommand, context: &CommandContext) -> bool {
        self.owner == context.owner && command.available(context)
    }

    pub(super) fn rows(&self, height: usize) -> usize {
        super::window::ResponsivePolicy::candidate_rows(
            height,
            super::window::CandidateCapacity::Maximum(12),
        )
    }

    pub(super) fn selected_command(&self) -> Option<ViewCommand> {
        self.matches
            .get(self.selected)
            .map(|index| self.entries[*index].command)
    }

    pub(super) fn refresh(&mut self) {
        let matcher = Orderless::new(&self.query);
        self.matches.clear();
        self.matches.extend(
            self.entries
                .iter()
                .enumerate()
                .filter_map(|(index, entry)| {
                    // The doc string matches only for `&` components.
                    matcher
                        .matches(Candidate {
                            text: &entry.search_text,
                            annotation: Some(entry.detail),
                        })
                        .then_some(index)
                }),
        );
        self.selected = 0;
    }

    /// Leave room below the window for the palette in a frame `height`
    /// rows tall.
    pub(super) fn adjust_viewport(
        &self,
        app: &mut App,
        source_view: &mut Option<SourceView>,
        height: usize,
    ) {
        let rows = self.rows(height);
        if let Some(view) = source_view {
            view.set_picker(Some(PickerRows {
                rows,
                contents_only: false,
                current_line: false,
            }));
        } else {
            app.set_picker(Some(PickerRows {
                rows,
                contents_only: false,
                current_line: false,
            }));
        }
    }

    pub(super) fn clear_viewport(app: &mut App, source_view: &mut Option<SourceView>) {
        app.set_picker(None);
        if let Some(view) = source_view {
            view.set_picker(None);
        }
    }

    /// Handles one input while the palette is open. The palette edits its
    /// own query and selection and resizes the window under it; commands and
    /// every other effect are left to the caller, which applies the returned
    /// action.
    #[cfg(test)]
    pub(super) fn handle(
        &mut self,
        input: impl std::borrow::Borrow<Event>,
        app: &mut App,
        source_view: &mut Option<SourceView>,
        screen_height: usize,
        presented_layout: FrameLayout,
    ) -> Action {
        let command =
            search_ui::menu_test_command(super::keymap::Mode::CommandPalette, input.borrow());
        self.handle_command(
            input,
            command,
            app,
            source_view,
            screen_height,
            presented_layout,
        )
    }

    pub(super) fn handle_command(
        &mut self,
        input: impl std::borrow::Borrow<Event>,
        command: Option<ViewCommand>,
        app: &mut App,
        source_view: &mut Option<SourceView>,
        screen_height: usize,
        presented_layout: FrameLayout,
    ) -> Action {
        let mut changed = false;
        match input.borrow() {
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                use search_ui::SearchKeyAction as A;
                match search_ui::interpret_menu_command(command, self.rows(screen_height)) {
                    A::Cancel => {
                        Self::clear_viewport(app, source_view);
                        return Action::Cancel;
                    }
                    A::Accept => {
                        if let Some(command) = self.selected_command() {
                            Self::clear_viewport(app, source_view);
                            return Action::Run(command);
                        }
                    }
                    action => changed = search_ui::menu_action!(self, action, *key),
                }
            }
            Event::Mouse(mouse) => {
                let panel = presented_layout.frame_panel();
                changed = self.mouse(
                    mouse.kind,
                    mouse.row as usize,
                    panel.candidates.y,
                    panel.candidates.height,
                );
            }
            Event::Resize(width, height) => {
                if let Some(view) = source_view {
                    view.resize(*width as usize, *height as usize);
                } else {
                    app.reflow(*width as usize, *height as usize);
                }
                changed = true;
            }
            _ => {}
        }
        if changed {
            self.adjust_viewport(app, source_view, screen_height);
        }
        Action::Keep
    }

    pub(super) fn draw(
        &mut self,
        canvas: &mut Canvas,
        screen: ScreenSize,
        layout: FrameLayout,
    ) -> io::Result<()> {
        let panel = layout.panel;
        let width = panel.candidates.width;
        let rows = panel.candidates.height;
        let prompt = format!(
            "{SEARCH_PROMPT_STYLE}{}  M-x:\x1b[0m ",
            selection_counter(self.selected, self.matches.len(), self.entries.len()),
        );
        draw_query_prompt(
            &mut canvas.region(panel.prompt),
            0,
            &prompt,
            &self.query,
            self.input_cursor,
            panel.prompt.width,
        );
        let mut candidates = canvas.region(panel.candidates);
        let canvas = &mut candidates;
        let first = super::first_visible_match(self.matches.len(), self.selected, rows);
        let matcher = Orderless::new(&self.query);
        let (keys, names) = (self.key_width, self.name_width);
        let show_detail = ResponsivePolicy::annotation_detail(screen.width);
        let label = &mut self.label;
        for (display_row, &index) in self.matches[first..].iter().take(rows).enumerate() {
            use std::fmt::Write;
            let entry = &self.entries[index];
            label.clear();
            let _ = if !show_detail {
                write!(
                    label,
                    "{SEARCH_PROMPT_STYLE}{:<keys$}\x1b[0m  {}",
                    entry.binding, entry.name
                )
            } else {
                write!(
                    label,
                    "{SEARCH_PROMPT_STYLE}{:<keys$}\x1b[0m  {:<names$}  {}{}\x1b[0m",
                    entry.binding,
                    entry.name,
                    super::faces::COMPLETIONS_ANNOTATIONS,
                    entry.detail
                )
            };
            draw_result(
                canvas,
                display_row,
                label,
                width.saturating_sub(1),
                first + display_row == self.selected,
                &matcher.ranges_from(&entry.name, keys + 2),
            );
        }
        for row in self.matches.len().saturating_sub(first).min(rows)..rows {
            draw_result(canvas, row, "", width.saturating_sub(1), false, &[]);
        }
        Ok(())
    }
}

#[cfg(test)]
pub(super) mod test_support {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    pub(in crate::tui) fn boundary_keymap() -> Keymap {
        let mut map = Keymap::document_defaults();
        map.bind_kbd("g s", ViewCommand::Help).unwrap();
        map.bind_kbd("g e", ViewCommand::Help).unwrap();
        map.bind_kbd("C-x s", ViewCommand::Start).unwrap();
        map.bind_kbd("C-x e", ViewCommand::End).unwrap();
        map
    }

    pub(in crate::tui) fn palette_key(
        palette: &mut CommandPalette,
        code: KeyCode,
        app: &mut App,
        view: &mut Option<SourceView>,
        layout: FrameLayout,
    ) -> Action {
        palette.handle(
            Event::Key(KeyEvent::new(code, KeyModifiers::NONE)),
            app,
            view,
            30,
            layout,
        )
    }

    pub(in crate::tui) fn type_query(
        palette: &mut CommandPalette,
        query: &str,
        app: &mut App,
        view: &mut Option<SourceView>,
        layout: FrameLayout,
    ) {
        for ch in query.chars() {
            palette_key(palette, KeyCode::Char(ch), app, view, layout);
        }
    }
}

#[cfg(test)]
mod tests {
    fn test_layout(height: usize) -> crate::tui::window::FrameLayout {
        use crate::tui::window::{CandidateCapacity, FrameLayout, PanelRequest, ResponsivePolicy};
        let screen = crate::tui::ScreenSize { width: 100, height };
        FrameLayout::single(
            screen,
            PanelRequest {
                active: true,
                rows: ResponsivePolicy::candidate_rows(
                    screen.height,
                    CandidateCapacity::Maximum(12),
                ),
            },
            1,
        )
    }

    use super::{Action, CommandPalette, Entry, SearchSelection, ViewCommand};
    use crate::command_name::{NameDisplay, Namespace};
    use crate::mode::{MARKDOWN_MODE, ORG_MODE};
    use crate::tui::keymap::{CommandName, Keymap, Mode, Resolution};
    use crate::tui::App;
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
    use std::path::Path;

    fn key(code: KeyCode) -> Event {
        Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn palette_for(mode: &'static crate::mode::MajorMode) -> CommandPalette {
        CommandPalette::new(&Keymap::document_defaults(), mode)
    }

    #[test]
    fn resolved_commands_override_physical_controls() {
        use crate::tui::keymap::Scope;
        let mut map = Keymap::document_defaults();
        map.bind_kbd_in(
            Scope::Minor(Mode::CommandPalette),
            "ESC",
            ViewCommand::MenuNext,
        )
        .unwrap();
        map.bind_kbd_in(
            Scope::Minor(Mode::CommandPalette),
            "j",
            ViewCommand::MenuPrevious,
        )
        .unwrap();
        map.set_modes(&ORG_MODE, &[Mode::Minibuffer, Mode::CommandPalette], &[]);
        let mut palette = CommandPalette::new(&map, &ORG_MODE);
        let mut app = App::new("* Root\n", Path::new("x.org"), 100, 30);
        let mut source = None;
        for (code, selected) in [(KeyCode::Esc, 1), (KeyCode::Char('j'), 0)] {
            let event = key(code);
            let Event::Key(key) = event else {
                unreachable!()
            };
            let Resolution::Command(command) = map.feed(key) else {
                panic!("missing binding")
            };
            assert!(crate::tui::early_overlay_consumes(
                Some(Resolution::Command(command)),
                Some(&event)
            ));
            assert_eq!(
                palette.handle_command(
                    event,
                    Some(command),
                    &mut app,
                    &mut source,
                    30,
                    test_layout(30)
                ),
                Action::Keep
            );
            assert_eq!(palette.selected, selected);
            assert!(palette.query.is_empty());
        }
        palette.query = "e".into();
        palette.input_cursor = 0;
        palette.refresh();
        assert_eq!(
            palette.handle_command(
                key(KeyCode::Enter),
                Some(ViewCommand::InputEnd),
                &mut app,
                &mut source,
                30,
                test_layout(30)
            ),
            Action::Keep
        );
        assert_eq!(palette.input_cursor, 1);
        for code in [KeyCode::Esc, KeyCode::Enter, KeyCode::Backspace] {
            assert_eq!(
                palette.handle_command(key(code), None, &mut app, &mut source, 30, test_layout(30)),
                Action::Keep
            );
            assert_eq!(palette.query, "e");
        }
        let selected = palette.selected_command().unwrap();
        assert_eq!(
            palette.handle_command(
                key(KeyCode::Char('!')),
                Some(ViewCommand::MenuAccept),
                &mut app,
                &mut source,
                30,
                test_layout(30)
            ),
            Action::Run(selected)
        );
    }

    #[test]
    fn palette_lists_capabilities_instead_of_command_names_or_bindings() {
        use crate::mode::{DIRECTORY_MODE, LOG_MODE, RUST_MODE, TEXT_MODE};
        for (mode, cycle, folds, fill, directory) in [
            (&ORG_MODE, true, true, true, false),
            (&MARKDOWN_MODE, true, true, true, false),
            (&RUST_MODE, false, true, false, false),
            (&TEXT_MODE, false, false, false, false),
            (&LOG_MODE, true, true, true, false),
            (&DIRECTORY_MODE, false, false, false, true),
        ] {
            let mut context = super::CommandContext::for_mode(mode);
            context.entries_live = directory;
            let mut map = Keymap::document_defaults();
            // Binding an unsupported command must not grant its capability.
            map.bind_kbd("C-x C-z", ViewCommand::EntryNextMatch)
                .unwrap();
            let palette = CommandPalette::for_context(&map, &context);
            let has = |command| palette.entries.iter().any(|entry| entry.command == command);
            assert_eq!(has(ViewCommand::OrgCycle), cycle, "{}", mode.label);
            assert_eq!(has(ViewCommand::FoldEntry), folds, "{}", mode.label);
            assert_eq!(has(ViewCommand::SetFillColumn), fill, "{}", mode.label);
            assert_eq!(
                has(ViewCommand::EntryNextMatch),
                directory,
                "{}",
                mode.label
            );
            assert_eq!(has(ViewCommand::Recenter), !directory);
            assert_eq!(has(ViewCommand::SelectionStart), directory);
            assert!(!has(ViewCommand::EntrySelectRow));
            assert!(!has(ViewCommand::PreviewOpenPoint));
            assert!(!has(ViewCommand::FindFileToggleRoot));
            assert!(!has(ViewCommand::InputDeleteForward));
            // All loader mode-entry commands remain discoverable, unbound too.
            for entry_mode in crate::mode::commands() {
                assert_eq!(
                    has(ViewCommand::SetMajorMode(entry_mode)),
                    entry_mode.entries().is_some() || !mode.is_special()
                );
            }
        }
    }

    #[test]
    fn boundary_commands_follow_owner_eligibility_with_rebound_keys() {
        use crate::mode::{DIRECTORY_MODE, LOG_MODE, TEXT_MODE, YAML_MODE};
        use crate::tui::keymap::{CommandOwner, Mode};
        use crate::tui::window::{FrameId, WindowId, WindowRef};

        let mut map = Keymap::document_defaults();
        // Neither the old binding nor its continued presence grants execution.
        map.bind_kbd("g s", ViewCommand::Help).unwrap();
        map.bind_kbd("g e", ViewCommand::Help).unwrap();
        map.bind_kbd("C-x s", ViewCommand::Start).unwrap();
        map.bind_kbd("C-x e", ViewCommand::End).unwrap();
        for mode in [
            &ORG_MODE,
            &MARKDOWN_MODE,
            &YAML_MODE,
            &TEXT_MODE,
            &LOG_MODE,
            &DIRECTORY_MODE,
        ] {
            for pick in [false, true] {
                let mut context = super::CommandContext::for_mode(mode);
                context.entries_live = mode.entries().is_some();
                context.pick_invocation = pick;
                context.owner = Some(CommandOwner {
                    window: WindowRef {
                        frame: FrameId(0),
                        window: WindowId::at(0),
                    },
                    runtime: None,
                });
                for command in [ViewCommand::Start, ViewCommand::End] {
                    let mut palette = CommandPalette::for_context(&map, &context);
                    palette.query = command.identity().render(NameDisplay::Qualified);
                    palette.refresh();
                    assert_eq!(palette.selected_command(), Some(command), "{}", mode.label);
                    assert!(palette.accepts(command, &context));
                    context.owner.as_mut().unwrap().window.window = WindowId::at(1);
                    assert!(!palette.accepts(command, &context));
                    context.owner.as_mut().unwrap().window.window = WindowId::at(0);
                    for search in [None, Some(Mode::Isearch), Some(Mode::HeadingSearch)] {
                        context.window_input = false;
                        context.native_search = search;
                        let hidden = CommandPalette::for_context(&map, &context);
                        assert!(!hidden.entries.iter().any(|entry| entry.command == command));
                        assert!(!palette.accepts(command, &context));
                    }
                    context.window_input = true;
                    context.native_search = None;
                }
            }
        }
    }

    #[test]
    fn boundary_palette_acceptance_and_cancellation_preserve_document_marks() {
        let map = super::test_support::boundary_keymap();
        for width in [100, 54] {
            let mut app = App::new(
                "* First\nbody\n* Last\nend\n",
                Path::new("x.org"),
                width,
                30,
            );
            let mut view = None;
            let context = super::CommandContext::for_mode(&ORG_MODE);
            for command in [ViewCommand::End, ViewCommand::Start] {
                let origin = app.cursor;
                let mut palette = CommandPalette::for_context(&map, &context);
                palette.query = command.identity().render(NameDisplay::DropCore);
                palette.refresh();
                palette.adjust_viewport(&mut app, &mut view, 30);
                assert_eq!(
                    super::test_support::palette_key(
                        &mut palette,
                        KeyCode::Esc,
                        &mut app,
                        &mut view,
                        test_layout(30)
                    ),
                    Action::Cancel
                );
                assert_eq!(app.cursor, origin);
                let mut palette = CommandPalette::for_context(&map, &context);
                palette.query = command.identity().render(NameDisplay::DropCore);
                palette.refresh();
                palette.adjust_viewport(&mut app, &mut view, 30);
                assert_eq!(
                    super::test_support::palette_key(
                        &mut palette,
                        KeyCode::Enter,
                        &mut app,
                        &mut view,
                        test_layout(30)
                    ),
                    Action::Run(command)
                );
                assert!(palette.accepts(command, &context));
                assert!(app.named_input_command(command));
                assert_ne!(app.cursor, origin);
                assert!(app.named_input_command(ViewCommand::PopMark));
                assert_eq!(app.cursor, origin);
                assert!(app.named_input_command(command));
            }
        }
    }

    #[test]
    fn state_commands_require_the_invoking_state_and_revalidate_before_effects() {
        use crate::tui::window::{FrameId, WindowId};
        let mut context = super::CommandContext::for_mode(&ORG_MODE);
        context.owner = Some(crate::tui::keymap::CommandOwner {
            window: crate::tui::window::WindowRef {
                frame: FrameId(0),
                window: WindowId::at(0),
            },
            runtime: None,
        });
        let keymap = Keymap::document_defaults();
        let mut palette = CommandPalette::for_context(&keymap, &context);
        for command in [
            ViewCommand::AcceptTree,
            ViewCommand::HideTree,
            ViewCommand::Widen,
            ViewCommand::SurveyYes,
            ViewCommand::OtherWindow,
            ViewCommand::UpdateModeContent,
        ] {
            assert!(!palette.entries.iter().any(|entry| entry.command == command));
        }
        context.tree_focused = true;
        context.tree_visible = true;
        context.narrowed = true;
        context.survey_active = true;
        context.multiple_windows = true;
        context.update_supported = true;
        palette = CommandPalette::for_context(&keymap, &context);
        for command in [
            ViewCommand::AcceptTree,
            ViewCommand::HideTree,
            ViewCommand::Widen,
            ViewCommand::SurveyYes,
            ViewCommand::OtherWindow,
            ViewCommand::UpdateModeContent,
        ] {
            assert!(palette.entries.iter().any(|entry| entry.command == command));
            assert!(palette.accepts(command, &context));
        }
        context.tree_focused = false;
        palette = CommandPalette::for_context(&keymap, &context);
        assert!(palette
            .entries
            .iter()
            .any(|entry| entry.command == ViewCommand::HideTree));
        assert!(!palette
            .entries
            .iter()
            .any(|entry| entry.command == ViewCommand::AcceptTree));
        context.narrowed = false;
        assert!(!palette.accepts(ViewCommand::Widen, &context));
        context.mode = &crate::mode::RUST_MODE;
        assert!(!palette.accepts(ViewCommand::OrgCycle, &context));
        assert!(ViewCommand::HideTree.available(&context));
        context.tree_visible = false;
        assert!(!ViewCommand::HideTree.available(&context));
        context.owner.as_mut().unwrap().window.window = WindowId::at(1);
        assert!(!palette.accepts(ViewCommand::Help, &context));
    }

    #[test]
    fn read_only_survey_keeps_navigation_and_hides_answer_mutations() {
        let mut context = super::CommandContext::for_mode(&ORG_MODE);
        context.survey_active = true;
        context.survey_writable = false;
        let palette = CommandPalette::for_context(&Keymap::document_defaults(), &context);
        let has = |command| palette.entries.iter().any(|entry| entry.command == command);
        assert!(has(ViewCommand::SurveyMode));
        assert!(has(ViewCommand::SurveyNextUnanswered));
        assert!(has(ViewCommand::SurveyPreviousUnanswered));
        assert!(!has(ViewCommand::SurveyYes));
        assert!(!has(ViewCommand::SurveyOther));
        assert!(!has(ViewCommand::SurveyClear));
    }

    #[test]
    fn resource_incompatibilities_hide_actions_without_hiding_ordinary_file_commands() {
        let mut context = super::CommandContext::for_mode(&ORG_MODE);
        let actions = [
            ViewCommand::ReloadBuffer,
            ViewCommand::StoreLink,
            ViewCommand::FileInfo,
        ];
        assert!(actions.iter().all(|command| command.available(&context)));
        context.reload_supported = false;
        context.link_supported = false;
        context.editor_supported = false;
        context.info_supported = false;
        let palette = CommandPalette::for_context(&Keymap::document_defaults(), &context);
        for action in actions {
            assert!(!palette.entries.iter().any(|entry| entry.command == action));
        }
        assert!(!ViewCommand::EditInEditor.available(&context));
        assert!(ViewCommand::IsearchForward.available(&context));
        assert!(ViewCommand::RecenterOrReload.available(&context));
    }

    #[test]
    fn availability_inventory_checks_allocate_nothing() {
        use crate::alloc_count::count_allocations;
        let context = super::CommandContext::for_mode(&ORG_MODE);
        let check = || {
            ViewCommand::named()
                .chain(crate::mode::commands().map(ViewCommand::SetMajorMode))
                .filter(|command| command.available(&context))
                .count()
        };
        let expected = check();
        let (accepted, allocations) = count_allocations(check);
        assert_eq!(accepted, expected);
        assert_eq!(allocations, 0);
    }

    #[test]
    fn qualified_directory_commands_and_content_scope_keep_safe_named_dispatch() {
        let mut context = super::CommandContext::for_mode(&crate::mode::DIRECTORY_MODE);
        context.entries_live = true;
        let mut palette = CommandPalette::for_context(&Keymap::document_defaults(), &context);
        for (query, command) in [
            ("core/directory-next-match", ViewCommand::EntryNextMatch),
            (
                "directory-search-content-scope",
                ViewCommand::EntryContentScope,
            ),
        ] {
            palette.query = query.to_owned();
            palette.refresh();
            assert_eq!(palette.selected_command(), Some(command));
        }
        assert!(ViewCommand::IsearchForward.available(&context));
        assert!(ViewCommand::PageDown.available(&context));
        context.window_input = false; // A frame overlay, not the directory query, owns input.
        let palette = CommandPalette::for_context(&Keymap::document_defaults(), &context);
        assert!(!palette
            .entries
            .iter()
            .any(|entry| entry.command == ViewCommand::EntryNextMatch));
        assert!(!palette
            .entries
            .iter()
            .any(|entry| entry.command == ViewCommand::FindFileToggleRoot));
    }

    #[test]
    fn annotation_uses_frame_width_not_allocated_candidate_width() {
        let mut palette = palette_for(&ORG_MODE);
        palette.set_entries(vec![Entry::with_names(
            "Action".into(),
            "core/action".into(),
            "a".into(),
            "Boundary annotation",
            ViewCommand::OrgEnter,
        )]);
        let layout = test_layout(30);
        for width in [55, 56, 57] {
            let mut canvas = crate::tui::Canvas::new(100, 30);
            palette
                .draw(
                    &mut canvas,
                    crate::tui::ScreenSize { width, height: 30 },
                    layout,
                )
                .unwrap();
            assert_eq!(
                canvas
                    .row_text(layout.panel.candidates.y)
                    .contains("Boundary annotation"),
                width >= 56
            );
        }
    }

    #[test]
    fn refresh_and_warm_draw_allocate_nothing_per_entry_or_row() {
        let mut palette = palette_for(&ORG_MODE);
        assert!(palette.entries.len() > 50);
        for query in ["project-file", "core/mes", "&log", "x"] {
            palette.query = query.to_owned();
            palette.refresh();
            let (_, refresh) = crate::alloc_count::count_allocations(|| palette.refresh());
            // Only the matcher compiled from the query allocates (C172).
            let (_, matcher) =
                crate::alloc_count::count_allocations(|| super::Orderless::new(query));
            assert_eq!(refresh, matcher, "refresh for {query:?}");
        }

        // An empty query highlights nothing, so the rows draw without
        // allocating; the counter prompt and the matcher allocate per frame
        // until C172.
        palette.query.clear();
        palette.refresh();
        let mut allocations = Vec::new();
        for (width, height) in [(100, 30), (54, 30), (100, 8)] {
            let layout = test_layout(height);
            let screen = crate::tui::ScreenSize { width, height };
            let mut canvas = crate::tui::Canvas::new(width, height);
            palette.draw(&mut canvas, screen, layout).unwrap();
            let (_, counted) = crate::alloc_count::count_allocations(|| {
                palette.draw(&mut canvas, screen, layout).unwrap();
            });
            allocations.push(counted);
        }
        assert!(
            allocations.iter().all(|count| *count == allocations[0]),
            "row count changed the allocations: {allocations:?}"
        );
        assert!(allocations[0] <= 5, "warm draw: {allocations:?}");
    }

    #[test]
    fn panel_draw_and_mouse_use_their_explicit_layouts() {
        use crate::tui::{search_ui, window::CandidateCapacity};
        let mut picker = palette_for(&ORG_MODE);
        let mut app = App::new("* Heading\n", Path::new("panel.org"), 54, 30);
        let mut view = None;
        let matches = picker.matches.clone();
        search_ui::check_presented_panel_mouse(
            CandidateCapacity::Maximum(12),
            |event, screen, layout, empty| {
                picker.selected = 0;
                picker.matches = if empty { Vec::new() } else { matches.clone() };
                picker.handle(event, &mut app, &mut view, screen.height, layout);
                picker.selected
            },
        );
        search_ui::check_resolved_panel_draw(
            CandidateCapacity::Maximum(12),
            |canvas, screen, layout, empty| {
                picker.matches = if empty { Vec::new() } else { matches.clone() };
                picker.draw(canvas, screen, layout).unwrap();
            },
        );
    }

    #[test]
    fn enter_and_toggle_fold_are_independent_palette_commands() {
        let mut palette = palette_for(&ORG_MODE);
        for command in [ViewCommand::OrgEnter, ViewCommand::ToggleFold] {
            palette.query = command.identity().render(NameDisplay::DropCore);
            palette.refresh();
            assert_eq!(palette.selected_command(), Some(command));
        }
    }

    #[test]
    fn kill_and_bury_buffers_are_executable_palette_commands() {
        let mut palette = palette_for(&crate::mode::ORG_MODE);
        for command in [ViewCommand::KillBuffer, ViewCommand::BuryBuffer] {
            palette.query = command.identity().render(NameDisplay::DropCore);
            palette.refresh();
            assert_eq!(palette.selected_command(), Some(command));
        }
    }

    #[test]
    fn palette_retains_current_buffer_companion() {
        use crate::tui::window::{self, CompanionView};
        for width in [100, 54] {
            for focused in [false, true] {
                let mut app = App::new("* Root\nbody\n* Next\n", Path::new("x.org"), width, 30);
                window::focus_companion(&mut app, true, false);
                window::focus_companion(&mut app, focused, false);
                let mut view = None;
                let mut palette = palette_for(&ORG_MODE);
                palette.adjust_viewport(&mut app, &mut view, 30);
                assert!(app.companion().unwrap().shown);
                assert_eq!(app.tree_focused(), focused);
                assert_eq!(app.frame_layout().companion.is_some(), width == 100);
                assert_eq!(app.frame_layout().tree, focused && width == 54);
                palette.handle(
                    key(KeyCode::Char('q')),
                    &mut app,
                    &mut view,
                    30,
                    test_layout(30),
                );
                assert_eq!(app.tree_focused(), focused);
                palette.handle(key(KeyCode::Esc), &mut app, &mut view, 30, test_layout(30));
                assert!(app.companion().unwrap().shown);
                assert_eq!(app.tree_focused(), focused);
            }
        }
    }

    #[test]
    fn handle_edits_the_query_and_returns_the_chosen_command() {
        let mut app = App::new("* Root\n", Path::new("x.org"), 80, 24);
        let mut view = None;
        let mut palette = palette_for(&ORG_MODE);
        palette.adjust_viewport(&mut app, &mut view, 24);
        for ch in "&log".chars() {
            assert_eq!(
                palette.handle(
                    key(KeyCode::Char(ch)),
                    &mut app,
                    &mut view,
                    24,
                    test_layout(24)
                ),
                Action::Keep
            );
        }
        assert_eq!(palette.query, "&log");
        assert_eq!(
            palette.handle(
                key(KeyCode::Enter),
                &mut app,
                &mut view,
                24,
                test_layout(24)
            ),
            Action::Run(ViewCommand::ShowLog)
        );
        assert_eq!(app.picker_rows, None);
        let mut palette = palette_for(&ORG_MODE);
        palette.adjust_viewport(&mut app, &mut view, 24);
        assert!(app.picker_rows.is_some());
        assert_eq!(
            palette.handle(key(KeyCode::Esc), &mut app, &mut view, 24, test_layout(24)),
            Action::Cancel
        );
        assert_eq!(app.picker_rows, None);
    }

    #[test]
    fn page_keys_move_the_selection_half_a_page_of_the_list() {
        let mut app = App::new("* Root\n", Path::new("x.org"), 80, 24);
        let mut view = None;
        let mut palette = palette_for(&ORG_MODE);
        palette.adjust_viewport(&mut app, &mut view, 24);
        let half = crate::tui::half_page(palette.rows(24));
        assert!(half > 1 && palette.match_count() > 3 * half);
        let mut keymap = Keymap::document_defaults();
        keymap.set_modes(&ORG_MODE, &[Mode::Minibuffer, Mode::CommandPalette], &[]);
        let mut resolved_event = |code, modifiers, command| {
            assert_eq!(
                keymap.feed(KeyEvent::new(code, modifiers)),
                Resolution::Command(command)
            );
            Event::Key(KeyEvent::new(code, modifiers))
        };
        palette.handle(
            resolved_event(
                KeyCode::PageDown,
                KeyModifiers::NONE,
                ViewCommand::HalfPageDown,
            ),
            &mut app,
            &mut view,
            24,
            test_layout(24),
        );
        assert_eq!(palette.selected, half);
        let query = palette.query.clone();
        let last = palette.match_count() - 1;
        palette.handle(
            resolved_event(
                KeyCode::Home,
                KeyModifiers::NONE,
                ViewCommand::SelectionStart,
            ),
            &mut app,
            &mut view,
            24,
            test_layout(24),
        );
        assert_eq!(palette.selected, 0);
        assert_eq!(palette.query, query);
        palette.handle(
            resolved_event(KeyCode::End, KeyModifiers::NONE, ViewCommand::SelectionEnd),
            &mut app,
            &mut view,
            24,
            test_layout(24),
        );
        assert_eq!(palette.selected, last);
        assert_eq!(palette.query, query);
        palette.selected = half;
        palette.handle(
            key(KeyCode::PageDown),
            &mut app,
            &mut view,
            24,
            test_layout(24),
        );
        assert_eq!(palette.selected, 2 * half);
        palette.handle(
            resolved_event(KeyCode::PageUp, KeyModifiers::NONE, ViewCommand::HalfPageUp),
            &mut app,
            &mut view,
            24,
            test_layout(24),
        );
        assert_eq!(palette.selected, half);
    }

    #[test]
    fn descriptions_match_only_with_an_ampersand() {
        let mut palette = palette_for(&ORG_MODE);
        palette.query = "log".to_owned();
        palette.refresh();
        assert!(palette.matches.iter().all(|index| {
            let entry = &palette.entries[*index];
            format!("{} {}", entry.name, entry.qualified()).contains("log")
        }));
        assert!(!palette
            .matches
            .iter()
            .any(|index| palette.entries[*index].command == ViewCommand::ShowLog));
        palette.query = "&log".to_owned();
        palette.refresh();
        assert!(palette
            .matches
            .iter()
            .any(|index| palette.entries[*index].command == ViewCommand::ShowLog));
        // The qualified name still matches as a name.
        palette.query = "core/messages".to_owned();
        palette.refresh();
        assert_eq!(palette.selected_command(), Some(ViewCommand::ShowLog));
        palette.query = "!messages ^mes".to_owned();
        palette.refresh();
        assert_eq!(palette.match_count(), 0);
    }

    #[test]
    fn orderless_command_completion() {
        let mut palette = palette_for(&ORG_MODE);
        palette.query = "project-file".to_owned();
        palette.refresh();
        assert_eq!(palette.match_count(), 1);
        assert_eq!(
            palette.selected_command(),
            Some(ViewCommand::OpenProjectFile)
        );
    }

    #[test]
    fn m_x_shows_names_without_core_and_matches_with_or_without_it() {
        let mut palette = palette_for(&ORG_MODE);
        assert!(palette
            .entries
            .iter()
            .all(|entry| !entry.name.starts_with("core/")));
        assert!(palette
            .entries
            .iter()
            .all(|entry| entry.qualified().starts_with("core/")));
        for query in ["find-project-file", "core/find-project-file"] {
            palette.query = query.to_owned();
            palette.refresh();
            assert_eq!(palette.match_count(), 1, "{query}");
            assert_eq!(
                palette.selected_command(),
                Some(ViewCommand::OpenProjectFile)
            );
        }
        // `core/` alone finds every built-in.
        palette.query = "core/".to_owned();
        palette.refresh();
        assert_eq!(palette.match_count(), palette.entries.len());
        // A mode is listed and matched the same way.
        palette.query = "core/org-mode".to_owned();
        palette.refresh();
        assert_eq!(palette.match_count(), 1);
        assert_eq!(palette.entries[palette.matches[0]].name, "org-mode");
    }

    /// A namespace other than core shows in full in `M-x`, nested or not,
    /// and core's sub-namespaces lose only the leading `core`.
    #[test]
    fn m_x_keeps_every_other_namespace_prefix() {
        let ext = Namespace::new(&["ext", "sub"]);
        let core_test = Namespace::new(&["core", "test"]);
        let identity = |namespace| CommandName {
            namespace,
            ..ViewCommand::Widen.identity()
        };
        let mut palette = palette_for(&ORG_MODE);
        palette.set_entries(vec![
            Entry::new(ViewCommand::Widen, identity(ext), String::new()),
            Entry::new(ViewCommand::Widen, identity(core_test), String::new()),
        ]);
        assert_eq!(palette.entries[0].name, "ext/sub/widen");
        assert_eq!(palette.entries[0].qualified(), "ext/sub/widen");
        assert_eq!(palette.entries[1].name, "test/widen");
        assert_eq!(palette.entries[1].qualified(), "core/test/widen");
        for (query, matched) in [
            ("ext/sub/widen", 1),
            ("sub/widen", 1),
            ("core/test/widen", 1),
            ("test/widen", 1),
            ("other/widen", 0),
        ] {
            palette.query = query.to_owned();
            palette.refresh();
            let found: Vec<_> = palette
                .matches
                .iter()
                .map(|&index| palette.entries[index].name.as_str())
                .collect();
            assert_eq!(found.len(), matched, "{query}: {found:?}");
        }
    }

    #[test]
    fn every_command_reachable_from_m_x_appears_with_its_doc_and_key() {
        let keymap = Keymap::document_defaults();
        let palette = palette_for(&ORG_MODE);
        for command in ViewCommand::EXECUTABLE
            .iter()
            .filter(|command| command.available(&super::CommandContext::for_mode(&ORG_MODE)))
        {
            let name = command.identity().render(NameDisplay::DropCore);
            let entry = palette
                .entries
                .iter()
                .find(|entry| entry.command == *command)
                .unwrap_or_else(|| panic!("{name} missing from M-x"));
            assert_eq!(entry.name, name);
            assert_eq!(entry.detail, command.doc());
            assert!(!entry.detail.is_empty(), "{name}");
            assert_eq!(
                entry.binding,
                crate::tui::help::keys_of(&keymap, &ORG_MODE, *command)
            );
        }
        // The keys shown are the ones the buffer's mode binds.
        let key = |mode, command| {
            palette_for(mode)
                .entries
                .iter()
                .find_map(|entry| (entry.command == command).then(|| entry.binding.clone()))
        };
        assert_eq!(key(&ORG_MODE, ViewCommand::Help).as_deref(), Some("?"));
        assert_eq!(
            key(&MARKDOWN_MODE, ViewCommand::ShowLog).as_deref(),
            Some("g l")
        );
        // Every major mode that is a command is listed too.
        for mode in crate::mode::commands() {
            let name = mode.name.render(NameDisplay::DropCore);
            assert!(palette.entries.iter().any(|entry| entry.name == name));
        }
    }

    #[test]
    fn the_help_command_runs_by_name_and_opens_help() {
        let mut app = App::new("* Root\n", Path::new("x.org"), 80, 24);
        let mut view = None;
        let mut palette = palette_for(&ORG_MODE);
        for ch in "describe-bind".chars() {
            palette.handle(
                key(KeyCode::Char(ch)),
                &mut app,
                &mut view,
                24,
                test_layout(24),
            );
        }
        assert_eq!(palette.match_count(), 1);
        assert_eq!(
            palette.handle(
                key(KeyCode::Enter),
                &mut app,
                &mut view,
                24,
                test_layout(24)
            ),
            Action::Run(ViewCommand::Help)
        );
        assert_eq!(
            crate::tui::generated_path(ViewCommand::Help),
            crate::mode::HELP_PATH
        );
    }

    /// `M-x` runs the narrowing toggle and keeps narrowing and widening by
    /// name, in documents and source views.
    #[test]
    fn m_x_runs_the_narrowing_commands_by_name() {
        let mut app = App::new("* Root\n", Path::new("x.org"), 80, 24);
        let mut view = None;
        for (mode, name) in [(&ORG_MODE, "a.org"), (&crate::mode::RUST_MODE, "a.rs")] {
            for (query, command) in [
                (
                    "outline-narrow-to-subtree-toggle",
                    ViewCommand::NarrowToSubtreeToggle,
                ),
                ("outline-narrow-to-subtree$", ViewCommand::NarrowToSubtree),
                ("widen$", ViewCommand::Widen),
            ] {
                let mut context = super::CommandContext::for_mode(mode);
                context.narrowed = command == ViewCommand::Widen;
                let mut palette =
                    CommandPalette::for_context(&Keymap::document_defaults(), &context);
                for ch in query.chars() {
                    palette.handle(
                        key(KeyCode::Char(ch)),
                        &mut app,
                        &mut view,
                        24,
                        test_layout(24),
                    );
                }
                assert_eq!(palette.match_count(), 1, "{name}: {query}");
                assert_eq!(
                    palette.handle(
                        key(KeyCode::Enter),
                        &mut app,
                        &mut view,
                        24,
                        test_layout(24)
                    ),
                    Action::Run(command),
                    "{name}: {query}"
                );
            }
        }
    }
}
