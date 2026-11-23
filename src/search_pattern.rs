//! Shared compiled lexical query matching and original-character highlights.
//! Syntax is parsed once in `syntax`; candidate loops borrow compiled predicates.

use regex::{CaptureLocations, Regex, RegexBuilder};
use regex_syntax::{
    ParserBuilder,
    hir::{ClassUnicode, ClassUnicodeRange, Hir, HirKind},
};
use std::{
    cell::{Cell, RefCell},
    ops::Range,
    slice,
    sync::OnceLock,
};

#[cfg(test)]
use std::mem::DropGuard;

pub(crate) mod syntax;
pub(crate) use syntax::QueryOptions;
use syntax::{Query, Term};

// Invocation-scoped work accounting for the literal occurrence regression.
#[cfg(test)]
thread_local! {
    static OCCURRENCE_WORK: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
    static COMPILE_COUNT: Cell<Option<usize>> = const { Cell::new(None) };
}

#[cfg(test)]
pub(crate) fn count_compilations(work: impl FnOnce()) -> usize {
    COMPILE_COUNT.with(|count| assert!(count.replace(Some(0)).is_none()));
    let reset = DropGuard::new((), |()| COMPILE_COUNT.with(|count| count.set(None)));
    work();
    let total = COMPILE_COUNT.with(|count| count.get().unwrap());
    drop(reset);
    total
}

#[cfg(test)]
fn examined_occurrence_work(units: usize) {
    OCCURRENCE_WORK.with(|count| {
        if let Some(current) = count.get() {
            count.set(Some(current + units));
        }
    });
}

#[cfg(test)]
pub(crate) fn count_occurrence_work(work: impl FnOnce()) -> usize {
    OCCURRENCE_WORK.with(|count| assert!(count.replace(Some(0)).is_none()));
    let reset = DropGuard::new((), |()| {
        OCCURRENCE_WORK.with(|count| count.set(None));
    });
    work();
    let total = OCCURRENCE_WORK.with(|count| count.get().unwrap());
    drop(reset);
    total
}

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

// Facts belong to one borrowed text for one evaluation, never to a picker.
struct TextFacts<'a> {
    text: &'a str,
    ascii: Cell<Option<bool>>,
    #[cfg(test)]
    classifications: Cell<usize>,
}

impl<'a> TextFacts<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            text,
            ascii: Cell::new(None),
            #[cfg(test)]
            classifications: Cell::new(0),
        }
    }

    fn is_ascii(&self) -> bool {
        if let Some(ascii) = self.ascii.get() {
            return ascii;
        }
        #[cfg(test)]
        self.classifications.set(self.classifications.get() + 1);
        let ascii = self.text.is_ascii();
        self.ascii.set(Some(ascii));
        ascii
    }
}

/// Shared selection precedence for a matching candidate. Higher values outrank
/// lower ones when pickers choose a default selection among matching entries.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct MatchPrecedence {
    /// Maximum number of positive components assignable to pairwise-disjoint
    /// non-empty spans in the candidate text.
    pub disjoint_terms: u8,
    /// A trailing directory term requested positive operands in text order.
    pub ordered_match: bool,
}

/// Reusable working storage for [`Orderless::match_precedence_into`].
#[derive(Clone, Debug, Default)]
pub(crate) struct PrecedenceScratch {
    spans: Vec<(usize, usize)>,
    groups: Vec<(usize, usize)>,
    order: Vec<usize>,
    chosen: Vec<(usize, usize)>,
}

impl PrecedenceScratch {
    pub(crate) fn clear(&mut self) {
        self.spans.clear();
        self.groups.clear();
        self.order.clear();
        self.chosen.clear();
    }

    pub(crate) fn trim(&mut self, max_capacity: usize) {
        fn bound<T>(buffer: &mut Vec<T>, max_capacity: usize) {
            if buffer.capacity() > max_capacity {
                buffer.clear();
                buffer.shrink_to(max_capacity);
            }
        }
        bound(&mut self.spans, max_capacity);
        bound(&mut self.groups, max_capacity);
        bound(&mut self.order, max_capacity);
        bound(&mut self.chosen, max_capacity);
    }
}

