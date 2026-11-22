//! Bounded projection of selected source content, with one origin per copied run.
use super::{Block, Entry, Source, append_copy, source_line, source_text, status};
use crate::document::OrgCapabilities as _;
use crate::document::literals::{LiteralSpan, Literals};
use crate::document::origins::{Mapping, Run};
use crate::document::prepared_text::Projection;
use crate::org_node::{FileSpot, OrgBlock, file_link, write_blocks};
use crate::worker::WorkerPermit;
use std::{borrow::Cow, sync::Arc};

const MAX_INCLUDE_BYTES: usize = 256 * 1024;
const MAX_INCLUDE_LINES: usize = 2000;
const MAX_INCLUDE_ENTRIES: usize = 20;

pub(super) fn present(
    permit: &WorkerPermit,
    host: &Arc<Source>,
    block: &Block,
    selected: &[&Entry],
    total: usize,
    catalog: &pere_core::mode::Catalog,
) -> Result<(Projection<'static>, Vec<Run>), String> {
    let host_path = host
        .resource
        .producer
        .as_ref()
        .map_or(&host.path, |context| &context.document.path);
    if selected
        .iter()
        .take(MAX_INCLUDE_ENTRIES)
        .any(|entry| entry.source.path == *host_path)
    {
        return Err("include cycle: query selected its containing document".into());
    }
    let parent_depth = crate::org_scan::lines(&source_text(host)[..block.range.start])
        .filter_map(|line| match line.kind {
            crate::org_scan::LineKind::Heading(heading) => Some(heading.level),
            _ => None,
        })
        .last()
        .unwrap_or(0);
    let mut out = String::new();
    let mut runs = Vec::new();
    let mut literals = Vec::new();
    let mut lines = 0;
    let mut count = 0;
    let mut truncated = selected.len() < total || selected.len() > MAX_INCLUDE_ENTRIES;
    for entry in selected.iter().take(MAX_INCLUDE_ENTRIES) {
        permit.check()?;
        let source = &entry.source;
        let range = entry.start..entry.range.end;
        let nested = match catalog.mode_for(&source.path).query_blocks() {
            Some(capability) => capability.blocks(source_text(source), permit)?,
            None => Vec::new(),
        };
        let base_depth = crate::org_scan::lines(&source_text(source)[range.clone()])
            .find_map(|line| match line.kind {
                crate::org_scan::LineKind::Heading(heading) => Some(heading.level),
                _ => None,
            })
            .unwrap_or(1);
        if entry.value("@title").map_or_default(str::len)
            + source.path.as_os_str().len()
            + out.len()
            + 512
            > MAX_INCLUDE_BYTES
        {
            truncated = true;
            break;
        }
        let label = write_blocks(
            &[OrgBlock::Paragraph(vec![
                file_link(
                    &source.path,
                    Some(FileSpot::Line(source_line(source, entry.start))),
                    entry.value("@title"),
                )
                .into(),
            ])],
            128,
        );
        append_generated(
            &mut out,
            &mut runs,
            &mut literals,
            host,
            block.range.start,
            label,
        );
        let mut skip_to = 0;
        for line in crate::org_scan::lines(&source_text(source)[range.clone()]) {
            permit.check()?;
            let byte = range.start + line.offset;
            if byte < skip_to {
                continue;
            }
            if lines == MAX_INCLUDE_LINES || out.len() + 512 >= MAX_INCLUDE_BYTES {
                truncated = true;
                break;
            }
            if let Some(query) = nested.iter().find(|query| query.range.contains(&byte)) {
                append_generated(
                    &mut out,
                    &mut runs,
                    &mut literals,
                    source,
                    byte,
                    status("Nested query suppressed (include depth is one)"),
                );
                skip_to = query.range.end;
                continue;
            }
            let end = source
                .resource
                .line_starts
                .get(source_line(source, byte))
                .copied()
                .unwrap_or(source_text(source).len())
                .min(range.end);
            let extra = match line.kind {
                crate::org_scan::LineKind::Heading(heading) => {
                    let target =
                        (parent_depth + 1 + heading.level.saturating_sub(base_depth)).min(64);
                    Some((heading.level, target))
                }
                _ => None,
            };
            let size = end - byte + extra.map_or_default(|(old, new)| new.saturating_sub(old));
            if lines == MAX_INCLUDE_LINES || out.len() + size + 512 > MAX_INCLUDE_BYTES {
                truncated = true;
                break;
            }
            lines += 1;
            if let Some((old, new)) = extra {
                let start = out.len();
                out.extend(std::iter::repeat_n('*', new));
                out.push_str(&source_text(source)[byte + old..end]);
                runs.push(Run {
                    prepared: start..start + new,
                    source: source.clone(),
                    mapping: Mapping::Anchor { offset: byte },
                });
                if start + new < out.len() {
                    runs.push(Run {
                        prepared: start + new..out.len(),
                        source: source.clone(),
                        mapping: Mapping::Copied { start: byte + old },
                    });
                }
            } else {
                append_copy(&mut out, &mut runs, source, byte..end);
            }
        }
        count += 1;
        append_generated(
            &mut out,
            &mut runs,
            &mut literals,
            host,
            block.range.start,
            status(""),
        );
        if lines == MAX_INCLUDE_LINES || out.len() + 512 >= MAX_INCLUDE_BYTES {
            break;
        }
    }
    if total == 0 {
        append_generated(
            &mut out,
            &mut runs,
            &mut literals,
            host,
            block.range.start,
            status("No matches"),
        );
    } else if truncated || count < selected.len() {
        append_generated(
            &mut out,
            &mut runs,
            &mut literals,
            host,
            block.range.start,
            status(&format!(
                "Include truncated: {count} entries, {lines} source lines (20 entries, 2000 lines, 256 KiB maximum)"
            )),
        );
    }
    Ok((
        Projection {
            anchors: Default::default(),
            appearance: Vec::new(),
            actions: Default::default(),
            text: Cow::Owned(out),
            literals: Literals::new(literals),
            source_spans: Vec::new(),
            origins: None,
        },
        runs,
    ))
}

fn append_generated(
    out: &mut String,
    runs: &mut Vec<Run>,
    literals: &mut Vec<LiteralSpan>,
    source: &Arc<Source>,
    byte: usize,
    projection: Projection<'_>,
) {
    let start = out.len();
    out.push('\n');
    let payload = out.len();
    out.push_str(&projection.text);
    out.push('\n');
    literals.extend(projection.literal_view().iter().map(|mut span| {
        span.start += payload;
        span.end += payload;
        span
    }));
    runs.push(Run {
        prepared: start..out.len(),
        source: source.clone(),
        mapping: Mapping::Anchor { offset: byte },
    });
}
