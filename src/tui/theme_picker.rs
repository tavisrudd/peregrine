//! The theme picker: `M-x load-theme`, `enable-theme` and `disable-theme`.
//! Moving the selection makes the stack it would give the active theme
//! (`faces::activate_stack`), so the interface and the buffer on screen
//! recolour on the next frame; Esc or `C-g` activates the stack the picker
//! opened with again, and RET keeps the one shown. Once chosen, frames
//! read the one flat face table as with a fixed theme.
//!
//! The picker previews a theme, not a buffer, so it leaves the window and
//! its point alone and does not use the buffer preview pipeline
//! (`preview.rs`): restoring means activating the earlier stack, whose
//! table is interned and comes back with its own generation.

use super::buffer::{PickerPanel, PickerRows};
use super::faces::{self, FacesFile, ThemeStack};
use super::orderless::Candidate;
use super::search_ui::{self, draw_blank_results, draw_query_prompt, draw_result, SearchSelection};
use super::window::FrameLayout;
use super::{
    canvas::Canvas, first_visible_match, selection_counter, source_view, App, Orderless,
    ScreenSize, SourceView, ViewCommand, SEARCH_PROMPT_STYLE,
};
use crate::command_name::NameDisplay;
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};

/// Which command opened the picker, and so what a choice does to the stack.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Purpose {
    /// `load-theme`: replace the base theme, keeping the overlays.
    Load,
    /// `enable-theme`: stack a theme on top as an overlay.
    Enable,
    /// `disable-theme`: remove an overlay.
    Disable,
}

impl Purpose {
    /// The command that opens the picker for this purpose.
    fn command(self) -> ViewCommand {
        match self {
            Self::Load => ViewCommand::LoadTheme,
            Self::Enable => ViewCommand::EnableTheme,
            Self::Disable => ViewCommand::DisableTheme,
        }
    }

    /// The command's name as the prompt shows it: as `M-x` shows names,
    /// since the picker continues an `M-x` command.
    fn name(self) -> String {
        self.command().identity().render(NameDisplay::DropCore)
    }
}

/// A stack as the echo area names it: `cool + big-tags`, or `default`.
pub(super) fn stack_label(stack: &ThemeStack) -> String {
    std::iter::once(stack.base.as_deref().unwrap_or("default"))
        .chain(stack.overlays.iter().map(String::as_str))
        .collect::<Vec<_>>()
        .join(" + ")
}

/// One choice: a theme of the faces file, or the built-in default.
struct Entry {
    /// `None` is the built-in default (`load-theme` only).
    theme: Option<String>,
    label: String,
    note: String,
}

/// What the event loop does after the picker handled an input.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Action {
    /// The picker stays open.
    Keep,
    /// The picker closed and the stack it opened with is active again.
    Cancel,
    /// The picker closed on this stack, which is active; keep it.
    Accept(ThemeStack),
}

pub(super) struct ThemePicker {
    purpose: Purpose,
    file: &'static FacesFile,
    entries: Vec<Entry>,
    query: String,
    input_cursor: usize,
    matches: Vec<usize>,
    selected: usize,
    /// The stack when the picker opened, which cancelling restores.
    origin: ThemeStack,
    /// The stack active now: the selection's.
    shown: ThemeStack,
}

