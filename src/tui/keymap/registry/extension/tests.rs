use super::*;
use crate::ext::manifest::fixture_manifest;

fn metadata() -> String {
    fixture_manifest(
        &[],
        "\
[[capabilities]]
kind='command'
name='ext/nested/hello'
doc='Hello from the extension.'
binding='C-c h'
[capabilities.interactive]
requires=['window-input', 'outline']
[[modes]]
name='ext/rust-mode'
parent='core/rust-mode'
label='Extension Rust'
doc='Use extension Rust.'
rules=[{kind='extension', text='derived'}]
",
    )
}

#[test]
fn manifest_registration_uses_shared_names_commands_modes_and_literal_rules() {
    let keymap = super::super::super::Keymap::document_defaults(crate::test_fixtures::catalog());
    let manifest = Manifest::parse(&metadata(), &crate::test_fixtures::CATALOG).unwrap();
    let registration = keymap
        .registration_source()
        .prepare_manifest(&manifest)
        .unwrap();
    let registry = registration.registry();
    let command = registry.lookup("ext/nested/hello").unwrap();
    assert_eq!(command.doc(), "Hello from the extension.");
    let Command::Registered(descriptor) = command else {
        panic!("registered command")
    };
    assert_eq!(
        descriptor.interactive.requires,
        [Requirement::WindowInput, Requirement::Outline]
    );
    std::assert_matches!(
        descriptor.body,
        CommandBody::GuestExport(GuestExport {
            component: 0,
            function: 0
        })
    );
    let mode = registry
        .modes
        .mode_for(std::path::Path::new("test.derived"));
    assert_eq!(mode.name.render(NameDisplay::Qualified), "ext/rust-mode");
    assert_eq!(
        registry.lookup("ext/rust-mode"),
        Some(Command::SetMajorMode(mode))
    );
    assert!(std::ptr::eq(
        mode.grammar().unwrap(),
        pere_lang::modes::RUST_MODE.grammar().unwrap()
    ));
    assert!(std::ptr::eq(
        mode.highlight(),
        pere_lang::modes::RUST_MODE.highlight()
    ));
    assert!(std::ptr::eq(
        mode.symbols().unwrap(),
        pere_lang::modes::RUST_MODE.symbols().unwrap()
    ));
    let selection = |mode: &'static pere_core::mode::MajorMode| {
        crate::xref::backends(mode)
            .map(|backend| backend.name())
            .collect::<Vec<_>>()
    };
    assert_eq!(selection(mode), selection(&pere_lang::modes::RUST_MODE));
    assert!(keymap.registry().lookup("ext/nested/hello").is_none());
}

#[test]
fn manifest_registration_refuses_late_bindings_ownership_and_outline_activation_whole() {
    let keymap = super::super::super::Keymap::document_defaults(crate::test_fixtures::catalog());
    let valid = metadata();
    for invalid in [
        valid.replace("ext/rust-mode", "ext/nested/hello"),
        valid.replace("C-c h", "<unknown-key>"),
        valid.replace("ext/rust-mode", "other/rust-mode"),
        valid.replace("ext/nested/hello", "other/hello"),
        format!("{valid}\n[[capabilities]]\nkind='outline'\nmode='ext/rust-mode'\n"),
    ] {
        let manifest = Manifest::parse(&invalid, &crate::test_fixtures::CATALOG).unwrap();
        assert!(
            keymap
                .registration_source()
                .prepare_manifest(&manifest)
                .is_err(),
            "{invalid}"
        );
        assert!(keymap.registry().lookup("ext/nested/hello").is_none());
    }
    let unsupported = format!(
        "{}\n[[capabilities]]\nkind='outline'\nmode='ext/rust-mode'\n",
        valid.replace("core/rust-mode", "core/org-mode")
    );
    let manifest = Manifest::parse(&unsupported, &crate::test_fixtures::CATALOG).unwrap();
    assert!(
        keymap
            .registration_source()
            .prepare_manifest(&manifest)
            .err()
            .unwrap()
            .contains("ordinary source parent")
    );
    assert!(
        keymap
            .registration_source()
            .prepare_manifest(&Manifest::parse(&valid, &crate::test_fixtures::CATALOG).unwrap())
            .is_ok()
    );
}
