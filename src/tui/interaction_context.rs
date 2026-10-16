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
    command_at(command, Some(owner));
}

/// An accepted command remains identifiable even if its owner snapshot expired.
pub(super) fn command_at(command: Command, owner: Option<&std::path::Path>) {
    if !trace::enabled() {
        return;
    }
    if let Some(context) = trace::current() {
        let identity = command.identity();
        trace::set_command(trace::CommandIdentity {
            namespace: identity.namespace.segments(),
            mode: identity.mode.map(|mode| mode.stem()),
            name: identity.short,
        });
        trace::emit(command_record(context, command.identity()));
        // Fresh key resolution already records its disposition. Other command
        // paths are proved by this Command record, without duplicate metadata.
        if let Some(owner) = owner {
            trace::emit(resource_record(
                context.event_id,
                trace::ResourceRole::OwnerAtDispatch,
                owner,
            ));
        }
    }
}

/// Record delegation on the same event; actual execution records its command
/// through the ordinary boundary. No extra interaction or completion is created.
pub(super) fn trigger(command: Command) {
    if let Some(context) = trace::current() {
        let name = command.identity();
        trace::emit(Record::CommandTrigger {
            context,
            identity: trace::CommandIdentity {
                namespace: name.namespace.segments(),
                mode: name.mode.map(|mode| mode.stem()),
                name: name.short,
            },
        });
    }
}

/// Shared handlers supply ownership at execution rather than having reporting
/// guess an implementation from the current buffer or winning keymap.
pub(super) fn implementation(owner: crate::command_name::Name) {
    if let Some(context) = trace::current() {
        trace::emit(Record::CommandImplementation { context, owner });
    }
}

pub(super) fn disposition(status: trace::InputDispositionKind, handler: Option<&'static str>) {
    if let Some(context) = trace::current() {
        trace::emit(Record::InputDisposition {
            id: context.event_id,
            status,
            handler,
        });
    }
}

/// A legacy consumer supplies its real handler and pre-mutation resource owner.
/// This records a dispatch gap without inventing a named command or keymap.
pub(super) fn legacy_handler(handler: &'static str, owner: &std::path::Path) {
    if !trace::enabled() {
        return;
    }
    disposition(
        trace::InputDispositionKind::HandledByLegacyHandler,
        Some(handler),
    );
    if let Some(context) = trace::current() {
        trace::emit(resource_record(
            context.event_id,
            trace::ResourceRole::OwnerAtDispatch,
            owner,
        ));
    }
}

pub(super) fn key_resolution(resolution: super::keymap::Resolution) {
    use super::keymap::Resolution;
    use trace::InputDispositionKind as Kind;
    let status = match resolution {
        Resolution::Command(_) => Kind::ResolvedCommand,
        Resolution::Prefix => Kind::Prefix,
        Resolution::Undefined => Kind::UndefinedSequence,
        Resolution::Unbound => Kind::Unbound,
    };
    disposition(status, None);
}

pub(super) fn resolved_keymap(keymap: &super::keymap::Keymap) {
    resolution(keymap.last_resolution());
    let Some(context) = trace::current() else {
        return;
    };
    let Some(sequence) = keymap.last_key_sequence() else {
        return;
    };
    for (chunk, slice) in sequence.keys[..sequence.len].chunks(4).enumerate() {
        let mut keys = [crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Null,
            crossterm::event::KeyModifiers::NONE,
        ); 4];
        keys[..slice.len()].copy_from_slice(slice);
        trace::emit(Record::KeySequence {
            id: context.event_id,
            offset: (chunk * 4) as u8,
            len: slice.len() as u8,
            total: sequence.total.min(u32::MAX as usize) as u32,
            keys,
        });
    }
}

/// Capture only evidence returned by the winning lookup. Formatting is cold.
pub(super) fn resolution(evidence: Option<super::keymap::ResolutionEvidence>) {
    if let Some(context) = trace::current() {
        resolution_for(context.event_id, evidence);
    }
}

pub(super) fn resolution_for(
    id: trace::EventId,
    evidence: Option<super::keymap::ResolutionEvidence>,
) {
    use super::keymap::{ResolvedMap, Scope};
    let Some(evidence) = evidence else { return };
    let (kind, mode) = match evidence.map {
        ResolvedMap::Scope(Scope::Override) => ("override", None),
        ResolvedMap::Scope(Scope::Global) => ("global", None),
        ResolvedMap::Scope(Scope::Major(name)) => ("major", Some(name)),
        ResolvedMap::Scope(Scope::Minor(mode)) => ("minor", Some(mode.name())),
        ResolvedMap::Scope(Scope::Context(context)) => {
            use super::keymap::Context as MapContext;
            let kind = match context {
                MapContext::Link => "context/link",
                MapContext::Heading => "context/heading",
                MapContext::TableCell => "context/table-cell",
                MapContext::BabelBlock => "context/babel-block",
                MapContext::Drawer => "context/drawer",
                MapContext::Timestamp => "context/timestamp",
                MapContext::Selection => "context/selection",
                MapContext::Custom(number) => {
                    trace::emit(Record::Attribute {
                        context: Context::root(id),
                        key: "ov.keymap.context_id",
                        value: trace::AttributeValue::U64(u64::from(number)),
                    });
                    "context/custom"
                }
            };
            (kind, None)
        }
        ResolvedMap::Fallback(mode) => ("self-insert fallback", Some(mode.name())),
    };
    trace::emit(Record::Keymap {
        id,
        kind,
        mode,
        sequence_len: evidence.sequence_len.min(u32::MAX as usize) as u32,
    });
}

/// Burst followers resolve under the same stable window maps but retain their
/// own event identity rather than borrowing the initiator's thread context.
pub(super) fn input_context(
    input: &super::interaction_input::InputEvent,
    keymap: &super::keymap::Keymap,
) {
    let Some(stamp) = input.stamp.as_ref() else {
        return;
    };
    let id = trace::EventId(stamp.id);
    if let Some(mode) = keymap.active_major_mode() {
        trace::emit(Record::OwnerMode { id, mode });
    }
    if let crossterm::event::Event::Key(key) = input.event {
        let (_, evidence) = keymap.resolve_single_with_evidence(key);
        resolution_for(id, evidence);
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
    fn warm_sequence_and_burst_context_capture_allocate_nothing() {
        use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
        let mut keymap = super::super::keymap::Keymap::document_defaults();
        keymap.set_modes(&crate::mode::RUST_MODE, &[], &[]);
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
