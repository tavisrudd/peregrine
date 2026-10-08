//! Shared compiled lexical query matching and original-character highlights.
//! Syntax is parsed once in `syntax`; candidate loops borrow compiled predicates.

use regex::{CaptureLocations, Regex, RegexBuilder};
use regex_syntax::{
    hir::{ClassUnicode, ClassUnicodeRange, Hir, HirKind},
    ParserBuilder,
};
use std::{cell::RefCell, ops::Range, sync::OnceLock};

pub(crate) mod syntax;
pub(crate) use syntax::QueryOptions;
use syntax::{Query, Term};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct OccurrenceSeed {
    pub start: usize,
    pub end: usize,
    pub paint_start: usize,
    pub paint_end: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct OccurrenceScratch {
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
    pub(crate) fn retained_numeric_bytes(&self) -> usize {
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
    errors: Vec<String>,
}

enum Component {
    /// A lone affix character: matches everything.
    Ignore,
    Invalid,
    Or(Vec<Component>),
    /// Styles tried in order; the component matches when one does.
    Styles(Vec<Style>),
    Not(Box<Component>),
    /// The rest matches the annotation.
    Annotation(Box<Component>),
}

enum Style {
    Literal(Literal),
    Regex(RegexStyle),
    Flex(Vec<NeedleChar>),
    Initialism(Vec<NeedleChar>),
}

#[derive(Clone, Copy, Default)]
struct RegexFlags {
    insensitive: bool,
    multiline: bool,
    dotall: bool,
    extended: bool,
}

impl RegexFlags {
    fn from_text(flags: &str) -> Self {
        Self {
            insensitive: flags.contains('i'),
            multiline: flags.contains('m'),
            dotall: flags.contains('s'),
            extended: flags.contains('x'),
        }
    }
}

struct RegexStyle {
    regex: Regex,
    locations: RefCell<CaptureLocations>,
    flags: RegexFlags,
}

impl RegexStyle {
    fn new(regex: Regex, flags: RegexFlags) -> Self {
        let locations = RefCell::new(regex.capture_locations());
        Self {
            regex,
            locations,
            flags,
        }
    }

    /// Capture storage is compiled once and reused rather than allocated per hit.
    fn each_match(&self, text: &str, mut found: impl FnMut(&CaptureLocations)) -> bool {
        self.visit_matches(text, |locations| {
            found(locations);
            false
        })
    }

    fn visit_matches(&self, text: &str, mut found: impl FnMut(&CaptureLocations) -> bool) -> bool {
        let mut locations = self.locations.borrow_mut();
        let mut at = 0;
        let mut any = false;
        while at <= text.len() {
            let Some(hit) = self.regex.captures_read_at(&mut locations, text, at) else {
                break;
            };
            any = true;
            if found(&locations) {
                break;
            }
            if hit.end() > hit.start() {
                at = hit.end();
            } else if hit.end() < text.len() {
                at = hit.end() + text[hit.end()..].chars().next().unwrap().len_utf8();
            } else {
                break;
            }
        }
        any
    }
}

#[derive(Clone, Copy)]
enum Fold {
    Case,
    Exact,
}

enum NeedleEquivalence {
    Exact,
    Ascii(&'static ClassUnicode),
    Unicode(ClassUnicode),
}

struct NeedleChar {
    scalar: char,
    equivalents: NeedleEquivalence,
}

fn ascii_case_classes() -> &'static [ClassUnicode; 128] {
    static CLASSES: OnceLock<[ClassUnicode; 128]> = OnceLock::new();
    CLASSES.get_or_init(|| {
        std::array::from_fn(|index| {
            let scalar = index as u8 as char;
            let mut class = ClassUnicode::new([ClassUnicodeRange::new(scalar, scalar)]);
            class.case_fold_simple();
            class
        })
    })
}

impl NeedleChar {
    fn new(scalar: char, fold: Fold) -> Self {
        let equivalents = match fold {
            Fold::Exact => NeedleEquivalence::Exact,
            Fold::Case if scalar.is_ascii() => {
                NeedleEquivalence::Ascii(&ascii_case_classes()[scalar as usize])
            }
            Fold::Case => {
                let mut class = ClassUnicode::new([ClassUnicodeRange::new(scalar, scalar)]);
                class.case_fold_simple();
                NeedleEquivalence::Unicode(class)
            }
        };
        let scalar = match fold {
            Fold::Case => scalar.to_ascii_lowercase(),
            Fold::Exact => scalar,
        };
        Self {
            scalar,
            equivalents,
        }
    }

    #[inline]
    fn matches(&self, scalar: char) -> bool {
        let class = match &self.equivalents {
            NeedleEquivalence::Exact => return self.scalar == scalar,
            NeedleEquivalence::Ascii(class) => *class,
            NeedleEquivalence::Unicode(class) => class,
        };
        class
            .ranges()
            .iter()
            .any(|range| range.start() <= scalar && scalar <= range.end())
    }
}

fn smart_fold(term: &str) -> Fold {
    if term.chars().any(char::is_uppercase) {
        Fold::Exact
    } else {
        Fold::Case
    }
}

/// The end, as a character index, of the match of `needle` at the start of
/// `rest`, whose first character is character `start` of the text.
fn literal_end(rest: &str, start: usize, needle: &[NeedleChar]) -> Option<usize> {
    let mut wanted = needle.iter().peekable();
    for (offset, c) in rest.chars().enumerate() {
        wanted.next_if(|want| want.matches(c))?;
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
    needle: Vec<NeedleChar>,
    /// The needle as bytes when it is ASCII, for [`Literal::search_ascii`].
    ascii: Option<Vec<u8>>,
    fold: Fold,
    anchored: bool,
    boundary: bool,
}

impl Literal {
    fn new(component: &str, fold: Fold, anchored: bool) -> Self {
        let needle = fold_needle(component, fold);
        let ascii = (!needle.is_empty() && needle.iter().all(|c| c.scalar.is_ascii()))
            .then(|| needle.iter().map(|c| c.scalar as u8).collect());
        Self {
            needle,
            ascii,
            fold,
            anchored,
            boundary: false,
        }
    }

    fn search(
        &self,
        text: &str,
        mut out: Option<&mut Vec<(usize, usize)>>,
        merge_adjacent: bool,
    ) -> bool {
        self.visit(text, |start, end| match out.as_deref_mut() {
            Some(out) => {
                push_range(out, start, end, merge_adjacent);
                false
            }
            None => true,
        })
    }

    fn visit(&self, text: &str, mut found: impl FnMut(usize, usize) -> bool) -> bool {
        match &self.ascii {
            // Case-insensitive bytes are the folded characters of ASCII text.
            Some(needle) if text.is_ascii() => {
                self.visit_ascii(text.as_bytes(), needle, &mut found)
            }
            _ => self.visit_chars(text, &mut found),
        }
    }

    /// The hot path of every picker: ASCII text against an ASCII needle.
    fn visit_ascii(
        &self,
        text: &[u8],
        needle: &[u8],
        mut matched: impl FnMut(usize, usize) -> bool,
    ) -> bool {
        let mut from = 0;

        let mut found = false;
        while let Some(rest) = text.get(from..).filter(|rest| rest.len() >= needle.len()) {
            let start = if self.anchored {
                ascii_equal(&rest[..needle.len()], needle, self.fold).then_some(0)
            } else {
                let last_start = rest.len() - needle.len() + 1;
                let lower = needle[0];
                let upper = match self.fold {
                    Fold::Case => lower.to_ascii_uppercase(),
                    Fold::Exact => lower,
                };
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
                    if ascii_equal(&rest[at + 1..at + needle.len()], &needle[1..], self.fold) {
                        break Some(at);
                    }
                    candidates = at + 1;
                }
            };
            let Some(start) = start else { break };
            let start = from + start;
            if self.boundary
                && (text
                    .get(start.wrapping_sub(1))
                    .is_some_and(|b| word_char(*b as char))
                    || text
                        .get(start + needle.len())
                        .is_some_and(|b| word_char(*b as char)))
            {
                from = start + 1;
                continue;
            }
            found = true;
            if matched(start, start + needle.len()) {
                return true;
            }
            if self.anchored {
                break;
            }
            from = start + needle.len();
        }
        found
    }

    /// Any text, character by character under the fold.
    #[cfg(test)]
    fn search_chars(
        &self,
        text: &str,
        mut out: Option<&mut Vec<(usize, usize)>>,
        merge_adjacent: bool,
    ) -> bool {
        self.visit_chars(text, |start, end| match out.as_deref_mut() {
            Some(out) => {
                push_range(out, start, end, merge_adjacent);
                false
            }
            None => true,
        })
    }

    fn visit_chars(&self, text: &str, mut matched: impl FnMut(usize, usize) -> bool) -> bool {
        let (needle, anchored) = (&self.needle, self.anchored);
        let Some(first) = needle.first() else {
            return false;
        };
        let mut chars = text.char_indices();
        // The character index of the next character.
        let mut index = 0;
        let mut found = false;
        while let Some((byte, c)) = chars.next() {
            let start = index;
            index += 1;
            if first.matches(c) {
                if let Some(end) = literal_end(&text[byte..], start, needle) {
                    if self.boundary
                        && (text[..byte].chars().next_back().is_some_and(word_char)
                            || text[byte..]
                                .chars()
                                .nth(needle.len())
                                .is_some_and(word_char))
                    {
                        continue;
                    }
                    found = true;
                    if matched(start, end) {
                        return true;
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

fn word_char(c: char) -> bool {
    regex_syntax::is_word_character(c)
}

fn greedy_sequence(
    text: &str,
    needle: &[NeedleChar],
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
        if eligible && wanted.next_if(|want| want.matches(character)).is_some() {
            first.get_or_insert(index);
            end = index + 1;
            matched(index);
            if wanted.peek().is_none() {
                break;
            }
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

    fn regex(pattern: &str, fold: Fold) -> Option<Self> {
        RegexBuilder::new(pattern)
            .case_insensitive(matches!(fold, Fold::Case))
            .build()
            .ok()
            .map(|regex| {
                Self::Regex(RegexStyle::new(
                    regex,
                    RegexFlags {
                        insensitive: matches!(fold, Fold::Case),
                        ..RegexFlags::default()
                    },
                ))
            })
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
                    return regex.regex.is_match(text);
                };
                let chars = |offset: usize| text[..offset].chars().count();
                regex.each_match(text, |captures| {
                    let has_group = (1..captures.len()).any(|index| captures.get(index).is_some());
                    let first = usize::from(has_group);
                    let end = if has_group { captures.len() } else { 1 };
                    for index in first..end {
                        if let Some((start, end)) =
                            captures.get(index).filter(|(start, end)| start < end)
                        {
                            out.push((chars(start), chars(end)));
                        }
                    }
                })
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

    fn first_positive_byte(&self, text: &str) -> Option<usize> {
        match self {
            Self::Literal(literal) => {
                let mut first = None;
                literal.visit(text, |start, _| {
                    first = Some(char_byte(text, start));
                    true
                });
                first
            }
            Self::Regex(regex) => {
                let mut first = None;
                regex.visit_matches(text, |captures| {
                    let has_group = (1..captures.len()).any(|index| captures.get(index).is_some());
                    let start = usize::from(has_group);
                    let end = if has_group { captures.len() } else { 1 };
                    first = (start..end)
                        .filter_map(|index| captures.get(index))
                        .filter(|(start, end)| start < end)
                        .map(|(start, _)| start)
                        .min()
                        .or_else(|| captures.get(0).map(|(start, _)| start));
                    first.is_some()
                });
                first
            }
            Self::Flex(needle) | Self::Initialism(needle) => {
                greedy_sequence(text, needle, matches!(self, Self::Initialism(_)), |_| {})
                    .map(|(start, _)| char_byte(text, start))
            }
        }
    }

    /// Visit positive byte spans without retaining a per-character map or all
    /// occurrences. Returning true from the visitor stops enumeration.
    fn visit_positive_spans(
        &self,
        text: &str,
        paints: bool,
        visit: &mut impl FnMut(Range<usize>) -> bool,
    ) -> bool {
        let mut stopped = false;
        match self {
            Self::Literal(literal) => {
                let mut character = 0;
                let mut byte = 0;
                literal.visit(text, |start, end| {
                    byte += text[byte..]
                        .chars()
                        .take(start - character)
                        .map(char::len_utf8)
                        .sum::<usize>();
                    let from = byte;
                    byte += text[byte..]
                        .chars()
                        .take(end - start)
                        .map(char::len_utf8)
                        .sum::<usize>();
                    character = end;
                    stopped = visit(from..byte);
                    stopped
                });
            }
            Self::Regex(regex) => {
                regex.visit_matches(text, |captures| {
                    let groups =
                        paints && (1..captures.len()).any(|index| captures.get(index).is_some());
                    let first = usize::from(groups);
                    let last = if groups { captures.len() } else { 1 };
                    for index in first..last {
                        if let Some((start, end)) = captures.get(index) {
                            if visit(start..end) {
                                stopped = true;
                                break;
                            }
                        }
                    }
                    stopped
                });
            }
            Self::Flex(needle) | Self::Initialism(needle) => {
                if paints {
                    let mut character = 0;
                    let mut byte = 0;
                    greedy_sequence(text, needle, matches!(self, Self::Initialism(_)), |index| {
                        if stopped {
                            return;
                        }
                        byte += text[byte..]
                            .chars()
                            .take(index - character)
                            .map(char::len_utf8)
                            .sum::<usize>();
                        let end = byte + text[byte..].chars().next().unwrap().len_utf8();
                        stopped = visit(byte..end);
                        character = index;
                    });
                    return stopped;
                }
                if let Some((start, end)) =
                    greedy_sequence(text, needle, matches!(self, Self::Initialism(_)), |_| {})
                {
                    stopped = visit(char_byte(text, start)..char_byte(text, end));
                }
            }
        }
        stopped
    }

    /// Membership superset for ripgrep. Exterior boundaries and initialism's
    /// word eligibility may be omitted; the shared matcher performs final checks.
    fn rg_pattern(&self) -> Option<String> {
        match self {
            Self::Literal(literal) => Some(needle_pattern(&literal.needle, "")),
            Self::Flex(needle) | Self::Initialism(needle) => {
                Some(needle_pattern(needle, "(?s:.*?)"))
            }
            Self::Regex(regex) => {
                // HIR normalization resolves builder and inline flags before
                // composing alternatives, including extended-mode comments.
                let flags = regex.flags;
                ParserBuilder::new()
                    .case_insensitive(flags.insensitive)
                    .multi_line(flags.multiline)
                    .dot_matches_new_line(flags.dotall)
                    .ignore_whitespace(flags.extended)
                    .build()
                    .parse(regex.regex.as_str())
                    .ok()
                    .map(|hir| relax_prefilter(hir).to_string())
            }
        }
    }

    fn ranges_clipped(
        &self,
        text: &str,
        window: &Range<usize>,
        bytes: &Range<usize>,
        out: &mut Vec<(usize, usize)>,
    ) {
        let append = |out: &mut Vec<(usize, usize)>, start: usize, end: usize, merge| {
            let start = start.max(window.start);
            let end = end.min(window.end);
            if start < end {
                push_range(out, start - window.start, end - window.start, merge);
            }
        };
        match self {
            Self::Literal(literal) => {
                literal.visit(text, |start, end| {
                    if start >= window.end {
                        return true;
                    }
                    append(out, start, end, true);
                    false
                });
            }
            Self::Regex(regex) => {
                regex.visit_matches(text, |captures| {
                    if captures.get(0).is_some_and(|(start, _)| start >= bytes.end) {
                        return true;
                    }
                    let has_group = (1..captures.len()).any(|index| captures.get(index).is_some());
                    let first = usize::from(has_group);
                    let last = if has_group { captures.len() } else { 1 };
                    for index in first..last {
                        if let Some((start, end)) = captures.get(index) {
                            let start = start.max(bytes.start);
                            let end = end.min(bytes.end);
                            if start < end {
                                // Count only the bounded extract prefix, never the full
                                // file prefix again for every highlighted occurrence.
                                out.push((
                                    text[bytes.start..start].chars().count(),
                                    text[bytes.start..end].chars().count(),
                                ));
                            }
                        }
                    }
                    false
                });
            }
            Self::Flex(needle) | Self::Initialism(needle) => {
                // Membership was checked against the original unit. Only positions
                // before the clip can contribute paint, even for incomplete tails.
                greedy_sequence(
                    &text[..bytes.end],
                    needle,
                    matches!(self, Self::Initialism(_)),
                    |index| {
                        append(out, index, index + 1, true);
                    },
                );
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
            Self::Regex(regex) => regex.each_match(text, |captures| {
                let Some((from, to)) = captures.get(0).filter(|(from, to)| from < to) else {
                    return;
                };
                let start = boundaries.binary_search(&from).unwrap();
                let end = boundaries.binary_search(&to).unwrap();
                let paint_start = paints.len();
                let has_group = (1..captures.len()).any(|index| captures.get(index).is_some());
                let first = usize::from(has_group);
                let finish = if has_group { captures.len() } else { 1 };
                for index in first..finish {
                    if let Some((from, to)) = captures.get(index).filter(|(from, to)| from < to) {
                        paints.push((
                            boundaries.binary_search(&from).unwrap(),
                            boundaries.binary_search(&to).unwrap(),
                        ));
                    }
                }
                out.push(OccurrenceSeed {
                    start,
                    end,
                    paint_start,
                    paint_end: paints.len(),
                });
            }),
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
    fn visit_positive_spans(
        &self,
        text: &str,
        paints: bool,
        visit: &mut impl FnMut(Range<usize>) -> bool,
    ) -> bool {
        match self {
            Self::Styles(styles) => styles
                .iter()
                .find(|style| style.search(text, None, false))
                .is_some_and(|style| style.visit_positive_spans(text, paints, visit)),
            Self::Or(alternatives) => alternatives
                .iter()
                .filter(|term| term.matches(&Candidate::from(text)))
                .any(|term| term.visit_positive_spans(text, paints, visit)),
            Self::Ignore | Self::Invalid | Self::Not(_) | Self::Annotation(_) => false,
        }
    }

    fn compile(term: &Term, options: QueryOptions, errors: &mut Vec<String>) -> Self {
        let literal =
            |text: &str| Self::Styles(vec![Style::literal(text, smart_fold(text), false)]);
        match term {
            Term::Ignore => Self::Ignore,
            Term::Invalid(error) => {
                errors.push(error.clone());
                Self::Invalid
            }
            Term::Not(inner) => Self::Not(Box::new(Self::compile(inner, options, errors))),
            Term::Annotation(inner) => {
                Self::Annotation(Box::new(Self::compile(inner, options, errors)))
            }
            Term::Literal(text) => literal(text),
            Term::Fuzzy(text) => {
                Self::Styles(vec![Style::Flex(fold_needle(text, smart_fold(text)))])
            }
            Term::Initialism(text) => {
                Self::Styles(vec![Style::Initialism(fold_needle(text, smart_fold(text)))])
            }
            Term::Regex { pattern, flags } => {
                let flags = RegexFlags::from_text(flags);
                let mut builder = RegexBuilder::new(pattern);
                builder
                    .case_insensitive(flags.insensitive)
                    .multi_line(flags.multiline)
                    .dot_matches_new_line(flags.dotall)
                    .ignore_whitespace(flags.extended);
                match builder.build() {
                    Ok(regex) => Self::Styles(vec![Style::Regex(RegexStyle::new(regex, flags))]),
                    Err(error) => {
                        errors.push(error.to_string());
                        Self::Invalid
                    }
                }
            }
            Term::Boundary(text) => {
                let mut literal = Literal::new(text, smart_fold(text), false);
                literal.boundary = true;
                Self::Styles(vec![Style::Literal(literal)])
            }
            Term::Prefix(text) | Term::Suffix(text) | Term::FullLine(text) => {
                let escaped = regex::escape(text);
                let pattern = match term {
                    Term::Prefix(_) => format!(r"\A{escaped}"),
                    Term::Suffix(_) => format!(r"{escaped}\z"),
                    _ => format!(r"\A{escaped}\z"),
                };
                Self::Styles(
                    Style::regex(&pattern, smart_fold(text))
                        .into_iter()
                        .collect(),
                )
            }
            Term::Bare(text) => {
                let decoded = syntax::unescape(text);
                let fold = smart_fold(&decoded);
                let mut styles = vec![Style::literal(&decoded, fold, false)];
                if let Some(pattern) = syntax::simple_regex(text) {
                    styles.extend(Style::regex(&pattern, fold));
                }
                if options.word_prefixes {
                    let mut prefixes = Vec::new();
                    let mut start = 0;
                    let chars: Vec<_> = decoded.char_indices().collect();
                    for pair in chars.windows(2) {
                        if pair[0].1.is_alphanumeric() && !pair[1].1.is_alphanumeric() {
                            prefixes.push(&decoded[start..pair[1].0]);
                            start = pair[1].0;
                        }
                    }
                    prefixes.push(&decoded[start..]);
                    if prefixes.len() > 1 {
                        let pattern = prefixes
                            .into_iter()
                            .map(|part| format!(r"\b({})", regex::escape(part)))
                            .collect::<Vec<_>>()
                            .join(".*");
                        styles.extend(Style::regex(&pattern, fold));
                    }
                }
                if options.fuzzy {
                    styles.push(Style::Flex(fold_needle(&decoded, fold)));
                }
                Self::Styles(styles)
            }
        }
    }

    fn first_positive_byte(&self, text: &str) -> Option<usize> {
        match self {
            Self::Styles(styles) => styles
                .iter()
                .find(|style| style.search(text, None, true))
                .and_then(|style| style.first_positive_byte(text)),
            Self::Or(alternatives) => alternatives
                .iter()
                .filter_map(|term| term.first_positive_byte(text))
                .min(),
            Self::Ignore | Self::Invalid | Self::Not(_) | Self::Annotation(_) => None,
        }
    }

    fn rg_pattern(&self) -> Option<String> {
        let alternatives = match self {
            Self::Styles(styles) => styles
                .iter()
                .map(Style::rg_pattern)
                .collect::<Option<Vec<_>>>()?,
            Self::Or(terms) => terms
                .iter()
                .map(Self::rg_pattern)
                .collect::<Option<Vec<_>>>()?,
            Self::Ignore | Self::Invalid | Self::Not(_) | Self::Annotation(_) => return None,
        };
        if alternatives.is_empty() {
            return None;
        }
        Some(format!("(?:{})", alternatives.join("|")))
    }

    fn ranges_clipped(
        &self,
        text: &str,
        window: &Range<usize>,
        bytes: &Range<usize>,
        out: &mut Vec<(usize, usize)>,
    ) {
        match self {
            Self::Styles(styles) => {
                if let Some(style) = styles.iter().find(|style| style.search(text, None, true)) {
                    style.ranges_clipped(text, window, bytes, out);
                }
            }
            Self::Or(alternatives) => {
                for term in alternatives {
                    term.ranges_clipped(text, window, bytes, out);
                }
            }
            Self::Ignore | Self::Invalid | Self::Not(_) | Self::Annotation(_) => {}
        }
    }

    fn matches(&self, candidate: &Candidate) -> bool {
        match self {
            Component::Ignore => true,
            Component::Invalid => false,
            Component::Or(alternatives) => alternatives.iter().any(|term| term.matches(candidate)),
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
        if let Component::Or(alternatives) = self {
            for term in alternatives {
                term.ranges(text, out, merge_adjacent);
            }
        } else if let Component::Styles(styles) = self {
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
            Component::Invalid => false,
            Component::Or(alternatives) => {
                let mut found = false;
                for term in alternatives {
                    if term.matches(&Candidate::from(text)) {
                        found |= term.occurrences(text, out, paints, scratch, boundaries);
                    }
                }
                found
            }
            Component::Styles(styles) => styles
                .iter()
                .any(|style| style.occurrences(text, out, paints, scratch, boundaries)),
            Component::Not(inner) => !inner.matches(&Candidate::from(text)),
            Component::Annotation(_) => true,
        }
    }
}

fn fold_needle(component: &str, fold: Fold) -> Vec<NeedleChar> {
    let mut needle = Vec::with_capacity(component.chars().count());
    needle.extend(component.chars().map(|c| NeedleChar::new(c, fold)));
    needle
}

/// Strip assertions and capture wrappers for a necessary condition that remains
/// safe when ripgrep scans a whole file but final matching uses individual lines.
/// This also prevents duplicate capture names across translated OR alternatives.
fn relax_prefilter(hir: Hir) -> Hir {
    match hir.into_kind() {
        HirKind::Empty | HirKind::Look(_) => Hir::empty(),
        HirKind::Literal(literal) => Hir::literal(literal.0),
        HirKind::Class(class) => Hir::class(class),
        HirKind::Capture(capture) => relax_prefilter(*capture.sub),
        HirKind::Repetition(mut repetition) => {
            repetition.sub = Box::new(relax_prefilter(*repetition.sub));
            Hir::repetition(repetition)
        }
        HirKind::Concat(parts) => Hir::concat(parts.into_iter().map(relax_prefilter).collect()),
        HirKind::Alternation(parts) => {
            Hir::alternation(parts.into_iter().map(relax_prefilter).collect())
        }
    }
}

fn char_byte(text: &str, character: usize) -> usize {
    if text.is_ascii() {
        character.min(text.len())
    } else {
        text.char_indices()
            .nth(character)
            .map_or(text.len(), |(byte, _)| byte)
    }
}

fn needle_pattern(needle: &[NeedleChar], between: &str) -> String {
    let insensitive = needle
        .first()
        .is_some_and(|needle| !matches!(needle.equivalents, NeedleEquivalence::Exact));
    let mut pattern = String::new();
    if insensitive {
        pattern.push_str("(?i:");
    }
    for (index, scalar) in needle.iter().enumerate() {
        if index > 0 {
            pattern.push_str(between);
        }
        syntax::push_literal(&mut pattern, scalar.scalar);
    }
    if insensitive {
        pattern.push(')');
    }
    pattern
}

fn ascii_equal(a: &[u8], b: &[u8], fold: Fold) -> bool {
    match fold {
        Fold::Case => a.eq_ignore_ascii_case(b),
        Fold::Exact => a == b,
    }
}

impl Orderless {
    pub(crate) fn new(query: &str) -> Self {
        Self::with_options(query, QueryOptions::default())
    }

    pub(crate) fn with_options(query: &str, options: QueryOptions) -> Self {
        Self::from_query(&Query::parse(query), options)
    }

    pub(crate) fn from_query(query: &Query, options: QueryOptions) -> Self {
        let mut errors = Vec::new();
        let components = query
            .groups
            .iter()
            .map(|group| {
                if group.len() == 1 {
                    Component::compile(&group[0], options, &mut errors)
                } else {
                    Component::Or(
                        group
                            .iter()
                            .map(|term| Component::compile(term, options, &mut errors))
                            .collect(),
                    )
                }
            })
            .collect();
        Self { components, errors }
    }

    pub(crate) fn errors(&self) -> &[String] {
        &self.errors
    }

    /// A conservative necessary positive condition. No filter means final
    /// verification must consider every scoped text file, including empty files.
    /// The pattern is a membership superset, never a substitute for this matcher.
    pub(crate) fn rg_prefilter(&self) -> Option<String> {
        if !self.errors.is_empty() || self.matches("") {
            return None;
        }
        self.components
            .iter()
            .filter_map(Component::rg_pattern)
            // HIR class ranges can contain a literal NUL endpoint. Command
            // arguments cannot; the regex escape preserves exactly that scalar.
            .map(|pattern| pattern.replace('\0', r"\x00"))
            .find(|pattern| Regex::new(pattern).is_ok_and(|regex| !regex.is_match("")))
    }

    /// The first positive landing position of a matching text unit, in UTF-8
    /// bytes. Prefer nonempty captures; otherwise retain the full match position,
    /// including zero-width hits. Negative-only matches have no positive position.
    pub(crate) fn first_positive_byte(&self, text: &str) -> Option<usize> {
        if !self.matches(text) {
            return None;
        }
        self.components
            .iter()
            .filter_map(|component| component.first_positive_byte(text))
            .min()
    }

    /// Stream positive full-match byte spans of a matching unit, including
    /// zero-width regex stops. The visitor returns true to stop; the result
    /// says whether enumeration completed. Spans need not be globally sorted.
    /// This has no worker or viewer dependencies, and retains no result arena.
    pub(crate) fn visit_positive_spans(
        &self,
        text: &str,
        mut visit: impl FnMut(Range<usize>) -> bool,
    ) -> bool {
        !self.matches(text)
            || !self
                .components
                .iter()
                .any(|component| component.visit_positive_spans(text, false, &mut visit))
    }

    /// Stream highlighted byte spans with the same capture and disjoint-flex
    /// semantics as ordinary query painting. Returning true stops the visitor.
    pub(crate) fn visit_positive_paints(
        &self,
        text: &str,
        mut visit: impl FnMut(Range<usize>) -> bool,
    ) -> bool {
        !self.matches(text)
            || !self
                .components
                .iter()
                .any(|component| component.visit_positive_spans(text, true, &mut visit))
    }

    /// Whether the candidate matches every component.
    pub(crate) fn matches<'a>(&self, candidate: impl Into<Candidate<'a>>) -> bool {
        let candidate = candidate.into();
        self.errors.is_empty()
            && self
                .components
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
    pub(crate) fn occurrences_into(&self, text: &str, scratch: &mut OccurrenceScratch) -> bool {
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
        let matches = self.errors.is_empty()
            && self.components.iter().all(|component| {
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
    /// Highlight an extract without rematching its truncated text. Coordinates
    /// are characters relative to the requested window; caller storage is reused.
    pub(crate) fn ranges_clipped_into(
        &self,
        text: &str,
        window: Range<usize>,
        out: &mut Vec<(usize, usize)>,
    ) {
        out.clear();
        if window.start >= window.end {
            return;
        }
        let bytes = char_byte(text, window.start)..char_byte(text, window.end);
        for component in &self.components {
            component.ranges_clipped(text, &window, &bytes, out);
        }
    }

    /// Reuse caller-owned character range storage for warm candidate drawing.
    pub(crate) fn ranges_into(&self, text: &str, offset: usize, out: &mut Vec<(usize, usize)>) {
        out.clear();
        for component in &self.components {
            component.ranges(text, out, true);
        }
        for range in out {
            range.0 += offset;
            range.1 += offset;
        }
    }

    /// [`Orderless::ranges`] for `text` drawn `offset` characters into its
    /// row.
    pub(crate) fn ranges_from(&self, text: &str, offset: usize) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        self.ranges_into(text, offset, &mut out);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::{Candidate, OccurrenceScratch, Orderless};

    #[test]
    fn positive_span_visitor_streams_utf8_multiline_and_zero_width_matches() {
        let mut spans = Vec::new();
        assert!(Orderless::new("'é").visit_positive_spans("é x é", |span| {
            spans.push(span);
            false
        }));
        assert_eq!(spans, [0..2, 5..7]);
        spans.clear();
        assert!(
            Orderless::new("/foo\\nbar/").visit_positive_spans("foo\nbar\n", |span| {
                spans.push(span);
                false
            })
        );
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0], 0..7);
        spans.clear();
        assert!(Orderless::new("/a*/").visit_positive_spans("x", |span| {
            spans.push(span);
            false
        }));
        assert_eq!(spans, [0..0, 1..1]);
        spans.clear();
        assert!(Orderless::new("!bad").visit_positive_spans("good", |span| {
            spans.push(span);
            false
        }));
        assert!(spans.is_empty());
        assert!(
            Orderless::new("foo !bad").visit_positive_spans("foo bad", |span| {
                spans.push(span);
                false
            })
        );
        assert!(spans.is_empty());
    }

    #[test]
    fn positive_span_visitor_stops_without_allocating_a_dense_result_arena() {
        let text = "a".repeat(100_000);
        let query = Orderless::new("/a/ | 'z");
        query.visit_positive_spans(&text, |_| true);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            let mut hits = 0;
            assert!(!query.visit_positive_spans(&text, |_| {
                hits += 1;
                hits == 8
            }));
            assert_eq!(hits, 8);
        });
        assert_eq!(allocations, 0);
    }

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
        assert!(Orderless::with_options(
            "fo-ba",
            super::QueryOptions {
                word_prefixes: true,
                fuzzy: false
            }
        )
        .matches("foo-bar"));
        assert!(!text("fo-ba", "foo qux bar"));
        assert!(text("", "anything"));
        assert!(!text("FOO", "a foo"));
    }

    #[test]
    fn invalid_regexp_still_matches_as_literal() {
        assert!(text("a(b", "xa(b"));
        assert!(!text("a(b", "xab"));
    }

    #[test]
    fn a_lone_affix_is_ignored() {
        for affix in ["&", "!", "=", "^", ",", "~"] {
            assert!(text(affix, "anything"), "{affix}");
            assert!(text(&format!("foo {affix}"), "foo"), "{affix}");
            assert!(!text(&format!("bar {affix}"), "foo"), "{affix}");
        }
    }

    #[test]
    fn not_excludes_candidates_matching_the_rest_at_either_end() {
        assert!(text("!tree", "find file"));
        assert!(!text("!tree", "tree find"));
        assert!(text("tree!", "a tree!"));
        assert!(text("f !tree", "find file"));
        assert!(!text("f !tree", "find tree"));
        // The rest is matched by the default styles.
        assert!(text("!fo..b", "foo bar"));
        assert!(!text("!/fo..b/", "foo bar"));
    }

    #[test]
    fn equals_matches_literally_only() {
        assert!(text("=fo.b", "a fo.b"));
        assert!(!text("=fo.b", "foo bar"));
        assert!(text("fo.b=", "a fo.b="));
        // No word-prefix style either.
        assert!(!text("=fo-ba", "foo-bar"));
    }

    #[test]
    fn caret_matches_a_prefix_of_the_candidate() {
        assert!(text("^src", "src/main.rs"));
        assert!(!text("^main", "src/main.rs"));
        assert!(text("src^", "src^/main.rs"));
        // Rows of a document carry a margin.
        assert!(!text("^src", "  src/main.rs"));
        assert!(!text("^main", "  src/main.rs"));
        assert!(text("^src ^src", "src/a"));
    }

    #[test]
    fn comma_matches_initials_of_words_in_order() {
        assert!(text(",ff", "find-file"));
        assert!(text(",ff", "Find File"));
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
        assert!(text("~ffl", "FIND-FILE"));
        assert!(!text("~lff", "find-file"));
        assert!(!text("~fz", "find-file"));
        // Not a substring style: the default ones would refuse it.
        assert!(!text("ffl", "find-file"));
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
        assert!(annotated("&project", "x", "a project"));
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

        assert_eq!(
            Orderless::with_options(
                "fo-ba",
                super::QueryOptions {
                    word_prefixes: true,
                    fuzzy: false
                }
            )
            .ranges("foo-bar"),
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
        Orderless::new("/f(o)o/").occurrences_into("foo foo", &mut scratch);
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
        let optional = Orderless::new("/foo(bar)?/");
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

        assert!(Orderless::new("/a()/").occurrences_into("a a", &mut scratch));
        assert_eq!(scratch.occurrences.len(), 2);
        assert!(scratch.paints.is_empty());
    }

    #[test]
    fn literals_fold_unicode_case() {
        assert!(Orderless::new("i").ranges("İstanbul").is_empty());
        assert_eq!(Orderless::new("σ").ranges("ςΣσ"), vec![(0, 3)]);
    }
}

#[cfg(test)]
mod properties;

#[cfg(test)]
mod content_tests;
