//! Window-owned standalone picker policy and cancellable acceptance.
use super::entry_view::{EntryWindow, PickAuthority};
use super::frame_state::Turn;
use super::keymap::Command;
use super::navigation::Navigation;
use super::selection::SelectionSession;
use super::window::WindowRef;
use crate::pick::{self, Options, Outcome};
use crate::worker::WorkerJob;
use crossterm::event::{Event, KeyCode, KeyEventKind, MouseEventKind};

#[derive(Clone, Copy, PartialEq, Eq)]
struct Authority {
    owner: WindowRef,
    runtime: Option<super::buffer_store::RuntimeId>,
    session: (u64, u64),
    entries: PickAuthority,
}
struct Acceptance {
    authority: Authority,
    job: WorkerJob<pick::Accepted>,
}
pub(in crate::tui) struct Invocation {
    options: Options,
    initial_query: Option<String>,
    acceptance: Option<Acceptance>,
    pending_explicit: bool,
    /// What Enter in the zoxide menu does under this invocation.
    zoxide: super::ZoxideChoice,
}
impl Invocation {
    pub(in crate::tui) fn new(mut options: Options) -> Self {
        Self {
            initial_query: Some(std::mem::take(&mut options.initial_query)),
            options,
            acceptance: None,
            pending_explicit: false,
            zoxide: super::ZoxideChoice::Continue,
        }
    }
    pub(in crate::tui) fn with_zoxide_choice(mut self, choice: super::ZoxideChoice) -> Self {
        self.zoxide = choice;
        self
    }
    pub(in crate::tui) fn zoxide_choice(&self) -> super::ZoxideChoice {
        self.zoxide
    }
    pub(in crate::tui) fn configure(&mut self, entries: &mut EntryWindow) {
        if entries.pick_configured() {
            // The launcher admitted this same query into its seed and prepared
            // provider. Consume it here so a later directory descent does not
            // apply the startup query to the new root.
            self.initial_query.take();
        } else {
            let query = if entries.opening_pending() {
                None
            } else {
                self.initial_query.take()
            };
            entries.configure_pick(&self.options, query);
        }
    }
    fn focused_root(entries: &EntryWindow) -> bool {
        entries.focused_candidate().is_some_and(|candidate| {
            matches!(&candidate.target, crate::selection::Target::Directory(path) if path == entries.root())
        })
    }
    pub(in crate::tui) fn single(&self) -> bool {
        self.options.single
    }
    pub(in crate::tui) fn pending(&self) -> bool {
        self.acceptance.is_some()
    }
    pub(in crate::tui) fn cancel_request(&mut self) {
        self.acceptance = None;
        self.pending_explicit = false;
    }
    pub(in crate::tui) fn eligible(
        command: super::keymap::Command,
        active: bool,
        hosted: bool,
    ) -> bool {
        !active
            || command.standalone_pick_allowed()
            || (hosted && command == super::keymap::Command::Help)
    }
    fn cancel_input(&mut self, entries: Option<&mut EntryWindow>) {
        self.cancel_request();
        if let Some(entries) = entries {
            entries.cancel_pick_notice();
        }
    }
    pub(in crate::tui) fn on_input(&mut self, input: &Event, entries: Option<&mut EntryWindow>) {
        let changes_request = match input {
            Event::Key(key) => key.kind != KeyEventKind::Release && key.code != KeyCode::Null,
            Event::Mouse(mouse) => matches!(
                mouse.kind,
                MouseEventKind::Down(_)
                    | MouseEventKind::Drag(_)
                    | MouseEventKind::ScrollUp
                    | MouseEventKind::ScrollDown
            ),
            Event::Paste(_) => true,
            _ => false,
        };
        if changes_request {
            self.cancel_input(entries);
        }
    }
    pub(in crate::tui) fn pending_command(&mut self) -> super::keymap::Command {
        if std::mem::take(&mut self.pending_explicit) {
            super::keymap::Command::PickerAccept
        } else {
            super::keymap::Command::MenuAccept
        }
    }
    fn authority(
        owner: WindowRef,
        runtime: Option<super::buffer_store::RuntimeId>,
        entries: &EntryWindow,
        session: &SelectionSession,
    ) -> Authority {
        Authority {
            owner,
            runtime,
            session: (session.id(), session.revision()),
            entries: entries.pick_authority(),
        }
    }
    /// None means ordinary directory navigation should handle Enter.
    pub(in crate::tui) fn request(
        &mut self,
        owner: WindowRef,
        runtime: Option<super::buffer_store::RuntimeId>,
        entries: &mut EntryWindow,
        session: &SelectionSession,
        explicit: bool,
    ) -> Option<Outcome> {
        self.cancel_request();
        if !entries.pick_ready() {
            self.pending_explicit = explicit;
            entries.defer_pick_accept();
            return None;
        }
        let focused_root = !explicit && Self::focused_root(entries);
        let mut members = if self.options.single {
            Vec::new()
        } else {
            session.members().to_vec()
        };
        if focused_root {
            if !self.options.types.contains(pick::Types::DIRECTORY) {
                entries.pick_notice("Directory results are excluded by --types".to_owned());
                return None;
            }
            if let Some(candidate) = entries.focused_candidate()
                && !members
                    .iter()
                    .any(|member| member.target == candidate.target)
            {
                members.push(candidate);
            }
        }
        if members.is_empty() {
            if entries.focused_directory() && !explicit {
                return None;
            }
            if let Some(candidate) = entries.focused_candidate() {
                members.push(candidate);
            } else {
                return Some(Outcome::Cancelled);
            }
        }
        self.start_acceptance(owner, runtime, entries, session, members);
        None
    }
    /// Validate and encode `members` on a worker; the poll finishes the pick.
    fn start_acceptance(
        &mut self,
        owner: WindowRef,
        runtime: Option<super::buffer_store::RuntimeId>,
        entries: &mut EntryWindow,
        session: &SelectionSession,
        members: Vec<std::sync::Arc<crate::selection::Candidate>>,
    ) {
        let authority = Self::authority(owner, runtime, entries, session);
        let options = self.options.clone();
        self.acceptance = Some(Acceptance {
            authority,
            job: WorkerJob::spawn_waking("pick-validate", move |permit| {
                pick::validate_and_encode(&members, &options, permit)
            }),
        });
        entries.pick_notice("Validating selection…".to_owned());
    }
    /// Accept a directory chosen outside the entry window, as the zoxide menu
    /// does: it joins any collected targets and takes the same validation and
    /// output as the focused root, without opening a listing.
    fn request_directory(
        &mut self,
        owner: WindowRef,
        runtime: Option<super::buffer_store::RuntimeId>,
        entries: &mut EntryWindow,
        session: &SelectionSession,
        directory: std::path::PathBuf,
    ) {
        self.cancel_request();
        if !self.options.types.contains(pick::Types::DIRECTORY) {
            entries.pick_notice("Directory results are excluded by --types".to_owned());
            return;
        }
        let mut members = if self.options.single {
            Vec::new()
        } else {
            session.members().to_vec()
        };
        let label = directory.display().to_string();
        members.push(crate::directory::directory_candidate_for(directory, label));
        self.start_acceptance(owner, runtime, entries, session, members);
    }
    pub(in crate::tui) fn handles_enter(&self, entries: &EntryWindow) -> bool {
        !entries.pick_ready() || !entries.focused_directory() || Self::focused_root(entries)
    }
}

