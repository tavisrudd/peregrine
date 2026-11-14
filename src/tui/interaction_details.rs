//! Explicit, collector-owned explanations over bounded retained trace records.
//! Intervals describe observed wall time, never CPU usage or a critical path.
use super::interaction_statistics::{Kind, Outcome};
use crate::event_trace::{
    AttributeValue, Context, EventId, Milestone, Phase, Record, UsageCapture,
};
use crate::org_node::{OrgBlock, OrgNode, OrgText};
use crate::worker::WorkerPermit;
use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

/// Exact event ownership only: record loss remains Unknown in grouped reports.
pub(super) fn command_names(
    trace: &VecDeque<Record>,
    permit: &WorkerPermit,
) -> Result<HashMap<EventId, String>, String> {
    let mut names = HashMap::new();
    let mut owners = HashMap::new();
    let mut handlers = HashMap::new();
    for (index, record) in trace.iter().enumerate() {
        if index % 256 == 0 {
            permit.check()?;
        }
        if let Record::CommandImplementation { context, owner } = record {
            owners.insert(context.event_id, *owner);
        }
        if let Record::InputDisposition {
            id,
            status: crate::event_trace::InputDispositionKind::HandledByLegacyHandler,
            handler: Some(handler),
        } = record
        {
            handlers.insert(*id, *handler);
        }
        if let Record::Command {
            context,
            namespace,
            mode,
            name,
        } = record
        {
            names.insert(context.event_id, command_label(namespace, *mode, name));
        } else if let Record::WorkerCause {
            id,
            command: Some(command),
            ..
        }
        | Record::PreviewCause {
            id,
            command: Some(command),
            ..
        } = record
        {
            names
                .entry(*id)
                .or_insert_with(|| command_label(command.namespace, command.mode, command.name));
        }
    }
    for (id, handler) in handlers {
        names
            .entry(id)
            .or_insert_with(|| format!("Handler: {handler}"));
    }
    for (id, name) in &mut names {
        if let Some(owner) = owners
            .get(id)
            .filter(|_| name.starts_with("core/menu-") || name.starts_with("Handler: "))
        {
            *name = format!(
                "{name} · {}",
                owner.render(crate::command_name::NameDisplay::Qualified)
            );
        }
    }
    Ok(names)
}

#[derive(Default)]
struct DispatchEvidence {
    trigger: Option<crate::event_trace::CommandIdentity>,
    implementation: Option<crate::command_name::Name>,
    key: Option<crossterm::event::KeyEvent>,
    mouse: Option<crossterm::event::MouseEvent>,
    pointer: Option<Record>,
    disposition: Option<(
        crate::event_trace::InputDispositionKind,
        Option<&'static str>,
    )>,
    sequence: [Option<crossterm::event::KeyEvent>; 8],
    sequence_total: Option<u32>,
    mode: Option<crate::command_name::Name>,
    map: Option<(&'static str, Option<crate::command_name::Name>, u32)>,
}

impl DispatchEvidence {
    fn observe(&mut self, record: &Record) {
        match *record {
            Record::CommandTrigger { identity, .. } => {
                self.trigger.get_or_insert(identity);
            }
            Record::CommandImplementation { owner, .. } => self.implementation = Some(owner),
            Record::InputKey { key, .. } => self.key = Some(key),
            Record::InputMouse { mouse, .. } => self.mouse = Some(mouse),
            record @ Record::PointerTarget { .. } => self.pointer = Some(record),
            Record::InputDisposition {
                status, handler, ..
            } => self.disposition = Some((status, handler)),
            Record::OwnerMode { mode, .. } => self.mode = Some(mode),
            Record::Keymap {
                kind,
                mode,
                sequence_len,
                ..
            } => {
                self.map = Some((kind, mode, sequence_len));
                self.sequence = [None; 8];
                self.sequence_total = None;
            }
            Record::KeySequence {
                offset,
                len,
                total,
                keys,
                ..
            } => {
                if offset == 0 || self.sequence_total != Some(total) {
                    self.sequence = [None; 8];
                }
                self.sequence_total = Some(total);
                for (index, key) in keys
                    .iter()
                    .take(usize::from(len).min(keys.len()))
                    .enumerate()
                {
                    let index = usize::from(offset) + index;
                    if index < self.sequence.len() && index < total as usize {
                        self.sequence[index] = Some(*key);
                    }
                }
            }
            _ => {}
        }
    }

    fn target_region(&self) -> &'static str {
        if let Some(Record::PointerTarget { region, .. }) = self.pointer {
            pointer_region(region)
        } else {
            "target unavailable"
        }
    }

    fn missing_command(&self) -> Option<String> {
        use crate::event_trace::InputDispositionKind as D;
        self.disposition.map(|(status, handler)| {
            let handler = handler.map(|handler| format!(" ({handler})")).unwrap_or_default();
            let reason = match status {
                D::ResolvedCommand => "Command unavailable: named command resolved, execution metadata not recorded or no longer retained",
                D::Prefix => "No named command: incomplete key prefix",
                D::UndefinedSequence => "No named command: undefined key sequence",
                D::Unbound => "No named command: unbound input",
                D::HandledByLegacyHandler => "Handled by legacy handler without a retained named command",
                D::Deferred => "Command unavailable: input deferred, completed dispatch evidence unavailable",
                D::Ignored => "No named command: input ignored",
            };
            pere_text::sanitize_label(&format!("{reason}{handler}.")).into_owned()
        })
    }

    fn complete_sequence(&self) -> Option<String> {
        let total = usize::try_from(self.sequence_total?).ok()?;
        if total == 0
            || total > self.sequence.len()
            || self.sequence[..total].iter().any(Option::is_none)
        {
            return None;
        }
        Some(
            self.sequence[..total]
                .iter()
                .flatten()
                .map(|key| super::keymap::key_label(*key))
                .collect::<Vec<_>>()
                .join(" "),
        )
    }

    fn sequence_description(&self) -> String {
        if let Some(sequence) = self.complete_sequence() {
            return format!("Binding sequence: {sequence}.");
        }
        self.sequence_total.map_or_else(
            || "Binding sequence: unavailable (not recorded or no longer retained).".into(),
            |total| {
                let retained = self.sequence.iter().flatten().count();
                format!("Binding sequence: partial/truncated ({retained} of {total} keys retained); full description unavailable.")
            },
        )
    }

    fn mode_label(&self) -> String {
        self.mode.map_or_else(
            || "mode unavailable".into(),
            |mode| mode.render(crate::command_name::NameDisplay::Qualified),
        )
    }

    fn map_label(&self) -> String {
        self.map.map_or_else(
            || "keymap unavailable".into(),
            |(kind, mode, length)| {
                let mode = mode
                    .map(|mode| {
                        format!(
                            " {}",
                            mode.render(crate::command_name::NameDisplay::Qualified)
                        )
                    })
                    .unwrap_or_default();
                format!(
                    "{kind}{mode} map ({length} {})",
                    if length == 1 { "key" } else { "keys" }
                )
            },
        )
    }

