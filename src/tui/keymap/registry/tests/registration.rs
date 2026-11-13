use super::*;

pub(in crate::tui) fn prepare(source: RegistrationSource) -> Registration {
    let mut command = spec("hello");
    command.binding = Some("<f5>");
    let mut mode = mode_spec(
        "org-mode",
        &ORG_MODE,
        &[crate::mode::Pattern::Extension("derived")],
    );
    mode.namespace = &["ext"];
    source
        .prepare_registration("ext", &[command], vec![mode])
        .unwrap()
}

#[test]
fn whole_extension_registration_keeps_late_failures_and_root_claims_private() {
    let keymap = Keymap::document_defaults();
    let before = keymap.registry().clone();
    for bad_mode in ["hello", "bad name"] {
        let mut mode = mode_spec(bad_mode, &ORG_MODE, &[]);
        mode.namespace = &["ext"];
        assert!(keymap
            .registration_source()
            .prepare_registration("ext", &[spec("hello")], vec![mode])
            .is_err());
        assert!(Arc::ptr_eq(&before, keymap.registry()));
        assert!(before.lookup("ext/hello").is_none());
        assert!(before.modes.mode_for(std::path::Path::new("x.derived")) != &ORG_MODE);
    }
    let registration = prepare(keymap.registration_source());
    assert!(registration.registry.lookup("ext/hello").is_some());
    assert!(registration.registry.lookup("ext/org-mode").is_some());
    assert!(before.lookup("ext/hello").is_none());
    // A previous failed root claim cannot make the real transaction fail.
    let _ = prepare(keymap.registration_source());
}

#[test]
fn successor_keeps_prior_descriptors_and_namespace_authority() {
    let (keymap, old) = registered_keymap(spec("old"));
    let source = keymap.registration_source();
    assert!(source.prepare_registration("ext", &[], Vec::new()).is_err());
    assert!(source
        .prepare_registration("core", &[], Vec::new())
        .is_err());
    let mut command = spec("new");
    command.namespace = &["next"];
    let next = source
        .prepare_registration("next", &[command], Vec::new())
        .unwrap();
    assert_eq!(next.registry.lookup("ext/old"), Some(old));
    let Command::Registered(old_descriptor) = old else {
        panic!("registered fixture")
    };
    assert!(next.registry.owns(old_descriptor));
    let (foreign, foreign_old) = registered_keymap(spec("old"));
    let Command::Registered(foreign_descriptor) = foreign_old else {
        panic!("registered fixture")
    };
    assert!(!next.registry.owns(foreign_descriptor));
    assert!(!next.expects(foreign.registry()));
}
