use super::*;
use crate::tui::keymap::registry::{CommandBody, GuestExport, spec};

pub(in crate::tui) fn install(runtime: &mut SessionRuntime) -> Vec<ViewCommand> {
    let mut keymap = keymap::Keymap::document_defaults(crate::test_fixtures::catalog());
    let owner = keymap.claim_namespace("ext").unwrap();
    let names = [
        ("next-word-line", "<f5>", false),
        ("fold-depth", "<f6>", false),
        ("spin", "<f7>", false),
        ("native-next-word-line", "<f8>", true),
        ("native-fold-depth", "<f9>", true),
        ("native-null-next-word-line", "<f10>", true),
    ];
    let specs: Vec<_> = names
        .iter()
        .map(|&(name, binding, native)| {
            let mut spec = spec(name);
            spec.binding = Some(binding);
            spec.body = if native {
                CommandBody::Native(enqueue_native)
            } else {
                CommandBody::GuestExport(GuestExport {
                    component: 0,
                    function: 0,
                })
            };
            spec
        })
        .collect();
    let commands = keymap.register_commands(&owner, &specs).unwrap();
    runtime.registry = keymap.registry().clone();
    runtime.navigation.registry = runtime.registry.clone();
    runtime
        .navigation
        .app
        .configure_registry(runtime.registry.clone());
    runtime.frame.input.keymap = keymap;
    crate::ext::command::tests::install(runtime.extensions.as_ref().unwrap().host.clone(), "ext");
    commands
}

pub(in crate::tui) fn settle(runtime: &mut SessionRuntime) {
    for _ in 0..200 {
        collect(runtime);
        if !runtime.extensions.as_ref().unwrap().pending() {
            return;
        }
        runtime.extensions.as_mut().unwrap().wait_ready_for_test();
    }
    panic!("extension fixture did not settle at its publication barriers");
}

#[test]
fn supersession_cancels_loader_before_deferred_retirement() {
    let mut commands = GuestCommands::default();
    let (entered, started) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel();
    let (observed, cancelled) = std::sync::mpsc::channel();
    let job = WorkerJob::spawn_waking("Held extension install", move |permit| {
        entered.send(()).unwrap();
        released.recv().unwrap();
        observed.send(permit.cancelled()).unwrap();
        Ok(())
    });
    commands.loading = Some(Loading::Installing(job));
    started.recv_timeout(Duration::from_secs(10)).unwrap();
    let (_, allocations) = crate::alloc_count::count_allocations(|| commands.cancel());
    assert_eq!(allocations, 0);
    assert!(commands.loading.is_none());
    assert!(commands.retired_loading.is_some());
    release.send(()).unwrap();
    assert!(cancelled.recv_timeout(Duration::from_secs(10)).unwrap());
    commands.retire_cancelled();
}

#[test]
fn owner_with_no_guest_work_is_idle_until_something_is_pending() {
    let mut commands = GuestCommands::default();
    assert!(commands.idle());
    commands.notice = true;
    assert!(!commands.idle());
    commands.notice = false;
    assert!(commands.idle());
    commands.report_ready.store(true, Ordering::Release);
    assert!(!commands.idle());
}
