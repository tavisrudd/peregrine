//! Untrusted ranges are validated before materialization. Allocation accounting
//! includes metadata slots and strings, including empty alias slots.
use crate::{
    source_outline::{qualify_with_separator, LabelRole, LabelSpan, Outcome, Symbol},
    worker::WorkerPermit,
};
use std::mem::size_of;
const MALFORMED: &str = "Malformed packed outline";
const HEADER: usize = 6;
const RECORD: usize = 16;
const STRING_MAX: usize = 1024;

struct Budget(usize);
impl Budget {
    fn new(words: &[u32], heap: &[u8], source: &[u8]) -> Result<Self, String> {
        let bytes = words
            .len()
            .checked_mul(4)
            .and_then(|n| n.checked_add(heap.len()))
            .and_then(|n| n.checked_add(source.len()))
            .and_then(|n| n.checked_mul(32))
            .and_then(|n| n.checked_add(64 << 10))
            .ok_or(MALFORMED)?;
        Ok(Self(bytes.min(256 << 20)))
    }
    fn charge(&mut self, bytes: usize) -> Result<(), String> {
        self.0 = self
            .0
            .checked_sub(bytes)
            .ok_or("Outline allocation budget exceeded")?;
        Ok(())
    }
    fn vector<T>(&mut self, count: usize) -> Result<Vec<T>, String> {
        self.charge(count.checked_mul(size_of::<T>()).ok_or(MALFORMED)?)?;
        let mut result = Vec::new();
        result
            .try_reserve_exact(count)
            .map_err(|_| "Outline allocation refused")?;
        Ok(result)
    }
    fn string(&mut self, value: &str) -> Result<String, String> {
        self.charge(value.len())?;
        let mut result = String::new();
        result
            .try_reserve_exact(value.len())
            .map_err(|_| "Outline allocation refused")?;
        result.push_str(value);
        Ok(result)
    }
}
struct Fact<'a> {
    line: usize,
    end: usize,
    depth: usize,
    flags: u32,
    name: &'a str,
    label: &'a str,
    scope: Option<&'a str>,
    aliases: &'a [u32],
    spans: &'a [u32],
    parent: Option<usize>,
}
fn text(bytes: &[u8], at: u32, len: u32, limit: usize) -> Result<&str, String> {
    let start = at as usize;
    let length = len as usize;
    if length > limit {
        return Err(MALFORMED.into());
    }
    let end = start.checked_add(length).ok_or(MALFORMED)?;
    for boundary in [start, end] {
        if bytes.get(boundary).is_some_and(|byte| byte & 0xc0 == 0x80) {
            return Err(MALFORMED.into());
        }
    }
    // Empty ranges must also fall on character boundaries; validating an
    // empty borrowed slice alone would accept the middle of a character.
    std::str::from_utf8(bytes.get(start..end).ok_or(MALFORMED)?).map_err(|_| MALFORMED.into())
}
fn ranged<'a>(range: &[u32], source: &'a [u8], heap: &'a [u8]) -> Result<&'a str, String> {
    let bytes = match range[0] {
        0 => source,
        1 => heap,
        _ => return Err(MALFORMED.into()),
    };
    text(bytes, range[1], range[2], STRING_MAX)
}
fn tick(permit: &WorkerPermit, n: usize) -> Result<(), String> {
    if n.is_multiple_of(256) {
        permit.check()?;
    }
    Ok(())
}
pub(super) fn decode(words: &[u32], heap: &[u8], source: &[u8], permit: &WorkerPermit) -> Outcome {
    permit.check()?;
    if words.len() < HEADER || words[0] != 0x504f5554 || words[1] != 1 || words[5] != 0 {
        return Err(MALFORMED.into());
    }
    let count = words[2] as usize;
    if count > source.len().checked_add(1).ok_or(MALFORMED)?
        || count > (words.len() - HEADER) / RECORD
    {
        return Err(MALFORMED.into());
    }
    let separator = text(heap, words[3], words[4], 64)?;
    let mut budget = Budget::new(words, heap, source)?;
    let mut facts = budget.vector::<Fact<'_>>(count)?;
    let mut parents = budget.vector::<usize>(count)?;
    let mut lines = usize::from(!source.is_empty());
    for chunk in source.chunks(64 << 10) {
        permit.check()?;
        lines += chunk.iter().filter(|&&b| b == b'\n').count();
    }
    // Match ResourceData's physical line index, not its separate EOF point.
    // The newline just counted does not create another displayed line.
    if source.last() == Some(&b'\n') {
        lines -= 1;
    }
    let mut at = HEADER;
    let mut last_line = 1;
    for entry in 0..count {
        tick(permit, entry)?;
        let fixed_end = at.checked_add(RECORD).ok_or(MALFORMED)?;
        let fixed = words.get(at..fixed_end).ok_or(MALFORMED)?;
        let aliases = fixed[14] as usize;
        let spans = fixed[15] as usize;
        let alias_words = aliases.checked_mul(3).ok_or(MALFORMED)?;
        let span_words = spans.checked_mul(3).ok_or(MALFORMED)?;
        let length = RECORD
            .checked_add(alias_words)
            .and_then(|n| n.checked_add(span_words))
            .ok_or(MALFORMED)?;
        if fixed[0] as usize != length || fixed[4] & !1 != 0 {
            return Err(MALFORMED.into());
        }
        let end = at.checked_add(length).ok_or(MALFORMED)?;
        let record = words.get(at..end).ok_or(MALFORMED)?;
        let (line, end_line, depth) = (fixed[1] as usize, fixed[2] as usize, fixed[3] as usize);
        if line < last_line || end_line < line || end_line > lines || depth > parents.len() {
            return Err(MALFORMED.into());
        }
        parents.truncate(depth);
        let parent = parents.last().copied();
        if parent.is_some_and(|p| end_line > facts[p].end) {
            return Err(MALFORMED.into());
        }
        parents.push(entry);
        last_line = line;
        let name = ranged(&fixed[5..8], source, heap)?;
        let label = if fixed[8] == 2 && fixed[9] == 0 && fixed[10] == 0 {
            name
        } else {
            ranged(&fixed[8..11], source, heap)?
        };
        let scope = if fixed[11] == 2 && fixed[12] == 0 && fixed[13] == 0 {
            None
        } else {
            Some(ranged(&fixed[11..14], source, heap)?)
        };
        let alias_data = &record[RECORD..RECORD + alias_words];
        for (i, range) in alias_data.as_chunks::<3>().0.iter().enumerate() {
            tick(permit, i)?;
            ranged(range, source, heap)?;
        }
        let span_data = &record[RECORD + alias_words..];
        let mut previous = 0;
        for (i, span) in span_data.as_chunks::<3>().0.iter().enumerate() {
            tick(permit, i)?;
            let (start, end) = (span[0] as usize, span[1] as usize);
            if start < previous || start >= end || label.get(start..end).is_none() || span[2] > 1 {
                return Err(MALFORMED.into());
            }
            previous = end;
        }
        facts.push(Fact {
            line,
            end: end_line,
            depth,
            flags: fixed[4],
            name,
            label,
            scope,
            aliases: alias_data,
            spans: span_data,
            parent,
        });
        at = end;
    }
    if at != words.len() {
        return Err(MALFORMED.into());
    }
    let mut symbols: Vec<Symbol> = budget.vector(count)?;
    for (i, fact) in facts.iter().enumerate() {
        tick(permit, i)?;
        let mut aliases = budget.vector(fact.aliases.len() / 3)?;
        for (i, range) in fact.aliases.as_chunks::<3>().0.iter().enumerate() {
            tick(permit, i)?;
            aliases.push(budget.string(ranged(range, source, heap)?)?);
        }
        let mut spans = budget.vector(fact.spans.len() / 3)?;
        for (i, span) in fact.spans.as_chunks::<3>().0.iter().enumerate() {
            tick(permit, i)?;
            spans.push(LabelSpan {
                bytes: span[0] as usize..span[1] as usize,
                role: if span[2] == 0 {
                    LabelRole::Keyword
                } else {
                    LabelRole::Name
                },
            });
        }
        let parent = fact
            .parent
            .map(|at| (&symbols[at].qualified[..], &symbols[at].qualified_spans[..]));
        let parent_bytes = parent.map_or(0, |p| p.0.len());
        let parent_spans = parent.map_or(0, |p| p.1.len());
        let bytes = parent_bytes
            .checked_add(fact.label.len())
            .and_then(|n| n.checked_add(separator.len() * 2 + 3))
            .ok_or(MALFORMED)?;
        let slots = parent_spans.checked_add(spans.len()).ok_or(MALFORMED)?;
        // Filtered inherited spans give collect a lower size hint. Geometric
        // growth can exceed the next power of two when that hint is not itself
        // a power of two; twice the total bounds every growth step.
        let slots = if slots == 0 {
            0
        } else {
            slots.checked_mul(2).ok_or(MALFORMED)?.max(4)
        };
        budget.charge(
            bytes
                .checked_add(slots.checked_mul(size_of::<LabelSpan>()).ok_or(MALFORMED)?)
                .ok_or(MALFORMED)?,
        )?;
        // Non-default elision-prefix construction is also charged, before the
        // shared qualifier allocates it.
        budget.charge(separator.len() + 3)?;
        permit.check()?;
        let (qualified, qualified_spans) =
            qualify_with_separator(separator, parent, fact.label, &spans);
        symbols.push(Symbol {
            preamble: fact.flags & 1 != 0,
            line: fact.line,
            end_line: fact.end,
            depth: fact.depth,
            label: budget.string(fact.label)?,
            name: budget.string(fact.name)?,
            scope: fact.scope.map(|s| budget.string(s)).transpose()?,
            aliases,
            label_spans: spans,
            qualified,
            qualified_spans,
        });
    }
    permit.check()?;
    Ok(symbols)
}

#[cfg(test)]
mod tests;
