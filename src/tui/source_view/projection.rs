//! Source adapter for the shared literal-row projector. Reflow owns geometry;
//! the syntax cache remains a width-independent buffer resource.
use super::*;

pub(super) struct LiteralProjection {
    pub lines: Vec<buffer::LiteralLine>,
    pub columns: Vec<Vec<usize>>,
    pub links: HashMap<usize, CommentLinks>,
    pub width: usize,
}

impl LiteralProjection {
    pub fn prepare(
        source: &[u8],
        width: usize,
        permit: Option<&WorkerPermit>,
    ) -> Result<Self, String> {
        let mut result = Self {
            lines: Vec::new(),
            columns: Vec::new(),
            links: HashMap::new(),
            width,
        };
        for (index, raw) in std::str::from_utf8(source)
            .unwrap_or("")
            .lines()
            .enumerate()
        {
            if let Some(permit) = permit {
                permit.check()?;
            }
            let links = CommentLinks::parse(raw, 0);
            let text = if links.is_empty() {
                std::borrow::Cow::Borrowed(raw)
            } else {
                std::borrow::Cow::Owned(links.style(raw))
            };
            let projected = buffer::LiteralLine::project(&text, width);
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
        Ok(result)
    }
}
