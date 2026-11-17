use super::*;
use crate::pick::Accepted;

/// A saver driven by the test.
struct Fake {
    saving: bool,
    keeps_open: bool,
    failure: bool,
    notice: &'static str,
}

impl Fake {
    fn new(notice: &'static str, keeps_open: bool) -> Self {
        Self {
            saving: false,
            keeps_open,
            failure: false,
            notice,
        }
    }
}

impl PendingSave for Fake {
    fn saving(&self) -> bool {
        self.saving
    }
    fn notice(&self) -> &'static str {
        self.notice
    }
    fn late(&mut self) -> Option<String> {
        self.keeps_open.then(|| "late".to_owned())
    }
    fn take_failure(&mut self) -> bool {
        std::mem::take(&mut self.failure)
    }
}

fn accepted() -> Outcome {
    Outcome::Accepted(Accepted {
        results: Vec::new(),
        bytes: b"picked\0".to_vec(),
    })
}

fn exit_bytes(step: &Step) -> Option<&[u8]> {
    match step.exit.as_ref()? {
        Outcome::Accepted(accepted) => Some(&accepted.bytes),
        Outcome::Cancelled => Some(b""),
    }
}

#[test]
fn nothing_pending_exits_at_once_without_a_notice() {
    let mut wait = QuitWait::default();
    let mut survey = Fake::new("Saving survey answers…", true);
    let step = wait.request(
        &mut [&mut survey],
        Instant::now(),
        accepted(),
        ExitIntent::Quit,
    );
    assert_eq!(exit_bytes(&step), Some(&b"picked\0"[..]));
    assert!(step.notice.is_none());
    assert!(wait.deadline().is_none());
    assert!(!wait.waiting_or_failed());
}

/// The notice follows the savers still pending: it changes when the survey
/// lands while the history still saves, and is echoed only on a change.
#[test]
fn the_notice_follows_the_pending_savers() {
    let mut wait = QuitWait::default();
    let mut survey = Fake::new("Saving survey answers…", true);
    let mut history = Fake::new("Saving…", false);
    survey.saving = true;
    history.saving = true;
    let now = Instant::now();
    let step = wait.request(
        &mut [&mut survey, &mut history],
        now,
        Outcome::Cancelled,
        ExitIntent::Quit,
    );
    assert!(step.exit.is_none());
    assert_eq!(step.notice.as_deref(), Some("Saving survey answers…"));
    assert_eq!(wait.deadline(), Some(now + BOUND));
    let step = wait.poll(&mut [&mut survey, &mut history], now);
    assert!(step.exit.is_none() && step.notice.is_none());
    survey.saving = false;
    let step = wait.poll(&mut [&mut survey, &mut history], now);
    assert_eq!(step.notice.as_deref(), Some("Saving…"));
    history.saving = false;
    let step = wait.poll(&mut [&mut survey, &mut history], now);
    assert_eq!(exit_bytes(&step), Some(&b""[..]));
    assert!(!wait.waiting_or_failed());
}

/// At the deadline a late save that need not keep the viewer open is
/// abandoned and the quit exits with its outcome; one that must fails the
/// wait, and a repeated controller shutdown cannot rearm it.
#[test]
fn the_deadline_abandons_or_fails_by_saver() {
    let now = Instant::now();
    let mut history = Fake::new("Saving…", false);
    history.saving = true;
    let mut wait = QuitWait::default();
    assert!(
        wait.request(&mut [&mut history], now, accepted(), ExitIntent::Quit)
            .exit
            .is_none()
    );
    // A controller shutdown keeps the waiting pick's outcome.
    assert!(wait.external(&mut [&mut history], now).exit.is_none());
    let step = wait.poll(&mut [&mut history], now + BOUND);
    assert_eq!(exit_bytes(&step), Some(&b"picked\0"[..]));
    assert!(!wait.failed());

    let mut survey = Fake::new("Saving survey answers…", true);
    survey.saving = true;
    let mut wait = QuitWait::default();
    wait.request(
        &mut [&mut survey],
        now,
        Outcome::Cancelled,
        ExitIntent::Quit,
    );
    let step = wait.poll(&mut [&mut survey], now + BOUND);
    assert!(step.exit.is_none());
    assert_eq!(step.notice.as_deref(), Some("late"));
    assert!(wait.failed() && wait.deadline().is_none());
    let step = wait.external(&mut [&mut survey], now + BOUND);
    assert!(step.exit.is_none() && wait.deadline().is_none());
    // Quitting again is a new request.
    survey.saving = false;
    assert!(
        wait.request(
            &mut [&mut survey],
            now + BOUND,
            Outcome::Cancelled,
            ExitIntent::Quit
        )
        .exit
        .is_some()
    );
}

/// A failure reported during the wait fails it even though nothing is left
/// saving; one reported before the wait started does not.
#[test]
fn a_failure_during_the_wait_fails_it() {
    let now = Instant::now();
    let mut survey = Fake::new("Saving survey answers…", true);
    survey.saving = true;
    survey.failure = true;
    let mut wait = QuitWait::default();
    wait.request(
        &mut [&mut survey],
        now,
        Outcome::Cancelled,
        ExitIntent::Quit,
    );
    assert!(wait.poll(&mut [&mut survey], now).exit.is_none());
    assert!(!wait.failed());
    survey.saving = false;
    survey.failure = true;
    let step = wait.poll(&mut [&mut survey], now);
    assert!(step.exit.is_none() && step.notice.is_none());
    assert!(wait.failed() && wait.waiting_or_failed());
}

/// A failure collected after the last poll (a survey reload failing at visit
/// settlement) is seen by the next controller shutdown, which keeps the
/// viewer open; a new user quit instead discards it and starts afresh.
#[test]
fn a_failure_collected_after_the_poll_reaches_the_next_request() {
    let now = Instant::now();
    let mut survey = Fake::new("Saving survey answers…", true);
    survey.saving = true;
    let mut wait = QuitWait::default();
    wait.request(
        &mut [&mut survey],
        now,
        Outcome::Cancelled,
        ExitIntent::Quit,
    );
    survey.saving = false;
    survey.failure = true;
    let step = wait.external(&mut [&mut survey], now);
    assert!(step.exit.is_none() && step.notice.is_none());
    assert!(wait.failed() && wait.deadline().is_none());

    survey.saving = true;
    let mut wait = QuitWait::default();
    wait.request(
        &mut [&mut survey],
        now,
        Outcome::Cancelled,
        ExitIntent::Quit,
    );
    survey.failure = true;
    let later = now + Duration::from_secs(1);
    let step = wait.request(
        &mut [&mut survey],
        later,
        Outcome::Cancelled,
        ExitIntent::Quit,
    );
    assert!(step.exit.is_none());
    assert_eq!(wait.deadline(), Some(later + BOUND), "a fresh wait");
    assert!(!wait.failed());
    // The discarded failure does not fail the fresh wait.
    assert!(wait.poll(&mut [&mut survey], later).exit.is_none());
    assert!(!wait.failed());
    survey.saving = false;
    assert!(wait.poll(&mut [&mut survey], later).exit.is_some());
}