    fn summary(
        &self,
        sample: RecentEvent,
        command: Option<&str>,
    ) -> Vec<crate::org_node::StyledLine> {
        use super::faces;
        let mut rows = Vec::new();
        let gesture = if sample.kind == Kind::Key {
            self.complete_sequence().unwrap_or_else(|| {
                self.key
                    .map_or_else(|| "key unavailable".into(), super::keymap::key_label)
            })
        } else if matches!(sample.kind, Kind::Mouse | Kind::Wheel) {
            self.mouse.map_or_else(
                || "mouse gesture unavailable".into(),
                super::keymap::mouse_label,
            )
        } else {
            sample.kind.name().to_owned()
        };
        rows.extend(summary_row([
            (format!("#{} · ", sample.ordinal), faces::STATS_SUMMARY),
            (gesture, faces::STATS_TABLE_HEADER),
        ]));
        if matches!(sample.kind, Kind::Mouse | Kind::Wheel) {
            let window = match self.pointer {
                Some(Record::PointerTarget {
                    window: Some((id, generation)),
                    ..
                }) => format!(" · window {id}:{generation}"),
                _ => String::new(),
            };
            rows.extend(summary_row([(
                format!("{}{window}", self.target_region()),
                faces::STATS_SUMMARY,
            )]));
            if let Some(mode) = self.mode {
                rows.extend(summary_row([(
                    mode.render(crate::command_name::NameDisplay::Qualified),
                    faces::OUTLINE_KEYWORD,
                )]));
            }
        } else if sample.kind == Kind::Key {
            rows.extend(summary_row([(self.mode_label(), faces::OUTLINE_KEYWORD)]));
            let map = self.map.map_or_else(
                || "Map unavailable".to_owned(),
                |(kind, mode, _)| {
                    mode.map_or_else(
                        || format!("Map: {kind}"),
                        |mode| {
                            format!(
                                "Map: {kind} {}",
                                mode.render(crate::command_name::NameDisplay::Qualified)
                            )
                        },
                    )
                },
            );
            rows.extend(summary_row([(map, faces::STATS_SUMMARY)]));
        } else if let Some(mode) = self.mode {
            rows.extend(summary_row([(
                mode.render(crate::command_name::NameDisplay::Qualified),
                faces::OUTLINE_KEYWORD,
            )]));
        }
        if let Some(command) = command {
            rows.extend(summary_row([
                (
                    if sample.kind == Kind::Worker {
                        "UI command: "
                    } else {
                        "Command: "
                    }
                    .to_owned(),
                    faces::STATS_SUMMARY,
                ),
                (format!("{command}."), faces::MODELINE_FILENAME),
            ]));
        }
        if let Some(identity) = self.trigger {
            let trigger = command_label(identity.namespace, identity.mode, identity.name);
            if command != Some(trigger.as_str()) {
                rows.extend(summary_row([(
                    format!("Triggered by: {trigger}"),
                    faces::STATS_SUMMARY,
                )]));
            }
        }
        if let Some(owner) = self.implementation {
            rows.extend(summary_row([(
                format!(
                    "Implementation: {}",
                    owner.render(crate::command_name::NameDisplay::Qualified)
                ),
                faces::STATS_SUMMARY,
            )]));
        }
        rows
    }

    fn contributor(&self) -> ContributorContext {
        ContributorContext {
            key: pere_text::sanitize_label(&self.complete_sequence().unwrap_or_else(|| {
                self.key
                    .map_or_else(|| "key unavailable".into(), super::keymap::key_label)
            }))
            .into_owned(),
            mode: pere_text::sanitize_label(&self.mode_label()).into_owned(),
            mode_present: self.mode.is_some(),
            mouse: self.mouse.map(super::keymap::mouse_label),
            target: self.target_region(),
        }
    }
}

/// Cold literal rows retain all text and faces at the minimum tested phone width.
/// This is report preparation, never a per-frame paint or parser branch.
fn summary_row(
    parts: impl IntoIterator<Item = (String, super::faces::FaceId)>,
) -> Vec<crate::org_node::StyledLine> {
    use crate::{mode::SourceFace, org_node::StyledLine};
    let empty = || StyledLine {
        text: String::new(),
        faces: Vec::new(),
        actions: Vec::new(),
    };
    let mut rows = Vec::new();
    let mut row = empty();
    let mut width = 0;
    for (text, face) in parts {
        for ch in pere_text::sanitize_label(&text).chars() {
            let cells = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
            if width + cells > 48 && !row.text.is_empty() {
                rows.push(row);
                row = empty();
                width = 0;
            }
            let start = row.text.len();
            row.text.push(ch);
            let end = row.text.len();
            if let Some(previous) = row
                .faces
                .last_mut()
                .filter(|previous| previous.face == face && previous.end == start)
            {
                previous.end = end;
            } else {
                row.faces.push(SourceFace {
                    start,
                    end,
                    face,
                    background: None,
                });
            }
            width += cells;
        }
    }
    if !row.text.is_empty() {
        rows.push(row);
    }
    rows
}

pub(super) struct ContributorContext {
    pub(super) key: String,
    pub(super) mode: String,
    pub(super) mode_present: bool,
    pub(super) mouse: Option<String>,
    pub(super) target: &'static str,
}

/// One cold bounded scan, independent of the number of contributors. Replays
/// replace only the same event's evidence; absent facts never borrow a neighbor.
pub(super) fn contributor_contexts(
    trace: &VecDeque<Record>,
    permit: &WorkerPermit,
) -> Result<HashMap<EventId, ContributorContext>, String> {
    let mut evidence = HashMap::<EventId, DispatchEvidence>::new();
    for (position, record) in trace.iter().enumerate() {
        if position % 256 == 0 {
            permit.check()?;
        }
        let id = match *record {
            Record::InputKey { id, .. }
            | Record::StartupRequest { id, .. }
            | Record::OwnerMode { id, .. }
            | Record::Keymap { id, .. }
            | Record::KeySequence { id, .. }
            | Record::InputDisposition { id, .. }
            | Record::InputMouse { id, .. }
            | Record::PointerTarget { id, .. } => id,
            _ => continue,
        };
        evidence.entry(id).or_default().observe(record);
    }
    evidence
        .into_iter()
        .map(|(id, evidence)| {
            permit.check()?;
            Ok((id, evidence.contributor()))
        })
        .collect()
}

fn pointer_region(region: crate::event_trace::PointerRegion) -> &'static str {
    use crate::event_trace::PointerRegion as R;
    match region {
        R::Frame => "frame",
        R::Contents => "contents",
        R::Header => "header",
        R::Modeline => "modeline",
        R::Companion => "companion",
        R::Preview => "preview",
        R::VerticalDivider => "vertical divider",
        R::HorizontalDivider => "horizontal divider",
        R::CompanionDivider => "companion divider",
        R::Link => "link",
        R::Anchor => "anchor",
        R::PreparedAction => "prepared action",
        R::DirectoryRow => "directory row",
        R::Popup => "popup",
    }
}

fn dispatch_context(
    records: &[&Record],
    kind: Kind,
    permit: &WorkerPermit,
) -> Result<Option<OrgNode>, String> {
    let mut evidence = DispatchEvidence::default();
    for (position, record) in records.iter().enumerate() {
        if position % 256 == 0 {
            permit.check()?;
        }
        evidence.observe(record);
    }
    let mut section = OrgNode::new(None, "Input and dispatch");
    if kind == Kind::Key {
        let key = evidence.key.map_or_else(
        || "Decoded key: unavailable (not recorded or no longer retained).".into(),
        |key| format!("Decoded key: {}; code {:?}; modifiers {:?} (0x{:x}); kind {:?}; state {:?} (0x{:x}).",
            super::keymap::key_label(key), key.code, key.modifiers, key.modifiers.bits(), key.kind, key.state, key.state.bits()),
    );
        for line in [
            key,
            evidence.sequence_description(),
            format!("Major mode: {}.", evidence.mode_label()),
            format!("Resolved keymap: {}.", evidence.map_label()),
        ] {
            section.body.push(OrgBlock::Paragraph(vec![
                pere_text::sanitize_label(&line).into_owned().into(),
            ]));
        }
    } else if let Some(mode) = evidence.mode {
        section.body.push(OrgBlock::Paragraph(vec![
            format!(
                "Major mode: {}.",
                mode.render(crate::command_name::NameDisplay::Qualified)
            )
            .into(),
        ]));
    }
    if matches!(kind, Kind::Mouse | Kind::Wheel) {
        if let Some(mouse) = evidence.mouse {
            section.body.push(OrgBlock::Paragraph(vec![format!("Decoded mouse: {}; gesture {:?}; modifiers {:?} (0x{:x}); screen column {}, row {} (one-based).", super::keymap::mouse_label(mouse), mouse.kind, mouse.modifiers, mouse.modifiers.bits(), u32::from(mouse.column) + 1, u32::from(mouse.row) + 1).into()]));
        }
        if evidence.mouse.is_none() && matches!(kind, Kind::Mouse | Kind::Wheel) {
            section.body.push(OrgBlock::Paragraph(vec![
                "Decoded mouse: unavailable (not recorded or no longer retained).".into(),
            ]));
        }
        if evidence.mouse.is_some()
            || evidence.pointer.is_some()
            || matches!(kind, Kind::Mouse | Kind::Wheel)
        {
            let target = if let Some(Record::PointerTarget {
                frame,
                window,
                serial,
                region,
                point_byte,
                action,
                ..
            }) = evidence.pointer
            {
                let window = window.map_or_else(
                    || "unavailable".into(),
                    |(id, generation)| format!("{id}, generation {generation}"),
                );
                let point =
                    point_byte.map_or_else(|| "unavailable".into(), |byte| byte.to_string());
                let action =
                    action.map_or_else(|| "unavailable".into(), |action| action.to_string());
                format!(
                    "Accepted pointer target: {}; frame {frame}; window {window}; serial {serial}; proven source byte {point}; action {action}.",
                    pointer_region(region)
                )
            } else {
                "Accepted pointer target: unavailable (not recorded or no longer retained); screen coordinates do not prove a target.".into()
            };
            section.body.push(OrgBlock::Paragraph(vec![target.into()]));
        }
    }
    if kind == Kind::Key || evidence.disposition.is_some() {
        let disposition = evidence.disposition.map_or_else(
            || "Input disposition: unavailable (not recorded or no longer retained).".into(),
            |(status, handler)| {
                let handler = handler
                    .map(|handler| format!("; handler {handler}"))
                    .unwrap_or_default();
                use crate::event_trace::InputDispositionKind as D;
                let status = match status {
                    D::ResolvedCommand => "resolved named command",
                    D::Prefix => "prefix",
                    D::UndefinedSequence => "undefined sequence",
                    D::Unbound => "unbound",
                    D::HandledByLegacyHandler => "handled by legacy handler",
                    D::Deferred => "deferred",
                    D::Ignored => "ignored",
                };
                pere_text::sanitize_label(&format!("Input disposition: {status}{handler}."))
                    .into_owned()
            },
        );
        section
            .body
            .push(OrgBlock::Paragraph(vec![disposition.into()]));
    }
    Ok((!section.body.is_empty()).then_some(section))
}

