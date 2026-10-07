//! The one matcher behind every search and picker: Emacs's `orderless`.
//!
//! A query is split at whitespace into components. A candidate matches when
//! every component matches, in any order. A component is matched by the
//! default styles (literal, regexp, word prefixes; the first that matches
//! wins) unless it starts or ends with an affix character, which is removed
//! and selects one style, as in `orderless-affix-dispatch-alist`:
//!
//! | Affix | Style                                                  |
//! |-------|--------------------------------------------------------|
//! | `&`   | the rest matches the candidate's annotation            |
//! | `!`   | the candidate does not match the rest                  |
//! | `=`   | literal                                                |
//! | `^`   | literal prefix of the candidate (after leading blanks) |
//! | `,`   | initialism: initials of words, in order                |
//! | `~`   | flex: the characters in order, with gaps               |
//! | `%`   | literal with character folding (case and diacritics)   |
//!
//! A lone affix character is ignored. Matching is case-insensitive.
//! A [`Candidate`] is its text plus an optional annotation; only `&`
//! components look at the annotation, and a candidate without one is not
//! restricted by them (as in Emacs, where a table without an annotation
//! function has none to match).

use regex::{Regex, RegexBuilder};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct OccurrenceSeed {
    pub start: usize,
    pub end: usize,
    pub paint_start: usize,
    pub paint_end: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct OccurrenceScratch {
    pub occurrences: Vec<OccurrenceSeed>,
    pub paints: Vec<(usize, usize)>,
    pub boundaries: Vec<usize>,
    seeds: Vec<OccurrenceSeed>,
    paint_chars: Vec<(usize, usize)>,
    range_scratch: Vec<(usize, usize)>,
}

impl OccurrenceScratch {
    pub fn clear(&mut self) {
        self.occurrences.clear();
        self.paints.clear();
        self.boundaries.clear();
        self.seeds.clear();
        self.paint_chars.clear();
        self.range_scratch.clear();
    }

    #[cfg(test)]
    pub(super) fn retained_numeric_bytes(&self) -> usize {
        self.occurrences.capacity() * std::mem::size_of::<OccurrenceSeed>()
            + self.paints.capacity() * std::mem::size_of::<(usize, usize)>()
            + self.boundaries.capacity() * std::mem::size_of::<usize>()
            + self.seeds.capacity() * std::mem::size_of::<OccurrenceSeed>()
            + self.paint_chars.capacity() * std::mem::size_of::<(usize, usize)>()
            + self.range_scratch.capacity() * std::mem::size_of::<(usize, usize)>()
    }
}

/// What a search matches: the text, and what a picker shows beside it.
#[derive(Clone, Copy)]
pub(crate) struct Candidate<'a> {
    pub text: &'a str,
    pub annotation: Option<&'a str>,
}

impl<'a> From<&'a str> for Candidate<'a> {
    fn from(text: &'a str) -> Self {
        Self {
            text,
            annotation: None,
        }
    }
}

impl<'a> From<&'a String> for Candidate<'a> {
    fn from(text: &'a String) -> Self {
        Self::from(text.as_str())
    }
}

/// A compiled query.
pub(crate) struct Orderless {
    components: Vec<Component>,
}

enum Component {
    /// A lone affix character: matches everything.
    Ignore,
    /// Styles tried in order; the component matches when one does.
    Styles(Vec<Style>),
    Not(Box<Component>),
    /// The rest matches the annotation.
    Annotation(Box<Component>),
}

enum Style {
    Literal(Literal),
    Regex(Regex),
    Flex(Vec<char>),
    Initialism(Vec<char>),
}

#[derive(Clone, Copy)]
enum Fold {
    Case,
    /// Case and diacritics.
    Chars,
}

/// `c` as compared under `fold`: one character, or `None` for a combining
/// mark folded away. Its lower case; only U+0130 lowers to more than one
/// character, and keeps its first (`i`).
#[inline]
fn fold_char(c: char, fold: Fold) -> Option<char> {
    if c.is_ascii() {
        return Some(c.to_ascii_lowercase());
    }
    let base = match fold {
        Fold::Case => c,
        Fold::Chars => char_fold_base(c)?,
    };
    Some(base.to_lowercase().next().unwrap_or(base))
}

