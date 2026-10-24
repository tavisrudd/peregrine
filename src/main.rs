//! Read-only terminal preview and interactive explorer for Org documents.

#[cfg(test)]
mod alloc_count;
mod cli;
mod command_name;
mod commit_outline;
#[cfg(test)]
mod context_routes;
mod directory;
mod document;
mod event_trace;
mod file_link;
mod fix_org_links;
mod folds;
mod frontend;
mod git_resource;
mod headless;
#[cfg(test)]
mod import_guard;
mod input_safety;
mod latex;
mod loading;
mod mode;
mod navigation_target;
#[cfg(test)]
mod org_corpus;
mod org_node;
mod org_scan;
mod panic_report;
mod paths;
mod pick;
mod platform;
mod position;
mod producer;
mod query;
mod render;
mod resource;
mod search_pattern;
mod selection;
mod source_outline;
mod target_selection;
#[cfg(test)]
mod test_fixtures;
mod tmux_pick;
mod ts_highlight;
mod tui;
mod wake;
mod worker;
mod xref;

/// Native allocator. glibc's per-thread arenas retained bulk values freed
/// by other workers, growing resident memory far beyond the live heap.
/// mimalloc returns freed pages without sharing the UI thread's arena lock.
#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
pub(crate) type Allocator = mimalloc::MiMalloc;
/// WASIX uses its runtime allocator to reuse shared linear-heap capacity
/// across repeated source-preview replacement.
#[cfg(all(target_os = "wasi", target_vendor = "wasmer"))]
pub(crate) type Allocator = std::alloc::System;

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
pub(crate) const PROCESS_ALLOCATOR: Allocator = mimalloc::MiMalloc;
#[cfg(all(target_os = "wasi", target_vendor = "wasmer"))]
pub(crate) const PROCESS_ALLOCATOR: Allocator = std::alloc::System;

/// Tests install the counting allocator instead, which forwards to the same
/// [`Allocator`].
#[cfg(not(test))]
#[global_allocator]
static GLOBAL: Allocator = PROCESS_ALLOCATOR;

fn main() {
    let _ = tui::LAUNCHED.set(std::time::Instant::now());
    cli::run();
}
