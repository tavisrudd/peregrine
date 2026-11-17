use super::*;
use crate::command_name::Namespace;

#[test]
fn warm_sequence_and_burst_context_capture_allocate_nothing() {
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
    let mut keymap =
        super::super::keymap::Keymap::document_defaults(crate::test_fixtures::catalog());
    keymap.set_modes(&pere_lang::modes::RUST_MODE, &[], &[]);
    let input = super::super::interaction_input::InputEvent::with_stamp(
        Event::Key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)),
        Some(super::super::interaction_input::Stamp {
            id: 919,
            kind: super::super::interaction_statistics::Kind::Key,
            started: std::time::Instant::now(),
        }),
    );
    let _context = trace::context_guard(Context::root(trace::EventId(918)));
    let prefix = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL);
    let finish = KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL);
    keymap.feed(prefix);
    keymap.feed(finish);
    resolved_keymap(&keymap);
    input_context(&input, &keymap);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..32 {
            keymap.feed(prefix);
            keymap.feed(finish);
            resolved_keymap(&keymap);
            input_context(&input, &keymap);
            legacy_handler("test-picker", std::path::Path::new("*test*"));
        }
    });
    assert_eq!(allocations, 0);
    assert_eq!(trace::RECORD_BYTES, 96);
}

#[test]
fn statistics_exclusion_matches_only_the_exact_core_command_prefix() {
    for short in [
        "interaction-stats",
        "interaction-stats-dump",
        "interaction-stats-refresh-or-recenter",
        "interaction-stats-mode",
    ] {
        assert!(is_statistics_command(CommandName {
            namespace: Namespace::CORE,
            mode: None,
            short
        }));
        assert!(!is_statistics_command(CommandName {
            namespace: Namespace::new(&["extension"]),
            mode: None,
            short
        }));
        assert!(!is_statistics_command(CommandName {
            namespace: Namespace::new(&["core", "extension"]),
            mode: None,
            short
        }));
    }
    for short in [
        "inspect-action",
        "interaction-statsx",
        "my-interaction-stats",
        "interaction-stat",
    ] {
        assert!(!is_statistics_command(CommandName {
            namespace: Namespace::CORE,
            mode: None,
            short
        }));
    }
}

#[test]
fn resource_capture_is_bounded_allocation_free_and_keeps_the_target_suffix() {
    let path = std::path::PathBuf::from(format!("/{}target-file.rs", "parent/".repeat(40)));
    let raw = path.as_os_str().as_encoded_bytes();
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            let record =
                resource_record(trace::EventId(9), trace::ResourceRole::Destination, &path);
            std::assert_matches!(record,Record::Resource {id:trace::EventId(9),role:trace::ResourceRole::Destination,original_len,bytes,truncated:true} if original_len==raw.len() as u64 && bytes.as_slice()==&raw[raw.len()-64..]
            );
        }
    });
    assert_eq!(allocations, 0);
    assert_eq!(trace::RECORD_BYTES, 96);
    let short = resource_record(
        trace::EventId(8),
        trace::ResourceRole::OwnerAtDispatch,
        std::path::Path::new("*generated*.org"),
    );
    std::assert_matches!(
        short,
        Record::Resource {
            original_len: 15,
            truncated: false,
            ..
        }
    );
}

#[cfg(unix)]
#[test]
fn resource_capture_preserves_non_utf8_path_bytes_without_conversion() {
    use std::os::unix::ffi::OsStringExt;
    let path =
        std::path::PathBuf::from(std::ffi::OsString::from_vec(b"/root/file-\xff.rs".to_vec()));
    let record = resource_record(trace::EventId(4), trace::ResourceRole::Destination, &path);
    let Record::Resource {
        original_len,
        bytes,
        truncated,
        ..
    } = record
    else {
        panic!("resource snapshot");
    };
    assert_eq!(&bytes[..original_len as usize], b"/root/file-\xff.rs");
    assert!(!truncated);
    assert!(
        super::super::interaction_details::resource_label(
            &crate::test_fixtures::CATALOG,
            original_len,
            &bytes,
            truncated,
        )
        .contains("\\xff")
    );
}

#[test]
fn qualified_command_metadata_is_static_and_replay_preserves_context() {
    let context = Context::root(trace::new_event_id());
    let identity = CommandName {
        namespace: Namespace::new(&["extension", "nested"]),
        mode: Some(super::super::keymap::Mode::EntrySearch),
        short: "self-insert",
    };
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..2 {
            std::assert_matches!(command_record(context, identity), Record::Command {
                context: observed,
                namespace: &["extension", "nested"],
                mode: Some("directory-search"),
                name: "self-insert",
            } if observed == context
            );
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn global_commands_have_no_invented_mode_or_dynamic_text() {
    let context = Context::root(trace::new_event_id());
    std::assert_matches!(
        command_record(context, Command::ForwardChar.identity()),
        Record::Command {
            namespace: &["core"],
            mode: None,
            name: "forward-char",
            ..
        }
    );
    assert_eq!(trace::RECORD_BYTES, 96);
}

#[test]
fn global_admission_clears_the_previous_minor_mode_atomically() {
    let context = Context::root(trace::new_event_id());
    let minor = CommandName {
        namespace: Namespace::CORE,
        mode: Some(super::super::keymap::Mode::EntrySearch),
        short: "self-insert",
    };
    let first = command_record(context, minor);
    let last = command_record(context, Command::ForwardChar.identity());
    std::assert_matches!(
        first,
        Record::Command {
            mode: Some("directory-search"),
            ..
        }
    );
    std::assert_matches!(last, Record::Command {
        context: observed, namespace: &["core"], mode: None, name: "forward-char",
    } if observed == context);
    // Ring eviction may discard either whole record. Every retained record
    // still carries a complete identity; there is no field-wise merge.
    for retained in [first, last] {
        match retained {
            Record::Command {
                mode: Some("directory-search"),
                name: "self-insert",
                ..
            }
            | Record::Command {
                mode: None,
                name: "forward-char",
                ..
            } => {}
            _ => panic!("an admission must retain one complete command identity"),
        }
    }
}

#[test]
fn burst_metadata_uses_the_follower_stamp_instead_of_the_outer_dispatch_context() {
    use super::super::interaction_input::{InputEvent, Stamp};
    use super::super::interaction_statistics::Kind;
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
    let outer = Context::root(trace::EventId(100));
    let _outer = trace::context_guard(outer);
    let follower = InputEvent::with_stamp(
        Event::Key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)),
        Some(Stamp {
            id: 101,
            kind: Kind::Key,
            started: std::time::Instant::now(),
        }),
    );
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            std::assert_matches!(
                input_command_record(&follower, Command::LineDown),
                Some(Record::Command { context, namespace: &["core"], mode: None, name: "next-line" })
                    if context == Context::root(trace::EventId(101))
            );
        }
    });
    assert_eq!(allocations, 0);
    assert_eq!(trace::current(), Some(outer));
    assert!(
        input_command_record(
            &InputEvent::synthetic(follower.event.clone()),
            Command::LineDown
        )
        .is_none()
    );
    assert_eq!(follower.stamp.as_ref().unwrap().id, 101);
}
