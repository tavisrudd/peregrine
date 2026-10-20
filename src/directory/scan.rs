use super::ignore_rules::{DirectoryMatcher, FrameRef, ListedNames, Rules, Verdict};
use super::{Children, EntryKind, Facts, Limit, Limits, Node, Policy};
use crate::platform::ffi::OsStrExt;
use crate::worker::WorkerPermit;
use std::{collections::VecDeque, ffi::OsStr, ops::Range, path::Path};

/// The partial scan for the first frame reads at most this many entries of
/// one directory. A larger directory stays unlisted until the background scan
/// resumes its enumeration where the partial scan stopped.
pub(super) const FIRST_FRAME_DIRECTORY_ENTRIES: usize = 1024;

/// A visit holds at most this many entries back before matching them, to
/// learn from the listing itself which ignore files the directory has. A
/// directory that does not end within it probes for the names it has not
/// shown yet.
const LISTING_WINDOW: usize = FIRST_FRAME_DIRECTORY_ENTRIES;

/// Mutable discovery state is moved between workers without rescanning parents.
/// Ignore rules are compiled once per scan: the global and parent rules on
/// creation, then each visited directory's own files as one frame.
struct Scanner {
    facts: Facts,
    limits: Limits,
    queue: VecDeque<(usize, FrameRef)>,
    rules: Rules,
    matcher: DirectoryMatcher,
    /// A directory whose enumeration the partial scan stopped, with the
    /// accepted entries read so far held outside the published facts.
    suspended: Option<(Visit, Tail)>,
    /// The visited directory's path, reused across visits.
    path: std::path::PathBuf,
    /// Entries read before the visit's ignore rules are known, reused.
    held: Vec<Option<Listed>>,
}

/// One directory enumeration in progress.
struct Visit {
    parent: usize,
    /// The inherited frame until `resolved`, then the directory's own.
    frame: FrameRef,
    resolved: bool,
    start: usize,
    unreadable: bool,
    entries: Option<std::iter::Peekable<std::fs::ReadDir>>,
}

/// Accepted entries of a suspended visit, split off the facts arenas so the
/// published prefix holds none of them; their ranges stay valid on restore.
struct Tail {
    nodes: Vec<Node>,
    names: Vec<u8>,
    labels: String,
}

/// How far one visit got.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    /// No directory was waiting.
    Idle,
    Visited,
    /// The entry cap stopped the enumeration; the background scan resumes it.
    Suspended,
}

impl Scanner {
    fn new(
        root: &Path,
        policy: Policy,
        limits: Limits,
        permit: &WorkerPermit,
    ) -> Result<Self, String> {
        permit.check()?;
        if !root.is_dir() {
            return Err("Directory root is unavailable".to_owned());
        }
        check_limits(limits)?;
        let facts = Facts::seed(root, policy);
        let label = facts.label(0).len();
        if limits.nodes == 0 || label + std::mem::size_of::<Node>() > limits.bytes {
            return Err("Directory limits cannot hold the root".to_owned());
        }
        let rules = Rules::load(root, policy.no_ignore);
        Ok(Self {
            facts,
            limits,
            queue: VecDeque::from([(0, rules.root_frame())]),
            rules,
            matcher: DirectoryMatcher::default(),
            suspended: None,
            path: std::path::PathBuf::new(),
            held: Vec::new(),
        })
    }

    fn visit_next(&mut self, permit: &WorkerPermit) -> Result<bool, String> {
        Ok(self.visit_next_capped(None, permit)? != Step::Idle)
    }

    /// Visit the next queued directory, reading at most `cap` of its entries.
    fn visit_next_capped(
        &mut self,
        cap: Option<usize>,
        permit: &WorkerPermit,
    ) -> Result<Step, String> {
        debug_assert!(self.suspended.is_none(), "a suspended visit resumes first");
        let Some((parent, frame)) = self.queue.pop_front() else {
            return Ok(Step::Idle);
        };
        let Some(mut visit) = self.begin(parent, frame, permit)? else {
            return Ok(Step::Visited);
        };
        if !self.read(&mut visit, cap, permit)? {
            let facts = &mut self.facts;
            // Accepted entries pack their name and label in order, so the
            // first one's offsets start the visit's share of each arena.
            let (names, labels) = facts.nodes[visit.start..]
                .first()
                .map_or((facts.names.len(), facts.labels.len()), |node| {
                    (node.name().start, node.label().start)
                });
            let tail = Tail {
                nodes: facts.nodes.split_off(visit.start),
                names: facts.names.split_off(names),
                labels: facts.labels.split_off(labels),
            };
            self.suspended = Some((visit, tail));
            return Ok(Step::Suspended);
        }
        self.end(visit);
        Ok(Step::Visited)
    }

    /// Finish a suspended enumeration exactly as an uncapped visit would have.
    fn resume(&mut self, permit: &WorkerPermit) -> Result<(), String> {
        let Some((mut visit, tail)) = self.suspended.take() else {
            return Ok(());
        };
        self.facts.nodes.extend(tail.nodes);
        self.facts.names.extend_from_slice(&tail.names);
        self.facts.labels.push_str(&tail.labels);
        if self.read(&mut visit, None, permit)? {
            self.end(visit);
        }
        Ok(())
    }

    /// Open one directory and its ignore rules; `None` when the depth limit
    /// ends discovery instead.
    fn begin(
        &mut self,
        parent: usize,
        frame: FrameRef,
        permit: &WorkerPermit,
    ) -> Result<Option<Visit>, String> {
        let Self {
            facts,
            limits,
            queue,
            rules,
            matcher,
            path,
            ..
        } = self;
        permit.check()?;
        if facts.nodes[parent].depth() >= limits.depth {
            facts.nodes[parent].state = Children::DepthLimited;
            for (entry, _) in queue.drain(..) {
                permit.check()?;
                facts.nodes[entry].state = Children::DepthLimited;
            }
            facts.limit = Some(Limit::Depth);
            return Ok(None);
        }
        facts.write_path(parent, path);
        // Errors in an ancestor's ignore files were reported on every visit
        // below them by the walker this replaces.
        let mut unreadable = rules.inherited_error(frame);
        let entries = match std::fs::read_dir(&*path) {
            Ok(entries) => Some(entries.peekable()),
            Err(_) => {
                unreadable = true;
                None
            }
        };
        // Without ignore rules, or without entries whose matching they could
        // decide, the directory's frame is the inherited one.
        let resolved = !rules.enabled() || entries.is_none();
        if resolved {
            matcher.prepare(rules, frame, path, &facts.root);
        }
        Ok(Some(Visit {
            parent,
            frame,
            resolved,
            start: facts.nodes.len(),
            unreadable,
            entries,
        }))
    }

