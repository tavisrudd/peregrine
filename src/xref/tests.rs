use super::*;
use crate::mode::{JSON_MODE, PYTHON_MODE, RUST_MODE, TSX_MODE};

#[test]
fn source_modes_ask_locals_then_dumb_jump() {
    let names: Vec<_> = backends(&RUST_MODE).map(|backend| backend.name()).collect();
    assert_eq!(
        names,
        [
            locals::Locals.name(),
            lsp::Lsp.name(),
            dumb_jump::DumbJump.name()
        ]
    );
    let python: Vec<_> = backends(&PYTHON_MODE)
        .map(|backend| backend.name())
        .collect();
    assert_eq!(python, [locals::Locals.name(), dumb_jump::DumbJump.name()]);
    assert!(available(&TSX_MODE, Search::Definitions));
    assert!(!available(&JSON_MODE, Search::Definitions));
}

#[test]
fn a_local_answers_before_the_project_search() {
    let text = "fn main() {\n    let width = 3;\n    width + 1\n}\n";
    let query = XrefQuery {
        catalog: crate::test_fixtures::catalog(),
        identifier: "width".into(),
        origin_line: 3,
        source: Some(Arc::new(ResourceBytes::new(text.as_bytes().to_vec()))),
        point: text.find("width +"),
        ..query(&RUST_MODE)
    };
    let found = find(Search::Definitions, &query, &WorkerPermit::for_test())
        .unwrap()
        .locations;
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].line, 2);
    assert_eq!(found[0].snippet, "let width = 3;");
    assert_eq!(found[0].column, Some(9));
}

fn query(mode: &'static MajorMode) -> XrefQuery {
    XrefQuery {
        catalog: crate::test_fixtures::catalog(),
        identifier: "key".into(),
        origin: PathBuf::from("/repo/source"),
        origin_line: 1,
        mode,
        root: PathBuf::from("/repo"),
        source: None,
        point: None,
    }
}

#[test]
fn name_offsets_skip_longer_symbols() {
    use crate::mode::EMACS_LISP_MODE;
    let first = |line, name, mode| name_offsets(line, name, mode).next();
    assert_eq!(first("let width = widths[w];", "w", &RUST_MODE), Some(19));
    assert_eq!(first("λ fn run() {}", "run", &RUST_MODE), Some(6));
    assert_eq!(
        first("(defun ov-run-x ov-run)", "ov-run", &EMACS_LISP_MODE),
        Some(16)
    );
    assert_eq!(first("nothing here", "run", &RUST_MODE), None);
}

#[test]
fn a_mode_without_backends_reports_no_definition_search() {
    let error = find(
        Search::Definitions,
        &query(&JSON_MODE),
        &WorkerPermit::for_test(),
    )
    .unwrap_err();
    assert_eq!(error, "No definition search for core/json-mode");
}

