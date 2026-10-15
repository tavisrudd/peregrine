//! Static identities captured at named execution boundaries, never map queries.
use super::keymap::{Command, CommandName};
use crate::event_trace::{self as trace, Context, Record};

/// Match the user-visible local command prefix in the exact core namespace.
/// Classification happens at admission, before bounded trace metadata can evict.
pub(super) fn is_statistics_command(name: CommandName) -> bool {
    is_statistics_name(
        name.namespace.segments(),
        name.mode.map(|mode| mode.stem()),
        name.short,
    )
}

/// The same predicate accepts retained static identity components without formatting.
pub(super) fn is_statistics_name(namespace: &[&str], mode: Option<&str>, name: &str) -> bool {
    if namespace != ["core"] {
        return false;
    }
    let mut local = mode
        .into_iter()
        .flat_map(str::bytes)
        .chain(mode.map(|_| b'-'))
        .chain(name.bytes());
    for expected in b"interaction-stats" {
        if local.next() != Some(*expected) {
            return false;
        }
    }
    matches!(local.next(), None | Some(b'-'))
}

/// Keep the admitted/replayed command on its existing causal context. Names
/// remain separate static components; qualified-name formatting is cold work.
pub(super) fn command(command: Command, owner: &std::path::Path) {
    if !trace::enabled() {
        return;
    }
    if let Some(context) = trace::current() {
        trace::emit(command_record(context, command.identity()));
        trace::emit(resource_record(
            context.event_id,
            trace::ResourceRole::OwnerAtDispatch,
            owner,
        ));
    }
}

/// A burst follower executes under its own ingress identity even while the
/// outer dispatch still has the first event's thread-local context installed.
pub(super) fn input_command(input: &super::interaction_input::InputEvent, command: Command) {
    if trace::enabled() {
        if let Some(record) = input_command_record(input, command) {
            trace::emit(record);
        }
    }
}

pub(super) fn input_command_record(
    input: &super::interaction_input::InputEvent,
    command: Command,
) -> Option<Record> {
    input
        .stamp
        .as_ref()
        .map(|stamp| command_record(Context::root(trace::EventId(stamp.id)), command.identity()))
}

pub(super) fn resource_record(
    id: trace::EventId,
    role: trace::ResourceRole,
    path: &std::path::Path,
) -> Record {
    let source = path.as_os_str().as_encoded_bytes();
    let kept = source.len().min(64);
    let mut bytes = [0; 64];
    bytes[..kept].copy_from_slice(&source[source.len() - kept..]);
    Record::Resource {
        id,
        role,
        original_len: source.len() as u64,
        bytes,
        truncated: kept < source.len(),
    }
}

pub(super) fn destination(context: Option<Context>, path: &std::path::Path) {
    if trace::enabled() {
        if let Some(context) = context {
            trace::emit(resource_record(
                context.event_id,
                trace::ResourceRole::Destination,
                path,
            ));
        }
    }
}

/// Semantic selection before loading is evidence of intent, not adoption.
pub(super) fn requested_destination(path: &std::path::Path) {
    if trace::enabled() {
        if let Some(context) = trace::current() {
            trace::emit(resource_record(
                context.event_id,
                trace::ResourceRole::RequestedDestination,
                path,
            ));
        }
    }
}

fn command_record(context: Context, name: CommandName) -> Record {
    Record::Command {
        context,
        namespace: name.namespace.segments(),
        mode: name.mode.map(|mode| mode.stem()),
        name: name.short,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command_name::Namespace;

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
                assert!(
                    matches!(record,Record::Resource {id:trace::EventId(9),role:trace::ResourceRole::Destination,original_len,bytes,truncated:true} if original_len==raw.len() as u64 && bytes.as_slice()==&raw[raw.len()-64..])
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
        assert!(matches!(
            short,
            Record::Resource {
                original_len: 15,
                truncated: false,
                ..
            }
        ));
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
            super::super::interaction_details::resource_label(original_len, &bytes, truncated)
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
                assert!(
                    matches!(command_record(context, identity), Record::Command {
                    context: observed,
                    namespace: &["extension", "nested"],
                    mode: Some("directory-search"),
                    name: "self-insert",
                } if observed == context)
                );
            }
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn global_commands_have_no_invented_mode_or_dynamic_text() {
        let context = Context::root(trace::new_event_id());
        assert!(matches!(
            command_record(context, Command::ForwardChar.identity()),
            Record::Command {
                namespace: &["core"],
                mode: None,
                name: "forward-char",
                ..
            }
        ));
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
        assert!(matches!(
            first,
            Record::Command {
                mode: Some("directory-search"),
                ..
            }
        ));
        assert!(matches!(last, Record::Command {
            context: observed, namespace: &["core"], mode: None, name: "forward-char",
        } if observed == context));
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
                assert!(matches!(
                    input_command_record(&follower, Command::LineDown),
                    Some(Record::Command { context, namespace: &["core"], mode: None, name: "next-line" })
                        if context == Context::root(trace::EventId(101))
                ));
            }
        });
        assert_eq!(allocations, 0);
        assert_eq!(trace::current(), Some(outer));
        assert!(input_command_record(
            &InputEvent::synthetic(follower.event.clone()),
            Command::LineDown
        )
        .is_none());
        assert_eq!(follower.stamp.as_ref().unwrap().id, 101);
    }
}