    /// Read entries until the directory ends, a limit stops discovery or
    /// `cap` entries were read; false means the cap stopped it first.
    fn read(
        &mut self,
        visit: &mut Visit,
        cap: Option<usize>,
        permit: &WorkerPermit,
    ) -> Result<bool, String> {
        let Self {
            facts,
            limits,
            rules,
            matcher,
            path,
            held,
            ..
        } = self;
        let Visit {
            parent,
            frame,
            resolved,
            unreadable,
            entries: slot,
            ..
        } = visit;
        let Some(entries) = slot.as_mut() else {
            return Ok(true);
        };
        let mut read = 0;
        if !*resolved {
            // Hold back up to one window of entries, never more than the cap
            // admits (the cap is checked after each entry, so at least one).
            let window = cap.map_or(LISTING_WINDOW, |cap| cap.clamp(1, LISTING_WINDOW));
            hold_and_resolve(
                entries,
                window,
                held,
                rules,
                matcher,
                frame,
                path,
                &facts.root,
                permit,
            )?;
            *resolved = true;
            let mut stopped = false;
            // Dropping the drain discards whatever a limit left unmatched.
            for entry in held.drain(..) {
                if permit.cancelled() || read % 64 == 0 {
                    permit.check()?;
                }
                read += 1;
                if !accept(facts, *limits, rules, matcher, *parent, unreadable, entry) {
                    stopped = true;
                    break;
                }
            }
            if stopped {
                *slot = None;
                return Ok(true);
            }
            if cap.is_some_and(|cap| read >= cap) && entries.peek().is_some() {
                return Ok(false);
            }
        }
        while let Some(entry) = entries.next() {
            // Cancellation is one atomic load; the deadline needs the clock,
            // so it is read once per 64 entries.
            if permit.cancelled() || read % 64 == 0 {
                permit.check()?;
            }
            read += 1;
            let entry = entry
                .ok()
                .and_then(|entry| Some((entry.file_name(), entry.file_type().ok()?)));
            if !accept(facts, *limits, rules, matcher, *parent, unreadable, entry) {
                break;
            }
            // Peeking reads the next entry only to learn whether one is left;
            // it stays in the iterator for the resumed enumeration.
            if cap.is_some_and(|cap| read >= cap) && entries.peek().is_some() {
                return Ok(false);
            }
        }
        *slot = None;
        Ok(true)
    }

    /// Record whether `directory` shows any entry without listing it: an
    /// empty directory is complete, any other stays pending with no children
    /// read, and so shows folded. Matching stops at the first shown entry.
    fn probe(
        &mut self,
        directory: usize,
        frame: FrameRef,
        permit: &WorkerPermit,
    ) -> Result<(), String> {
        let Some(mut visit) = self.begin(directory, frame, permit)? else {
            return Ok(());
        };
        let shown = self.probe_read(&mut visit, permit)?;
        let Self { facts, .. } = self;
        let start = facts.nodes.len();
        facts.nodes[directory].set_children(start..start);
        facts.nodes[directory].state = if shown {
            Children::Pending
        } else if visit.unreadable {
            facts.unreadable_directories += 1;
            Children::Unreadable
        } else {
            Children::Complete
        };
        Ok(())
    }

    /// Whether the opened directory shows at least one entry.
    fn probe_read(&mut self, visit: &mut Visit, permit: &WorkerPermit) -> Result<bool, String> {
        let Self {
            facts,
            rules,
            matcher,
            path,
            held,
            ..
        } = self;
        let Some(entries) = visit.entries.as_mut() else {
            return Ok(false);
        };
        let policy = facts.policy;
        let mut read = 0;
        if !visit.resolved {
            hold_and_resolve(
                entries,
                LISTING_WINDOW,
                held,
                rules,
                matcher,
                &mut visit.frame,
                path,
                &facts.root,
                permit,
            )?;
            visit.resolved = true;
            for entry in held.drain(..) {
                if permit.cancelled() || read % 64 == 0 {
                    permit.check()?;
                }
                read += 1;
                match entry {
                    Some((name, file_type)) => {
                        if classify(policy, rules, matcher, &name, file_type).is_some() {
                            return Ok(true);
                        }
                    }
                    None => visit.unreadable = true,
                }
            }
        }
        for entry in entries.by_ref() {
            if permit.cancelled() || read % 64 == 0 {
                permit.check()?;
            }
            read += 1;
            match entry
                .ok()
                .and_then(|entry| Some((entry.file_name(), entry.file_type().ok()?)))
            {
                Some((name, file_type)) => {
                    if classify(policy, rules, matcher, &name, file_type).is_some() {
                        return Ok(true);
                    }
                }
                None => visit.unreadable = true,
            }
        }
        Ok(false)
    }

    /// Sort and publish one finished enumeration and queue its directories.
    fn end(&mut self, visit: Visit) {
        let Self { facts, queue, .. } = self;
        let Visit {
            parent,
            frame,
            start,
            unreadable,
            ..
        } = visit;
        let end = facts.nodes.len();
        sort_children(&mut facts.nodes[start..end], &facts.names);
        facts.nodes[parent].set_children(start..end);
        if unreadable {
            facts.unreadable_directories += 1;
        }
        facts.nodes[parent].state = if facts.limit.is_some() {
            Children::Pending
        } else if unreadable {
            Children::Unreadable
        } else {
            Children::Complete
        };
        if facts.limit.is_some() {
            queue.clear();
            return;
        }
        queue.extend(
            (start..end)
                .filter(|entry| facts.is_dir(*entry))
                .map(|entry| (entry, frame)),
        );
    }

    fn finish(mut self, permit: &WorkerPermit) -> Result<Facts, String> {
        self.resume(permit)?;
        while self.visit_next(permit)? {}
        self.facts.discovery_complete = true;
        Ok(self.facts)
    }
}

/// One directory entry's name and type.
type Listed = (std::ffi::OsString, std::fs::FileType);

/// Read up to `window` entries into `held` and let the listing say which
/// ignore files the directory has, then enter its frame and prepare the
/// matcher for it.
#[allow(clippy::too_many_arguments)] // The split borrows of one scanner visit.
fn hold_and_resolve(
    entries: &mut std::iter::Peekable<std::fs::ReadDir>,
    window: usize,
    held: &mut Vec<Option<Listed>>,
    rules: &mut Rules,
    matcher: &mut DirectoryMatcher,
    frame: &mut FrameRef,
    path: &Path,
    root: &Path,
    permit: &WorkerPermit,
) -> Result<(), String> {
    let mut listed = ListedNames::unknown();
    let mut readable = true;
    held.clear();
    while held.len() < window {
        let Some(entry) = entries.next() else {
            break;
        };
        if permit.cancelled() || held.len().is_multiple_of(64) {
            permit.check()?;
        }
        let entry = match entry {
            Ok(entry) => {
                let name = entry.file_name();
                listed.note(&name);
                entry.file_type().ok().map(|file_type| (name, file_type))
            }
            Err(_) => {
                readable = false;
                None
            }
        };
        held.push(entry);
    }
    if readable && entries.peek().is_none() {
        listed.set_complete();
    }
    *frame = rules.enter(path, *frame, &listed);
    matcher.prepare(rules, *frame, path, root);
    Ok(())
}