fn publication_labels(
    stage: crate::event_trace::PublicationStage,
    reason: crate::event_trace::PublicationReason,
) -> (&'static str, &'static str) {
    use crate::event_trace::{PublicationReason, PublicationStage};
    let stage = match stage {
        PublicationStage::InitialContent => "Initial content",
        PublicationStage::UpdatedContent => "Updated content",
        PublicationStage::Preview => "Selected preview",
    };
    let reason = match reason {
        PublicationReason::Open => "open",
        PublicationReason::Query => "query",
        PublicationReason::Projection => "projection",
        PublicationReason::Discovery => "discovery",
        PublicationReason::Refresh => "refresh",
        PublicationReason::Selection => "selection",
    };
    (stage, reason)
}

fn shared_frame_results(
    id: EventId,
    records: &[&Record],
    index: &TraceIndex<'_>,
    permit: &WorkerPermit,
) -> Result<Option<OrgNode>, String> {
    let mut section = OrgNode::new(None, "Shared frame results");
    let mut frames = HashSet::new();
    let mut visited = 0usize;
    for (position, record) in records.iter().enumerate() {
        if position % 256 == 0 {
            permit.check()?;
        }
        let Record::Presentation { frame, serial, .. } = **record else {
            continue;
        };
        if !frames.insert((frame, serial)) {
            continue;
        }
        for publication in index
            .publications
            .get(&(frame, serial))
            .into_iter()
            .flatten()
        {
            if visited.is_multiple_of(256) {
                permit.check()?;
            }
            visited += 1;
            if let Record::ResultPublication {
                context,
                stage,
                reason,
                generation,
                ..
            } = **publication
            {
                if context.event_id == id {
                    continue;
                }
                let (stage, reason) = publication_labels(stage, reason);
                section.body.push(OrgBlock::Paragraph(vec![format!("{stage}; reason {reason}; causal owner event {}; generation {generation}; frame {frame}; serial {serial}. Co-presented, not proof of causality for this event.", context.event_id.0).into()]));
            }
        }
    }
    Ok((!section.body.is_empty()).then_some(section))
}

fn directory_presentation(
    records: &[&Record],
    permit: &WorkerPermit,
) -> Result<Option<OrgNode>, String> {
    let mut section = OrgNode::new(None, "Directory presentation");
    let mut observed_start = None;
    let mut terminal_start = None;
    let mut completed = None;
    for (position, record) in records.iter().enumerate() {
        if position % 256 == 0 {
            permit.check()?;
        }
        match **record {
            Record::EventStarted { at, .. } => {
                observed_start =
                    Some(observed_start.map_or(at, |previous: Instant| previous.min(at)))
            }
            Record::EventEnded { started, ended, .. } => {
                terminal_start = Some(started);
                completed = Some(ended);
            }
            _ => {}
        }
    }
    let started = observed_start.or(terminal_start);
    for (position, record) in records.iter().enumerate() {
        if position % 256 == 0 {
            permit.check()?;
        }
        if let Record::ResultPublication {
            stage,
            reason,
            generation,
            frame,
            serial,
            at,
            ..
        } = **record
        {
            let (stage, reason) = publication_labels(stage, reason);
            let timestamp = started
                .and_then(|start| at.checked_duration_since(start))
                .map_or_else(
                    || "timestamp unavailable (event start not retained or inconsistent)".into(),
                    |offset| format!("+{} from event start", elapsed(offset)),
                );
            let after = if completed.is_some_and(|end| at > end) {
                "; after command completion"
            } else {
                ""
            };
            section.body.push(OrgBlock::Paragraph(vec![format!("{stage}: {timestamp}{after}; reason {reason}; generation {generation}; frame {frame}; serial {serial}.").into()]));
        }
    }
    Ok((!section.body.is_empty()).then_some(section))
}

/// Each CPU's maximum frequency in kHz from Linux cpufreq, read once by the
/// first cold report that needs it; empty where cpufreq is absent.
fn cpu_max_frequencies() -> &'static [Option<u32>] {
    static TABLE: std::sync::OnceLock<Vec<Option<u32>>> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        let mut table = Vec::new();
        for cpu in 0..4096 {
            let directory = format!("/sys/devices/system/cpu/cpu{cpu}");
            if !std::path::Path::new(&directory).exists() {
                break;
            }
            table.push(
                std::fs::read_to_string(format!("{directory}/cpufreq/cpuinfo_max_freq"))
                    .ok()
                    .and_then(|text| text.trim().parse().ok()),
            );
        }
        table
    })
}

/// The maximum frequency of `cpu` in kHz, when cpufreq reports it.
pub(super) fn cpu_max_khz(cpu: u32) -> Option<u32> {
    cpu_frequency(cpu_max_frequencies(), cpu)
}

fn cpu_frequency(table: &[Option<u32>], cpu: u32) -> Option<u32> {
    table.get(usize::try_from(cpu).ok()?).copied().flatten()
}

/// Display the reported frequency without inferring a CPU class.
fn cpu_label(table: &[Option<u32>], cpu: u32) -> String {
    if cpu == u32::MAX {
        return "unknown".to_owned();
    }
    match cpu_frequency(table, cpu) {
        Some(khz) => format!("{cpu} (max {:.2} GHz)", f64::from(khz) / 1e6),
        None => cpu.to_string(),
    }
}

/// A retained resource as the user sees it: a buffer whose major mode names it
/// (such as `*interaction-stats*`) shows that name, as its modeline does;
/// any other resource shows its path.
/// `catalog` is the requesting session's mode catalog.
pub(super) fn resource_label(
    catalog: &crate::mode::Catalog,
    original_len: u64,
    bytes: &[u8; 64],
    truncated: bool,
) -> String {
    let bytes = &bytes[..original_len.min(64) as usize];
    let display = match std::str::from_utf8(bytes) {
        Ok(text) if !truncated => {
            let path = std::path::Path::new(text);
            let name = catalog.mode_for(path).buffer_name(path);
            pere_text::sanitize_label(name.as_deref().unwrap_or(text)).into_owned()
        }
        Ok(text) => pere_text::sanitize_label(text).into_owned(),
        Err(_) => bytes
            .iter()
            .flat_map(|byte| std::ascii::escape_default(*byte))
            .map(char::from)
            .collect(),
    };
    if truncated {
        format!(
            "…{display} [suffix: {} of {original_len} bytes]",
            bytes.len()
        )
    } else {
        display
    }
}

