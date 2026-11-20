use super::*;
use crate::tui::frame_state::{Fixture, rust_session};
use crate::tui::window::CompanionView;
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
    service.fail("superseded");
    assert!(service.pending.as_ref().unwrap().outcome(&nav).is_err());
    service.cancel();
    assert!(service.pending.is_none());
    service.begin("execute".into(), false);
    assert!(service.pending.as_ref().unwrap().outcome(&nav).is_err());
    service.dispatched();
    assert!(service.pending.as_ref().unwrap().outcome(&nav).is_ok());
    service.visit_failed("provider reload failed");
    assert_eq!(
        service.pending.as_ref().unwrap().outcome(&nav).unwrap_err(),
        "provider reload failed"
    );
    service.cancel();
    service.begin("next-open".into(), true);
    assert!(service.pending.as_ref().unwrap().failure.is_none());
    assert!(service.pending.as_ref().unwrap().expected.is_none());
}

#[test]
fn loop_observers_settle_only_a_pending_request_and_idle_without_allocation() {
    let (socket, _peer) = UnixStream::pair().unwrap();
    let connection = crate::frontend::Connection::from_socket(socket).unwrap();
    let mut service = Service::new(connection.client.clone());
    let surface = ScreenSize {
        width: 100,
        height: 30,
    };
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for serial in 0..100 {
            service.input_read(Some(serial));
            service.frame_published(true, Some(serial), surface, None);
            service.fail("no request is pending");
            service.visit_failed("no request is pending");
        }
    });
    assert_eq!(allocations, 0);
    assert!(service.input_serial.is_none() && service.accepted_output.is_none());
    service.owns_pty_input = true;
    service.input_read(Some(7));
    assert_eq!(service.input_serial, Some(7));
    service.frame_published(true, Some(8), surface, Some(("epoch".into(), 3)));
    assert_eq!(
        service.accepted_output,
        Some((8, surface, std::rc::Rc::from("epoch"), 3))
    );
    service.frame_published(false, Some(9), surface, Some(("epoch".into(), 4)));
    assert!(service.accepted_output.is_none());

    let path = PathBuf::from("observed.org");
    let nav = Navigation::new(
        App::new("* Here\n", &path, 100, 30),
        None,
        false,
        path.clone(),
    );
    let mut open = Some(OpenJob::spawn("observed".into(), "test open", |_| {
        Err("unused".into())
    }));
    service.input_supersedes(&mut open);
    assert!(open.is_some(), "input without a request keeps the open");
    service.begin("open".into(), true);
    service.input_supersedes(&mut open);
    assert!(open.is_none());
    service.input_supersedes(&mut open);
    assert_eq!(
        service.pending.as_ref().unwrap().outcome(&nav).unwrap_err(),
        "superseded by terminal input"
    );
    service.cancel();
    service.begin("execute".into(), false);
    service.visit_failed("not dispatched yet");
    assert!(service.pending.as_ref().unwrap().failure.is_none());
    service.dispatched();
    service.visit_failed("reload failed");
    assert_eq!(
        service.pending.as_ref().unwrap().outcome(&nav).unwrap_err(),
        "reload failed"
    );
}

#[test]
fn snapshot_tree_focus_follows_selected_source_not_document_shell() {
    let (socket, _peer) = UnixStream::pair().unwrap();
    let connection = crate::frontend::Connection::from_socket(socket).unwrap();
    let service = Service::new(connection.client.clone());
    let fixture = Fixture::new("frontend-source-tree-focus");
    let mut runtime = rust_session(&fixture, 100);
    runtime.navigation.app.enter_tree();
    let nav = &mut runtime.navigation;
    assert_eq!(
        service.snapshot(nav, &runtime.frame.selection)["frames"][0]["windows"][0]["position"]["tree"],
        false
    );
    nav.source_view.as_mut().unwrap().set_tree_focus(true);
    assert_eq!(
        service.snapshot(nav, &runtime.frame.selection)["frames"][0]["windows"][0]["position"]["tree"],
        true
    );
}
