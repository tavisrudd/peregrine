use super::*;

fn terminal_pair(width: u16, height: u16) -> (File, UiOutput) {
    let (master, slave) = crate::test_fixtures::open_test_pty(Some(libc::winsize {
        ws_row: height,
        ws_col: width,
        ws_xpixel: 0,
        ws_ypixel: 0,
    }));
    (master, UiOutput::from_tty(slave))
}

#[test]
fn ui_transport_uses_its_terminal_for_size_and_cloned_writes() {
    use std::io::Read;
    for (width, height) in [(100, 30), (54, 24)] {
        let (mut master, mut output) = terminal_pair(width, height);
        assert_eq!(output.size().unwrap(), (width, height));
        let mut cleanup_output = output.clone_transport();
        output.write_all(b"frame").unwrap();
        cleanup_output.write_all(b"cleanup").unwrap();
        assert!(output.output_witness().is_none());
        cleanup_output.flush().unwrap();
        let (epoch, through) = output.output_witness().unwrap();
        assert_eq!(through, 12);
        assert_eq!(cleanup_output.output_witness(), Some((epoch, through)));
        let mut bytes = [0; 12];
        master.read_exact(&mut bytes).unwrap();
        assert_eq!(&bytes, b"framecleanup");
    }
}

#[test]
fn failed_partial_transport_write_revokes_the_flushed_position() {
    let shared = Rc::new(RefCell::new(super::super::tests::support::TestOutput::new()));
    let mut output = UiOutput::memory(Rc::clone(&shared));
    output.write_all(b"ok").unwrap();
    output.flush().unwrap();
    assert_eq!(output.output_witness().unwrap().1, 2);
    shared.borrow_mut().fail_at = Some(4);
    assert!(output.write_all(b"fail").is_err());
    assert!(output.output_witness().is_none());
    assert_eq!(shared.borrow().bytes, b"okfa");
}

#[test]
fn terminal_transport_rejects_zero_dimensions() {
    for (width, height) in [(0, 24), (80, 0)] {
        let (_master, output) = terminal_pair(width, height);
        assert_eq!(
            output.physical_size().unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }
}

#[test]
fn warm_ui_transport_writes_allocate_nothing() {
    use std::io::Read;
    for tracked in [false, true] {
        let (mut master, mut output) = terminal_pair(54, 24);
        if !tracked {
            output.output_position = None;
        }
        output.write_all(b"a").unwrap();
        let ((), allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..256 {
                assert_eq!(output.physical_size().unwrap(), (54, 24));
                output.write_all(b"x").unwrap();
            }
        });
        assert_eq!(allocations, 0);
        output.flush().unwrap();
        assert_eq!(output.output_witness().is_some(), tracked);
        let mut bytes = [0; 257];
        master.read_exact(&mut bytes).unwrap();
        assert_eq!(bytes[0], b'a');
        assert!(bytes[1..].iter().all(|byte| *byte == b'x'));
    }
}