/// What a pick leaves when `M-p` (`core/picker-browse`) hands the session
/// to ordinary browsing: the pick's options, so the session's accepting exit
/// still returns its selections as the pick's results. As one more saver in
/// the quit wait, it validates them on a worker; its records then replace the
/// exit's outcome, and a validation error keeps the session open.
pub(in crate::tui) struct ExitHook {
    /// The pick that was left, restored whole when the user returns to it.
    invocation: Invocation,
    job: Option<WorkerJob<pick::Accepted>>,
    accepted: Option<pick::Accepted>,
    failed: bool,
}
impl ExitHook {
    pub(in crate::tui) fn new(invocation: Invocation) -> Self {
        Self {
            invocation,
            job: None,
            accepted: None,
            failed: false,
        }
    }
    /// An exit was requested: validate `members` for an accepting one; with
    /// none, or for a cancel, the pick ends without records.
    pub(in crate::tui) fn exit_requested(
        &mut self,
        members: Vec<std::sync::Arc<crate::selection::Candidate>>,
    ) {
        self.accepted = None;
        self.failed = false;
        self.job = (!members.is_empty()).then(|| {
            let options = self.invocation.options.clone();
            WorkerJob::spawn_waking("pick-exit-validate", move |permit| {
                pick::validate_and_encode(&members, &options, permit)
            })
        });
    }
    /// Collect a finished validation: the error to report, when it failed.
    pub(in crate::tui) fn poll(&mut self) -> Option<String> {
        let result = self.job.as_ref()?.poll()?;
        self.job = None;
        match result {
            Ok(accepted) => {
                self.accepted = Some(accepted);
                None
            }
            Err(error) => {
                self.failed = true;
                Some(error)
            }
        }
    }
    /// The outcome of the exit the quit wait granted: the validated records
    /// in place of `outcome`, when there are any.
    pub(in crate::tui) fn outcome(&mut self, outcome: Outcome) -> Outcome {
        match self.accepted.take() {
            Some(accepted) if !accepted.results.is_empty() => Outcome::Accepted(accepted),
            _ => outcome,
        }
    }
}
impl super::quit_wait::PendingSave for ExitHook {
    fn saving(&self) -> bool {
        self.job.is_some()
    }
    fn notice(&self) -> &'static str {
        "Validating selection…"
    }
    fn late(&mut self) -> Option<String> {
        Some("Selection validation is still running; exit again to retry".to_owned())
    }
    fn take_failure(&mut self) -> bool {
        std::mem::take(&mut self.failed)
    }
}

