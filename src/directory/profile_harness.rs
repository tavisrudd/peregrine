//! Ignored, environment-configured profile for the actual directory query path.
//!
//! This module is test-only. It reuses the same facts, query and summary
//! operations as directory startup and query keystrokes, while keeping phase
//! timing, hardware counters and allocation counting out of the executable and
//! ordinary test paths.

use super::{ContentScope, EntryKind, Facts, Limits, Policy, summary::RowKind};
use crate::tui::highlight_excerpt;
use crate::{
    alloc_count::{count_allocations, thread_cpu_time},
    search_pattern::syntax::DirectoryQuery,
    worker::WorkerPermit,
};
use serde::Serialize;
use std::{
    os::fd::{FromRawFd, OwnedFd},
    path::Path,
    time::Instant,
};

#[derive(Clone, Copy, Debug, Serialize)]
pub(crate) struct Phase {
    pub(crate) wall_us: u128,
    pub(crate) cpu_us: u128,
    pub(crate) allocations: u64,
    /// User-mode retired instructions on this thread; `None` when the kernel
    /// refuses a per-thread hardware counter (a VM without a PMU).
    pub(crate) instructions: Option<u64>,
    pub(crate) cycles: Option<u64>,
}

/// The leading, version-zero part of the kernel's `perf_event_attr`. The
/// kernel accepts this size and treats every later field as zero.
#[repr(C)]
struct PerfEventAttr {
    kind: u32,
    size: u32,
    config: u64,
    sample_period: u64,
    sample_type: u64,
    read_format: u64,
    flags: u64,
    wakeup_events: u32,
    bp_type: u32,
    config1: u64,
}

/// One user-mode hardware counter for the calling thread, counting from open.
/// Only user mode is counted, so it works with `perf_event_paranoid` 2.
fn thread_counter(config: u64) -> Option<OwnedFd> {
    const PERF_TYPE_HARDWARE: u32 = 0;
    const EXCLUDE_KERNEL: u64 = 1 << 5;
    const EXCLUDE_HV: u64 = 1 << 6;
    let attr = PerfEventAttr {
        kind: PERF_TYPE_HARDWARE,
        size: std::mem::size_of::<PerfEventAttr>() as u32,
        config,
        sample_period: 0,
        sample_type: 0,
        read_format: 0,
        flags: EXCLUDE_KERNEL | EXCLUDE_HV,
        wakeup_events: 0,
        bp_type: 0,
        config1: 0,
    };
    // SAFETY: `attr` is a valid version-zero attribute; pid 0 and cpu -1 name
    // the calling thread on any CPU; no group and no flags.
    let fd = unsafe { libc::syscall(libc::SYS_perf_event_open, &raw const attr, 0, -1, -1, 0) };
    // SAFETY: a nonnegative result is a new descriptor that only we own.
    (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd as i32) })
}

fn read_counter(counter: &Option<OwnedFd>) -> Option<u64> {
    let counter = counter.as_ref()?;
    let mut bytes = [0u8; std::mem::size_of::<u64>()];
    (rustix::io::read(counter, &mut bytes).ok()? == bytes.len()).then(|| u64::from_ne_bytes(bytes))
}

thread_local! {
    /// Opened once per thread; phases read deltas, so no per-phase setup cost.
    static COUNTERS: [Option<OwnedFd>; 2] = [thread_counter(1), thread_counter(0)];
}

fn read_counters() -> [Option<u64>; 2] {
    COUNTERS.with(|[instructions, cycles]| [read_counter(instructions), read_counter(cycles)])
}

