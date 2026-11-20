//! TUI access to the shared lexical pattern engine.
use super::keymap::Command;
use super::search_ui::{QueryEdit, edit_search_query};
use crate::search_pattern::QueryOptions;
pub(crate) use crate::search_pattern::{Candidate, OccurrenceScratch, Orderless};
use crossterm::event::KeyEvent;

/// The exact query and options own the matcher prepared at their writer.
pub(super) struct QueryMatcher {
    query: String,
    compiled_query: String,
    options: QueryOptions,
    matcher: Orderless,
}

impl PartialEq for QueryMatcher {
    fn eq(&self, other: &Self) -> bool {
        self.query == other.query && self.options == other.options
    }
}

impl Eq for QueryMatcher {}

impl QueryMatcher {
    pub(super) fn new(query: String, options: QueryOptions) -> Self {
        let matcher = Orderless::with_options(&query, options);
        Self {
            compiled_query: query.clone(),
            query,
            options,
            matcher,
        }
    }

    pub(super) fn query(&self) -> &str {
        &self.query
    }

    pub(super) fn matcher(&self) -> &Orderless {
        &self.matcher
    }

    pub(super) fn options(&self) -> QueryOptions {
        self.options
    }

    pub(super) fn edit(&mut self, cursor: &mut usize, command: Command, key: KeyEvent) -> bool {
        let changed = edit_search_query(&mut self.query, cursor, Some(command), Some(key))
            == QueryEdit::Changed
            && self.query != self.compiled_query;
        if changed {
            self.compiled_query.clone_from(&self.query);
            self.matcher = Orderless::with_options(&self.query, self.options);
        }
        changed
    }

    #[cfg(test)]
    pub(super) fn set(&mut self, query: &str, options: QueryOptions) {
        if self.query != query || self.options != options {
            self.query.clear();
            self.query.push_str(query);
            self.compiled_query.clone_from(&self.query);
            self.options = options;
            self.matcher = Orderless::with_options(&self.query, options);
        }
    }
}
