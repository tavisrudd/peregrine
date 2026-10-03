//! Read-only terminal preview and interactive explorer for Org documents.

#[cfg(test)]
mod alloc_count;
mod cli;
mod commit_outline;
#[cfg(test)]
mod context_routes;
mod document;
mod folds;
mod input_safety;
mod latex;
mod mode;
mod org_node;
mod org_scan;
mod paths;
mod render;
mod resource;
mod source_outline;
#[cfg(test)]
mod test_fixtures;
mod tui;

fn main() {
    let _ = tui::LAUNCHED.set(std::time::Instant::now());
    cli::run();
}
