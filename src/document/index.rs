//! Range-local line and block coordinates in prepared text.

use std::sync::Arc;

/// Immutable coordinates in mode-prepared text, shared by its window views.
pub(crate) struct DocumentFacts {
    pub(crate) source_line_offsets: Vec<usize>,
    pub(crate) source_blocks: Vec<(usize, usize)>,
}
impl DocumentFacts {
    pub(crate) fn new(text: &str, source_blocks: Vec<(usize, usize)>) -> Arc<Self> {
        Arc::new(Self {
            source_line_offsets: source_line_offsets(text),
            source_blocks,
        })
    }
}

pub(crate) fn source_line_offsets(source: &str) -> Vec<usize> {
    let mut offsets = vec![0];
    for (index, byte) in source.bytes().enumerate() {
        if byte == b'\n' && index + 1 < source.len() {
            offsets.push(index + 1);
        }
    }
    offsets
}
