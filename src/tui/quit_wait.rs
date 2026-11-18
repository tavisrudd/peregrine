//! The session's quit wait for pending saves. A quit request (the user's,
//! a standalone pick's result or a controller shutdown) exits at once when no
//! save is pending. Otherwise it waits up to [`BOUND`] for the pending savers,
//! the survey's answer writes and the `M-x` history among them, showing the
//! notice of the first saver still saving, and exits with the requested
//! outcome once none is. A saver whose save fails during the wait, or whose
//! save is still running at the deadline and must keep the viewer open, ends
//! the wait as failed; a later save that need not keep the viewer open is
//! abandoned at the deadline. Quitting again after a failure is a new
//! request. Each request carries the user's [`ExitIntent`], which the wait
//! keeps with its outcome; the exit it grants records it for the session's
//! result.

use crate::pick::Outcome;
use std::time::{Duration, Instant};

/// How long a quit waits for pending saves.
pub(super) const BOUND: Duration = Duration::from_secs(2);

/// An owner of saves that a quit should wait for.
pub(super) trait PendingSave {
    /// Whether a save is running or still to start.
    fn saving(&self) -> bool;
    /// The echo while a quit waits for this saver.
    fn notice(&self) -> &'static str;
    /// This saver is still saving at the quit deadline: `Some` keeps the
    /// viewer open with that notice, `None` abandons the save and exits.
    fn late(&mut self) -> Option<String> {
        None
    }
    /// Whether a save failed since the last call, which fails a waiting
    /// quit. The saver has already reported the failure itself.
    fn take_failure(&mut self) -> bool {
        false
    }
    /// A new quit request starts: forget what the last one left behind.
    fn quit_requested(&mut self) {}
}

/// How a session exit was asked for: an ordinary exit, one that asks the
/// caller to change to the session's directory (`core/session-exit-cd`), or
/// one that tells a caller to ignore the session's result
/// (`core/exit-quietly`). Every exit request names one, so the session's
/// result reads it in one place.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum ExitIntent {
    /// `core/exit`, `q` on the last buffer, and exits no user chose (a
    /// finished pick, a controller shutdown).
    #[default]
    Quit,
    /// `core/session-exit-cd`: exit and ask the caller to change directory.
    Cd,
    /// `core/exit-quietly` and the launcher's cancel: leave without
    /// emitting a result.
    Cancel,
}

impl ExitIntent {
    /// Whether this exit, made with nothing selected, takes the selected
    /// window's implicit target as its one selection: an accepting exit (a
    /// quit or a cd) returns the listing row it ends on or the file it ends
    /// in, as `fzf -m` accepts the current item when nothing is marked. A
    /// cancel never does.
    pub(super) fn takes_implicit_target(self) -> bool {
        self != Self::Cancel
    }
}

/// What a quit step leaves for the caller to do.
#[derive(Debug, Default)]
pub(super) struct Step {
    /// Exit the session with this outcome.
    pub exit: Option<Outcome>,
    /// Echo this notice and redraw.
    pub notice: Option<String>,
}

#[derive(Default)]
pub(super) struct QuitWait {
    due: Option<Instant>,
    failed: bool,
    /// The outcome and intent the waiting quit exits with.
    outcome: Option<(Outcome, ExitIntent)>,
    /// The intent of the exit this wait last granted.
    exited: Option<ExitIntent>,
    /// The notice last echoed for this wait.
    shown: Option<&'static str>,
}

impl QuitWait {
    /// A quit requested by the user or a finished pick, exiting with
    /// `outcome` and `intent`; it replaces those of a quit already waiting.
    pub(super) fn request(
        &mut self,
        savers: &mut [&mut dyn PendingSave],
        now: Instant,
        outcome: Outcome,
        intent: ExitIntent,
    ) -> Step {
        // A failure since the last poll ended the waiting quit; this request
        // starts a fresh one.
        if self.take_failures(savers) {
            self.due = None;
            self.shown = None;
        }
        for saver in savers.iter_mut() {
            saver.quit_requested();
        }
        self.failed = false;
        self.proceed(savers, now, Some((outcome, intent)))
    }