#[test]
fn warm_terminal_readiness_allocates_nothing() {
    let (_master, output) = terminal_pair(54, 24);
    assert!(output.decoration_ready());
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            assert!(output.decoration_ready());
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn clipboard_sequence_is_osc_52_with_padded_base64() {
    assert_eq!(base64(b""), b"");
    assert_eq!(base64(b"f"), b"Zg==");
    assert_eq!(base64(b"fo"), b"Zm8=");
    assert_eq!(base64(b"foo"), b"Zm9v");
    assert_eq!(base64(b"foob"), b"Zm9vYg==");
    assert_eq!(base64("[[id:x][é]]".as_bytes()), b"W1tpZDp4XVvDqV1d");
    assert_eq!(
        clipboard_sequence("[[file:~/a.org]]").unwrap(),
        b"\x1b]52;c;W1tmaWxlOn4vYS5vcmddXQ==\x07"
    );
    let mut output = Vec::new();
    assert!(
        ScreenPresenter::default()
            .set_clipboard(&mut output, "hi")
            .unwrap()
    );
    assert_eq!(output, b"\x1b]52;c;aGk=\x07");
}

#[test]
fn clipboard_text_past_the_limit_is_not_sent() {
    let fits = "x".repeat(CLIPBOARD_LIMIT / 4 * 3);
    assert_eq!(
        clipboard_sequence(&fits).unwrap().len(),
        CLIPBOARD_LIMIT + 8
    );
    let long = "x".repeat(CLIPBOARD_LIMIT / 4 * 3 + 1);
    assert!(clipboard_sequence(&long).is_none());
    let mut output = Vec::new();
    assert!(
        !ScreenPresenter::default()
            .set_clipboard(&mut output, &long)
            .unwrap()
    );
    assert!(output.is_empty());
}

fn frame(rows: &[&str], width: usize, height: usize) -> Canvas {
    let mut canvas = Canvas::new(width, height);
    for (row, text) in rows.iter().enumerate() {
        canvas.text(row, 0, text, width);
    }
    canvas
}

fn present(presenter: &mut ScreenPresenter, mut canvas: Canvas) -> Vec<u8> {
    let mut output = Vec::new();
    presenter.present(&mut output, &mut canvas).unwrap();
    output
}

fn plain(bytes: &[u8]) -> String {
    pere_text::strip_ansi(std::str::from_utf8(bytes).unwrap())
}

#[test]
fn consecutive_styled_rows_use_compact_terminal_styles() {
    let mut presenter = ScreenPresenter::default();
    let output = present(
        &mut presenter,
        frame(&["\x1b[38;2;10;20;30;1mA", "\x1b[38;2;10;20;30;1mB"], 1, 2),
    );
    let mut decoded = Canvas::new(2, 1);
    let wire = format!("\x1b[48;5;42m{}", std::str::from_utf8(&output).unwrap());
    decoded.text(0, 0, &wire, 2);
    assert_eq!(decoded.row_text(0), "AB");
    for cell in decoded.row(0) {
        assert_eq!(decoded.palette.rgb_of(cell.fg), Some([10, 20, 30]));
        assert_eq!(cell.bg, canvas::DEFAULT_COLOR);
        assert_eq!(cell.attrs, pere_render::Face::BOLD);
    }
    assert!(
        output.len() <= 100,
        "unnecessarily large frame: {}",
        output.len()
    );
}

#[test]
fn scroll_in_both_directions_reestablishes_style_after_cursor_moves() {
    use crate::tui::cell_map::BodyOverlap;
    let styled = format!("\x1b[38;5;123;1m{}", "x".repeat(54));
    for (accepted, current, len) in [(1, 0, 2), (0, 1, 2), (2, 0, 1), (0, 2, 1)] {
        let canvas = frame(&[&styled, &styled, &styled], 54, 3);
        let mut composer = FrameComposer::new(54, 3, 3).unwrap();
        composer
            .stage_spans(canvas.surface(), canvas.damage())
            .unwrap();
        let controls = FrameControls {
            scroll: Some((
                canvas::Rect {
                    x: 0,
                    y: 0,
                    width: 54,
                    height: 3,
                },
                BodyOverlap {
                    accepted,
                    current,
                    len,
                },
            )),
            recovery: false,
            comparison: row_compare::RowComparator::default(),
            clear: false,
            origin: 0,
            inline: false,
            cursor_changed: false,
            cursor_visible: false,
            pointer: None,
            observe: |_| {},
        };
        let mut output = Vec::new();
        write_frame(
            &mut output,
            &composer,
            &canvas,
            &[],
            controls,
            (&mut Vec::new(), &mut Written::default()),
            &mut (),
        )
        .unwrap();
        let wire = std::str::from_utf8(&output).unwrap();
        for row in 1..=3 {
            let jump = format!("\x1b[{row};1H");
            let segment = wire.rsplit_once(&jump).unwrap().1;
            let mut decoded = Canvas::new(54, 1);
            decoded.text(0, 0, &format!("\x1b[48;5;42m{segment}"), 54);
            assert_eq!(decoded.row_text(0), "x".repeat(54));
            for cell in decoded.row(0) {
                assert_eq!(decoded.palette.indexed_of(cell.fg), Some(123));
                assert_eq!(cell.bg, canvas::DEFAULT_COLOR);
                assert_eq!(cell.attrs, pere_render::Face::BOLD);
            }
        }
    }
}

#[test]
fn styles_survive_skipped_rows_and_erase() {
    let mut presenter = ScreenPresenter::default();
    let mut canvas = frame(&["old", "stay", "old"], 4, 3);
    presenter.present(&mut Vec::new(), &mut canvas).unwrap();
    canvas.text(0, 0, "\x1b[38;5;123;1mABCD", 4);
    canvas.text(2, 0, "\x1b[38;5;123;1mWXYZ", 4);
    let mut output = Vec::new();
    presenter.present(&mut output, &mut canvas).unwrap();
    assert_eq!(presenter.last_written().rows, 2);
    let mut decoded = Canvas::new(8, 1);
    decoded.text(0, 0, std::str::from_utf8(&output).unwrap(), 8);
    assert_eq!(decoded.row_text(0), "ABCDWXYZ");
    for cell in decoded.row(0) {
        assert_eq!(decoded.palette.indexed_of(cell.fg), Some(123));
        assert_eq!(cell.attrs, pere_render::Face::BOLD);
    }

    let output = present(
        &mut ScreenPresenter::default(),
        frame(&["\x1b[38;5;123;1mA", "\x1b[38;5;123;1mB"], 2, 2),
    );
    let mut decoded = Canvas::new(2, 1);
    decoded.text(0, 0, std::str::from_utf8(&output).unwrap(), 2);
    assert_eq!(decoded.row_text(0), "AB");
    for cell in decoded.row(0) {
        assert_eq!(decoded.palette.indexed_of(cell.fg), Some(123));
        assert_eq!(cell.attrs, pere_render::Face::BOLD);
    }
}

#[test]
fn damage_pass_helpers_read_live_deadlines_without_allocating() {
    use crate::event_trace::EventClass::{Animation, Interaction};
    let now = Instant::now();
    let due = now + DAMAGE_FADE;
    let screen = ScreenSize {
        width: 54,
        height: 1,
    };
    let (_master, mut output) = terminal_pair(54, 1);
    output.decoration_ready_override = Some(false);
    let mut presenter = ScreenPresenter::default();
    let off = presenter.damage_pass(&mut output, now, screen).unwrap();
    presenter.cycle_damage();
    let on = presenter.damage_pass(&mut output, now, screen).unwrap();
    // Publication can create a deadline after the pass has selected its mode.
    presenter.damage.as_mut().unwrap().due = Some(due);
    let cases = [
        (None, Some((due, "damage-overlay", Animation))),
        (
            Some((now, "ordinary", Interaction)),
            Some((now, "ordinary", Interaction)),
        ),
        (
            Some((due, "ordinary", Interaction)),
            Some((due, "ordinary", Interaction)),
        ),
        (
            Some((due + DAMAGE_STEP, "ordinary", Interaction)),
            Some((due, "damage-overlay", Animation)),
        ),
    ];
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        for (ordinary, expected) in cases {
            let mut pulse = ordinary;
            off.merge_pulse(&presenter, &mut pulse);
            assert_eq!(pulse, ordinary);
            let mut input = ordinary.map(|entry| entry.0);
            off.merge_input(&presenter, &mut input);
            assert_eq!(input, ordinary.map(|entry| entry.0));
            on.merge_pulse(&presenter, &mut pulse);
            assert_eq!(pulse, expected);
            on.merge_input(&presenter, &mut input);
            assert_eq!(input, expected.map(|entry| entry.0));
        }
    });
    assert_eq!(allocations, 0);
    // Storage can retire after a restoring publication in this same pass.
    presenter.damage = None;
    let mut pulse = None;
    on.merge_pulse(&presenter, &mut pulse);
    assert!(pulse.is_none());
    let mut input = None;
    on.merge_input(&presenter, &mut input);
    assert!(input.is_none());
}

#[test]
fn damage_commands_cycle_before_any_frame_is_published() {
    let mut presenter = ScreenPresenter::default();
    for _ in 0..3 {
        assert_eq!(presenter.cycle_damage(), "Damage overlay: differ");
        assert_eq!(presenter.cycle_damage(), "Damage overlay: compositor");
        assert_eq!(presenter.cycle_damage(), "Damage overlay: off");
        assert!(presenter.damage_deadline().is_none());
    }
    let mut canvas = frame(&["abc"], 3, 1);
    presenter.cycle_damage();
    presenter.present(&mut Vec::new(), &mut canvas).unwrap();
    presenter.cycle_damage();
    presenter.cycle_damage();
    assert!(
        presenter.damage.is_some(),
        "the restoring frame still owns tints"
    );
    assert_eq!(presenter.cycle_damage(), "Damage overlay: differ");
}

#[test]
fn damage_sources_distinguish_paint_from_terminal_changes() {
    let mut presenter = ScreenPresenter::default();
    let mut canvas = frame(&["unchanged"], 12, 1);
    presenter.present(&mut Vec::new(), &mut canvas).unwrap();
    presenter.cycle_damage();
    presenter.present(&mut Vec::new(), &mut canvas).unwrap();
    assert_eq!(presenter.last_written().rows, 0);
    assert!(presenter.damage_deadline().is_none());
    assert!(
        presenter
            .damage
            .as_ref()
            .unwrap()
            .cells
            .iter()
            .all(Option::is_none)
    );
    presenter.cycle_damage();
    presenter.present(&mut Vec::new(), &mut canvas).unwrap();
    assert_eq!(presenter.last_written().rows, 0);
    assert_eq!(presenter.last_written().bytes, 0);
    assert!(presenter.damage_deadline().is_some());
    assert!(
        presenter
            .damage
            .as_ref()
            .unwrap()
            .cells
            .iter()
            .all(Option::is_some)
    );
}

#[test]
fn damage_tick_skips_an_image_whose_terminal_size_changed() {
    let mut presenter = ScreenPresenter::default();
    let mut canvas = frame(&["resize"], 100, 1);
    presenter.cycle_damage();
    presenter.present(&mut Vec::new(), &mut canvas).unwrap();
    let due = presenter.damage_deadline().unwrap();
    let after_fade = due + DAMAGE_FADE;
    let screen = ScreenSize {
        width: 100,
        height: 1,
    };
    let (_master, mut resized) = terminal_pair(54, 1);
    presenter
        .tick_damage_on_screen(&mut resized, after_fade, screen)
        .unwrap();
    assert!(presenter.damage_deadline().is_none());
    assert!(presenter.presented_serial().is_none());
    presenter.present(&mut Vec::new(), &mut canvas).unwrap();
    let (_master, mut current) = terminal_pair(100, 1);
    presenter
        .tick_damage_on_screen(&mut current, after_fade, screen)
        .unwrap();
    assert!(presenter.damage_deadline().is_none());
    assert!(
        presenter
            .damage
            .as_ref()
            .unwrap()
            .cells
            .iter()
            .all(Option::is_none)
    );
}

