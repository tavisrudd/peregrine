//! CLI formatting over immutable prepared documents and source outlines.
use crate::document::OutlineDocument;
use crate::folds::Folds;
use crate::navigation_target::{InitialTarget, JumpTarget};
use crate::render::render_view_with_source_highlighting;
use crate::target_selection::{select_prepared_section, OutlineLevels};
use std::io;

/// The heading tree for `--tree`, optionally narrowed (`--zoom`) to the
/// jump target's subtree. The command line never combines `--tree` with
/// `--search`, so only a jump target is taken.
pub(crate) fn print_tree(
    source: &OutlineDocument,
    width: usize,
    target: Option<JumpTarget>,
    zoom: bool,
    color: bool,
    decorations: crate::render::Decorations,
    id_ansi: Option<&str>,
) -> io::Result<String> {
    let target_offset = match target {
        Some(jump) => {
            // Without --zoom, a line inside the file that no heading covers
            // prints the whole tree; any other target that cannot be found,
            // and any narrowing to one, is an error.
            let lenient = !zoom
                && matches!(jump, JumpTarget::Line(line)
                    if line > 0 && line <= source.lines().count());
            let section = select_prepared_section(source, &InitialTarget::Jump(jump));
            let section = if lenient {
                section.ok()
            } else {
                Some(section?)
            };
            section.and_then(|selection| selection.local_range(source).map(|range| range.start))
        }
        None => None,
    };
    let facts = source.structure();
    let scope = source.canonical_range();
    let show_drawers = target_offset.is_some_and(|offset| {
        !facts
            .headings_in_range(scope.clone(), false)
            .any(|heading| heading.offset - scope.start == offset)
    });
    let rows = facts
        .headings_in_range(scope.clone(), show_drawers)
        .map(|heading| crate::render::OutlineRow {
            offset: heading.offset - scope.start,
            level: heading.level,
            id: heading.id.as_deref(),
            title_cut: heading
                .title_cut()
                .map(|cut| (cut.start - heading.offset, cut.end - heading.offset)),
        });
    let tree = crate::render::outline_rows(
        source,
        source.literals().view(0..source.len()),
        source.todo_keywords(),
        rows,
        crate::render::render_width(width),
        true,
        decorations,
        crate::render::KeywordMarkers::Off,
        id_ansi,
    );
    let cursor = target_offset
        .and_then(|offset| {
            tree.offsets
                .iter()
                .position(|candidate| *candidate == offset)
        })
        .unwrap_or(0);
    let range = if zoom && !tree.lines.is_empty() {
        cursor..tree.levels.subtree_end(cursor)
    } else {
        0..tree.lines.len()
    };
    let mut output = String::new();
    for line in &tree.lines[range] {
        if color {
            output.push_str(line);
        } else {
            output.push_str(&ov_text::strip_ansi(line));
        }
        output.push('\n');
    }
    Ok(output)
}

pub(crate) fn print_zoomed_contents(
    source: &OutlineDocument,
    width: usize,
    target: Option<InitialTarget>,
    color: bool,
    decorations: crate::render::Decorations,
) -> io::Result<String> {
    let target =
        target.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "--zoom needs --jump"))?;
    let selected = select_prepared_section(source, &target)?;
    let range = selected
        .local_range(source)
        .expect("selection made for this preparation");
    let section = &source[range.clone()];
    // Same floor as the full `--print` preview.
    let render_width = width.max(12);
    let layout =
        crate::render::ParagraphLayout::for_mode(source.mode()).with_decorations(decorations);
    let literals = source.literals().view(range);
    // The section renders with the whole document's TODO keywords.
    let render = |show_drawers| {
        render_view_with_source_highlighting(
            section,
            render_width,
            color,
            &Folds::new(),
            show_drawers,
            true,
            layout,
            literals,
            Some(source.todo_keywords()),
        )
        .text
    };
    let mut output = render(false);
    if output.trim().is_empty() {
        output = render(true);
    }
    Ok(output)
}