fn resource_context(
    records: &[&Record],
    catalog: &crate::mode::Catalog,
    permit: &WorkerPermit,
) -> Result<OrgNode, String> {
    let mut section = OrgNode::new(None, "Resource evidence");
    let mut retained = 0;
    for (position, record) in records.iter().enumerate() {
        if position % 256 == 0 {
            permit.check()?;
        }
        if let Record::Resource {
            role,
            original_len,
            bytes,
            truncated,
            ..
        } = **record
        {
            retained += 1;
            if retained <= 8 {
                let role = match role {
                    crate::event_trace::ResourceRole::OwnerAtDispatch => "Owner at dispatch",
                    crate::event_trace::ResourceRole::RequestedDestination => {
                        "Requested destination"
                    }
                    crate::event_trace::ResourceRole::Destination => "Adopted destination",
                    crate::event_trace::ResourceRole::PointerTarget => "Pointer target",
                };
                section.body.push(OrgBlock::Paragraph(vec![
                    format!(
                        "{role}: {}",
                        resource_label(catalog, original_len, &bytes, truncated)
                    )
                    .into(),
                ]));
            }
        }
    }
    if retained == 0 {
        section.body.push(OrgBlock::Paragraph(vec![
            "Resource context unavailable (not recorded or no longer retained).".into(),
        ]));
    } else {
        if retained > 8 {
            section.body.push(OrgBlock::Paragraph(vec![
                format!("{} additional resource snapshots retained.", retained - 8).into(),
            ]));
        }
    }
    Ok(section)
}

const MAX_EVENTS: usize = 8;
const MAX_LINKS: usize = 8;
const MAX_TASKS: usize = 4;
const MAX_STAGES: usize = 16;
const PHASES: [(Phase, &str); 9] = [
    (Phase::EscapeWait, "Esc wait"),
    (Phase::Queue, "Queue"),
    (Phase::Dispatch, "Dispatch"),
    (Phase::Task, "Task / wait"),
    (Phase::RenderReady, "Render ready"),
    (Phase::FpsWait, "Frame pacing"),
    (Phase::Composite, "Composite"),
    (Phase::Encode, "Encode"),
    (Phase::Write, "Write / flush"),
];

#[derive(Clone, Copy, Debug)]
pub(super) struct RecentEvent {
    pub(super) event_id: Option<EventId>,
    pub(super) ordinal: u64,
    pub(super) kind: Kind,
    pub(super) outcome: Outcome,
    pub(super) elapsed_us: u64,
    /// Latest collector memory sample in KiB; zero when unavailable.
    pub(super) memory_kib: u32,
    pub(super) memory_age_ms: u32,
    pub(super) presentation: Option<super::interaction_statistics::Presentation>,
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Retention {
    pub(super) transport_dropped: u64,
    pub(super) records_evicted: u64,
    pub(super) unmatched_starts_evicted: u64,
    pub(super) unmatched_ends_evicted: u64,
}

struct TraceIndex<'a> {
    events: HashMap<EventId, Vec<&'a Record>>,
    links: HashMap<EventId, Vec<&'a Record>>,
    bounds: HashMap<EventId, Interval>,
    starts: HashSet<EventId>,
    interactions: HashSet<EventId>,
    excluded: HashSet<EventId>,
    first_ui: HashMap<EventId, (Instant, Phase)>,
    publications: HashMap<(u64, u64), Vec<&'a Record>>,
    /// The requesting session's catalog, which names resources.
    catalog: &'a crate::mode::Catalog,
}

impl<'a> TraceIndex<'a> {
    fn new(
        trace: &'a VecDeque<Record>,
        catalog: &'a crate::mode::Catalog,
        permit: &WorkerPermit,
    ) -> Result<Self, String> {
        let mut index = Self {
            catalog,
            events: HashMap::new(),
            links: HashMap::new(),
            bounds: HashMap::new(),
            starts: HashSet::new(),
            interactions: HashSet::new(),
            excluded: HashSet::new(),
            first_ui: HashMap::new(),
            publications: HashMap::new(),
        };
        for (position, record) in trace.iter().enumerate() {
            if position % 256 == 0 {
                permit.check()?;
            }
            if let Record::ResultPublication { frame, serial, .. } = *record {
                index
                    .publications
                    .entry((frame, serial))
                    .or_default()
                    .push(record);
            }
            if let Record::Command {
                context,
                namespace,
                mode,
                name,
            } = *record
            {
                if super::interaction_context::is_statistics_name(namespace, mode, name) {
                    index.excluded.insert(context.event_id);
                }
            }
            let id = match *record {
                Record::EventStarted { id, .. }
                | Record::EventEnded { id, .. }
                | Record::Span { id, .. }
                | Record::Milestone { id, .. }
                | Record::Presentation { id, .. }
                | Record::Resource { id, .. }
                | Record::WorkBits { id, .. }
                | Record::InputDelivery { id, .. }
                | Record::InputWaitState { id, .. }
                | Record::InputWait { id, .. }
                | Record::InputKey { id, .. }
                | Record::StartupRequest { id, .. }
                | Record::OwnerMode { id, .. }
                | Record::Keymap { id, .. }
                | Record::KeySequence { id, .. }
                | Record::InputDisposition { id, .. }
                | Record::InputMouse { id, .. }
                | Record::PointerTarget { id, .. }
                | Record::ThreadUsage { id, .. }
                | Record::WorkerCause { id, .. }
                | Record::PreviewCause { id, .. }
                | Record::PreviewOwner { id, .. } => id,
                Record::Attribute { context, .. }
                | Record::CommandTrigger { context, .. }
                | Record::CommandImplementation { context, .. }
                | Record::Command { context, .. }
                | Record::ResultPublication { context, .. } => context.event_id,
                Record::Link { context, target } => {
                    index
                        .links
                        .entry(context.event_id)
                        .or_default()
                        .push(record);
                    if context.event_id != target.event_id {
                        index.links.entry(target.event_id).or_default().push(record);
                    }
                    context.event_id
                }
            };
            if let Record::EventEnded { started, ended, .. } = *record {
                if started <= ended {
                    index.bounds.insert(id, (started, ended));
                }
            }
            if let Record::EventStarted { origin, .. } = *record {
                index.starts.insert(id);
                // Only explicit timer lifecycles can be autonomous animations.
                if origin != crate::event_trace::Origin::Timer {
                    index.interactions.insert(id);
                }
            }
            if let Record::EventEnded { class, .. } = *record {
                if class == crate::event_trace::EventClass::Interaction {
                    index.interactions.insert(id);
                } else {
                    index.excluded.insert(id);
                }
            }
            index.events.entry(id).or_default().push(record);
        }
        index.interactions.retain(|id| !index.excluded.contains(id));
        for (position, record) in trace.iter().enumerate() {
            if position % 256 == 0 {
                permit.check()?;
            }
            if let Record::Span {
                id,
                phase,
                parent,
                start,
                end,
                ..
            } = *record
            {
                if matches!(phase, Phase::WorkerTask | Phase::Stage)
                    || parent != Some(Context::root(id).span_id)
                    || start > end
                {
                    continue;
                }
                let Some(bounds) = index.bounds.get(&id).copied() else {
                    continue;
                };
                let Some((start, _)) = clipped((start, end), bounds) else {
                    continue;
                };
                index
                    .first_ui
                    .entry(id)
                    .and_modify(|first| {
                        if start < first.0 {
                            *first = (start, phase);
                        }
                    })
                    .or_insert((start, phase));
            }
        }
        Ok(index)
    }

    fn records(&self, id: EventId) -> &[&'a Record] {
        self.events.get(&id).map_or(&[], Vec::as_slice)
    }
}

type Interval = (Instant, Instant);

fn clipped(interval: Interval, bounds: Interval) -> Option<Interval> {
    let start = interval.0.max(bounds.0);
    let end = interval.1.min(bounds.1);
    (start <= end).then_some((start, end))
}

fn union(intervals: &mut [Interval]) -> Duration {
    intervals.sort_unstable();
    let Some(&(mut start, mut end)) = intervals.first() else {
        return Duration::ZERO;
    };
    let mut total = Duration::ZERO;
    for &(next_start, next_end) in &intervals[1..] {
        if next_start <= end {
            end = end.max(next_end);
        } else {
            total = total.saturating_add(end.saturating_duration_since(start));
            start = next_start;
            end = next_end;
        }
    }
    total.saturating_add(end.saturating_duration_since(start))
}

fn elapsed(duration: Duration) -> String {
    super::interaction_statistics::format_us(duration.as_micros().min(u64::MAX as u128) as u64)
}

fn table_row(label: &str, value: impl Into<OrgText>) -> Vec<OrgText> {
    vec![label.into(), value.into()]
}

pub(super) fn command_label(namespace: &[&str], mode: Option<&str>, name: &str) -> String {
    let local = mode
        .filter(|stem| !stem.is_empty())
        .map_or_else(|| name.to_owned(), |stem| format!("{stem}-{name}"));
    format!("{}/{local}", namespace.join("/"))
}

