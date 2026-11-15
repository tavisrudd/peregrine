//! One qualifier compiled by the viewer and the outline guest fixture.
use super::{LabelSpan, QUALIFIED_MAX};

pub(crate) type Qualified = (String, Vec<LabelSpan>);
pub(crate) type Reservation = fn(usize, usize) -> Result<Qualified, String>;

/// Reserve both complete outputs before qualification writes either one.
pub(crate) fn reserve(bytes: usize, slots: usize) -> Result<Qualified, String> {
    let mut text = String::new();
    text.try_reserve_exact(bytes)
        .map_err(|_| "Outline allocation refused")?;
    let mut spans = Vec::new();
    spans
        .try_reserve_exact(slots)
        .map_err(|_| "Outline allocation refused")?;
    Ok((text, spans))
}

pub(crate) fn qualify(
    parent: Option<(&str, &[LabelSpan])>,
    label: &str,
    spans: &[LabelSpan],
) -> Qualified {
    let reserve: Reservation = reserve;
    try_qualify_with_separator(" / ", parent, label, spans, reserve)
        .expect("Built-in outline qualification allocation refused")
}

/// Keep the nearest complete ancestor suffix within QUALIFIED_MAX. An empty
/// separator has no component boundary, so an oversized parent is elided whole.
/// The storage callback charges and reserves the complete requested capacities;
/// it returns empty outputs with at least those capacities, or refuses them.
pub(crate) fn try_qualify_with_separator(
    separator: &str,
    parent: Option<(&str, &[LabelSpan])>,
    label: &str,
    label_spans: &[LabelSpan],
    storage: impl FnOnce(usize, usize) -> Result<Qualified, String>,
) -> Result<Qualified, String> {
    let overflow = "Outline qualification capacity overflow";
    let tail = separator.len().checked_add(label.len()).ok_or(overflow)?;
    let elided_len = "…".len().checked_add(separator.len()).ok_or(overflow)?;
    // Retain the original text and span slice, plus the cut offset. The elision
    // prefix is emitted directly into the final string, without a temporary.
    let (kept, elided) = match parent {
        None => (None, false),
        Some((text, spans)) if text.len().checked_add(tail).ok_or(overflow)? <= QUALIFIED_MAX => {
            (Some((text, spans, 0)), false)
        }
        Some((text, spans)) => {
            let room = QUALIFIED_MAX.saturating_sub(elided_len.checked_add(tail).ok_or(overflow)?);
            let fits = (!separator.is_empty())
                .then(|| {
                    text.match_indices(separator)
                        .map(|(at, _)| at + separator.len())
                        .find(|start| text.len() - start <= room)
                })
                .flatten();
            (fits.map(|start| (text, spans, start)), true)
        }
    };
    let prefix_len = if elided { elided_len } else { 0 };
    let kept_len = kept.map_or_default(|(text, _, start)| text.len() - start);
    let label_at = prefix_len
        .checked_add(kept_len)
        .and_then(|n| n.checked_add(if kept.is_some() { separator.len() } else { 0 }))
        .ok_or(overflow)?;
    let bytes = label_at.checked_add(label.len()).ok_or(overflow)?;
    let inherited = kept.map_or_default(|(_, spans, start)| {
        spans
            .iter()
            .filter(|span| span.bytes.start >= start)
            .count()
    });
    let slots = inherited.checked_add(label_spans.len()).ok_or(overflow)?;
    let (mut qualified, mut spans) = storage(bytes, slots)?;
    // A caller cannot turn undersized storage into implicit infallible growth.
    if !qualified.is_empty()
        || !spans.is_empty()
        || qualified.capacity() < bytes
        || spans.capacity() < slots
    {
        return Err("Outline qualification storage is undersized".into());
    }
    if elided {
        qualified.push('…');
        qualified.push_str(separator);
    }
    let moved = |span: &LabelSpan, from: usize, to: usize| LabelSpan {
        bytes: span.bytes.start - from + to..span.bytes.end - from + to,
        role: span.role,
    };
    if let Some((text, parent_spans, start)) = kept {
        qualified.push_str(&text[start..]);
        qualified.push_str(separator);
        for span in parent_spans.iter().filter(|span| span.bytes.start >= start) {
            spans.push(moved(span, start, prefix_len));
        }
    }
    qualified.push_str(label);
    for span in label_spans {
        spans.push(moved(span, 0, label_at));
    }
    Ok((qualified, spans))
}
