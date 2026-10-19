//! The theme picker: `M-x load-theme`, `enable-theme` and `disable-theme`,
//! a client of the shared choice list (`choice_list.rs`). Moving the
//! selection makes the stack it would give the active theme
//! (`faces::activate_stack`), so the interface and the buffer on screen
//! recolour on the next frame; Esc or `C-g` activates the stack the picker
//! opened with again, and RET keeps the one shown and saves it for the next
//! start. Once chosen, frames read the one flat face table as with a fixed
//! theme.
//!
//! Restoring means activating the earlier stack, whose table is interned
//! and comes back with its own generation.

use super::choice_list::{Choice, ChoiceClient, ChoiceEffects, ChoiceList};
use super::faces::{self, FacesFile, ThemeStack};
use super::ViewCommand;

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
}

/// A stack as the echo area names it: `cool + big-tags`, or `default`.
pub(super) fn stack_label(stack: &ThemeStack) -> String {
    std::iter::once(stack.base.as_deref().unwrap_or("default"))
        .chain(stack.overlays.iter().map(String::as_str))
        .collect::<Vec<_>>()
        .join(" + ")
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

/// The picker's side of the choice list: which theme each entry names and
/// the stacks it previews and restores.
struct ThemeChoices {
    purpose: Purpose,
    file: &'static FacesFile,
    /// Each entry's theme; `None` is the built-in default (`load-theme`
    /// only).
    themes: Vec<Option<String>>,
    /// The stack when the picker opened, which cancelling restores.
    origin: ThemeStack,
    /// The stack active now: the selection's.
    shown: ThemeStack,
}

impl ThemeChoices {
    /// The stack choosing `entry` gives; the opening stack when nothing
    /// matches.
    fn candidate(&self, entry: Option<usize>) -> ThemeStack {
        let Some(theme) = entry.map(|entry| self.themes[entry].as_deref()) else {
            return self.origin.clone();
        };
        match (self.purpose, theme) {
            (Purpose::Load, base) => self.origin.with_base(base),
            (Purpose::Enable, Some(name)) => self.origin.enabled(name),
            (Purpose::Disable, Some(name)) => self.origin.disabled(name),
            (_, None) => self.origin.clone(),
        }
    }
}

impl ChoiceClient for ThemeChoices {
    fn command(&self) -> ViewCommand {
        self.purpose.command()
    }

    /// Makes the selection's stack the active theme, if it is not already.
    fn selected(&mut self, entry: Option<usize>) {
        let candidate = self.candidate(entry);
        if candidate != self.shown {
            faces::activate_stack(self.file, &candidate);
            self.shown = candidate;
        }
    }

    /// Restores the stack the picker opened with.
    fn cancelled(&mut self) {
        if self.shown != self.origin {
            faces::activate_stack(self.file, &self.origin);
            self.shown = self.origin.clone();
        }
    }

    /// Keeps the shown stack, the entry's, and saves it for the next start.
    fn accept(&mut self, _entry: usize, effects: &mut ChoiceEffects<'_>) {
        let label = stack_label(&self.shown);
        match faces::save_stack(&self.shown) {
            Ok(_) => effects.navigation.echo(format!("Theme: {label}")),
            Err(problem) => {
                let warning = format!("Theme {label} not kept for the next start: {problem}");
                effects.messages.push_warning(warning.clone());
                effects.navigation.echo(warning);
            }
        }
    }
}

/// The picker for `purpose` over `file`'s themes, starting from the active
/// stack `origin`. `Err` when there is nothing to choose, with the reason to
/// echo.
pub(super) fn open(
    purpose: Purpose,
    file: &'static FacesFile,
    origin: ThemeStack,
) -> Result<ChoiceList, String> {
    let names = file.themes.keys();
    let entries: Vec<(Option<String>, Choice)> = match purpose {
        Purpose::Load => std::iter::once((
            None,
            Choice {
                label: "default".to_owned(),
                note: if origin.base.is_none() {
                    "the built-in faces, current base".to_owned()
                } else {
                    "the built-in faces".to_owned()
                },
            },
        ))
        .chain(names.map(|name| {
            let mut note = faces_note(file, name);
            if origin.base.as_deref() == Some(name) {
                note.push_str(", current base");
            } else if origin.contains(name) {
                note.push_str(", enabled as an overlay");
            }
            (
                Some(name.clone()),
                Choice {
                    label: name.clone(),
                    note,
                },
            )
        }))
        .collect(),
        Purpose::Enable => names
            .filter(|name| !origin.contains(name))
            .map(|name| theme_entry(file, name))
            .collect(),
        Purpose::Disable => origin
            .overlays
            .iter()
            .rev()
            .map(|name| theme_entry(file, name))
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
            .position(|(theme, _)| *theme == origin.base)
            .unwrap_or(0),
        Purpose::Enable | Purpose::Disable => 0,
    };
    let (themes, choices) = entries.into_iter().unzip();
    let client = ThemeChoices {
        purpose,
        file,
        themes,
        shown: origin.clone(),
        origin,
    };
    Ok(ChoiceList::open(Box::new(client), choices, selected))
}

fn theme_entry(file: &FacesFile, name: &str) -> (Option<String>, Choice) {
    (
        Some(name.to_owned()),
        Choice {
            label: name.to_owned(),
            note: faces_note(file, name),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::{open, Purpose};
    use crate::tui::choice_list::{
        tests::{key, test_layout},
        Action,
    };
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
    fn notes_match_only_with_an_ampersand() {
        let file = file();
        let mut picker = open(Purpose::Load, file, stack(None, &[])).unwrap();
        // The note of "warm" reads "sets 1 face"; no theme is named "face".
        picker.set_query("face");
        assert!(picker.matched_labels().is_empty());
        picker.set_query("&1.face");
        assert_eq!(picker.matched_labels(), ["warm"]);
        picker.set_query("!warm ^c");
        assert_eq!(picker.matched_labels(), ["cool"]);
        picker.set_query("&nord");
        assert_eq!(picker.matched_labels(), ["cool"]);
    }

    #[test]
    fn moving_the_selection_previews_each_theme_and_escape_restores() {
        use crate::tui::keymap::{Command, Keymap, Mode, Resolution};
        let file = file();
        let origin = stack(None, &[]);
        let before = faces::activate_stack(file, &origin);
        let mut app = app();
        let mut view = None;
        let mut picker = open(Purpose::Load, file, origin.clone()).unwrap();
        picker.adjust_viewport(&mut app, &mut view, 24);
        // Opening selects the current base: nothing changes yet.
        assert_eq!(faces::generation(), before);
        let labels: Vec<_> = picker.entries().map(|(label, _)| label).collect();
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
            &[Mode::Minibuffer, Mode::ChoiceList],
            &[],
        );
        let last = picker.matched_labels().len() - 1;
        let mut press_endpoint = |code, command| {
            assert_eq!(
                keymap.feed(KeyEvent::new(code, KeyModifiers::NONE)),
                Resolution::Command(command)
            );
            let key = KeyEvent::new(code, KeyModifiers::NONE);
            picker.handle(Event::Key(key), &mut app, &mut view, 24, test_layout(24));
            picker.selected()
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
        let mut picker = open(Purpose::Load, file, origin.clone()).unwrap();
        assert_eq!(picker.selected(), 3, "the current base is selected");
        picker.handle(key(KeyCode::Up), &mut app, &mut view, 24, test_layout(24));
        assert_eq!(faces::stack(), stack(Some("cool"), &["big-tags"]));
        let ctrl_g = Event::Key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL));
        assert_eq!(
            picker.handle(ctrl_g, &mut app, &mut view, 24, test_layout(24)),
            Action::Cancel
        );
        assert_eq!(faces::generation(), before);

        // Typing narrows; the first match previews; RET keeps it.
        let mut picker = open(Purpose::Load, file, origin).unwrap();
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
            Action::Accept(0)
        );
        assert_eq!(faces::stack(), stack(None, &["big-tags"]));

        // A query that matches nothing shows the opening stack; RET waits.
        let mut picker = open(Purpose::Load, file, stack(None, &[])).unwrap();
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
        let mut picker = open(Purpose::Enable, file, faces::stack()).unwrap();
        assert_eq!(faces::stack(), stack(None, &["show-markers"]));
        assert!(!faces::settings().hides_emphasis_markers());
        assert!(picker.entries().next().unwrap().1.contains("shows markers"));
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
        let mut picker = open(Purpose::Enable, file, faces::stack()).unwrap();
        let labels: Vec<_> = picker.entries().map(|(label, _)| label).collect();
        assert_eq!(labels, ["big-tags", "warm"]);
        assert_eq!(faces::stack(), stack(Some("cool"), &["big-tags"]));
        // big-tags sets only italic on level 1: cool's colour shows through.
        assert_eq!(heading_fg(), Some([0, 0, 255]));
        assert_eq!(faces::ORG_TAG.fg, Some([0, 255, 0]));
        // An overlay without a syntax theme keeps the base's.
        assert_eq!(syntax_theme(), Some("Nord"));
        assert_eq!(
            picker.handle(
                key(KeyCode::Enter),
                &mut app,
                &mut view,
                24,
                test_layout(24),
            ),
            Action::Accept(0)
        );
        assert_eq!(faces::stack(), stack(Some("cool"), &["big-tags"]));

        // A second overlay goes on top and wins where both set a face.
        let mut picker = open(Purpose::Enable, file, faces::stack()).unwrap();
        assert_eq!(picker.entries().count(), 1);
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
            open(Purpose::Enable, file, faces::stack()).err(),
            Some("Every theme is already enabled".to_owned())
        );

        // Disable lists the overlays, top first; removing warm shows cool.
        let mut picker = open(Purpose::Disable, file, faces::stack()).unwrap();
        let labels: Vec<_> = picker.entries().map(|(label, _)| label).collect();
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
        let mut picker = open(Purpose::Load, file, faces::stack()).unwrap();
        picker.handle(key(KeyCode::Down), &mut app, &mut view, 24, test_layout(24));
        assert_eq!(faces::stack(), stack(Some("warm"), &["big-tags"]));
        picker.handle(key(KeyCode::Esc), &mut app, &mut view, 24, test_layout(24));
        assert_eq!(faces::stack(), stack(Some("cool"), &["big-tags"]));

        let empty: &'static FacesFile = Box::leak(Box::default());
        assert!(open(Purpose::Enable, empty, ThemeStack::default()).is_err());
        assert!(open(Purpose::Disable, file, stack(Some("cool"), &[])).is_err());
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
        let mut picker = open(Purpose::Load, file, stack(None, &[])).unwrap();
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
