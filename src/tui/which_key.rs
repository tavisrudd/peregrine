//! Frame-owned pending-key menu. Choices come only from the keymap resolver;
//! the panel covers painted cells while preserving the window's viewport.

use super::{
    canvas::{Canvas, Rect},
    faces,
    keymap::{Command, Keymap},
    window::{PrefixMenuFit, ResponsivePolicy, WindowRef},
};
use crate::command_name::NameDisplay;
use unicode_width::UnicodeWidthStr;

struct Choice {
    key: String,
    command: String,
    help: &'static str,
    prefix: bool,
    key_cells: usize,
    command_cells: usize,
}

#[derive(Default)]
pub(super) struct Menu {
    generation: u64,
    theme: u64,
    owner: Option<WindowRef>,
    width: usize,
    height: usize,
    bottom: usize,
    prefix: String,
    entries: Vec<Choice>,
    page: usize,
    help: bool,
    fit: PrefixMenuFit,
    footer: String,
    rect: Option<Rect>,
}

impl Menu {
    pub(super) fn refresh(
        &mut self,
        keymap: &Keymap,
        owner: WindowRef,
        size: super::ScreenSize,
        bottom: usize,
        visible: bool,
    ) -> Option<Rect> {
        if !visible || bottom == 0 || size.width == 0 {
            self.rect = None;
            return None;
        }
        let generation = keymap.which_key_generation();
        let theme = faces::generation();
        let changed = self.generation != generation
            || self.owner != Some(owner)
            || self.width != size.width
            || self.height != size.height
            || self.bottom != bottom
            || self.theme != theme
            || self.rect.is_none();
        if changed {
            let Some(choices) = keymap.which_key_choices() else {
                self.rect = None;
                return None;
            };
            self.generation = generation;
            self.theme = theme;
            self.owner = Some(owner);
            self.width = size.width;
            self.height = size.height;
            self.bottom = bottom;
            self.prefix = choices.prefix;
            self.entries.clear();
            self.entries.reserve(choices.entries.len());
            for choice in choices.entries {
                let (command, help, prefix) = match choice.command {
                    Some(command) => (
                        command.identity().render(NameDisplay::Qualified),
                        command.doc(),
                        false,
                    ),
                    None => ("+prefix".to_owned(), "Continue the key sequence.", true),
                };
                self.entries.push(Choice {
                    key_cells: UnicodeWidthStr::width(choice.key.as_str()),
                    command_cells: UnicodeWidthStr::width(command.as_str()),
                    key: choice.key,
                    command,
                    help,
                    prefix,
                });
            }
            self.page = 0;
            self.help = false;
        }
        if self.entries.is_empty() {
            self.rect = None;
            return None;
        }
        if changed {
            self.fit = ResponsivePolicy::prefix_menu_fit(
                size.width,
                bottom,
                self.entries
                    .iter()
                    .map(|entry| (entry.key_cells, entry.command_cells)),
            );
            let height = self.fit.rows.min(bottom);
            self.rect = Some(Rect {
                x: 0,
                y: bottom - height,
                width: size.width,
                height,
            });
            self.rebuild_footer();
        }
        self.rect
    }

    fn pages(&self) -> usize {
        self.entries
            .len()
            .div_ceil(self.fit.rows.saturating_mul(self.fit.columns).max(1))
            .max(1)
    }

    fn rebuild_footer(&mut self) {
        self.page = self.page.min(self.pages() - 1);
        self.footer.clear();
        use std::fmt::Write;
        let _ = write!(
            self.footer,
            "{} →  {}/{}  PgUp/PgDn page  C-h help",
            self.prefix,
            self.page + 1,
            self.pages()
        );
    }

    pub(super) fn command(&mut self, command: Command) -> bool {
        if self.rect.is_none() {
            return false;
        }
        match command {
            Command::WhichKeyPreviousPage => self.page = self.page.saturating_sub(1),
            Command::WhichKeyNextPage => self.page = (self.page + 1).min(self.pages() - 1),
            Command::WhichKeyHelp => self.help = !self.help,
            _ => return false,
        }
        self.rebuild_footer();
        true
    }

    pub(super) fn footer(&self) -> Option<&str> {
        self.rect.map(|_| self.footer.as_str())
    }

    pub(super) fn paint(&self, canvas: &mut Canvas) {
        let Some(rect) = self.rect else {
            return;
        };
        let mut panel = canvas.region(rect);
        for row in 0..rect.height {
            panel.clear_row(row);
        }
        let start = self.page * self.fit.rows * self.fit.columns;
        for (offset, entry) in self
            .entries
            .iter()
            .skip(start)
            .take(self.fit.rows * self.fit.columns)
            .enumerate()
        {
            let x = offset / self.fit.rows * self.fit.column_width;
            let y = offset % self.fit.rows;
            let budget = self.fit.column_width.saturating_sub(1);
            if budget == 0 {
                continue;
            }
            panel.text_face(
                y,
                x,
                &entry.key,
                self.fit.key_width.min(budget),
                &faces::WHICH_KEY_KEY,
            );
            let key_end = x + self.fit.key_width;
            let name_x = panel.text_face(
                y,
                key_end,
                ": ",
                x.saturating_add(budget).saturating_sub(key_end),
                &faces::WHICH_KEY_KEY,
            );
            if name_x < x + budget {
                let label = if self.help {
                    entry.help
                } else {
                    &entry.command
                };
                let face = if entry.prefix {
                    &faces::WHICH_KEY_PREFIX
                } else {
                    &faces::WHICH_KEY_COMMAND
                };
                panel.text_face(y, name_x, label, x + budget - name_x, face);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mode::ORG_MODE;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn many_choices() -> Keymap {
        let mut map = Keymap::document_defaults();
        for letter in 'a'..='z' {
            if letter == 'a' {
                continue;
            }
            map.bind_kbd(&format!("x {letter}"), Command::ShowLog)
                .unwrap();
        }
        map.bind_kbd("x a q", Command::ShowLog).unwrap();
        map.set_modes(&ORG_MODE, &[], &[]);
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE)),
            super::super::keymap::Resolution::Prefix
        );
        map
    }