fn command(records: &[&Record], permit: &WorkerPermit) -> Result<Option<String>, String> {
    let mut latest = None;
    let mut initiating = None;
    for (position, record) in records.iter().enumerate() {
        if position % 256 == 0 {
            permit.check()?;
        }
        if let Record::Command {
            namespace,
            mode,
            name,
            ..
        } = **record
        {
            latest = Some((namespace, mode, name));
        } else if let Record::WorkerCause {
            command: Some(command),
            ..
        }
        | Record::PreviewCause {
            command: Some(command),
            ..
        } = **record
        {
            initiating = Some((command.namespace, command.mode, command.name));
        }
    }
    let Some((namespace, mode, name)) = latest.or(initiating) else {
        return Ok(None);
    };
    Ok(Some(command_label(namespace, mode, name)))
}

/// A span's time within its event, and any follow-up after the event
/// completed: work such as progressive discovery can outlive the result that
/// started it, and that remainder never counts toward the event's latency.
fn retained_duration(
    within: Option<Duration>,
    (start, end): Interval,
    bounds: Option<Interval>,
) -> String {
    let Some((started, completed)) = bounds else {
        return within.map_or_else(|| "interval unknown".to_owned(), elapsed);
    };
    let offset = |at: Instant| elapsed(at.saturating_duration_since(started));
    match within {
        _ if start >= completed && end > completed => format!(
            "follow-up after completion, {} from +{}",
            elapsed(end.saturating_duration_since(start)),
            offset(start)
        ),
        None => "no overlap with event lifetime".to_owned(),
        Some(within) if end > completed => format!(
            "{} before completion, follow-up until +{} ({} in all)",
            elapsed(within),
            offset(end),
            elapsed(end.saturating_duration_since(start))
        ),
        Some(within) => elapsed(within),
    }
}

/// The event's named stage spans in start order, so a startup shows where
/// its time went step by step. Stages overlap the tasks that contain them.
fn stages(
    records: &[&Record],
    bounds: Option<Interval>,
    permit: &WorkerPermit,
) -> Result<Vec<String>, String> {
    let mut labels = HashMap::new();
    let mut spans = Vec::new();
    for (position, record) in records.iter().enumerate() {
        if position % 256 == 0 {
            permit.check()?;
        }
        match **record {
            Record::Attribute {
                context,
                key: "pere.stage.name",
                value: AttributeValue::Text(label),
            } => {
                labels.insert(context.span_id, label);
            }
            Record::Span {
                span,
                phase: Phase::Stage,
                start,
                end,
                ..
            } if start <= end => spans.push((start, end, span)),
            _ => {}
        }
    }
    spans.sort_unstable_by_key(|(start, _, span)| (*start, span.0));
    let omitted = spans.len().saturating_sub(MAX_STAGES);
    let mut lines: Vec<String> = spans
        .into_iter()
        .take(MAX_STAGES)
        .map(|(start, end, span)| {
            let label = labels
                .get(&span)
                .copied()
                .unwrap_or("stage name not retained");
            let within = bounds
                .and_then(|bounds| clipped((start, end), bounds))
                .map(|(start, end)| end.saturating_duration_since(start));
            // A follow-up stage already names its offset.
            let at = bounds
                .filter(|(started, completed)| start >= *started && start < *completed)
                .map_or_else(String::new, |(started, _)| {
                    format!(" at +{}", elapsed(start.saturating_duration_since(started)))
                });
            let duration = retained_duration(within, (start, end), bounds);
            format!("Stage: {label}; {duration}{at}.")
        })
        .collect();
    if omitted != 0 {
        lines.push(format!("{omitted} additional stage spans omitted."));
    }
    Ok(lines)
}

/// A worker task's retained name and, when it ran guest code, the
/// extension and the capability or command it called
/// ([`crate::worker::ExtensionTask`]).
#[derive(Clone, Copy, Default)]
struct TaskName {
    name: Option<&'static str>,
    namespace: Option<&'static str>,
    call: Option<&'static str>,
}

impl TaskName {
    const KEYS: [&'static str; 3] = [
        "pere.task.name",
        crate::worker::TASK_NAMESPACE,
        crate::worker::TASK_CALL,
    ];

    fn observe(&mut self, key: &str, value: &'static str) {
        match key {
            "pere.task.name" => self.name = Some(value),
            crate::worker::TASK_NAMESPACE => self.namespace = Some(value),
            crate::worker::TASK_CALL => self.call = Some(value),
            _ => {}
        }
    }

    /// Whether nothing more can be learnt: an extension task has all three
    /// attributes; an ordinary one only its name.
    fn complete(&self) -> bool {
        self.name.is_some() && self.namespace.is_some() && self.call.is_some()
    }

    /// `name`, or `name · namespace/call` for guest code.
    fn render(self, missing: &str) -> String {
        let name = self.name.unwrap_or(missing);
        match (self.namespace, self.call) {
            (Some(namespace), Some(call)) => format!("{name} · {namespace}/{call}"),
            (Some(namespace), None) => format!("{name} · {namespace}"),
            _ => name.to_owned(),
        }
    }
}

fn tasks(
    records: &[&Record],
    bounds: Option<Interval>,
    relationship: &str,
    include_identity: bool,
    permit: &WorkerPermit,
) -> Result<Vec<String>, String> {
    let mut labels: HashMap<_, TaskName> = HashMap::new();
    for (position, record) in records.iter().enumerate() {
        if position % 256 == 0 {
            permit.check()?;
        }
        if let Record::Attribute {
            context,
            key,
            value: AttributeValue::Text(value),
        } = **record
        {
            if TaskName::KEYS.contains(&key) {
                labels
                    .entry(context.span_id)
                    .or_default()
                    .observe(key, value);
            }
        }
    }
    let mut spans = Vec::new();
    for (position, record) in records.iter().enumerate() {
        if position % 256 == 0 {
            permit.check()?;
        }
        if let Record::Span {
            id,
            span,
            phase: Phase::WorkerTask,
            start,
            end,
            ..
        } = **record
        {
            if start > end {
                continue;
            }
            let interval = bounds.and_then(|bounds| clipped((start, end), bounds));
            let duration = interval.map(|(start, end)| end.saturating_duration_since(start));
            spans.push((duration, (start, end), id, span));
        }
    }
    spans.sort_unstable_by(|left, right| {
        right.0.cmp(&left.0).then_with(|| left.3.0.cmp(&right.3.0))
    });
    let omitted = spans.len().saturating_sub(MAX_TASKS);
    let mut lines: Vec<String> = spans
        .into_iter()
        .take(MAX_TASKS)
        .map(|(duration, interval, id, span)| {
            let label = labels
                .get(&span)
                .copied()
                .unwrap_or_default()
                .render("task name not retained");
            let duration = retained_duration(duration, interval, bounds);
            if include_identity {
                format!(
                    "{relationship} task: {label}; {duration}; event {}, span {}.",
                    id.0, span.0
                )
            } else {
                format!("{relationship} task: {label}; {duration}.")
            }
        })
        .collect();
    if omitted != 0 {
        lines.push(format!(
            "{omitted} additional {relationship} task spans omitted."
        ));
    }
    Ok(lines)
}

pub(super) fn startup_label(target: crate::event_trace::StartupTarget) -> String {
    let mut label = match (target.line(), target.column()) {
        (Some(line), Some(column)) => format!("Location: {line}:{column}"),
        (Some(line), None) => format!("Line: {line}"),
        _ if target.original_len > 0 => {
            let query = target.query();
            format!(
                "{}: {}{}",
                target.kind.name(),
                query,
                if target.original_len > query.len() as u32 {
                    "…"
                } else {
                    ""
                }
            )
        }
        _ => "Open file".to_owned(),
    };
    if target.zoom {
        label.push_str(" · narrowed");
    }
    label
}

pub(super) fn event_report(
    trace: &VecDeque<Record>,
    sample: RecentEvent,
    catalog: &crate::mode::Catalog,
    permit: &WorkerPermit,
) -> Result<OrgNode, String> {
    let index = TraceIndex::new(trace, catalog, permit)?;
    event_details(sample, &index, permit)
}

