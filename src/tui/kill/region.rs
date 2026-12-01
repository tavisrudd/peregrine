//! One rendered-region collector over the existing search row producers.
use super::{CopyContext, CopyKind, kill_new};
use crate::provenance::{Kind, Role, Run};
use crate::tui::frame_state::SessionRuntime;
use crate::tui::presenter::CLIPBOARD_LIMIT;
use crate::tui::search_ui::{SearchRows, SearchTextProducer};
use crate::tui::window::RegionWindow;
use std::{io::Write, ops::Range};

const TEXT_LIMIT: usize = CLIPBOARD_LIMIT / 4 * 3;

pub(in crate::tui) fn append(output: &mut String, text: &str) -> Result<(), String> {
    if text.len() > TEXT_LIMIT.saturating_sub(output.len()) {
        return Err("Not copied: region is too long for the terminal clipboard".to_owned());
    }
    output.push_str(text);
    Ok(())
}

// Source-bearing displayed content is selected by the shared provenance rule.
fn copy_span(run: &Run, range: &Range<usize>) -> Option<Range<usize>> {
    run.rendered_intersection(range)
}

pub(in crate::tui) fn collect(
    rows: &mut impl SearchRows,
    source: &str,
    range: Range<usize>,
) -> Result<String, String> {
    collect_with(rows, source, range, |_, _| false)
}

pub(in crate::tui) fn collect_with(
    rows: &mut impl SearchRows,
    source: &str,
    range: Range<usize>,
    soft_break: impl Fn(usize, usize) -> bool,
) -> Result<String, String> {
    let mut output = String::new();
    let mut runs = Vec::new();
    let mut previous = None;
    for row in rows.row_range() {
        let Some(producer) = rows.producer(row, true) else {
            continue;
        };
        runs.clear();
        producer.displayed_runs(&mut runs);
        let row_start = runs
            .iter()
            .find(|run| run.kind.has_source())
            .map(|run| run.source.start);
        let row_previous = previous;
        let mut started = false;
        let mut separator = false;
        let mut indent = None;
        for run in &runs {
            match run.kind {
                Kind::Decoration(Role::CellSeparator) => {
                    separator = started;
                    continue;
                }
                Kind::Decoration(Role::ItemIndent)
                    if row_start.is_some_and(|at| range.start <= at) =>
                {
                    indent = Some(run.rendered.clone());
                }
                _ => {}
            }
            if !run.kind.has_source() {
                continue;
            }
            let selected = copy_span(run, &range);
            let blank = run.kind == Kind::Copied
                && run.source.is_empty()
                && range.contains(&run.source.start);
            if blank || (run.source.start < range.end && range.start < run.source.end) {
                let mut end = run.source.end.min(range.end);
                // Hidden physical line endings still separate literal rows.
                if run.kind == Kind::Hidden {
                    let hidden = &source[run.source.start.max(range.start)..end];
                    end -= hidden.len() - hidden.trim_end_matches(['\r', '\n']).len();
                }
                previous = Some(end);
            }
            if selected.is_none() && !blank {
                continue;
            }
            if !started {
                if let Some((end, start)) = row_previous.zip(row_start) {
                    let gap = source.get(end..start).unwrap_or("");
                    if gap.contains('\n') {
                        append(&mut output, if soft_break(end, start) { " " } else { "\n" })?;
                    } else if !gap.is_empty() && gap.chars().all(char::is_whitespace) {
                        append(&mut output, gap)?;
                    }
                }
                if let Some(span) = indent.take() {
                    append(&mut output, &producer.displayed_text()[span])?;
                }
                started = true;
            }
            if separator {
                append(&mut output, "\t")?;
                separator = false;
            }
            if let Some(span) = selected {
                append(&mut output, &producer.displayed_text()[span])?;
            }
        }
    }
    if previous.is_some_and(|end| {
        source
            .get(end..range.end)
            .is_some_and(|tail| tail.contains('\n'))
    }) {
        append(&mut output, "\n")?;
    }
    Ok(output)
}

/// Capture once through the same region authority as painting.
pub(in crate::tui) fn run(runtime: &mut SessionRuntime, output: &mut impl Write, visible: bool) {
    let nav = &mut runtime.navigation;
    let view = nav.selected_view();
    let Some(region) = view.region_capture(&view.frame_layout(), nav.selected_id) else {
        nav.echo("No active region".to_owned());
        return;
    };
    let Some(accessible) = view.command_accessible_range() else {
        return;
    };
    let bytes = region.bytes.start.max(accessible.start)..region.bytes.end.min(accessible.end);
    if bytes.is_empty() {
        nav.echo("No accessible region".to_owned());
        return;
    }
    let clamped = bytes != region.bytes;
    let marks = view.region_marks().cloned();
    let context = CopyContext {
        kind: CopyKind::Region(clamped),
        path: None,
        revision: None,
        buffer_name: None,
        mode: nav.major_mode(),
        line: None,
        heading: None,
    };
    match nav.selected_view_mut().command_region_text(bytes, visible) {
        Ok(text) => {
            if kill_new(
                nav,
                &mut runtime.frame.display.presenter,
                output,
                &text,
                &context,
            ) && let Some(marks) = marks
            {
                marks.activate(false);
            }
        }
        Err(reason) => nav.echo(reason),
    }
}

#[cfg(test)]
mod tests;
