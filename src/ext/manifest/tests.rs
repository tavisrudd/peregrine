use super::*;
use crate::ext::tests::on_worker;
use crate::test_fixtures::FixtureDir;
use pere_ext::{Compile, InProcess, Kind, Pool, fixture};

pub(crate) fn declaration(wasm: &[u8], capabilities: &str) -> String {
    format!(
        "namespace='ext'\ncomponent='guest.wasm'\nsha256='{}'\n{capabilities}",
        content_hash(wasm)
    )
}

#[test]
fn metadata_has_explicit_root_pin_capabilities_and_no_grants() {
    let valid = declaration(
        &[],
        "[[capabilities]]\nkind='outline'\nmode='core/org-mode'\n\
         [[capabilities]]\nkind='command'\nname='ext/nested/hello'\ndoc='Hello.'",
    );
    let parsed = Manifest::parse(&valid, &crate::test_fixtures::CATALOG).unwrap();
    assert_eq!(parsed.namespace(), "ext");
    assert_eq!(parsed.capabilities().len(), 2);
    assert!(
        Manifest::parse(
            &valid.replace("guest.wasm", "./guest.wasm"),
            &crate::test_fixtures::CATALOG
        )
        .is_ok()
    );
    for invalid in [
        valid.replace("namespace='ext'\n", ""),
        valid.replace("namespace='ext'", "namespace='core'"),
        valid.replace("namespace='ext'", "namespace='ext/nested'"),
        valid.replace("kind='outline'", "kind='network'"),
        valid.replace("core/org-mode", "core/no-such-mode"),
        valid.replace("guest.wasm", "../guest.wasm"),
        valid.replace("guest.wasm", "/guest.wasm"),
        valid.replace("guest.wasm", "."),
        valid.replace("ext/nested/hello", "hello"),
        valid.replace("ext/nested/hello", "ext//hello"),
        valid.replace("doc='Hello.'", "doc=''"),
        valid.replace("namespace='ext'", "grants=['filesystem']\nnamespace='ext'"),
        valid.replace("namespace='ext'", "unknown=true\nnamespace='ext'"),
        valid.replace(&content_hash(&[]), &"X".repeat(64)),
    ] {
        assert!(
            Manifest::parse(&invalid, &crate::test_fixtures::CATALOG).is_err(),
            "accepted {invalid}"
        );
    }
}

#[test]
fn pin_mismatch_and_missing_manifest_are_directory_attributed() {
    let wasm = fixture::calls();
    let metadata = declaration(&wasm, "");
    let files = FixtureDir::new(&[
        ("changed/manifest.toml", metadata.as_bytes()),
        ("changed/guest.wasm", b"changed"),
    ]);
    let changed = files.path().join("changed");
    let absent = files.path().join("absent");
    let results = on_trigger(
        vec![changed.clone(), absent.clone()],
        crate::test_fixtures::catalog(),
        Default::default(),
    )
    .wait_result()
    .unwrap();
    let first = results[0].as_ref().err().unwrap();
    assert!(first.contains("SHA-256 mismatch"), "{first}");
    assert!(first.contains(changed.to_str().unwrap()));
    assert!(
        results[1]
            .as_ref()
            .err()
            .unwrap()
            .contains(absent.to_str().unwrap())
    );
}

#[test]
fn historical_describe_cannot_register_undeclared_derived_modes() {
    let manifest = Manifest::parse(&declaration(&[], ""), &crate::test_fixtures::CATALOG).unwrap();
    let description = Description {
        namespace: "ext".into(),
        commands: Vec::new(),
        modes: vec![DescribedMode {
            name: "ext/derived-mode".into(),
            parent: "core/org-mode".into(),
            doc: "An undeclared mode.".into(),
            faces: vec!["keyword".into()],
        }],
    };
    assert!(!manifest.agrees(&description));
}