fn event_details(
    sample: RecentEvent,
    index: &TraceIndex<'_>,
    permit: &WorkerPermit,
) -> Result<OrgNode, String> {
    let mut node = OrgNode::new(
        None,
        format!(
            "Record {} · {}",
            sample.ordinal,
            elapsed(Duration::from_micros(sample.elapsed_us))
        ),
    );
    let memory = (sample.memory_kib != 0).then(|| {
        OrgBlock::Paragraph(vec![
            format!(
                "{} {}; sample age {} ms when the collector processed this record.",
                super::interaction_collector::MEMORY_LABEL,
                super::interaction_statistics::format_kib(sample.memory_kib),
                sample.memory_age_ms
            )
            .into(),
        ])
    });
    let Some(id) = sample.event_id else {
        node.body.extend(memory);
        node.body.push(OrgBlock::Paragraph(vec![
            "Event ID unavailable; phase and task correlation are unknown.".into(),
        ]));
        return Ok(node);
    };
    let records = index.records(id);
    let mut dispatch = DispatchEvidence::default();
    for (position, record) in records.iter().enumerate() {
        if position % 256 == 0 {
            permit.check()?;
        }
        dispatch.observe(record);
    }
    let command_name = command(records, permit)?;
    node.body.push(OrgBlock::StyledLiteral(
        dispatch.summary(sample, command_name.as_deref()),
    ));
    node.body.extend(memory);
    let mut wait = None;
    let mut work = None;
    for record in records {
        match **record {
            record @ (Record::InputWait { .. }
            | Record::InputDelivery { .. }
            | Record::InputWaitState { .. }) => {
                wait.get_or_insert_with(crate::event_trace::InputWait::default)
                    .observe(record);
            }
            Record::WorkBits { kind, mask, .. } => work
                .get_or_insert_with(crate::event_trace::ProcessingBits::default)
                .observe(kind, mask),
            _ => (),
        }
    }
    let wait_before_admission = wait;
    if let Some(target) = records.iter().find_map(|record| match record {
        Record::StartupRequest { target, .. } => Some(*target),
        _ => None,
    }) {
        node.body
            .push(OrgBlock::Paragraph(vec![startup_label(target).into()]));
    }
    if sample.kind == Kind::AsyncPreview {
        let cause = records.iter().find_map(|record| match **record {
            Record::PreviewCause {
                initiating,
                command,
                ..
            } => Some((initiating, command)),
            _ => None,
        });
        let owner = records.iter().find_map(|record| match **record {
            Record::PreviewOwner { frame, window, .. } => Some((frame, window)),
            _ => None,
        });
        node.body.push(OrgBlock::Paragraph(vec![
            format!(
                "Asynchronous preview. Initiating event: {}. Initiating UI command: {}. Host: {}.",
                cause.map_or_else(
                    || "unavailable".to_owned(),
                    |(context, _)| context.event_id.0.to_string()
                ),
                cause.and_then(|(_, command)| command).map_or_else(
                    || "unavailable".to_owned(),
                    |command| command_label(command.namespace, command.mode, command.name)
                ),
                owner.map_or_else(
                    || "unavailable".to_owned(),
                    |(frame, (slot, generation))| format!(
                        "frame {frame}, window {slot}:{generation}"
                    )
                ),
            )
            .into(),
        ]));
    }
    let context = Context::root(id);
    let mut trace_details = OrgNode::new(None, "Trace details");
    trace_details.body.push(OrgBlock::Paragraph(vec![
        format!(
            "Event {}; trace {:032x}; root span {}.",
            id.0, context.trace_id.0, context.span_id.0
        )
        .into(),
    ]));
    trace_details.body.push(OrgBlock::Paragraph(vec![
        format!("{} event; ordinal {}.", sample.kind.name(), sample.ordinal).into(),
    ]));
    let mut attempts = 0u64;
    let mut changed = 0u64;
    let mut rows = 0u64;
    let mut bytes = 0u64;
    for (position, record) in records.iter().enumerate() {
        if position % 256 == 0 {
            permit.check()?;
        }
        if let Record::Presentation {
            changed: visible,
            rows: written_rows,
            bytes: written_bytes,
            ..
        } = **record
        {
            attempts += 1;
            changed += u64::from(visible);
            rows = rows.saturating_add(written_rows);
            bytes = bytes.saturating_add(written_bytes);
        }
    }
    if attempts != 0 {
        trace_details.body.push(OrgBlock::Paragraph(vec![format!("Shared presentation attempts: {attempts}; changed frames: {changed}; rows: {rows}; bytes: {bytes}. Frame work can serve several events." ).into()]));
    }
    for (position, record) in records.iter().enumerate() {
        if position % 256 == 0 {
            permit.check()?;
        }
        if let Record::WorkerCause {
            initiating,
            command,
            ..
        } = **record
        {
            trace_details.body.push(OrgBlock::Paragraph(vec![
                format!(
                    "Worker publication from event {}, span {}. Initiating UI command: {}.",
                    initiating.event_id.0,
                    initiating.span_id.0,
                    command.map_or_else(
                        || "unavailable".to_owned(),
                        |command| command_label(command.namespace, command.mode, command.name)
                    )
                )
                .into(),
            ]));
        }
    }
    let mut causes = Vec::new();
    for (position, record) in records.iter().enumerate() {
        if position % 256 == 0 {
            permit.check()?;
        }
        if let Record::Attribute {
            context,
            key,
            value: AttributeValue::Text(value),
        } = **record
        {
            if context.span_id == Context::root(id).span_id
                && matches!(
                    key,
                    "pere.timer.reason" | "pere.event.reason" | "pere.task.name"
                )
                && !causes.contains(&value)
                && causes.len() < MAX_TASKS
            {
                causes.push(value);
            }
        }
    }
    if !causes.is_empty() {
        node.body.push(OrgBlock::Paragraph(vec![
            format!("Cause: {}.", causes.join(", ")).into(),
        ]));
    }
    if command_name.is_none() {
        node.body.push(OrgBlock::Paragraph(vec![
            command_name
                .map_or_else(
                    || {
                        if sample.kind == Kind::Startup {
                            return "Program entry → usable styled viewport flushed.".to_owned();
                        }
                        if let Some(reason) = dispatch.missing_command() {
                            return reason;
                        }
                        if sample.kind == Kind::Socket && !causes.is_empty() {
                            return "Command: none; controller message named in Cause.".to_owned();
                        }
                        if matches!(
                            sample.kind,
                            Kind::Key | Kind::Mouse | Kind::Wheel | Kind::Paste | Kind::Socket
                        ) {
                            "Command: unknown (not retained or not recorded).".to_owned()
                        } else {
                            "This event is not an interactive command.".to_owned()
                        }
                    },
                    |name| format!("Command: {name}."),
                )
                .into(),
        ]));
    }
    // Put the recorded location beside the action, before phase and timing details.
    // These are exact-event snapshots, never inferred from the current view.
    node.body
        .extend(resource_context(records, index.catalog, permit)?.body);
    let bounds = index.bounds.get(&id).copied();
    let mut phases: Vec<Vec<Interval>> = PHASES.iter().map(|_| Vec::new()).collect();
    if let Some(bounds) = bounds {
        for (position, record) in records.iter().enumerate() {
            if position % 256 == 0 {
                permit.check()?;
            }
            if let Record::Span {
                phase,
                parent,
                start,
                end,
                ..
            } = **record
            {
                if parent != Some(context.span_id) || start > end {
                    continue;
                }
                if let Some(position) = PHASES.iter().position(|(candidate, _)| *candidate == phase)
                {
                    if let Some(interval) = clipped((start, end), bounds) {
                        phases[position].push(interval);
                    }
                }
            }
        }
    }
    let mut all_intervals = Vec::new();
    let mut table = vec![table_row("Phase", "Retained wall time")];
    let admission = bounds.and_then(|(start, _)| {
        index
            .first_ui
            .get(&id)
            .filter(|(_, phase)| {
                matches!(phase, Phase::EscapeWait | Phase::Queue) && index.starts.contains(&id)
            })
            .map(|(first, _)| first.saturating_duration_since(start))
    });
    if let Some(wait) = admission {
        table.push(table_row("Before UI admission", elapsed(wait)));
    }
    if let Some(wait) = wait_before_admission {
        table.extend(super::interaction_wait::rows(&wait, work));
    }
    let mut omitted = (0u64, 0u64);
    let mut raw_retained = false;
    for (position, record) in records.iter().enumerate() {
        if position % 256 == 0 {
            permit.check()?;
        }
        if let Record::Attribute {
            context: owner,
            key,
            value: AttributeValue::U64(value),
        } = **record
        {
            if owner.span_id != context.span_id {
                continue;
            }
            match key {
                super::interaction_event_context::OMITTED_PHASE_SPANS => omitted.0 = value,
                super::interaction_event_context::OMITTED_PHASE_NS => omitted.1 = value,
                // Emitted at event start into the raw ring only, never into the
                // sample's own summary, so it shows whether raw records remain.
                "pere.event.id" => raw_retained = true,
                _ => {}
            }
        }
    }
    // The interaction timer's phases tile the event, so once every span is
    // retained and nothing is unattributed, an absent phase was never entered.
    let complete = omitted.0 == 0
        && bounds.is_some_and(|(start, end)| {
            let mut covered: Vec<Interval> = phases.iter().flatten().copied().collect();
            if let Some(wait) = admission {
                covered.push((start, start + wait));
            }
            !covered.is_empty() && union(&mut covered) >= end.saturating_duration_since(start)
        });
    let mut dominant: Option<(&str, Duration)> = None;
    for ((phase, label), intervals) in PHASES.iter().zip(&mut phases) {
        // Only a lone Esc waits in the decoder; other events omit the row.
        if *phase == Phase::EscapeWait && intervals.is_empty() {
            continue;
        }
        let value = if intervals.is_empty() {
            if sample.kind == Kind::Startup && matches!(phase, Phase::Queue | Phase::Dispatch) {
                "—".to_owned()
            } else if complete {
                "not entered".to_owned()
            } else {
                "unknown".to_owned()
            }
        } else {
            all_intervals.extend_from_slice(intervals);
            let duration = union(intervals);
            if dominant.is_none_or(|(_, previous)| duration > previous) {
                dominant = Some((label, duration));
            }
            elapsed(duration)
        };
        table.push(table_row(label, value));
    }
    if let Some((label, duration)) = dominant {
        node.body.push(OrgBlock::Paragraph(vec![
            format!(
                "Largest retained UI phase: {label} ({}).",
                elapsed(duration)
            )
            .into(),
        ]));
    }
    table.push(table_row(
        "UI phase coverage",
        match bounds {
            Some((start, end)) if all_intervals.is_empty() => format!(
                "No intervals retained / {}; {}",
                elapsed(end.saturating_duration_since(start)),
                if raw_retained {
                    "the event recorded no UI phase spans"
                } else {
                    "its spans expired from the raw trace ring"
                }
            ),
            Some((start, end)) => format!(
                "{} / {}",
                elapsed(union(&mut all_intervals)),
                elapsed(end.saturating_duration_since(start))
            ),
            None => "unknown (event end not retained)".to_owned(),
        },
    ));
    if let Some((start, end)) = bounds {
        if let Some(wait) = admission {
            all_intervals.push((start, start + wait));
        } else if sample.kind != Kind::Startup {
            table.push(table_row(
                "Before UI admission",
                if all_intervals.is_empty() {
                    "unknown (no phase spans retained)"
                } else {
                    "unknown (the event has no Queue phase)"
                },
            ));
        }
        if omitted.0 != 0 {
            table.push(table_row(
                "Phase spans not retained",
                format!(
                    "{} ({})",
                    omitted.0,
                    elapsed(Duration::from_nanos(omitted.1))
                ),
            ));
        }
        let accounted = union(&mut all_intervals);
        table.push(table_row(
            "Unattributed time",
            elapsed(
                end.saturating_duration_since(start)
                    .saturating_sub(accounted),
            ),
        ));
    }
    if let Some(Record::ThreadUsage {
        capture,
        since,
        until,
        cpu_ns,
        involuntary,
        voluntary,
        cpu_start,
        cpu_end,
        ..
    }) = records
        .iter()
        .rev()
        .find(|record| matches!(record, Record::ThreadUsage { .. }))
        .map(|record| **record)
    {
        let wall = until.saturating_duration_since(since);
        let cpu = Duration::from_nanos(cpu_ns);
        table.push(table_row(
            "UI thread usage",
            match capture {
                UsageCapture::NotCaptured => "Not captured (default)",
                UsageCapture::Full => "Full",
                UsageCapture::Unavailable => "Unavailable",
            },
        ));
        if capture == UsageCapture::Full {
            table.push(table_row(
                "UI thread on CPU",
                format!(
                    "{} of {} from admission",
                    elapsed(cpu.min(wall)),
                    elapsed(wall)
                ),
            ));
            table.push(table_row(
                "UI thread off CPU",
                format!(
                    "{}; preempted {involuntary}, blocked {voluntary}",
                    elapsed(wall.saturating_sub(cpu))
                ),
            ));
        } else {
            let status = if capture == UsageCapture::NotCaptured {
                "Not captured"
            } else {
                "Unavailable"
            };
            table.push(table_row("UI thread on CPU", status));
            table.push(table_row("UI thread off CPU", status));
        }
        let frequencies = cpu_max_frequencies();
        table.push(table_row(
            "UI thread core",
            if cpu_start == cpu_end || cpu_start == u32::MAX {
                cpu_label(frequencies, cpu_end)
            } else {
                format!(
                    "{}, moved from {}",
                    cpu_label(frequencies, cpu_end),
                    cpu_label(frequencies, cpu_start)
                )
            },
        ));
    } else {
        table.push(table_row("UI thread usage", "Unavailable"));
    }
    let worker_summary = tasks(records, bounds, "Worker", false, permit)?;
    if !worker_summary.is_empty() {
        node.body.push(OrgBlock::List(
            worker_summary.into_iter().map(OrgText::from).collect(),
        ));
        node.body.push(OrgBlock::Paragraph(vec![
            "Worker intervals can overlap UI phases and each other.".into(),
        ]));
    }
    let stage_summary = stages(records, bounds, permit)?;
    if !stage_summary.is_empty() {
        node.body.push(OrgBlock::List(
            stage_summary.into_iter().map(OrgText::from).collect(),
        ));
        node.body.push(OrgBlock::Paragraph(vec![
            "Stages are named steps inside the tasks above, in start order.".into(),
        ]));
    }
    table.push(table_row(
        "Terminal rows written",
        sample.presentation.map_or_else(
            || "Unknown".to_owned(),
            |value| value.rows_written.to_string(),
        ),
    ));
    table.push(table_row(
        "Kept body rows",
        sample.presentation.map_or(
            "Unknown",
            |value| if value.kept_body_rows { "Yes" } else { "No" },
        ),
    ));
    node.body.push(OrgBlock::Table(table));
    if !raw_retained && bounds.is_some() {
        node.body.push(OrgBlock::Paragraph(vec!["This record's raw trace has expired from the span ring: phase times come from the record's own summary, and worker tasks, milestones and per-attempt presentation counters are no longer available. The last presentation's row count and kept-body flag remain with this record.".into()]));
    }
    if admission.is_some_and(|wait| !wait.is_zero()) {
        node.body.push(OrgBlock::Paragraph(vec!["Before UI admission is the observed origin-to-first-queue-span gap. It is separate from retained UI phases and does not imply trace loss.".into()]));
    }
    if let Some((start, end)) = bounds {
        let mut milestones = vec![table_row("Milestone", "From event start")];
        for (position, record) in records.iter().enumerate() {
            if position % 256 == 0 {
                permit.check()?;
            }
            if let Record::Milestone { name, at, .. } = **record {
                if at < start || at > end {
                    continue;
                }
                let label = match name {
                    Milestone::TaskComplete => "Task ready",
                    Milestone::RenderStateReady => "Render ready",
                    Milestone::CompositeDone => "Composite done",
                    Milestone::ScreenUpdateReady => "Output encoded",
                    Milestone::Flushed => "Flushed",
                    Milestone::FirstResponse => continue,
                };
                milestones.push(table_row(
                    label,
                    elapsed(at.saturating_duration_since(start)),
                ));
            }
        }
        if milestones.len() > 1 {
            node.body.push(OrgBlock::Table(milestones));
        }
    }
    if let Some(section) = directory_presentation(records, permit)? {
        node.children.push(section);
    }
    if let Some(section) = shared_frame_results(id, records, index, permit)? {
        trace_details.children.push(section);
    }
    if let Some(section) = dispatch_context(records, sample.kind, permit)? {
        trace_details.children.push(section);
    }
    trace_details.body.push(OrgBlock::Paragraph(vec!["Resource snapshots belong to this event, separately from its command identity; they do not assert an atomic command/path pairing.".into()]));
    let mut work = tasks(records, bounds, "Direct", true, permit)?;
    let links = index.links.get(&id).map_or(&[][..], Vec::as_slice);
    let mut linked = Vec::new();
    for (position, record) in links.iter().enumerate() {
        if position % 256 == 0 {
            permit.check()?;
        }
        let Record::Link { context, target } = **record else {
            continue;
        };
        let other = if context.event_id == id {
            target.event_id
        } else {
            context.event_id
        };
        if index.interactions.contains(&other)
            && !linked.contains(&other)
            && linked.len() < MAX_LINKS
        {
            linked.push(other);
            work.push(format!(
                "Explicit link: event {}, span {} → event {}, span {}.",
                context.event_id.0, context.span_id.0, target.event_id.0, target.span_id.0
            ));
            if other != id {
                work.extend(tasks(index.records(other), bounds, "Linked", true, permit)?);
            }
        }
    }
    if links.len() > MAX_LINKS {
        work.push("Additional retained links omitted.".to_owned());
    }
    if work.is_empty() {
        work.push(
            "No worker task or link records retained; this does not prove no work ran.".to_owned(),
        );
    }
    trace_details.body.push(OrgBlock::List(
        work.into_iter().map(OrgText::from).collect(),
    ));
    trace_details.body.push(OrgBlock::Paragraph(vec!["Retained intervals may be partial and are clipped to this event's lifetime. Worker spans can overlap each other and UI waits; they are not added to phase totals. Links show recorded correlation, not a proven critical path.".into()]));
    node.children.push(trace_details);
    Ok(node)
}