/// Letters that fold to a base letter, and punctuation to its plain form.
const FOLD_TABLE: &[(&str, char)] = &[
    ("ÀÁÂÃÄÅĀĂĄǍ", 'A'),
    ("àáâãäåāăąǎ", 'a'),
    ("ÇĆĈĊČ", 'C'),
    ("çćĉċč", 'c'),
    ("ĎĐ", 'D'),
    ("ďđ", 'd'),
    ("ÈÉÊËĒĔĖĘĚ", 'E'),
    ("èéêëēĕėęě", 'e'),
    ("ĜĞĠĢ", 'G'),
    ("ĝğġģ", 'g'),
    ("ĤĦ", 'H'),
    ("ĥħ", 'h'),
    ("ÌÍÎÏĨĪĬĮİǏ", 'I'),
    ("ìíîïĩīĭįıǐ", 'i'),
    ("ĴĶ", 'J'),
    ("ĵķ", 'j'),
    ("ĹĻĽĿŁ", 'L'),
    ("ĺļľŀł", 'l'),
    ("ÑŃŅŇ", 'N'),
    ("ñńņň", 'n'),
    ("ÒÓÔÕÖØŌŎŐǑ", 'O'),
    ("òóôõöøōŏőǒ", 'o'),
    ("ŔŖŘ", 'R'),
    ("ŕŗř", 'r'),
    ("ŚŜŞŠ", 'S'),
    ("śŝşš", 's'),
    ("ŢŤŦ", 'T'),
    ("ţťŧ", 't'),
    ("ÙÚÛÜŨŪŬŮŰŲǓ", 'U'),
    ("ùúûüũūŭůűųǔ", 'u'),
    ("ÝŶŸ", 'Y'),
    ("ýŷÿ", 'y'),
];

/// Punctuation that folds to the plain character.
const PUNCTUATION_FOLD: &[(&str, char)] = &[("‘’‚′", '\''), ("“”„″", '"'), ("‐‑‒–—−", '-')];

/// The character `c` compares as under character folding, or `None` for a
/// combining mark, which folds away.
fn char_fold_base(c: char) -> Option<char> {
    if c.is_ascii() {
        return Some(c);
    }
    if ('\u{300}'..='\u{36f}').contains(&c) {
        return None;
    }
    for (letters, base) in FOLD_TABLE.iter().chain(PUNCTUATION_FOLD) {
        if letters.contains(c) {
            return Some(*base);
        }
    }
    Some(c)
}

/// The end, as a character index, of the match of `needle` at the start of
/// `rest`, whose first character is character `start` of the text.
fn literal_end(rest: &str, start: usize, needle: &[char], fold: Fold) -> Option<usize> {
    let mut wanted = needle.iter().peekable();
    for (offset, c) in rest.chars().enumerate() {
        let Some(folded) = fold_char(c, fold) else {
            continue;
        };
        wanted.next_if(|want| **want == folded)?;
        if wanted.peek().is_none() {
            return Some(start + offset + 1);
        }
    }
    None
}

fn push_range(out: &mut Vec<(usize, usize)>, start: usize, end: usize, merge_adjacent: bool) {
    match out.last_mut() {
        Some(last) if merge_adjacent && last.1 == start => last.1 = end,
        _ => out.push((start, end)),
    }
}

/// A substring, or a prefix when `anchored`, of the folded text.
struct Literal {
    needle: Vec<char>,
    /// The needle as bytes when it is ASCII, for [`Literal::search_ascii`].
    ascii: Option<Vec<u8>>,
    fold: Fold,
    anchored: bool,
}

impl Literal {
    fn new(component: &str, fold: Fold, anchored: bool) -> Self {
        let needle = fold_needle(component, fold);
        let ascii = (!needle.is_empty() && needle.iter().all(char::is_ascii))
            .then(|| needle.iter().map(|c| *c as u8).collect());
        Self {
            needle,
            ascii,
            fold,
            anchored,
        }
    }

    fn search(
        &self,
        text: &str,
        out: Option<&mut Vec<(usize, usize)>>,
        merge_adjacent: bool,
    ) -> bool {
        match &self.ascii {
            // Case-insensitive bytes are the folded characters of ASCII text.
            Some(needle) if text.is_ascii() => {
                self.search_ascii(text.as_bytes(), needle, out, merge_adjacent)
            }
            _ => self.search_chars(text, out, merge_adjacent),
        }
    }

