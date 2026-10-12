//! Window-owned standalone picker policy and cancellable acceptance.
use super::entry_view::{EntryWindow, PickAuthority};
use super::navigation::Navigation;
use super::selection::SelectionSession;
use super::window::WindowRef;
use crate::pick::{self, Options, Outcome};
use crate::worker::WorkerJob;
use std::path::{Path, PathBuf};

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
struct Descent {
    root: PathBuf,
    query_focus: Option<(u64, usize)>,
}
pub(in crate::tui) struct Invocation {
    options: Options,
    initial_query: Option<String>,
    acceptance: Option<Acceptance>,
    pending_explicit: bool,
    descent: Option<Descent>,
}
impl Invocation {
    pub(in crate::tui) fn new(mut options: Options) -> Self {
        Self {
            initial_query: Some(std::mem::take(&mut options.initial_query)),
            options,
            acceptance: None,
            pending_explicit: false,
            descent: None,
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
        if let Some(descent) = self.descent.as_mut() {
            if entries.root() == descent.root {
                let current = entries.pick_query_focus();
                if descent.query_focus.is_some_and(|saved| saved != current) {
                    self.descent = None;
                } else {
                    descent.query_focus = Some(current);
                }
            }
        }
    }
    pub(in crate::tui) fn note_directory_enter(&mut self, root: PathBuf) {
        self.descent = Some(Descent {
            root,
            query_focus: None,
        });
    }
    pub(in crate::tui) fn clear_descent(&mut self) {
        self.descent = None;
    }
    fn narrowed_root(&self, entries: &EntryWindow) -> bool {
        self.descent.as_ref().is_some_and(|descent| {
            entries.root() == descent.root
                && descent.query_focus == Some(entries.pick_query_focus())
                && entries.focused_candidate().is_some_and(|candidate| {
                    matches!(&candidate.target, crate::selection::Target::Directory(path) if path == &descent.root)
                })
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
        let narrowed_root = !explicit && self.narrowed_root(entries);
        let mut members = session
            .filter(|_| !self.options.single)
            .map(|value| value.members().to_vec())
            .unwrap_or_default();
        if narrowed_root {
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
        !entries.pick_ready() || !entries.focused_directory() || self.narrowed_root(entries)
    }
}

pub(in crate::tui) fn note_directory_enter(nav: &mut Navigation, root: &Path) {
    if let Some(invocation) = nav.primary.pick_invocation.as_mut() {
        invocation.note_directory_enter(root.to_owned());
    }
}

pub(in crate::tui) fn clear_descent(nav: &mut Navigation) {
    if let Some(invocation) = nav.primary.pick_invocation.as_mut() {
        invocation.clear_descent();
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

pub(in crate::tui) fn poll(nav: &mut Navigation, may_finish: bool) -> Option<Outcome> {
    let owner = nav.selected_window_ref();
    let runtime = nav.primary.runtime;
    let invocation = nav.primary.pick_invocation.as_mut()?;
    let entries = nav.app.entries.as_mut()?;
    let session = nav.primary.selection_session.as_ref();
    let acceptance = invocation.acceptance.as_ref()?;
    if acceptance.authority != Invocation::authority(owner, runtime, entries, session) {
        invocation.cancel_request();
        entries.cancel_pick_notice();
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
mod tests {
    use super::super::entry_view::{EntryLaunch, EntryRootStart};
    use super::super::keymap::Command;
    use super::super::{App, ScreenSize};
    use super::*;
    use crate::test_fixtures::{fixture, FixtureDir};
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::time::{Duration, Instant};

    fn navigation(root: &std::path::Path) -> Navigation {
        let document = crate::document::OutlineDocument::from_source(
            &crate::mode::ORG_MODE,
            "",
            &root.join("origin.org"),
        );
        let app = App::from_document(&document, &root.join("origin.org"), 100, 30);
        let mut nav = Navigation::new(app, None, false, root.join("origin.org"));
        let launch = EntryLaunch {
            mode: crate::mode::launcher_mode(),
            invocation_directory: root.to_owned(),
            root: EntryRootStart::Explicit(root.to_owned()),
            pick_startup: None,
        };
        let opening = launch
            .admit(
                &mut nav,
                ScreenSize {
                    width: 100,
                    height: 30,
                },
            )
            .unwrap()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while opening.poll(&mut nav).is_none() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        nav.primary.pick_invocation = Some(Invocation::new(Options {
            single: false,
            format: pick::Format::Text,
            types: pick::Types::DEFAULT,
            invocation_cwd: root.to_owned(),
            initial_query: "agents-guide".to_owned(),
            resume: None,
        }));
        configure(&mut nav);
        loop {
            let entries = nav.app.entries.as_mut().unwrap();
            entries.poll();
            entries.poll_selection(nav.primary.selection_session.as_mut());
            if entries.pick_ready() {
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        nav
    }

    #[test]
    fn ready_validation_is_rejected_after_query_collection_or_runtime_changes() {
        let fixture = FixtureDir::new(&[fixture!("tests/corpus/agents-guide.md")]);
        for mutation in 0..3 {
            let mut nav = navigation(fixture.path());
            let owner = nav.selected_window_ref();
            let authority = Invocation::authority(
                owner,
                nav.primary.runtime,
                nav.app.entries.as_ref().unwrap(),
                nav.primary.selection_session.as_ref(),
            );
            let candidate = nav
                .app
                .entries
                .as_ref()
                .unwrap()
                .focused_candidate()
                .unwrap();
            let options = nav
                .primary
                .pick_invocation
                .as_ref()
                .unwrap()
                .options
                .clone();
            let (send, receive) = std::sync::mpsc::channel();
            let job = WorkerJob::spawn_waking("pick-guard-test", move |permit| {
                let accepted = pick::validate_and_encode(&[candidate], &options, permit)?;
                send.send(()).unwrap();
                Ok(accepted)
            });
            receive.recv_timeout(Duration::from_secs(10)).unwrap();
            nav.primary.pick_invocation.as_mut().unwrap().acceptance =
                Some(Acceptance { authority, job });
            match mutation {
                0 => {
                    nav.app.entries.as_mut().unwrap().command(
                        Command::EntrySelfInsert,
                        KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE),
                    );
                }
                1 => {
                    let candidate = nav
                        .app
                        .entries
                        .as_ref()
                        .unwrap()
                        .focused_candidate()
                        .unwrap();
                    nav.primary
                        .selection_session
                        .as_mut()
                        .unwrap()
                        .collect(candidate)
                        .unwrap();
                }
                _ => nav.primary.runtime = None,
            }
            assert!(poll(&mut nav, true).is_none());
            assert!(!nav.primary.pick_invocation.as_ref().unwrap().pending());
        }
    }
}