fn phase_name(phase: Phase) -> &'static str {
    PHASES
        .iter()
        .find(|(candidate, _)| *candidate == phase)
        .map_or(
            if phase == Phase::Stage {
                "Stage"
            } else {
                "Worker task"
            },
            |(_, name)| *name,
        )
}

fn longest_phases(
    trace: &VecDeque<Record>,
    index: &TraceIndex<'_>,
    permit: &WorkerPermit,
) -> Result<OrgNode, String> {
    let mut selected = Vec::with_capacity(MAX_EVENTS + 1);
    for (position, record) in trace.iter().enumerate() {
        if position % 256 == 0 {
            permit.check()?;
        }
        let Record::Span {
            id,
            span,
            phase,
            start,
            end,
            ..
        } = *record
        else {
            continue;
        };
        if !index.interactions.contains(&id) || start > end {
            continue;
        }
        let bounds = index.bounds.get(&id).copied();
        if bounds.is_some_and(|bounds| clipped((start, end), bounds).is_none()) {
            continue;
        }
        let duration = bounds.map_or_else(
            || end.saturating_duration_since(start),
            |bounds| {
                clipped((start, end), bounds).map_or(Duration::ZERO, |(start, end)| {
                    end.saturating_duration_since(start)
                })
            },
        );
        let position = selected.partition_point(
            |previous: &(Duration, EventId, crate::event_trace::SpanId, Phase, bool)| {
                previous.0 >= duration
            },
        );
        selected.insert(position, (duration, id, span, phase, bounds.is_some()));
        selected.truncate(MAX_EVENTS);
    }
    let mut node = OrgNode::new(None, "Longest retained phases");
    node.body.push(OrgBlock::Paragraph(vec!["Individual retained wall-time spans, including overlapping worker tasks. Root bounds clip spans when retained; otherwise the original span interval is shown explicitly as unclipped. These durations must not be added together. Autonomous animations, statistics commands and spans without retained interaction classification are omitted.".into()]));
    let mut lines = Vec::new();
    for (duration, id, span, phase, bounded) in selected {
        permit.check()?;
        let records = index.records(id);
        let name_key = match phase {
            Phase::WorkerTask => Some("pere.task.name"),
            Phase::Stage => Some("pere.stage.name"),
            _ => None,
        };
        let description = if let Some(name_key) = name_key {
            let mut label = TaskName::default();
            for (position, record) in records.iter().enumerate() {
                if position % 256 == 0 {
                    permit.check()?;
                }
                if let Record::Attribute {
                    context,
                    key,
                    value: AttributeValue::Text(value),
                } = **record
                {
                    if context.span_id != span {
                        continue;
                    }
                    if key == name_key {
                        label.name = Some(value);
                    } else if phase == Phase::WorkerTask {
                        label.observe(key, value);
                    }
                    if label.complete() || (phase != Phase::WorkerTask && label.name.is_some()) {
                        break;
                    }
                }
            }
            label.render("name not retained")
        } else {
            command(records, permit)?
                .unwrap_or_else(|| "command not retained or not recorded".to_owned())
        };
        lines.push(
            format!(
                "{} · {} · {description}; event {}, span {}{}.",
                elapsed(duration),
                phase_name(phase),
                id.0,
                span.0,
                if bounded {
                    ""
                } else {
                    "; unclipped: event bounds not retained"
                }
            )
            .into(),
        );
    }
    if lines.is_empty() {
        node.body.push(OrgBlock::Paragraph(vec![
            "No valid phase spans retained.".into(),
        ]));
    } else {
        node.body.push(OrgBlock::List(lines));
    }
    Ok(node)
}

