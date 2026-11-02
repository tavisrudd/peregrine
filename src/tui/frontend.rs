//! Thin controller dispatch over the authoritative session/frame/store owners.
use super::window::CompanionView;
use super::*;
use crate::frontend::{Client, Target};
use serde_json::{json, Value};
use std::sync::Arc;

pub(super) struct Pending {
    pub id: String,
    pub expected: Option<(PathBuf, Option<String>)>,
    pub failure: Option<String>,
    pub is_open: bool,
    pub dispatched: bool,
}
impl Pending {
    fn outcome(&self, nav: &Navigation) -> Result<(), String> {
        if let Some(error) = &self.failure {
            return Err(error.clone());
        }
        if self.is_open
            && self
                .expected
                .as_ref()
                .is_none_or(|expected| !nav.shows(expected))
        {
            return Err("requested resource was not installed".into());
        }
        if !self.is_open && !self.dispatched {
            return Err("command was not dispatched".into());
        }
        Ok(())
    }
}
pub(super) struct Service {
    pub client: Arc<Client>,
    pub pending: Option<Pending>,
    pub shutdown_deadline: Option<Instant>,
    pub initialized: bool,
    pub owns_pty_input: bool,
    session: String,
    pub barrier: Option<Barrier>,
    pub accepted_output: Option<(u64, ScreenSize, std::rc::Rc<str>, u64)>,
    pub input_serial: Option<u64>,
    pub completed_serial: Option<u64>,
    pub output_input_epoch: Option<std::rc::Rc<str>>,
    pub output_certifiable: bool,
}

pub(super) struct Barrier {
    pub id: String,
    pub frame: window::FrameId,
    pub epoch: String,
    pub through: u64,
    pub generation: u64,
    pub deadline: Instant,
    pub geometry: Option<(u16, u16)>,
}
impl Service {
    /// Shutdown keeps its bounded drain and disconnect policy on the adapter.
    pub(super) fn shutdown_ready(&self) -> bool {
        self.shutdown_deadline.is_some_and(|deadline| {
            self.client.drained() || !self.client.connected() || Instant::now() >= deadline
        })
    }

    pub(super) fn needs_poll(&self) -> bool {
        self.client.needs_poll()
    }

    /// A pending drain is observed at most every twenty milliseconds.
    pub(super) fn readiness_deadline(&self) -> Option<Instant> {
        let shutdown = self
            .shutdown_deadline
            .map(|deadline| deadline.min(Instant::now() + Duration::from_millis(20)));
        shutdown
            .into_iter()
            .chain(self.barrier.as_ref().map(|b| b.deadline))
            .min()
    }

    pub fn new(client: Arc<Client>) -> Self {
        Self {
            client,
            pending: None,
            shutdown_deadline: None,
            initialized: false,
            owns_pty_input: false,
            session: crate::frontend::discriminator("s"),
            barrier: None,
            accepted_output: None,
            input_serial: None,
            completed_serial: None,
            output_input_epoch: None,
            output_certifiable: true,
        }
    }
    pub fn snapshot(&self, nav: &Navigation, frame: &window::Frame) -> Value {
        let selected = nav.selected_id.map(|id| id.wire());
        let buffers: Vec<_> = nav.store.entries().map(|(id, key)| {
            json!({"id":id.wire(),"uri":crate::frontend::label(&key.0).unwrap_or_else(|| format!("file:{}", key.0.display())),"revision":key.1,"version":nav.store.resource_data(id).and_then(|resource|resource.version.as_deref().map(str::to_owned))})
        }).collect();
        let mut result = json!({"session":self.session,"connection":self.client.epoch,"frames":[{"id":format!("f{}",frame.id().0),
            "windows":[{"id":frame.selected().wire(),"buffer":selected,
                "position":{"line":nav.location().mark.source_line,"tree":nav.source_view.as_ref().map_or(nav.app.tree_focused(), |view| view.tree_focused())}}]}],"buffers":buffers});
        if self.owns_pty_input {
            if let Some(epoch) = key_input::barrier_epoch() {
                result["input_epoch"] = json!(epoch.as_ref());
            }
        }
        result
    }
    pub fn valid(&self, target: &Target, nav: &Navigation, frame: &window::Frame) -> bool {
        self.valid_frame(&target.session, &target.connection, &target.frame, frame)
            && target.window == frame.selected().wire()
            && target
                .buffer
                .as_ref()
                .is_none_or(|expected| nav.selected_id.is_some_and(|id| id.wire() == *expected))
            && nav
                .displayed_identity
                .as_ref()
                .and_then(|identity| identity.runtime())
                .is_some_and(|runtime| {
                    nav.selected_id == Some(runtime.buffer) && nav.store.is_active(runtime)
                })
    }
    pub fn valid_frame(
        &self,
        session: &str,
        connection: &str,
        frame_id: &str,
        frame: &window::Frame,
    ) -> bool {
        session == self.session
            && connection == self.client.epoch
            && frame_id == format!("f{}", frame.id().0)
    }
    pub fn reply(&self, id: &str, result: Result<Value, String>) {
        let _ = self.client.reply(id, result);
    }
    pub(super) fn finish_barrier(&mut self, result: Result<Value, String>) {
        if let Some(pending) = self.barrier.take() {
            self.reply(&pending.id, result);
        }
    }