    /// The hot path of every picker: ASCII text against an ASCII needle.
    fn search_ascii(
        &self,
        text: &[u8],
        needle: &[u8],
        mut out: Option<&mut Vec<(usize, usize)>>,
        merge_adjacent: bool,
    ) -> bool {
        let mut from = 0;
        if self.anchored {
            // Document rows carry a margin: the prefix starts after it.
            from = text
                .iter()
                .take_while(|b| (**b as char).is_whitespace())
                .count();
        }
        let mut found = false;
        while let Some(rest) = text.get(from..).filter(|rest| rest.len() >= needle.len()) {
            let start = if self.anchored {
                rest[..needle.len()]
                    .eq_ignore_ascii_case(needle)
                    .then_some(0)
            } else {
                let last_start = rest.len() - needle.len() + 1;
                let (lower, upper) = (needle[0], needle[0].to_ascii_uppercase());
                let mut candidates = 0;
                loop {
                    // Find the needle's first byte, then check the rest.
                    let Some(at) = rest[candidates..last_start]
                        .iter()
                        .position(|b| *b == lower || *b == upper)
                    else {
                        break None;
                    };
                    let at = candidates + at;
                    if rest[at + 1..at + needle.len()].eq_ignore_ascii_case(&needle[1..]) {
                        break Some(at);
                    }
                    candidates = at + 1;
                }
            };
            let Some(start) = start else { break };
            found = true;
            let start = from + start;
            match out.as_deref_mut() {
                Some(out) => push_range(out, start, start + needle.len(), merge_adjacent),
                None => return true,
            }
            if self.anchored {
                break;
            }
            from = start + needle.len();
        }
        found
    }

    /// Any text, character by character under the fold.
    fn search_chars(
        &self,
        text: &str,
        mut out: Option<&mut Vec<(usize, usize)>>,
        merge_adjacent: bool,
    ) -> bool {
        let (needle, fold, anchored) = (&self.needle, self.fold, self.anchored);
        let Some(&first) = needle.first() else {
            return false;
        };
        let mut chars = text.char_indices();
        // The character index of the next character.
        let mut index = 0;
        if anchored {
            // Document rows carry a margin: the prefix starts after it.
            loop {
                let mut ahead = chars.clone();
                match ahead.next() {
                    Some((_, c)) if c.is_whitespace() => {
                        chars = ahead;
                        index += 1;
                    }
                    _ => break,
                }
            }
        }
        let mut found = false;
        while let Some((byte, c)) = chars.next() {
            let start = index;
            index += 1;
            if fold_char(c, fold) == Some(first) {
                if let Some(end) = literal_end(&text[byte..], start, needle, fold) {
                    found = true;
                    match out.as_deref_mut() {
                        Some(out) => push_range(out, start, end, merge_adjacent),
                        None => return true,
                    }
                    // Continue after the match.
                    for _ in index..end {
                        chars.next();
                    }
                    index = index.max(end);
                }
            }
            if anchored {
                break;
            }
        }
        found
    }
}

fn greedy_sequence(
    text: &str,
    needle: &[char],
    initialism: bool,
    mut matched: impl FnMut(usize),
) -> Option<(usize, usize)> {
    let mut wanted = needle.iter().peekable();
    let mut previous_word = false;
    let mut first = None;
    let mut end = 0;
    for (index, character) in text.chars().enumerate() {
        let word = character.is_alphanumeric();
        let starts_word = word && !previous_word;
        previous_word = word;
        let eligible = !initialism || starts_word;
        if eligible
            && wanted
                .next_if(|want| fold_char(character, Fold::Case) == Some(**want))
                .is_some()
        {
            first.get_or_insert(index);
            end = index + 1;
            matched(index);
        }
    }
    if wanted.peek().is_some() {
        None
    } else {
        Some((first?, end))
    }
}

impl Style {
    fn literal(component: &str, fold: Fold, anchored: bool) -> Self {
        Self::Literal(Literal::new(component, fold, anchored))
    }

    fn regex(pattern: &str) -> Option<Self> {
        RegexBuilder::new(pattern)
            .case_insensitive(true)
            .build()
            .ok()
            .map(Self::Regex)
    }

