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
            ov_text::sanitize_label(&format!("{reason}{handler}.")).into_owned()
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
            key: ov_text::sanitize_label(&self.complete_sequence().unwrap_or_else(|| {
                self.key
                    .map_or_else(|| "key unavailable".into(), super::keymap::key_label)
            }))
            .into_owned(),
            mode: ov_text::sanitize_label(&self.mode_label()).into_owned(),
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
        for ch in ov_text::sanitize_label(&text).chars() {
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
            section
                .body
                .push(OrgBlock::Paragraph(vec![ov_text::sanitize_label(&line)
                    .into_owned()
                    .into()]));
        }
    } else if let Some(mode) = evidence.mode {
        section.body.push(OrgBlock::Paragraph(vec![format!(
            "Major mode: {}.",
            mode.render(crate::command_name::NameDisplay::Qualified)
        )
        .into()]));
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
                format!("Accepted pointer target: {}; frame {frame}; window {window}; serial {serial}; proven source byte {point}; action {action}.", pointer_region(region))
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
                ov_text::sanitize_label(&format!("Input disposition: {status}{handler}."))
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

/// `CPU 5 (max 3.30 GHz, slower class)`; the class appears only when the
/// host's CPUs report different maximum frequencies.
fn cpu_label(table: &[Option<u32>], cpu: u32) -> String {
    if cpu == u32::MAX {
        return "unknown".to_owned();
    }
    let Some(khz) = cpu_frequency(table, cpu) else {
        return cpu.to_string();
    };
    let fastest = table.iter().flatten().max().copied().unwrap_or(khz);
    let mixed = table.iter().flatten().any(|other| *other != khz);
    let class = match (mixed, khz == fastest) {
        (false, _) => "",
        (true, true) => ", faster class",
        (true, false) => ", slower class",
    };
    format!("{cpu} (max {:.2} GHz{class})", f64::from(khz) / 1e6)
}

/// A retained resource as the user sees it: a buffer whose major mode names it
/// (such as `*interaction-stats*`) shows that name, as its modeline does;
/// any other resource shows its path.
pub(super) fn resource_label(original_len: u64, bytes: &[u8; 64], truncated: bool) -> String {
    let bytes = &bytes[..original_len.min(64) as usize];
    let display = match std::str::from_utf8(bytes) {
        Ok(text) if !truncated => {
            let path = std::path::Path::new(text);
            let name = crate::mode::mode_for(path).buffer_name(path);
            ov_text::sanitize_label(name.as_deref().unwrap_or(text)).into_owned()
        }
        Ok(text) => ov_text::sanitize_label(text).into_owned(),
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

fn resource_context(records: &[&Record], permit: &WorkerPermit) -> Result<OrgNode, String> {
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
                section.body.push(OrgBlock::Paragraph(vec![format!(
                    "{role}: {}",
                    resource_label(original_len, &bytes, truncated)
                )
                .into()]));
            }
        }
    }
    if retained == 0 {
        section.body.push(OrgBlock::Paragraph(vec![
            "Resource context unavailable (not recorded or no longer retained).".into(),
        ]));
    } else {
        if retained > 8 {
            section.body.push(OrgBlock::Paragraph(vec![format!(
                "{} additional resource snapshots retained.",
                retained - 8
            )
            .into()]));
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
}

impl<'a> TraceIndex<'a> {
    fn new(trace: &'a VecDeque<Record>, permit: &WorkerPermit) -> Result<Self, String> {
        let mut index = Self {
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
                key: "ov.stage.name",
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

fn tasks(
    records: &[&Record],
    bounds: Option<Interval>,
    relationship: &str,
    include_identity: bool,
    permit: &WorkerPermit,
) -> Result<Vec<String>, String> {
    let mut labels = HashMap::new();
    for (position, record) in records.iter().enumerate() {
        if position % 256 == 0 {
            permit.check()?;
        }
        if let Record::Attribute {
            context,
            key: "ov.task.name",
            value: AttributeValue::Text(label),
        } = **record
        {
            labels.insert(context.span_id, label);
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
        right
            .0
            .cmp(&left.0)
            .then_with(|| left.3 .0.cmp(&right.3 .0))
    });
    let omitted = spans.len().saturating_sub(MAX_TASKS);
    let mut lines: Vec<String> = spans
        .into_iter()
        .take(MAX_TASKS)
        .map(|(duration, interval, id, span)| {
            let label = labels
                .get(&span)
                .copied()
                .unwrap_or("task name not retained");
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
    permit: &WorkerPermit,
) -> Result<OrgNode, String> {
    let index = TraceIndex::new(trace, permit)?;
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
        OrgBlock::Paragraph(vec![format!(
            "{} {}; sample age {} ms when the collector processed this record.",
            super::interaction_collector::MEMORY_LABEL,
            super::interaction_statistics::format_kib(sample.memory_kib),
            sample.memory_age_ms
        )
        .into()])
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
        node.body.push(OrgBlock::Paragraph(vec![format!(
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
                |(frame, (slot, generation))| format!("frame {frame}, window {slot}:{generation}")
            ),
        )
        .into()]));
    }
    let context = Context::root(id);
    let mut trace_details = OrgNode::new(None, "Trace details");
    trace_details.body.push(OrgBlock::Paragraph(vec![format!(
        "Event {}; trace {:032x}; root span {}.",
        id.0, context.trace_id.0, context.span_id.0
    )
    .into()]));
    trace_details.body.push(OrgBlock::Paragraph(vec![format!(
        "{} event; ordinal {}.",
        sample.kind.name(),
        sample.ordinal
    )
    .into()]));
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
            trace_details.body.push(OrgBlock::Paragraph(vec![format!(
                "Worker publication from event {}, span {}. Initiating UI command: {}.",
                initiating.event_id.0,
                initiating.span_id.0,
                command.map_or_else(
                    || "unavailable".to_owned(),
                    |command| command_label(command.namespace, command.mode, command.name)
                )
            )
            .into()]));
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
                && matches!(key, "ov.timer.reason" | "ov.event.reason" | "ov.task.name")
                && !causes.contains(&value)
                && causes.len() < MAX_TASKS
            {
                causes.push(value);
            }
        }
    }
    if !causes.is_empty() {
        node.body.push(OrgBlock::Paragraph(vec![format!(
            "Cause: {}.",
            causes.join(", ")
        )
        .into()]));
    }
    if command_name.is_none() {
        node.body.push(OrgBlock::Paragraph(vec![command_name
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
            .into()]));
    }
    // Put the recorded location beside the action, before phase and timing details.
    // These are exact-event snapshots, never inferred from the current view.
    node.body.extend(resource_context(records, permit)?.body);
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
                "ov.event.id" => raw_retained = true,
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
        node.body.push(OrgBlock::Paragraph(vec![format!(
            "Largest retained UI phase: {label} ({}).",
            elapsed(duration)
        )
        .into()]));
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
            Phase::WorkerTask => Some("ov.task.name"),
            Phase::Stage => Some("ov.stage.name"),
            _ => None,
        };
        let description = if let Some(name_key) = name_key {
            let mut label = None;
            for (position, record) in records.iter().enumerate() {
                if position % 256 == 0 {
                    permit.check()?;
                }
                if let Record::Attribute {
                    context,
                    key,
                    value: AttributeValue::Text(name),
                } = **record
                {
                    if key == name_key && context.span_id == span {
                        label = Some(name);
                        break;
                    }
                }
            }
            label.unwrap_or("name not retained").to_owned()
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
            "No valid phase spans retained.".into()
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
    permit: &WorkerPermit,
) -> Result<OrgNode, String> {
    permit.check()?;
    let index = TraceIndex::new(trace, permit)?;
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
        section
            .body
            .push(OrgBlock::Paragraph(vec![if presented == 0 {
                "No recent presented results."
            } else {
                "No recent presented results have enough retained phase evidence."
            }
            .into()]));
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
mod tests {
    use super::*;
    use crate::event_trace::{Origin, SpanId, SpanKind, Status};
    use crate::org_node::{write_document, Spacing};

    #[test]
    fn delegation_aggregates_the_executed_command_and_retains_its_trigger() {
        let context = Context::root(EventId(1));
        let records = vec![
            Record::CommandTrigger {
                context,
                identity: crate::event_trace::CommandIdentity {
                    namespace: &["core"],
                    mode: None,
                    name: "menu-accept",
                },
            },
            Record::Command {
                context,
                namespace: &["core"],
                mode: None,
                name: "split-window-right",
            },
        ];
        let text = render_event(records.clone(), sample(1, 1, 1000));
        assert!(text.contains("Command: core/split-window-right"), "{text}");
        assert!(text.contains("Triggered by: core/menu-accept"), "{text}");
        crate::worker::WorkerJob::spawn("Delegated command report", move |permit| {
            let trace = records.into_iter().collect();
            let names = command_names(&trace, permit)?;
            assert_eq!(names.len(), 1);
            assert_eq!(names[&EventId(1)], "core/split-window-right");
            Ok(())
        })
        .wait_result()
        .unwrap();
    }

    #[test]
    fn shared_menu_commands_group_by_their_explicit_implementation_owner() {
        crate::worker::WorkerJob::spawn("Implementation command report", move |permit| {
            let mut trace = VecDeque::new();
            for (id, owner) in [(1, "directory-mode"), (2, "find-file-mode")] {
                let context = Context::root(EventId(id));
                trace.push_back(Record::Command {
                    context,
                    namespace: &["core"],
                    mode: None,
                    name: "menu-next",
                });
                trace.push_back(Record::CommandImplementation {
                    context,
                    owner: crate::command_name::Name::core(owner),
                });
            }
            let names = command_names(&trace, permit)?;
            assert_eq!(names[&EventId(1)], "core/menu-next · core/directory-mode");
            assert_eq!(names[&EventId(2)], "core/menu-next · core/find-file-mode");
            Ok(())
        })
        .wait_result()
        .unwrap();
    }

    fn sample(id: u64, ordinal: u64, elapsed_us: u64) -> RecentEvent {
        RecentEvent {
            event_id: Some(EventId(id)),
            ordinal,
            kind: Kind::Key,
            outcome: Outcome::Presented,
            elapsed_us,
            memory_kib: 0,
            memory_age_ms: 0,
            presentation: None,
        }
    }

    fn span(
        id: u64,
        number: u64,
        phase: Phase,
        epoch: Instant,
        start_ms: u64,
        end_ms: u64,
    ) -> Record {
        let context = Context::root(EventId(id));
        Record::Span {
            id: context.event_id,
            span: SpanId(number),
            trace_id: context.trace_id,
            kind: SpanKind::Internal,
            status: Status::Ok,
            parent: Some(context.span_id),
            phase,
            start: epoch + Duration::from_millis(start_ms),
            end: epoch + Duration::from_millis(end_ms),
            thread: 1,
        }
    }

    fn end(id: u64, epoch: Instant) -> Record {
        Record::EventEnded {
            class: crate::event_trace::EventClass::Interaction,
            id: EventId(id),
            origin: Origin::Key,
            outcome: crate::event_trace::Outcome::Presented,
            started: epoch,
            ended: epoch + Duration::from_millis(100),
            first_response: None,
        }
    }

    fn attribute(context: Context, key: &'static str, value: AttributeValue) -> Record {
        Record::Attribute {
            context,
            key,
            value,
        }
    }

    fn render(trace: Vec<Record>, recent: &[RecentEvent]) -> String {
        let section = slow_interactions(
            &trace.into(),
            recent,
            Retention::default(),
            &WorkerPermit::for_test(),
        )
        .unwrap();
        write_document("", [section], 8192, Spacing::Blank).to_string()
    }

    fn render_event(trace: Vec<Record>, recent: RecentEvent) -> String {
        let trace = trace.into();
        let permit = WorkerPermit::for_test();
        let index = TraceIndex::new(&trace, &permit).unwrap();
        let details = event_details(recent, &index, &permit).unwrap();
        write_document("", [details], 8192, Spacing::Blank).to_string()
    }

    #[test]
    fn usage_detail_distinguishes_default_full_and_unavailable() {
        let now = Instant::now();
        for capture in [
            UsageCapture::NotCaptured,
            UsageCapture::Full,
            UsageCapture::Unavailable,
        ] {
            let record = Record::ThreadUsage {
                id: EventId(3),
                capture,
                since: now,
                until: now + Duration::from_millis(5),
                cpu_ns: 200_000,
                involuntary: 3,
                voluntary: 0,
                cpu_start: 2,
                cpu_end: 2,
            };
            let text = render_event(vec![record], sample(3, 7, 5000));
            match capture {
                UsageCapture::NotCaptured => {
                    assert!(
                        text.contains("| UI thread usage | Not captured (default) |"),
                        "{text}"
                    );
                    assert!(
                        text.contains("| UI thread on CPU | Not captured |"),
                        "{text}"
                    );
                    assert!(!text.contains("preempted"));
                }
                UsageCapture::Full => {
                    assert!(text.contains("| UI thread usage | Full |"), "{text}");
                    assert!(text.contains("200 µs of 5.00 ms from admission"), "{text}");
                    assert!(text.contains("preempted 3, blocked 0"), "{text}");
                }
                UsageCapture::Unavailable => {
                    assert!(text.contains("| UI thread usage | Unavailable |"), "{text}");
                    assert!(!text.contains("preempted"));
                }
            }
            assert!(text.contains("| UI thread core | 2"), "{text}");
        }
    }

    #[test]
    fn last_presentation_evidence_survives_expired_raw_trace_in_details() {
        for (rows, kept) in [(0, true), (30, false)] {
            let mut recent = sample(3, 7, 900);
            recent.presentation = Some(super::super::interaction_statistics::Presentation {
                rows_written: rows,
                kept_body_rows: kept,
            });
            let text = render_event(Vec::new(), recent);
            for (label, expected) in [
                ("Terminal rows written", rows.to_string()),
                ("Kept body rows", if kept { "Yes" } else { "No" }.to_owned()),
            ] {
                let line = text.lines().find(|line| line.contains(label)).expect(&text);
                assert!(
                    line.split('|').any(|cell| cell.trim() == expected),
                    "{line}"
                );
            }
        }
        let text = render_event(Vec::new(), sample(3, 7, 900));
        assert!(text.lines().filter(|line| line.contains("Unknown")).count() >= 2);
    }

    #[test]
    fn event_details_give_resident_memory_after_the_summary() {
        let with_memory = RecentEvent {
            memory_kib: 44_339,
            ..sample(3, 7, 900)
        };
        let text = render_event(Vec::new(), with_memory);
        let memory = text
            .find("Resident memory 43.3 MiB; sample age 0 ms when the collector processed this record.")
            .expect(&text);
        assert!(text.find("#7").unwrap() < memory, "{text}");
        let without = render_event(Vec::new(), sample(3, 7, 900));
        assert!(!without.contains("Resident memory"));
        let unidentified = render_event(
            Vec::new(),
            RecentEvent {
                event_id: None,
                ..with_memory
            },
        );
        assert!(unidentified.contains("Resident memory 43.3 MiB"));
    }

    #[test]
    fn out_of_order_records_keep_qualified_commands_and_named_tasks() {
        let epoch = Instant::now();
        let root = Context::root(EventId(1));
        let task = Context {
            span_id: SpanId(200),
            ..root
        };
        let text = render(
            vec![
                attribute(task, "ov.task.name", AttributeValue::Text("Read source")),
                end(1, epoch),
                span(1, 200, Phase::WorkerTask, epoch, 10, 90),
                span(1, 201, Phase::Task, epoch, 0, 100),
                Record::Command {
                    context: root,
                    namespace: &["ext", "nested"],
                    mode: Some("source"),
                    name: "next-line",
                },
                Record::EventStarted {
                    id: EventId(1),
                    origin: Origin::Key,
                    at: epoch,
                },
            ],
            &[sample(1, 42, 100_000)],
        );
        assert!(text.contains("ext/nested/source-next-line"));
        assert!(text.contains("Read source; 80.00 ms"));
        assert!(text.contains("ordinal 42"));
        assert!(text.contains("event 1, span 200"));
        assert!(!text.contains("first_response"));
    }

    #[test]
    fn overlapping_ui_intervals_use_union_and_workers_are_not_added() {
        let epoch = Instant::now();
        let text = render(
            vec![
                end(1, epoch),
                span(1, 101, Phase::Queue, epoch, 0, 30),
                span(1, 102, Phase::Queue, epoch, 10, 40),
                span(1, 103, Phase::Write, epoch, 20, 80),
                span(1, 200, Phase::WorkerTask, epoch, 0, 100),
                span(1, 201, Phase::WorkerTask, epoch, 50, 120),
            ],
            &[sample(1, 1, 100_000)],
        );
        assert!(text.contains("40.00 ms"));
        assert!(text.contains("80.00 ms / 100.00 ms"));
        assert!(text.contains("Largest retained UI phase: Write / flush (60.00 ms)"));
        assert!(text.contains("100.00 ms; event 1, span 200"));
        assert!(text.contains(
            "50.00 ms before completion, follow-up until +120.00 ms (70.00 ms in all); event 1, span 201"
        ));
        assert!(!text.contains("150.00 ms"));
    }

    #[test]
    fn unknown_records_are_distinct_from_observed_zero_duration() {
        let epoch = Instant::now();
        let missing = render_event(vec![], sample(1, 1, 100_000));
        assert!(missing.contains("unknown (event end not retained)"));
        assert!(missing.contains("Command: unknown"));
        let zero = render(
            vec![end(1, epoch), span(1, 100, Phase::Encode, epoch, 50, 50)],
            &[sample(1, 1, 100_000)],
        );
        assert!(zero.contains("0 µs"));
        assert!(zero.contains("unknown"));
        let mut no_id = sample(1, 2, 100_000);
        no_id.event_id = None;
        assert!(render_event(vec![], no_id).contains("Event ID unavailable"));
    }

    #[test]
    fn autonomous_animation_spans_never_enter_slowest_rankings() {
        let epoch = Instant::now();
        let mut animation = end(2, epoch);
        if let Record::EventEnded { class, origin, .. } = &mut animation {
            *class = crate::event_trace::EventClass::Animation;
            *origin = crate::event_trace::Origin::Timer;
        }
        let text = render(
            vec![
                end(1, epoch),
                animation,
                span(1, 100, Phase::Write, epoch, 0, 1),
                span(2, 200, Phase::Write, epoch, 0, 99),
                // An orphan timer span lacks the terminal classification witness.
                Record::EventStarted {
                    id: EventId(3),
                    origin: crate::event_trace::Origin::Timer,
                    at: epoch,
                },
                span(3, 300, Phase::Write, epoch, 0, 98),
            ],
            &[sample(1, 1, 100_000)],
        );
        assert!(text.contains("1.00 ms"));
        assert!(!text.contains("event 2, span 200"));
        assert!(!text.contains("event 3, span 300"));
    }

    #[test]
    fn diagnostic_classification_excludes_ranked_spans_after_reordering() {
        let epoch = Instant::now();
        let mut diagnostic = end(2, epoch);
        if let Record::EventEnded { class, .. } = &mut diagnostic {
            *class = crate::event_trace::EventClass::Diagnostic;
        }
        let text = render(
            vec![
                end(1, epoch),
                span(1, 100, Phase::Write, epoch, 0, 1),
                diagnostic,
                Record::EventStarted {
                    id: EventId(2),
                    origin: Origin::Key,
                    at: epoch,
                },
                span(2, 200, Phase::Write, epoch, 0, 99),
            ],
            &[sample(1, 1, 100_000)],
        );
        assert!(text.contains("event 1, span 100"));
        assert!(!text.contains("event 2, span 200"));
    }

    #[test]
    fn pending_statistics_command_is_not_ranked_before_its_terminal_classification() {
        let epoch = Instant::now();
        let text = render(
            vec![
                end(1, epoch),
                span(1, 100, Phase::Write, epoch, 0, 1),
                Record::EventStarted {
                    id: EventId(2),
                    origin: Origin::Key,
                    at: epoch,
                },
                Record::Command {
                    context: Context::root(EventId(2)),
                    namespace: &["core"],
                    mode: None,
                    name: "interaction-stats",
                },
                span(2, 200, Phase::Dispatch, epoch, 0, 99),
            ],
            &[sample(1, 1, 100_000)],
        );
        assert!(text.contains("event 1, span 100"));
        assert!(!text.contains("event 2, span 200"));
    }

    #[test]
    fn resource_evidence_never_borrows_another_events_path_or_invents_missing_context() {
        let path = std::path::Path::new("/retained/project/target.rs");
        let other = super::super::interaction_context::resource_record(
            EventId(2),
            crate::event_trace::ResourceRole::Destination,
            path,
        );
        let text = render_event(vec![other], sample(1, 1, 100_000));
        assert!(text.contains("Resource context unavailable"));
        assert!(!text.contains("/retained/project/target.rs"));
        let own = super::super::interaction_context::resource_record(
            EventId(1),
            crate::event_trace::ResourceRole::Destination,
            path,
        );
        let text = render_event(vec![own], sample(1, 1, 100_000));
        assert!(text.contains("Adopted destination: /retained/project/target.rs"));
        assert!(text.contains("separately from its command identity"));
        let requested = super::super::interaction_context::resource_record(
            EventId(1),
            crate::event_trace::ResourceRole::RequestedDestination,
            path,
        );
        let text = render_event(vec![requested], sample(1, 1, 100_000));
        assert!(text.contains("Requested destination: /retained/project/target.rs"));
        assert!(!text.contains("Adopted destination:"));
    }

    #[test]
    fn socket_event_names_its_controller_message_and_resource() {
        let socket = RecentEvent {
            kind: Kind::Socket,
            ..sample(1, 1, 100_000)
        };
        let text = render_event(Vec::new(), socket);
        assert!(text.contains("Command: unknown"));
        let text = render_event(
            vec![
                Record::Attribute {
                    context: Context::root(EventId(1)),
                    key: "ov.event.reason",
                    value: AttributeValue::Text("fs.changed"),
                },
                crate::event_trace::resource_record(
                    EventId(1),
                    crate::event_trace::ResourceRole::RequestedDestination,
                    b"vfs://cards/C463/index.org",
                ),
            ],
            socket,
        );
        assert!(text.contains("Cause: fs.changed."));
        assert!(text.contains("controller message named in Cause"));
        assert!(text.contains("Requested destination: vfs://cards/C463/index.org"));
        assert!(!text.contains("Command: unknown"));
    }

    #[test]
    fn distribution_commands_keep_exact_event_identity_and_latest_atomic_name() {
        let trace = VecDeque::from([
            Record::Command {
                context: Context::root(EventId(9)),
                namespace: &["ext"],
                mode: Some("source"),
                name: "old",
            },
            Record::Command {
                context: Context::root(EventId(2)),
                namespace: &["core"],
                mode: Some("org-mode"),
                name: "follow-link",
            },
            Record::Command {
                context: Context::root(EventId(9)),
                namespace: &["core"],
                mode: None,
                name: "forward-char",
            },
        ]);
        let names = command_names(&trace, &WorkerPermit::for_test()).unwrap();
        assert_eq!(names.len(), 2);
        assert_eq!(names.get(&EventId(9)).unwrap(), "core/forward-char");
        assert_eq!(names.get(&EventId(2)).unwrap(), "core/org-mode-follow-link");
        assert!(!names.contains_key(&EventId(8)));
    }

    #[test]
    fn latest_atomic_command_does_not_inherit_an_earlier_mode_or_partial_attributes() {
        let epoch = Instant::now();
        let context = Context::root(EventId(1));
        let text = render(
            vec![
                end(1, epoch),
                span(1, 100, Phase::Task, epoch, 0, 100),
                Record::Command {
                    context,
                    namespace: &["ext"],
                    mode: Some("source"),
                    name: "old",
                },
                attribute(context, "ov.command.mode", AttributeValue::Text("stale")),
                Record::Command {
                    context,
                    namespace: &["core"],
                    mode: None,
                    name: "forward-char",
                },
                attribute(context, "ov.command.name", AttributeValue::Text("partial")),
            ],
            &[sample(1, 1, 100_000)],
        );
        assert!(text.contains("Command: core/forward-char."));
        assert!(!text.contains("source-forward-char"));
        assert!(!text.contains("stale-forward-char"));
        assert!(!text.contains("core/partial"));
    }

    #[test]
    fn missing_phase_intervals_and_nonoverlapping_workers_are_not_zero_cost() {
        let epoch = Instant::now();
        let text = render_event(
            vec![
                end(1, epoch),
                span(1, 200, Phase::WorkerTask, epoch, 200, 300),
            ],
            sample(1, 1, 100_000),
        );
        assert!(text.contains("No intervals retained / 100.00 ms"));
        assert!(text.contains(
            "task name not retained; follow-up after completion, 100.00 ms from +200.00 ms."
        ));
        assert!(!text.contains("0 µs"));
        assert!(!text.contains("task name not retained; 0.00 ms"));
    }

    #[test]
    fn follow_up_work_after_completion_is_named_and_stages_read_in_start_order() {
        let epoch = Instant::now();
        let root = Context::root(EventId(1));
        let named = |number, key, name| {
            attribute(
                Context {
                    span_id: SpanId(number),
                    ..root
                },
                key,
                AttributeValue::Text(name),
            )
        };
        let text = render_event(
            vec![
                end(1, epoch),
                span(1, 101, Phase::Task, epoch, 0, 100),
                span(1, 200, Phase::WorkerTask, epoch, 40, 300),
                named(200, "ov.task.name", "entry-discovery"),
                span(1, 201, Phase::WorkerTask, epoch, 310, 320),
                named(201, "ov.task.name", "entry-query"),
                // Records arrive in completion order, not start order.
                span(1, 301, Phase::Stage, epoch, 20, 40),
                named(301, "ov.stage.name", "directory prefix scan"),
                span(1, 300, Phase::Stage, epoch, 10, 20),
                named(300, "ov.stage.name", "directory root read"),
                span(1, 302, Phase::Stage, epoch, 315, 318),
                named(302, "ov.stage.name", "directory summary rows"),
            ],
            sample(1, 1, 100_000),
        );
        assert!(text.contains(
            "Worker task: entry-discovery; 60.00 ms before completion, follow-up until +300.00 ms (260.00 ms in all)."
        ));
        assert!(text.contains(
            "Worker task: entry-query; follow-up after completion, 10.00 ms from +310.00 ms."
        ));
        let root_read = text
            .find("Stage: directory root read; 10.00 ms at +10.00 ms.")
            .unwrap();
        let prefix = text
            .find("Stage: directory prefix scan; 20.00 ms at +20.00 ms.")
            .unwrap();
        let rows = text
            .find("Stage: directory summary rows; follow-up after completion, 3.00 ms from +315.00 ms.")
            .unwrap();
        assert!(root_read < prefix && prefix < rows);
        // The event's own latency stays its completed bounds.
        assert!(text.contains("UI phase coverage"));
        assert!(text.contains("100.00 ms / 100.00 ms"));
    }

    #[test]
    fn direct_links_expose_correlation_and_clip_linked_worker_intervals() {
        let epoch = Instant::now();
        let source = Context::root(EventId(1));
        let completion = Context::root(EventId(2));
        let text = render(
            vec![
                end(1, epoch),
                span(1, 100, Phase::Task, epoch, 0, 100),
                Record::Link {
                    context: completion,
                    target: source,
                },
                Record::EventStarted {
                    id: EventId(2),
                    origin: crate::event_trace::Origin::Worker,
                    at: epoch + Duration::from_millis(90),
                },
                span(2, 200, Phase::WorkerTask, epoch, 90, 150),
                attribute(
                    Context {
                        span_id: SpanId(200),
                        ..completion
                    },
                    "ov.task.name",
                    AttributeValue::Text("Linked work"),
                ),
            ],
            &[sample(1, 1, 100_000)],
        );
        assert!(text.contains("event 2, span 2 → event 1, span 1"));
        assert!(text.contains("Linked task: Linked work; 10.00 ms"));
        assert!(text.contains("not a proven critical path"));
    }

    #[test]
    fn report_caps_events_links_and_tasks_and_names_retention_loss() {
        let epoch = Instant::now();
        let recent: Vec<_> = (1..=20).map(|id| sample(id, id, id * 1000)).collect();
        let mut trace = VecDeque::new();
        for id in 1..=20 {
            trace.push_back(end(id, epoch));
            trace.push_back(span(id, 1000 + id, Phase::Task, epoch, 0, 100));
        }
        for id in 30..50 {
            trace.push_back(Record::Link {
                context: Context::root(EventId(id)),
                target: Context::root(EventId(20)),
            });
        }
        for number in 100..120 {
            trace.push_back(span(20, number, Phase::WorkerTask, epoch, 0, 10));
        }
        let report = slow_interactions(
            &trace,
            &recent,
            Retention {
                transport_dropped: 7,
                records_evicted: 100,
                unmatched_starts_evicted: 3,
                unmatched_ends_evicted: 4,
            },
            &WorkerPermit::for_test(),
        )
        .unwrap();
        assert_eq!(report.children.len(), MAX_EVENTS + 1);
        let text = write_document("", [report], 8192, Spacing::Blank).to_string();
        assert!(text.contains("Record 20"));
        assert!(!text.contains("* Record 12"));
        assert!(text.contains("16 additional Direct task spans omitted"));
        assert!(text.contains("Additional retained links omitted"));
        assert!(text.contains("7 transport records; 100 retained records evicted"));
    }

    #[test]
    fn cancelled_and_coalesced_outcomes_do_not_rank_as_presented() {
        let mut recent = [sample(1, 1, 999_999), sample(2, 2, 999_999)];
        recent[0].outcome = Outcome::Cancelled;
        recent[1].outcome = Outcome::Coalesced;
        let text = render(vec![], &recent);
        assert!(text.contains("No recent presented results"));
        assert!(!text.contains("* Record"));
    }

    #[test]
    fn longest_span_ranking_clips_known_roots_and_marks_missing_bounds() {
        let epoch = Instant::now();
        let text = render(
            vec![
                end(1, epoch),
                span(1, 100, Phase::Write, epoch, 90, 500),
                Record::EventStarted {
                    id: EventId(2),
                    origin: crate::event_trace::Origin::Worker,
                    at: epoch,
                },
                span(2, 200, Phase::WorkerTask, epoch, 0, 50),
                Record::Milestone {
                    id: EventId(1),
                    name: Milestone::TaskComplete,
                    at: epoch + Duration::from_millis(20),
                },
                Record::Milestone {
                    id: EventId(1),
                    name: Milestone::FirstResponse,
                    at: epoch + Duration::from_millis(5),
                },
            ],
            &[sample(1, 1, 100_000)],
        );
        assert!(text.contains("Longest retained phases"));
        let worker = text.find("50.00 ms · Worker task").unwrap();
        let write = text.find("10.00 ms · Write / flush").unwrap();
        assert!(worker < write);
        assert!(text.contains("unclipped: event bounds not retained"));
        assert!(text.contains("Task ready"));
        assert!(!text.contains("First response"));
        assert!(!text.contains("410.00 ms"));
    }

    #[test]
    fn slow_event_ranking_uses_explainable_horizon_and_summarizes_missing_history() {
        let epoch = Instant::now();
        let report = slow_interactions(
            &[end(2, epoch), span(2, 200, Phase::Task, epoch, 0, 100)].into(),
            &[sample(1, 1, 2_000_000), sample(2, 2, 100_000)],
            Retention {
                records_evicted: 99,
                ..Default::default()
            },
            &WorkerPermit::for_test(),
        )
        .unwrap();
        assert_eq!(report.children.len(), 2);
        let text = write_document("", [report], 8192, Spacing::Blank).to_string();
        assert!(text.contains("Record 2"));
        assert!(!text.contains("* Record 1"));
        assert!(text.contains("Without evidence"));
        assert!(text.contains("2.00 s"));
        assert!(text.contains("omitted from detailed ranking"));
    }

    #[test]
    fn startup_has_no_fabricated_input_admission_gap() {
        let epoch = Instant::now();
        let mut recent = sample(1, 1, 100_000);
        recent.kind = Kind::Startup;
        let text = render_event(
            vec![
                Record::EventStarted {
                    id: EventId(1),
                    origin: Origin::Startup,
                    at: epoch,
                },
                end(1, epoch),
                span(1, 100, Phase::Task, epoch, 0, 100),
            ],
            recent,
        );
        assert!(text.contains("Program entry → usable styled viewport flushed"));
        assert!(!text.contains("not an interactive command"));
        assert!(!text.contains("Before UI admission"));
        assert!(text.contains("100.00 ms / 100.00 ms"));
    }

    #[test]
    fn origin_to_queue_gap_is_reported_separately_from_ui_phase_coverage() {
        let epoch = Instant::now();
        let mut recent = sample(1, 1, 100_000);
        recent.kind = Kind::Worker;
        let text = render_event(
            vec![
                Record::EventStarted {
                    id: EventId(1),
                    origin: Origin::Worker,
                    at: epoch,
                },
                end(1, epoch),
                span(1, 100, Phase::Queue, epoch, 20, 30),
                span(1, 101, Phase::Task, epoch, 30, 100),
                attribute(
                    Context::root(EventId(1)),
                    "ov.task.name",
                    AttributeValue::Text("Read source"),
                ),
                Record::Presentation {
                    id: EventId(1),
                    frame: 1,
                    serial: 1,
                    at: epoch + Duration::from_millis(40),
                    changed: false,
                    rows: 0,
                    bytes: 20,
                    kept_body_rows: false,
                },
                Record::Presentation {
                    id: EventId(1),
                    frame: 1,
                    serial: 2,
                    at: epoch + Duration::from_millis(100),
                    changed: true,
                    rows: 2,
                    bytes: 80,
                    kept_body_rows: false,
                },
            ],
            recent,
        );
        assert!(text.contains("Before UI admission"));
        assert!(text.contains("20.00 ms"));
        assert!(text.contains("80.00 ms / 100.00 ms"));
        assert!(text.contains("Unattributed time"));
        assert!(text.contains("Cause: Read source"));
        assert!(text.contains("This event is not an interactive command"));
        assert!(text.contains("presentation attempts: 2; changed frames: 1; rows: 2; bytes: 100"));
    }
    #[test]
    fn dispatch_evidence_is_exact_latest_and_preserves_raw_shift_state() {
        use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};
        let key = KeyEvent {
            code: KeyCode::Char('A'),
            modifiers: KeyModifiers::SHIFT | KeyModifiers::ALT,
            kind: KeyEventKind::Repeat,
            state: KeyEventState::CAPS_LOCK,
        };
        let records = vec![
            Record::InputKey {
                id: EventId(1),
                key,
            },
            Record::OwnerMode {
                id: EventId(1),
                mode: crate::command_name::Name::core("org-mode"),
            },
            Record::Keymap {
                id: EventId(1),
                kind: "major",
                mode: Some(crate::command_name::Name::core("org-mode")),
                sequence_len: 1,
            },
            Record::OwnerMode {
                id: EventId(2),
                mode: crate::command_name::Name::core("wrong-mode"),
            },
            Record::Keymap {
                id: EventId(1),
                kind: "global",
                mode: None,
                sequence_len: 2,
            },
        ];
        let text = render_event(records.clone(), sample(1, 1, 100));
        assert!(text.contains("Major mode: core/org-mode"));
        assert!(text.contains("global map (2 keys)"));
        assert!(text.contains("SHIFT"));
        assert!(text.contains("ALT"));
        assert!(text.contains("Repeat"));
        assert!(text.contains("CAPS_LOCK"));
        assert!(!text.contains("wrong-mode"));
        let labels = contributor_contexts(&records.into(), &WorkerPermit::for_test()).unwrap();
        assert!(labels[&EventId(1)].mode.contains("core/org-mode"));
        assert!(labels[&EventId(2)].key.contains("key unavailable"));
        let missing = render_event(Vec::new(), sample(3, 3, 100));
        assert!(missing.contains("Decoded key: unavailable"));
        assert!(missing.contains("mode unavailable"));
        assert!(missing.contains("keymap unavailable"));
    }

    #[test]
    fn directory_publications_preserve_exact_identity_and_postcompletion_timestamps() {
        use crate::event_trace::{PublicationReason, PublicationStage};
        let epoch = Instant::now();
        let publication = |id, stage, reason, elapsed, serial| Record::ResultPublication {
            context: Context::root(EventId(id)),
            stage,
            reason,
            generation: 7,
            frame: 2,
            serial,
            at: epoch + Duration::from_millis(elapsed),
        };
        let initial = publication(
            1,
            PublicationStage::InitialContent,
            PublicationReason::Open,
            5,
            17,
        );
        let preview = publication(
            1,
            PublicationStage::Preview,
            PublicationReason::Selection,
            120,
            18,
        );
        let records = vec![
            end(1, epoch),
            initial,
            preview,
            publication(
                2,
                PublicationStage::UpdatedContent,
                PublicationReason::Query,
                1,
                9999,
            ),
        ];
        let text = render_event(records, sample(1, 1, 100));
        assert!(text.contains("Initial content: +5.00 ms from event start"));
        assert!(text
            .contains("Selected preview: +120.00 ms from event start; after command completion"));
        assert!(text.contains("reason selection; generation 7; frame 2; serial 18"));
        assert!(!text.contains("9999"));
        let missing = render_event(vec![preview], sample(1, 1, 100));
        assert!(missing.contains("timestamp unavailable"));
        assert!(!missing.contains("+0"));
        let observed = render_event(
            vec![
                Record::EventStarted {
                    id: EventId(1),
                    origin: Origin::Key,
                    at: epoch - Duration::from_millis(2),
                },
                end(1, epoch),
                initial,
            ],
            sample(1, 1, 100),
        );
        assert!(observed.contains("Initial content: +7.00 ms from event start"));
    }
    #[test]
    fn binding_sequences_require_all_exact_event_chunks_and_never_fill_holes_from_input() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let cx = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL);
        let cf = KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL);
        let chunk = |id, offset, len, total, keys| Record::KeySequence {
            id: EventId(id),
            offset,
            len,
            total,
            keys,
        };
        let full = chunk(1, 0, 2, 2, [cx, cf, cx, cx]);
        let records = VecDeque::from([
            Record::InputKey {
                id: EventId(1),
                key: cf,
            },
            full,
            // Another event cannot fill event 2's absent first chunk.
            chunk(2, 4, 2, 6, [cx, cf, cx, cx]),
            Record::InputKey {
                id: EventId(2),
                key: cx,
            },
            chunk(3, 0, 4, 10, [cx; 4]),
            chunk(3, 4, 4, 10, [cf; 4]),
            chunk(4, 2, 2, 4, [cx; 4]),
            chunk(5, 0, 4, 6, [cx; 4]),
            chunk(5, 4, 2, 6, [cf; 4]),
        ]);
        let labels = contributor_contexts(&records, &WorkerPermit::for_test()).unwrap();
        assert_eq!(labels[&EventId(1)].key, "C-x C-f");
        assert_eq!(labels[&EventId(2)].key, "C-x");
        assert_eq!(labels[&EventId(3)].key, "key unavailable");
        assert_eq!(labels[&EventId(4)].key, "key unavailable");
        assert_eq!(labels[&EventId(5)].key, "C-x C-x C-x C-x C-f C-f");
        let full_text = render_event(vec![full], sample(1, 1, 100));
        assert!(full_text.contains("Binding sequence: C-x C-f."));
        let partial = render_event(records.iter().copied().collect(), sample(2, 2, 100));
        assert!(partial.contains("partial/truncated (2 of 6 keys retained)"));
        assert!(!partial.contains("Binding sequence: C-x C-f."));
        let truncated = render_event(records.iter().copied().collect(), sample(3, 3, 100));
        assert!(truncated.contains("partial/truncated (8 of 10 keys retained)"));
        let mut evidence = DispatchEvidence::default();
        evidence.observe(&full);
        evidence.observe(&Record::Keymap {
            id: EventId(1),
            kind: "global",
            mode: None,
            sequence_len: 6,
        });
        evidence.observe(&chunk(1, 4, 2, 6, [cx; 4]));
        assert!(evidence.complete_sequence().is_none());
        assert!(evidence.sequence_description().contains("2 of 6"));
    }
    #[test]
    fn shared_frame_publications_require_exact_frame_and_serial_and_keep_causal_owner() {
        use crate::event_trace::{PublicationReason, PublicationStage};
        let epoch = Instant::now();
        let publication = |id, frame, serial| Record::ResultPublication {
            context: Context::root(EventId(id)),
            stage: PublicationStage::UpdatedContent,
            reason: PublicationReason::Discovery,
            generation: 3,
            frame,
            serial,
            at: epoch,
        };
        let presentation = Record::Presentation {
            id: EventId(1),
            frame: 7,
            serial: 11,
            at: epoch,
            changed: true,
            rows: 2,
            bytes: 20,
            kept_body_rows: false,
        };
        let text = render_event(
            vec![
                end(1, epoch),
                presentation,
                presentation,
                publication(2, 7, 11),
                publication(3, 8, 11),
                publication(4, 7, 12),
                publication(1, 7, 11),
            ],
            sample(1, 1, 100),
        );
        assert!(text.contains("Shared frame results"));
        assert_eq!(text.matches("causal owner event 2;").count(), 1);
        assert!(text
            .contains("reason discovery; causal owner event 2; generation 3; frame 7; serial 11"));
        assert!(text.contains("Co-presented, not proof of causality for this event"));
        assert!(!text.contains("causal owner event 1;"));
        assert!(!text.contains("causal owner event 3;"));
        assert!(!text.contains("causal owner event 4;"));
        // An explicit causal link is not evidence that the events shared a flush.
        let unpresented = render_event(
            vec![
                end(1, epoch),
                publication(2, 7, 11),
                Record::Link {
                    context: Context::root(EventId(1)),
                    target: Context::root(EventId(2)),
                },
            ],
            sample(1, 1, 100),
        );
        assert!(!unpresented.contains("Shared frame results"));
    }
    #[test]
    fn mouse_evidence_keeps_raw_screen_coordinates_and_only_proven_exact_targets() {
        use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
        let mouse = MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            column: 8,
            row: 5,
            modifiers: KeyModifiers::SHIFT | KeyModifiers::META,
        };
        let records = vec![
            Record::InputMouse {
                id: EventId(1),
                mouse,
            },
            Record::PointerTarget {
                id: EventId(1),
                frame: 2,
                window: Some((7, 3)),
                serial: 17,
                region: crate::event_trace::PointerRegion::Contents,
                point_byte: None,
                action: None,
            },
            Record::PointerTarget {
                id: EventId(2),
                frame: 9999,
                window: None,
                serial: 9999,
                region: crate::event_trace::PointerRegion::PreparedAction,
                point_byte: Some(1234),
                action: Some(55),
            },
        ];
        let mut event = sample(1, 1, 100);
        event.kind = Kind::Mouse;
        let text = render_event(records.clone(), event);
        assert!(text.contains("M-S-<drag-mouse-1>"));
        assert!(text.contains("screen column 9, row 6 (one-based)"));
        assert!(text.contains("window 7, generation 3; serial 17"));
        assert!(text.contains("proven source byte unavailable; action unavailable"));
        assert!(text.contains("META"));
        assert!(!text.contains("Decoded key"));
        assert!(!text.contains("Binding sequence"));
        assert!(!text.contains("Resolved keymap"));
        assert!(!text.contains("9999"));
        assert!(!text.contains("1234"));
        let missing = render_event(
            vec![Record::InputMouse {
                id: EventId(1),
                mouse,
            }],
            event,
        );
        assert!(missing.contains("Accepted pointer target: unavailable"));
        let evicted = render_event(Vec::new(), event);
        assert!(evicted.contains("Decoded mouse: unavailable"));
        assert!(evicted.contains("Accepted pointer target: unavailable"));
        let labels = contributor_contexts(&records.into(), &WorkerPermit::for_test()).unwrap();
        assert_eq!(
            labels[&EventId(1)].mouse.as_deref(),
            Some("M-S-<drag-mouse-1>")
        );
        assert_eq!(labels[&EventId(1)].target, "contents");
        assert_eq!(labels[&EventId(2)].target, "prepared action");
        let mut other = sample(2, 2, 100);
        other.kind = Kind::Mouse;
        let proven = render_event(
            vec![Record::PointerTarget {
                id: EventId(2),
                frame: 2,
                window: None,
                serial: 3,
                region: crate::event_trace::PointerRegion::PreparedAction,
                point_byte: Some(1234),
                action: Some(55),
            }],
            other,
        );
        assert!(proven.contains("proven source byte 1234; action 55"));
    }

    #[test]
    fn input_disposition_explains_absence_without_inventing_execution_or_outcomes() {
        use crate::event_trace::InputDispositionKind as D;
        for (status, expected) in [
            (D::Prefix, "incomplete key prefix"),
            (D::UndefinedSequence, "undefined key sequence"),
            (D::Unbound, "unbound input"),
            (
                D::HandledByLegacyHandler,
                "without a retained named command",
            ),
            (D::Ignored, "input ignored"),
            (D::Deferred, "input deferred"),
            (
                D::ResolvedCommand,
                "execution metadata not recorded or no longer retained",
            ),
        ] {
            let text = render_event(
                vec![
                    Record::InputDisposition {
                        id: EventId(1),
                        status,
                        handler: Some("test-handler"),
                    },
                    Record::InputDisposition {
                        id: EventId(2),
                        status: D::HandledByLegacyHandler,
                        handler: Some("wrong-handler"),
                    },
                ],
                sample(1, 1, 100),
            );
            assert!(text.contains(expected), "{text}");
            assert!(text.contains("test-handler"));
            assert!(!text.contains("wrong-handler"));
            assert!(!text.contains("omission"));
            assert!(!text.contains("not executed"));
        }
        let text = render_event(
            vec![
                Record::InputDisposition {
                    id: EventId(1),
                    status: D::Unbound,
                    handler: None,
                },
                Record::InputDisposition {
                    id: EventId(1),
                    status: D::HandledByLegacyHandler,
                    handler: Some("palette\x1b"),
                },
            ],
            sample(1, 1, 100),
        );
        assert!(text.contains("Handled by legacy handler without a retained named command"));
        assert!(!text.contains("No named command: unbound input"));
        assert!(!text.contains('\x1b'));
        let absent = render_event(Vec::new(), sample(1, 1, 100));
        assert!(absent.contains("Command: unknown"));
        assert!(absent.contains("Input disposition: unavailable"));
        let named = render_event(
            vec![
                Record::Command {
                    context: Context::root(EventId(1)),
                    namespace: &["core"],
                    mode: None,
                    name: "actual-command",
                },
                Record::InputDisposition {
                    id: EventId(1),
                    status: D::HandledByLegacyHandler,
                    handler: Some("theme-picker"),
                },
            ],
            sample(1, 1, 100),
        );
        assert!(named.contains("Command: core/actual-command"));
        assert!(named.contains("handled by legacy handler; handler theme-picker"));
        assert!(!named.contains("without a retained named command"));
    }
    #[test]
    fn compact_identity_and_actual_command_precede_trace_and_raw_dispatch_details() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let epoch = Instant::now();
        let cx = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL);
        let cf = KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL);
        let text = render_event(
            vec![
                Record::InputKey {
                    id: EventId(1),
                    key: cf,
                },
                Record::OwnerMode {
                    id: EventId(1),
                    mode: crate::command_name::Name::core("rust-mode"),
                },
                Record::Keymap {
                    id: EventId(1),
                    kind: "global",
                    mode: None,
                    sequence_len: 2,
                },
                Record::KeySequence {
                    id: EventId(1),
                    offset: 0,
                    len: 2,
                    total: 2,
                    keys: [cx, cf, cx, cx],
                },
                Record::Command {
                    context: Context::root(EventId(1)),
                    namespace: &["core"],
                    mode: None,
                    name: "find-file",
                },
                Record::Presentation {
                    id: EventId(1),
                    frame: 1,
                    serial: 2,
                    at: epoch,
                    changed: true,
                    rows: 1,
                    bytes: 1,
                    kept_body_rows: false,
                },
            ],
            sample(1, 309, 100),
        );
        let summary = text.find("#309 · C-x C-f").unwrap();
        assert!(text.contains("core/rust-mode"));
        assert!(text.contains("Map: global"));
        let command = text.find("Command: core/find-file.").unwrap();
        let trace = text.find("Event 1; trace").unwrap();
        assert!(summary < command && command < trace);
        assert!(trace < text.find("Shared presentation attempts").unwrap());
        assert!(trace < text.find("Input and dispatch").unwrap());
        assert!(text.contains("Decoded key: C-f; code"));
        assert_eq!(text.matches("Command: core/find-file.").count(), 1);
        let evidence = DispatchEvidence {
            map: Some(("global", None, 1)),
            ..Default::default()
        };
        assert_eq!(evidence.map_label(), "global map (1 key)");
    }
    #[test]
    fn location_and_relative_latency_precede_trace_bookkeeping() {
        let epoch = Instant::now();
        let mut bytes = [0; 64];
        let path = b"/project/src/slow.rs";
        bytes[..path.len()].copy_from_slice(path);
        let text = render_event(
            vec![
                end(1, epoch),
                Record::Resource {
                    id: EventId(1),
                    role: crate::event_trace::ResourceRole::OwnerAtDispatch,
                    original_len: path.len() as u64,
                    bytes,
                    truncated: false,
                },
                attribute(
                    Context {
                        span_id: SpanId(102),
                        ..Context::root(EventId(1))
                    },
                    "ov.task.name",
                    AttributeValue::Text("entry-query"),
                ),
                span(1, 102, Phase::WorkerTask, epoch, 10, 70),
                span(1, 101, Phase::Task, epoch, 0, 75),
                Record::Milestone {
                    id: EventId(1),
                    name: Milestone::TaskComplete,
                    at: epoch + Duration::from_millis(75),
                },
                Record::ResultPublication {
                    context: Context::root(EventId(1)),
                    stage: crate::event_trace::PublicationStage::InitialContent,
                    reason: crate::event_trace::PublicationReason::Open,
                    generation: 7,
                    frame: 2,
                    serial: 18,
                    at: epoch + Duration::from_millis(80),
                },
            ],
            sample(1, 309, 100_000),
        );
        let summary = text.find("#309").unwrap();
        let location = text
            .find("Owner at dispatch: /project/src/slow.rs")
            .unwrap();
        let slow = text
            .find("Largest retained UI phase: Task / wait (75.00 ms)")
            .unwrap();
        let worker = text.find("Worker task: entry-query; 60.00 ms.").unwrap();
        let phases = text.find("UI phase coverage").unwrap();
        let milestone = text.find("From event start").unwrap();
        let publication = text
            .find("Initial content: +80.00 ms from event start")
            .unwrap();
        let bookkeeping = text.find("Trace details").unwrap();
        let trace = text.find("Event 1; trace").unwrap();
        let raw = text.find("Input and dispatch").unwrap();
        assert!(summary < location && location < slow && slow < worker && worker < phases);
        assert!(phases < milestone && milestone < publication);
        assert!(publication < bookkeeping && bookkeeping < trace && trace < raw);
        assert_eq!(
            text.matches("Owner at dispatch: /project/src/slow.rs")
                .count(),
            1
        );
        assert!(!text.contains("Resource evidence"));
    }

    #[test]
    fn nonkey_events_never_show_incidental_key_fields_or_empty_dispatch_sections() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let records = vec![
            Record::InputKey {
                id: EventId(1),
                key: KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL),
            },
            Record::Keymap {
                id: EventId(1),
                kind: "global",
                mode: None,
                sequence_len: 1,
            },
        ];
        for kind in [
            Kind::Worker,
            Kind::Timer,
            Kind::File,
            Kind::Socket,
            Kind::Resize,
            Kind::Focus,
            Kind::Paste,
        ] {
            let mut event = sample(1, 1, 100);
            event.kind = kind;
            let text = render_event(records.clone(), event);
            for absent in [
                "Decoded key",
                "Binding sequence",
                "Resolved keymap",
                "key unavailable",
                "mode unavailable",
                "Input and dispatch",
                "C-n",
            ] {
                assert!(!text.contains(absent), "{kind:?}: {text}");
            }
        }
    }

    #[test]
    fn summary_appearance_preserves_long_unicode_text_without_phone_clipping_or_backgrounds() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let evidence = DispatchEvidence {
            key: Some(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::ALT)),
            mode: Some(crate::command_name::Name::core("rust-mode")),
            map: Some(("global", None, 1)),
            ..Default::default()
        };
        let command = format!("core/{}", "界é".repeat(40));
        let rows = evidence.summary(sample(1, 309, 100), Some(&command));
        let text = rows.iter().map(|row| row.text.as_str()).collect::<String>();
        assert!(text.contains(&command));
        for row in &rows {
            assert!(unicode_width::UnicodeWidthStr::width(row.text.as_str()) <= 48);
            for face in &row.faces {
                assert!(row.text.is_char_boundary(face.start));
                assert!(row.text.is_char_boundary(face.end));
                assert!(face.start < face.end && face.end <= row.text.len());
                assert!(face.background.is_none());
            }
        }
        for face in [
            super::super::faces::STATS_TABLE_HEADER,
            super::super::faces::OUTLINE_KEYWORD,
            super::super::faces::STATS_SUMMARY,
            super::super::faces::MODELINE_FILENAME,
        ] {
            assert!(rows
                .iter()
                .any(|row| row.faces.iter().any(|span| span.face == face)));
        }
    }

    #[test]
    fn resource_labels_use_the_buffer_name_a_mode_gives_its_path() {
        let label = |path: &str, truncated: bool| {
            let mut bytes = [0; 64];
            bytes[..path.len()].copy_from_slice(path.as_bytes());
            resource_label(path.len() as u64, &bytes, truncated)
        };
        assert_eq!(
            label(crate::mode::INTERACTION_STATS_PATH, false),
            "*interaction-stats*"
        );
        assert_eq!(label(crate::mode::LOG_PATH, false), "*log*");
        assert_eq!(label("/project/README.md", false), "/project/README.md");
        // A kept suffix is not the whole path, so no mode can name it.
        assert!(label("*log*.org", true).starts_with("…*log*.org"));
    }

    #[test]
    fn cpu_labels_name_the_frequency_class_only_on_mixed_hosts() {
        let mixed = [Some(5_157_895), Some(3_289_474), None];
        assert_eq!(cpu_label(&mixed, 0), "0 (max 5.16 GHz, faster class)");
        assert_eq!(cpu_label(&mixed, 1), "1 (max 3.29 GHz, slower class)");
        assert_eq!(cpu_label(&mixed, 2), "2");
        assert_eq!(cpu_label(&mixed, 9), "9");
        assert_eq!(cpu_label(&mixed, u32::MAX), "unknown");
        let uniform = [Some(4_000_000), Some(4_000_000)];
        assert_eq!(cpu_label(&uniform, 1), "1 (max 4.00 GHz)");
        assert_eq!(cpu_label(&[], 1), "1");
    }
}
