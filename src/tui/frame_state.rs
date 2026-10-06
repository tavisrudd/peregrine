//! Session and frame interaction ownership for the existing terminal loop.
//! Window search and message intents remain on their views; one frame owns
//! presentation, minibuffer dispatch and the echo line composed from those intents.
use super::*;

pub(super) struct SessionRuntime {
    pub navigation: Navigation,
    pub frontend: Option<frontend::Service>,
    pub messages: MessageLog,
    pub file_monitor: file_monitor::FileMonitor,
    pub frame: FrameRuntime,
}
pub(super) struct FrameRuntime {
    pub selection: window::Frame,
    pub input: FrameInput,
    pub display: FrameDisplay,
    pub echo: FrameEcho,
}
pub(super) struct FrameInput {
    pub overlay: Overlay,
    pub keymap: Keymap,
    pub which_key_due: Option<Instant>,
    pub which_key_visible: bool,
    pub typeahead: VecDeque<Event>,
    pub deferred_event: Option<Event>,
    pub deferred_command: Option<ViewCommand>,
    pub pending_cursor: Option<super::cursor_dispatch::Pending>,
    pub burst: usize,
    pub wheel_ramp: WheelRamp,
    pub wheel_window: Option<window::MouseTarget>,
    pub page_ramp: PageRamp,
}
pub(super) struct FrameDisplay {
    pub requested: ScreenSize,
    pub presented: window::FrameLayout,
    pub canvas: Canvas,
    pub presenter: ScreenPresenter,
    pub last_frame: Option<Instant>,
    pub timer: FrameTimer,
    pub redraw: bool,
}
pub(super) struct FrameEcho {
    pub last_path: Option<PathBuf>,
    pub notice: Option<(String, Option<Instant>)>,
    pub pulse: Option<LinkPulse>,
    pub last_position_key: Option<(PathBuf, bool, usize)>,
    pub position_notice: Option<PositionNotice>,
    pub last_position_phase: usize,
    pub mtime_notice: Option<PositionNotice>,
    pub last_mtime_phase: usize,
    pub position: String,
    pub mtime: String,
    pub line: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use window::{FrameId, WindowId};

    fn frame(id: usize, width: usize) -> FrameRuntime {
        let screen = ScreenSize { width, height: 12 };
        let layout = window::FrameLayout::in_rect(
            FrameId(id),
            WindowId::FIRST,
            canvas::Rect {
                x: 0,
                y: 0,
                width,
                height: 12,
            },
            window::PanelRequest {
                active: false,
                rows: 0,
            },
            1,
        );
        let mut keymap = Keymap::document_defaults();
        keymap.set_modes(&crate::mode::ORG_MODE, &[], &[]);
        FrameRuntime {
            selection: window::Frame::new(FrameId(id), WindowId::FIRST),
            input: FrameInput {
                overlay: Overlay::None,
                keymap,
                which_key_due: None,
                which_key_visible: false,
                typeahead: VecDeque::new(),
                deferred_event: None,
                deferred_command: None,
                pending_cursor: None,
                burst: 0,
                wheel_ramp: WheelRamp::default(),
                wheel_window: None,
                page_ramp: PageRamp::default(),
            },
            display: FrameDisplay {
                requested: screen,
                presented: layout,
                canvas: Canvas::new(width, 12),
                presenter: ScreenPresenter::default(),
                last_frame: None,
                timer: FrameTimer::default(),
                redraw: false,
            },
            echo: FrameEcho {
                last_path: None,
                notice: None,
                pulse: None,
                last_position_key: None,
                position_notice: None,
                last_position_phase: 13,
                mtime_notice: None,
                last_mtime_phase: 3,
                position: String::new(),
                mtime: String::new(),
                line: String::new(),
            },
        }
    }

    #[test]
    fn frames_keep_prefix_echo_and_presented_geometry_independent() {
        let mut desktop = frame(3, 100);
        let mut phone = frame(4, 54);
        for frame in [&mut desktop, &mut phone] {
            assert_eq!(
                frame
                    .input
                    .keymap
                    .feed(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE)),
                KeyResolution::Prefix
            );
            frame.input.which_key_due = Some(Instant::now());
            frame.input.which_key_visible = true;
        }
        desktop.echo.line.push_str("desktop message");
        phone.echo.line.push_str("phone message");
        for frame in [&mut desktop, &mut phone] {
            let echo = frame.display.presented.echo;
            frame
                .display
                .canvas
                .text(echo.y, echo.x, &frame.echo.line, echo.width);
            assert!(frame.selection.owns(frame.display.presented));
        }
        assert!(!desktop.selection.owns(phone.display.presented));
        assert!(select_input_window(
            &mut desktop.selection,
            window::MouseTarget::Companion(WindowId::FIRST),
            &mut desktop.input.keymap,
            &mut desktop.input.which_key_due,
            &mut desktop.input.which_key_visible
        ));
        assert!(desktop.input.keymap.which_key(100).is_none());
        assert!(desktop.input.which_key_due.is_none());
        assert!(phone.input.keymap.which_key(54).is_some());
        assert!(phone.input.which_key_due.is_some());
        assert!(phone.input.which_key_visible);
        desktop.echo.line.clear();
        desktop.display.requested.width = 40;
        assert_eq!(
            desktop.display.presented.rects.total.width, 100,
            "requested resize is not a presentation"
        );
        assert_eq!(phone.display.presented.rects.total.width, 54);
        assert_eq!(phone.echo.line, "phone message");
        assert!(phone
            .display
            .canvas
            .row_text(phone.display.presented.echo.y)
            .starts_with("phone message"));
        assert!(
            desktop
                .display
                .canvas
                .row_text(desktop.display.presented.echo.y)
                .starts_with("desktop message"),
            "composed echo changes only when repainted"
        );
    }
}
