//! Buffer-local wrapping policy and its generic commands. Line breaking and
//! viewport geometry live in their own projection modules.
use super::{keymap::Command, line_layout::WrapOptions, navigation::Navigation};
use std::sync::{
    Arc,
    atomic::{AtomicU8, Ordering},
};

/// The user-facing module selection. Each active style supplies its complete
/// layout policy; implementation details remain private to that module.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub(super) enum Style {
    Off = 1,
    #[default]
    Indented = 2,
    Character = 3,
}
impl Style {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Indented => "indented",
            Self::Character => "character",
        }
    }

    fn from_code(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::Off),
            2 => Some(Self::Indented),
            3 => Some(Self::Character),
            _ => None,
        }
    }

    fn options(self) -> WrapOptions {
        match self {
            Self::Indented => WrapOptions::default(),
            Self::Character | Self::Off => WrapOptions::CHARACTER,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Defaults {
    pub(super) style: Style,
}

struct State {
    defaults: Defaults,
    /// Zero inherits the default; other values encode a Style.
    local: AtomicU8,
    previous: AtomicU8,
}

/// Every window of an interpretation shares this policy. Defaults are supplied
/// explicitly when a new provider enters the session, before it is shared.
#[derive(Clone)]
pub(super) struct Settings(Arc<State>);
impl Default for Settings {
    fn default() -> Self {
        Self::new(Defaults::default(), None)
    }
}
impl Settings {
    fn new(defaults: Defaults, local: Option<Style>) -> Self {
        let active = local.unwrap_or(defaults.style);
        Self(Arc::new(State {
            defaults,
            local: AtomicU8::new(local.map_or_default(|style| style as u8)),
            previous: AtomicU8::new(if active == Style::Off {
                Style::Indented
            } else {
                active
            } as u8),
        }))
    }

    pub(super) fn style(&self) -> Style {
        self.local().unwrap_or(self.0.defaults.style)
    }

    pub(super) fn effective(&self) -> bool {
        self.style() != Style::Off
    }

    pub(super) fn options(&self) -> WrapOptions {
        self.style().options()
    }

    pub(super) fn local(&self) -> Option<Style> {
        Style::from_code(self.0.local.load(Ordering::Relaxed))
    }

    pub(super) fn set_style(&self, style: Style) {
        if style != Style::Off {
            self.0.previous.store(style as u8, Ordering::Relaxed);
        } else if self.style() != Style::Off {
            self.0.previous.store(self.style() as u8, Ordering::Relaxed);
        }
        self.0.local.store(style as u8, Ordering::Relaxed);
    }

    pub(super) fn toggle(&self) {
        let next = if self.effective() {
            Style::Off
        } else {
            Style::from_code(self.0.previous.load(Ordering::Relaxed)).unwrap_or_default()
        };
        self.set_style(next);
    }

    pub(super) fn reset(&self) {
        self.0.local.store(0, Ordering::Relaxed);
    }

    /// Set a newly admitted provider's session default without losing a local
    /// override retained through reload. Existing shared providers never change.
    pub(super) fn configure(&mut self, defaults: Defaults) -> bool {
        if self.0.defaults == defaults {
            return false;
        }
        let previous = self.0.previous.load(Ordering::Relaxed);
        *self = Self::new(defaults, self.local());
        self.0.previous.store(previous, Ordering::Relaxed);
        true
    }

    pub(super) fn shares_storage(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// The owner supplies its shared policy and reconciles its projection. All
/// command semantics stay here, independently of syntax or major mode.
pub(super) trait LineWrapOwner {
    fn line_wrap_settings(&self) -> &Settings;
    fn line_wrap_settings_mut(&mut self) -> &mut Settings;
    fn reconcile_line_wrap(&mut self);

    fn configure_line_wrap(&mut self, defaults: Defaults) {
        if self.line_wrap_settings_mut().configure(defaults) {
            self.reconcile_line_wrap();
        }
    }
}

impl super::App {
    /// Carry session policy to existing and lazily created auxiliary previews.
    pub(super) fn configure_source_layout(&mut self, defaults: Defaults) {
        self.source_layout = defaults;
        if let Some(entries) = &mut self.entries {
            entries.set_source_layout(defaults);
        }
        if let Some(companion) = &mut self.link_preview {
            companion.set_source_layout(defaults);
        }
    }
}

pub(super) fn dispatch(nav: &mut Navigation, command: Command) {
    let Some(view) = nav.source_view.as_mut() else {
        return;
    };
    if !view
        .buffer
        .major_mode()
        .row_projection()
        .configurable_wrap()
    {
        return;
    }
    match command {
        Command::ToggleLineWrap => view.line_wrap_settings().toggle(),
        Command::LineWrapReset => view.line_wrap_settings().reset(),
        _ => return,
    }
    view.reconcile_line_wrap();
    let style = view.line_wrap_settings().style();
    let inherited = view.line_wrap_settings().local().is_none();
    nav.echo(format!(
        "Line wrapping {}{}",
        style.name(),
        if inherited {
            " (global default)"
        } else {
            " (buffer local)"
        }
    ));
}

#[cfg(test)]
mod tests;
