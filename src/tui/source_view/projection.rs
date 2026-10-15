//! Source adapter for the shared literal-row projector. Reflow owns geometry;
//! the syntax cache remains a width-independent buffer resource.
use super::*;

pub(super) struct LiteralProjection {
    pub lines: Vec<buffer::LiteralLine>,
    pub columns: Vec<Vec<usize>>,
    pub counts: Arc<Vec<usize>>,
    pub links: HashMap<usize, CommentLinks>,
    pub width: usize,
    pub wrapped: bool,
    pub options: crate::tui::line_layout::WrapOptions,
}

impl LiteralProjection {
    pub fn prepare(
        source: &crate::resource::ResourceBytes,
        raw_source: &crate::resource::ResourceBytes,
        width: usize,
        wrapped: bool,
        options: crate::tui::line_layout::WrapOptions,
        syntax: Option<&'static dyn crate::mode::CommentLinks>,
        permit: Option<&WorkerPermit>,
    ) -> Result<Self, String> {
        let mut result = Self {
            lines: Vec::new(),
            columns: Vec::new(),
            counts: Arc::new(Vec::new()),
            links: HashMap::new(),
            width,
            wrapped,
            options,
        };
        let mut raw_lines = raw_source.text().unwrap_or("").split_inclusive('\n');
        for (index, raw) in source.text().unwrap_or("").lines().enumerate() {
            if let Some(permit) = permit {
                permit.check()?;
            }
            let links = CommentLinks::parse_with_syntax(raw, 0, syntax);
            let text = if links.is_empty() {
                std::borrow::Cow::Borrowed(raw)
            } else {
                std::borrow::Cow::Owned(links.style(raw))
            };
            let physical = raw_lines.next().unwrap_or("");
            let projected = if wrapped {
                buffer::LiteralLine::project_source_with_options_checked(
                    &text,
                    width,
                    buffer::LiteralSource {
                        raw: physical,
                        display: raw,
                        hidden: &links.hidden,
                    },
                    options,
                    || permit.map_or(Ok(()), WorkerPermit::check),
                )?
            } else {
                buffer::LiteralLine::project_source_for_slicing_checked(
                    &text,
                    buffer::LiteralSource {
                        raw: physical,
                        display: raw,
                        hidden: &links.hidden,
                    },
                    || permit.map_or(Ok(()), WorkerPermit::check),
                )?
            };
            let mut columns = Vec::with_capacity(projected.rows.len());
            let mut part = 0;
            let mut column = 0;
            for (source, glyph) in source_glyphs(raw, &links.hidden) {
                let next = advance_glyph(column, glyph);
                while part < projected.rows.len() && projected.rows[part].columns.start < next {
                    columns.push(source);
                    part += 1;
                }
                column = next;
            }
            columns.resize(projected.rows.len(), raw.chars().count() + 1);
            result.columns.push(columns);
            result.lines.push(projected);
            if !links.is_empty() {
                result.links.insert(index + 1, links);
            }
        }
        result.counts = Arc::new(result.lines.iter().map(|line| line.rows.len()).collect());
        Ok(result)
    }
}