impl SearchSelection for ThemePicker {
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

/// A theme's note: how many faces it sets, its syntax theme, and whether
/// it shows or hides emphasis markers.
fn faces_note(file: &FacesFile, name: &str) -> String {
    let theme = file.themes.get(name);
    let count = theme.map_or(0, |theme| theme.faces.len());
    let mut note = format!("sets {count} face{}", if count == 1 { "" } else { "s" });
    if let Some(syntax_theme) = theme.and_then(|theme| theme.settings.syntax_theme) {
        note.push_str(", syntax ");
        note.push_str(syntax_theme.name());
    }
    match theme.and_then(|theme| theme.settings.hide_emphasis_markers) {
        Some(true) => note.push_str(", hides markers"),
        Some(false) => note.push_str(", shows markers"),
        None => {}
    }
    note
}

impl ThemePicker {
    /// The picker for `purpose` over `file`'s themes, starting from the
    /// active stack `origin`. `None` when there is nothing to choose, with
    /// the reason to echo.
    pub(super) fn open(
        purpose: Purpose,
        file: &'static FacesFile,
        origin: ThemeStack,
    ) -> Result<Self, String> {
        let names = file.themes.keys();
        let entries: Vec<Entry> = match purpose {
            Purpose::Load => std::iter::once(Entry {
                theme: None,
                label: "default".to_owned(),
                note: if origin.base.is_none() {
                    "the built-in faces, current base".to_owned()
                } else {
                    "the built-in faces".to_owned()
                },
            })
            .chain(names.map(|name| {
                let mut note = faces_note(file, name);
                if origin.base.as_deref() == Some(name) {
                    note.push_str(", current base");
                } else if origin.contains(name) {
                    note.push_str(", enabled as an overlay");
                }
                Entry {
                    theme: Some(name.clone()),
                    label: name.clone(),
                    note,
                }
            }))
            .collect(),
            Purpose::Enable => names
                .filter(|name| !origin.contains(name))
                .map(|name| Entry {
                    theme: Some(name.clone()),
                    label: name.clone(),
                    note: faces_note(file, name),
                })
                .collect(),
            Purpose::Disable => origin
                .overlays
                .iter()
                .rev()
                .map(|name| Entry {
                    theme: Some(name.clone()),
                    label: name.clone(),
                    note: faces_note(file, name),
                })
                .collect(),
        };
        if entries.is_empty() {
            return Err(match purpose {
                Purpose::Load => unreachable!("load-theme always offers the default"),
                Purpose::Enable if file.themes.is_empty() => {
                    "No themes to enable: add [themes.NAME] to the faces file".to_owned()
                }
                Purpose::Enable => "Every theme is already enabled".to_owned(),
                Purpose::Disable => "No overlay themes are enabled".to_owned(),
            });
        }
        let selected = match purpose {
            Purpose::Load => entries
                .iter()
                .position(|entry| entry.theme == origin.base)
                .unwrap_or(0),
            Purpose::Enable | Purpose::Disable => 0,
        };
        let mut picker = Self {
            purpose,
            file,
            matches: (0..entries.len()).collect(),
            entries,
            query: String::new(),
            input_cursor: 0,
            selected,
            shown: origin.clone(),
            origin,
        };
        picker.preview();
        Ok(picker)
    }

    pub(super) fn rows(&self, height: usize) -> usize {
        super::window::ResponsivePolicy::candidate_rows(
            height,
            super::window::CandidateCapacity::Maximum(12),
        )
    }

    /// The stack choosing the selected entry gives; the opening stack when
    /// nothing matches.
    fn candidate(&self) -> ThemeStack {
        let Some(entry) = self
            .matches
            .get(self.selected)
            .map(|&index| &self.entries[index])
        else {
            return self.origin.clone();
        };
        match (self.purpose, entry.theme.as_deref()) {
            (Purpose::Load, base) => self.origin.with_base(base),
            (Purpose::Enable, Some(name)) => self.origin.enabled(name),
            (Purpose::Disable, Some(name)) => self.origin.disabled(name),
            (_, None) => self.origin.clone(),
        }
    }

    /// Makes the selection's stack the active theme, if it is not already.
    fn preview(&mut self) {
        let candidate = self.candidate();
        if candidate != self.shown {
            faces::activate_stack(self.file, &candidate);
            self.shown = candidate;
        }
    }

    fn refresh(&mut self) {
        let matcher = Orderless::new(&self.query);
        self.matches = self
            .entries
            .iter()
            .enumerate()
            .filter_map(|(index, entry)| {
                matcher
                    .matches(Candidate {
                        text: &entry.label,
                        annotation: Some(&entry.note),
                    })
                    .then_some(index)
            })
            .collect();
        self.selected = 0;
    }

    /// Leave room below the window for the picker in a frame `height` rows
    /// tall.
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

    fn clear_viewport(app: &mut App, source_view: &mut Option<SourceView>) {
        app.set_picker(None);
        if let Some(view) = source_view {
            view.set_picker(None);
        }
    }

    /// Restores the stack the picker opened with.
    fn restore(&mut self) {
        if self.shown != self.origin {
            faces::activate_stack(self.file, &self.origin);
            self.shown = self.origin.clone();
        }
    }

