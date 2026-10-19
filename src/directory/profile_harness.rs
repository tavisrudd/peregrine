//! Ignored, environment-configured profile for the actual empty-query path.
//!
//! This module is test-only. It reuses the same facts, query and summary
//! operations as directory startup, while keeping phase timing and allocation
//! counting out of the executable and ordinary test paths.

use super::{summary::RowKind, ContentScope, EntryKind, Facts, Limits, Policy};
use crate::{
    alloc_count::{count_allocations, thread_cpu_time},
    search_pattern::syntax::DirectoryQuery,
    worker::WorkerPermit,
};
use serde::Serialize;
use std::{path::Path, time::Instant};

#[derive(Clone, Copy, Debug, Serialize)]
pub(crate) struct Phase {
    pub(crate) wall_us: u128,
    pub(crate) cpu_us: u128,
    pub(crate) allocations: u64,
}

/// Measure one existing phase on this thread. Keeping the operation in the
/// closure means the allocator count excludes record formatting and output.
pub(crate) fn sample<T>(work: impl FnOnce() -> T) -> (T, Phase) {
    let wall_start = Instant::now();
    let cpu_start = thread_cpu_time();
    let (result, allocations) = count_allocations(work);
    let cpu = thread_cpu_time().saturating_sub(cpu_start);
    (
        result,
        Phase {
            wall_us: wall_start.elapsed().as_micros(),
            cpu_us: cpu.as_micros(),
            allocations,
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
pub(crate) struct EmptyPipelineProfile {
    pub(crate) scan: Phase,
    pub(crate) parse: Phase,
    pub(crate) query: Phase,
    pub(crate) projection: Phase,
    pub(crate) facts: FactCounts,
    pub(crate) query_result: QueryCounts,
    pub(crate) summary: RowCounts,
}

/// Run the same bounded, empty-query pipeline used by a normal directory
/// provider. The returned phases sample production operations directly.
pub(crate) fn profile_empty_pipeline(
    root: &Path,
    columns: usize,
    row_budget: usize,
    permit: &WorkerPermit,
) -> Result<EmptyPipelineProfile, String> {
    let (facts, scan) = sample(|| Facts::scan(root, Policy::default(), Limits::default(), permit));
    let facts = facts?;
    let fact_counts = fact_counts(&facts);

    let (query, parse) = sample(|| DirectoryQuery::parse(""));
    let (query, query_phase) =
        sample(|| facts.prepare_query(&query, ContentScope::default(), permit));
    let query = query?;
    let query_counts = QueryCounts {
        matched_facts: query.matches.iter().filter(|matched| **matched).count(),
        partial: query.partial(),
    };

    let (summary, projection) =
        sample(|| facts.project(&query, row_budget.max(1), columns, None, permit));
    let summary = summary?;
    let row_counts = row_counts(&summary);

    Ok(EmptyPipelineProfile {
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
        max_depth = max_depth.max(node.depth);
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
            ov_text::strip_ansi(&row.text)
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
/// `OV_DIRECTORY_PROFILE_ROOT`, `OV_DIRECTORY_PROFILE_COLS`,
/// `OV_DIRECTORY_PROFILE_ROWS`, and `OV_DIRECTORY_PROFILE_FILES`.
#[test]
#[ignore = "diagnostic profile; run against a generated nested directory fixture"]
fn profile_from_environment() {
    let root = std::path::PathBuf::from(setting("OV_DIRECTORY_PROFILE_ROOT"));
    let columns = setting("OV_DIRECTORY_PROFILE_COLS")
        .parse::<usize>()
        .expect("OV_DIRECTORY_PROFILE_COLS must be an integer");
    let rows = setting("OV_DIRECTORY_PROFILE_ROWS")
        .parse::<usize>()
        .expect("OV_DIRECTORY_PROFILE_ROWS must be an integer");
    let expected_files = setting("OV_DIRECTORY_PROFILE_FILES")
        .parse::<usize>()
        .expect("OV_DIRECTORY_PROFILE_FILES must be an integer");
    let root = root
        .canonicalize()
        .expect("OV_DIRECTORY_PROFILE_ROOT must name an existing directory");

    let profile = profile_empty_pipeline(&root, columns, rows, &WorkerPermit::for_test())
        .expect("directory empty-query pipeline must complete");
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

    let record = serde_json::json!({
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
    println!("OV_DIRECTORY_PROFILE_JSON={record}");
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
            profile_empty_pipeline(fixture.path(), 54, 1, &WorkerPermit::for_test()).unwrap();
        assert_eq!(profile.facts.facts, 5);
        assert_eq!(profile.facts.accepted_directories, 1);
        assert_eq!(profile.facts.accepted_files, 3);
        assert_eq!(profile.query_result.matched_facts, 4);
        assert!(!profile.facts.partial);
        // One row folds the branch inline; four list one child and count the rest.
        assert_eq!(profile.summary.folded_rows, 1);
        assert_eq!(profile.summary.unlisted_rows, 0);
        let profile =
            profile_empty_pipeline(fixture.path(), 54, 4, &WorkerPermit::for_test()).unwrap();
        assert_eq!(profile.summary.folded_rows, 0);
        assert_eq!(profile.summary.unlisted_rows, 1);
        assert_eq!(profile.summary.unlisted_children, 2);
        assert!(profile.facts.capacity_bytes >= profile.facts.logical_bytes);
    }
}
