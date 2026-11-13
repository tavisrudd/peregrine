//! One qualifier compiled by the viewer and the outline guest fixture.
use super::{LabelSpan, QUALIFIED_MAX};

pub(crate) fn qualify(
    parent: Option<(&str, &[LabelSpan])>,
    label: &str,
    spans: &[LabelSpan],
) -> (String, Vec<LabelSpan>) {
    qualify_with_separator(" / ", parent, label, spans)
}

/// Keep the nearest complete ancestor suffix within QUALIFIED_MAX. An empty
/// separator has no component boundary, so an oversized parent is elided whole.
/// Labels and their semantic spans retain their own byte coordinates.
pub(crate) fn qualify_with_separator(
    separator: &str,
    parent: Option<(&str, &[LabelSpan])>,
    label: &str,
    label_spans: &[LabelSpan],
) -> (String, Vec<LabelSpan>) {
    let prefix_text;
    let elided = if separator == " / " {
        "… / "
    } else {
        prefix_text = ["…", separator].concat();
        &prefix_text
    };
    // Spans start at or after `from` in their text, which begins at `to` in
    // the qualified name.
    let moved = |from: usize, to: usize| {
        move |span: &LabelSpan| LabelSpan {
            bytes: span.bytes.start - from + to..span.bytes.end - from + to,
            role: span.role,
        }
    };
    let Some((parent, parent_spans)) = parent else {
        return (label.to_owned(), label_spans.to_vec());
    };
    let tail = separator.len() + label.len();
    // The start of the parent's part that is kept, and what goes before it.
    let (keep, prefix) = if parent.len() + tail <= QUALIFIED_MAX {
        (0, "")
    } else {
        let room = QUALIFIED_MAX.saturating_sub(elided.len() + tail);
        let fits = (!separator.is_empty())
            .then(|| {
                parent
                    .match_indices(separator)
                    .map(|(at, _)| at + separator.len())
                    .find(|start| parent.len() - start <= room)
            })
            .flatten();
        match fits {
            Some(start) => (start, elided),
            None => {
                let mut qualified = String::with_capacity(elided.len() + label.len());
                qualified.push_str(elided);
                qualified.push_str(label);
                let spans = label_spans.iter().map(moved(0, elided.len())).collect();
                return (qualified, spans);
            }
        }
    };
    let kept = &parent[keep..];
    let mut qualified = String::with_capacity(prefix.len() + kept.len() + tail);
    qualified.push_str(prefix);
    qualified.push_str(kept);
    qualified.push_str(separator);
    let label_at = qualified.len();
    qualified.push_str(label);
    let spans = parent_spans
        .iter()
        .filter(|span| span.bytes.start >= keep)
        .map(moved(keep, prefix.len()))
        .chain(label_spans.iter().map(moved(0, label_at)))
        .collect();
    (qualified, spans)
}