    /// Handles one input while the picker is open: the query, the
    /// selection (previewed at once), and closing.
    pub(super) fn handle(
        &mut self,
        input: Event,
        app: &mut App,
        source_view: &mut Option<SourceView>,
        screen_height: usize,
        presented_layout: FrameLayout,
    ) -> Action {
        let mut changed = false;
        match input {
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                if key.code == KeyCode::Esc
                    || key.modifiers == KeyModifiers::CONTROL && key.code == KeyCode::Char('g')
                {
                    self.restore();
                    Self::clear_viewport(app, source_view);
                    return Action::Cancel;
                }
                if key.code == KeyCode::Enter {
                    if self.matches.is_empty() {
                        return Action::Keep;
                    }
                    Self::clear_viewport(app, source_view);
                    return Action::Accept(self.shown.clone());
                }
                if let Some(last) = search_ui::selection_key_endpoint(key) {
                    changed = self.select_endpoint(last);
                } else if let Some(pages) = search_ui::page_key_direction(key) {
                    self.page(pages, self.rows(screen_height));
                    changed = true;
                } else if let Some(direction) = search_ui::selection_key_direction(key) {
                    self.step(direction, search_ui::selection_key_wrap(key));
                    changed = true;
                } else if source_view::edit_query(&mut self.query, &mut self.input_cursor, key)
                    == source_view::QueryEdit::Changed
                {
                    self.refresh();
                    changed = true;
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
                    view.resize(width as usize, height as usize);
                } else {
                    app.reflow(width as usize, height as usize);
                }
                changed = true;
            }
            _ => {}
        }
        if changed {
            self.preview();
            self.adjust_viewport(app, source_view, screen_height);
        }
        Action::Keep
    }

