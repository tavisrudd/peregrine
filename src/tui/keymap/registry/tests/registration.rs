use super::*;

type Observation = (&'static str, std::thread::ThreadId, bool);

/// Last field of the actual snapshot, so notification follows bulk destruction.
pub(in crate::tui) struct RetirementProbe {
    kind: &'static str,
    dropped: std::sync::mpsc::Sender<Observation>,
}

impl Drop for RetirementProbe {
    fn drop(&mut self) {
        let _ = self.dropped.send((
            self.kind,
            std::thread::current().id(),
            crate::worker::WorkerPermit::current().is_some(),
        ));
    }
}

fn watch(
    registry: &Registry,
    bindings: &crate::tui::keymap::KeyBindings,
) -> std::sync::mpsc::Receiver<Observation> {
    let (dropped, observed) = std::sync::mpsc::channel();
    *registry.retirement_probe.lock().unwrap() = Some(RetirementProbe {
        kind: "registry",
        dropped: dropped.clone(),
    });
    *bindings.retirement_probe.lock().unwrap() = Some(RetirementProbe {
        kind: "bindings",
        dropped,
    });
    observed
}

pub(in crate::tui) fn watch_registration_source(
    source: &RegistrationSource,
) -> std::sync::mpsc::Receiver<Observation> {
    watch(&source.snapshot.registry, &source.snapshot.bindings)
}

pub(in crate::tui) fn watch_registration(
    registration: &Registration,
) -> std::sync::mpsc::Receiver<Observation> {
    watch(
        &registration.prepared.snapshot.registry,
        &registration.prepared.snapshot.bindings,
    )
}

pub(in crate::tui) fn prepare(source: RegistrationSource) -> Registration {
    let mut command = spec("hello");
    command.binding = Some("<f5>");
    let mut mode = mode_spec(
        "org-mode",
        &ORG_MODE,
        &[pere_core::rules::Pattern::Extension("derived")],
    );
    mode.namespace = &["ext"];
    source
        .prepare_registration("ext", &[command], vec![mode])
        .unwrap()
}

#[test]
fn whole_extension_registration_keeps_late_failures_and_root_claims_private() {
    let keymap = Keymap::document_defaults(crate::test_fixtures::catalog());
    let before = keymap.registry().clone();
    for bad_mode in ["hello", "bad name"] {
        let mut mode = mode_spec(bad_mode, &ORG_MODE, &[]);
        mode.namespace = &["ext"];
        assert!(
            keymap
                .registration_source()
                .prepare_registration("ext", &[spec("hello")], vec![mode])
                .is_err()
        );
        assert!(Arc::ptr_eq(&before, keymap.registry()));
        assert!(before.lookup("ext/hello").is_none());
        assert!(before.modes.mode_for(std::path::Path::new("x.derived")) != &ORG_MODE);
    }
    let registration = prepare(keymap.registration_source());
    assert!(registration.registry().lookup("ext/hello").is_some());
    assert!(registration.registry().lookup("ext/org-mode").is_some());
    assert!(before.lookup("ext/hello").is_none());
    // A previous failed root claim cannot make the real transaction fail.
    let _ = prepare(keymap.registration_source());
}

#[test]
fn successor_keeps_prior_descriptors_and_namespace_authority() {
    let (keymap, old) = registered_keymap(spec("old"));
    let source = keymap.registration_source();
    assert!(source.prepare_registration("ext", &[], Vec::new()).is_err());
    assert!(
        source
            .prepare_registration("core", &[], Vec::new())
            .is_err()
    );
    let mut command = spec("new");
    command.namespace = &["next"];
    let next = source
        .prepare_registration("next", &[command], Vec::new())
        .unwrap();
    assert_eq!(next.registry().lookup("ext/old"), Some(old));
    let Command::Registered(old_descriptor) = old else {
        panic!("registered fixture")
    };
    assert!(next.registry().owns(old_descriptor));
    let (foreign, foreign_old) = registered_keymap(spec("old"));
    let Command::Registered(foreign_descriptor) = foreign_old else {
        panic!("registered fixture")
    };
    assert!(!next.registry().owns(foreign_descriptor));
    assert!(!next.expects(foreign.registry()));
}
