use super::*;
use crate::mode::ModeCapabilities as _;
use crate::{document::Affinity, resource::ResourceData, tui::App};

fn navigation() -> Navigation {
    let path = Path::new("point-information.org");
    Navigation::new(
        App::new("* Point\n", path, 80, 24),
        None,
        false,
        path.to_owned(),
    )
}

fn at<'a>(navigation: &Navigation, position: &'a LiteralPosition) -> Target<'a> {
    Target {
        window: navigation.selected_window_ref(),
        runtime: navigation
            .displayed_identity
            .as_ref()
            .unwrap()
            .runtime()
            .unwrap(),
        source: Source {
            mode: &pere_lang::modes::RUST_MODE,
            path: Path::new("point.rs"),
            position,
        },
    }
}

fn ready(controller: &mut Controller, value: Option<&str>) {
    let value = value.map(|plain| Value {
        plain: plain.to_owned(),
        styled: None,
        generation: crate::faces::generation(),
    });
    let mut job = WorkerJob::spawn("Point information fixture", move |_| Ok(value));
    job.wait_ready();
    controller.job = Some(job);
    controller.due = None;
}

#[test]
fn cached_signature_uses_the_actual_mode_and_named_syntax_faces() {
    let navigation = navigation();
    let resource = ResourceData::new(b"fn answer()".to_vec(), None);
    let position = LiteralPosition::new(&resource, 3, Affinity::Before).unwrap();
    let target = || {
        let mut target = at(&navigation, &position);
        target.source.path = Path::new("misleading.txt");
        target
    };
    let signature = "fn answer() -> usize";
    let mut controller = Controller::default();
    let now = Instant::now();
    controller.poll(Some(target()), now);
    ready(&mut controller, Some(signature));
    controller.poll(Some(target()), now);

    let (file, problems) = crate::tui::theme::parse_faces_file(
        "[faces]\nsyntax-keyword-storage = { fg = \"#ff0000\", bold = true }\n",
    );
    assert!(problems.is_empty(), "{problems:?}");
    crate::faces::activate(&[&file.faces]);
    let colours = crate::faces::syntax_colours();
    controller.poll(Some(target()), now);
    controller.job.as_mut().unwrap().wait_ready();
    controller.poll(Some(target()), now);
    let actual = controller.echo(Some(target())).unwrap();
    assert_eq!(actual.plain, signature);
    let actual = actual.styled.unwrap().to_owned();

    let mode = &pere_lang::modes::RUST_MODE;
    let mut expected = String::new();
    super::super::visit_tree_rows(
        signature.as_bytes(),
        mode,
        mode.highlight().tree_sitter().unwrap(),
        colours,
        &crate::worker::WorkerPermit::for_test(),
        |row, ending| {
            expected.push_str(row);
            assert!(ending.is_empty());
            Ok(())
        },
    )
    .unwrap();
    let mut baseline = String::new();
    super::super::visit_tree_rows(
        signature.as_bytes(),
        mode,
        mode.highlight().tree_sitter().unwrap(),
        Default::default(),
        &crate::worker::WorkerPermit::for_test(),
        |row, _| {
            baseline.push_str(row);
            Ok(())
        },
    )
    .unwrap();
    crate::faces::activate(&[]);
    assert_eq!(pere_text::strip_ansi(&actual), signature);
    let mut canvas = super::super::canvas::Canvas::new(100, 3);
    canvas.text(0, 0, &actual, 100);
    canvas.text(1, 0, &expected, 100);
    canvas.text(2, 0, &baseline, 100);
    assert_ne!(
        canvas.row(1),
        canvas.row(2),
        "the named face changes the visitor output"
    );
    assert_eq!(canvas.row(0), canvas.row(1));
}

#[test]
fn a_theme_change_keeps_the_plain_reply_of_a_completed_hover() {
    let navigation = navigation();
    let resource = ResourceData::new(b"let index: usize".to_vec(), None);
    let position = LiteralPosition::new(&resource, 4, Affinity::Before).unwrap();
    let mut controller = Controller::default();
    let now = Instant::now();
    controller.poll(Some(at(&navigation, &position)), now);
    ready(&mut controller, Some("let index: usize"));
    let old_generation = crate::faces::generation();
    assert_ne!(crate::faces::show_emphasis_markers(), old_generation);

    controller.poll(Some(at(&navigation, &position)), now);
    assert_eq!(
        controller
            .echo(Some(at(&navigation, &position)))
            .map(|text| text.plain),
        Some("let index: usize"),
        "a completed LSP reply is retained for style-only refresh"
    );
}

#[test]
fn a_theme_change_does_not_restart_an_in_flight_hover() {
    let navigation = navigation();
    let resource = ResourceData::new(b"let index: usize".to_vec(), None);
    let position = LiteralPosition::new(&resource, 4, Affinity::Before).unwrap();
    let mut controller = Controller::default();
    let now = Instant::now();
    controller.poll(Some(at(&navigation, &position)), now);
    let old_generation = crate::faces::generation();
    let (release, waiting) = std::sync::mpsc::channel();
    controller.job = Some(WorkerJob::spawn("Delayed point information", move |_| {
        waiting.recv().unwrap();
        Ok(Some(Value {
            plain: "let index: usize".to_owned(),
            styled: Some("old colors".to_owned()),
            generation: old_generation,
        }))
    }));
    let new_generation = crate::faces::show_emphasis_markers();
    assert_ne!(old_generation, new_generation);
    controller.poll(Some(at(&navigation, &position)), now);
    assert!(controller.job.is_some(), "the hover remains in flight");
    release.send(()).unwrap();
    controller.job.as_mut().unwrap().wait_ready();
    controller.poll(Some(at(&navigation, &position)), now);
    let echo = controller.echo(Some(at(&navigation, &position))).unwrap();
    assert_eq!(echo.plain, "let index: usize");
    assert_eq!(echo.styled, None, "old colors cannot be published");
    assert!(controller.job.is_some(), "only style work is restarted");
}