    /// Whether `text` matches; when `out` is given, adds the character
    /// ranges to highlight (every occurrence for a substring or regexp).
    fn search(
        &self,
        text: &str,
        out: Option<&mut Vec<(usize, usize)>>,
        merge_adjacent: bool,
    ) -> bool {
        match self {
            Style::Literal(literal) => literal.search(text, out, merge_adjacent),
            Style::Regex(regex) => {
                let Some(out) = out else {
                    return regex.is_match(text);
                };
                let chars = |offset: usize| text[..offset].chars().count();
                let mut found = false;
                for captures in regex.captures_iter(text) {
                    found = true;
                    // As orderless: the captured groups when the regexp has
                    // any, else the whole match.
                    let mut groups: Vec<_> = captures.iter().skip(1).flatten().collect();
                    if groups.is_empty() {
                        groups.extend(captures.get(0));
                    }
                    for group in groups.iter().filter(|group| group.start() < group.end()) {
                        out.push((chars(group.start()), chars(group.end())));
                    }
                }
                found
            }
            Style::Flex(needle) => {
                let before = out.as_ref().map_or(0, |out| out.len());
                let mut output = out;
                let found = greedy_sequence(text, needle, false, |index| {
                    if let Some(out) = &mut output {
                        push_range(out, index, index + 1, merge_adjacent);
                    }
                });
                if found.is_none() {
                    if let Some(out) = &mut output {
                        out.truncate(before);
                    }
                }
                found.is_some()
            }
            Style::Initialism(needle) => {
                let before = out.as_ref().map_or(0, |out| out.len());
                let mut output = out;
                let found = greedy_sequence(text, needle, true, |index| {
                    if let Some(out) = &mut output {
                        push_range(out, index, index + 1, merge_adjacent);
                    }
                });
                if found.is_none() {
                    if let Some(out) = &mut output {
                        out.truncate(before);
                    }
                }
                found.is_some()
            }
        }
    }

    /// Append one stop per positive match. Highlighting can still use the
    /// finer ranges returned by `search`; flex and initialism are one match
    /// each even though their painted characters are disjoint.
    fn occurrences(
        &self,
        text: &str,
        out: &mut Vec<OccurrenceSeed>,
        paints: &mut Vec<(usize, usize)>,
        scratch: &mut Vec<(usize, usize)>,
        boundaries: &[usize],
    ) -> bool {
        match self {
            Self::Literal(literal) => {
                scratch.clear();
                let found = literal.search(text, Some(scratch), false);
                for &(start, end) in scratch.iter() {
                    if start < end {
                        let paint_start = paints.len();
                        paints.push((start, end));
                        out.push(OccurrenceSeed {
                            start,
                            end,
                            paint_start,
                            paint_end: paint_start + 1,
                        });
                    }
                }
                found
            }
            Self::Regex(regex) => {
                let mut found = false;
                for captures in regex.captures_iter(text) {
                    let Some(found_match) = captures.get(0) else {
                        continue;
                    };
                    found = true;
                    if found_match.start() == found_match.end() {
                        continue;
                    }
                    let start = boundaries.binary_search(&found_match.start()).unwrap();
                    let end = boundaries.binary_search(&found_match.end()).unwrap();
                    let paint_start = paints.len();
                    let has_group = captures.iter().skip(1).any(|group| group.is_some());
                    if captures.len() == 1 || !has_group {
                        paints.push((start, end));
                    } else {
                        for group in captures.iter().skip(1).flatten() {
                            if group.start() < group.end() {
                                let from = boundaries.binary_search(&group.start()).unwrap();
                                let to = boundaries.binary_search(&group.end()).unwrap();
                                paints.push((from, to));
                            }
                        }
                    }
                    out.push(OccurrenceSeed {
                        start,
                        end,
                        paint_start,
                        paint_end: paints.len(),
                    });
                }
                found
            }
            Self::Flex(needle) => {
                let paint_start = paints.len();
                let bounds = greedy_sequence(text, needle, false, |index| {
                    paints.push((index, index + 1));
                });
                let Some((start, end)) = bounds else {
                    paints.truncate(paint_start);
                    return false;
                };
                out.push(OccurrenceSeed {
                    start,
                    end,
                    paint_start,
                    paint_end: paints.len(),
                });
                true
            }
            Self::Initialism(needle) => {
                let paint_start = paints.len();
                let bounds = greedy_sequence(text, needle, true, |index| {
                    paints.push((index, index + 1));
                });
                let Some((start, end)) = bounds else {
                    paints.truncate(paint_start);
                    return false;
                };
                out.push(OccurrenceSeed {
                    start,
                    end,
                    paint_start,
                    paint_end: paints.len(),
                });
                true
            }
        }
    }
}

