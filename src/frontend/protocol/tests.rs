use super::*;
use serde_json::json;

#[test]
fn frame_barrier_rejects_unbounded_and_malformed_prefixes() {
    let good = json!({"session":"s1", "connection":"c1", "frame":"f0",
        "input":{"epoch":"i1", "through_byte":"18446744073709551615"},
        "timeout_ms":30000, "geometry":{"columns":54,"rows":30}});
    assert!(matches!(
        decode_control("ui.frame_barrier", &good),
        Ok(Control::FrameBarrier {
            through_byte: u64::MAX,
            ..
        })
    ));
    for bad in ["-1", "1.0", "18446744073709551616", ""] {
        let mut params = good.clone();
        params["input"]["through_byte"] = json!(bad);
        assert!(decode_control("ui.frame_barrier", &params).is_err());
    }
    for bad in [0, 30001] {
        let mut params = good.clone();
        params["timeout_ms"] = json!(bad);
        assert!(decode_control("ui.frame_barrier", &params).is_err());
    }
}

fn initial_parameters() -> Value {
    json!({
        "version":1,
        "providers":[
            {"id":"cards", "schemes":["vfs"], "scopes":["vfs://cards"], "capabilities":["read", "resolve"]},
            {"id":"other", "schemes":["cards"], "scopes":["cards:other"], "capabilities":["read", "resolve"]}
        ],
        "limits":{"record_bytes":MAX_RECORD, "pending_requests":MAX_PENDING},
        "initial_resource":{"uri":"vfs://cards/launch", "canonical_uri":"vfs://cards/launch.org",
            "revision":"launch-version", "text":"* Launch\n"}
    })
}

#[test]
fn initial_resource_rejects_invalid_uri_scope_provider_and_revision() {
    for (field, value) in [
        ("uri", json!("file:/tmp/launch.org")),
        ("uri", json!("vfs://outsiders/launch.org")),
        ("uri", json!("vfs://cards/launch\n")),
        ("canonical_uri", json!("cards:other/launch.org")),
        ("canonical_uri", json!("vfs://outsiders/launch.org")),
        ("revision", json!("")),
        ("revision", json!("bad\nrevision")),
        ("text", Value::Null),
    ] {
        let mut params = initial_parameters();
        params["initial_resource"][field] = value;
        assert!(configuration(&params).is_err(), "accepted invalid {field}");
    }
}

#[test]
fn initial_resource_respects_record_and_text_bounds() {
    let mut params = initial_parameters();
    params["limits"]["record_bytes"] = json!(4096);
    params["initial_resource"]["text"] = json!("x".repeat(4096));
    assert!(configuration(&params).err().unwrap().contains("bounds"));
    params["limits"]["record_bytes"] = json!(MAX_RECORD);
    params["initial_resource"]["text"] = json!("é".repeat(MAX_SNAPSHOT_TEXT_BYTES / 2));
    assert!(configuration(&params).is_ok());
    params["initial_resource"]["text"] = json!("x".repeat(MAX_SNAPSHOT_TEXT_BYTES + 1));
    assert!(configuration(&params).err().unwrap().contains("bounds"));
}

#[test]
fn initial_resource_configuration_clones_share_one_envelope() {
    let original = configuration(&initial_parameters()).unwrap();
    let cloned = original.clone();
    let first = original.initial_resource.unwrap();
    let second = cloned.initial_resource.unwrap();
    assert!(Arc::ptr_eq(&first, &second));
    assert!(first.data.lock().unwrap().take().is_some());
    assert!(second.data.lock().unwrap().is_none());
}

#[test]
fn registered_uri_identity_preserves_directory_and_scheme() {
    for value in [
        "cards:C252",
        "cards:C252/",
        "cards:notes/",
        "cards:files/notes/C252/index.org",
        "test.scheme:items/",
    ] {
        assert_eq!(uri(&virtual_path(value).unwrap()).as_deref(), Some(value));
    }
    assert_ne!(
        virtual_path("cards:C252").unwrap(),
        virtual_path("cards:C252/").unwrap()
    );
    assert!(directory_contains(
        &virtual_path("cards:notes/").unwrap(),
        &virtual_path("cards:notes/a.org").unwrap()
    ));
    assert!(!directory_contains(
        &virtual_path("cards:notes/").unwrap(),
        &virtual_path("cards:notes-other/a.org").unwrap()
    ));
}
#[test]
fn https_directory_identity_retains_one_trailing_slash() {
    for address in ["https://example.com/", "https://example.com/docs/"] {
        assert_eq!(
            uri(&virtual_path(address).unwrap()).as_deref(),
            Some(address)
        );
    }
}