    #[test]
    fn phone_pages_and_help_keep_the_pending_prefix() {
        let mut map = many_choices();
        let mut menu = Menu::default();
        let size = super::super::ScreenSize {
            width: 54,
            height: 20,
        };
        let rect = menu
            .refresh(&map, WindowRef::PRIMARY, size, 19, true)
            .unwrap();
        assert!(rect.height > 1 && rect.height < 19);
        let mut canvas = Canvas::new(54, 20);
        menu.paint(&mut canvas);
        assert!((rect.y..rect.y + rect.height).any(|row| canvas.row_text(row).contains("core/")));
        assert!(menu.footer().unwrap().contains("1/"));
        assert!(menu.command(Command::WhichKeyNextPage));
        assert!(menu.footer().unwrap().contains("2/"));
        menu.paint(&mut canvas);
        assert!(canvas.row_text(rect.y).contains(':'));
        assert!(menu.command(Command::WhichKeyHelp));
        menu.paint(&mut canvas);
        assert!((rect.y..rect.y + rect.height).any(|row| canvas.row_text(row).contains("Show")));
        assert!(map.which_key_choices().is_some());
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE)),
            super::super::keymap::Resolution::Prefix
        );
        menu.refresh(&map, WindowRef::PRIMARY, size, 19, true)
            .unwrap();
        assert!(menu.footer().unwrap().starts_with("x a →"));
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE)),
            super::super::keymap::Resolution::Command(Command::ShowLog)
        );
    }

    #[test]
    fn warm_menu_paint_and_cache_lookup_allocate_nothing() {
        let map = many_choices();
        let mut menu = Menu::default();
        let size = super::super::ScreenSize {
            width: 100,
            height: 30,
        };
        menu.refresh(&map, WindowRef::PRIMARY, size, 29, true)
            .unwrap();
        let mut canvas = Canvas::new(100, 30);
        canvas.begin_frame(100, 30);
        menu.paint(&mut canvas);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..20 {
                canvas.begin_frame(100, 30);
                menu.refresh(&map, WindowRef::PRIMARY, size, 29, true);
                menu.paint(&mut canvas);
                let _ = map.which_key_control(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE));
            }
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn owner_generation_and_size_changes_reset_paging_cache() {
        let mut map = many_choices();
        let mut menu = Menu::default();
        let size = super::super::ScreenSize {
            width: 54,
            height: 8,
        };
        menu.refresh(&map, WindowRef::PRIMARY, size, 7, true)
            .unwrap();
        menu.command(Command::WhichKeyNextPage);
        menu.command(Command::WhichKeyHelp);
        assert_eq!(menu.page, 1);
        assert!(menu.help);
        // A warm frame retains the page and its formatted footer verbatim.
        let footer = menu.footer().unwrap().as_ptr();
        menu.refresh(&map, WindowRef::PRIMARY, size, 7, true);
        assert_eq!(menu.page, 1);
        assert_eq!(menu.footer().unwrap().as_ptr(), footer);
        let other = WindowRef {
            frame: super::super::window::FrameId(1),
            window: WindowRef::PRIMARY.window,
        };
        menu.refresh(&map, other, size, 7, true);
        assert_eq!(menu.page, 0);
        assert!(!menu.help);
        menu.command(Command::WhichKeyNextPage);
        let wider = super::super::ScreenSize {
            width: 100,
            height: 8,
        };
        menu.refresh(&map, other, wider, 7, true);
        assert_eq!(menu.page, 0);
        menu.command(Command::WhichKeyNextPage);
        map.bind_kbd("x 9", Command::ShowLog).unwrap();
        menu.refresh(&map, other, wider, 7, true);
        assert_eq!(menu.page, 0);
    }

    #[test]
    fn unicode_keys_keep_colons_aligned_within_narrow_cells() {
        let mut menu = Menu::default();
        menu.entries = vec![
            Choice {
                key: "界".to_owned(),
                command: "core/first".to_owned(),
                help: "First.",
                prefix: false,
                key_cells: 2,
                command_cells: 10,
            },
            Choice {
                key: "a".to_owned(),
                command: "core/second".to_owned(),
                help: "Second.",
                prefix: false,
                key_cells: 1,
                command_cells: 11,
            },
        ];
        menu.fit = ResponsivePolicy::prefix_menu_fit(
            24,
            8,
            menu.entries
                .iter()
                .map(|entry| (entry.key_cells, entry.command_cells)),
        );
        menu.rect = Some(Rect {
            x: 0,
            y: 0,
            width: 24,
            height: 2,
        });
        let mut canvas = Canvas::new(24, 2);
        menu.paint(&mut canvas);
        let first = canvas.row_text(0);
        let second = canvas.row_text(1);
        let colon_cell = |row: &str| UnicodeWidthStr::width(&row[..row.find(':').unwrap()]);
        assert_eq!(colon_cell(&first), colon_cell(&second));
        assert!(first.starts_with("界"));
        assert!(second.starts_with('a'));
        assert!(UnicodeWidthStr::width(first.as_str()) <= 24);
        assert!(UnicodeWidthStr::width(second.as_str()) <= 24);
    }
}