#[test]
fn damage_fade_restores_wide_clusters_without_feedback() {
    let mut presenter = ScreenPresenter::default();
    let mut canvas = frame(&["a漢e\u{301}"], 4, 1);
    let before = canvas.row(0).to_vec();
    let generation = canvas.generation();
    presenter.cycle_damage();
    presenter.present(&mut Vec::new(), &mut canvas).unwrap();
    // A real follow-up present reads the clock. Keep its age independent
    // of scheduler load while explicit ticks below drive test time.
    let future = Instant::now() + Duration::from_secs(3600);
    for slot in &mut presenter.damage.as_mut().unwrap().cells {
        slot.as_mut().unwrap().started = future;
    }
    let stamps: Vec<_> = presenter
        .damage
        .as_ref()
        .unwrap()
        .cells
        .iter()
        .map(|slot| slot.unwrap().started)
        .collect();
    let serial = presenter.presented_serial();
    let mut output = Vec::new();
    presenter
        .tick_damage(&mut output, stamps[0] + DAMAGE_STEP)
        .unwrap();
    assert!(output.is_empty(), "no intermediate fade output");
    assert_eq!(
        presenter.presented_serial(),
        serial,
        "tints publish no cell authority"
    );
    assert_eq!(canvas.row(0), before);
    assert_eq!(canvas.generation(), generation);
    presenter.present(&mut Vec::new(), &mut canvas).unwrap();
    assert_eq!(
        presenter.last_written().rows,
        0,
        "overlay never enters the differ"
    );
    assert_eq!(
        presenter
            .damage
            .as_ref()
            .unwrap()
            .cells
            .iter()
            .map(|slot| slot.unwrap().started)
            .collect::<Vec<_>>(),
        stamps
    );
    output.clear();
    presenter
        .tick_damage(&mut output, stamps[0] + DAMAGE_FADE)
        .unwrap();
    assert_eq!(plain(&output), "a漢e\u{301}");
    let mut decoded = Canvas::new(4, 1);
    decoded.text(0, 0, std::str::from_utf8(&output).unwrap(), 4);
    assert_eq!(decoded.row_text(0), canvas.row_text(0));
    assert!(
        decoded
            .row(0)
            .iter()
            .all(|cell| cell.bg == canvas::DEFAULT_COLOR)
    );
    assert!(presenter.damage_deadline().is_none());
    output.clear();
    presenter
        .tick_damage(&mut output, stamps[0] + DAMAGE_FADE * 2)
        .unwrap();
    assert!(output.is_empty(), "the last fade retires its wake-up");
}

#[test]
fn damage_idle_restore_uses_the_accepted_image_during_private_composition() {
    let mut presenter = ScreenPresenter::default();
    let mut canvas = frame(&["\x1b[48;2;20;30;40mOLD"], 3, 1);
    presenter.cycle_damage();
    presenter.present(&mut Vec::new(), &mut canvas).unwrap();
    let at = presenter.damage.as_ref().unwrap().now;
    let accepted = presenter
        .composer
        .as_ref()
        .unwrap()
        .presented_row(0)
        .to_vec();
    canvas.begin_frame(3, 1);
    canvas.text(0, 0, "\x1b[48;2;220;230;240mNEW", 3);
    let mut output = Vec::new();
    presenter
        .tick_damage(&mut output, at + DAMAGE_FADE)
        .unwrap();
    assert_eq!(plain(&output), "OLD");
    let mut restored = Canvas::new(3, 1);
    restored.text(0, 0, std::str::from_utf8(&output).unwrap(), 3);
    for cell in restored.row(0) {
        assert_eq!(restored.palette.rgb_of(cell.bg), Some([20, 30, 40]));
    }
    assert_eq!(canvas.row_text(0), "NEW");
    assert_eq!(
        presenter.composer.as_ref().unwrap().presented_row(0),
        accepted
    );
}

#[test]
fn damage_cluster_fade_replays_untinted_neighbours_without_admitting_damage() {
    let mut presenter = ScreenPresenter::default();
    let mut canvas = frame(&["e\u{301}KEEP"], 5, 1);
    presenter.cycle_damage();
    presenter.present(&mut Vec::new(), &mut canvas).unwrap();
    let overlay = presenter.damage.as_mut().unwrap();
    overlay.cells.fill(None);
    overlay.mark(pere_render::Rect::new(0, 0, 1, 1), DamageKind::Paint);
    overlay.paint(0, &mut Vec::new());
    let at = overlay.now;
    let mut output = Vec::new();
    presenter
        .tick_damage(&mut output, at + DAMAGE_FADE)
        .unwrap();
    assert_eq!(plain(&output), "e\u{301}KEEP");
    let overlay = presenter.damage.as_ref().unwrap();
    assert!(overlay.cells.iter().all(Option::is_none));
    presenter.present(&mut Vec::new(), &mut canvas).unwrap();
    assert_eq!(presenter.last_written().rows, 0);
}

#[test]
fn damage_terminal_invalidation_retires_the_old_fade_deadline() {
    let mut presenter = ScreenPresenter::default();
    let mut canvas = frame(&["old"], 3, 1);
    presenter.cycle_damage();
    presenter.present(&mut Vec::new(), &mut canvas).unwrap();
    assert!(presenter.damage_deadline().is_some());
    presenter.invalidate();
    assert!(presenter.damage_deadline().is_none());
    assert!(
        presenter
            .damage
            .as_ref()
            .unwrap()
            .cells
            .iter()
            .all(Option::is_none)
    );
    let mut output = Vec::new();
    presenter
        .tick_damage(&mut output, Instant::now() + DAMAGE_FADE)
        .unwrap();
    assert!(output.is_empty());
    presenter.present(&mut output, &mut canvas).unwrap();
    assert!(
        presenter.damage_deadline().is_some(),
        "full retry supplies fresh damage"
    );
}

#[test]
fn damage_off_mid_fade_restores_cells_and_retires_storage() {
    let mut presenter = ScreenPresenter::default();
    let mut canvas = frame(&["abc"], 3, 1);
    presenter.cycle_damage();
    presenter.present(&mut Vec::new(), &mut canvas).unwrap();
    presenter.cycle_damage();
    presenter.cycle_damage();
    assert!(
        presenter.damage_deadline().is_none(),
        "off never registers a timer"
    );
    let mut output = Vec::new();
    presenter.present(&mut output, &mut canvas).unwrap();
    assert_eq!(plain(&output), "abc");
    assert_eq!(presenter.last_written().rows, 0);
    assert!(presenter.damage.is_none());
    let mut decoded = Canvas::new(3, 1);
    decoded.text(0, 0, std::str::from_utf8(&output).unwrap(), 3);
    assert!(
        decoded
            .row(0)
            .iter()
            .all(|cell| cell.bg == canvas::DEFAULT_COLOR)
    );
}

