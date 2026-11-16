//! Manual source scrolling benchmark: `cargo test --release source_scroll_harness -- --ignored --nocapture`.
//! Set `PERE_SCROLL_FILE` to profile another file, `PERE_SCROLL_SWEEP=1` for
//! bidirectional bursts, `PERE_SCROLL_COLS`/`PERE_SCROLL_ROWS` for viewport size, and
//! `PERE_SCROLL_TRUNCATE=1` to scroll with line wrapping off (truncated rows).
//! A sweep asserts the frame budget (`FRAME_BUDGET`, 8 ms) unless `PERE_SCROLL_BUDGET=report`, which
//! only counts the frames over budget (`over_8ms=`) so a comparison run can
//! finish every case.

use super::*;
use crate::tui::frame_timing::FRAME_BUDGET;
use crate::tui::presenter::ScreenPresenter;
use std::hash::{DefaultHasher, Hasher};

#[derive(Default)]
struct ScrollEvidence {
    frames: DefaultHasher,
    movements: DefaultHasher,
}

impl ScrollEvidence {
    fn frame(&mut self, bytes: &[u8]) {
        self.frames.write(&(bytes.len() as u64).to_le_bytes());
        self.frames.write(bytes);
    }

    fn movement(
        &mut self,
        point: usize,
        top_position: Option<(usize, usize)>,
        part: Option<(usize, usize)>,
        column: Option<(usize, usize)>,
        source: Option<(usize, usize)>,
        horizontal_offset: usize,
    ) {
        for value in [point, horizontal_offset] {
            self.movements.write(&(value as u64).to_le_bytes());
        }
        for value in [top_position, part, column, source] {
            match value {
                Some((line, offset)) => {
                    self.movements.write(&[1]);
                    self.movements.write(&(line as u64).to_le_bytes());
                    self.movements.write(&(offset as u64).to_le_bytes());
                }
                None => self.movements.write(&[0]),
            }
        }
    }

    fn frame_hash(&self) -> String {
        format!("{:016x}", self.frames.finish())
    }

    fn movement_hash(&self) -> String {
        format!("{:016x}", self.movements.finish())
    }
}

#[derive(Clone, Copy)]
enum ScrollInput {
    Arrow,
    Page,
    Wheel,
}

impl ScrollInput {
    fn event(self, down: bool) -> Event {
        match self {
            Self::Arrow => Event::Key(KeyEvent::new(
                if down { KeyCode::Down } else { KeyCode::Up },
                KeyModifiers::NONE,
            )),
            Self::Page => Event::Key(KeyEvent::new(
                if down {
                    KeyCode::PageDown
                } else {
                    KeyCode::PageUp
                },
                KeyModifiers::NONE,
            )),
            Self::Wheel => Event::Mouse(MouseEvent {
                kind: if down {
                    MouseEventKind::ScrollDown
                } else {
                    MouseEventKind::ScrollUp
                },
                column: 5,
                row: 10,
                modifiers: KeyModifiers::NONE,
            }),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Arrow => "arrow",
            Self::Page => "page",
            Self::Wheel => "wheel",
        }
    }
}

