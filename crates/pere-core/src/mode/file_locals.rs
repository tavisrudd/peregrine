//! Emacs file-local variables: the `-*- ... -*-` line and the trailing
//! `Local Variables:` block, read as plain `name: value` pairs over the
//! bounded head and tail of already loaded bytes. Syntax only: mode
//! selection ([`super::detection`]) and each variable's consumer apply
//! their own rules to the pairs, and nothing is evaluated.

/// How many bytes at each end of a file the scan reads.
pub const PROBE_BYTES: usize = 4096;

/// The first and last [`PROBE_BYTES`] of `content` as text, each cut at a
/// whole character; invalid UTF-8 inside a window leaves it empty.
pub(super) fn windows(content: &[u8]) -> (&str, &str) {
    let prefix = &content[..content.len().min(PROBE_BYTES)];
    let head = match std::str::from_utf8(prefix) {
        Ok(text) => text,
        Err(error) if error.error_len().is_none() => {
            std::str::from_utf8(&prefix[..error.valid_up_to()]).unwrap_or_default()
        }
        Err(_) => "",
    };
    let mut start = content.len().saturating_sub(PROBE_BYTES);
    while content.get(start).is_some_and(|byte| byte & 0xc0 == 0x80) {
        start += 1;
    }
    let tail = std::str::from_utf8(&content[start..]).unwrap_or_default();
    (head, tail)
}

/// What a `-*- ... -*-` line holds.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Cookie<'a> {
    /// `-*- org -*-`: a bare mode name.
    Name(&'a str),
    /// `-*- mode: org; fill-column: 72 -*-`: the text between the markers.
    Pairs(&'a str),
}

impl<'a> Cookie<'a> {
    /// The line's `name: value` pairs in order; a bare name has none.
    pub(super) fn pairs(&self) -> impl Iterator<Item = (&'a str, &'a str)> + use<'a> {
        let body = match *self {
            Self::Pairs(body) => body,
            Self::Name(_) => "",
        };
        body.split(';').filter_map(pair)
    }
}

/// One `name: value` item, both trimmed.
fn pair(item: &str) -> Option<(&str, &str)> {
    item.split_once(':')
        .map(|(name, value)| (name.trim(), value.trim()))
}

/// The `-*-` line: the first line, or the second after `#!`.
pub(super) fn cookie(head: &str) -> Option<Cookie<'_>> {
    let mut lines = head.lines();
    let first = lines.next()?.trim_start_matches('\u{feff}');
    let line = if first.starts_with("#!") {
        lines.next()?
    } else {
        first
    };
    let (_, remaining) = line.split_once("-*-")?;
    let (body, _) = remaining.split_once("-*-")?;
    Some(if body.contains(':') {
        Cookie::Pairs(body)
    } else {
        Cookie::Name(body)
    })
}

/// A complete `Local Variables:` block: the lines between its opening line
/// and `End:`, each wrapped in the opening line's prefix and suffix.
pub(super) struct Block<'a> {
    lines: &'a str,
    prefix: &'a str,
    suffix: &'a str,
}

impl<'a> Block<'a> {
    /// The block's `name: value` pairs in order.
    pub(super) fn pairs(&self) -> impl Iterator<Item = (&'a str, &'a str)> + use<'a> {
        let (prefix, suffix) = (self.prefix, self.suffix);
        self.lines
            .lines()
            .filter_map(move |line| pair(line.strip_prefix(prefix)?.strip_suffix(suffix)?.trim()))
    }
}

/// The last `Local Variables:` block in `tail`. Every line up to `End:`
/// carries the prefix and suffix of the opening line; a line that does not,
/// or a block with no `End:`, is no block.
pub(super) fn local_variables(tail: &str) -> Option<Block<'_>> {
    let (before, remaining) = tail.rsplit_once("Local Variables:")?;
    let prefix = before.rsplit_once('\n').map_or(before, |(_, line)| line);
    let (suffix, lines) = remaining.split_once('\n')?;
    let suffix = suffix.trim_end_matches('\r');
    let mut end = 0;
    for line in lines.split_inclusive('\n') {
        let bare = line.trim_end_matches('\n').trim_end_matches('\r');
        let value = bare.strip_prefix(prefix)?.strip_suffix(suffix)?.trim();
        if value.eq_ignore_ascii_case("End:") {
            return Some(Block {
                lines: &lines[..end],
                prefix,
                suffix,
            });
        }
        end += line.len();
    }
    None
}

/// The value `content` gives the variable `name` (case-sensitive, as Emacs
/// symbols are): the last one in the `Local Variables:` block, else the
/// last one on the `-*-` line, as Emacs applies the line first.
pub fn variable<'a>(content: &'a [u8], name: &str) -> Option<&'a str> {
    let (head, tail) = windows(content);
    let last = |pairs: &mut dyn Iterator<Item = (&'a str, &'a str)>| {
        pairs
            .filter(|(key, _)| *key == name)
            .last()
            .map(|(_, value)| value)
    };
    local_variables(tail)
        .and_then(|block| last(&mut block.pairs()))
        .or_else(|| last(&mut cookie(head)?.pairs()))
}

#[cfg(test)]
mod tests;