    pub(super) fn draw(&self, canvas: &mut Canvas, _screen: ScreenSize, layout: FrameLayout) {
        let panel = layout.panel;
        let width = panel.candidates.width;
        let rows = panel.candidates.height;
        let prompt = format!(
            "{SEARCH_PROMPT_STYLE}{}  {}:\x1b[0m ",
            selection_counter(self.selected, self.matches.len(), self.entries.len()),
            self.purpose.name(),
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
        let first = first_visible_match(self.matches.len(), self.selected, rows);
        let matcher = Orderless::new(&self.query);
        let label_width = self
            .entries
            .iter()
            .map(|entry| entry.label.chars().count())
            .max()
            .unwrap_or(0);
        let shown = self.matches[first..].iter().take(rows);
        for (display_row, &index) in shown.enumerate() {
            let entry = &self.entries[index];
            let label = format!(
                "{:<label_width$}  {}{}\x1b[0m",
                entry.label,
                faces::COMPLETIONS_ANNOTATIONS,
                entry.note
            );
            draw_result(
                canvas,
                display_row,
                &label,
                width.saturating_sub(1),
                first + display_row == self.selected,
                &matcher.ranges(&entry.label),
            );
        }
        let drawn = self.matches.len().saturating_sub(first).min(rows);
        draw_blank_results(
            canvas,
            0,
            drawn,
            rows,
            width.saturating_sub(1),
            self.matches.is_empty(),
        );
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

    use super::{Action, Purpose, ThemePicker};
    use crate::tui::faces::{self, FacesFile, ThemeStack};
    use crate::tui::App;
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
    use std::path::Path;

    const FILE: &str = r##"
[faces]
link = { fg = "#010101" }

[themes.cool]
syntax-theme = "Nord"
org-level-1 = { fg = "#0000ff" }
org-level-2 = { fg = "#0000aa" }

[themes.warm]
org-level-1 = { fg = "#ff0000" }

[themes.big-tags]
org-tag = { fg = "#00ff00", bold = true }
org-level-1 = { italic = true }
"##;

    fn file() -> &'static FacesFile {
        let (file, problems) = faces::parse_faces_file(FILE);
        assert!(problems.is_empty(), "{problems:?}");
        Box::leak(Box::new(file))
    }

    fn key(code: KeyCode) -> Event {
        Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn app() -> App {
        App::new("* Heading\n** Sub :tag:\n", Path::new("x.org"), 80, 24)
    }

    fn stack(base: Option<&str>, overlays: &[&str]) -> ThemeStack {
        ThemeStack {
            base: base.map(str::to_owned),
            overlays: overlays.iter().map(|name| (*name).to_owned()).collect(),
        }
    }

    fn heading_fg() -> Option<[u8; 3]> {
        faces::ORG_LEVEL_1.fg
    }

    fn syntax_theme() -> Option<&'static str> {
        faces::settings().syntax_theme.map(faces::SyntaxTheme::name)
    }

    #[test]
    fn panel_draw_and_mouse_use_their_explicit_layouts() {
        use crate::tui::{search_ui, window::CandidateCapacity};
        let text: String = (0..32)
            .map(|i| format!("[themes.t{i:02}]\norg-level-1 = {{ fg = \"#ff0000\" }}\n"))
            .collect();
        let (file, problems) = faces::parse_faces_file(&text);
        assert!(problems.is_empty(), "{problems:?}");
        let mut picker = ThemePicker::open(
            Purpose::Load,
            Box::leak(Box::new(file)),
            ThemeStack::default(),
        )
        .unwrap();
        let mut app = app();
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
                picker.draw(canvas, screen, layout);
            },
        );
    }

    #[test]
    fn notes_match_only_with_an_ampersand() {
        let file = file();
        let mut picker = ThemePicker::open(Purpose::Load, file, stack(None, &[])).unwrap();
        let labels = |picker: &ThemePicker| -> Vec<String> {
            picker
                .matches
                .iter()
                .map(|index| picker.entries[*index].label.clone())
                .collect()
        };
        // The note of "warm" reads "sets 1 face"; no theme is named "face".
        picker.query = "face".to_owned();
        picker.refresh();
        assert!(labels(&picker).is_empty());
        picker.query = "&1.face".to_owned();
        picker.refresh();
        assert_eq!(labels(&picker), ["warm"]);
        picker.query = "!warm ^c".to_owned();
        picker.refresh();
        assert_eq!(labels(&picker), ["cool"]);
        picker.query = "&nord".to_owned();
        picker.refresh();
        assert_eq!(labels(&picker), ["cool"]);
    }

    #[test]
    fn moving_the_selection_previews_each_theme_and_escape_restores() {
        use crate::tui::keymap::{Command, Keymap, Mode, Resolution};
        let file = file();
        let origin = stack(None, &[]);
        let before = faces::activate_stack(file, &origin);
        let mut app = app();
        let mut view = None;
        let mut picker = ThemePicker::open(Purpose::Load, file, origin.clone()).unwrap();
        picker.adjust_viewport(&mut app, &mut view, 24);
        // Opening selects the current base: nothing changes yet.
        assert_eq!(faces::generation(), before);
        let labels: Vec<_> = picker
            .entries
            .iter()
            .map(|entry| entry.label.as_str())
            .collect();
        assert_eq!(labels, ["default", "big-tags", "cool", "warm"]);

        // Down to cool: the shown document restyles on the next frame.
        picker.handle(key(KeyCode::Down), &mut app, &mut view, 24, test_layout(24));
        picker.handle(key(KeyCode::Down), &mut app, &mut view, 24, test_layout(24));
        assert_eq!(faces::stack(), stack(Some("cool"), &[]));
        assert_eq!(heading_fg(), Some([0, 0, 255]));
        assert_eq!(syntax_theme(), Some("Nord"));
        let cool = faces::generation();
        assert_ne!(cool, before);
        assert!(app.restyle());
        assert!(
            app.rows()[0].contains("38;2;0;0;255"),
            "{:?}",
            app.rows()[0]
        );
        // The file's own faces stay on top of every base.
        assert_eq!(faces::LINK.fg, Some([1, 1, 1]));

        picker.handle(key(KeyCode::Down), &mut app, &mut view, 24, test_layout(24));
        assert_eq!(heading_fg(), Some([255, 0, 0]));
        assert_eq!(
            syntax_theme(),
            None,
            "warm keeps the built-in syntax colours"
        );

        let mut keymap = Keymap::document_defaults();
        keymap.set_modes(
            &crate::mode::ORG_MODE,
            &[Mode::Minibuffer, Mode::ThemePicker],
            &[],
        );
        let last = picker.matches.len() - 1;
        let mut press_endpoint = |code, command| {
            assert_eq!(
                keymap.feed(KeyEvent::new(code, KeyModifiers::NONE)),
                Resolution::Command(command)
            );
            let Event::Key(key) = crate::tui::palette_event(command).unwrap() else {
                panic!("theme endpoint did not adapt to a key event");
            };
            picker.handle(Event::Key(key), &mut app, &mut view, 24, test_layout(24));
            picker.selected
        };
        assert_eq!(press_endpoint(KeyCode::Home, Command::SelectionStart), 0);
        assert_eq!(press_endpoint(KeyCode::End, Command::SelectionEnd), last);
        let generation = faces::generation();
        assert_eq!(press_endpoint(KeyCode::End, Command::SelectionEnd), last);
        assert_eq!(
            faces::generation(),
            generation,
            "an endpoint no-op does not preview"
        );

        // Esc restores exactly: the same table and generation as before.
        assert_eq!(
            picker.handle(key(KeyCode::Esc), &mut app, &mut view, 24, test_layout(24)),
            Action::Cancel
        );
        assert_eq!(faces::generation(), before);
        assert_eq!(faces::stack(), origin);
        assert_eq!(syntax_theme(), None);
        assert_eq!(app.picker_rows, None);
        assert!(app.restyle());
        assert!(!app.rows()[0].contains("38;2;255;0;0"));
        // Back to a table seen before: its generation again.
        assert_eq!(faces::activate_stack(file, &stack(Some("cool"), &[])), cool);
    }

    #[test]
    fn c_g_restores_and_return_keeps_the_previewed_stack() {
        let file = file();
        let origin = stack(Some("warm"), &["big-tags"]);
        let before = faces::activate_stack(file, &origin);
        let mut app = app();
        let mut view = None;
        let mut picker = ThemePicker::open(Purpose::Load, file, origin.clone()).unwrap();
        assert_eq!(picker.selected, 3, "the current base is selected");
        picker.handle(key(KeyCode::Up), &mut app, &mut view, 24, test_layout(24));
        assert_eq!(faces::stack(), stack(Some("cool"), &["big-tags"]));
        let ctrl_g = Event::Key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL));
        assert_eq!(
            picker.handle(ctrl_g, &mut app, &mut view, 24, test_layout(24)),
            Action::Cancel
        );
        assert_eq!(faces::generation(), before);

        // Typing narrows; the first match previews; RET keeps it.
        let mut picker = ThemePicker::open(Purpose::Load, file, origin).unwrap();
        for ch in "defa".chars() {
            picker.handle(
                key(KeyCode::Char(ch)),
                &mut app,
                &mut view,
                24,
                test_layout(24),
            );
        }
        assert_eq!(faces::stack(), stack(None, &["big-tags"]));
        // The overlay stays on the new base.
        assert!(faces::ORG_LEVEL_1.attrs & ov_render::Face::ITALIC != 0);
        assert_eq!(
            picker.handle(
                key(KeyCode::Enter),
                &mut app,
                &mut view,
                24,
                test_layout(24)
            ),
            Action::Accept(stack(None, &["big-tags"]))
        );
        assert_eq!(faces::stack(), stack(None, &["big-tags"]));

        // A query that matches nothing shows the opening stack; RET waits.
        let mut picker = ThemePicker::open(Purpose::Load, file, stack(None, &[])).unwrap();
        picker.handle(key(KeyCode::Down), &mut app, &mut view, 24, test_layout(24));
        for ch in "zzz".chars() {
            picker.handle(
                key(KeyCode::Char(ch)),
                &mut app,
                &mut view,
                24,
                test_layout(24),
            );
        }
        assert_eq!(faces::stack(), stack(None, &[]));
        assert_eq!(
            picker.handle(
                key(KeyCode::Enter),
                &mut app,
                &mut view,
                24,
                test_layout(24)
            ),
            Action::Keep
        );
    }

    #[test]
    fn enabling_a_theme_that_shows_markers_rewraps_the_document() {
        let (file, problems) =
            faces::parse_faces_file("[themes.show-markers]\nhide-emphasis-markers = false\n");
        assert!(problems.is_empty(), "{problems:?}");
        let file: &'static FacesFile = Box::leak(Box::new(file));
        faces::activate_stack(file, &stack(None, &[]));
        let source = "* A *bold* head\nSome *bold* and ~code~ words, then \
                      [[https://example.com][a link]] and =more= text.\n";
        let mut app = App::new(source, Path::new("m.org"), 40, 24);
        let mut view = None;
        // The link's hits cover its label's columns in the shown text, on
        // one row or wrapped over two.
        let link_aligned = |app: &App| {
            let label: Vec<String> = app
                .link_hits()
                .iter()
                .map(|hit| {
                    let row: Vec<char> = app.plain_rows()[hit.row].chars().collect();
                    row[hit.start..hit.end].iter().collect()
                })
                .collect();
            label.join(" ") == "a link"
        };
        let hidden_rows = app.plain_rows().clone();
        assert_eq!(
            hidden_rows[0].trim_end(),
            crate::render::with_bullets("{1} A bold head")
        );
        assert!(hidden_rows[1]
            .trim_start()
            .starts_with("Some bold and code words"));
        assert!(link_aligned(&app), "{:?}", app.plain_rows());
        assert!(!app.matches("bold and code").is_empty());
        assert!(app.matches("~code~").is_empty());

        // Enabling the overlay previews it: the next frame renders again,
        // wider, and search and links follow the shown text.
        let mut picker = ThemePicker::open(Purpose::Enable, file, faces::stack()).unwrap();
        assert_eq!(faces::stack(), stack(None, &["show-markers"]));
        assert!(!faces::settings().hides_emphasis_markers());
        assert!(picker.entries[0].note.contains("shows markers"));
        assert!(app.restyle());
        assert_eq!(
            app.plain_rows()[0].trim_end(),
            crate::render::with_bullets("{1} A *bold* head")
        );
        assert!(app.plain_rows()[1]
            .trim_start()
            .starts_with("Some *bold* and ~code~ words"));
        // The wider text wraps earlier: the link now starts a row's end.
        assert!(hidden_rows[1].contains("a link"), "{hidden_rows:?}");
        assert!(
            app.plain_rows()[1].ends_with(" a"),
            "{:?}",
            app.plain_rows()
        );
        assert!(link_aligned(&app), "{:?}", app.plain_rows());
        assert!(!app.matches("~code~").is_empty());

        // Esc hides them again, with the rows of before.
        assert_eq!(
            picker.handle(key(KeyCode::Esc), &mut app, &mut view, 24, test_layout(24)),
            Action::Cancel
        );
        assert!(app.restyle());
        assert_eq!(app.plain_rows(), hidden_rows);
        assert!(link_aligned(&app));
    }

    #[test]
    fn overlays_stack_in_order_and_unstack() {
        let file = file();
        faces::activate_stack(file, &stack(Some("cool"), &[]));
        let mut app = app();
        let mut view = None;
        // Enable offers the themes not in the stack and previews the first.
        let mut picker = ThemePicker::open(Purpose::Enable, file, faces::stack()).unwrap();
        let labels: Vec<_> = picker
            .entries
            .iter()
            .map(|entry| entry.label.as_str())
            .collect();
        assert_eq!(labels, ["big-tags", "warm"]);
        assert_eq!(faces::stack(), stack(Some("cool"), &["big-tags"]));
        // big-tags sets only italic on level 1: cool's colour shows through.
        assert_eq!(heading_fg(), Some([0, 0, 255]));
        assert_eq!(faces::ORG_TAG.fg, Some([0, 255, 0]));
        // An overlay without a syntax theme keeps the base's.
        assert_eq!(syntax_theme(), Some("Nord"));
        let Action::Accept(chosen) = picker.handle(
            key(KeyCode::Enter),
            &mut app,
            &mut view,
            24,
            test_layout(24),
        ) else {
            panic!("RET accepts");
        };
        assert_eq!(chosen, stack(Some("cool"), &["big-tags"]));

        // A second overlay goes on top and wins where both set a face.
        let mut picker = ThemePicker::open(Purpose::Enable, file, faces::stack()).unwrap();
        assert_eq!(picker.entries.len(), 1);
        picker.handle(
            key(KeyCode::Enter),
            &mut app,
            &mut view,
            24,
            test_layout(24),
        );
        assert_eq!(faces::stack(), stack(Some("cool"), &["big-tags", "warm"]));
        assert_eq!(heading_fg(), Some([255, 0, 0]));
        assert!(faces::ORG_LEVEL_1.attrs & ov_render::Face::ITALIC != 0);
        assert_eq!(
            ThemePicker::open(Purpose::Enable, file, faces::stack()).err(),
            Some("Every theme is already enabled".to_owned())
        );

        // Disable lists the overlays, top first; removing warm shows cool.
        let mut picker = ThemePicker::open(Purpose::Disable, file, faces::stack()).unwrap();
        let labels: Vec<_> = picker
            .entries
            .iter()
            .map(|entry| entry.label.as_str())
            .collect();
        assert_eq!(labels, ["warm", "big-tags"]);
        assert_eq!(heading_fg(), Some([0, 0, 255]));
        picker.handle(
            key(KeyCode::Enter),
            &mut app,
            &mut view,
            24,
            test_layout(24),
        );
        assert_eq!(faces::stack(), stack(Some("cool"), &["big-tags"]));

        // Loading a base keeps the overlays above it.
        let mut picker = ThemePicker::open(Purpose::Load, file, faces::stack()).unwrap();
        picker.handle(key(KeyCode::Down), &mut app, &mut view, 24, test_layout(24));
        assert_eq!(faces::stack(), stack(Some("warm"), &["big-tags"]));
        picker.handle(key(KeyCode::Esc), &mut app, &mut view, 24, test_layout(24));
        assert_eq!(faces::stack(), stack(Some("cool"), &["big-tags"]));

        let empty: &'static FacesFile = Box::leak(Box::default());
        assert!(ThemePicker::open(Purpose::Enable, empty, ThemeStack::default()).is_err());
        assert!(ThemePicker::open(Purpose::Disable, file, stack(Some("cool"), &[])).is_err());
    }

    #[test]
    fn the_chosen_stack_persists_and_comes_back() {
        let file = file();
        let dir = std::env::temp_dir().join(format!("ov-theme-state-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let faces_path = dir.join("faces.toml");
        let state = faces::state_path(&faces_path);
        assert_eq!(state, dir.join("faces.state.toml"));
        let chosen = stack(Some("warm"), &["big-tags", "cool"]);
        faces::write_state(&state, &chosen).unwrap();
        let text = std::fs::read_to_string(&state).unwrap();
        assert!(
            text.starts_with("# The themes org-view last chose"),
            "{text}"
        );
        assert_eq!(faces::parse_state(&text, file), (chosen, Vec::new()));
        // A theme the faces file lost is dropped and reported.
        let (restored, problems) =
            faces::parse_state("base = \"gone\"\noverlays = [\"cool\", \"x\"]\n", file);
        assert_eq!(restored, stack(None, &["cool"]));
        assert_eq!(
            problems,
            ["base: no theme named gone", "overlays: no theme named x"]
        );
        std::fs::remove_file(&state).unwrap();
        std::fs::remove_dir(&dir).unwrap();
    }

    /// How long a swap and the frame after it take: activate a stack,
    /// restyle the shown document and draw it, alternating two themes.
    /// `OV_THEME_FILE=FILE [OV_THEME_COLS=100] cargo test --release
    /// theme_swap_harness -- --ignored --nocapture`.
    #[test]
    #[ignore = "manual theme swap benchmark"]
    fn theme_swap_harness() {
        let path = std::env::var_os("OV_THEME_FILE").expect("OV_THEME_FILE names an Org file");
        let width = std::env::var("OV_THEME_COLS")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(100);
        let text = std::fs::read_to_string(&path).unwrap();
        let file = file();
        let mut app = App::new(&text, Path::new(&path), width, 30);
        let mut canvas = crate::tui::canvas::Canvas::new(width, 30);
        let mut times = Vec::new();
        for round in 0..20 {
            let theme = if round % 2 == 0 { "cool" } else { "warm" };
            let started = std::time::Instant::now();
            faces::activate_stack(file, &stack(Some(theme), &[]));
            assert!(app.restyle());
            canvas.begin_frame(width, 30);
            app.draw(&mut canvas).unwrap();
            times.push(started.elapsed());
        }
        times.sort();
        eprintln!(
            "file={} bytes={} cols={width} swap+restyle+draw p50={:?} p95={:?} max={:?}",
            path.to_string_lossy(),
            text.len(),
            times[times.len() / 2],
            times[times.len() * 95 / 100],
            times[times.len() - 1]
        );
    }

    #[test]
    fn after_the_choice_the_frame_reads_only_the_flat_table() {
        let file = file();
        let mut picker = ThemePicker::open(Purpose::Load, file, stack(None, &[])).unwrap();
        let mut app = app();
        let mut view = None;
        picker.handle(key(KeyCode::Down), &mut app, &mut view, 24, test_layout(24));
        picker.handle(
            key(KeyCode::Enter),
            &mut app,
            &mut view,
            24,
            test_layout(24),
        );
        assert!(app.restyle());
        // With the stack chosen, reading faces allocates nothing and a
        // frame's restyle check is one comparison.
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..1000 {
                std::hint::black_box(faces::ORG_LEVEL_1.ansi);
                std::hint::black_box(faces::LINK.fg);
                assert!(!app.restyle());
            }
        });
        assert_eq!(allocations, 0);
    }
}