fn missing_visible_chunks(view: &SourceView) -> usize {
    let end = (view.top + view.viewport()).min(view.visible.len);
    (view.top..end)
        .filter_map(|row| view.visible.line_at(row))
        .map(|line| (line - 1) / CHUNK)
        .collect::<HashSet<_>>()
        .into_iter()
        .filter(|chunk| !view.cache.contains_key(chunk))
        .count()
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Sweep {
    Off,
    AssertBudget,
    ReportBudget,
}

fn percentile(samples: &[u128], percentile: usize) -> u128 {
    samples[(samples.len() - 1) * percentile / 100]
}

/// The harness terminal size and whether its rows are truncated (wrapping off).
#[derive(Clone, Copy)]
struct Screen {
    width: usize,
    height: usize,
    truncate: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Preparation {
    Cold,
    Settled,
    HeldReflow,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BodyMode {
    Full,
    Retained,
    VerifyFull,
    VerifyRetained,
}

fn begin_full(frame: &mut Canvas, _: &ScreenPresenter, screen: Screen, layout: FrameLayout) {
    frame.plan_layout(layout, &[(layout.window, layout.rects.total)], &[], &[]);
    frame.begin_frame(screen.width, screen.height);
}

fn begin_retained(
    frame: &mut Canvas,
    presenter: &ScreenPresenter,
    screen: Screen,
    layout: FrameLayout,
) {
    let presented = presenter.keeps_image(frame);
    frame.begin_retained((screen.width, screen.height), layout, presented);
}

fn verify_full_image(
    view: &mut SourceView,
    frame: &mut Canvas,
    presenter: &ScreenPresenter,
    buffer: super::super::buffer_store::BufferId,
    screen: Screen,
) {
    let expected = presenter.presented_image(frame);
    frame.begin_frame(screen.width, screen.height);
    frame.positions.buffer = Some(buffer);
    view.draw(frame).expect("draw full-paint control");
    super::super::draw_echo_area(frame, None, None, None);
    frame.assert_image(&expected, "retained scroll versus full paint");
    frame.verified_surface();
}

fn skip_full_image(
    _: &mut SourceView,
    _: &mut Canvas,
    _: &ScreenPresenter,
    _: super::super::buffer_store::BufferId,
    _: Screen,
) {
}

#[test]
fn scroll_evidence_distinguishes_frame_boundaries_and_movement_order() {
    let mut first = ScrollEvidence::default();
    first.frame(b"ab");
    first.frame(b"c");
    first.movement(1, None, Some((1, 0)), None, None, 0);
    first.movement(3, None, Some((3, 1)), None, None, 0);
    let mut second = ScrollEvidence::default();
    second.frame(b"a");
    second.frame(b"bc");
    second.movement(3, None, Some((3, 1)), None, None, 0);
    second.movement(1, None, Some((1, 0)), None, None, 0);
    assert_ne!(first.frame_hash(), second.frame_hash());
    assert_ne!(first.movement_hash(), second.movement_hash());
    let mut changed_paint = ScrollEvidence::default();
    changed_paint.frame(b"ax");
    changed_paint.frame(b"c");
    assert_ne!(first.frame_hash(), changed_paint.frame_hash());
    let mut projection_rows = Vec::with_capacity(1);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        first.frame(b"painted frame");
        first.movement(1, None, Some((1, 0)), None, None, 0);
        projection_rows.push(2);
    });
    assert_eq!(allocations, 0);
}

#[test]
fn scroll_movement_evidence_detects_point_and_viewport_changes() {
    let mut baseline = ScrollEvidence::default();
    baseline.movement(10, Some((7, 0)), Some((10, 0)), None, Some((100, 0)), 0);
    let mut point = ScrollEvidence::default();
    point.movement(11, Some((7, 0)), Some((10, 0)), None, Some((100, 0)), 0);
    let mut viewport = ScrollEvidence::default();
    viewport.movement(10, Some((8, 0)), Some((10, 0)), None, Some((100, 0)), 0);
    assert_ne!(baseline.movement_hash(), point.movement_hash());
    assert_ne!(baseline.movement_hash(), viewport.movement_hash());
}

fn run_scroll(
    path: &Path,
    input: ScrollInput,
    steps: usize,
    preparation: Preparation,
    sweep_mode: Sweep,
    screen: Screen,
    body_mode: BodyMode,
) {
    let Screen {
        width,
        height,
        truncate,
    } = screen;
    let link = FileLink {
        path: path.to_owned(),
        revision: None,
        line: None,
        search: None,
        column: None,
    };
    let sweep = sweep_mode != Sweep::Off;
    // Package faces (the modeline icon) styled as the binary styles them once
    // start-up composes its catalog's faces.
    crate::test_fixtures::activate_catalog_faces();
    let mut view = SourceView::open(&link, width, height).expect("open source file");
    if truncate {
        use crate::tui::line_wrap::{Defaults, LineWrapOwner, Style};
        view.configure_line_wrap(Defaults { style: Style::Off });
    }
    // Use the real registry authority, as run_core does, so this benchmark
    // includes visible copied-cell construction rather than the unbound path.
    let mut store = super::super::buffer_store::BufferStore::default();
    let registered = store
        .register(
            super::super::buffer_store::Provisional {
                key: (path.to_owned(), None).into(),
                payload: (),
            },
            view.buffer.major_mode,
        )
        .expect("register source fixture");
    let runtime = registered.lease.runtime();
    store
        .admit_resource(runtime, view.buffer.resource.clone())
        .unwrap();
    store.activate(runtime).unwrap();
    if sweep {
        let middle = view.total / 2;
        view.go_to(middle);
    }
    let warmup_started = Instant::now();
    if preparation != Preparation::Cold {
        view.wait_for_frame_fixture();
    }
    if preparation == Preparation::Settled && view.full_eligible {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !view.fully_cached && Instant::now() < deadline {
            view.poll();
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(view.fully_cached, "full source cache did not arrive");
    }
    let release_reflow = if preparation == Preparation::HeldReflow {
        view.projection_window = Some(0..view.total);
        Some(super::tests::hold_reflow(&mut view, || {
            Err("test reflow released".into())
        }))
    } else {
        None
    };
    let warmup_ms = warmup_started.elapsed().as_millis();
    let prepared_full_cache = view.fully_cached;
    let mut paint_issue = (!prepared_full_cache).then_some("full cache unavailable");
    let mut evidence = ScrollEvidence::default();
    let initial_line = view.point;
    let mut lowest_line = initial_line;
    let mut highest_line = initial_line;
    let mut samples = Vec::with_capacity(steps);
    let mut projection_rows = Vec::with_capacity(steps);
    let mut misses = 0;
    let mut emitted_bytes = 0;
    let mut eligible_frames = 0;
    let mut shifted_frames = 0;
    let mut terminal_scroll_frames = 0;
    let mut frame = super::super::Canvas::default();
    let mut painted = Vec::with_capacity(16 * 1024);
    let mut presenter = super::super::ScreenPresenter::new(true);
    let mut presented_layout: Option<FrameLayout> = None;
    let begin = match body_mode {
        BodyMode::Full | BodyMode::VerifyFull => begin_full,
        BodyMode::Retained | BodyMode::VerifyRetained => begin_retained,
    };
    let verify = match body_mode {
        BodyMode::VerifyFull | BodyMode::VerifyRetained => verify_full_image,
        BodyMode::Full | BodyMode::Retained => skip_full_image,
    };
    // Slowest frame: total, step, and its handle, poll and draw parts (µs).
    let mut worst = (0, 0, 0, 0, 0);
    for step in 0..steps {
        let down = !sweep || matches!(step / (steps / 4).max(1), 0 | 3);
        let started = Instant::now();
        let event = input.event(down);
        let geometry = match event {
            Event::Mouse(mouse) => presented_layout.and_then(|layout| {
                layout
                    .route_mouse(mouse)
                    .map(|routed| (layout, routed.target))
            }),
            _ => None,
        };
        view.handle_in(event, geometry);
        let handled = Instant::now();
        view.poll();
        let polled = Instant::now();
        lowest_line = lowest_line.min(view.point);
        highest_line = highest_line.max(view.point);
        let layout = view.frame_layout();
        begin(&mut frame, &presenter, screen, layout);
        frame.positions.buffer = Some(runtime.buffer);
        view.draw(&mut frame).expect("draw source frame");
        eligible_frames += usize::from(frame.body_overlap_admitted());
        shifted_frames += usize::from(frame.body_shifted());
        super::super::draw_echo_area(&mut frame, None, None, None);
        let drawn = Instant::now();
        painted.clear();
        presenter.keep_presented_body(&mut frame);
        presenter
            .present(&mut painted, &mut frame)
            .expect("paint source frame");
        emitted_bytes += painted.len();
        terminal_scroll_frames += usize::from(presenter.last_terminal_scroll());
        presented_layout = Some(view.frame_layout());
        let total = started.elapsed().as_micros();
        // Evidence hashing is outside the measured frame interval.
        evidence.frame(&painted);
        projection_rows.push(view.top);
        evidence.movement(
            view.point,
            view.visible
                .line_at(view.top)
                .map(|line| (line, view.visible.part_at(view.top))),
            view.point_part,
            view.point_column,
            view.point_position.as_ref().map(|position| {
                (
                    position.byte(),
                    match position.affinity() {
                        crate::document::Affinity::Before => 0,
                        crate::document::Affinity::After => 1,
                    },
                )
            }),
            view.horizontal_offset,
        );
        if total > worst.0 {
            worst = (
                total,
                step,
                (handled - started).as_micros(),
                (polled - handled).as_micros(),
                (drawn - polled).as_micros(),
            );
        }
        samples.push(total);
        misses += missing_visible_chunks(&view);
        if paint_issue.is_none() {
            paint_issue = if misses != 0 {
                Some("visible syntax missing")
            } else if view.waiting() {
                Some("view preparation pending")
            } else if view.literal_style_job.is_some() {
                Some("large-line styling pending")
            } else {
                None
            };
        }
        verify(&mut view, &mut frame, &presenter, runtime.buffer, screen);
    }
    let witness = view.position_witness(runtime.buffer, view.frame_layout());
    assert!(
        frame.positions.current(&witness),
        "source map authority missing"
    );
    assert!(
        (witness.body.y..witness.body.y + witness.body.height).any(|row| {
            (witness.body.x..witness.body.x + witness.body.width)
                .any(|column| frame.positions.hit(&witness, row, column).is_some())
        }),
        "mapped source benchmark has no copied cells"
    );
    assert!(
        highest_line > initial_line,
        "scroll input did not move down"
    );
    if sweep {
        assert!(lowest_line < initial_line, "scroll input did not move up");
    }
    if let Some(release) = release_reflow {
        release.send(()).unwrap();
    }
    if preparation == Preparation::HeldReflow && body_mode == BodyMode::VerifyRetained {
        assert_eq!(
            eligible_frames, 0,
            "pending reflow cannot admit body overlap"
        );
    }
    assert_eq!(
        eligible_frames, shifted_frames,
        "admitted overlap must be reused"
    );
    if matches!(body_mode, BodyMode::Full | BodyMode::VerifyFull) {
        assert_eq!(shifted_frames, 0, "full paint must not reuse body rows");
    } else if preparation == Preparation::Settled
        && matches!(input, ScrollInput::Arrow | ScrollInput::Wheel)
    {
        assert!(
            eligible_frames > 0 && shifted_frames > 0,
            "settled scroll did not reuse rows"
        );
        assert!(
            terminal_scroll_frames > 0,
            "settled scroll did not move the terminal"
        );
    }
    if matches!(body_mode, BodyMode::VerifyFull | BodyMode::VerifyRetained) {
        return;
    }
    samples.sort_unstable();
    let over_budget = samples
        .iter()
        .filter(|sample| **sample >= FRAME_BUDGET.as_micros())
        .count();
    let settle_started = Instant::now();
    let deadline = settle_started + Duration::from_secs(10);
    while missing_visible_chunks(&view) != 0 && Instant::now() < deadline {
        view.poll();
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(
        missing_visible_chunks(&view),
        0,
        "visible syntax never arrived"
    );
    eprintln!(
        "{} {}{} size={}x{} steps={} lines={}-{} frame_us p50={} p95={} p99={} max={} over_8ms={} output_kib={} output_bytes={} eligible_frames={} shifted_frames={} terminal_scroll_frames={} cache_misses={} warmup_ms={} settle_ms={} full_cache={} worst_step={} worst_handle_us={} worst_poll_us={} worst_draw_us={}",
        input.name(),
        if preparation == Preparation::Cold {
            "cold"
        } else if view.full_eligible {
            "warm"
        } else {
            "settled"
        },
        if sweep { " sweep" } else { "" },
        width,
        height,
        steps,
        lowest_line,
        highest_line,
        percentile(&samples, 50),
        percentile(&samples, 95),
        percentile(&samples, 99),
        samples[samples.len() - 1],
        over_budget,
        emitted_bytes / 1024,
        emitted_bytes,
        eligible_frames,
        shifted_frames,
        terminal_scroll_frames,
        misses,
        warmup_ms,
        settle_started.elapsed().as_millis(),
        view.fully_cached,
        worst.1,
        worst.2,
        worst.3,
        worst.4,
    );
    eprintln!(
        "PERE_SCROLL_V2 {}",
        serde_json::json!({
            "version": 2,
            "input": input.name(),
            "preparation": if preparation == Preparation::Cold { "cold" } else { "settled" },
            "size": format!("{width}x{height}"),
            "recipe": if sweep { "sweep" } else { "forward" },
            "steps": steps,
            "wrap": if truncate { "off" } else { "indented" },
            "body": if body_mode == BodyMode::Full { "full" } else { "retained" },
            "fixture": std::env::var("PERE_SCROLL_FIXTURE_SHA256").unwrap_or_else(|_| "unreported".into()),
            "theme": "default",
            "full_eligible": view.full_eligible,
            "full_cache": prepared_full_cache,
            "paint_coverage": if preparation == Preparation::Cold { "cold" } else if paint_issue.is_none() { "complete" } else { "unsupported" },
            "paint_issue": if preparation == Preparation::Cold { Some("asynchronous cold syntax") } else { paint_issue },
            "frame_hash": evidence.frame_hash(),
            "movement_hash": evidence.movement_hash(),
            "projection_rows": projection_rows,
            "p50": percentile(&samples, 50),
            "p95": percentile(&samples, 95),
            "max": samples[samples.len() - 1],
            "over_8ms": over_budget,
        })
    );
    if sweep_mode == Sweep::AssertBudget {
        assert!(
            over_budget == 0,
            "source scroll frame exceeded the {FRAME_BUDGET:?} budget"
        );
    }
}

#[test]
fn retained_scroll_harness_matches_full_paint() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/tui/pulse.rs");
    for width in [100, 54] {
        for preparation in [Preparation::HeldReflow, Preparation::Settled] {
            for mode in [BodyMode::VerifyFull, BodyMode::VerifyRetained] {
                run_scroll(
                    &path,
                    ScrollInput::Wheel,
                    80,
                    preparation,
                    Sweep::ReportBudget,
                    Screen {
                        width,
                        height: 30,
                        truncate: false,
                    },
                    mode,
                );
            }
        }
    }
}

#[test]
#[ignore = "manual source scrolling benchmark"]
fn source_scroll_harness() {
    let path = std::env::var_os("PERE_SCROLL_FILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("src/tui/source_view.rs"));
    assert!(path.is_file(), "missing source file: {}", path.display());
    let sweep = std::env::var("PERE_SCROLL_SWEEP").is_ok_and(|value| value == "1");
    let sweep_mode = match (
        sweep,
        std::env::var("PERE_SCROLL_BUDGET").is_ok_and(|value| value == "report"),
    ) {
        (false, _) => Sweep::Off,
        (true, false) => Sweep::AssertBudget,
        (true, true) => Sweep::ReportBudget,
    };
    let width = std::env::var("PERE_SCROLL_COLS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(100);
    let height = std::env::var("PERE_SCROLL_ROWS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(30);
    assert!(width >= 40 && height >= 16);
    let truncate = std::env::var("PERE_SCROLL_TRUNCATE").is_ok_and(|value| value == "1");
    let body_mode = if std::env::var("PERE_SCROLL_FULL_PAINT").is_ok_and(|value| value == "1") {
        BodyMode::Full
    } else {
        BodyMode::Retained
    };
    let screen = Screen {
        width,
        height,
        truncate,
    };
    eprintln!(
        "file={} bytes={} sweep={sweep} truncate={truncate}",
        path.display(),
        std::fs::metadata(&path).unwrap().len()
    );
    for (input, steps) in if sweep {
        [
            (ScrollInput::Arrow, 800),
            (ScrollInput::Page, 320),
            (ScrollInput::Wheel, 480),
        ]
    } else {
        [
            (ScrollInput::Arrow, 400),
            (ScrollInput::Page, 80),
            (ScrollInput::Wheel, 120),
        ]
    } {
        run_scroll(
            &path,
            input,
            steps,
            Preparation::Cold,
            sweep_mode,
            screen,
            body_mode,
        );
        run_scroll(
            &path,
            input,
            steps,
            Preparation::Settled,
            sweep_mode,
            screen,
            body_mode,
        );
    }
}