/// The kind of a directory entry the listing shows, or `None` when ignore
/// rules, the hidden-name policy or the generated-path exclusions hide it.
fn classify(
    policy: Policy,
    rules: &Rules,
    matcher: &mut DirectoryMatcher,
    name: &OsStr,
    file_type: std::fs::FileType,
) -> Option<EntryKind> {
    let kind = if file_type.is_symlink() {
        EntryKind::Symlink
    } else if file_type.is_dir() {
        EntryKind::Directory
    } else if file_type.is_file() {
        EntryKind::File
    } else {
        EntryKind::Other
    };
    let shown = match matcher.matched(rules, name, kind == EntryKind::Directory) {
        Verdict::Ignore => false,
        Verdict::None => policy.hidden || !name.as_bytes().starts_with(b"."),
        Verdict::Whitelist => true,
    };
    // Generated directories and binary extensions are always excluded,
    // just as in paths::file_listing_command, even with ignores off.
    let excluded = if kind == EntryKind::Directory {
        crate::paths::JUNK_DIRECTORIES
            .iter()
            .any(|excluded| name == OsStr::new(excluded))
    } else {
        crate::mode::excluded_listing_path(Path::new(name))
    };
    (shown && !excluded).then_some(kind)
}

/// Match one directory entry and record it under `parent` when it is shown;
/// false when a node or byte limit stops discovery instead. `None` is an
/// entry the enumeration or its type could not read.
fn accept(
    facts: &mut Facts,
    limits: Limits,
    rules: &Rules,
    matcher: &mut DirectoryMatcher,
    parent: usize,
    unreadable: &mut bool,
    entry: Option<Listed>,
) -> bool {
    let Some((name, file_type)) = entry else {
        *unreadable = true;
        return true;
    };
    let name = name.as_os_str();
    let Some(kind) = classify(facts.policy, rules, matcher, name, file_type) else {
        return true;
    };
    if facts.nodes.len() >= limits.nodes {
        facts.limit = Some(Limit::Nodes);
        return false;
    }
    let used = facts.names.len()
        + facts.labels.len()
        + (facts.nodes.len() + 1) * std::mem::size_of::<Node>();
    let Some((name, label)) = pack_name(
        &mut facts.names,
        &mut facts.labels,
        name,
        limits.bytes.saturating_sub(used),
    ) else {
        facts.limit = Some(Limit::Bytes);
        return false;
    };
    let state = if kind == EntryKind::Directory {
        Children::Pending
    } else {
        Children::Complete
    };
    let depth = facts.nodes[parent].depth() + 1;
    facts
        .nodes
        .push(Node::new(Some(parent), name, label, kind, state, depth));
    true
}

pub(super) fn scan(
    root: &Path,
    policy: Policy,
    limits: Limits,
    permit: &WorkerPermit,
) -> Result<Facts, String> {
    Scanner::new(root, policy, limits, permit)?.finish(permit)
}

/// How many rows fewer than its load height a preview scan also serves.
pub(super) const PREVIEW_ROW_SLACK: usize = 4;

/// The scan behind a directory preview of `rows` rows: breadth first within
/// `limits`, like [`scan`], but reading only what an empty-query summary of
/// that height shows ([`super::summary::PreviewPlan`]). Directories the
/// summary does not show stay unread, and shown ones that get no child shown
/// are only probed for one shown entry. The summary's rows at `rows` and at
/// up to [`PREVIEW_ROW_SLACK`] rows fewer, which covers a window's chrome
/// below the screen height it is loaded for, equal those of a complete scan
/// within the same limits; the facts record those heights when anything was
/// left unread, so a window of another height scans again.
pub(super) fn scan_preview(
    root: &Path,
    policy: Policy,
    limits: Limits,
    rows: usize,
    permit: &WorkerPermit,
) -> Result<Facts, String> {
    use super::summary::{PreviewPlan, PreviewRead};
    let mut scanner = Scanner::new(root, policy, limits, permit)?;
    scanner.visit_next(permit)?;
    let rows = rows.max(1);
    let heights = rows.saturating_sub(PREVIEW_ROW_SLACK).max(1)..=rows;
    let mut bounded = false;
    while let Some(&(first, _)) = scanner.queue.front() {
        if scanner.facts.nodes[first].depth() >= limits.depth {
            // The depth limit marks the whole frontier, as in a full scan.
            scanner.visit_next(permit)?;
            break;
        }
        let mut plan = PreviewPlan::level(&scanner.facts, heights.clone(), permit)?;
        let frontier = std::mem::take(&mut scanner.queue);
        for (directory, frame) in frontier {
            match plan.decide(directory) {
                PreviewRead::Skip => bounded = true,
                PreviewRead::List => {
                    // Listing queues the directory's own subdirectories
                    // behind the rest of the frontier: the next depth.
                    scanner.queue.push_front((directory, frame));
                    scanner.visit_next(permit)?;
                    if scanner.facts.limit.is_some() {
                        break;
                    }
                    plan.listed(&scanner.facts, directory);
                }
                PreviewRead::Probe => {
                    bounded = true;
                    scanner.probe(directory, frame, permit)?;
                }
            }
        }
        if scanner.facts.limit.is_some() {
            break;
        }
    }
    let mut facts = scanner.facts;
    facts.discovery_complete = true;
    // A node or byte limit stops wherever this height's reads reached it.
    bounded |= matches!(facts.limit, Some(Limit::Nodes | Limit::Bytes));
    if bounded {
        facts.rows = Some(heights);
        facts.limit.get_or_insert(Limit::Rows);
    }
    Ok(facts)
}

/// Check once per scan that every value a [`Node`] narrows stays in range.
///
/// The byte budget charges names, labels and node records together, so each
/// arena offset is at most `limits.bytes`; node indexes stay below
/// `limits.nodes`, and depths are at most `limits.depth`. The defaults sit far
/// inside: 8 MiB is 8,388,608 bytes against `u32::MAX` (4,294,967,295), a
/// headroom of 512 times; 50,000 nodes against `u32::MAX - 1` usable indexes
/// (`u32::MAX` marks the root's missing parent); depth 128 against
/// `u16::MAX`. Limits past those bounds are refused rather than clamped, so
/// no caller silently gets a smaller scan than it asked for.
pub(super) fn check_limits(limits: Limits) -> Result<(), String> {
    if limits.bytes > u32::MAX as usize
        || limits.nodes >= super::NO_PARENT as usize
        || limits.depth > usize::from(u16::MAX)
    {
        return Err("Directory limits exceed the packed node record".to_owned());
    }
    Ok(())
}