impl Component {
    fn new(component: &str) -> Self {
        let (Some(first), Some(last)) = (component.chars().next(), component.chars().next_back())
        else {
            return Component::Ignore;
        };
        // The prefix wins over the suffix; a lone affix is both.
        let (affix, rest) = if is_affix(first) {
            (first, &component[first.len_utf8()..])
        } else if is_affix(last) {
            (last, &component[..component.len() - last.len_utf8()])
        } else {
            return Self::default_styles(component);
        };
        if rest.is_empty() {
            return Component::Ignore;
        }
        match affix {
            '&' => Component::Annotation(Box::new(Component::new(rest))),
            '!' => Component::Not(Box::new(Component::new(rest))),
            '=' => Component::Styles(vec![Style::literal(rest, Fold::Case, false)]),
            '^' => Component::Styles(vec![Style::literal(rest, Fold::Case, true)]),
            ',' => Component::Styles(vec![Style::Initialism(fold_needle(rest, Fold::Case))]),
            '~' => Component::Styles(vec![Style::Flex(fold_needle(rest, Fold::Case))]),
            _ => Component::Styles(vec![Style::literal(rest, Fold::Chars, false)]),
        }
    }

    /// Literal, then regexp, then word prefixes.
    fn default_styles(component: &str) -> Self {
        let mut styles = vec![Style::literal(component, Fold::Case, false)];
        if regex::escape(component) != component {
            styles.extend(Style::regex(component));
        }
        // Orderless' word-ending split: punctuation stays with the following
        // piece, and every piece begins at a word boundary.
        let mut prefixes = Vec::new();
        let mut start = 0;
        let chars: Vec<_> = component.char_indices().collect();
        for pair in chars.windows(2) {
            if pair[0].1.is_alphanumeric() && !pair[1].1.is_alphanumeric() {
                prefixes.push(&component[start..pair[1].0]);
                start = pair[1].0;
            }
        }
        prefixes.push(&component[start..]);
        if prefixes.len() > 1 {
            let pattern = prefixes
                .into_iter()
                .map(|part| format!(r"\b({})", regex::escape(part)))
                .collect::<Vec<_>>()
                .join(".*");
            styles.extend(Style::regex(&pattern));
        }
        Component::Styles(styles)
    }

    fn matches(&self, candidate: &Candidate) -> bool {
        match self {
            Component::Ignore => true,
            Component::Styles(styles) => styles
                .iter()
                .any(|style| style.search(candidate.text, None, true)),
            Component::Not(inner) => !inner.matches(candidate),
            Component::Annotation(inner) => candidate
                .annotation
                .is_none_or(|annotation| inner.matches(&Candidate::from(annotation))),
        }
    }

    /// The ranges of `text` the first style that matches highlights.
    fn ranges(&self, text: &str, out: &mut Vec<(usize, usize)>, merge_adjacent: bool) {
        if let Component::Styles(styles) = self {
            styles
                .iter()
                .any(|style| style.search(text, Some(out), merge_adjacent));
        }
    }

    fn occurrences(
        &self,
        text: &str,
        out: &mut Vec<OccurrenceSeed>,
        paints: &mut Vec<(usize, usize)>,
        scratch: &mut Vec<(usize, usize)>,
        boundaries: &[usize],
    ) -> bool {
        match self {
            Component::Ignore => true,
            Component::Styles(styles) => styles
                .iter()
                .any(|style| style.occurrences(text, out, paints, scratch, boundaries)),
            Component::Not(inner) => !inner.matches(&Candidate::from(text)),
            Component::Annotation(_) => true,
        }
    }
}

fn fold_needle(component: &str, fold: Fold) -> Vec<char> {
    component
        .chars()
        .filter_map(|c| fold_char(c, fold))
        .collect()
}

fn is_affix(c: char) -> bool {
    matches!(c, '&' | '!' | '=' | '^' | ',' | '~' | '%')
}

impl Orderless {
    pub(crate) fn new(query: &str) -> Self {
        Self {
            components: query.split_whitespace().map(Component::new).collect(),
        }
    }

