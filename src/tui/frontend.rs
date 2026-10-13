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
    session: String,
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
        self.shutdown_deadline
            .map(|deadline| deadline.min(Instant::now() + Duration::from_millis(20)))
    }

    pub fn new(client: Arc<Client>) -> Self {
        Self {
            client,
            pending: None,
            shutdown_deadline: None,
            initialized: false,
            session: crate::frontend::discriminator("s"),
        }
    }
    pub fn snapshot(&self, nav: &Navigation, frame: &window::Frame) -> Value {
        let selected = nav.selected_id.map(|id| id.wire());
        let buffers: Vec<_> = nav.store.entries().map(|(id, key)| {
            json!({"id":id.wire(),"uri":crate::frontend::label(&key.0).unwrap_or_else(|| format!("file:{}", key.0.display())),"revision":key.1,"version":nav.store.resource_data(id).and_then(|resource|resource.version.as_deref().map(str::to_owned))})
        }).collect();
        json!({"session":self.session,"connection":self.client.epoch,"frames":[{"id":format!("f{}",frame.id().0),
            "windows":[{"id":frame.selected().wire(),"buffer":selected,
                "position":{"line":nav.location().mark.source_line,"tree":nav.source_view.as_ref().map_or(nav.app.tree_focused(), |view| view.tree_focused())}}]}],"buffers":buffers})
    }
    pub fn valid(&self, target: &Target, nav: &Navigation, frame: &window::Frame) -> bool {
        target.session == self.session
            && target.connection == self.client.epoch
            && target.frame == format!("f{}", frame.id().0)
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
    pub fn reply(&self, id: &str, result: Result<Value, String>) {
        let _ = self.client.reply(id, result);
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
    pub fn fail(&mut self, error: String) {
        if let Some(pending) = &mut self.pending {
            pending.failure = Some(error);
        }
    }
    pub fn visit_failed(&mut self, error: String) {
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
mod tests {
    use super::*;
    use std::os::unix::net::UnixStream;
    #[test]
    fn readiness_facts_are_idle_without_allocation_and_retain_shutdown_deadline() {
        let (socket, _peer) = UnixStream::pair().unwrap();
        let connection = crate::frontend::Connection::from_socket(socket).unwrap();
        let mut service = Service::new(connection.client.clone());
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                assert!(!service.needs_poll());
                assert!(!service.shutdown_ready());
                assert_eq!(service.readiness_deadline(), None);
            }
        });
        assert_eq!(allocations, 0);
        let expired = Instant::now() - Duration::from_secs(1);
        service.shutdown_deadline = Some(expired);
        assert!(service.shutdown_ready());
        assert_eq!(service.readiness_deadline(), Some(expired));
        service.shutdown_deadline = Some(Instant::now() + Duration::from_secs(60));
        let before = Instant::now();
        let due = service.readiness_deadline().unwrap();
        let after = Instant::now();
        assert!(
            (before + Duration::from_millis(20)..=after + Duration::from_millis(20)).contains(&due)
        );
    }

    #[test]
    fn snapshot_target_uses_live_session_connection_and_registry_identity() {
        let (socket, _peer) = UnixStream::pair().unwrap();
        let connection = crate::frontend::Connection::from_socket(socket).unwrap();
        let service = Service::new(connection.client.clone());
        let path = PathBuf::from("session-test.org");
        let app = App::new("* A\n", &path, 100, 30);
        let mut nav = Navigation::new(app, None, false, path);
        let frame = window::Frame::new(window::FrameId(0), window::WindowId::FIRST);
        let snapshot = service.snapshot(&nav, &frame);
        let target = Target {
            session: snapshot["session"].as_str().unwrap().into(),
            connection: snapshot["connection"].as_str().unwrap().into(),
            frame: snapshot["frames"][0]["id"].as_str().unwrap().into(),
            window: snapshot["frames"][0]["windows"][0]["id"]
                .as_str()
                .unwrap()
                .into(),
            buffer: Some(
                snapshot["frames"][0]["windows"][0]["buffer"]
                    .as_str()
                    .unwrap()
                    .into(),
            ),
        };
        assert!(service.valid(&target, &nav, &frame));
        assert!(!Service::new(connection.client.clone()).valid(&target, &nav, &frame));
        nav.store.kill(nav.selected_id.unwrap()).unwrap();
        assert!(!service.valid(&target, &nav, &frame));
    }
    #[test]
    fn pending_completion_rejects_uninstalled_open_and_resets_cancelled_state() {
        let (socket, _peer) = UnixStream::pair().unwrap();
        let connection = crate::frontend::Connection::from_socket(socket).unwrap();
        let mut service = Service::new(connection.client.clone());
        let path = PathBuf::from("pending.org");
        let nav = Navigation::new(
            App::new("* Here\n", &path, 100, 30),
            None,
            false,
            path.clone(),
        );
        service.begin("open".into(), true);
        assert!(service.pending.as_ref().unwrap().outcome(&nav).is_err());
        service.resolved((path.clone(), None));
        assert!(service.pending.as_ref().unwrap().outcome(&nav).is_ok());
        service.fail("superseded".into());
        assert!(service.pending.as_ref().unwrap().outcome(&nav).is_err());
        service.cancel();
        assert!(service.pending.is_none());
        service.begin("execute".into(), false);
        assert!(service.pending.as_ref().unwrap().outcome(&nav).is_err());
        service.dispatched();
        assert!(service.pending.as_ref().unwrap().outcome(&nav).is_ok());
        service.visit_failed("provider reload failed".into());
        assert_eq!(
            service.pending.as_ref().unwrap().outcome(&nav).unwrap_err(),
            "provider reload failed"
        );
        service.cancel();
        service.begin("next-open".into(), true);
        assert!(service.pending.as_ref().unwrap().failure.is_none());
        assert!(service.pending.as_ref().unwrap().expected.is_none());
    }
}