#[test]
fn damage_restart_only_extends_the_newly_painted_cell() {
    let mut overlay = DamageOverlay::new();
    let canvas = frame(&["ab"], 2, 1);
    overlay.begin(&canvas);
    let start = overlay.now;
    overlay.mark(pere_render::Rect::new(0, 0, 2, 1), DamageKind::Paint);
    overlay.now = start + Duration::from_millis(200);
    overlay.mark(pere_render::Rect::new(1, 0, 1, 1), DamageKind::Paint);
    overlay.now = start + DAMAGE_FADE;
    overlay.encode(&canvas, 0, &mut Vec::new());
    assert!(overlay.cells[0].is_none());
    assert!(overlay.cells[1].is_some());
    overlay.now = start + Duration::from_millis(520);
    overlay.encode(&canvas, 0, &mut Vec::new());
    assert!(overlay.cells.iter().all(Option::is_none));
    assert!(overlay.due.is_none());
}

#[test]
fn damage_disabled_and_warm_enabled_ticks_allocate_nothing() {
    for width in [100, 54] {
        let mut presenter = ScreenPresenter::default();
        let mut canvas = frame(&["stable"], width, 2);
        presenter.present(&mut io::sink(), &mut canvas).unwrap();
        let ((), allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..64 {
                presenter.present(&mut io::sink(), &mut canvas).unwrap();
                presenter
                    .tick_damage(&mut io::sink(), Instant::now())
                    .unwrap();
                assert!(presenter.damage_deadline().is_none());
            }
        });
        assert_eq!(allocations, 0);
        presenter.cycle_damage();
        presenter.cycle_damage(); // Warm the worst case: all staged cells.
        canvas.begin_frame(width, 2);
        canvas.text(0, 0, "changed", width);
        presenter.present(&mut io::sink(), &mut canvas).unwrap();
        let ((), allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..64 {
                presenter.present(&mut io::sink(), &mut canvas).unwrap();
            }
        });
        assert_eq!(allocations, 0, "warm enabled frame snapshots");
        let start = presenter.damage.as_ref().unwrap().now;
        let ((), allocations) = crate::alloc_count::count_allocations(|| {
            for step in 1..=8 {
                presenter
                    .tick_damage(&mut io::sink(), start + DAMAGE_STEP * step)
                    .unwrap();
            }
        });
        assert_eq!(allocations, 0);
        assert!(presenter.damage_deadline().is_none());
    }
}

#[test]
fn damage_idle_output_stops_after_full_resize_damage() {
    for mode in [DamageMode::Differ, DamageMode::Compositor] {
        let mut presenter = ScreenPresenter::default();
        presenter.cycle_damage();
        if mode == DamageMode::Compositor {
            presenter.cycle_damage();
        }
        for width in [100, 54, 100, 54] {
            presenter.invalidate();
            let mut canvas = frame(&["cards list"], width, 29);
            presenter.present(&mut io::sink(), &mut canvas).unwrap();
            let at = presenter.damage.as_ref().unwrap().now;
            let serial = presenter.presented_serial();
            let modeline = 27;
            assert!(
                presenter
                    .damage
                    .as_ref()
                    .unwrap()
                    .cells
                    .iter()
                    .enumerate()
                    .all(|(index, tint)| tint.is_none() || index / width == modeline)
            );
            let mut restores = 0;
            for step in 1..=32 {
                let mut output = Vec::new();
                presenter
                    .tick_damage(&mut output, at + DAMAGE_STEP * step)
                    .unwrap();
                assert!(output.len() <= width + 256, "only modeline restoration");
                restores += usize::from(!output.is_empty());
            }
            assert_eq!(restores, 1, "one restore, no fade stream");
            assert!(presenter.damage_deadline().is_none());
            let mut output = Vec::new();
            for step in 33..=96 {
                presenter
                    .tick_damage(&mut output, at + DAMAGE_STEP * step)
                    .unwrap();
            }
            assert!(output.is_empty(), "settled overlay must be silent");
            assert_eq!(presenter.presented_serial(), serial);
        }
    }
}

#[test]
fn damage_coalesces_neighbouring_cells_and_skips_unchanged_levels() {
    let mut presenter = ScreenPresenter::default();
    let text = "x".repeat(100);
    let mut canvas = frame(&[&text], 100, 1);
    presenter.cycle_damage();
    presenter.present(&mut io::sink(), &mut canvas).unwrap();
    let at = presenter.damage.as_ref().unwrap().now;
    let mut output = Vec::new();
    presenter
        .tick_damage(&mut output, at + DAMAGE_FADE)
        .unwrap();
    assert_eq!(plain(&output), text);
    assert!(
        output.len() < 256,
        "one styled run, not a style/CUP per cell"
    );
    output.clear();
    presenter
        .tick_damage(&mut output, at + DAMAGE_FADE + Duration::from_millis(1))
        .unwrap();
    assert!(output.is_empty());
}

#[test]
fn damage_byte_budget_defers_work_and_still_retires_every_tint() {
    let mut presenter = ScreenPresenter::default();
    let mut canvas = Canvas::new(54, 100);
    let row = "\x1b[48;2;20;30;40ma\x1b[48;2;50;60;70mb".repeat(27);
    for y in 0..100 {
        canvas.text(y, 0, &row, 54);
    }
    presenter.cycle_damage();
    presenter.present(&mut io::sink(), &mut canvas).unwrap();
    let at = presenter.damage.as_ref().unwrap().now;
    let mut writes = 0;
    for step in 1..=64 {
        let mut output = Vec::new();
        presenter
            .tick_damage(&mut output, at + DAMAGE_STEP * step)
            .unwrap();
        assert!(output.len() <= DAMAGE_BYTE_LIMIT);
        writes += usize::from(!output.is_empty());
    }
    assert!(writes > 0);
    assert!(presenter.damage_deadline().is_none());
    assert!(
        presenter
            .damage
            .as_ref()
            .unwrap()
            .cells
            .iter()
            .all(Option::is_none)
    );
}

#[test]
fn damage_quarter_screen_budget_uses_only_the_full_repaint_indicator() {
    let canvas = Canvas::new(20, 8);
    for mode in [DamageMode::Differ, DamageMode::Compositor] {
        let mut overlay = DamageOverlay::new();
        overlay.mode = mode;
        overlay.begin(&canvas);
        if mode == DamageMode::Differ {
            overlay.written(0, 0, 20);
            overlay.written(1, 0, 20);
            assert!(!overlay.full_repaint);
            overlay.written(2, 0, 1);
        } else {
            overlay.staged_damage(&canvas, &[pere_render::Rect::new(0, 0, 20, 3)]);
        }
        assert!(overlay.full_repaint);
        overlay.encode(&canvas, 0, &mut Vec::new());
        assert!(
            overlay
                .cells
                .iter()
                .enumerate()
                .all(|(index, tint)| tint.is_none() || index / 20 == 6)
        );
    }
}

#[test]
fn damage_slow_flush_suppresses_new_overlay_writes() {
    let mut presenter = ScreenPresenter::default();
    let mut canvas = frame(&["body"], 20, 8);
    presenter.present(&mut io::sink(), &mut canvas).unwrap();
    presenter.cycle_damage();
    presenter.damage.as_mut().unwrap().last_flush_slow = true;
    canvas.text(0, 0, "Body", 4);
    presenter.present(&mut io::sink(), &mut canvas).unwrap();
    assert!(presenter.damage_deadline().is_none());
    assert!(
        presenter
            .damage
            .as_ref()
            .unwrap()
            .cells
            .iter()
            .all(Option::is_none)
    );
}