    /// A controller shutdown. A failure collected since the last poll fails
    /// the waiting quit, and a repeated shutdown cannot rearm a failed or
    /// expired wait; it keeps the outcome of a quit already waiting.
    pub(super) fn external(&mut self, savers: &mut [&mut dyn PendingSave], now: Instant) -> Step {
        if self.take_failures(savers) {
            self.fail();
        }
        if self.failed {
            return Step::default();
        }
        self.proceed(savers, now, None)
    }

    /// Collect every saver's failures: true when one arrived while a quit
    /// waited. Failures from before a wait do not end it.
    fn take_failures(&mut self, savers: &mut [&mut dyn PendingSave]) -> bool {
        let mut failed = false;
        for saver in savers.iter_mut() {
            failed |= saver.take_failure();
        }
        failed && self.due.is_some()
    }

    fn proceed(
        &mut self,
        savers: &mut [&mut dyn PendingSave],
        now: Instant,
        outcome: Option<(Outcome, ExitIntent)>,
    ) -> Step {
        if let Some(outcome) = outcome {
            self.outcome = Some(outcome);
        }
        if !savers.iter().any(|saver| saver.saving()) {
            return self.exit();
        }
        self.due.get_or_insert(now + BOUND);
        Step {
            exit: None,
            notice: self.refresh_notice(savers),
        }
    }

    /// One nonblocking check of a waiting quit, after the savers collected
    /// their results this turn.
    pub(super) fn poll(&mut self, savers: &mut [&mut dyn PendingSave], now: Instant) -> Step {
        let Some(due) = self.due else {
            return Step::default();
        };
        if self.take_failures(savers) {
            self.fail();
            return Step::default();
        }
        if !savers.iter().any(|saver| saver.saving()) {
            return self.exit();
        }
        if now >= due {
            let mut keep_open = None;
            for saver in savers.iter_mut() {
                if saver.saving()
                    && let Some(notice) = saver.late()
                {
                    keep_open.get_or_insert(notice);
                }
            }
            return match keep_open {
                Some(notice) => {
                    self.fail();
                    Step {
                        exit: None,
                        notice: Some(notice),
                    }
                }
                None => self.exit(),
            };
        }
        Step {
            exit: None,
            notice: self.refresh_notice(savers),
        }
    }

    /// The intent of the exit this wait granted, once it has granted one.
    pub(super) fn exit_intent(&self) -> Option<ExitIntent> {
        self.exited
    }

    /// When a waiting quit gives up.
    pub(super) fn deadline(&self) -> Option<Instant> {
        self.due
    }

    /// Whether a quit waits, or its wait failed and the viewer stayed open.
    pub(super) fn waiting_or_failed(&self) -> bool {
        self.due.is_some() || self.failed
    }

    #[cfg(test)]
    pub(super) fn failed(&self) -> bool {
        self.failed
    }

    /// The first pending saver's notice, when it differs from the one shown.
    fn refresh_notice(&mut self, savers: &[&mut dyn PendingSave]) -> Option<String> {
        let notice = savers
            .iter()
            .find(|saver| saver.saving())
            .map(|saver| saver.notice());
        if notice == self.shown {
            return None;
        }
        self.shown = notice;
        notice.map(str::to_owned)
    }

    fn exit(&mut self) -> Step {
        self.due = None;
        self.shown = None;
        let (outcome, intent) = self
            .outcome
            .take()
            .unwrap_or((Outcome::Cancelled, ExitIntent::Quit));
        self.exited = Some(intent);
        Step {
            exit: Some(outcome),
            notice: None,
        }
    }

    fn fail(&mut self) {
        self.due = None;
        self.shown = None;
        self.outcome = None;
        self.failed = true;
    }
}

#[cfg(test)]
mod tests;