/// Measure one existing phase on this thread. Keeping the operation in the
/// closure means the allocator count excludes record formatting and output.
pub(crate) fn sample<T>(work: impl FnOnce() -> T) -> (T, Phase) {
    let wall_start = Instant::now();
    let cpu_start = thread_cpu_time();
    let counters_start = read_counters();
    let (result, allocations) = count_allocations(work);
    let counters_end = read_counters();
    let cpu = thread_cpu_time().saturating_sub(cpu_start);
    let delta = |index: usize| Some(counters_end[index]?.saturating_sub(counters_start[index]?));
    (
        result,
        Phase {
            wall_us: wall_start.elapsed().as_micros(),
            cpu_us: cpu.as_micros(),
            allocations,
            instructions: delta(0),
            cycles: delta(1),
        },
    )
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct FactCounts {
    pub(crate) facts: usize,
    /// Accepted directories excludes the root row, matching the fixture manifest.
    pub(crate) accepted_directories: usize,
    pub(crate) accepted_files: usize,
    pub(crate) symlinks: usize,
    pub(crate) other: usize,
    pub(crate) max_depth: usize,
    pub(crate) logical_bytes: usize,
    pub(crate) capacity_bytes: usize,
    pub(crate) partial: bool,
    pub(crate) unreadable_directories: usize,
    pub(crate) limit: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct QueryCounts {
    pub(crate) matched_facts: usize,
    pub(crate) partial: bool,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct RowCounts {
    pub(crate) rows: usize,
    pub(crate) matches: usize,
    pub(crate) contexts: usize,
    pub(crate) roots: usize,
    pub(crate) unlisted_rows: usize,
    pub(crate) unlisted_children: usize,
    pub(crate) unexplored_rows: usize,
    pub(crate) folded_rows: usize,
    pub(crate) matched: usize,
    pub(crate) selected_row: Option<usize>,
    pub(crate) overflow: bool,
    pub(crate) partial: bool,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct PipelineProfile {
    pub(crate) scan: Phase,
    pub(crate) parse: Phase,
    pub(crate) query: Phase,
    pub(crate) projection: Phase,
    pub(crate) facts: FactCounts,
    pub(crate) query_result: QueryCounts,
    pub(crate) summary: RowCounts,
}

/// Run the same bounded query pipeline used by a normal directory provider:
/// the empty query at startup, or `query` as one keystroke would prepare it,
/// with `selected` (an absolute path) protected as the window's selection.
/// The returned phases sample production operations directly.
pub(crate) fn profile_pipeline(
    root: &Path,
    query: &str,
    selected: Option<&Path>,
    columns: usize,
    row_budget: usize,
    permit: &WorkerPermit,
) -> Result<PipelineProfile, String> {
    let (facts, scan) = sample(|| {
        Facts::scan(
            root,
            Policy::default(),
            Limits::default(),
            permit,
            highlight_excerpt,
        )
    });
    let facts = facts?;
    let fact_counts = fact_counts(&facts);

    let (query, parse) = sample(|| DirectoryQuery::parse(query));
    let (query, query_phase) =
        sample(|| facts.prepare_query_view(&query, ContentScope::default(), false, permit));
    let query = query?;
    let query_counts = QueryCounts {
        matched_facts: query.matches.iter().count(),
        partial: query.partial(),
    };

    let (summary, projection) =
        sample(|| facts.project(&query, row_budget.max(1), columns, selected, permit));
    let summary = summary?;
    let row_counts = row_counts(&summary);

    Ok(PipelineProfile {
        scan,
        parse,
        query: query_phase,
        projection,
        facts: fact_counts,
        query_result: query_counts,
        summary: row_counts,
    })
}

fn fact_counts(facts: &Facts) -> FactCounts {
    let mut accepted_directories = 0;
    let mut accepted_files = 0;
    let mut symlinks = 0;
    let mut other = 0;
    let mut max_depth = 0;
    for (index, node) in facts.nodes.iter().enumerate() {
        max_depth = max_depth.max(node.depth());
        match node.kind {
            EntryKind::Directory if index != 0 => accepted_directories += 1,
            EntryKind::File => accepted_files += 1,
            EntryKind::Symlink => symlinks += 1,
            EntryKind::Other => other += 1,
            EntryKind::Directory => {}
        }
    }
    let nodes_logical = facts.nodes.len() * std::mem::size_of::<super::Node>();
    let nodes_capacity = facts.nodes.capacity() * std::mem::size_of::<super::Node>();
    FactCounts {
        facts: facts.nodes.len(),
        accepted_directories,
        accepted_files,
        symlinks,
        other,
        max_depth,
        logical_bytes: nodes_logical
            .saturating_add(facts.names.len())
            .saturating_add(facts.labels.len()),
        capacity_bytes: nodes_capacity
            .saturating_add(facts.names.capacity())
            .saturating_add(facts.labels.capacity()),
        partial: facts.partial(),
        unreadable_directories: facts.unreadable_directories,
        limit: facts.limit.map(|limit| format!("{limit:?}")),
    }
}

fn row_counts(summary: &super::Summary) -> RowCounts {
    let mut counts = RowCounts {
        rows: summary.rows.len(),
        matches: 0,
        contexts: 0,
        roots: 0,
        unlisted_rows: 0,
        unlisted_children: 0,
        unexplored_rows: 0,
        folded_rows: 0,
        matched: summary.matched,
        selected_row: summary.selected,
        overflow: summary.overflow,
        partial: summary.partial,
    };
    for row in &summary.rows {
        // Names hold no separator, so only a folded directory ends this way.
        counts.folded_rows += usize::from(
            pere_text::strip_ansi(&row.text)
                .ends_with(&format!("/{}", super::summary::FOLDED_MARKER)),
        );
        match row.kind {
            RowKind::Match => counts.matches += 1,
            RowKind::Context => counts.contexts += 1,
            RowKind::Root => counts.roots += 1,
            RowKind::Unlisted(children) => {
                counts.unlisted_rows += 1;
                counts.unlisted_children += children;
            }
            RowKind::Unexplored => counts.unexplored_rows += 1,
        }
    }
    counts
}

fn setting(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|error| panic!("{name} must be set: {error}"))
}

/// Run with `--ignored --exact directory::profile_harness::profile_from_environment --nocapture`.
/// The caller sets these once for one fresh test process, before startup:
/// `PERE_DIRECTORY_PROFILE_ROOT`, `PERE_DIRECTORY_PROFILE_COLS`,
/// `PERE_DIRECTORY_PROFILE_ROWS`, and `PERE_DIRECTORY_PROFILE_FILES`. Optional:
/// `PERE_DIRECTORY_PROFILE_QUERY`, the query text (unset or empty profiles the
/// empty query), and `PERE_DIRECTORY_PROFILE_SELECTED`, a path relative to the
/// root that the projection keeps selected.
#[test]
#[ignore = "diagnostic profile; run against a generated nested directory fixture"]
fn profile_from_environment() {
    let root = std::path::PathBuf::from(setting("PERE_DIRECTORY_PROFILE_ROOT"));
    let columns = setting("PERE_DIRECTORY_PROFILE_COLS")
        .parse::<usize>()
        .expect("PERE_DIRECTORY_PROFILE_COLS must be an integer");
    let rows = setting("PERE_DIRECTORY_PROFILE_ROWS")
        .parse::<usize>()
        .expect("PERE_DIRECTORY_PROFILE_ROWS must be an integer");
    let expected_files = setting("PERE_DIRECTORY_PROFILE_FILES")
        .parse::<usize>()
        .expect("PERE_DIRECTORY_PROFILE_FILES must be an integer");
    let root = root
        .canonicalize()
        .expect("PERE_DIRECTORY_PROFILE_ROOT must name an existing directory");
    let query = std::env::var("PERE_DIRECTORY_PROFILE_QUERY").unwrap_or_default();
    let selected = std::env::var_os("PERE_DIRECTORY_PROFILE_SELECTED")
        .filter(|relative| !relative.is_empty())
        .map(|relative| root.join(relative));
    if let Some(selected) = &selected {
        assert!(
            selected.exists(),
            "PERE_DIRECTORY_PROFILE_SELECTED must name an existing path: {}",
            selected.display()
        );
    }

    let profile = profile_pipeline(
        &root,
        &query,
        selected.as_deref(),
        columns,
        rows,
        &WorkerPermit::for_test(),
    )
    .expect("directory query pipeline must complete");
    assert!(
        !profile.facts.partial,
        "profile fixture was only partially scanned"
    );
    assert_eq!(profile.facts.accepted_files, expected_files);
    assert_eq!(profile.facts.accepted_directories, 447);
    assert_eq!(
        profile.facts.facts,
        expected_files + profile.facts.accepted_directories + 1
    );

    let mut record = serde_json::json!({
        "profile": "directory-empty-query",
        "root": root,
        "columns": columns,
        "rows": rows,
        "expected_files": expected_files,
        "scan": profile.scan,
        "parse": profile.parse,
        "query": profile.query,
        "projection": profile.projection,
        "facts": profile.facts,
        "query_result": profile.query_result,
        "summary": profile.summary,
    });
    // Unset query inputs leave the empty-query record's shape unchanged.
    if !query.is_empty() || selected.is_some() {
        record["profile"] = "directory-query".into();
        record["query_text"] = query.into();
        record["selected"] = serde_json::json!(selected);
    }
    println!("PERE_DIRECTORY_PROFILE_JSON={record}");
}

/// A stable digest of everything a scan discovered: each fact's path, kind,
/// child state and depth, the stop reason and the unreadable count. Equal
/// digests across builds are the output parity check of a scan comparison.
fn facts_digest(facts: &Facts) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    let mut path = std::path::PathBuf::new();
    for (index, node) in facts.nodes.iter().enumerate() {
        facts.write_path(index, &mut path);
        path.hash(&mut hasher);
        (node.kind as u8, node.state as u8, node.depth()).hash(&mut hasher);
        node.children().hash(&mut hasher);
    }
    facts.limit.map(|limit| limit as u8).hash(&mut hasher);
    facts.unreadable_directories.hash(&mut hasher);
    hasher.finish()
}

/// Repeat one directory scan for an external counter comparison.
/// Run with `--ignored --exact directory::profile_harness::scan_from_environment --nocapture`
/// and `PERE_DIRECTORY_SCAN_ROOT` (the root), `PERE_DIRECTORY_SCAN_REPEAT` (scans
/// per process) and `PERE_DIRECTORY_SCAN_LIMITS`: `preview` for a complete scan
/// within the preview limits (the preview before it was sized to its rows),
/// `rows:N` for the `M-z` and `x d` preview scan of an `N`-row summary, `full`
/// for the defaults of a directory listing.
/// Running the same root at two repeat counts and differencing removes process
/// startup; the printed digest is the parity check between builds.
#[test]
#[ignore = "diagnostic scan repetition; run against a chosen directory root"]
fn scan_from_environment() {
    let root = std::path::PathBuf::from(setting("PERE_DIRECTORY_SCAN_ROOT"));
    let repeat = setting("PERE_DIRECTORY_SCAN_REPEAT")
        .parse::<usize>()
        .expect("PERE_DIRECTORY_SCAN_REPEAT must be an integer");
    let setting_limits = setting("PERE_DIRECTORY_SCAN_LIMITS");
    let rows = setting_limits.strip_prefix("rows:").map(|rows| {
        rows.parse::<usize>()
            .expect("PERE_DIRECTORY_SCAN_LIMITS rows:N needs an integer height")
    });
    let limits = match setting_limits.as_str() {
        "preview" => super::PREVIEW_LIMITS,
        "full" => Limits::default(),
        _ if rows.is_some() => super::PREVIEW_LIMITS,
        other => panic!("PERE_DIRECTORY_SCAN_LIMITS must be preview, rows:N or full, not {other}"),
    };
    let permit = WorkerPermit::for_test();
    let mut digest = None;
    for _ in 0..repeat {
        let facts = match rows {
            Some(rows) => {
                Facts::scan_preview(&root, Policy::default(), rows, &permit, highlight_excerpt)
            }
            None => Facts::scan(&root, Policy::default(), limits, &permit, highlight_excerpt),
        }
        .expect("directory scan must complete");
        let next = facts_digest(&facts);
        assert!(digest.is_none_or(|digest| digest == next));
        digest = Some(next);
    }
    println!("PERE_DIRECTORY_SCAN_DIGEST={:016x}", digest.unwrap_or(0));
}

/// Compare a preview scan sized to its rows with a complete scan within the
/// preview limits, on real roots: for each root in `PERE_DIRECTORY_PREVIEW_ROOTS`
/// (separated by `:`) and each summary height in `PERE_DIRECTORY_PREVIEW_ROWS`
/// (separated by `,`), print both summaries' plain rows at each height the
/// sized scan serves where they differ, and each scan's node count.
#[test]
#[ignore = "diagnostic preview parity; run against chosen directory roots"]
fn preview_rows_from_environment() {
    let permit = WorkerPermit::for_test();
    let heights: Vec<usize> = setting("PERE_DIRECTORY_PREVIEW_ROWS")
        .split(',')
        .map(|rows| rows.trim().parse().expect("summary heights are integers"))
        .collect();
    let plain = |facts: &Facts, rows: usize| -> Vec<String> {
        facts
            .summary("", rows, None, &permit)
            .expect("summary")
            .rows
            .iter()
            .map(|row| pere_text::strip_ansi(&row.text))
            .collect()
    };
    for root in setting("PERE_DIRECTORY_PREVIEW_ROOTS").split(':') {
        let root = std::path::Path::new(root);
        let complete = Facts::scan(
            root,
            Policy::default(),
            super::PREVIEW_LIMITS,
            &permit,
            highlight_excerpt,
        )
        .expect("complete preview scan");
        for &rows in &heights {
            let sized =
                Facts::scan_preview(root, Policy::default(), rows, &permit, highlight_excerpt)
                    .expect("sized preview scan");
            // A preview window shows the height its scan is sized to or a few
            // rows fewer.
            let mut differing = 0;
            for shown in rows.saturating_sub(super::scan::PREVIEW_ROW_SLACK).max(1)..=rows {
                let (before, after) = (plain(&complete, shown), plain(&sized, shown));
                if before == after {
                    continue;
                }
                differing += 1;
                println!("  shown={shown}:");
                for (index, (a, b)) in before.iter().zip(&after).enumerate() {
                    if a != b {
                        println!("  row {index}: complete {a:?}\n  row {index}: sized    {b:?}");
                    }
                }
            }
            println!(
                "PERE_PREVIEW_PARITY root={} rows={rows} nodes={}->{} differing_heights={differing}",
                root.display(),
                complete.len(),
                sized.len(),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_reports_complete_facts_and_summary_omissions() {
        let fixture = crate::test_fixtures::FixtureDir::new(&[
            ("branch/a.org", b"* A\n"),
            ("branch/b.org", b"* B\n"),
            ("branch/c.org", b"* C\n"),
        ]);
        let profile =
            profile_pipeline(fixture.path(), "", None, 54, 1, &WorkerPermit::for_test()).unwrap();
        assert_eq!(profile.facts.facts, 5);
        assert_eq!(profile.facts.accepted_directories, 1);
        assert_eq!(profile.facts.accepted_files, 3);
        assert_eq!(profile.query_result.matched_facts, 4);
        assert!(!profile.facts.partial);
        // One row folds the branch inline; four list one child and count the rest.
        assert_eq!(profile.summary.folded_rows, 1);
        assert_eq!(profile.summary.unlisted_rows, 0);
        let profile =
            profile_pipeline(fixture.path(), "", None, 54, 4, &WorkerPermit::for_test()).unwrap();
        assert_eq!(profile.summary.folded_rows, 0);
        assert_eq!(profile.summary.unlisted_rows, 1);
        assert_eq!(profile.summary.unlisted_children, 2);
        assert!(profile.facts.capacity_bytes >= profile.facts.logical_bytes);
    }

    #[test]
    fn query_profile_matches_and_selects_the_named_path() {
        let fixture = crate::test_fixtures::FixtureDir::new(&[
            ("branch/a.org", b"* A\n"),
            ("branch/b.org", b"* B\n"),
            ("other/c.rs", b"fn c() {}\n"),
        ]);
        let selected = fixture.path().join("branch/b.org");
        let profile = profile_pipeline(
            fixture.path(),
            "org",
            Some(&selected),
            54,
            30,
            &WorkerPermit::for_test(),
        )
        .unwrap();
        // The two Org files match; their directory is context, not a match.
        assert_eq!(profile.query_result.matched_facts, 2);
        assert_eq!(profile.summary.matched, 2);
        assert!(profile.summary.selected_row.is_some());
        let (_, phase) = sample(|| (0..1000u64).sum::<u64>());
        assert_eq!(phase.instructions.is_some(), phase.cycles.is_some());
    }
}