#[test]
fn motion_debounces_and_ready_results_cannot_reach_a_different_point() {
    let navigation = navigation();
    let resource = ResourceData::new(b"alpha beta".to_vec(), None);
    let first = LiteralPosition::new(&resource, 0, Affinity::Before).unwrap();
    let next = LiteralPosition::new(&resource, 6, Affinity::Before).unwrap();
    let mut controller = Controller::default();
    let now = Instant::now();
    assert!(!controller.poll(Some(at(&navigation, &first)), now));
    assert_eq!(controller.due(), Some(now + IDLE_DELAY));
    let moved = now + Duration::from_millis(300);
    assert!(!controller.poll(Some(at(&navigation, &next)), moved));
    assert_eq!(controller.due(), Some(moved + IDLE_DELAY));
    ready(&mut controller, Some("let beta: usize"));
    assert!(controller.poll(Some(at(&navigation, &next)), moved));
    assert_eq!(
        controller
            .echo(Some(at(&navigation, &next)))
            .map(|text| text.plain),
        Some("let beta: usize")
    );
    assert_eq!(
        controller.echo(Some(at(&navigation, &first))),
        None,
        "drawing rejects point movement before the next owner poll"
    );
    assert_eq!(controller.due(), None);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..32 {
            assert!(!controller.poll(Some(at(&navigation, &next)), moved));
            assert!(controller.echo(Some(at(&navigation, &next))).is_some());
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn replaced_snapshots_and_windows_revoke_queued_hover_answers() {
    let navigation = navigation();
    let resource = ResourceData::new(b"alpha".to_vec(), None);
    let first = LiteralPosition::new(&resource, 0, Affinity::Before).unwrap();
    let replaced = ResourceData::new(b"alpha".to_vec(), None);
    let next = LiteralPosition::new(&replaced, 0, Affinity::Before).unwrap();
    let mut controller = Controller::default();
    let now = Instant::now();
    controller.poll(Some(at(&navigation, &first)), now);
    ready(&mut controller, Some("old type"));
    controller.poll(Some(at(&navigation, &next)), now);
    assert_eq!(controller.echo(Some(at(&navigation, &next))), None);
    assert!(controller.job.is_none());
    ready(&mut controller, Some("old window"));
    let mut other = at(&navigation, &next);
    other.window.window = super::super::window::WindowId::new(1, 0);
    controller.poll(Some(other), now);
    assert_eq!(controller.value, None);
    assert!(controller.job.is_none());
    controller.poll(None, now);
    assert_eq!(controller.due(), None);
    assert!(controller.capture.is_none());
}

#[test]
fn replacing_the_mode_revokes_a_cached_result() {
    let navigation = navigation();
    let resource = ResourceData::new(b"alpha".to_vec(), None);
    let position = LiteralPosition::new(&resource, 0, Affinity::Before).unwrap();
    let mut controller = Controller::default();
    let now = Instant::now();
    controller.poll(Some(at(&navigation, &position)), now);
    ready(&mut controller, Some("old type"));
    controller.poll(Some(at(&navigation, &position)), now);
    let mut replacement = at(&navigation, &position);
    replacement.source.mode = &pere_lang::modes::PYTHON_MODE;
    assert!(controller.echo(Some(replacement)).is_none());
    let mut replacement = at(&navigation, &position);
    replacement.source.mode = &pere_lang::modes::PYTHON_MODE;
    controller.poll(Some(replacement), now);
    assert!(controller.value.is_none());
    assert_eq!(controller.due(), Some(now + IDLE_DELAY));
}

#[test]
fn empty_results_retry_later_without_an_expired_deadline() {
    let navigation = navigation();
    let resource = ResourceData::new(b"alpha".to_vec(), None);
    let position = LiteralPosition::new(&resource, 0, Affinity::Before).unwrap();
    let mut controller = Controller::default();
    let now = Instant::now();
    controller.poll(Some(at(&navigation, &position)), now);
    ready(&mut controller, None);
    assert!(controller.poll(Some(at(&navigation, &position)), now));
    assert_eq!(controller.due(), Some(now + EMPTY_RETRY));
    assert!(!controller.poll(Some(at(&navigation, &position)), now + IDLE_DELAY));
    assert!(controller.job.is_none());
}

#[test]
fn real_source_facts_and_idle_polling_do_not_allocate() {
    use crate::tui::{
        SourceView,
        motion::CursorWindow,
        navigation::{Buffer, Leave},
    };
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/lib.rs");
    let link = crate::tui::FileLink {
        path: path.clone(),
        revision: None,
        line: Some(1),
        column: Some(1),
        search: None,
    };
    let mut source = SourceView::open(&link, 80, 24).unwrap();
    source.put_character_point(0);
    let mut navigation = navigation();
    navigation.switch_buffer(
        (path, None),
        Buffer::Source(Box::new(source)),
        Leave::FORWARD,
    );
    let mut controller = Controller::default();
    let now = Instant::now();
    assert!(
        target(&navigation).is_some(),
        "the mode exposes exact source facts"
    );
    controller.poll(target(&navigation), now);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..32 {
            assert!(!controller.poll(target(&navigation), now));
            assert_eq!(controller.echo(target(&navigation)), None);
        }
    });
    assert_eq!(allocations, 0);
}