#[test]
fn damage_backpressure_defers_a_tick_without_writing() {
    let (_master, mut output) = terminal_pair(54, 1);
    // A full nonblocking PTY can become writable as its kernel worker
    // moves queued bytes. Hold readiness fixed, rather than racing it.
    output.decoration_ready_override = Some(false);
    assert!(!output.decoration_ready());
    let mut presenter = ScreenPresenter::default();
    let mut canvas = frame(&["backpressure"], 54, 1);
    presenter.cycle_damage();
    presenter.present(&mut io::sink(), &mut canvas).unwrap();
    let now = presenter.damage_deadline().unwrap();
    presenter.bytes.clear();
    presenter
        .tick_damage_on_screen(
            &mut output,
            now,
            ScreenSize {
                width: 54,
                height: 1,
            },
        )
        .unwrap();
    assert_eq!(presenter.damage_deadline(), Some(now + DAMAGE_STEP));
    assert!(presenter.bytes.is_empty(), "blocked ticks encode no output");
    let Transport::Tty(tty) = &output.transport else {
        unreachable!()
    };
    assert!(tty.borrow().buffer().is_empty());
    assert!(
        presenter
            .damage
            .as_ref()
            .unwrap()
            .cells
            .iter()
            .any(Option::is_some)
    );

    // With the same accepted image, becoming ready must restore the tint
    // and retire the deadline. Advance the supplied clock, without sleeping.
    output.decoration_ready_override = Some(true);
    presenter
        .tick_damage_on_screen(
            &mut output,
            now + DAMAGE_STEP,
            ScreenSize {
                width: 54,
                height: 1,
            },
        )
        .unwrap();
    assert!(presenter.damage_deadline().is_none());
    assert!(!presenter.bytes.is_empty(), "ready ticks restore the image");
    assert!(
        presenter
            .damage
            .as_ref()
            .unwrap()
            .cells
            .iter()
            .all(Option::is_none)
    );
}

#[test]
fn shifted_damage_hook_keeps_newly_painted_gap_red() {
    let mut presenter = ScreenPresenter::default();
    let mut canvas = frame(&["rows"], 8, 4);
    presenter.cycle_damage();
    presenter.present(&mut Vec::new(), &mut canvas).unwrap();
    presenter.damage.as_mut().unwrap().begin(&canvas);
    presenter.record_shifted_damage(pere_render::Rect::new(0, 0, 4, 1));
    let overlay = presenter.damage.as_mut().unwrap();
    overlay.written(0, 0, 1);
    assert!(matches!(overlay.cells[0].unwrap().kind, DamageKind::Paint));
    assert!(
        overlay.cells[1..4]
            .iter()
            .all(|slot| matches!(slot.unwrap().kind, DamageKind::Shift))
    );
}

fn contains(output: &[u8], part: &[u8]) -> bool {
    output.windows(part.len()).any(|window| window == part)
}

#[test]
fn presentation_authority_advances_only_after_successful_writes() {
    struct Disconnected;
    impl Write for Disconnected {
        fn write(&mut self, _bytes: &[u8]) -> io::Result<usize> {
            Err(io::Error::other("disconnected"))
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut presenter = ScreenPresenter::with_capabilities(TerminalCapabilities {
        focus_preservation: crate::platform::FocusPreservation::Preserved,
        ..TerminalCapabilities::default()
    });
    assert_eq!(presenter.presented_serial(), None);
    present(&mut presenter, frame(&["body"], 20, 4));
    let first = presenter.presented_serial().unwrap();
    // An unchanged body or an echo-only update still has complete authority.
    present(&mut presenter, frame(&["body"], 20, 4));
    assert_eq!(presenter.presented_serial(), Some(first + 1));
    assert!(
        presenter
            .present(&mut Disconnected, &mut frame(&["new body"], 20, 4))
            .is_err()
    );
    assert_eq!(presenter.presented_serial(), None);
    presenter.focus_gained(&frame(&["new body"], 20, 4));
    present(&mut presenter, frame(&["new body"], 20, 4));
    assert_eq!(presenter.last_written().rows, 4);
    assert_eq!(presenter.presented_serial(), Some(first + 2));
    presenter.invalidate();
    assert_eq!(presenter.presented_serial(), None);
}

#[test]
fn observed_boundaries_surround_the_actual_successful_transport() {
    use std::cell::Cell;
    struct ObservedOutput<'a> {
        encoded: &'a Cell<bool>,
        flushed: &'a Cell<bool>,
        flush_called: &'a Cell<bool>,
        fail_flush: bool,
    }
    impl Write for ObservedOutput<'_> {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            assert!(self.encoded.get(), "encoded boundary must precede write");
            assert!(!self.flushed.get(), "successful flush is still pending");
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            assert!(self.encoded.get());
            assert!(!self.flushed.get());
            self.flush_called.set(true);
            if self.fail_flush {
                Err(io::Error::other("injected flush failure"))
            } else {
                Ok(())
            }
        }
    }
    for fail_flush in [false, true] {
        let encoded = Cell::new(false);
        let flushed = Cell::new(false);
        let flush_called = Cell::new(false);
        let mut output = ObservedOutput {
            encoded: &encoded,
            flushed: &flushed,
            flush_called: &flush_called,
            fail_flush,
        };
        let mut presenter = ScreenPresenter::default();
        let mut canvas = frame(&["body"], 20, 4);
        canvas.set_cursor(Some((1, 0)));
        let result = presenter.present_observed(&mut output, &mut canvas, |event| match event {
            PresentationEvent::Encoded => {
                assert!(!encoded.replace(true));
            }
            PresentationEvent::Flushed { changed } => {
                assert!(flush_called.get());
                assert!(changed);
                assert!(!flushed.replace(true));
            }
        });
        assert_eq!(result.is_err(), fail_flush);
        assert!(encoded.get());
        assert_eq!(flushed.get(), !fail_flush);
    }
}

#[test]
fn dirty_rows_never_move_a_visible_paint_cursor_even_with_split_delivery() {
    // Deliberately ignore synchronized-update support: SSH/tmux delivery
    // may expose any prefix. Feed individual bytes, retaining only a CSI
    // parser's state, and require every painting CUP to run while hidden.
    fn check(bytes: &[u8], mut visible: bool, final_visible: bool) {
        let mut sequence = Vec::new();
        let mut synchronized = false;
        let mut moves = 0;
        for &byte in bytes {
            if sequence.is_empty() {
                if byte == 0x1b {
                    sequence.push(byte);
                }
                continue;
            }
            sequence.push(byte);
            if sequence.len() < 3 || !(0x40..=0x7e).contains(&byte) {
                continue;
            }
            match sequence.as_slice() {
                b"\x1b[?2026h" => synchronized = true,
                b"\x1b[?2026l" => synchronized = false,
                b"\x1b[?25l" => {
                    assert!(synchronized);
                    visible = false;
                }
                b"\x1b[?25h" => {
                    assert!(synchronized);
                    visible = true;
                }
                _ if byte == b'H' => {
                    assert!(synchronized);
                    assert!(!visible, "painting CUP exposed a visible cursor");
                    moves += 1;
                }
                _ => {}
            }
            sequence.clear();
        }
        assert!(moves > 0);
        assert!(!synchronized);
        assert_eq!(visible, final_visible);
    }
    for inline in [false, true] {
        let mut presenter = ScreenPresenter::default();
        presenter.set_region(if inline { 8 } else { 0 }, inline);
        let at = |text: &str, cursor| {
            let mut canvas = frame(&[text, "second row"], 20, 4);
            canvas.set_cursor(cursor);
            canvas
        };
        check(
            &present(&mut presenter, at("first row", Some((2, 1)))),
            true,
            true,
        );
        // Both an old and a new highlight row can change without scrolling.
        let dirty = present(&mut presenter, at("changed row", Some((4, 1))));
        check(&dirty, true, true);
        assert_eq!(
            dirty
                .windows(b"\x1b[?25l".len())
                .filter(|s| *s == b"\x1b[?25l")
                .count(),
            1
        );
        // An isolated point move has no painting cursor to hide.
        let cursor_only = present(&mut presenter, at("changed row", Some((6, 1))));
        assert!(!contains(&cursor_only, b"\x1b[?25l"));
        assert!(contains(&cursor_only, b"\x1b[?25h"));
        check(
            &present(&mut presenter, at("hidden point", None)),
            true,
            false,
        );
        check(
            &present(&mut presenter, at("still hidden", None)),
            false,
            false,
        );
    }
}

