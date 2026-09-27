//! Manual source scrolling benchmark: `cargo test --release source_scroll_harness -- --ignored --nocapture`.
//! Set `OV_SCROLL_FILE` to profile a different source file.

use super::*;

#[derive(Clone, Copy)]
enum ScrollInput {
    Arrow,
    Page,
    Wheel,
}

impl ScrollInput {
    fn event(self) -> Event {
        match self {
            Self::Arrow => Event::Key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)),
            Self::Page => Event::Key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE)),
            Self::Wheel => Event::Mouse(MouseEvent {
                kind: MouseEventKind::ScrollDown,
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

fn percentile(samples: &[u128], percentile: usize) -> u128 {
    samples[(samples.len() - 1) * percentile / 100]
}

fn run_scroll(path: &Path, input: ScrollInput, steps: usize, warm: bool) {
    let link = FileLink {
        path: path.to_owned(),
        revision: None,
        line: None,
        search: None,
    };
    let mut view = SourceView::open(&link, 100, 30).expect("open source file");
    let warmup_started = Instant::now();
    if warm {
        assert!(view.full_eligible, "file is not eligible for a full cache");
        let deadline = Instant::now() + Duration::from_secs(10);
        while !view.fully_cached && Instant::now() < deadline {
            view.poll();
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(view.fully_cached, "full source cache did not arrive");
    }
    let warmup_ms = warmup_started.elapsed().as_millis();
    let initial_line = view.point;
    let mut samples = Vec::with_capacity(steps);
    let mut misses = 0;
    let mut emitted_bytes = 0;
    let mut frame = Vec::with_capacity(16 * 1024);
    let mut painted = Vec::with_capacity(16 * 1024);
    let mut presenter = super::super::ScreenPresenter::default();
    for _ in 0..steps {
        let started = Instant::now();
        view.handle(input.event());
        frame.clear();
        view.draw(&mut frame).expect("draw source frame");
        painted.clear();
        let (_, _, body_start, viewport) = view.panel_geometry();
        presenter
            .present(
                &mut painted,
                &frame,
                100,
                30,
                1,
                body_start + viewport,
                None,
                None,
            )
            .expect("paint source frame");
        emitted_bytes += painted.len();
        samples.push(started.elapsed().as_micros());
        misses += missing_visible_chunks(&view);
        view.poll();
    }
    assert!(view.point > initial_line, "scroll input did not move point");
    samples.sort_unstable();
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
        "{} {} steps={} end_line={} frame_us p50={} p95={} p99={} max={} output_kib={} cache_misses={} warmup_ms={} settle_ms={} full_cache={}",
        input.name(),
        if warm { "warm" } else { "cold" },
        steps,
        view.point,
        percentile(&samples, 50),
        percentile(&samples, 95),
        percentile(&samples, 99),
        samples[samples.len() - 1],
        emitted_bytes / 1024,
        misses,
        warmup_ms,
        settle_started.elapsed().as_millis(),
        view.fully_cached,
    );
}

#[test]
#[ignore = "manual source scrolling benchmark"]
fn source_scroll_harness() {
    let path = std::env::var_os("OV_SCROLL_FILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("src/tui/source_view.rs"));
    assert!(path.is_file(), "missing source file: {}", path.display());
    let warm_eligible = path
        .extension()
        .is_some_and(|extension| extension == "el" || extension == "rs")
        && std::fs::read(&path).is_ok_and(|bytes| {
            bytes.len() <= 512 * 1024 && bytes.iter().filter(|byte| **byte == b'\n').count() > CHUNK
        });
    for (input, steps) in [
        (ScrollInput::Arrow, 400),
        (ScrollInput::Page, 80),
        (ScrollInput::Wheel, 120),
    ] {
        run_scroll(&path, input, steps, false);
        if warm_eligible {
            run_scroll(&path, input, steps, true);
        }
    }
}
