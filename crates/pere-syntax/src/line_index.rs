//! Line numbers of byte offsets in one parsed snapshot.

use std::borrow::Cow;

/// One index per parsed snapshot, shared by outlines and definition locations.
pub struct SourceIndex<'a> {
    source: &'a [u8],
    starts: Cow<'a, [usize]>,
}

impl<'a> SourceIndex<'a> {
    /// An index of `source`, finding its line starts.
    pub fn new(source: &'a [u8]) -> Self {
        let mut starts = vec![0];
        starts.extend(
            source.iter().enumerate().filter_map(|(at, byte)| {
                (*byte == b'\n' && at + 1 < source.len()).then_some(at + 1)
            }),
        );
        Self {
            source,
            starts: starts.into(),
        }
    }

    /// An index of `source` whose line starts are already known.
    pub fn with_starts(source: &'a [u8], starts: &'a [usize]) -> Self {
        Self {
            source,
            starts: Cow::Borrowed(starts),
        }
    }

    /// The indexed bytes.
    pub fn source(&self) -> &'a [u8] {
        self.source
    }

    /// The 1-based line holding `byte`.
    pub fn line(&self, byte: usize) -> usize {
        let byte = byte.min(self.source.len());
        if byte == self.source.len() && self.source.last() == Some(&b'\n') {
            self.starts.len() + 1
        } else {
            self.starts.partition_point(|start| *start <= byte).max(1)
        }
    }

    /// The 1-based line holding the last byte before `end`.
    pub fn end_line(&self, end: usize) -> usize {
        self.line(end.saturating_sub(1))
    }

    /// The bytes of 1-based `line`, without its newline: (start, end).
    pub fn line_span(&self, line: usize) -> (usize, usize) {
        let start = self
            .starts
            .get(line - 1)
            .copied()
            .unwrap_or(self.source.len());
        let end = self
            .starts
            .get(line)
            .map_or(self.source.len(), |next| next - 1);
        (start, end)
    }
}