/// Copy raw identity and safe display text into their packed arenas. Clean UTF-8
/// borrows through both decoding and sanitation, allocating only arena growth.
pub(super) fn pack_name(
    names: &mut Vec<u8>,
    labels: &mut String,
    name: &OsStr,
    available: usize,
) -> Option<(Range<usize>, Range<usize>)> {
    let raw = name.as_bytes();
    let decoded = name.to_string_lossy();
    let label = ov_text::sanitize_label(&decoded);
    if raw.len().saturating_add(label.len()) > available {
        return None;
    }
    let name_start = names.len();
    let label_start = labels.len();
    names.extend_from_slice(raw);
    labels.push_str(&label);
    Some((name_start..names.len(), label_start..labels.len()))
}

pub(super) fn sort_children(nodes: &mut [Node], names: &[u8]) {
    nodes.sort_unstable_by(|a, b| {
        let left = &names[a.name()];
        let right = &names[b.name()];
        cmp_folded(left, right)
            .then_with(|| left.cmp(right))
            // Packed, nonempty filenames have unique increasing offsets. This
            // preserves the old stable insertion order even if a changing
            // directory enumeration repeats a raw filename.
            .then_with(|| a.name.start.cmp(&b.name.start))
    });
}

/// Byte order with ASCII letters folded to lowercase, as comparing
/// `to_ascii_lowercase` bytes would give, eight bytes at a time.
fn cmp_folded(left: &[u8], right: &[u8]) -> std::cmp::Ordering {
    let whole = left.len().min(right.len()) / 8 * 8;
    let (left_words, _) = left[..whole].as_chunks::<8>();
    let (right_words, _) = right[..whole].as_chunks::<8>();
    for (a, b) in left_words.iter().zip(right_words) {
        let a = fold8(u64::from_be_bytes(*a));
        let b = fold8(u64::from_be_bytes(*b));
        if a != b {
            return a.cmp(&b);
        }
    }
    left[whole..]
        .iter()
        .map(u8::to_ascii_lowercase)
        .cmp(right[whole..].iter().map(u8::to_ascii_lowercase))
}

/// Lowercase the ASCII capitals among eight bytes. Each lane holds at most
/// 0x7f before an addition of at most 0x3f, so no carry crosses lanes.
fn fold8(bytes: u64) -> u64 {
    const ONES: u64 = 0x0101_0101_0101_0101;
    const HIGH: u64 = 0x8080_8080_8080_8080;
    let low = bytes & !HIGH;
    let at_least_a = low + ONES * (0x80 - u64::from(b'A'));
    let past_z = low + ONES * (0x80 - u64::from(b'Z') - 1);
    let capitals = at_least_a & !past_z & !bytes & HIGH;
    bytes | (capitals >> 2)
}

/// The scan after its root enumeration, which a launcher starts before the
/// viewport's enumeration budget is known.
pub(super) struct StartedScan {
    scanner: Scanner,
    more: bool,
    cap: usize,
}

/// Resolve the root and enumerate it: the first step of every navigation load.
pub(super) fn start_navigation(
    root: &Path,
    policy: Policy,
    limits: Limits,
    permit: &WorkerPermit,
) -> Result<StartedScan, String> {
    start_navigation_capped(root, policy, limits, FIRST_FRAME_DIRECTORY_ENTRIES, permit)
}

fn start_navigation_capped(
    root: &Path,
    policy: Policy,
    limits: Limits,
    cap: usize,
    permit: &WorkerPermit,
) -> Result<StartedScan, String> {
    // Stages name the startup listing's phases for the interaction trace; each
    // covers whole directory enumerations, so none is recorded per entry.
    let _root_stage = crate::event_trace::stage("directory root read");
    let mut scanner = Scanner::new(root, policy, limits, permit)?;
    let step = scanner.visit_next_capped(Some(cap), permit)?;
    Ok(StartedScan {
        scanner,
        more: step == Step::Visited,
        cap,
    })
}

impl StartedScan {
    /// Admit one immutable prefix after whole-directory enumerations, retaining
    /// the original traversal for completion. The node threshold is checked
    /// between directories so accepted children stay sorted and form
    /// contiguous ranges.
    pub(super) fn finish(
        self,
        budget: usize,
        permit: &WorkerPermit,
    ) -> Result<crate::tui::entry_view::EntryLoad, String> {
        use crate::event_trace::{self as trace, AttributeValue};
        use crate::{tui::entry_view::OwnedSnapshot, worker::WorkerJob};
        use std::sync::Arc;
        let Self {
            mut scanner,
            mut more,
            cap,
        } = self;
        let prefix_stage = trace::stage("directory prefix scan");
        let mut attempts = 1;
        let mut enumerations = usize::from(more);
        // Read only directories the first frame lists children of; the rest
        // show folded until the background traversal reaches them.
        let mut plan = super::summary::FirstFramePlan::new(budget);
        while more && attempts < budget.max(1) && scanner.facts.len() < 4096 {
            let Some(&(directory, _)) = scanner.queue.front() else {
                break;
            };
            if !plan.admits(&scanner.facts, directory, permit)? {
                break;
            }
            let step = scanner.visit_next_capped(Some(cap), permit)?;
            more = step == Step::Visited && plan.read(&scanner.facts, directory);
            attempts += 1;
            enumerations += usize::from(step != Step::Idle);
        }
        trace::attribute(
            "ov.directory.suspended",
            AttributeValue::U64(u64::from(scanner.suspended.is_some())),
        );
        trace::attribute(
            "ov.directory.enumerations",
            AttributeValue::U64(enumerations as u64),
        );
        trace::attribute(
            "ov.directory.nodes",
            AttributeValue::U64(scanner.facts.len() as u64),
        );
        drop(prefix_stage);
        if scanner.queue.is_empty() && scanner.suspended.is_none() {
            scanner.facts.discovery_complete = true;
            return Ok(crate::tui::entry_view::EntryLoad {
                snapshot: Arc::new(scanner.facts),
                discovery: None,
            });
        }
        // The prefix moves into the published snapshot; the traversal copies it
        // back on its own worker, off the first frame's path.
        let snapshot = Arc::new(std::mem::take(&mut scanner.facts));
        let published = Arc::clone(&snapshot);
        // The rest of the traversal is follow-up work: its task span outlives the
        // interaction that started it and is not one of its foreground barriers.
        let discovery = WorkerJob::spawn_waking("entry-discovery", move |permit| {
            let copy_stage = trace::stage("directory prefix copy");
            scanner.facts = Facts::clone(&published);
            drop(published);
            drop(copy_stage);
            let facts = scanner.finish(permit)?;
            trace::attribute(
                "ov.directory.nodes",
                AttributeValue::U64(facts.len() as u64),
            );
            Ok(OwnedSnapshot::new(Arc::new(facts)))
        });
        Ok(crate::tui::entry_view::EntryLoad {
            snapshot,
            discovery: Some(discovery),
        })
    }
}

