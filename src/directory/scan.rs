use super::ignore_rules::{DirectoryMatcher, FrameRef, ListedNames, Rules, Verdict};
use super::{
    Children, EntryKind, ExcerptHighlighter, Facts, LINK_TARGET_BYTES, Limit, Limits, Link,
    LinkTarget, Node, Policy, narrow, narrow_range,
};
use crate::entry_source::{EntryLoad, OwnedSnapshot};
use crate::event_trace::{self, AttributeValue};
use crate::paths::excluded_listing_path;
use crate::platform::ffi::OsStrExt;
use crate::worker::{WorkerJob, WorkerPermit};
use std::{collections::VecDeque, ffi::OsStr, ops::Range, path::Path, sync::Arc};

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
    /// Reads each accepted symbolic link, with buffers reused across them.
    links: LinkReader,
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
    links: Vec<Link>,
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
        highlighter: ExcerptHighlighter,
    ) -> Result<Self, String> {
        permit.check()?;
        if !root.is_dir() {
            return Err("Directory root is unavailable".to_owned());
        }
        check_limits(limits)?;
        let mut facts = Facts::seed(root, policy, highlighter);
        // A root that is itself a link shows where it points on its row.
        let mut links = LinkReader::default();
        if let Some(resolved) = links.read_root(root) {
            attach_root_link(&mut facts, links.text(), resolved);
        }
        let used = facts.labels.len()
            + std::mem::size_of::<Node>()
            + facts.links.len() * std::mem::size_of::<Link>();
        if limits.nodes == 0 || used > limits.bytes {
            return Err("Directory limits cannot hold the root".to_owned());
        }
        let rules = Rules::load(root, policy.no_ignore, permit);
        permit.check()?;
        Ok(Self {
            facts,
            limits,
            queue: VecDeque::from([(0, rules.root_frame())]),
            rules,
            matcher: DirectoryMatcher::default(),
            suspended: None,
            path: std::path::PathBuf::new(),
            held: Vec::new(),
            links,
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
            // Each link's target follows its label, so the links of the
            // visit's entries are those keyed at or past the same boundary.
            let links = facts
                .links
                .partition_point(|link| (link.label_start as usize) < labels);
            let tail = Tail {
                nodes: facts.nodes.split_off(visit.start),
                names: facts.names.split_off(names),
                labels: facts.labels.split_off(labels),
                links: facts.links.split_off(links),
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
        self.facts.links.extend(tail.links);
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
            links,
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
                if !accept(
                    facts, *limits, rules, matcher, links, path, *parent, unreadable, entry,
                ) {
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
            if !accept(
                facts, *limits, rules, matcher, links, path, *parent, unreadable, entry,
            ) {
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
        finish_probe(&mut self.facts, directory, shown, visit.unreadable);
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
        let end = finish_listing(facts, parent, start, unreadable);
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

/// Publish the folded marker proved by one bounded probe.
fn finish_probe(facts: &mut Facts, directory: usize, shown: bool, unreadable: bool) {
    let start = facts.nodes.len();
    facts.nodes[directory].set_children(start..start);
    facts.nodes[directory].state = if shown {
        Children::Pending
    } else if unreadable {
        facts.unreadable_directories += 1;
        Children::Unreadable
    } else {
        Children::Complete
    };
}

/// Publish one bounded listing, regardless of where its entries came from.
fn finish_listing(facts: &mut Facts, parent: usize, start: usize, unreadable: bool) -> usize {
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
    end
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
    *frame = rules.enter(path, *frame, &listed, permit);
    permit.check()?;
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
        excluded_listing_path(Path::new(name))
    };
    (shown && !excluded).then_some(kind)
}

/// Match one directory entry of `directory` and record it under `parent`
/// when it is shown; false when a node or byte limit stops discovery
/// instead. `None` is an entry the enumeration or its type could not read.
/// A shown link is read before it is packed, so a rejected one leaves no
/// bytes behind.
#[allow(clippy::too_many_arguments)] // The split borrows of one scanner visit.
fn accept(
    facts: &mut Facts,
    limits: Limits,
    rules: &Rules,
    matcher: &mut DirectoryMatcher,
    links: &mut LinkReader,
    directory: &Path,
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
    let link = (kind == EntryKind::Symlink).then(|| {
        let resolved = links.read(directory, name);
        (links.text(), resolved)
    });
    push_accepted(facts, limits, parent, name, kind, link)
}

/// The stored form of a link's target text: decoded and sanitized like a
/// label, and cut to [`LINK_TARGET_BYTES`] at a character boundary.
fn link_text(raw: &[u8]) -> std::borrow::Cow<'_, str> {
    let decoded = OsStr::from_bytes(raw).to_string_lossy();
    let mut text = match decoded {
        std::borrow::Cow::Borrowed(text) => pere_text::sanitize_label(text),
        std::borrow::Cow::Owned(text) => {
            std::borrow::Cow::Owned(pere_text::sanitize_label_owned(text))
        }
    };
    if text.len() > LINK_TARGET_BYTES {
        let end = text.floor_char_boundary(LINK_TARGET_BYTES);
        match &mut text {
            std::borrow::Cow::Borrowed(borrowed) => *borrowed = &borrowed[..end],
            std::borrow::Cow::Owned(owned) => owned.truncate(end),
        }
    }
    text
}

/// Record the root's own link, whose target follows the root label.
fn attach_root_link(facts: &mut Facts, raw: &[u8], resolved: LinkTarget) {
    debug_assert_eq!(facts.len(), 1, "the root link is attached before discovery");
    let text = link_text(raw);
    let start = facts.labels.len();
    facts.labels.push_str(&text);
    facts.links.push(Link {
        label_start: facts.nodes[0].label.start,
        target: narrow_range(start..facts.labels.len()),
        resolved,
    });
}

/// Pack one already classified identity under the same discovery bounds,
/// with a link's raw target text and resolved kind when it is a link.
fn push_accepted(
    facts: &mut Facts,
    limits: Limits,
    parent: usize,
    name: &OsStr,
    kind: EntryKind,
    link: Option<(&[u8], LinkTarget)>,
) -> bool {
    if facts.nodes.len() >= limits.nodes {
        facts.limit = Some(Limit::Nodes);
        return false;
    }
    let target = link.map(|(raw, resolved)| (link_text(raw), resolved));
    let link_bytes = target.as_ref().map_or(0, |(text, _)| {
        text.len().saturating_add(std::mem::size_of::<Link>())
    });
    let used = facts.names.len()
        + facts.labels.len()
        + (facts.nodes.len() + 1) * std::mem::size_of::<Node>()
        + facts.links.len() * std::mem::size_of::<Link>()
        + link_bytes;
    let Some((name, label)) = pack_name(
        &mut facts.names,
        &mut facts.labels,
        name,
        limits.bytes.saturating_sub(used),
    ) else {
        facts.limit = Some(Limit::Bytes);
        return false;
    };
    if let Some((text, resolved)) = target {
        // The target follows its link's label, so a staged visit's split of
        // the labels arena carries it with the entry.
        let start = facts.labels.len();
        facts.labels.push_str(&text);
        facts.links.push(Link {
            label_start: narrow(label.start),
            target: narrow_range(start..facts.labels.len()),
            resolved,
        });
    }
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
    highlighter: ExcerptHighlighter,
) -> Result<Facts, String> {
    Scanner::new(root, policy, limits, permit, highlighter)?.finish(permit)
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
    highlighter: ExcerptHighlighter,
) -> Result<Facts, String> {
    let mut scanner = Scanner::new(root, policy, limits, permit, highlighter)?;
    if !plan_preview(&mut scanner, limits, rows, permit)? {
        unreachable!("filesystem scanner always handles its own reads");
    }
    Ok(scanner.facts)
}

/// A preview uses the same row plan whether its listings come from discovery
/// or from a complete portion of an already admitted snapshot.
trait PreviewScan {
    type Frame;
    fn facts(&self) -> &Facts;
    fn facts_mut(&mut self) -> &mut Facts;
    fn queue(&mut self) -> &mut VecDeque<(usize, Self::Frame)>;
    fn list(
        &mut self,
        directory: usize,
        frame: Self::Frame,
        permit: &WorkerPermit,
    ) -> Result<bool, String>;
    fn probe(
        &mut self,
        directory: usize,
        frame: Self::Frame,
        permit: &WorkerPermit,
    ) -> Result<bool, String>;
    fn limit_depth(&mut self, permit: &WorkerPermit) -> Result<(), String>;
}

impl PreviewScan for Scanner {
    type Frame = FrameRef;
    fn facts(&self) -> &Facts {
        &self.facts
    }
    fn facts_mut(&mut self) -> &mut Facts {
        &mut self.facts
    }
    fn queue(&mut self) -> &mut VecDeque<(usize, FrameRef)> {
        &mut self.queue
    }
    fn list(
        &mut self,
        directory: usize,
        frame: FrameRef,
        permit: &WorkerPermit,
    ) -> Result<bool, String> {
        self.queue.push_front((directory, frame));
        self.visit_next(permit)?;
        Ok(true)
    }
    fn probe(
        &mut self,
        directory: usize,
        frame: FrameRef,
        permit: &WorkerPermit,
    ) -> Result<bool, String> {
        Scanner::probe(self, directory, frame, permit)?;
        Ok(true)
    }
    fn limit_depth(&mut self, permit: &WorkerPermit) -> Result<(), String> {
        self.visit_next(permit)?;
        Ok(())
    }
}

fn plan_preview(
    scanner: &mut impl PreviewScan,
    limits: Limits,
    rows: usize,
    permit: &WorkerPermit,
) -> Result<bool, String> {
    use super::summary::{PreviewPlan, PreviewRead};
    let Some((root, frame)) = scanner.queue().pop_front() else {
        return Ok(false);
    };
    if !scanner.list(root, frame, permit)? {
        return Ok(false);
    }
    let rows = rows.max(1);
    let heights = rows.saturating_sub(PREVIEW_ROW_SLACK).max(1)..=rows;
    let mut bounded = false;
    while let Some(first) = scanner.queue().front().map(|(entry, _)| *entry) {
        if scanner.facts().nodes[first].depth() >= limits.depth {
            scanner.limit_depth(permit)?;
            break;
        }
        let mut plan = PreviewPlan::level(scanner.facts(), heights.clone(), permit)?;
        let frontier = std::mem::take(scanner.queue());
        for (directory, frame) in frontier {
            match plan.decide(directory) {
                PreviewRead::Skip => bounded = true,
                PreviewRead::List => {
                    if !scanner.list(directory, frame, permit)? {
                        return Ok(false);
                    }
                    if scanner.facts().limit.is_some() {
                        break;
                    }
                    plan.listed(scanner.facts(), directory);
                }
                PreviewRead::Probe => {
                    bounded = true;
                    if !scanner.probe(directory, frame, permit)? {
                        return Ok(false);
                    }
                }
            }
        }
        if scanner.facts().limit.is_some() {
            break;
        }
    }
    let facts = scanner.facts_mut();
    facts.discovery_complete = true;
    bounded |= matches!(facts.limit, Some(Limit::Nodes | Limit::Bytes));
    if bounded {
        facts.rows = Some(heights);
        facts.limit.get_or_insert(Limit::Rows);
    }
    Ok(true)
}

struct RetainedPreview<'a> {
    source: &'a Facts,
    facts: Facts,
    queue: VecDeque<(usize, usize)>,
    limits: Limits,
}

impl PreviewScan for RetainedPreview<'_> {
    type Frame = usize;
    fn facts(&self) -> &Facts {
        &self.facts
    }
    fn facts_mut(&mut self) -> &mut Facts {
        &mut self.facts
    }
    fn queue(&mut self) -> &mut VecDeque<(usize, usize)> {
        &mut self.queue
    }
    fn list(
        &mut self,
        directory: usize,
        source: usize,
        permit: &WorkerPermit,
    ) -> Result<bool, String> {
        permit.check()?;
        if self.source.nodes[source].state != Children::Complete {
            return Ok(false);
        }
        let start = self.facts.nodes.len();
        let children = self.source.nodes[source].children();
        let mut bytes = self.facts.names.len()
            + self.facts.labels.len()
            + self.facts.nodes.len() * std::mem::size_of::<Node>()
            + self.facts.links.len() * std::mem::size_of::<Link>();
        let mut raw_bytes = 0usize;
        let mut label_bytes = 0usize;
        let mut links = 0usize;
        for child in children.clone() {
            permit.check()?;
            let node = &self.source.nodes[child];
            // A link's target text and record are charged with it, as
            // discovery charges them.
            let link = self.source.link(child);
            let target = link.map_or(0, |(text, _)| text.len());
            let record = usize::from(link.is_some()) * std::mem::size_of::<Link>();
            links += usize::from(link.is_some());
            raw_bytes = raw_bytes.saturating_add(node.name().len());
            label_bytes = label_bytes.saturating_add(node.label().len() + target);
            bytes = bytes.saturating_add(
                node.name().len()
                    + node.label().len()
                    + std::mem::size_of::<Node>()
                    + target
                    + record,
            );
        }
        let capped =
            start.saturating_add(children.len()) > self.limits.nodes || bytes > self.limits.bytes;
        if !capped {
            self.facts.nodes.reserve(children.len());
            self.facts.names.reserve(raw_bytes);
            self.facts.labels.reserve(label_bytes);
            self.facts.links.reserve(links);
        }
        // Discovery packs names in enumeration order before sorting nodes.
        // On a bound, restore that order so the same entries reach the cap.
        let mut order = if capped {
            children.clone().collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        if capped {
            order.sort_unstable_by_key(|&child| self.source.nodes[child].name.start);
        }
        let ordered = if capped { 0..0 } else { children };
        for child in ordered.chain(order) {
            permit.check()?;
            let original = &self.source.nodes[child];
            let name = OsStr::from_bytes(&self.source.names[original.name()]);
            let local = self.facts.nodes.len();
            let link = self
                .source
                .link(child)
                .map(|(text, resolved)| (text.as_bytes(), resolved));
            if !push_accepted(
                &mut self.facts,
                self.limits,
                directory,
                name,
                original.kind,
                link,
            ) {
                break;
            }
            if original.kind == EntryKind::Directory {
                self.queue.push_back((local, child));
            }
        }
        finish_listing(&mut self.facts, directory, start, false);
        if self.facts.limit.is_some() {
            self.queue.clear();
        }
        Ok(true)
    }
    fn probe(
        &mut self,
        directory: usize,
        source: usize,
        permit: &WorkerPermit,
    ) -> Result<bool, String> {
        permit.check()?;
        if self.source.nodes[source].state != Children::Complete {
            return Ok(false);
        }
        finish_probe(
            &mut self.facts,
            directory,
            !self.source.nodes[source].children().is_empty(),
            false,
        );
        Ok(true)
    }
    fn limit_depth(&mut self, permit: &WorkerPermit) -> Result<(), String> {
        for (entry, _) in self.queue.drain(..) {
            permit.check()?;
            self.facts.nodes[entry].state = Children::DepthLimited;
        }
        self.facts.limit = Some(Limit::Depth);
        Ok(())
    }
}

pub(super) fn retained_preview(
    source: &Facts,
    root: &Path,
    rows: usize,
    permit: &WorkerPermit,
) -> Result<Option<Facts>, String> {
    let Some(entry) = source.find_path(
        root,
        |entry| source.nodes[entry].kind == EntryKind::Directory,
        permit,
    )?
    else {
        return Ok(None);
    };
    let mut facts = Facts::seed(root, source.policy, source.highlighter);
    if let Some((text, resolved)) = source.link(entry).filter(|_| entry == 0) {
        attach_root_link(&mut facts, text.as_bytes(), resolved);
    }
    let mut scanner = RetainedPreview {
        source,
        facts,
        queue: VecDeque::from([(0, entry)]),
        limits: super::PREVIEW_LIMITS,
    };
    if !plan_preview(&mut scanner, super::PREVIEW_LIMITS, rows, permit)? {
        return Ok(None);
    }
    Ok(Some(scanner.facts))
}

/// Reads symbolic links on the scanner's worker, reusing its buffers so a
/// warm scan allocates nothing per link. Links are read relative to one
/// held descriptor of their directory, so the directory's own path is not
/// walked again for each link.
#[derive(Default)]
struct LinkReader {
    /// The path of the directory `directory` holds open.
    path: std::path::PathBuf,
    directory: Option<rustix::fd::OwnedFd>,
    /// Room for the longest link text the kernel stores, allocated on the
    /// first link read.
    buffer: Vec<u8>,
    /// The length of the last link's text in `buffer`; 0 when unreadable.
    len: usize,
}

/// Linux stores at most `PATH_MAX` - 1 bytes of link text.
const LINK_TEXT_BYTES: usize = 4096;

impl LinkReader {
    /// The raw target text of the last link read; empty when unreadable.
    fn text(&self) -> &[u8] {
        &self.buffer[..self.len]
    }

    /// Read the link `name` in `directory`.
    fn read(&mut self, directory: &Path, name: &OsStr) -> LinkTarget {
        if self.directory.is_none() || self.path != directory {
            use rustix::fs::{Mode, OFlags};
            self.path.as_mut_os_string().clear();
            self.path.as_mut_os_string().push(directory.as_os_str());
            self.directory = rustix::fs::open(
                directory,
                OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .ok();
        }
        let Some(fd) = self.directory.take() else {
            return LinkTarget::Unreadable;
        };
        let resolved = if self.read_text(&fd, name) {
            Self::resolve(&fd, name)
        } else {
            LinkTarget::Unreadable
        };
        self.directory = Some(fd);
        resolved
    }

    /// Read `root` when it is itself a link; `None` when it is not one.
    fn read_root(&mut self, root: &Path) -> Option<LinkTarget> {
        self.directory = None;
        let root = root.as_os_str();
        self.read_text(rustix::fs::CWD, root)
            .then(|| Self::resolve(rustix::fs::CWD, root))
    }

    /// Read the link's text into the reused buffer.
    fn read_text(&mut self, directory: impl rustix::fd::AsFd, name: &OsStr) -> bool {
        if self.buffer.is_empty() {
            self.buffer.resize(LINK_TEXT_BYTES, 0);
        }
        self.len = rustix::fs::readlinkat_raw(directory, name, &mut self.buffer[..]).unwrap_or(0);
        self.len != 0
    }

    /// What the link resolves to. The one stat follows the whole chain but
    /// never triggers an automount, so a link into an automount point or a
    /// dead network mount cannot hang the scan.
    fn resolve(directory: impl rustix::fd::AsFd, name: &OsStr) -> LinkTarget {
        use rustix::fs::{AtFlags, FileType, StatxFlags};
        match rustix::fs::statx(directory, name, AtFlags::NO_AUTOMOUNT, StatxFlags::TYPE) {
            Ok(stat) => match FileType::from_raw_mode(u32::from(stat.stx_mode)) {
                FileType::Directory => LinkTarget::Directory,
                FileType::RegularFile => LinkTarget::File,
                _ => LinkTarget::Other,
            },
            Err(rustix::io::Errno::ACCESS) => LinkTarget::Denied,
            Err(_) => LinkTarget::Broken,
        }
    }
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
    let label = pere_text::sanitize_label(&decoded);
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
    highlighter: ExcerptHighlighter,
) -> Result<StartedScan, String> {
    start_navigation_capped(
        root,
        policy,
        limits,
        FIRST_FRAME_DIRECTORY_ENTRIES,
        permit,
        highlighter,
    )
}

fn start_navigation_capped(
    root: &Path,
    policy: Policy,
    limits: Limits,
    cap: usize,
    permit: &WorkerPermit,
    highlighter: ExcerptHighlighter,
) -> Result<StartedScan, String> {
    // Stages name the startup listing's phases for the interaction trace; each
    // covers whole directory enumerations, so none is recorded per entry.
    let _root_stage = event_trace::stage("directory root read");
    let mut scanner = Scanner::new(root, policy, limits, permit, highlighter)?;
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
    pub(super) fn finish(self, budget: usize, permit: &WorkerPermit) -> Result<EntryLoad, String> {
        let Self {
            mut scanner,
            mut more,
            cap,
        } = self;
        let prefix_stage = event_trace::stage("directory prefix scan");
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
        event_trace::attribute(
            "pere.directory.suspended",
            AttributeValue::U64(u64::from(scanner.suspended.is_some())),
        );
        event_trace::attribute(
            "pere.directory.enumerations",
            AttributeValue::U64(enumerations as u64),
        );
        event_trace::attribute(
            "pere.directory.nodes",
            AttributeValue::U64(scanner.facts.len() as u64),
        );
        drop(prefix_stage);
        if scanner.queue.is_empty() && scanner.suspended.is_none() {
            scanner.facts.discovery_complete = true;
            return Ok(EntryLoad {
                snapshot: Arc::new(scanner.facts),
                discovery: None,
            });
        }
        // The prefix moves into the published snapshot; the traversal copies it
        // back on its own worker, off the first frame's path.
        let placeholder = Facts::empty(scanner.facts.highlighter);
        let snapshot = Arc::new(std::mem::replace(&mut scanner.facts, placeholder));
        let published = Arc::clone(&snapshot);
        // The rest of the traversal is follow-up work: its task span outlives the
        // interaction that started it and is not one of its foreground barriers.
        let discovery = WorkerJob::spawn_waking("entry-discovery", move |permit| {
            let copy_stage = event_trace::stage("directory prefix copy");
            scanner.facts = Facts::clone(&published);
            drop(published);
            drop(copy_stage);
            let facts = scanner.finish(permit)?;
            event_trace::attribute(
                "pere.directory.nodes",
                AttributeValue::U64(facts.len() as u64),
            );
            Ok(OwnedSnapshot::new(Arc::new(facts)))
        });
        Ok(EntryLoad {
            snapshot,
            discovery: Some(discovery),
        })
    }
}

#[cfg(test)]
pub(super) fn scan_navigation(
    root: &Path,
    policy: Policy,
    limits: Limits,
    budget: usize,
    permit: &WorkerPermit,
    highlighter: ExcerptHighlighter,
) -> Result<EntryLoad, String> {
    start_navigation(root, policy, limits, permit, highlighter)?.finish(budget, permit)
}

#[cfg(test)]
mod tests;