    /// Whether the candidate matches every component.
    pub(crate) fn matches<'a>(&self, candidate: impl Into<Candidate<'a>>) -> bool {
        let candidate = candidate.into();
        self.components
            .iter()
            .all(|component| component.matches(&candidate))
    }

    /// The character ranges of `text` to highlight: the matches of each
    /// component that matches it. `!` and `&` components highlight nothing.
    pub(crate) fn ranges(&self, text: &str) -> Vec<(usize, usize)> {
        self.ranges_from(text, 0)
    }

    /// Positive match byte spans in reading order, retaining adjacent
    /// occurrences. Character offsets are converted in one row pass.
    pub(super) fn occurrences_into(&self, text: &str, scratch: &mut OccurrenceScratch) -> bool {
        scratch.occurrences.clear();
        scratch.paints.clear();
        scratch.seeds.clear();
        scratch.paint_chars.clear();
        scratch.range_scratch.clear();
        scratch.boundaries.clear();
        scratch
            .boundaries
            .extend(text.char_indices().map(|(byte, _)| byte));
        scratch.boundaries.push(text.len());
        let matches = self.components.iter().all(|component| {
            component.occurrences(
                text,
                &mut scratch.seeds,
                &mut scratch.paint_chars,
                &mut scratch.range_scratch,
                &scratch.boundaries,
            )
        });
        if !matches {
            scratch.seeds.clear();
            scratch.paint_chars.clear();
            return false;
        }
        scratch
            .seeds
            .sort_unstable_by_key(|seed| (seed.start, seed.end));
        let mut index = 0;
        while index < scratch.seeds.len() {
            let seed = scratch.seeds[index];
            let mut end = index + 1;
            while end < scratch.seeds.len()
                && (scratch.seeds[end].start, scratch.seeds[end].end) == (seed.start, seed.end)
            {
                end += 1;
            }
            let paint_start = scratch.paints.len();
            for duplicate in &scratch.seeds[index..end] {
                for &(start, finish) in
                    &scratch.paint_chars[duplicate.paint_start..duplicate.paint_end]
                {
                    scratch
                        .paints
                        .push((scratch.boundaries[start], scratch.boundaries[finish]));
                }
            }
            scratch.paints[paint_start..].sort_unstable();
            let mut write = paint_start;
            for read in paint_start..scratch.paints.len() {
                if write == paint_start || scratch.paints[read] != scratch.paints[write - 1] {
                    scratch.paints[write] = scratch.paints[read];
                    write += 1;
                }
            }
            scratch.paints.truncate(write);
            scratch.occurrences.push(OccurrenceSeed {
                start: scratch.boundaries[seed.start],
                end: scratch.boundaries[seed.end],
                paint_start,
                paint_end: scratch.paints.len(),
            });
            index = end;
        }
        true
    }
    /// [`Orderless::ranges`] for `text` drawn `offset` characters into its
    /// row.
    pub(super) fn ranges_from(&self, text: &str, offset: usize) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        for component in &self.components {
            component.ranges(text, &mut out, true);
        }
        for range in &mut out {
            range.0 += offset;
            range.1 += offset;
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::{Candidate, OccurrenceScratch, Orderless};

    fn text(query: &str, text: &str) -> bool {
        Orderless::new(query).matches(text)
    }

    fn annotated(query: &str, text: &str, annotation: &str) -> bool {
        Orderless::new(query).matches(Candidate {
            text,
            annotation: Some(annotation),
        })
    }

    #[test]
    fn components_match_in_any_order_by_literal_regexp_or_word_prefixes() {
        assert!(text("bar foo", "foo bar"));
        assert!(!text("zz xx", "xx yy TODO"));
        assert!(text("fo..b", "foo bar"));
        assert!(text("fo-ba", "foo-bar"));
        assert!(!text("fo-ba", "foo qux bar"));
        assert!(text("", "anything"));
        assert!(text("FOO", "a foo"));
    }

    #[test]
    fn invalid_regexp_still_matches_as_literal() {
        assert!(text("a(b", "xa(b"));
        assert!(!text("a(b", "xab"));
    }

    #[test]
    fn a_lone_affix_is_ignored() {
        for affix in ["&", "!", "=", "^", ",", "~", "%"] {
            assert!(text(affix, "anything"), "{affix}");
            assert!(text(&format!("foo {affix}"), "foo"), "{affix}");
            assert!(!text(&format!("bar {affix}"), "foo"), "{affix}");
        }
    }

    #[test]
    fn not_excludes_candidates_matching_the_rest_at_either_end() {
        assert!(text("!tree", "find file"));
        assert!(!text("!tree", "tree find"));
        assert!(!text("tree!", "a tree"));
        assert!(text("f !tree", "find file"));
        assert!(!text("f !tree", "find tree"));
        // The rest is matched by the default styles.
        assert!(!text("!fo..b", "foo bar"));
    }

    #[test]
    fn equals_matches_literally_only() {
        assert!(text("=fo.b", "a fo.b"));
        assert!(!text("=fo.b", "foo bar"));
        assert!(text("fo.b=", "a fo.b"));
        // No word-prefix style either.
        assert!(!text("=fo-ba", "foo-bar"));
    }

    #[test]
    fn caret_matches_a_prefix_of_the_candidate() {
        assert!(text("^src", "src/main.rs"));
        assert!(!text("^main", "src/main.rs"));
        assert!(text("src^", "Src/main.rs"));
        // Rows of a document carry a margin.
        assert!(text("^src", "  src/main.rs"));
        assert!(!text("^main", "  src/main.rs"));
        assert!(text("^src ^src", "src/a"));
    }

    #[test]
    fn comma_matches_initials_of_words_in_order() {
        assert!(text(",ff", "find-file"));
        assert!(text("ff,", "Find File"));
        assert!(!text(",fx", "find-file"));
        assert!(!text(",ii", "find-file"));
        // Only word starts count: "ile" is inside a word.
        assert!(!text(",fi", "food"));
        assert!(text(",fi", "food item"));
        // In order.
        assert!(!text(",fo", "objective foo"));
    }

    #[test]
    fn tilde_matches_characters_in_order_with_gaps() {
        assert!(text("~ffl", "find-file"));
        assert!(text("ffl~", "FIND-FILE"));
        assert!(!text("~lff", "find-file"));
        assert!(!text("~fz", "find-file"));
        // Not a substring style: the default ones would refuse it.
        assert!(!text("ffl", "find-file"));
    }

    #[test]
    fn percent_folds_case_and_diacritics() {
        assert!(text("%cafe", "Un Café"));
        assert!(text("cafe%", "un café"));
        assert!(text("%café", "cafe"));
        assert!(text("%resume", "résumé"));
        assert!(text("%cafe", "cafe\u{301}"));
        assert!(!text("cafe", "Un Café x"));
        assert!(text("%'x'", "‘x’"));
        assert!(!text("%cafe", "cafx"));
    }

    #[test]
    fn ampersand_matches_only_the_annotation() {
        assert!(annotated(
            "file &project",
            "find-file",
            "Open a project file"
        ));
        assert!(!annotated("file &project", "find-file", "Open a file"));
        assert!(annotated("&project", "x", "a project"));
        assert!(annotated("project&", "x", "a project"));
        // Text components never look at the annotation.
        assert!(!annotated("project", "find-file", "Open a project file"));
        assert!(!annotated("&find", "find-file", "Open a file"));
        // Annotation components use the same styles and affixes.
        assert!(annotated("&,opf", "x", "Open project file"));
        assert!(annotated("&!zzz", "x", "Open a file"));
        assert!(!annotated("&!open", "x", "Open a file"));
        assert!(!annotated("!&project", "x", "a project"));
        assert!(annotated("!&project", "x", "a file"));
    }

    #[test]
    fn a_candidate_without_an_annotation_ignores_annotation_components() {
        assert!(Orderless::new("foo &zzz").matches("foo"));
    }

    #[test]
    fn highlights_cover_each_matching_component() {
        let matcher = Orderless::new("TODO x. yy");
        assert_eq!(matcher.ranges("xx yy TODO").len(), 3);
        assert_eq!(Orderless::new("o").ranges("foo"), vec![(1, 3)]);
        assert_eq!(Orderless::new("o").ranges("fo o"), vec![(1, 2), (3, 4)]);
        assert_eq!(Orderless::new("^fo").ranges("foo fo"), vec![(0, 2)]);
        assert_eq!(
            Orderless::new(",ff").ranges("find-file"),
            vec![(0, 1), (5, 6)]
        );
        assert_eq!(
            Orderless::new("~ffe").ranges("find-file"),
            vec![(0, 1), (5, 6), (8, 9)]
        );
        assert_eq!(Orderless::new("%cafe").ranges("un Café"), vec![(3, 7)]);
        assert_eq!(
            Orderless::new("fo-ba").ranges("foo-bar"),
            vec![(0, 2), (3, 6)]
        );
        // Exclusions and annotations highlight nothing.
        assert!(Orderless::new("!zz &yy").ranges("foo").is_empty());
        // A component that matches elsewhere does not hide the others.
        assert_eq!(Orderless::new("foo zzz").ranges("foo"), vec![(0, 3)]);
    }

    #[test]
    fn the_ascii_path_agrees_with_the_character_path() {
        use super::{Fold, Literal};
        let texts = [
            "",
            "a",
            "Find-File and find file",
            "  src/main.rs",
            "aaaa",
            "handler_123 Handler_456",
            "x",
        ];
        for needle in ["a", "aa", "find", "FILE", "src", "handler_", "zz", "x"] {
            for anchored in [false, true] {
                let literal = Literal::new(needle, Fold::Case, anchored);
                assert!(literal.ascii.is_some());
                for text in texts {
                    let (mut fast, mut slow) = (Vec::new(), Vec::new());
                    let found_fast = literal.search(text, Some(&mut fast), true);
                    let found_slow = literal.search_chars(text, Some(&mut slow), true);
                    assert_eq!(found_fast, found_slow, "{needle} in {text:?}");
                    assert_eq!(fast, slow, "{needle} in {text:?}");
                    assert_eq!(literal.search(text, None, true), found_fast);
                }
            }
        }
    }

    #[test]
    fn offsets_shift_the_ranges() {
        assert_eq!(Orderless::new("fo").ranges_from("foo", 4), vec![(4, 6)]);
    }

    #[test]
    fn occurrences_keep_adjacent_matches_and_deduplicate_components() {
        let matcher = Orderless::new("aa");
        let mut scratch = OccurrenceScratch::default();
        matcher.occurrences_into("aaaa", &mut scratch);
        let spans = |scratch: &OccurrenceScratch| {
            scratch
                .occurrences
                .iter()
                .map(|item| (item.start, item.end))
                .collect::<Vec<_>>()
        };
        assert_eq!(spans(&scratch), [(0, 2), (2, 4)]);
        assert_eq!(matcher.ranges("aaaa"), [(0, 4)]);

        Orderless::new("aa aa").occurrences_into("aaaa", &mut scratch);
        assert_eq!(spans(&scratch), [(0, 2), (2, 4)]);

        Orderless::new("~ffe").occurrences_into("find-file", &mut scratch);
        assert_eq!(spans(&scratch), [(0, 9)]);
        Orderless::new(",ff").occurrences_into("find-file", &mut scratch);
        assert_eq!(spans(&scratch), [(0, 6)]);
        Orderless::new("f(o)o").occurrences_into("foo foo", &mut scratch);
        assert_eq!(spans(&scratch), [(0, 3), (4, 7)]);
        let first = scratch.occurrences[0];
        assert_eq!(
            &scratch.paints[first.paint_start..first.paint_end],
            &[(1, 2)]
        );
    }

    #[test]
    fn disjoint_occurrence_paints_keep_the_selected_component_identity() {
        let mut scratch = OccurrenceScratch::default();
        Orderless::new("~fl xyz").occurrences_into("f xyz l", &mut scratch);
        assert_eq!(scratch.occurrences.len(), 2);
        let flex = scratch.occurrences[0];
        assert_eq!((flex.start, flex.end), (0, 7));
        assert_eq!(
            &scratch.paints[flex.paint_start..flex.paint_end],
            &[(0, 1), (6, 7)]
        );
        let word = scratch.occurrences[1];
        assert_eq!((word.start, word.end), (2, 5));
        assert_eq!(&scratch.paints[word.paint_start..word.paint_end], &[(2, 5)]);
    }

    #[test]
    fn regex_occurrences_fallback_for_unmatched_groups_and_keep_empty_capture_stops() {
        let mut scratch = OccurrenceScratch::default();
        let optional = Orderless::new("foo(bar)?");
        assert!(optional.occurrences_into("foo foo", &mut scratch));
        assert_eq!(
            scratch
                .occurrences
                .iter()
                .map(|item| (item.start, item.end))
                .collect::<Vec<_>>(),
            [(0, 3), (4, 7)]
        );
        assert_eq!(
            scratch.paints,
            [(0, 3), (4, 7)],
            "no participating capture falls back to the whole regexp match"
        );

        assert!(Orderless::new("a()").occurrences_into("a a", &mut scratch));
        assert_eq!(scratch.occurrences.len(), 2);
        assert!(scratch.paints.is_empty());
    }

    #[test]
    fn literals_fold_unicode_case() {
        assert_eq!(Orderless::new("i").ranges("İstanbul")[0], (0, 1));
    }
}
