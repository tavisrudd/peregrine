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

/// What a search matches: the text, and what a picker shows beside it.
#[derive(Clone, Copy)]
pub(super) struct Candidate<'a> {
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
pub(super) struct Orderless {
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

fn push_range(out: &mut Vec<(usize, usize)>, start: usize, end: usize) {
    match out.last_mut() {
        Some(last) if last.1 == start => last.1 = end,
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

    fn search(&self, text: &str, out: Option<&mut Vec<(usize, usize)>>) -> bool {
        match &self.ascii {
            // Case-insensitive bytes are the folded characters of ASCII text.
            Some(needle) if text.is_ascii() => self.search_ascii(text.as_bytes(), needle, out),
            _ => self.search_chars(text, out),
        }
    }

    /// The hot path of every picker: ASCII text against an ASCII needle.
    fn search_ascii(
        &self,
        text: &[u8],
        needle: &[u8],
        mut out: Option<&mut Vec<(usize, usize)>>,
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
                Some(out) => push_range(out, start, start + needle.len()),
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
    fn search_chars(&self, text: &str, mut out: Option<&mut Vec<(usize, usize)>>) -> bool {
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
                        Some(out) => push_range(out, start, end),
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
    fn search(&self, text: &str, mut out: Option<&mut Vec<(usize, usize)>>) -> bool {
        match self {
            Style::Literal(literal) => literal.search(text, out),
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
                let mut wanted = needle.iter().peekable();
                for (index, c) in text.chars().enumerate() {
                    if wanted
                        .next_if(|want| Some(**want) == fold_char(c, Fold::Case))
                        .is_some()
                    {
                        if let Some(out) = out.as_deref_mut() {
                            push_range(out, index, index + 1);
                        }
                    }
                }
                wanted.peek().is_none()
            }
            Style::Initialism(needle) => {
                let mut wanted = needle.iter().peekable();
                let mut previous_word = false;
                for (index, c) in text.chars().enumerate() {
                    let word = c.is_alphanumeric();
                    let starts_word = word && !previous_word;
                    previous_word = word;
                    if starts_word
                        && wanted
                            .next_if(|want| fold_char(c, Fold::Case) == Some(**want))
                            .is_some()
                    {
                        if let Some(out) = out.as_deref_mut() {
                            push_range(out, index, index + 1);
                        }
                    }
                }
                wanted.peek().is_none()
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
                .any(|style| style.search(candidate.text, None)),
            Component::Not(inner) => !inner.matches(candidate),
            Component::Annotation(inner) => candidate
                .annotation
                .is_none_or(|annotation| inner.matches(&Candidate::from(annotation))),
        }
    }

    /// The ranges of `text` the first style that matches highlights.
    fn ranges(&self, text: &str, out: &mut Vec<(usize, usize)>) {
        if let Component::Styles(styles) = self {
            styles.iter().any(|style| style.search(text, Some(out)));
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
    pub(super) fn new(query: &str) -> Self {
        Self {
            components: query.split_whitespace().map(Component::new).collect(),
        }
    }

    /// Whether the candidate matches every component.
    pub(super) fn matches<'a>(&self, candidate: impl Into<Candidate<'a>>) -> bool {
        let candidate = candidate.into();
        self.components
            .iter()
            .all(|component| component.matches(&candidate))
    }

    /// The character ranges of `text` to highlight: the matches of each
    /// component that matches it. `!` and `&` components highlight nothing.
    pub(super) fn ranges(&self, text: &str) -> Vec<(usize, usize)> {
        self.ranges_from(text, 0)
    }

    /// Reuse one scratch buffer while preparing match anchors for a query.
    pub(super) fn ranges_into(&self, text: &str, out: &mut Vec<(usize, usize)>) {
        out.clear();
        for component in &self.components {
            component.ranges(text, out);
        }
    }
    /// [`Orderless::ranges`] for `text` drawn `offset` characters into its
    /// row.
    pub(super) fn ranges_from(&self, text: &str, offset: usize) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        for component in &self.components {
            component.ranges(text, &mut out);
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
    use super::{Candidate, Orderless};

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
                    let found_fast = literal.search(text, Some(&mut fast));
                    let found_slow = literal.search_chars(text, Some(&mut slow));
                    assert_eq!(found_fast, found_slow, "{needle} in {text:?}");
                    assert_eq!(fast, slow, "{needle} in {text:?}");
                    assert_eq!(literal.search(text, None), found_fast);
                }
            }
        }
    }

    #[test]
    fn offsets_shift_the_ranges() {
        assert_eq!(Orderless::new("fo").ranges_from("foo", 4), vec![(4, 6)]);
    }

    #[test]
    fn literals_fold_unicode_case() {
        assert_eq!(Orderless::new("i").ranges("İstanbul")[0], (0, 1));
    }
}