/// A compiled query.
pub(crate) struct Orderless {
    components: Vec<Component>,
    positive_components: usize,
    ordered: Option<Box<OrderedChains>>,
    /// Source-ordered references, retained only for directory-order preference.
    precedence_order: Option<Box<[PrecedenceOperand]>>,
    errors: Vec<String>,
}

struct OrderedChains(Vec<Vec<Component>>);

enum PrecedenceOperand {
    Component(usize),
    Ordered { chain: usize, operand: usize },
}

/// OR supplies one operand; explicit chains expand in their original position.
fn positive_term_groups(query: &Query) -> impl Iterator<Item = &[Term]> {
    query
        .groups
        .iter()
        .flat_map(|group| {
            let groups = match group.as_slice() {
                [Term::Ordered(chain)] => chain.as_slice(),
                _ => slice::from_ref(group),
            };
            groups.iter().map(Vec::as_slice)
        })
        .filter(|group| {
            group.iter().any(|term| {
                !matches!(
                    term,
                    Term::Not(_) | Term::Annotation(_) | Term::Ignore | Term::Invalid(_)
                )
            })
        })
}

fn prefers_directory_order(query: &Query) -> bool {
    let mut slash_seen = false;
    for group in positive_term_groups(query) {
        if slash_seen {
            return true;
        }
        slash_seen = group.iter().any(|term| match term {
            // Unescaping cannot change whether the final character is a slash.
            Term::Bare(text)
            | Term::Literal(text)
            | Term::Boundary(text)
            | Term::Prefix(text)
            | Term::Suffix(text)
            | Term::FullLine(text)
            | Term::Fuzzy(text)
            | Term::Initialism(text) => text.ends_with('/'),
            _ => false,
        });
    }
    false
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
        out: Option<&mut Vec<(usize, usize)>>,
        merge_adjacent: bool,
    ) -> bool {
        self.search_facts(&TextFacts::new(text), out, merge_adjacent)
    }

    fn search_facts(
        &self,
        facts: &TextFacts<'_>,
        mut out: Option<&mut Vec<(usize, usize)>>,
        merge_adjacent: bool,
    ) -> bool {
        self.visit_facts(facts, |start, end| match out.as_deref_mut() {
            Some(out) => {
                push_range(out, start, end, merge_adjacent);
                false
            }
            None => true,
        })
    }

    fn visit(&self, text: &str, found: impl FnMut(usize, usize) -> bool) -> bool {
        self.visit_facts(&TextFacts::new(text), found)
    }

    fn visit_facts(
        &self,
        facts: &TextFacts<'_>,
        mut found: impl FnMut(usize, usize) -> bool,
    ) -> bool {
        let text = facts.text;
        #[cfg(test)]
        examined_occurrence_work(text.len()); // Upper bound for the ASCII check.
        match &self.ascii {
            // Case-insensitive bytes are the folded characters of ASCII text.
            Some(needle) if facts.is_ascii() => {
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
                    let Some(at) = rest[candidates..last_start].iter().position(|b| {
                        #[cfg(test)]
                        examined_occurrence_work(1);
                        *b == lower || *b == upper
                    }) else {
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
            if first.matches(c)
                && let Some(end) = literal_end(&text[byte..], start, needle)
            {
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
        self.search_facts(&TextFacts::new(text), out, merge_adjacent)
    }

    fn search_facts(
        &self,
        facts: &TextFacts<'_>,
        out: Option<&mut Vec<(usize, usize)>>,
        merge_adjacent: bool,
    ) -> bool {
        let text = facts.text;
        match self {
            Style::Literal(literal) => literal.search_facts(facts, out, merge_adjacent),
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
                let before = out.as_ref().map_or_default(|out| out.len());
                let mut output = out;
                let found = greedy_sequence(text, needle, false, |index| {
                    if let Some(out) = &mut output {
                        push_range(out, index, index + 1, merge_adjacent);
                    }
                });
                if found.is_none()
                    && let Some(out) = &mut output
                {
                    out.truncate(before);
                }
                found.is_some()
            }
            Style::Initialism(needle) => {
                let before = out.as_ref().map_or_default(|out| out.len());
                let mut output = out;
                let found = greedy_sequence(text, needle, true, |index| {
                    if let Some(out) = &mut output {
                        push_range(out, index, index + 1, merge_adjacent);
                    }
                });
                if found.is_none()
                    && let Some(out) = &mut output
                {
                    out.truncate(before);
                }
                found.is_some()
            }
        }
    }

    fn precedence_spans(&self, facts: &TextFacts<'_>, out: &mut Vec<(usize, usize)>) -> bool {
        let text = facts.text;
        match self {
            Style::Literal(literal) => literal.search_facts(facts, Some(out), false),
            Style::Regex(regex) => {
                let ascii = facts.is_ascii();
                let mut last_byte = 0;
                let mut last_char = 0;
                let mut byte_to_char = |offset: usize| {
                    if ascii {
                        offset
                    } else {
                        if offset < last_byte {
                            last_byte = 0;
                            last_char = 0;
                        }
                        last_char += text[last_byte..offset].chars().count();
                        last_byte = offset;
                        last_char
                    }
                };
                regex.each_match(text, |captures| {
                    if let Some((start, end)) = captures.get(0) {
                        let start = byte_to_char(start);
                        let end = byte_to_char(end);
                        out.push((start, end));
                    }
                })
            }
            Style::Flex(needle) | Style::Initialism(needle) => {
                let Some((start, end)) =
                    greedy_sequence(text, needle, matches!(self, Style::Initialism(_)), |_| {})
                else {
                    return false;
                };
                out.push((start, end));
                true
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
                        if let Some((start, end)) = captures.get(index)
                            && visit(start..end)
                        {
                            stopped = true;
                            break;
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

struct OrderedHit<'a> {
    style: &'a Style,
    span: Range<usize>,
}

impl Style {
    fn find_from(&self, text: &str, cursor: usize) -> Option<Range<usize>> {
        match self {
            Self::Regex(regex) => {
                // find_at selects the leftmost start, which can end later than
                // a match at a subsequent start. Stop once no remaining start
                // can improve the earliest end.
                let mut at = cursor;
                let mut best: Option<Range<usize>> = None;
                while let Some(hit) = regex.regex.find_at(text, at) {
                    let span = hit.start()..hit.end();
                    if best
                        .as_ref()
                        .is_none_or(|old| (span.end, span.start) < (old.end, old.start))
                    {
                        best = Some(span);
                    }
                    if hit.start() == text.len()
                        || best.as_ref().is_some_and(|best| hit.start() >= best.end)
                    {
                        break;
                    }
                    at = hit.start() + text[hit.start()..].chars().next().unwrap().len_utf8();
                }
                best
            }
            Self::Literal(literal) => {
                if literal.needle.is_empty() {
                    return None;
                }
                for (start, _) in text.char_indices().filter(|(at, _)| *at >= cursor) {
                    if literal.anchored && start != 0 {
                        break;
                    }
                    let mut chars = text[start..].char_indices();
                    let mut end = start;
                    let mut matched = true;
                    for needle in &literal.needle {
                        if let Some((offset, ch)) = chars.next()
                            && needle.matches(ch)
                        {
                            end = start + offset + ch.len_utf8();
                        } else {
                            matched = false;
                            break;
                        }
                    }
                    if matched
                        && (!literal.boundary
                            || (!text[..start].chars().next_back().is_some_and(word_char)
                                && !text[end..].chars().next().is_some_and(word_char)))
                    {
                        return Some(start..end);
                    }
                }
                None
            }
            Self::Flex(needle) | Self::Initialism(needle) => {
                let mut wanted = needle.iter();
                let mut next = wanted.next()?;
                let mut previous_word = text[..cursor]
                    .chars()
                    .next_back()
                    .is_some_and(char::is_alphanumeric);
                let mut start = None;
                for (relative, ch) in text[cursor..].char_indices() {
                    let word = ch.is_alphanumeric();
                    let eligible = !matches!(self, Self::Initialism(_)) || (word && !previous_word);
                    previous_word = word;
                    if eligible && next.matches(ch) {
                        let at = cursor + relative;
                        start.get_or_insert(at);
                        if let Some(n) = wanted.next() {
                            next = n;
                        } else {
                            return Some(start?..at + ch.len_utf8());
                        }
                    }
                }
                None
            }
        }
    }

    fn ordered_paints(
        &self,
        text: &str,
        span: &Range<usize>,
        visit: &mut impl FnMut(Range<usize>),
    ) {
        match self {
            Self::Regex(regex) => {
                let mut locations = regex.locations.borrow_mut();
                if regex
                    .regex
                    .captures_read_at(&mut locations, text, span.start)
                    .is_some()
                {
                    let has_group = (1..locations.len()).any(|i| locations.get(i).is_some());
                    let first = usize::from(has_group);
                    let end = if has_group { locations.len() } else { 1 };
                    for index in first..end {
                        if let Some((start, end)) = locations.get(index) {
                            visit(start..end);
                        }
                    }
                }
            }
            Self::Flex(needle) | Self::Initialism(needle) => {
                let mut wanted = needle.iter();
                let mut next = wanted.next();
                let mut previous_word = text[..span.start]
                    .chars()
                    .next_back()
                    .is_some_and(char::is_alphanumeric);
                for (offset, ch) in text[span.clone()].char_indices() {
                    let word = ch.is_alphanumeric();
                    let eligible = !matches!(self, Self::Initialism(_)) || (word && !previous_word);
                    previous_word = word;
                    if eligible && next.is_some_and(|n| n.matches(ch)) {
                        let start = span.start + offset;
                        visit(start..start + ch.len_utf8());
                        next = wanted.next();
                        if next.is_none() {
                            break;
                        }
                    }
                }
            }
            Self::Literal(_) => visit(span.clone()),
        }
    }
}

impl Component {
    fn find_from<'a>(&'a self, text: &str, cursor: usize) -> Option<OrderedHit<'a>> {
        match self {
            Self::Styles(styles) => styles
                .iter()
                .filter_map(|style| {
                    style
                        .find_from(text, cursor)
                        .map(|span| OrderedHit { style, span })
                })
                .min_by_key(|hit| (hit.span.end, hit.span.start)),
            Self::Or(alternatives) => alternatives
                .iter()
                .filter_map(|component| component.find_from(text, cursor))
                .min_by_key(|hit| (hit.span.end, hit.span.start)),
            _ => None,
        }
    }

    fn is_positive(&self) -> bool {
        match self {
            Self::Styles(_) => true,
            Self::Or(alternatives) => alternatives.iter().any(Self::is_positive),
            Self::Ignore | Self::Invalid | Self::Not(_) | Self::Annotation(_) => false,
        }
    }

    /// Append non-merged character spans for this positive component.
    /// Returns `false` when the component is satisfied without consuming text
    /// (zero-width regex match or non-positive OR branch).
    fn precedence_spans(&self, facts: &TextFacts<'_>, out: &mut Vec<(usize, usize)>) -> bool {
        match self {
            Self::Styles(styles) => {
                let before = out.len();
                let matched = styles
                    .iter()
                    .any(|style| style.precedence_spans(facts, out));
                if !matched {
                    out.truncate(before);
                    return false;
                }
                if out[before..].iter().any(|&(start, end)| start == end) {
                    out.truncate(before);
                    return false;
                }
                out.len() > before
            }
            Self::Or(alternatives) => {
                if alternatives
                    .iter()
                    .any(|alt| !alt.is_positive() && alt.matches_facts(facts, None))
                {
                    return false;
                }
                let before = out.len();
                for alt in alternatives {
                    if alt.is_positive() {
                        let alt_before = out.len();
                        let consumed = alt.precedence_spans(facts, out);
                        if !consumed && alt.matches_facts(facts, None) {
                            out.truncate(before);
                            return false;
                        }
                        if !consumed {
                            out.truncate(alt_before);
                        }
                    }
                }
                out.len() > before
            }
            Self::Ignore | Self::Invalid | Self::Not(_) | Self::Annotation(_) => false,
        }
    }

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
            Term::Ordered(_) => unreachable!("ordered terms compile at query level"),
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
        let text = TextFacts::new(candidate.text);
        let annotation = candidate.annotation.map(TextFacts::new);
        self.matches_facts(&text, annotation.as_ref())
    }

    fn matches_facts(&self, text: &TextFacts<'_>, annotation: Option<&TextFacts<'_>>) -> bool {
        match self {
            Component::Ignore => true,
            Component::Invalid => false,
            Component::Or(alternatives) => alternatives
                .iter()
                .any(|term| term.matches_facts(text, annotation)),
            Component::Styles(styles) => styles
                .iter()
                .any(|style| style.search_facts(text, None, true)),
            Component::Not(inner) => !inner.matches_facts(text, annotation),
            Component::Annotation(inner) => {
                annotation.is_none_or(|annotation| inner.matches_facts(annotation, None))
            }
        }
    }

    /// The ranges of `text` the first style that matches highlights.
    fn ranges(&self, facts: &TextFacts<'_>, out: &mut Vec<(usize, usize)>, merge_adjacent: bool) {
        if let Component::Or(alternatives) = self {
            for term in alternatives {
                term.ranges(facts, out, merge_adjacent);
            }
        } else if let Component::Styles(styles) = self {
            styles
                .iter()
                .any(|style| style.search_facts(facts, Some(out), merge_adjacent));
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

#[inline]
fn spans_overlap(a: (usize, usize), b: (usize, usize)) -> bool {
    a.0 < b.1 && b.0 < a.1
}

#[allow(clippy::too_many_arguments)]
fn search_max_disjoint(
    depth: usize,
    spans: &[(usize, usize)],
    groups: &[(usize, usize)],
    order: &[usize],
    chosen: &mut Vec<(usize, usize)>,
    best: &mut usize,
    steps: &mut usize,
    max_steps: usize,
) {
    let remaining = order.len() - depth;
    if chosen.len() + remaining <= *best {
        return;
    }
    if depth == order.len() {
        *best = (*best).max(chosen.len());
        return;
    }
    if *steps >= max_steps {
        *best = (*best).max(chosen.len());
        return;
    }
    *steps += 1;
    let (start, end) = groups[order[depth]];
    for &span in &spans[start..end] {
        if chosen
            .iter()
            .all(|&existing| !spans_overlap(existing, span))
        {
            chosen.push(span);
            search_max_disjoint(
                depth + 1,
                spans,
                groups,
                order,
                chosen,
                best,
                steps,
                max_steps,
            );
            chosen.pop();
            if *best == order.len() || *steps >= max_steps {
                return;
            }
        }
    }
    if chosen.len() + (remaining - 1) > *best && *steps < max_steps {
        search_max_disjoint(
            depth + 1,
            spans,
            groups,
            order,
            chosen,
            best,
            steps,
            max_steps,
        );
    }
}

fn ascii_equal(a: &[u8], b: &[u8], fold: Fold) -> bool {
    #[cfg(test)]
    examined_occurrence_work(a.len()); // Upper bound for byte comparisons.
    match fold {
        Fold::Case => a.eq_ignore_ascii_case(b),
        Fold::Exact => a == b,
    }
}

impl Orderless {
    fn ordered_chains(&self) -> &[Vec<Component>] {
        self.ordered.as_deref().map_or(&[], |chains| &chains.0)
    }

    fn eval_chain<'a>(
        chain: impl IntoIterator<Item = &'a Component>,
        text: &str,
        mut visit: impl FnMut(OrderedHit<'a>),
    ) -> bool {
        let mut cursor = 0;
        for component in chain {
            let Some(hit) = component.find_from(text, cursor) else {
                return false;
            };
            cursor = hit.span.end;
            visit(hit);
        }
        true
    }

    pub(crate) fn new(query: &str) -> Self {
        Self::with_options(query, QueryOptions::default())
    }

    pub(crate) fn with_options(query: &str, options: QueryOptions) -> Self {
        Self::from_query(&Query::parse(query), options)
    }

    pub(crate) fn from_query(query: &Query, options: QueryOptions) -> Self {
        #[cfg(test)]
        COMPILE_COUNT.with(|count| {
            if let Some(current) = count.get() {
                count.set(Some(current + 1));
            }
        });
        let mut errors = Vec::new();
        let mut ordered = Vec::new();
        let components: Vec<Component> = query
            .groups
            .iter()
            .filter_map(|group| {
                if let [Term::Ordered(chain)] = group.as_slice() {
                    let mut compiled = Vec::new();
                    for alternatives in chain {
                        if alternatives.iter().any(|term| {
                            matches!(
                                term,
                                Term::Not(_)
                                    | Term::Annotation(_)
                                    | Term::Ignore
                                    | Term::Invalid(_)
                            )
                        }) {
                            errors.push("Ordered operands must be positive text predicates".into());
                        }
                        let mut terms = alternatives
                            .iter()
                            .map(|term| Component::compile(term, options, &mut errors))
                            .collect::<Vec<_>>();
                        compiled.push(if terms.len() == 1 {
                            terms.pop().unwrap()
                        } else {
                            Component::Or(terms)
                        });
                    }
                    ordered.push(compiled);
                    return None;
                }
                Some(if group.len() == 1 {
                    Component::compile(&group[0], options, &mut errors)
                } else {
                    Component::Or(
                        group
                            .iter()
                            .map(|term| Component::compile(term, options, &mut errors))
                            .collect(),
                    )
                })
            })
            .collect();
        let positive_components = components
            .iter()
            .filter(|component| component.is_positive())
            .count()
            + ordered.iter().map(Vec::len).sum::<usize>();
        let precedence_order = prefers_directory_order(query).then(|| {
            let mut operands = Vec::with_capacity(positive_components);
            let mut component = 0;
            let mut chain = 0;
            for group in &query.groups {
                if matches!(group.as_slice(), [Term::Ordered(_)]) {
                    for (operand, term) in ordered[chain].iter().enumerate() {
                        if term.is_positive() {
                            operands.push(PrecedenceOperand::Ordered { chain, operand });
                        }
                    }
                    chain += 1;
                } else {
                    if components[component].is_positive() {
                        operands.push(PrecedenceOperand::Component(component));
                    }
                    component += 1;
                }
            }
            operands.into_boxed_slice()
        });
        Self {
            components,
            positive_components,
            ordered: (!ordered.is_empty()).then(|| Box::new(OrderedChains(ordered))),
            precedence_order,
            errors,
        }
    }

    pub(crate) fn errors(&self) -> &[String] {
        &self.errors
    }

    /// Whether selection precedence can distinguish candidates by disjoint
    /// positive term matches. Queries with at most one positive component
    /// skip precedence scoring completely.
    pub(crate) fn has_multiple_positive_components(&self) -> bool {
        self.positive_components > 1
    }

    /// Compute shared selection precedence for a matching candidate `text`,
    /// reusing caller-owned `scratch` buffers with zero per-entry allocation.
    pub(crate) fn match_precedence_into(
        &self,
        text: &str,
        scratch: &mut PrecedenceScratch,
    ) -> MatchPrecedence {
        if self.positive_components <= 1 {
            return MatchPrecedence {
                ordered_match: false,
                disjoint_terms: self.positive_components as u8,
            };
        }
        let ordered_match = self.precedence_order.as_ref().is_some_and(|operands| {
            Self::eval_chain(
                operands.iter().map(|operand| match *operand {
                    PrecedenceOperand::Component(index) => &self.components[index],
                    PrecedenceOperand::Ordered { chain, operand } => {
                        &self.ordered_chains()[chain][operand]
                    }
                }),
                text,
                |_| {},
            )
        });
        scratch.clear();
        let facts = TextFacts::new(text);
        let mut free_terms = 0usize;
        for component in &self.components {
            if !component.is_positive() {
                continue;
            }
            let start = scratch.spans.len();
            if component.precedence_spans(&facts, &mut scratch.spans) {
                scratch.groups.push((start, scratch.spans.len()));
            } else {
                free_terms += 1;
            }
        }
        for chain in self.ordered_chains() {
            Self::eval_chain(chain, text, |hit| {
                let start = text[..hit.span.start].chars().count();
                let end = text[..hit.span.end].chars().count();
                if start < end {
                    let at = scratch.spans.len();
                    scratch.spans.push((start, end));
                    scratch.groups.push((at, at + 1));
                } else {
                    free_terms += 1;
                }
            });
        }
        let group_count = scratch.groups.len();
        if group_count <= 1 {
            return MatchPrecedence {
                ordered_match,
                disjoint_terms: (free_terms + group_count).min(u8::MAX as usize) as u8,
            };
        }
        let mut first_disjoint = true;
        'fast: for i in 0..group_count {
            let a = scratch.spans[scratch.groups[i].0];
            for j in (i + 1)..group_count {
                let b = scratch.spans[scratch.groups[j].0];
                if spans_overlap(a, b) {
                    first_disjoint = false;
                    break 'fast;
                }
            }
        }
        if first_disjoint {
            return MatchPrecedence {
                ordered_match,
                disjoint_terms: (free_terms + group_count).min(u8::MAX as usize) as u8,
            };
        }
        scratch.order.extend(0..group_count);
        scratch.order.sort_unstable_by_key(|&index| {
            let (start, end) = scratch.groups[index];
            end - start
        });
        let mut best = 0usize;
        let mut steps = 0usize;
        const MAX_DISJOINT_STEPS: usize = 64;
        search_max_disjoint(
            0,
            &scratch.spans,
            &scratch.groups,
            &scratch.order,
            &mut scratch.chosen,
            &mut best,
            &mut steps,
            MAX_DISJOINT_STEPS,
        );
        MatchPrecedence {
            ordered_match,
            disjoint_terms: (free_terms + best).min(u8::MAX as usize) as u8,
        }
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
        let mut first = self
            .components
            .iter()
            .filter_map(|component| component.first_positive_byte(text))
            .min();
        for chain in self.ordered_chains() {
            Self::eval_chain(chain, text, |hit| {
                let mut painted = None;
                hit.style.ordered_paints(text, &hit.span, &mut |span| {
                    if span.start < span.end {
                        painted =
                            Some(painted.map_or(span.start, |old: usize| old.min(span.start)));
                    }
                });
                let position = painted.unwrap_or(hit.span.start);
                first = Some(first.map_or(position, |old| old.min(position)));
            });
        }
        first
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
        if !self.matches(text) {
            return true;
        }
        if self
            .components
            .iter()
            .any(|component| component.visit_positive_spans(text, false, &mut visit))
        {
            return false;
        }
        let mut stopped = false;
        for chain in self.ordered_chains() {
            Self::eval_chain(chain, text, |hit| {
                if !stopped {
                    stopped = visit(hit.span);
                }
            });
        }
        !stopped
    }

    /// Stream highlighted byte spans with the same capture and disjoint-flex
    /// semantics as ordinary query painting. Returning true stops the visitor.
    pub(crate) fn visit_positive_paints(
        &self,
        text: &str,
        mut visit: impl FnMut(Range<usize>) -> bool,
    ) -> bool {
        if !self.matches(text) {
            return true;
        }
        if self
            .components
            .iter()
            .any(|component| component.visit_positive_spans(text, true, &mut visit))
        {
            return false;
        }
        let mut stopped = false;
        for chain in self.ordered_chains() {
            Self::eval_chain(chain, text, |hit| {
                hit.style.ordered_paints(text, &hit.span, &mut |span| {
                    if !stopped {
                        stopped = visit(span);
                    }
                });
            });
        }
        !stopped
    }

    /// Whether the candidate matches every component.
    pub(crate) fn matches<'a>(&self, candidate: impl Into<Candidate<'a>>) -> bool {
        let candidate = candidate.into();
        let text = TextFacts::new(candidate.text);
        let annotation = candidate.annotation.map(TextFacts::new);
        self.matches_facts(&text, annotation.as_ref())
    }

    fn matches_facts(&self, text: &TextFacts<'_>, annotation: Option<&TextFacts<'_>>) -> bool {
        self.errors.is_empty()
            && self
                .components
                .iter()
                .all(|component| component.matches_facts(text, annotation))
            && self
                .ordered_chains()
                .iter()
                .all(|chain| Self::eval_chain(chain, text.text, |_| {}))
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
            .extend(text.char_indices().map(|(byte, _)| {
                #[cfg(test)]
                examined_occurrence_work(1);
                byte
            }));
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
        let matches = matches
            && self
                .ordered_chains()
                .iter()
                .all(|chain| Self::eval_chain(chain, text, |_| {}));
        if matches {
            for chain in self.ordered_chains() {
                Self::eval_chain(chain, text, |hit| {
                    let start = scratch.boundaries.binary_search(&hit.span.start).unwrap();
                    let end = scratch.boundaries.binary_search(&hit.span.end).unwrap();
                    if start == end {
                        return;
                    }
                    let paint_start = scratch.paint_chars.len();
                    hit.style.ordered_paints(text, &hit.span, &mut |paint| {
                        if paint.start < paint.end {
                            scratch.paint_chars.push((
                                scratch.boundaries.binary_search(&paint.start).unwrap(),
                                scratch.boundaries.binary_search(&paint.end).unwrap(),
                            ));
                        }
                    });
                    scratch.seeds.push(OccurrenceSeed {
                        start,
                        end,
                        paint_start,
                        paint_end: scratch.paint_chars.len(),
                    });
                });
            }
        }
        if !matches {
            scratch.seeds.clear();
            scratch.paint_chars.clear();
            return false;
        }
        scratch.seeds.sort_unstable_by_key(|seed| {
            #[cfg(test)]
            examined_occurrence_work(1);
            (seed.start, seed.end)
        });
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
        if self.ordered.is_some() && self.matches(text) {
            for chain in self.ordered_chains() {
                Self::eval_chain(chain, text, |hit| {
                    hit.style.ordered_paints(text, &hit.span, &mut |paint| {
                        let start = paint.start.max(bytes.start);
                        let end = paint.end.min(bytes.end);
                        if start < end {
                            out.push((
                                text[bytes.start..start].chars().count(),
                                text[bytes.start..end].chars().count(),
                            ));
                        }
                    })
                });
            }
        }
    }

    /// Reuse caller-owned character range storage for warm candidate drawing.
    pub(crate) fn ranges_into(&self, text: &str, offset: usize, out: &mut Vec<(usize, usize)>) {
        out.clear();
        let facts = TextFacts::new(text);
        for component in &self.components {
            component.ranges(&facts, out, true);
        }
        if self.ordered.is_some() && self.matches(text) {
            for chain in self.ordered_chains() {
                Self::eval_chain(chain, text, |hit| {
                    hit.style.ordered_paints(text, &hit.span, &mut |paint| {
                        if paint.start < paint.end {
                            out.push((
                                text[..paint.start].chars().count(),
                                text[..paint.end].chars().count(),
                            ));
                        }
                    })
                });
            }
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
mod tests;

#[cfg(test)]
mod properties;

#[cfg(test)]
mod content_tests;