#[test]
fn derived_metadata_has_literal_rules_and_typed_interactive_requirements() {
    let text = declaration(
        &[],
        "\
[[modes]]
name='ext/json-mode'
parent='core/json-mode'
label='Extension JSON'
doc='Use extension JSON.'
rules=[{kind='extension',text='xjson'}, {kind='name',text='note[1]'}, {kind='path',text='/virtual'}]
[[capabilities]]
kind='outline'
mode='ext/json-mode'
[[capabilities]]
kind='command'
name='ext/hello'
doc='Hello.'
binding='C-c h'
[capabilities.interactive]
requires=['window-input','outline']
standalone-pick=false
",
    );
    let manifest = Manifest::parse(&text, &crate::test_fixtures::CATALOG).unwrap();
    assert_eq!(manifest.modes()[0].rules.len(), 3);
    std::assert_matches!(
        manifest.modes()[0].rules[1].pattern(),
        pere_core::rules::Pattern::Name("note[1]")
    );
    let Capability::Command {
        interactive,
        binding,
        ..
    } = &manifest.capabilities()[1]
    else {
        panic!("command metadata")
    };
    assert_eq!(
        interactive.requires,
        [
            crate::command_name::Requirement::WindowInput,
            crate::command_name::Requirement::Outline
        ]
    );
    assert_eq!(binding.as_deref(), Some("C-c h"));
    for invalid in [
        text.replace("ext/json-mode", "ext//json-mode"),
        text.replace("core/json-mode", "core/no-parent"),
        text.replace("label='Extension JSON'", "label=''"),
        text.replace("doc='Use extension JSON.'", "doc=''"),
        text.replace("text='xjson'", "text=''"),
        text.replace("kind='name'", "kind='regex'"),
        text.replace("'window-input'", "'unknown-requirement'"),
        text.replace("standalone-pick=false", "unknown=false"),
    ] {
        assert!(
            Manifest::parse(&invalid, &crate::test_fixtures::CATALOG).is_err(),
            "{invalid}"
        );
    }
    let mut description = Description {
        namespace: "ext".into(),
        commands: vec![DescribedCommand {
            name: "ext/hello".into(),
            doc: "Hello.".into(),
        }],
        modes: vec![DescribedMode {
            name: "ext/json-mode".into(),
            parent: "core/json-mode".into(),
            doc: "Use extension JSON.".into(),
            faces: Vec::new(),
        }],
    };
    assert!(manifest.agrees(&description));
    description.modes[0].parent = "core/org-mode".into();
    assert!(!manifest.agrees(&description));
    description.modes[0].parent = "core/json-mode".into();
    description.modes[0].faces.push("keyword".into());
    assert!(!manifest.agrees(&description));
}

/// Use the shared compile/load and host owners; each failure is checked
/// before any candidate can be retrieved for an ordinary capability call.
fn install_fixture(wasm: Vec<u8>, metadata: String, expected: Option<&'static str>) {
    let files = FixtureDir::new(&[
        ("manifest.toml", metadata.as_bytes()),
        ("guest.wasm", &wasm),
    ]);
    let verified = on_trigger(
        vec![files.path().to_owned()],
        crate::test_fixtures::catalog(),
        Default::default(),
    )
    .wait_result()
    .unwrap()
    .pop()
    .unwrap()
    .unwrap();
    let (host, _reports) = Host::new(Pool::DEFAULT);
    on_worker(move |permit| {
        let artifact = InProcess::default().compile(&wasm, SETTINGS)?;
        let loaded = pere_ext::load_bytes(host.engine(permit)?, Kind::Component, &artifact)
            .map_err(|e| format!("{e:?}"))?;
        let result = verified.install(&host, permit, "ext", loaded);
        match expected {
            Some(expected) => {
                let error = result.err().expect("fixture must be refused").to_string();
                assert!(error.contains(expected), "{error}");
                assert!(host.installed_extension("ext").is_none());
                if matches!(expected, "ungranted-operation" | "not a component function") {
                    assert_eq!(host.activity().counts().instances, 0);
                }
            }
            None => {
                let installed = result.map_err(|e| e.to_string())?;
                assert!(Arc::ptr_eq(
                    &installed,
                    &host.installed_extension("ext").unwrap()
                ));
            }
        }
        Ok(())
    });
}

#[test]
fn empty_grants_refuse_a_named_import_at_linkage() {
    let wasm = fixture::importing("ungranted-operation");
    let metadata = declaration(&wasm, "");
    install_fixture(wasm, metadata, Some("ungranted-operation"));
}

#[test]
fn describe_absence_agreement_wrong_type_and_disagreement() {
    let commands = "[[capabilities]]\nkind='command'\nname='ext/hello'\ndoc='Hello.'";
    for (wasm, capabilities, error) in [
        (fixture::calls(), "", None),
        (fixture::describing("ext", &[]), "", None),
        (
            fixture::describing("ext", &[("ext/hello", "Hello.")]),
            commands,
            None,
        ),
        (fixture::malformed_describe(), "", Some("type mismatch")),
        (fixture::runaway_describe(), "", Some("deadline")),
        (
            fixture::non_function_describe(),
            "",
            Some("not a component function"),
        ),
        (
            fixture::describing("other", &[]),
            "",
            Some("differs from manifest"),
        ),
        (
            fixture::describing("ext", &[("ext/hello", "Wrong doc")]),
            commands,
            Some("differs from manifest"),
        ),
        (
            fixture::describing("ext", &[("ext/wrong-name", "Hello.")]),
            commands,
            Some("differs from manifest"),
        ),
        (
            fixture::describing("ext", &[]),
            commands,
            Some("differs from manifest"),
        ),
    ] {
        let metadata = declaration(&wasm, capabilities);
        install_fixture(wasm, metadata, error);
    }
}
