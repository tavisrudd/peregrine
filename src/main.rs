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

/// The process allocator. glibc's malloc gives busy threads arenas of their
/// own (eight per core) and rarely returns their freed pages; every
/// background job runs on a thread of its own and bulk values drop on another
/// job thread, so a long session's resident memory grew to several times its
/// live heap. mimalloc's per-thread heaps return freed pages and need no
/// shared lock, so workers do not contend with the UI thread.
pub(crate) type Allocator = mimalloc::MiMalloc;

/// Tests install the counting allocator instead, which forwards to the same
/// [`Allocator`].
#[cfg(not(test))]
#[global_allocator]
static GLOBAL: Allocator = mimalloc::MiMalloc;

fn main() {
    let _ = tui::LAUNCHED.set(std::time::Instant::now());
    cli::run();
}