#[test]
fn dirty_frames_submit_cursor_and_damage_together_without_warm_allocations() {
    struct CountWrites {
        writes: usize,
        flushes: usize,
    }
    impl Write for CountWrites {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.writes += 1;
            // Visibility is changed only inside the complete update.
            assert!(bytes.starts_with(b"\x1b[?2026h"));
            assert!(bytes.ends_with(b"\x1b[?2026l"));
            let hide = bytes.windows(6).position(|s| s == b"\x1b[?25l").unwrap();
            let show = bytes.windows(6).position(|s| s == b"\x1b[?25h").unwrap();
            assert!(hide < show);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            self.flushes += 1;
            Ok(())
        }
    }
    for inline in [false, true] {
        let mut presenter = ScreenPresenter::default();
        presenter.set_region(if inline { 8 } else { 0 }, inline);
        let mut canvas = Canvas::new(54, 30);
        let mut output = CountWrites {
            writes: 0,
            flushes: 0,
        };
        let draw = |canvas: &mut Canvas, row| {
            canvas.begin_frame(54, 30);
            for line in 0..28 {
                canvas.text(line, 0, "ordinary buffer contents", 54);
            }
            canvas.text(row, 0, "changed current row", 54);
            canvas.set_cursor(Some((4, row)));
        };
        // Warm both dirty row alternatives and the full encoded buffer.
        for row in [1, 2, 1] {
            draw(&mut canvas, row);
            presenter.present(&mut output, &mut canvas).unwrap();
        }
        let ((), allocations) = crate::alloc_count::count_allocations(|| {
            for row in [2, 1, 2, 1] {
                draw(&mut canvas, row);
                presenter.present(&mut output, &mut canvas).unwrap();
            }
        });
        assert_eq!(allocations, 0);
        assert_eq!((output.writes, output.flushes), (7, 7));
    }
}

#[test]
fn failed_paint_after_hiding_cursor_retries_a_complete_frame() {
    #[derive(Default)]
    struct FailAfterHide {
        bytes: Vec<u8>,
    }
    impl Write for FailAfterHide {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if self.bytes.ends_with(b"\x1b[?25l") {
                return Err(io::Error::other("disconnected after hiding cursor"));
            }
            let end = bytes
                .windows(6)
                .position(|part| part == b"\x1b[?25l")
                .map_or(bytes.len(), |start| start + 6);
            self.bytes.extend_from_slice(&bytes[..end]);
            Ok(end)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut presenter = ScreenPresenter::default();
    let at = |text| {
        let mut canvas = frame(&[text], 20, 4);
        canvas.set_cursor(Some((2, 0)));
        canvas
    };
    present(&mut presenter, at("original body"));
    let mut output = FailAfterHide::default();
    assert!(
        presenter
            .present(&mut output, &mut at("changed body"))
            .is_err()
    );
    assert!(output.bytes.ends_with(b"\x1b[?25l"));
    assert!(!presenter.cursor_known);
    assert_eq!(presenter.presented_serial(), None);
    let recovered = present(&mut presenter, at("changed body"));
    assert!(contains(&recovered, b"changed body"));
    assert!(contains(&recovered, b"\x1b[1;3H\x1b[?25h"));
    assert!(presenter.cursor_known);
    assert!(presenter.presented_serial().is_some());
}

#[test]
fn cursor_motion_commits_with_the_frame_and_retries_after_failed_flush() {
    struct FailedFlush;
    impl Write for FailedFlush {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::other("disconnected"))
        }
    }
    let frame_at = |column| {
        let mut canvas = frame(&["header", "a界é body"], 20, 4);
        canvas.set_cursor(Some((column, 1)));
        canvas
    };
    let mut presenter = ScreenPresenter::default();
    let first = present(&mut presenter, frame_at(1));
    assert!(contains(&first, b"\x1b[2;2H\x1b[?25h"));
    assert_eq!(presenter.cursor, Some((1, 1)));
    // Cursor-only movement emits no body cells and retains its viewport cell.
    let moved = present(&mut presenter, frame_at(4));
    assert!(!contains(&moved, "body".as_bytes()));
    assert!(contains(&moved, b"\x1b[2;5H\x1b[?25h"));
    assert_eq!(presenter.cursor, Some((4, 1)));
    assert!(!contains(
        &present(&mut presenter, frame_at(4)),
        b"\x1b[?25h"
    ));
    let mut rejected = frame_at(6);
    assert!(presenter.present(&mut FailedFlush, &mut rejected).is_err());
    assert!(!presenter.cursor_known);
    assert_eq!(presenter.cursor, Some((4, 1)));
    let recovered = present(&mut presenter, frame_at(6));
    assert!(contains(&recovered, b"body"));
    assert!(contains(&recovered, b"\x1b[2;7H\x1b[?25h"));
    assert_eq!(presenter.cursor, Some((6, 1)));
    let hidden = present(&mut presenter, frame(&["header", "a界é body"], 20, 4));
    assert!(contains(&hidden, b"\x1b[?25l"));
    assert_eq!(presenter.cursor, None);
}

#[test]
fn warm_cursor_motion_does_not_allocate() {
    for inline in [false, true] {
        let mut canvas = frame(&["header", "cursor movement"], 20, 4);
        let mut presenter = ScreenPresenter::default();
        presenter.set_region(if inline { 8 } else { 0 }, inline);
        let mut output = Vec::with_capacity(4096);
        for _ in 0..2 {
            canvas.begin_frame(20, 4);
            canvas.text(1, 0, "cursor movement", 20);
            canvas.set_cursor(Some((1, 1)));
            output.clear();
            presenter.present(&mut output, &mut canvas).unwrap();
        }
        let ((), allocations) = crate::alloc_count::count_allocations(|| {
            for column in 0..20 {
                canvas.begin_frame(20, 4);
                canvas.text(1, 0, "cursor movement", 20);
                canvas.set_cursor(Some((column, 1)));
                output.clear();
                presenter.present(&mut output, &mut canvas).unwrap();
            }
        });
        assert_eq!(allocations, 0);
    }
}