pub(super) fn slow_interactions(
    trace: &VecDeque<Record>,
    recent: &[RecentEvent],
    retention: Retention,
    catalog: &crate::mode::Catalog,
    permit: &WorkerPermit,
) -> Result<OrgNode, String> {
    permit.check()?;
    let index = TraceIndex::new(trace, catalog, permit)?;
    let mut selected = Vec::with_capacity(MAX_EVENTS + 1);
    let mut presented = 0usize;
    let mut explained = 0usize;
    let mut missing_max = 0u64;
    let mut first_ordinal = u64::MAX;
    let mut last_ordinal = 0;
    for (position, sample) in recent.iter().enumerate() {
        if position % 256 == 0 {
            permit.check()?;
        }
        if sample.outcome != Outcome::Presented {
            continue;
        }
        presented += 1;
        if !sample
            .event_id
            .is_some_and(|id| index.bounds.contains_key(&id) && index.first_ui.contains_key(&id))
        {
            missing_max = missing_max.max(sample.elapsed_us);
            continue;
        }
        explained += 1;
        first_ordinal = first_ordinal.min(sample.ordinal);
        last_ordinal = last_ordinal.max(sample.ordinal);
        let position = selected.partition_point(|previous: &RecentEvent| {
            (previous.elapsed_us, previous.ordinal) >= (sample.elapsed_us, sample.ordinal)
        });
        selected.insert(position, *sample);
        selected.truncate(MAX_EVENTS);
    }
    let mut section = OrgNode::new(None, "Slowest interaction spans");
    section.body.push(OrgBlock::Paragraph(vec![
        "Detailed events are the slowest recent presented results with retained event bounds and UI phase evidence. Charts and lifetime counts can cover a longer history than the bounded trace. Timings are observed wall time, not CPU time.".into(),
        format!("Trace loss: {} transport records; {} retained records evicted; {} unmatched starts and {} unmatched ends evicted.", retention.transport_dropped, retention.records_evicted, retention.unmatched_starts_evicted, retention.unmatched_ends_evicted).into(),
    ]));
    let mut horizon = vec![
        table_row("Recent presented", presented.to_string()),
        table_row("With phase evidence", explained.to_string()),
        table_row("Without evidence", (presented - explained).to_string()),
    ];
    if explained != 0 {
        horizon.push(table_row(
            "Evidence ordinals",
            format!("{first_ordinal}–{last_ordinal}"),
        ));
    }
    if presented != explained {
        horizon.push(table_row(
            "Slowest missing",
            elapsed(Duration::from_micros(missing_max)),
        ));
    }
    section.body.push(OrgBlock::Table(horizon));
    if presented != explained {
        section.body.push(OrgBlock::Paragraph(vec!["Results without enough retained evidence remain in the latency charts and counts. They are omitted from detailed ranking; no phase explanation is invented.".into()]));
    }
    section
        .children
        .push(longest_phases(trace, &index, permit)?);
    if selected.is_empty() {
        section.body.push(OrgBlock::Paragraph(vec![
            if presented == 0 {
                "No recent presented results."
            } else {
                "No recent presented results have enough retained phase evidence."
            }
            .into(),
        ]));
        return Ok(section);
    }
    for sample in selected {
        permit.check()?;
        section
            .children
            .push(event_details(sample, &index, permit)?);
    }
    Ok(section)
}

#[cfg(test)]
mod tests;