/// The same source styling path for whole files and selected source excerpts.
/// Output policy is resolved by the CLI; bat must not re-decide it from stdout.
pub(crate) fn print_source_pretty(
    bytes: &[u8],
    path: &std::path::Path,
    color: bool,
    language: Option<&str>,
    syntax_theme: Option<&str>,
) -> io::Result<()> {
    let mut printer = bat::PrettyPrinter::new();
    printer
        .input(bat::Input::from_bytes(bytes).name(path))
        .line_numbers(false)
        .header(false)
        .colored_output(color);
    if let Some(language) = language {
        printer.language(language);
    }
    if let Some(syntax_theme) = syntax_theme {
        printer.theme(syntax_theme);
    }
    printer
        .print()
        .map(|_| ())
        .map_err(|error| io::Error::other(error.to_string()))
}

/// Printed `--tree` and `--zoom` output of a source buffer: its symbol tree,
/// or the subtree of the symbol the target selects, or (`--zoom` alone) that
/// symbol's own lines `line..=end_line`. The selection is the viewer's
/// ([`crate::target_selection::select_symbol`]).
pub(crate) fn print_source_outline(
    mode: &'static crate::mode::MajorMode,
    bytes: &[u8],
    target: Option<&JumpTarget>,
    tree: bool,
    zoom: bool,
) -> Result<Vec<u8>, String> {
    let lines: Vec<&[u8]> = bytes.split_inclusive(|byte| *byte == b'\n').collect();
    let (symbols, selected) = if zoom {
        let target = target.ok_or("--zoom needs --jump")?;
        // The selected symbol's subtree is all that is printed, so a name
        // need not parse the whole source.
        let (symbols, index) =
            crate::target_selection::select_source_symbol(mode, bytes, target, lines.len())?;
        (symbols, Some(index))
    } else {
        (crate::source_outline::parse(mode, bytes), None)
    };
    let mut output = Vec::new();
    if tree {
        let entries = selected.map_or(0..symbols.len(), |index| index..symbols.subtree_end(index));
        for symbol in &symbols[entries] {
            output.extend_from_slice(symbol.tree_row().as_bytes());
            output.push(b'\n');
        }
    } else if let Some(index) = selected {
        let symbol = &symbols[index];
        // The excerpt is the file's own bytes, final newline or not.
        for line in &lines[symbol.line - 1..symbol.end_line.min(lines.len())] {
            output.extend_from_slice(line);
        }
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn section_tree_and_zoom_keep_local_rows_and_subtree_limits() {
        let text = "* Before\nBody.\n* Café\n:PROPERTIES:\n:ID: node\n:END:\nBody 🏳.\n** Child\nChild body.\n* After\nOther.\n";
        let whole = OutlineDocument::from_source(&crate::mode::ORG_MODE, text, Path::new("n.org"));
        let start = whole.find("* Café").unwrap();
        let end = whole.find("* After").unwrap();
        let section = whole.section(start..end);
        let tree = print_tree(&section, 54, None, false, false, Default::default(), None).unwrap();
        assert!(tree.contains("Café") && tree.contains("Child") && tree.contains("[node]"));
        assert!(!tree.contains("Before") && !tree.contains("After"));
        let narrowed = print_tree(
            &section,
            100,
            Some(JumpTarget::Heading("Child".into())),
            true,
            false,
            Default::default(),
            None,
        )
        .unwrap();
        assert!(narrowed.contains("Child") && !narrowed.contains("Café"));
        let zoom = print_zoomed_contents(
            &section,
            54,
            Some(InitialTarget::Jump(JumpTarget::Id("node".into()))),
            false,
            Default::default(),
        )
        .unwrap();
        assert!(zoom.contains("Body 🏳.") && zoom.contains("Child body."));
        assert!(!zoom.contains("Other."));
    }
}
