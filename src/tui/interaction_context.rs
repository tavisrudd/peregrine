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
                        key: "pere.keymap.context_id",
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
    trace::resource_record(id, role, path.as_os_str().as_encoded_bytes())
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
mod tests;