#[test]
fn only_changed_cells_reach_the_terminal() {
    let mut presenter = ScreenPresenter::default();
    let canvas = || frame(&["header", "body", "footer"], 10, 4);
    let output = present(&mut presenter, canvas());
    assert!(contains(&output, b"\x1b[2J"));
    assert!(contains(&output, b"header") && contains(&output, b"footer"));
    let output = present(&mut presenter, canvas());
    assert!(!contains(&output, b"\x1b[2J"));
    assert!(!contains(&output, b"header") && !contains(&output, b"body"));
    let changed = frame(&["header", "bodY", "footer"], 10, 4);
    let output = present(&mut presenter, changed);
    assert!(
        contains(&output, b"\x1b[2;4H\x1b[0mY"),
        "{:?}",
        String::from_utf8_lossy(&output)
    );
    assert!(!contains(&output, b"header"));
    // A new size repaints every row without clearing the screen.
    let wider = frame(&["header", "bodY", "footer"], 11, 4);
    let output = present(&mut presenter, wider);
    assert!(!contains(&output, b"\x1b[2J"));
    assert!(contains(&output, b"header") && contains(&output, b"footer"));
}

#[test]
fn escapes_in_text_never_reach_the_terminal() {
    let mut presenter = ScreenPresenter::default();
    let canvas = frame(
        &[
            "evil\x1b]2;PWNED\x07name",
            "\x1b[31mbody\x1b[6n\x1b[0m",
            "modeline\u{9b}2J",
        ],
        40,
        4,
    );
    let output = present(&mut presenter, canvas);
    assert!(!contains(&output, b"\x1b]"));
    assert!(!output.contains(&0x07));
    assert!(!contains(&output, b"\xc2\x9b"));
    assert!(!contains(&output, b"\x1b[6n"));
    assert!(contains(&output, b"evilname"));
    assert!(contains(&output, b"modeline2J"));
    let mut decoded = Canvas::new(40, 1);
    decoded.text(0, 0, std::str::from_utf8(&output).unwrap(), 40);
    assert!(decoded.row_text(0).contains("body"));
    for cell in &decoded.row(0)[8..12] {
        assert_eq!(decoded.palette.indexed_of(cell.fg), Some(1));
        assert_eq!(cell.bg, canvas::DEFAULT_COLOR);
        assert_eq!(cell.attrs, 0);
    }
}

#[test]
fn focus_preservation_requires_accepted_compatible_image() {
    use crate::platform::FocusPreservation;
    for policy in [FocusPreservation::Unknown, FocusPreservation::Preserved] {
        let mut presenter = ScreenPresenter::with_capabilities(TerminalCapabilities {
            focus_preservation: policy,
            ..TerminalCapabilities::default()
        });
        let mut canvas = frame(&["header", "body"], 20, 4);
        presenter.present(&mut Vec::new(), &mut canvas).unwrap();
        for _ in 0..2 {
            presenter.focus_gained(&canvas);
            presenter.present(&mut Vec::new(), &mut canvas).unwrap();
            assert_eq!(
                presenter.last_written().rows == 0,
                policy == FocusPreservation::Preserved
            );
        }
        presenter.invalidate();
        presenter.focus_gained(&canvas);
        presenter.present(&mut Vec::new(), &mut canvas).unwrap();
        assert_eq!(presenter.last_written().rows, 4);
        let (_master, mut terminal) = terminal_pair(20, 4);
        resume_screen(
            &mut presenter,
            ScreenSize {
                width: 20,
                height: 4,
            },
            &mut None,
            &mut terminal,
        );
        presenter.focus_gained(&canvas);
        presenter.present(&mut Vec::new(), &mut canvas).unwrap();
        assert_eq!(presenter.last_written().rows, 4);
        let mut resized = frame(&["header", "body"], 21, 4);
        presenter.focus_gained(&resized);
        presenter.present(&mut Vec::new(), &mut resized).unwrap();
        assert_eq!(presenter.last_written().rows, 4);
    }
}

#[test]
fn invalidating_presenter_repaints_unchanged_rows_after_terminal_reset() {
    let mut presenter = ScreenPresenter::default();
    let canvas = || frame(&["header", "body", "modeline"], 20, 4);
    present(&mut presenter, canvas());
    assert!(!contains(&present(&mut presenter, canvas()), b"body"));
    presenter.invalidate();
    let output = present(&mut presenter, canvas());
    assert!(contains(&output, b"\x1b[2J"));
    assert!(contains(&output, b"body"));
}

#[test]
fn trailing_blanks_become_one_erase_and_cluster_rows_are_written_whole() {
    let mut presenter = ScreenPresenter::default();
    present(&mut presenter, frame(&["abc", "x❤\u{fe0f}yz"], 40, 3));
    let output = present(&mut presenter, frame(&["abC", "x❤\u{fe0f}yZ"], 40, 3));
    let text = String::from_utf8_lossy(&output);
    assert!(text.contains("\x1b[1;3H\x1b[0mC"), "{text:?}");
    // The row with a cluster starts at its first column.
    let row = text.split_once("\x1b[2;1H").unwrap().1;
    let (before_erase, _) = row.split_once("\x1b[K").unwrap();
    assert!(before_erase.ends_with("\x1b[0m"), "{text:?}");
    let mut decoded = Canvas::new(40, 1);
    decoded.text(0, 0, before_erase, 40);
    assert!(decoded.row_text(0).starts_with("x❤\u{fe0f}yZ"));
    for cell in &decoded.row(0)[..5] {
        assert_eq!(cell.fg, canvas::DEFAULT_COLOR);
        assert_eq!(cell.bg, canvas::DEFAULT_COLOR);
        assert_eq!(cell.attrs, 0);
    }
    assert!(!text.contains("  "));
}

#[test]
fn an_unchanged_cluster_row_emits_nothing() {
    let mut presenter = ScreenPresenter::default();
    let rows = ["x❤\u{fe0f}y e\u{301}", "plain"];
    present(&mut presenter, frame(&rows, 20, 3));
    let output = present(&mut presenter, frame(&rows, 20, 3));
    assert!(
        !contains(&output, "❤".as_bytes()),
        "{:?}",
        String::from_utf8_lossy(&output)
    );
    assert!(!contains(&output, b"plain"));
}

#[test]
fn a_filled_emoji_row_never_writes_past_the_terminal_width() {
    use unicode_width::UnicodeWidthStr;
    let mut presenter = ScreenPresenter::default();
    let hearts = "// ".to_owned() + &"❤\u{fe0f}".repeat(20);
    let mut canvas = frame(&[hearts.as_str(), "fn x() {}"], 30, 3);
    canvas.fill_background(0, 0, 29, [38, 38, 38]);
    let output = present(&mut presenter, canvas);
    let text = String::from_utf8(output).unwrap();
    assert!(text.contains("\x1b[?7l") && text.contains("\x1b[?7h"));
    // Row 1 is everything between its cursor move and the next one.
    let row = text.split("\x1b[1;1H").nth(1).unwrap();
    let row = row.split("\x1b[2;1H").next().unwrap();
    let shown = pere_text::strip_ansi(row);
    assert!(shown.width() <= 30, "{} columns: {shown:?}", shown.width());
    assert!(text.contains("fn x() {}"));
}