/// A backend that gives a fixed answer, or an error for line 0.
struct Fixed(&'static str, Option<usize>);

impl XrefBackend for Fixed {
    fn name(&self) -> Name {
        Name::core(self.0)
    }

    fn definitions(&self, _: &XrefQuery, _: &WorkerPermit) -> Result<Answer, String> {
        match self.1 {
            Some(0) => Err("broken".into()),
            Some(line) => Ok(Answer::Found(vec![Location {
                path: PathBuf::from("/repo/source"),
                line,
                column: None,
                snippet: String::new(),
            }])),
            None => Ok(Answer::Pass),
        }
    }

    fn references(&self, query: &XrefQuery, permit: &WorkerPermit) -> Result<Answer, String> {
        self.definitions(query, permit)
    }
}

static PASSES: Fixed = Fixed("xref-passes", None);
static FINDS: Fixed = Fixed("xref-finds", Some(3));
static LATER: Fixed = Fixed("xref-later", Some(9));
static BROKEN: Fixed = Fixed("xref-broken", Some(0));

/// A backend that answers only after a long time, unless cancelled.
struct Slow;

impl XrefBackend for Slow {
    fn name(&self) -> Name {
        Name::core("xref-slow")
    }

    fn definitions(&self, query: &XrefQuery, permit: &WorkerPermit) -> Result<Answer, String> {
        let started = std::time::Instant::now();
        while started.elapsed() < Duration::from_secs(5) {
            permit.check()?;
            std::thread::sleep(Duration::from_millis(5));
        }
        LATER.definitions(query, permit)
    }

    fn references(&self, query: &XrefQuery, permit: &WorkerPermit) -> Result<Answer, String> {
        self.definitions(query, permit)
    }
}

static SLOW: Slow = Slow;

/// A backend that only mentions the name, on line 5.
struct Mentioning;

impl XrefBackend for Mentioning {
    fn name(&self) -> Name {
        Name::core("xref-mentions")
    }

    fn definitions(&self, _: &XrefQuery, _: &WorkerPermit) -> Result<Answer, String> {
        Ok(Answer::Mentions(vec![Location {
            path: PathBuf::from("/repo/source"),
            line: 5,
            column: None,
            snippet: String::new(),
        }]))
    }
}

static MENTIONS: Mentioning = Mentioning;

/// A higher-priority backend that gives the project answer a head start.
struct Delayed;

impl XrefBackend for Delayed {
    fn name(&self) -> Name {
        Name::core("xref-delayed")
    }

    fn definitions(&self, query: &XrefQuery, permit: &WorkerPermit) -> Result<Answer, String> {
        std::thread::sleep(Duration::from_millis(20));
        permit.check()?;
        LATER.definitions(query, permit)
    }
}

static DELAYED: Delayed = Delayed;

fn ask_definitions(chain: &[&'static dyn XrefBackend]) -> Result<Found, String> {
    ask(
        Search::Definitions,
        chain.iter().copied(),
        &query(&RUST_MODE),
        &WorkerPermit::for_test(),
    )
}

#[test]
fn a_definite_answer_does_not_wait_for_a_stalled_higher_backend() {
    let started = Instant::now();
    let found = ask_definitions(&[&SLOW, &FINDS]).unwrap();
    assert_eq!(found.locations[0].line, 3);
    assert!(!found.mentions);
    // Allow scheduling slack around the grace, but reject the five-second
    // backend stall. The grace begins when ask observes the answer.
    assert!(started.elapsed() < BACKEND_GRACE + Duration::from_secs(1));
}

#[test]
fn a_higher_priority_answer_inside_the_grace_wins() {
    let chain: [&'static dyn XrefBackend; 2] = [&DELAYED, &FINDS];
    let found = ask_with_grace(
        Search::Definitions,
        chain.into_iter(),
        &query(&RUST_MODE),
        &WorkerPermit::for_test(),
        Some(Duration::from_secs(10)),
    )
    .unwrap();
    assert_eq!(found.locations[0].line, 9);
    assert!(!found.mentions);
}

#[test]
fn references_wait_for_a_stalled_higher_priority_backend() {
    let chain: [&'static dyn XrefBackend; 2] = [&SLOW, &FINDS];
    let found = ask(
        Search::References,
        chain.into_iter(),
        &query(&RUST_MODE),
        &WorkerPermit::for_test(),
    )
    .unwrap();
    assert_eq!(found.locations[0].line, 9);
    assert!(!found.mentions);
}

#[test]
fn backend_errors_do_not_hide_definitions_or_mentions() {
    let found = ask_definitions(&[&BROKEN, &FINDS]).unwrap();
    assert_eq!(found.locations[0].line, 3);
    assert!(!found.mentions);
    let found = ask_definitions(&[&BROKEN, &MENTIONS]).unwrap();
    assert_eq!(found.locations[0].line, 5);
    assert!(found.mentions);
    assert_eq!(
        ask_definitions(&[&BROKEN, &PASSES]).unwrap_err(),
        "core/xref-broken: broken"
    );
}

#[test]
fn all_empty_backends_keep_the_empty_result() {
    assert_eq!(ask_definitions(&[&PASSES, &PASSES]), Ok(Found::default()));
}

#[test]
fn mentions_answer_only_without_a_later_definition() {
    let permit = WorkerPermit::for_test();
    let ask_chain = |chain: &[&'static dyn XrefBackend]| {
        ask(
            Search::Definitions,
            chain.iter().copied(),
            &query(&RUST_MODE),
            &permit,
        )
        .unwrap()
    };
    let found = ask_chain(&[&MENTIONS, &FINDS]);
    assert_eq!((found.locations[0].line, found.mentions), (3, false));
    let found = ask_chain(&[&MENTIONS, &PASSES]);
    assert_eq!((found.locations[0].line, found.mentions), (5, true));
}

#[test]
fn the_first_backend_that_finds_answers() {
    let permit = WorkerPermit::for_test();
    let ask_chain = |chain: &[&'static dyn XrefBackend]| {
        ask(
            Search::Definitions,
            chain.iter().copied(),
            &query(&RUST_MODE),
            &permit,
        )
    };
    let lines = |found: Found| found.locations.iter().map(|at| at.line).collect::<Vec<_>>();
    assert_eq!(lines(ask_chain(&[&PASSES, &FINDS, &LATER]).unwrap()), [3]);
    assert_eq!(lines(ask_chain(&[&LATER, &FINDS]).unwrap()), [9]);
    assert_eq!(ask_chain(&[&PASSES]).unwrap(), Found::default());
    assert_eq!(
        ask_chain(&[&PASSES, &BROKEN]).unwrap_err(),
        "core/xref-broken: broken"
    );
    // A slow later backend does not hold up an earlier answer.
    let started = std::time::Instant::now();
    assert_eq!(lines(ask_chain(&[&PASSES, &FINDS, &SLOW]).unwrap()), [3]);
    assert!(started.elapsed() < Duration::from_secs(1));
}
enum Step {
    Publish(usize, Result<Answer, String>),
    Advance(Duration),
    PublishAfter(Duration, usize, Result<Answer, String>),
    Signal(std::sync::mpsc::Sender<()>),
    Wait(std::sync::mpsc::Receiver<()>),
}

struct TestClock {
    now: Instant,
    steps: std::collections::VecDeque<Step>,
    send: Vec<std::sync::mpsc::Sender<Result<Answer, String>>>,
}

impl BackendClock for TestClock {
    fn now(&self) -> Instant {
        self.now
    }

    fn wait(&mut self, jobs: &mut [BackendJob]) {
        match self
            .steps
            .pop_front()
            .expect("controller exceeded its policy script")
        {
            Step::Publish(index, answer) => {
                self.send[index].send(answer).unwrap();
                jobs[index].1.as_mut().unwrap().wait_ready();
            }
            Step::Advance(by) => self.now += by,
            Step::PublishAfter(by, index, answer) => {
                self.now += by;
                self.send[index].send(answer).unwrap();
                jobs[index].1.as_mut().unwrap().wait_ready();
            }
            Step::Signal(send) => send.send(()).unwrap(),
            Step::Wait(receive) => receive.recv_timeout(Duration::from_secs(2)).unwrap(),
        }
    }
}

fn gated_jobs(
    count: usize,
    steps: Vec<Step>,
) -> (
    Vec<BackendJob>,
    TestClock,
    Vec<std::sync::mpsc::Receiver<bool>>,
) {
    let mut jobs = Vec::new();
    let mut send = Vec::new();
    let mut stopped = Vec::new();
    for _ in 0..count {
        let (publish, receive) = std::sync::mpsc::channel();
        let (ack, finished) = std::sync::mpsc::channel();
        // Blocking fake backends use owned service threads so concurrent
        // tests cannot fill the finite pool with unopened gates.
        let job = WorkerJob::spawn_service("Gated xref", move |permit| {
            let answer = loop {
                if let Err(error) = permit.check() {
                    break Err(error);
                }
                match receive.recv_timeout(Duration::from_millis(2)) {
                    Ok(answer) => break answer,
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                        break Err("publisher dropped".into());
                    }
                }
            };
            let answer = permit.check().and(answer);
            let cancelled = permit.cancelled();
            drop(receive);
            let _ = ack.send(cancelled);
            answer
        });
        jobs.push((Name::core("xref-gated"), Some(job)));
        send.push(publish);
        stopped.push(finished);
    }
    (
        jobs,
        TestClock {
            now: Instant::now(),
            steps: steps.into(),
            send,
        },
        stopped,
    )
}

fn locations(line: usize) -> Vec<Location> {
    vec![Location {
        path: "/repo/mention.rs".into(),
        line,
        column: Some(1),
        snippet: "needle".into(),
    }]
}

fn mention(line: usize) -> Answer {
    Answer::Mentions(locations(line))
}

fn defined(line: usize) -> Answer {
    Answer::Found(locations(line))
}

fn run_script(
    search: Search,
    count: usize,
    steps: Vec<Step>,
) -> (
    Result<Found, String>,
    TestClock,
    Vec<std::sync::mpsc::Receiver<bool>>,
) {
    let (jobs, mut clock, stopped) = gated_jobs(count, steps);
    let result = ask_jobs(jobs, &WorkerPermit::for_test(), search.grace(), &mut clock);
    assert!(
        clock.steps.is_empty(),
        "result returned before its scripted boundary"
    );
    (result, clock, stopped)
}

fn check_stopped(stopped: &[std::sync::mpsc::Receiver<bool>], cancelled: &[bool]) {
    assert_eq!(stopped.len(), cancelled.len());
    for (index, (receive, expected)) in stopped.iter().zip(cancelled).enumerate() {
        assert_eq!(
            receive.recv_timeout(Duration::from_secs(2)).unwrap(),
            *expected,
            "backend {index}"
        );
    }
}

#[test]
fn mentions_stop_at_the_usable_answer_horizon_and_cancel_pending_jobs() {
    let (jobs, mut clock, stopped) = gated_jobs(
        2,
        vec![
            Step::Publish(1, Ok(mention(5))),
            Step::Advance(BACKEND_GRACE),
        ],
    );
    let found = ask_jobs(
        jobs,
        &WorkerPermit::for_test(),
        Search::Definitions.grace(),
        &mut clock,
    )
    .unwrap();
    assert!(found.mentions);
    assert_eq!(found.locations[0].line, 5);
    assert!(stopped[0].recv_timeout(Duration::from_secs(2)).unwrap());
    assert!(!stopped[1].recv_timeout(Duration::from_secs(2)).unwrap());
    assert!(clock.steps.is_empty());
}
#[test]
fn definite_answers_before_and_at_the_mentions_horizon_win() {
    for elapsed in [BACKEND_GRACE - Duration::from_millis(1), BACKEND_GRACE] {
        let mut steps = vec![
            Step::Publish(2, Ok(mention(5))),
            Step::PublishAfter(elapsed, 1, Ok(defined(9))),
        ];
        if elapsed < BACKEND_GRACE {
            steps.push(Step::Advance(BACKEND_GRACE - elapsed));
        }
        let (result, _, stopped) = run_script(Search::Definitions, 3, steps);
        let found = result.unwrap();
        assert_eq!((found.locations[0].line, found.mentions), (9, false));
        check_stopped(&stopped, &[true, false, false]);
    }
}

#[test]
fn a_definite_answer_observed_after_the_mentions_horizon_is_too_late() {
    let (result, _, stopped) = run_script(
        Search::Definitions,
        3,
        vec![
            Step::Publish(2, Ok(mention(5))),
            Step::PublishAfter(BACKEND_GRACE + Duration::from_millis(1), 1, Ok(defined(9))),
        ],
    );
    let found = result.unwrap();
    assert_eq!((found.locations[0].line, found.mentions), (5, true));
    check_stopped(&stopped, &[true, false, false]);
}

#[test]
fn definite_answers_preserve_backend_order_inside_the_usable_horizon() {
    let (result, _, stopped) = run_script(
        Search::Definitions,
        4,
        vec![
            Step::Publish(3, Ok(defined(30))),
            Step::Publish(2, Ok(defined(20))),
            Step::Publish(1, Ok(defined(10))),
            Step::Advance(BACKEND_GRACE),
        ],
    );
    let found = result.unwrap();
    assert_eq!((found.locations[0].line, found.mentions), (10, false));
    check_stopped(&stopped, &[true, false, false, false]);
}

#[test]
fn earlier_mentions_keep_priority_without_extending_the_first_horizon() {
    let elapsed = Duration::from_millis(200);
    let (result, _, stopped) = run_script(
        Search::Definitions,
        3,
        vec![
            Step::Publish(2, Ok(mention(20))),
            Step::PublishAfter(elapsed, 1, Ok(mention(10))),
            Step::Advance(BACKEND_GRACE - elapsed),
        ],
    );
    let found = result.unwrap();
    assert_eq!((found.locations[0].line, found.mentions), (10, true));
    check_stopped(&stopped, &[true, false, false]);
}

#[test]
fn a_later_definite_answer_cannot_restart_the_mentions_horizon() {
    let elapsed = Duration::from_millis(200);
    let (result, _, stopped) = run_script(
        Search::Definitions,
        3,
        vec![
            Step::Publish(2, Ok(mention(5))),
            Step::PublishAfter(elapsed, 1, Ok(defined(9))),
            Step::Advance(BACKEND_GRACE - elapsed),
        ],
    );
    let found = result.unwrap();
    assert_eq!((found.locations[0].line, found.mentions), (9, false));
    check_stopped(&stopped, &[true, false, false]);
}

#[test]
fn mentions_cannot_extend_a_horizon_started_by_a_definition() {
    let elapsed = Duration::from_millis(200);
    let (result, _, stopped) = run_script(
        Search::Definitions,
        3,
        vec![
            Step::Publish(2, Ok(defined(9))),
            Step::PublishAfter(elapsed, 1, Ok(mention(5))),
            Step::Advance(BACKEND_GRACE - elapsed),
        ],
    );
    let found = result.unwrap();
    assert_eq!((found.locations[0].line, found.mentions), (9, false));
    check_stopped(&stopped, &[true, false, false]);
}

#[test]
fn empty_answers_and_errors_never_start_a_usable_horizon() {
    let (result, _, stopped) = run_script(
        Search::Definitions,
        3,
        vec![
            Step::Publish(2, Err("late backend error".into())),
            Step::Advance(BACKEND_GRACE * 2),
            Step::Publish(1, Ok(Answer::Mentions(Vec::new()))),
            Step::Advance(BACKEND_GRACE * 2),
            Step::Publish(0, Ok(Answer::Found(Vec::new()))),
        ],
    );
    assert_eq!(result, Err("core/xref-gated: late backend error".into()));
    check_stopped(&stopped, &[false, false, false]);

    let (result, _, stopped) = run_script(
        Search::Definitions,
        2,
        vec![
            Step::Publish(1, Ok(Answer::Pass)),
            Step::Advance(BACKEND_GRACE * 2),
            Step::Publish(0, Ok(Answer::Pass)),
        ],
    );
    assert_eq!(result, Ok(Found::default()));
    check_stopped(&stopped, &[false, false]);

    let (result, _, stopped) = run_script(
        Search::Definitions,
        2,
        vec![
            Step::Publish(1, Err("later".into())),
            Step::Advance(BACKEND_GRACE * 2),
            Step::Publish(0, Err("earlier".into())),
        ],
    );
    assert_eq!(result, Err("core/xref-gated: earlier".into()));
    check_stopped(&stopped, &[false, false]);
}

#[test]
fn references_still_wait_in_priority_order_past_the_definition_horizon() {
    let (result, _, stopped) = run_script(
        Search::References,
        2,
        vec![
            Step::Publish(1, Ok(defined(3))),
            Step::Advance(BACKEND_GRACE * 2),
            Step::Publish(0, Ok(defined(9))),
        ],
    );
    let found = result.unwrap();
    assert_eq!((found.locations[0].line, found.mentions), (9, false));
    check_stopped(&stopped, &[false, false]);
}

#[test]
fn a_cancelled_backend_cannot_replace_completed_mentions() {
    let (result, clock, stopped) = run_script(
        Search::Definitions,
        2,
        vec![
            Step::Publish(1, Ok(mention(5))),
            Step::Advance(BACKEND_GRACE),
        ],
    );
    let found = result.unwrap();
    check_stopped(&stopped, &[true, false]);
    assert!(clock.send[0].send(Ok(defined(9))).is_err());
    assert_eq!((found.locations[0].line, found.mentions), (5, true));
}

#[test]
fn parent_cancellation_stops_the_shared_controller_and_its_backends() {
    let (ready, entered) = std::sync::mpsc::channel();
    let (release, resume) = std::sync::mpsc::channel();
    let (done, finished) = std::sync::mpsc::channel();
    let (jobs, mut clock, stopped) = gated_jobs(
        2,
        vec![
            Step::Publish(1, Ok(mention(5))),
            Step::Signal(ready),
            Step::Wait(resume),
        ],
    );
    let parent = WorkerJob::spawn_service("Parent xref", move |permit| {
        let result = ask_jobs(jobs, permit, Search::Definitions.grace(), &mut clock);
        done.send(result).unwrap();
        Ok(())
    });
    entered.recv_timeout(Duration::from_secs(2)).unwrap();
    drop(parent);
    let _ = release.send(());
    assert_eq!(
        finished.recv_timeout(Duration::from_secs(2)).unwrap(),
        Err("cancelled".into())
    );
    check_stopped(&stopped, &[true, false]);
}
