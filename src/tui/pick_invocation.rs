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
    session: Option<(u64, u64)>,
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
}
impl Invocation {
    pub(in crate::tui) fn new(mut options: Options) -> Self {
        Self {
            initial_query: Some(std::mem::take(&mut options.initial_query)),
            options,
            acceptance: None,
            pending_explicit: false,
        }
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
        session: Option<&SelectionSession>,
    ) -> Authority {
        Authority {
            owner,
            runtime,
            session: session.map(|value| (value.id(), value.revision())),
            entries: entries.pick_authority(),
        }
    }
    /// None means ordinary directory navigation should handle Enter.
    pub(in crate::tui) fn request(
        &mut self,
        owner: WindowRef,
        runtime: Option<super::buffer_store::RuntimeId>,
        entries: &mut EntryWindow,
        session: Option<&SelectionSession>,
        explicit: bool,
    ) -> Option<Outcome> {
        self.cancel_request();
        if !entries.pick_ready() {
            self.pending_explicit = explicit;
            entries.defer_pick_accept();
            return None;
        }
        let focused_root = !explicit && Self::focused_root(entries);
        let mut members = session
            .filter(|_| !self.options.single)
            .map(|value| value.members().to_vec())
            .unwrap_or_default();
        if focused_root {
            if !self.options.types.contains(pick::Types::DIRECTORY) {
                entries.pick_notice("Directory results are excluded by --types".to_owned());
                return None;
            }
            if let Some(candidate) = entries.focused_candidate() {
                if !members
                    .iter()
                    .any(|member| member.target == candidate.target)
                {
                    members.push(candidate);
                }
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
        let authority = Self::authority(owner, runtime, entries, session);
        let options = self.options.clone();
        self.acceptance = Some(Acceptance {
            authority,
            job: WorkerJob::spawn_waking("pick-validate", move |permit| {
                pick::validate_and_encode(&members, &options, permit)
            }),
        });
        entries.pick_notice("Validating selection…".to_owned());
        None
    }
    pub(in crate::tui) fn handles_enter(&self, entries: &EntryWindow) -> bool {
        !entries.pick_ready() || !entries.focused_directory() || Self::focused_root(entries)
    }
}

pub(in crate::tui) fn configure(nav: &mut Navigation) {
    let owner = nav.selected_window_ref();
    if let Some(invocation) = nav.primary.pick_invocation.as_mut() {
        if !invocation.single() && nav.primary.selection_session.is_none() {
            nav.primary.selection_session = Some(SelectionSession::new(owner));
        }
        if let Some(entries) = nav.app.entries.as_mut() {
            invocation.configure(entries);
        }
    }
}

pub(in crate::tui) fn request(nav: &mut Navigation, explicit: bool) -> Option<Outcome> {
    let owner = nav.selected_window_ref();
    let runtime = nav.primary.runtime;
    let invocation = nav.primary.pick_invocation.as_mut()?;
    let entries = nav.app.entries.as_mut()?;
    invocation.request(
        owner,
        runtime,
        entries,
        nav.primary.selection_session.as_ref(),
        explicit,
    )
}

/// Acceptance, and the refusal of a collection-policy change, while this
/// invocation owns the window; `None` passes the command on.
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
    (command == Command::PickerMode && invocation.is_some()).then(|| {
        nav.echo("Collection policy belongs to this picker invocation".to_owned());
        Turn::Continue
    })
}

pub(in crate::tui) fn poll(nav: &mut Navigation, may_finish: bool) -> Option<Outcome> {
    let owner = nav.selected_window_ref();
    let runtime = nav.primary.runtime;
    let invocation = nav.primary.pick_invocation.as_mut()?;
    let entries = nav.app.entries.as_mut()?;
    let session = nav.primary.selection_session.as_ref();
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
