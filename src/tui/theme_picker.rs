//! The theme picker: `M-x load-theme`, `enable-theme` and `disable-theme`,
//! a client of the shared choice list (`choice_list.rs`). Moving the
//! selection makes the stack it would give the active theme
//! (`theme::activate_stack`), so the interface and the buffer on screen
//! recolour on the next frame; Esc or `C-g` activates the stack the picker
//! opened with again, and RET keeps the one shown and saves it for the next
//! start. Once chosen, frames read the one flat face table as with a fixed
//! theme.
//!
//! Restoring means activating the earlier stack, whose table is interned
//! and comes back with its own generation.

use super::ViewCommand;
use super::choice_list::{Choice, ChoiceClient, ChoiceEffects, ChoiceList};
use super::theme::{self, FacesFile, ThemeStack};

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
    let count = theme.map_or_default(|theme| theme.faces.len());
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
            theme::activate_stack(self.file, &candidate);
            self.shown = candidate;
        }
    }

    /// Restores the stack the picker opened with.
    fn cancelled(&mut self) {
        if self.shown != self.origin {
            theme::activate_stack(self.file, &self.origin);
            self.shown = self.origin.clone();
        }
    }

    /// Keeps the shown stack, the entry's, and saves it for the next start.
    fn accept(&mut self, _entry: usize, effects: &mut ChoiceEffects<'_>) {
        let label = stack_label(&self.shown);
        match theme::save_stack(&self.shown) {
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
mod tests;