    pub(super) fn image_presented(&self, serial: u64) -> bool {
        self.completed_serial.map_or_else(
            || self.input_serial != Some(serial),
            |previous| previous != serial,
        )
    }

    /// A publication fails the barrier, or records the output it certifies.
    pub(super) fn frame_published(
        &mut self,
        published: bool,
        serial: Option<u64>,
        surface: ScreenSize,
        witness: Option<(std::rc::Rc<str>, u64)>,
    ) {
        if !published {
            self.accepted_output = None;
            self.completed_serial = None;
            return self.finish_barrier(Err("barrier:presentation-failed".into()));
        }
        if let (true, Some(serial), Some((epoch, through))) = (self.owns_pty_input, serial, witness)
        {
            if self.output_input_epoch.is_none() {
                self.output_input_epoch = key_input::barrier_epoch();
            }
            self.accepted_output = Some((serial, surface, epoch, through));
        }
    }

    /// Terminal input read after the presented frame `serial`.
    pub(super) fn input_read(&mut self, serial: Option<u64>) {
        if self.owns_pty_input {
            self.input_serial = serial;
        }
    }

    /// Startup waits for its first resource unless a shutdown was requested.
    pub(super) fn shutting_down(&self) -> bool {
        self.shutdown_deadline.is_some()
    }

    pub(super) fn connected(&self) -> bool {
        self.client.connected()
    }

    pub fn begin(&mut self, id: String, is_open: bool) {
        self.pending = Some(Pending {
            id,
            expected: None,
            failure: None,
            is_open,
            dispatched: false,
        });
    }
    pub fn fail(&mut self, error: &str) {
        if let Some(pending) = &mut self.pending {
            pending.failure = Some(error.to_owned());
        }
    }
    /// An ordinary open's result settles the pending open's expectation.
    pub(super) fn opened(&mut self, opened: &Opened) {
        if self.pending.is_some() {
            match opened {
                Opened::Resolved(resolved) => {
                    self.resolved((resolved.link.path.clone(), resolved.link.revision.clone()))
                }
                Opened::Failed(_) => self.fail("resource open failed"),
                _ => {}
            }
        }
    }
    /// Terminal input supersedes the open a pending request is waiting for.
    pub(super) fn input_supersedes(&mut self, open: &mut Option<OpenJob>) {
        if self.pending.is_some() && open.take().is_some() {
            self.fail("superseded by terminal input");
        }
    }
    pub fn visit_failed(&mut self, error: &str) {
        if self
            .pending
            .as_ref()
            .is_some_and(|pending| !pending.is_open && pending.dispatched)
        {
            self.fail(error);
        }
    }
    pub fn resolved(&mut self, key: (PathBuf, Option<String>)) {
        if let Some(pending) = &mut self.pending {
            pending.expected = Some(key);
        }
    }
    pub fn dispatched(&mut self) {
        if let Some(pending) = &mut self.pending {
            pending.dispatched = true;
        }
    }
    pub fn cancel(&mut self) {
        if let Some(pending) = self.pending.take() {
            self.reply(&pending.id, Err("cancelled".into()));
        }
    }
    pub fn finish(&mut self, nav: &Navigation, frame: &window::Frame) {
        if let Some(pending) = self.pending.take() {
            let result = pending.outcome(nav).map(|()| self.snapshot(nav, frame));
            self.reply(&pending.id, result);
        }
    }
}

#[cfg(test)]
mod tests;