#[test]
fn wide_glyph_changes_rewrite_the_whole_glyph() {
    let mut presenter = ScreenPresenter::default();
    present(&mut presenter, frame(&["a漢b"], 10, 2));
    let output = present(&mut presenter, frame(&["a字b"], 10, 2));
    let text = String::from_utf8_lossy(&output);
    assert!(text.contains("\x1b[1;2H\x1b[0m字"), "{text:?}");
}

#[derive(Default)]
struct CountingOutput {
    bytes: Vec<u8>,
    writes: usize,
    flushes: usize,
}
impl Write for CountingOutput {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.writes += 1;
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        self.flushes += 1;
        Ok(())
    }
}

fn count(output: &[u8], part: &str) -> usize {
    let part = part.as_bytes();
    output.windows(part.len()).filter(|w| *w == part).count()
}

#[test]
fn terminal_pointer_hint_changes_only_with_hover_state() {
    for tmux in [false, true] {
        let mut presenter = ScreenPresenter::with_tmux(tmux);
        let mut canvas = Canvas::default();
        let mut frames = Vec::new();
        for hand in [true, true, false, false] {
            canvas.begin_frame(10, 2);
            canvas.text(0, 0, "link", 10);
            presenter.set_pointer_shape(hand);
            let mut output = CountingOutput::default();
            presenter.present(&mut output, &mut canvas).unwrap();
            assert_eq!((output.writes, output.flushes), (1, 1));
            frames.push(output.bytes);
        }
        let on = pointer_shape_sequence(true, tmux);
        let off = pointer_shape_sequence(false, tmux);
        assert_eq!(count(&frames[0], on), 1);
        assert_eq!(count(&frames[1], on) + count(&frames[1], off), 0);
        assert_eq!(count(&frames[2], off), 1);
        assert_eq!(count(&frames[3], on) + count(&frames[3], off), 0);
        // The sequence sits inside the synchronized update.
        for (frame, sequence) in [(&frames[0], on), (&frames[2], off)] {
            let text = String::from_utf8_lossy(frame);
            let at = text.find(sequence).unwrap();
            assert!(text.find("\x1b[?2026h").unwrap() < at);
            assert!(at < text.rfind("\x1b[?2026l").unwrap());
            assert!(text.ends_with("\x1b[?2026l"));
        }
    }
    assert_eq!(
        pointer_shape_sequence(true, true),
        "\x1bPtmux;\x1b\x1b]22;pointer\x1b\x1b\\\x1b\\"
    );
    assert_eq!(pointer_shape_sequence(true, false), "\x1b]22;pointer\x1b\\");
}

#[test]
fn a_pointer_change_allocates_nothing() {
    let mut presenter = ScreenPresenter::with_tmux(true);
    let mut canvas = Canvas::default();
    let mut output = CountingOutput::default();
    let mut frame = |presenter: &mut ScreenPresenter, hand: bool| {
        canvas.begin_frame(10, 2);
        canvas.text(0, 0, "link", 10);
        presenter.set_pointer_shape(hand);
        output.bytes.clear();
        presenter.present(&mut output, &mut canvas).unwrap();
    };
    for hand in [true, false, true] {
        frame(&mut presenter, hand);
    }
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        for hand in [false, true, false] {
            frame(&mut presenter, hand);
        }
    });
    assert_eq!(allocations, 0);
}

#[cfg(unix)]
#[test]
fn tmux_refresh_coalesces_reaps_and_cancels() {
    if !crate::test_fixtures::run_isolated(
        "tui::presenter::tests::tmux_refresh_coalesces_reaps_and_cancels",
        |_| {},
    ) {
        return;
    }
    use crate::test_fixtures::{FixtureDir, poll_until};
    let fixture = FixtureDir::new(&[("init", b"")]);
    fixture.executable(
        "tmux",
        br##"#!/bin/sh
if [ "$1" = list-clients ]; then
  if [ ! -f "$PERE_REFRESH_TEST/ready" ]; then
    echo $$ >> "$PERE_REFRESH_TEST/pids"
    exec sleep 30
  fi
  echo $$ >> "$PERE_REFRESH_TEST/pids"
  printf '/dev/client1\n/dev/client2\n'
else
  echo "$3" >> "$PERE_REFRESH_TEST/clients"
fi
"##,
    );
    fixture.prepend_to_path();
    // SAFETY: this runs in the run_isolated child, which runs only this test,
    // before it starts any thread that reads the environment.
    unsafe { std::env::set_var("PERE_REFRESH_TEST", fixture.path()) };
    let read_pids = || std::fs::read_to_string(fixture.path().join("pids")).unwrap_or_default();
    let alive = |pid: i32| {
        rustix::process::test_kill_process(rustix::process::Pid::from_raw(pid).unwrap()).is_ok()
    };
    let mut owner = TmuxRefresh::default();
    owner.request(Some("%1".as_ref()));
    poll_until(|| (!read_pids().is_empty()).then_some(()), "first child");
    let first: i32 = read_pids().trim().parse().unwrap();
    for _ in 0..100 {
        owner.request(Some("%1".as_ref()));
    }
    assert_eq!(read_pids().lines().count(), 1);
    assert!(alive(first));
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            owner.poll();
        }
    });
    assert_eq!(allocations, 0);
    std::fs::write(fixture.path().join("ready"), b"").unwrap();
    poll_until(
        || {
            owner.poll();
            (!alive(first)).then_some(())
        },
        "deadline reaping",
    );
    poll_until(
        || {
            owner.poll();
            std::fs::read_to_string(fixture.path().join("clients"))
                .is_ok_and(|s| s.lines().count() == 2)
                .then_some(())
        },
        "client refreshes",
    );
    assert_eq!(read_pids().lines().count(), 2);
    let clients = std::fs::read_to_string(fixture.path().join("clients")).unwrap();
    assert_eq!(
        clients.lines().collect::<Vec<_>>(),
        ["/dev/client1", "/dev/client2"]
    );
    poll_until(
        || {
            owner.poll();
            owner.job.is_none().then_some(())
        },
        "refresh completion",
    );

    std::fs::remove_file(fixture.path().join("ready")).unwrap();
    let cancellation_due = Instant::now() + TMUX_REFRESH_LIMIT / 2;
    owner.request(Some("%1".as_ref()));
    poll_until(
        || (read_pids().lines().count() == 3).then_some(()),
        "shutdown child",
    );
    let last: i32 = read_pids().lines().last().unwrap().parse().unwrap();
    assert!(alive(last));
    assert!(Instant::now() < cancellation_due);
    drop(owner);
    let cancelled = poll_until(
        || {
            let gone = !alive(last);
            let before_cutoff = Instant::now() < cancellation_due;
            (gone || !before_cutoff).then_some(gone && before_cutoff)
        },
        "shutdown cancellation",
    );
    assert!(
        cancelled,
        "child was not reaped before the cancellation cutoff"
    );
}

#[test]
fn memory_transport_clones_share_physical_resize() {
    let shared = std::rc::Rc::new(std::cell::RefCell::new(
        crate::tui::tests::support::TestOutput::new(),
    ));
    let mut first = UiOutput::memory(std::rc::Rc::clone(&shared));
    let mut clone = first.clone_transport();
    assert_eq!(first.size().unwrap(), (100, 30));
    shared.borrow_mut().size = (54, 20);
    assert_eq!(clone.physical_size().unwrap(), (54, 20));
    assert_eq!(clone.size().unwrap(), (54, 20));
    assert_eq!(first.size().unwrap(), (54, 20));
}