pub(super) fn scan_navigation(
    root: &Path,
    policy: Policy,
    limits: Limits,
    budget: usize,
    permit: &WorkerPermit,
) -> Result<crate::tui::entry_view::EntryLoad, String> {
    start_navigation(root, policy, limits, permit)?.finish(budget, permit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ignore::WalkBuilder;

    #[test]
    fn limits_past_the_packed_node_record_are_refused() {
        assert!(check_limits(Limits::default()).is_ok());
        let largest = Limits {
            nodes: u32::MAX as usize - 1,
            bytes: u32::MAX as usize,
            depth: usize::from(u16::MAX),
        };
        assert!(check_limits(largest).is_ok());
        let tree = super::super::tests::Tree::new();
        tree.file("a.rs");
        for limits in [
            Limits {
                bytes: u32::MAX as usize + 1,
                ..largest
            },
            Limits {
                nodes: u32::MAX as usize,
                ..largest
            },
            Limits {
                depth: usize::from(u16::MAX) + 1,
                ..largest
            },
        ] {
            let error = scan(
                &tree.0,
                Policy::default(),
                limits,
                &WorkerPermit::for_test(),
            )
            .err()
            .unwrap();
            assert_eq!(error, "Directory limits exceed the packed node record");
        }
    }

    /// The scan this module used to run, one `ignore` walker per directory,
    /// kept as the reference for ignore-rule parity.
    fn walker_scan(root: &Path, policy: Policy, limits: Limits) -> Facts {
        let mut facts = Facts::seed(root, policy);
        let mut queue = VecDeque::from([0]);
        while let Some(parent) = queue.pop_front() {
            if facts.nodes[parent].depth() >= limits.depth {
                facts.nodes[parent].state = Children::DepthLimited;
                for entry in queue.drain(..) {
                    facts.nodes[entry].state = Children::DepthLimited;
                }
                facts.limit = Some(Limit::Depth);
                break;
            }
            let path = facts.path(parent);
            let mut builder = WalkBuilder::new(&path);
            builder
                .max_depth(Some(1))
                .follow_links(false)
                .hidden(!policy.hidden)
                .ignore(!policy.no_ignore)
                .git_ignore(!policy.no_ignore)
                .git_global(!policy.no_ignore)
                .git_exclude(!policy.no_ignore);
            let start = facts.nodes.len();
            let mut unreadable = false;
            for entry in builder.build() {
                let Ok(entry) = entry else {
                    unreadable = true;
                    continue;
                };
                if entry.depth() == 0 {
                    continue;
                }
                let file_type = entry.file_type().unwrap();
                let name = entry.file_name();
                let kind = if file_type.is_symlink() {
                    EntryKind::Symlink
                } else if file_type.is_dir() {
                    EntryKind::Directory
                } else if file_type.is_file() {
                    EntryKind::File
                } else {
                    EntryKind::Other
                };
                if kind == EntryKind::Directory
                    && crate::paths::JUNK_DIRECTORIES
                        .iter()
                        .any(|excluded| name == OsStr::new(excluded))
                {
                    continue;
                }
                if kind != EntryKind::Directory && crate::mode::excluded_listing_path(entry.path())
                {
                    continue;
                }
                if facts.nodes.len() >= limits.nodes {
                    facts.limit = Some(Limit::Nodes);
                    break;
                }
                let used = facts.names.len()
                    + facts.labels.len()
                    + (facts.nodes.len() + 1) * std::mem::size_of::<Node>();
                let Some((name, label)) = pack_name(
                    &mut facts.names,
                    &mut facts.labels,
                    name,
                    limits.bytes.saturating_sub(used),
                ) else {
                    facts.limit = Some(Limit::Bytes);
                    break;
                };
                let state = if kind == EntryKind::Directory {
                    Children::Pending
                } else {
                    Children::Complete
                };
                let depth = facts.nodes[parent].depth() + 1;
                facts
                    .nodes
                    .push(Node::new(Some(parent), name, label, kind, state, depth));
            }
            let end = facts.nodes.len();
            sort_children(&mut facts.nodes[start..end], &facts.names);
            facts.nodes[parent].set_children(start..end);
            if unreadable {
                facts.unreadable_directories += 1;
            }
            facts.nodes[parent].state = if facts.limit.is_some() {
                Children::Pending
            } else if unreadable {
                Children::Unreadable
            } else {
                Children::Complete
            };
            if facts.limit.is_some() {
                break;
            }
            queue.extend((start..end).filter(|entry| facts.is_dir(*entry)));
        }
        facts.discovery_complete = true;
        facts
    }

    fn paths(facts: &Facts) -> Vec<String> {
        (1..facts.len())
            .map(|entry| facts.relative_label(entry))
            .collect()
    }

    #[test]
    fn compiled_ignore_rules_match_the_per_directory_walker() {
        let tree = super::super::tests::Tree::new();
        let write = |path: &str, text: &str| {
            let path = tree.0.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        // Rules above the scan root: an ignore file outside the repository,
        // the repository's own ignore files and its exclude file.
        write("outer/.ignore", "outer-ignored.org\n!kept-by-ignore.log\n");
        write("outer/repo/.git/info/exclude", "excluded-*.org\n");
        write(
            "outer/repo/.gitignore",
            "*.log\n/build/\nsub/anchored/*.org\n!important.log\n",
        );
        for file in [
            "a.org",
            "b.log",
            "important.log",
            "kept-by-ignore.log",
            "outer-ignored.org",
            "excluded-1.org",
            ".hidden.org",
            ".shown",
            "local-x.org",
            "picture.png",
            "build/x.org",
            "anchored/gone.org",
            "anchored/kept.md",
            "child/local-y.org",
            "child/b2.log",
            "child/b3.log",
            "child/grand/local-z.org",
            "inner/c.log",
            "inner/local-w.org",
            "__pycache__/x.org",
            ".dot-dir/y.org",
        ] {
            write(&format!("outer/repo/sub/{file}"), "text");
        }
        write("outer/repo/sub/.gitignore", "local-*\n!.shown\n");
        write("outer/repo/sub/child/.ignore", "!local-y.org\n");
        write("outer/repo/sub/child/.gitignore", "!b2.log\n");
        // A nested repository ends the parent repository's Git rules.
        std::fs::create_dir_all(tree.0.join("outer/repo/sub/inner/.git")).unwrap();
        std::os::unix::fs::symlink(tree.0.join("outer/repo/sub"), tree.0.join("sub-link")).unwrap();
        let permit = WorkerPermit::for_test();
        for root in [tree.0.join("outer/repo/sub"), tree.0.join("sub-link")] {
            for (hidden, no_ignore) in [(false, false), (true, false), (false, true), (true, true)]
            {
                let policy = Policy { hidden, no_ignore };
                let expected = walker_scan(&root, policy, Limits::default());
                let actual = scan(&root, policy, Limits::default(), &permit).unwrap();
                assert_eq!(paths(&actual), paths(&expected), "{root:?} {policy:?}");
                assert_eq!(
                    actual.unreadable_directories, expected.unreadable_directories,
                    "{root:?} {policy:?}"
                );
                assert!(
                    actual.same_discovery(&expected, &permit).unwrap(),
                    "{root:?} {policy:?}"
                );
            }
            let facts = scan(&root, Policy::default(), Limits::default(), &permit).unwrap();
            let listed = paths(&facts);
            for shown in [
                "a.org",
                "important.log",
                "kept-by-ignore.log",
                ".shown",
                "build/x.org",
                "anchored/kept.md",
                "child/local-y.org",
                "child/b2.log",
                "inner/c.log",
                "inner/local-w.org",
            ] {
                assert!(
                    listed.iter().any(|path| path == shown),
                    "{shown}: {listed:?}"
                );
            }
            for hidden in [
                "b.log",
                "outer-ignored.org",
                "excluded-1.org",
                ".hidden.org",
                "local-x.org",
                "picture.png",
                "anchored/gone.org",
                "child/b3.log",
                "child/grand/local-z.org",
                "__pycache__",
            ] {
                assert!(
                    !listed.iter().any(|path| path == hidden),
                    "{hidden}: {listed:?}"
                );
            }
            assert_eq!(facts.unreadable_directories, 0, "{listed:?}");
        }
    }

    /// Ignore files and repository markers found through the directory's own
    /// listing give the walker's results: `.jj` roots, a dangling `.git` link
    /// that is no repository, a differently cased name that is no ignore file,
    /// nested `.ignore` over `.gitignore`, and a directory larger than the
    /// listing window, also when a capped first frame suspends it.
    #[test]
    fn listed_ignore_files_match_the_per_directory_walker() {
        let tree = super::super::tests::Tree::new();
        let write = |path: &str, text: &str| {
            let path = tree.0.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        std::fs::create_dir_all(tree.0.join("jj/.jj")).unwrap();
        write("jj/.gitignore", "*.log\n");
        write("jj/sub/.ignore", "!keep.log\n");
        write("jj/sub/.GITIGNORE", "*.org\n");
        for file in ["jj/a.org", "jj/a.log", "jj/sub/keep.log", "jj/sub/drop.log"] {
            write(file, "text");
        }
        write("jj/sub/x.org", "text");
        write("plain/.gitignore", "*.org\n");
        write("plain/p.org", "text");
        std::os::unix::fs::symlink(tree.0.join("missing"), tree.0.join("plain/.git")).unwrap();
        std::fs::create_dir_all(tree.0.join("git/.git")).unwrap();
        for index in 0..LISTING_WINDOW + 40 {
            write(&format!("git/wide/w-{index:04}.org"), "text");
        }
        write("git/wide/.gitignore", "w-1*.org\n");
        write("git/wide/deeper/.ignore", "*.md\n");
        write("git/wide/deeper/d.md", "text");
        write("git/wide/deeper/d.org", "text");
        let permit = WorkerPermit::for_test();
        for (hidden, no_ignore) in [(false, false), (true, false), (false, true)] {
            let policy = Policy { hidden, no_ignore };
            let expected = walker_scan(&tree.0, policy, Limits::default());
            let actual = scan(&tree.0, policy, Limits::default(), &permit).unwrap();
            assert_eq!(paths(&actual), paths(&expected), "{policy:?}");
            assert!(
                actual.same_discovery(&expected, &permit).unwrap(),
                "{policy:?}"
            );
        }
        let listed = paths(&scan(&tree.0, Policy::default(), Limits::default(), &permit).unwrap());
        for shown in ["jj/a.org", "jj/sub/keep.log", "jj/sub/x.org", "plain/p.org"] {
            assert!(listed.iter().any(|path| path == shown), "{shown}");
        }
        for hidden in ["jj/a.log", "jj/sub/drop.log", "git/wide/w-1000.org"] {
            assert!(!listed.iter().any(|path| path == hidden), "{hidden}");
        }
        assert!(listed.iter().any(|path| path == "git/wide/w-0999.org"));
        assert!(listed.iter().any(|path| path == "git/wide/deeper/d.org"));
        assert!(!listed.iter().any(|path| path == "git/wide/deeper/d.md"));
        // A cap below the wide directory's size suspends its enumeration
        // before the listing shows whether `.gitignore` is in it.
        let root = tree.0.join("git");
        let full = walker_scan(&root, Policy::default(), Limits::default());
        for cap in [1, 5, LISTING_WINDOW, LISTING_WINDOW + 40] {
            let load =
                start_navigation_capped(&root, Policy::default(), Limits::default(), cap, &permit)
                    .unwrap()
                    .finish(30, &permit)
                    .unwrap();
            assert!(wait(load).same_entries(&full, &permit).unwrap(), "{cap}");
            let mut scanner = Scanner::new(
                &root.join("wide"),
                Policy::default(),
                Limits::default(),
                &permit,
            )
            .unwrap();
            let entries = std::fs::read_dir(root.join("wide")).unwrap().count();
            assert_eq!(
                scanner.visit_next_capped(Some(cap), &permit).unwrap(),
                if cap < entries {
                    Step::Suspended
                } else {
                    Step::Visited
                },
                "{cap}"
            );
            let expected = walker_scan(&root.join("wide"), Policy::default(), Limits::default());
            assert!(scanner
                .finish(&permit)
                .unwrap()
                .same_discovery(&expected, &permit)
                .unwrap());
        }
    }

    /// Git skips a malformed glob and applies the file's other lines, so the
    /// directories below it stay readable. The `ignore` walker this scanner
    /// replaced marked them unreadable.
    #[test]
    fn malformed_ignore_line_is_skipped_and_other_rules_still_apply() {
        let tree = super::super::tests::Tree::new();
        let write = |path: &str, text: &str| {
            let path = tree.0.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        std::fs::create_dir_all(tree.0.join(".git")).unwrap();
        // A rule before the bad line, the bad lines, a rule after them and a
        // negation that follows.
        write(".gitignore", "*.log\n[abc\nx{y\nlocal-*\n!important.log\n");
        for file in [
            "a.log",
            "important.log",
            "local-x.org",
            "keep.org",
            "sub/kid/f.org",
            "sub/kid/g.log",
            "sub/kid/local-y.org",
        ] {
            write(file, "text");
        }
        write("sub/.gitignore", "{broken\n*.tmp\n");
        write("sub/kid/z.tmp", "text");
        let permit = WorkerPermit::for_test();
        let facts = scan(&tree.0, Policy::default(), Limits::default(), &permit).unwrap();
        let listed = paths(&facts);
        for shown in ["keep.org", "important.log", "sub/kid/f.org"] {
            assert!(
                listed.iter().any(|path| path == shown),
                "{shown}: {listed:?}"
            );
        }
        for hidden in [
            "a.log",
            "local-x.org",
            "sub/kid/g.log",
            "sub/kid/local-y.org",
            "sub/kid/z.tmp",
        ] {
            assert!(
                !listed.iter().any(|path| path == hidden),
                "{hidden}: {listed:?}"
            );
        }
        assert_eq!(facts.unreadable_directories, 0, "{listed:?}");
        assert!(facts.discovery_complete);
        assert!(!facts.partial(), "{listed:?}");
    }

    /// Parity on a real checkout: `OV_DIRECTORY_PARITY_ROOT=DIR cargo test
    /// --release walker_parity_on_a_real_tree -- --ignored`.
    #[test]
    #[ignore]
    fn walker_parity_on_a_real_tree() {
        let root = std::path::PathBuf::from(std::env::var_os("OV_DIRECTORY_PARITY_ROOT").unwrap());
        let permit = WorkerPermit::for_test();
        for hidden in [false, true] {
            let policy = Policy {
                hidden,
                no_ignore: false,
            };
            let expected = walker_scan(&root, policy, Limits::default());
            let actual = scan(&root, policy, Limits::default(), &permit).unwrap();
            assert!(actual.same_discovery(&expected, &permit).unwrap());
            println!("{root:?} hidden={hidden}: {} nodes", actual.len());
        }
    }

    #[test]
    fn resumed_scanner_does_not_enumerate_finished_parents_again() {
        let tree = super::super::tests::Tree::new();
        tree.file("branch/old.org");
        let permit = WorkerPermit::for_test();
        let mut scanner =
            Scanner::new(&tree.0, Policy::default(), Limits::default(), &permit).unwrap();
        assert!(scanner.visit_next(&permit).unwrap());
        tree.file("new-root.org");
        tree.file("branch/new-child.org");
        let facts = scanner.finish(&permit).unwrap();
        let paths: Vec<_> = (0..facts.len()).map(|entry| facts.path(entry)).collect();
        assert!(!paths.contains(&tree.0.join("new-root.org")));
        assert!(paths.contains(&tree.0.join("branch/new-child.org")));
    }

    #[test]
    fn directory_visits_allocate_per_entry_only_in_the_directory_reader() {
        let tree = super::super::tests::Tree::new();
        std::fs::create_dir_all(tree.0.join("empty")).unwrap();
        for index in 0..256 {
            tree.file(&format!("narrow/entry-{index:04}.org"));
        }
        for index in 0..512 {
            tree.file(&format!("wide/entry-{index:04}.org"));
        }
        let permit = WorkerPermit::for_test();
        let mut scanner =
            Scanner::new(&tree.0, Policy::default(), Limits::default(), &permit).unwrap();
        // The root visit warms the reused path buffers and queues the three
        // directories in name order.
        assert!(scanner.visit_next(&permit).unwrap());
        let mut visit =
            || crate::alloc_count::count_allocations(|| scanner.visit_next(&permit).unwrap()).1;
        let empty = visit();
        let narrow = visit();
        let wide = visit();
        // An empty directory costs only the directory reader's handle and path.
        assert!(empty <= 3, "empty directory visit: {empty}");
        // Each entry costs the standard reader's two name allocations; arena
        // growth adds a few doublings. This ceiling is recorded as debt.
        assert!(wide - narrow <= 2 * 256 + 8, "narrow {narrow}, wide {wide}");
    }

    proptest::proptest! {
        #[test]
        fn folded_comparison_matches_lowercased_bytes(
            left in proptest::collection::vec(
                proptest::sample::select(b"@AZ[`az{.-0\x7f\x80\xc3\xe9\xff".to_vec()), 0..24),
            right in proptest::collection::vec(
                proptest::sample::select(b"@AZ[`az{.-0\x7f\x80\xc3\xe9\xff".to_vec()), 0..24),
        ) {
            let expected = left
                .iter()
                .map(u8::to_ascii_lowercase)
                .cmp(right.iter().map(u8::to_ascii_lowercase));
            proptest::prop_assert_eq!(cmp_folded(&left, &right), expected);
            let all: Vec<u8> = (0..=255).collect();
            let folded: Vec<u8> = all.chunks(8).flat_map(|chunk| {
                fold8(u64::from_be_bytes(chunk.try_into().unwrap())).to_be_bytes()
            }).collect();
            let lowered: Vec<u8> = all.iter().map(u8::to_ascii_lowercase).collect();
            proptest::prop_assert_eq!(folded, lowered);
        }
    }

    fn wait(load: crate::tui::entry_view::EntryLoad) -> crate::tui::entry_view::OwnedSnapshot {
        let discovery = load.discovery.expect("a capped prefix has a continuation");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if let Some(result) = discovery.poll() {
                break result.unwrap();
            }
            assert!(
                std::time::Instant::now() < deadline,
                "discovery did not finish"
            );
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    /// Shown directories whose children the summary lists, by entry.
    fn listed_parents(facts: &Facts, budget: usize) -> Vec<bool> {
        let summary = facts
            .summary("", budget, None, &WorkerPermit::for_test())
            .unwrap();
        let mut listed = vec![false; facts.len()];
        for row in &summary.rows {
            if let Some(parent) = row.entry.and_then(|entry| facts.nodes[entry].parent()) {
                listed[parent] = true;
            }
        }
        listed
    }

    #[test]
    fn partial_scan_reads_only_directories_the_first_frame_lists() {
        let tree = super::super::tests::Tree::new();
        for index in 0..6 {
            tree.file(&format!("root-{index}.org"));
        }
        for (branch, files) in [("a", 3), ("b", 1), ("c", 4), ("d", 2), ("e", 5)] {
            for index in 0..files {
                tree.file(&format!("{branch}/f{index}.org"));
                tree.file(&format!("{branch}/sub{index}/g.org"));
                tree.file(&format!("{branch}/sub{index}/deeper/h.org"));
            }
        }
        std::fs::create_dir_all(tree.0.join("empty")).unwrap();
        let permit = WorkerPermit::for_test();
        let full = scan(&tree.0, Policy::default(), Limits::default(), &permit).unwrap();
        let rows = |facts: &Facts, budget: usize| -> Vec<String> {
            facts
                .summary("", budget, None, &permit)
                .unwrap()
                .rows
                .iter()
                .map(|row| ov_text::strip_ansi(&row.text))
                .collect()
        };
        for budget in 1..60 {
            let load = scan_navigation(
                &tree.0,
                Policy::default(),
                Limits::default(),
                budget,
                &permit,
            )
            .unwrap();
            {
                let any: &dyn std::any::Any = load.snapshot.as_ref();
                let prefix = any.downcast_ref::<Facts>().unwrap();
                // Every directory read before the first frame has a child on
                // it, except the last one read when its first child did not
                // fit; nothing is read for a directory the frame folds.
                let listed = listed_parents(prefix, budget);
                let read: Vec<_> = (0..prefix.len())
                    .filter(|&entry| {
                        prefix.is_dir(entry) && !prefix.nodes[entry].children().is_empty()
                    })
                    .collect();
                let folded: Vec<_> = read.iter().filter(|&&entry| !listed[entry]).collect();
                assert!(folded.len() <= 1, "budget {budget}: {folded:?}");
                if let Some(&&entry) = folded.first() {
                    assert_eq!(Some(&entry), read.last(), "budget {budget}");
                }
                // The first frame lists what the completed tree lists at this
                // height, except that stopping at the first directory whose
                // first child does not fit can leave its one remaining row
                // unused. An unread directory is folded even when it turns
                // out empty or its parent of that lost row, so the first
                // frame may add markers but never drops one.
                let (early, mut late) = (rows(prefix, budget), rows(&full, budget));
                let bare = |rows: &[String]| -> Vec<String> {
                    rows.iter()
                        .map(|row| row.trim_end_matches(" …").to_owned())
                        .collect()
                };
                if late.len() == early.len() + 1 {
                    let extra = (0..early.len())
                        .find(|&row| bare(&early[row..=row]) != bare(&late[row..=row]))
                        .unwrap_or(early.len());
                    late.remove(extra);
                    // Only a stop on a directory read but folded loses a row.
                    assert_eq!(folded.len(), 1, "budget {budget}");
                }
                assert_eq!(bare(&early), bare(&late), "budget {budget}");
                for (early, late) in early.iter().zip(&late) {
                    assert!(
                        early == late || *early == format!("{late} …"),
                        "budget {budget}: {early} {late}"
                    );
                }
            }
            if load.discovery.is_some() {
                let complete = wait(load);
                assert!(
                    complete.same_entries(&full, &permit).unwrap(),
                    "budget {budget}"
                );
            }
        }
    }

    #[test]
    fn capped_partial_scan_leaves_large_directories_unlisted_and_completes_identically() {
        let tree = super::super::tests::Tree::new();
        for index in 0..20 {
            tree.file(&format!("r-{index:02}.org"));
        }
        for index in 0..50 {
            tree.file(&format!("big/b-{index:02}.org"));
        }
        tree.file("big/.hidden.org");
        tree.file("after/x.org");
        tree.file("small/y.org");
        tree.file("small/deeper/z.org");
        let permit = WorkerPermit::for_test();
        let full = scan(&tree.0, Policy::default(), Limits::default(), &permit).unwrap();
        let label = |facts: &Facts, entry: usize| facts.relative_label(entry);
        // A cap that fits the root but not "big": the first frame lists the
        // root and "after", and "big" shows as unscanned contents.
        let load =
            start_navigation_capped(&tree.0, Policy::default(), Limits::default(), 30, &permit)
                .unwrap()
                .finish(30, &permit)
                .unwrap();
        {
            let any: &dyn std::any::Any = load.snapshot.as_ref();
            let prefix = any.downcast_ref::<Facts>().unwrap();
            let big = (1..prefix.len())
                .find(|&entry| label(prefix, entry) == "big")
                .unwrap();
            assert_eq!(prefix.nodes[big].state, Children::Pending);
            assert_eq!(prefix.nodes[big].children(), 0..0);
            assert!((1..prefix.len()).all(|entry| prefix.nodes[entry].parent() != Some(big)));
            assert!((1..prefix.len()).any(|entry| label(prefix, entry) == "after/x.org"));
            // Nothing past "big" in the queue was visited.
            assert!(!(1..prefix.len()).any(|entry| label(prefix, entry) == "small/y.org"));
            assert_eq!(
                prefix.names.len(),
                prefix.nodes[1..]
                    .iter()
                    .map(|n| n.name().len())
                    .sum::<usize>()
            );
            let rows = load.snapshot.prepare("", 40, None, &permit).unwrap();
            let text: Vec<_> = rows
                .rows
                .iter()
                .map(|row| ov_text::strip_ansi(&row.text))
                .collect();
            assert!(text.iter().any(|row| row.ends_with("big/ …")), "{text:?}");
            assert!(!text.iter().any(|row| row.contains("unlisted")), "{text:?}");
            assert!(!load.snapshot.discovery_complete());
        }
        let complete = wait(load);
        assert!(complete.same_entries(&full, &permit).unwrap());
        // A cap below the root's own size leaves even the root unlisted.
        let load =
            start_navigation_capped(&tree.0, Policy::default(), Limits::default(), 5, &permit)
                .unwrap()
                .finish(30, &permit)
                .unwrap();
        {
            let any: &dyn std::any::Any = load.snapshot.as_ref();
            let prefix = any.downcast_ref::<Facts>().unwrap();
            assert_eq!(prefix.len(), 1);
            assert_eq!(prefix.nodes[0].state, Children::Pending);
            assert!(prefix.names.is_empty());
        }
        let complete = wait(load);
        assert!(complete.same_entries(&full, &permit).unwrap());
        // The suspended enumeration holds at most the capped entries.
        let mut scanner =
            Scanner::new(&tree.0, Policy::default(), Limits::default(), &permit).unwrap();
        assert_eq!(
            scanner.visit_next_capped(Some(5), &permit).unwrap(),
            Step::Suspended
        );
        let (_, tail) = scanner.suspended.as_ref().unwrap();
        assert!(tail.nodes.len() <= 5);
        assert_eq!(scanner.facts.len(), 1);
        assert!(scanner
            .finish(&permit)
            .unwrap()
            .same_discovery(&full, &permit)
            .unwrap());
    }
}
