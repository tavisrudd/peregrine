//! Producer-emitted content and appearance classification.
//! Only source-bearing kinds can supply point or cursor authority.
use std::ops::Range;
/// Copied spans are byte-linear. Replacements expose their original endpoints,
/// without asserting that any interior displayed byte exists in the source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Copied,
    Replacement,
    /// Omitted syntax is associated with an output boundary, never a cell.
    Hidden,
    /// Explicit visual chrome with no source position.
    Decoration(Role),
    /// Producer-emitted styling bytes, never content or cursor authority.
    Appearance,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Role {
    None,
    CellSeparator,
    ItemIndent,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Run {
    pub(crate) kind: Kind,
    pub(crate) rendered: Range<usize>,
    pub(crate) source: Range<usize>,
}
impl Run {
    /// The displayed part selected by a source region. Replacements are atomic.
    pub(crate) fn rendered_intersection(&self, region: &Range<usize>) -> Option<Range<usize>> {
        let start = self.source.start.max(region.start);
        let end = self.source.end.min(region.end);
        if start >= end {
            return None;
        }
        match self.kind {
            Kind::Copied => Some(
                self.rendered.start + start - self.source.start
                    ..self.rendered.start + end - self.source.start,
            ),
            Kind::Replacement => Some(self.rendered.clone()),
            Kind::Hidden | Kind::Decoration(_) | Kind::Appearance => None,
        }
    }

    pub(crate) fn source_slice(&self, rendered: Range<usize>) -> Range<usize> {
        match self.kind {
            Kind::Copied => {
                self.source.start + rendered.start - self.rendered.start
                    ..self.source.start + rendered.end - self.rendered.start
            }
            Kind::Replacement | Kind::Hidden | Kind::Decoration(_) | Kind::Appearance => {
                self.source.clone()
            }
        }
    }
    pub(crate) fn boundary(&self, rendered: usize, after: bool) -> usize {
        match self.kind {
            Kind::Copied => self.source.start + rendered - self.rendered.start,
            Kind::Replacement | Kind::Hidden | Kind::Decoration(_) | Kind::Appearance => {
                if after {
                    self.source.end
                } else {
                    self.source.start
                }
            }
        }
    }
}
impl Kind {
    pub(crate) fn has_source(self) -> bool {
        matches!(self, Self::Copied | Self::Replacement | Self::Hidden)
    }
}

/// Classify intentional chrome at emission, never by filling a missing mapping.
pub(crate) fn decoration_if<const RECORD: bool>(out: &mut String, runs: &mut Vec<Run>, text: &str) {
    unaddressable_if::<RECORD>(out, runs, text, Kind::Decoration(Role::None));
}

pub(crate) fn cell_separator_if<const RECORD: bool>(
    out: &mut String,
    runs: &mut Vec<Run>,
    text: &str,
) {
    unaddressable_if::<RECORD>(out, runs, text, Kind::Decoration(Role::CellSeparator));
}

/// Styling participates in conversion coverage without claiming source bytes.
pub(crate) fn appearance_if<const RECORD: bool>(out: &mut String, runs: &mut Vec<Run>, text: &str) {
    unaddressable_if::<RECORD>(out, runs, text, Kind::Appearance);
}

/// Repeated layout chrome records one span and allocates no temporary string.
pub(crate) fn decoration_repeat_if<const RECORD: bool>(
    out: &mut String,
    runs: &mut Vec<Run>,
    text: &str,
    count: usize,
) {
    let start = out.len();
    for _ in 0..count {
        out.push_str(text);
    }
    if RECORD && out.len() > start {
        push(
            runs,
            Run {
                kind: Kind::Decoration(Role::None),
                rendered: start..out.len(),
                source: 0..0,
            },
        );
    }
}

pub(crate) fn decoration_spaces_if<const RECORD: bool>(
    out: &mut String,
    runs: &mut Vec<Run>,
    count: usize,
) {
    decoration_repeat_if::<RECORD>(out, runs, " ", count);
}

fn unaddressable_if<const RECORD: bool>(
    out: &mut String,
    runs: &mut Vec<Run>,
    text: &str,
    kind: Kind,
) {
    let start = out.len();
    out.push_str(text);
    if RECORD && !text.is_empty() {
        push(
            runs,
            Run {
                kind,
                rendered: start..out.len(),
                source: 0..0,
            },
        );
    }
}

/// A replacement has real source syntax and maps only to its endpoints.
pub(crate) fn replacement_if<const RECORD: bool>(
    out: &mut String,
    runs: &mut Vec<Run>,
    text: &str,
    source: Range<usize>,
) {
    let start = out.len();
    out.push_str(text);
    if RECORD && !text.is_empty() {
        push(
            runs,
            Run {
                kind: Kind::Replacement,
                rendered: start..out.len(),
                source,
            },
        );
    }
}
/// A literal heading star stays exact; a transformed bullet represents one star.
pub(crate) fn heading_star_if<const RECORD: bool>(
    out: &mut String,
    runs: &mut Vec<Run>,
    glyph: &str,
    source: usize,
) {
    if glyph == "*" {
        copy_if::<RECORD>(out, runs, glyph, source);
    } else {
        replacement_if::<RECORD>(out, runs, glyph, source..source + 1);
    }
}

/// Table normalization replaces each tab by one space without moving bytes.
pub(crate) fn table_tabs(runs: &[Run], source: &str, base: usize, out: &mut Vec<Run>) {
    out.clear();
    for run in runs {
        if run.kind != Kind::Copied {
            push(out, run.clone());
            continue;
        }
        let mut from = run.source.start;
        let end = run.source.end;
        while let Some(tab) = source.as_bytes()[from - base..end - base]
            .iter()
            .position(|byte| *byte == b'\t')
        {
            let tab = from + tab;
            if from < tab {
                push(
                    out,
                    Run {
                        kind: Kind::Copied,
                        rendered: run.rendered.start + from - run.source.start
                            ..run.rendered.start + tab - run.source.start,
                        source: from..tab,
                    },
                );
            }
            push(
                out,
                Run {
                    kind: Kind::Replacement,
                    rendered: run.rendered.start + tab - run.source.start
                        ..run.rendered.start + tab - run.source.start + 1,
                    source: tab..tab + 1,
                },
            );
            from = tab + 1;
        }
        if from < end {
            push(
                out,
                Run {
                    kind: Kind::Copied,
                    rendered: run.rendered.start + from - run.source.start..run.rendered.end,
                    source: from..end,
                },
            );
        }
    }
}
pub(crate) fn hidden_if<const RECORD: bool>(
    runs: &mut Vec<Run>,
    rendered: usize,
    source: Range<usize>,
) {
    if RECORD && !source.is_empty() {
        push(
            runs,
            Run {
                kind: Kind::Hidden,
                rendered: rendered..rendered,
                source,
            },
        );
    }
}
/// Prefix syntax consumed by a structured writer associates to its title boundary.
pub(crate) fn prefix_if<const RECORD: bool>(
    runs: &mut Vec<Run>,
    rendered: usize,
    source: Range<usize>,
) {
    if RECORD && !source.is_empty() {
        // Displayed heading stars and keywords own their visible source spans.
        // Only the remaining prefix syntax associates to the title boundary.
        let mut cursor = source.start;
        while cursor < source.end {
            let visible = runs
                .iter()
                .filter(|run| {
                    run.kind != Kind::Hidden
                        && cursor <= run.source.start
                        && run.source.end <= source.end
                        && !run.source.is_empty()
                })
                .min_by_key(|run| run.source.start)
                .map(|run| run.source.clone());
            let end = visible.as_ref().map_or(source.end, |run| run.start);
            if cursor < end {
                let at = runs.partition_point(|run| run.rendered.start < rendered);
                runs.insert(
                    at,
                    Run {
                        kind: Kind::Hidden,
                        rendered: rendered..rendered,
                        source: cursor..end,
                    },
                );
            }
            cursor = visible.map_or(source.end, |run| run.end);
        }
    }
}

/// A preserved blank source row has an explicit point, even without a glyph.
pub(crate) fn blank_if<const RECORD: bool>(
    runs: &mut Vec<Run>,
    rendered: usize,
    source: Range<usize>,
) {
    if RECORD {
        push(
            runs,
            Run {
                kind: Kind::Copied,
                rendered: rendered..rendered,
                source: source.start..source.start,
            },
        );
        hidden_if::<true>(runs, rendered, source);
    }
}
pub(crate) fn push(runs: &mut Vec<Run>, run: Run) {
    if let Some(previous) = runs.last_mut().filter(|previous| {
        previous.kind == Kind::Copied
            && run.kind == Kind::Copied
            && previous.rendered.end == run.rendered.start
            && previous.source.end == run.source.start
    }) {
        previous.rendered.end = run.rendered.end;
        previous.source.end = run.source.end;
    } else {
        runs.push(run);
    }
}
/// Keep frame and styling proof while placing a fully classified output row.
pub(crate) fn translate_window_classified(
    out: &mut Vec<Run>,
    sources: &[Run],
    window: Range<usize>,
    destination: usize,
) {
    let copy = Run {
        kind: Kind::Copied,
        rendered: destination..destination + window.len(),
        source: window,
    };
    compose_classified(out, &[copy], sources);
}
pub(crate) fn index_segment(
    out: &mut Vec<Run>,
    sources: &[Run],
    rendered: Range<usize>,
    plain: usize,
) {
    let first = sources.partition_point(|run| run.rendered.end <= rendered.start);
    for source in sources[first..]
        .iter()
        .take_while(|run| run.rendered.start < rendered.end)
    {
        if !source.kind.has_source() {
            continue;
        }
        let start = source.rendered.start.max(rendered.start);
        let end = source.rendered.end.min(rendered.end);
        if start < end {
            push(
                out,
                Run {
                    kind: source.kind,
                    rendered: plain + start - rendered.start..plain + end - rendered.start,
                    source: source.source_slice(start..end),
                },
            );
        }
    }
}
pub(crate) fn copy(out: &mut String, runs: &mut Vec<Run>, text: &str, source: usize) {
    let start = out.len();
    out.push_str(text);
    if !text.is_empty() {
        push(
            runs,
            Run {
                kind: Kind::Copied,
                rendered: start..out.len(),
                source: source..source + text.len(),
            },
        );
    }
}
/// Compose copied intermediate bytes with their source runs; no text matching.
pub(crate) fn compose(output: &mut Vec<Run>, copies: &[Run], sources: &[Run]) {
    for copy in copies {
        compose_one::<false>(output, copy, sources);
    }
}

/// Retain emission classifications while composing layout for coverage admission.
pub(crate) fn compose_classified(output: &mut Vec<Run>, copies: &[Run], sources: &[Run]) {
    for copy in copies {
        compose_one::<true>(output, copy, sources);
    }
}

pub(crate) fn compose_window_classified(
    output: &mut Vec<Run>,
    copies: &[Run],
    sources: &[Run],
    window: Range<usize>,
    destination: usize,
) {
    compose_window_visit_with::<true>(output, copies, sources, window, destination, || {});
}

#[cfg(test)]
pub(crate) fn compose_window_visit(
    output: &mut Vec<Run>,
    copies: &[Run],
    sources: &[Run],
    window: Range<usize>,
    destination: usize,
    visit: impl FnMut(),
) {
    compose_window_visit_with::<false>(output, copies, sources, window, destination, visit);
}

fn compose_window_visit_with<const CLASSIFIED: bool>(
    output: &mut Vec<Run>,
    copies: &[Run],
    sources: &[Run],
    window: Range<usize>,
    destination: usize,
    mut visit: impl FnMut(),
) {
    let first = copies.partition_point(|run| run.rendered.end <= window.start);
    for original in copies[first..]
        .iter()
        .take_while(|run| run.rendered.start < window.end)
    {
        visit();
        let from = original.rendered.start.max(window.start);
        let to = original.rendered.end.min(window.end);
        if from >= to {
            continue;
        }
        let copy = Run {
            kind: original.kind,
            rendered: destination + from - window.start..destination + to - window.start,
            source: original.source_slice(from..to),
        };
        compose_one::<CLASSIFIED>(output, &copy, sources);
    }
}

fn compose_one<const CLASSIFIED: bool>(output: &mut Vec<Run>, copy: &Run, sources: &[Run]) {
    if !copy.kind.has_source() {
        if CLASSIFIED {
            push(output, copy.clone());
        }
        return;
    }
    if copy.kind != Kind::Copied {
        let at = sources.partition_point(|run| run.rendered.end <= copy.source.start);
        let Some(source) = sources.get(at).filter(|run| {
            (CLASSIFIED || run.kind.has_source())
                && run.kind != Kind::Hidden
                && run.rendered.start <= copy.source.start
                && copy.source.end <= run.rendered.end
        }) else {
            return;
        };
        push(
            output,
            Run {
                kind: if source.kind.has_source() {
                    copy.kind
                } else {
                    source.kind
                },
                rendered: copy.rendered.clone(),
                source: if source.kind.has_source() {
                    source.boundary(copy.source.start, false)
                        ..source.boundary(copy.source.end, true)
                } else {
                    0..0
                },
            },
        );
        return;
    }
    let first = sources.partition_point(|run| run.rendered.end < copy.source.start);
    for source in sources[first..]
        .iter()
        .take_while(|run| run.rendered.start <= copy.source.end)
    {
        if !CLASSIFIED && !source.kind.has_source() {
            continue;
        }
        if source.kind == Kind::Hidden
            || (source.kind == Kind::Copied
                && source.rendered.is_empty()
                && source.source.is_empty())
        {
            let boundary = source.rendered.start;
            if copy.source.start <= boundary && boundary <= copy.source.end {
                let rendered = copy.rendered.start + boundary - copy.source.start;
                if source.kind == Kind::Hidden {
                    hidden_if::<true>(output, rendered, source.source.clone());
                } else {
                    push(
                        output,
                        Run {
                            kind: source.kind,
                            rendered: rendered..rendered,
                            source: source.source.clone(),
                        },
                    );
                }
            }
            continue;
        }
        let start = copy.source.start.max(source.rendered.start);
        let end = copy.source.end.min(source.rendered.end);
        if start < end {
            push(
                output,
                Run {
                    kind: source.kind,
                    rendered: copy.rendered.start + start - copy.source.start
                        ..copy.rendered.start + end - copy.source.start,
                    source: source.source_slice(start..end),
                },
            );
        }
    }
}

/// The readable-glyph invariant's classes for a painted glyph that no copied
/// or replacement run backs. Every other painted glyph is readable text and
/// must have such a run; whitespace is not a painted glyph.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Sourceless {
    /// Pure decoration, never a stop: table borders and rule rows, block
    /// frames and the source gutter (box drawing), the wrap mark, fold marks,
    /// the anchor flag, and Markdown quote markers repeated on a wrapped row.
    Decoration,
    /// Allowlisted until C1160 makes them readable text with stops: heading
    /// level numbers and the TODO marker shown beside its keyword.
    PendingIndicator,
}

/// Classifies a painted glyph without a source-bearing run. `lead` says that
/// only quote markers and spaces precede it on its row.
#[cfg(test)]
pub(crate) fn sourceless_class(glyph: char, lead: bool) -> Option<Sourceless> {
    match glyph {
        '\u{2500}'..='\u{257f}' | '↪' | '⤷' | '…' | '↴' | '🏳' => {
            Some(Sourceless::Decoration)
        }
        '>' if lead => Some(Sourceless::Decoration),
        '₀'..='₉' | '☐' | '◧' | '⧗' | '☑' | '☒' => Some(Sourceless::PendingIndicator),
        _ => None,
    }
}

pub(crate) fn copy_if<const RECORD: bool>(
    out: &mut String,
    runs: &mut Vec<Run>,
    text: &str,
    source: usize,
) {
    if RECORD {
        copy(out, runs, text, source);
    } else {
        out.push_str(text);
    }
}

#[cfg(test)]
mod tests;
