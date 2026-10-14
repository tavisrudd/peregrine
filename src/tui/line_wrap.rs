//! Buffer-local wrapping policy and its generic commands. Line breaking and
//! viewport geometry live in their own projection modules.
use super::{keymap::Command, line_layout::WrapOptions, navigation::Navigation};
use std::sync::{
    atomic::{AtomicU8, Ordering},
    Arc,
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
            local: AtomicU8::new(local.map_or(0, |style| style as u8)),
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
    if !view.buffer.major_mode.row_projection().configurable_wrap() {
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
mod tests {
    use super::*;

    #[test]
    fn commands_are_named_and_follow_the_mode_projection_capability() {
        use crate::command_name::NameDisplay;
        use crate::mode::{
            FUNDAMENTAL_MODE, LOG_MODE, MARKDOWN_MODE, ORG_MODE, RUST_MODE, YAML_MODE,
        };
        use crate::tui::keymap::CommandContext;
        for (command, name) in [
            (Command::ToggleLineWrap, "core/toggle-line-wrap"),
            (Command::LineWrapReset, "core/line-wrap-reset"),
        ] {
            assert!(Command::named().any(|candidate| candidate == command));
            assert_eq!(command.identity().render(NameDisplay::Qualified), name);
            for mode in [&FUNDAMENTAL_MODE, &RUST_MODE, &YAML_MODE] {
                let mut context = CommandContext::for_mode(mode);
                assert!(command.available(&context), "{mode:?}");
                context.window_input = false;
                assert!(!command.available(&context));
            }
            for mode in [&LOG_MODE, &ORG_MODE, &MARKDOWN_MODE] {
                assert!(
                    !command.available(&CommandContext::for_mode(mode)),
                    "{mode:?}"
                );
            }
        }
    }

    #[test]
    fn commands_share_the_buffer_override_and_preserve_it_through_reload() {
        use crate::mode::FUNDAMENTAL_MODE;
        use crate::tui::{navigation::Visit, App, FileLink, SourceView};
        let scratch = crate::test_fixtures::FixtureDir::new(&[(
            "wide.txt",
            b"alpha beta gamma delta epsilon zeta eta theta iota kappa\n",
        )]);
        let path = scratch.path().join("wide.txt");
        let mut nav = Navigation::new(App::placeholder(&path, 30, 12), None, false, path.clone());
        nav.source_layout = Defaults { style: Style::Off };
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        let mut source = SourceView::open_in_mode(&link, &FUNDAMENTAL_MODE, 30, 12).unwrap();
        source
            .wait_for_first_viewport(&crate::worker::WorkerPermit::for_test())
            .unwrap();
        nav.install_initial_source(source);
        let peer = nav.source_view.as_ref().unwrap().attached_view(20, 12);
        assert!(!peer.buffer.line_wrap.effective());
        dispatch(&mut nav, Command::ToggleLineWrap);
        assert_eq!(peer.buffer.line_wrap.local(), Some(Style::Indented));
        assert!(peer.buffer.line_wrap.effective());
        let mark = nav.source_view.as_ref().unwrap().mark();
        std::fs::write(
            &path,
            "alpha beta gamma delta epsilon zeta eta theta iota kappa\nsecond line\n",
        )
        .unwrap();
        let Some(Visit::Pending(pending)) = nav.reload(30, 12) else {
            panic!("reload");
        };
        let opened = pending.job.wait_result().unwrap();
        assert!(nav.finish_reload(*pending.reload.unwrap(), opened));
        let restored = nav.source_view.as_ref().unwrap();
        assert_eq!(restored.buffer.line_wrap.local(), Some(Style::Indented));
        assert!(restored
            .buffer
            .line_wrap
            .shares_storage(&peer.buffer.line_wrap));
        assert_eq!(restored.mark().column, mark.column);
        dispatch(&mut nav, Command::LineWrapReset);
        assert_eq!(peer.buffer.line_wrap.local(), None);
        assert!(!peer.buffer.line_wrap.effective());
        assert!(!nav
            .source_view
            .as_ref()
            .unwrap()
            .buffer
            .line_wrap
            .effective());
    }

    #[test]
    fn overrides_are_shared_but_other_buffers_and_defaults_stay_independent() {
        let mut settings = Settings::default();
        assert!(settings.configure(Defaults { style: Style::Off }));
        let peer = settings.clone();
        let separate = Settings::default();
        assert!(!settings.effective());
        settings.toggle();
        assert_eq!(peer.local(), Some(Style::Indented));
        assert!(peer.effective());
        peer.toggle();
        assert!(!settings.effective());
        assert!(separate.effective());
        settings.reset();
        assert_eq!(peer.local(), None);
        assert!(!peer.effective());
        assert!(settings.shares_storage(&peer));
    }

    #[test]
    fn toggling_restores_the_previous_module_and_reset_inherits_the_global_one() {
        let settings = Settings::default();
        settings.set_style(Style::Character);
        settings.toggle();
        assert_eq!(settings.style(), Style::Off);
        settings.toggle();
        assert_eq!(settings.style(), Style::Character);
        settings.reset();
        assert_eq!(settings.style(), Style::Indented);
        assert_eq!(settings.local(), None);
        let settings = Settings::new(
            Defaults {
                style: Style::Character,
            },
            None,
        );
        settings.toggle();
        settings.toggle();
        assert_eq!(settings.style(), Style::Character);
    }

    #[test]
    fn configuration_preserves_overrides_and_steady_reads_allocate_nothing() {
        let mut settings = Settings::default();
        settings.toggle();
        assert!(settings.configure(Defaults { style: Style::Off }));
        assert_eq!(settings.local(), Some(Style::Off));
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                assert!(!settings.effective());
                assert_eq!(settings.options(), WrapOptions::CHARACTER);
                settings.toggle();
                settings.reset();
            }
        });
        assert_eq!(allocations, 0);
    }
}