/// What the listing shows after `M-p`, in the match count's place.
const BROWSE_HINT: &str = "Exit pere with your picks or C-M-g to quit";

/// `M-p` from a pick: end its hold on the window and return the exit hook
/// that keeps it. The window keeps its listing as an ordinary one. Outside a
/// pick that collects (a `--single` pick, or an ordinary listing, where
/// `core/picker-mode` binds the key too) there is nothing to leave.
pub(in crate::tui) fn browse(nav: &mut Navigation) -> Option<ExitHook> {
    if nav
        .primary
        .pick_invocation
        .as_ref()
        .is_none_or(Invocation::single)
    {
        return None;
    }
    let mut invocation = nav.primary.pick_invocation.take()?;
    invocation.cancel_request();
    if let Some(entries) = nav.app.entries.as_mut() {
        entries.end_pick(BROWSE_HINT);
    }
    Some(ExitHook::new(invocation))
}

/// `M-p` again, from a listing: put the pick kept in `hook` back on the
/// window, configuring the listing for it as at startup. Without a listing
/// the hook stays where it is.
pub(in crate::tui) fn resume(nav: &mut Navigation, hook: &mut Option<ExitHook>) {
    let Some(entries) = nav.app.entries.as_mut() else {
        return;
    };
    let Some(ExitHook { mut invocation, .. }) = hook.take() else {
        return;
    };
    invocation.configure(entries);
    nav.primary.pick_invocation = Some(invocation);
}

pub(in crate::tui) fn configure(nav: &mut Navigation) {
    if let Some(invocation) = nav.primary.pick_invocation.as_mut()
        && let Some(entries) = nav.app.entries.as_mut()
    {
        invocation.configure(entries);
    }
}

/// Finish the pick with `directory`, chosen outside the entry window.
pub(in crate::tui) fn request_directory(nav: &mut Navigation, directory: std::path::PathBuf) {
    let owner = nav.selected_window_ref();
    let runtime = nav.primary.runtime;
    let Some(invocation) = nav.primary.pick_invocation.as_mut() else {
        return;
    };
    let Some(entries) = nav.app.entries.as_mut() else {
        return;
    };
    invocation.request_directory(owner, runtime, entries, &nav.selections, directory);
}

pub(in crate::tui) fn request(nav: &mut Navigation, explicit: bool) -> Option<Outcome> {
    let owner = nav.selected_window_ref();
    let runtime = nav.primary.runtime;
    let invocation = nav.primary.pick_invocation.as_mut()?;
    let entries = nav.app.entries.as_mut()?;
    invocation.request(owner, runtime, entries, &nav.selections, explicit)
}

/// Acceptance while this invocation owns the window; `None` passes the command
/// on. [`Invocation::eligible`] has already refused every command a pick must not
/// run, `picker-mode` among them.
pub(in crate::tui) fn command(nav: &mut Navigation, command: Command) -> Option<Turn> {
    let invocation = nav.primary.pick_invocation.as_ref();
    let explicit = command == Command::PickerAccept;
    if explicit
        || command == Command::MenuAccept
            && invocation.is_some_and(|invocation| {
                nav.app
                    .entries
                    .as_ref()
                    .is_some_and(|entries| invocation.handles_enter(entries))
            })
    {
        return Some(request(nav, explicit).map_or(Turn::Redraw, Turn::Exit));
    }
    None
}

pub(in crate::tui) fn poll(nav: &mut Navigation, may_finish: bool) -> Option<Outcome> {
    let owner = nav.selected_window_ref();
    let runtime = nav.primary.runtime;
    let invocation = nav.primary.pick_invocation.as_mut()?;
    let entries = nav.app.entries.as_mut()?;
    let session = &nav.selections;
    let acceptance = invocation.acceptance.as_ref()?;
    if acceptance.authority != Invocation::authority(owner, runtime, entries, session) {
        invocation.cancel_input(Some(entries));
        return None;
    }
    if !may_finish {
        return None;
    }
    let result = acceptance.job.poll()?;
    invocation.acceptance = None;
    match result {
        Ok(accepted) if !accepted.results.is_empty() => Some(Outcome::Accepted(accepted)),
        Ok(_) => Some(Outcome::Cancelled),
        Err(error) => {
            entries.pick_notice(error.clone());
            nav.echo(error);
            None
        }
    }
}

#[cfg(test)]
mod tests;
