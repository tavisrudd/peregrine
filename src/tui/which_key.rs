//! Frame-owned pending-key menu. Choices come only from the keymap resolver;
//! the panel covers painted cells while preserving the window's viewport.

use super::{
    canvas::{Canvas, Rect},
    keymap::{Command, Keymap},
    window::{PrefixMenuFit, ResponsivePolicy, WindowRef},
};

use crate::command_name::NameDisplay;
use crate::faces;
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
mod tests;
