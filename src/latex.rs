//! Terminal projection of parsed LaTeX math. Unknown commands remain visible.

use pulldown_latex::{push_mathml, Parser as MathParser, RenderConfig, Storage};
use roxmltree::{Document, Node};
use std::borrow::Cow;

pub fn fragment(source: &str) -> String {
    let body = source
        .strip_prefix("$$")
        .and_then(|s| s.strip_suffix("$$"))
        .or_else(|| source.strip_prefix('$').and_then(|s| s.strip_suffix('$')))
        .or_else(|| {
            source
                .strip_prefix("\\(")
                .and_then(|s| s.strip_suffix("\\)"))
        })
        .or_else(|| {
            source
                .strip_prefix("\\[")
                .and_then(|s| s.strip_suffix("\\]"))
        })
        .unwrap_or(source);
    let body = strip_labels(body.trim());
    if nesting_depth(&body) > MAX_MATHML_NESTING {
        return render(&body);
    }
    render_mathml_text(&body).unwrap_or_else(|| render(&body))
}

/// Deepest group, script or command-argument nesting the local parser
/// follows. Past it, the remaining braces and arguments are copied as raw
/// text, so a hostile document cannot overflow the stack of the thread that
/// renders it.
const MAX_NESTING: usize = 64;

/// Deepest nesting handed to `pulldown-latex`, `roxmltree` and the MathML
/// walk, which all recurse once per level. Deeper fragments get the local
/// parser's rendering instead. 64 levels of every probed shape fit in a
/// 2 MiB thread stack in a debug build; 128 chained `\frac` did not.
const MAX_MATHML_NESTING: usize = 64;

/// Commands whose arguments nest inside them, with their argument counts.
/// Commands not listed take no argument here; an unknown command makes
/// `pulldown-latex` fail before it recurses, and the local parser takes over.
fn command_arity(name: &[u8]) -> usize {
    match name {
        b"frac" | b"dfrac" | b"tfrac" | b"cfrac" | b"binom" | b"dbinom" | b"tbinom"
        | b"stackrel" | b"overset" | b"underset" | b"xrightarrow" | b"xleftarrow" => 2,
        b"genfrac" => 6,
        b"sqrt" | b"text" | b"textbf" | b"textit" | b"textrm" | b"mathrm" | b"mathit"
        | b"mathbf" | b"mathsf" | b"mathtt" | b"mathcal" | b"mathbb" | b"mathfrak" | b"mathscr"
        | b"boldsymbol" | b"bm" | b"operatorname" | b"overline" | b"underline" | b"bar"
        | b"hat" | b"widehat" | b"tilde" | b"widetilde" | b"vec" | b"dot" | b"ddot" | b"acute"
        | b"grave" | b"check" | b"breve" | b"overbrace" | b"underbrace" | b"overrightarrow"
        | b"overleftarrow" | b"cancel" | b"boxed" | b"phantom" | b"hphantom" | b"vphantom"
        | b"color" | b"textcolor" => 1,
        _ => 0,
    }
}

/// How deeply a fragment nests, measured in one pass: open braces and optional
/// argument brackets, open `\left` and `\begin` pairs, plus the larger of two
/// chain measures: the
/// listed commands and `^`/`_` scripts still waiting for their arguments, and
/// the current run of commands or scripts with no content between them (which
/// also catches argument-taking commands missing from `command_arity`). A long
/// flat equation stays shallow; a chain such as `\sqrt\sqrt\sqrt x` or
/// `\frac a\frac a\frac a b` counts one level per link.
fn nesting_depth(source: &str) -> usize {
    let bytes = source.as_bytes();
    let mut braces = 0usize;
    let mut delimiters = 0usize;
    // Brace depths at optional argument brackets. Keep their contents in a
    // separate scope so they cannot consume the command's required arguments.
    let mut optional = Vec::new();
    // Argument-taking commands and scripts still open: (scope level, arguments left).
    let mut pending: Vec<(usize, usize)> = Vec::new();
    let mut run = 0usize;
    let mut deepest = 0;
    // A finished item at `level` fills one argument of the innermost pending
    // command there; a command whose last argument is filled is itself a
    // finished item.
    let finish_item = |pending: &mut Vec<(usize, usize)>, level: usize| {
        while let Some(top) = pending.last_mut() {
            if top.0 != level {
                break;
            }
            top.1 -= 1;
            if top.1 > 0 {
                break;
            }
            pending.pop();
        }
    };
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        index += 1;
        let level = braces + optional.len();
        match byte {
            b'\\' => {
                let start = index;
                while index < bytes.len() && bytes[index].is_ascii_alphabetic() {
                    index += 1;
                }
                let name = &bytes[start..index];
                if name.is_empty() {
                    // `\\`, `\,` and other one-character control symbols.
                    index = (index + 1).min(bytes.len());
                    continue;
                }
                match name {
                    b"left" | b"begin" => delimiters += 1,
                    b"right" | b"end" => {
                        delimiters = delimiters.saturating_sub(1);
                        finish_item(&mut pending, level);
                        run = 0;
                    }
                    _ => match command_arity(name) {
                        0 => {
                            finish_item(&mut pending, level);
                            run += 1;
                        }
                        arity => {
                            pending.push((level, arity));
                            run += 1;
                            // Scan optional arguments, including nested brackets,
                            // rather than hiding their depth from the guard.
                            let rest = source[index..].trim_start();
                            if rest.starts_with('[') {
                                optional.push(braces);
                                index = source.len() - rest.len() + 1;
                            }
                        }
                    },
                }
            }
            b'^' | b'_' => {
                pending.push((level, 1));
                run += 1;
            }
            b'[' if !optional.is_empty() => optional.push(braces),
            b']' if !optional.is_empty() => {
                if optional.last() != Some(&braces) {
                    // A bracket crossing a brace group has no shared scope
                    // boundary. Reject this malformed input conservatively.
                    return MAX_MATHML_NESTING + 1;
                }
                while pending.last().is_some_and(|top| top.0 >= level) {
                    pending.pop();
                }
                optional.pop();
                run = 0;
            }
            b'{' => braces += 1,
            b'}' => {
                if optional.last() == Some(&braces) {
                    return MAX_MATHML_NESTING + 1;
                }
                // Commands left waiting inside the group end with it.
                while pending.last().is_some_and(|top| top.0 >= level) {
                    pending.pop();
                }
                braces = braces.saturating_sub(1);
                finish_item(&mut pending, braces + optional.len());
                run = 0;
            }
            b' ' | b'\t' | b'\n' | b'\r' => {}
            _ => {
                finish_item(&mut pending, level);
                run = 0;
            }
        }
        deepest = deepest.max(braces + optional.len() + delimiters + pending.len().max(run));
    }
    deepest
}

fn strip_labels(source: &str) -> Cow<'_, str> {
    let mut cursor = 0;
    let mut result = String::new();
    let mut found = false;
    while let Some(relative) = source[cursor..].find("\\label{") {
        let start = cursor + relative;
        let label_start = start + "\\label{".len();
        let Some(relative_end) = source[label_start..].find('}') else {
            break;
        };
        result.push_str(&source[cursor..start]);
        let label_end = label_start + relative_end;
        found = true;
        cursor = label_end + 1;
    }
    if !found {
        Cow::Borrowed(source)
    } else {
        result.push_str(&source[cursor..]);
        Cow::Owned(result)
    }
}

fn render_mathml_text(source: &str) -> Option<String> {
    let storage = Storage::new();
    let events: Vec<_> = MathParser::new(source, &storage)
        .collect::<Result<_, _>>()
        .ok()?;
    let mut mathml = String::new();
    push_mathml(
        &mut mathml,
        events.into_iter().map(Ok::<_, pulldown_latex::ParserError>),
        RenderConfig::default(),
    )
    .ok()?;
    let document = Document::parse(&mathml).ok()?;
    let text = render_math_node(document.root_element());
    (!text.is_empty()).then_some(text)
}

fn render_math_node(node: Node<'_, '_>) -> String {
    if node.is_text() {
        return node
            .text()
            .unwrap_or("")
            .replace(['\u{2061}', '\u{2062}'], "");
    }
    let child = |index: usize| {
        node.children()
            .filter(Node::is_element)
            .nth(index)
            .map(render_math_node)
            .unwrap_or_default()
    };
    match node.tag_name().name() {
        "mi" | "mn" | "mo" | "mtext" | "ms" => {
            node.children().map(render_math_node).collect::<String>()
        }
        "msup" => format!("{}{}", child(0), script(&child(1), true)),
        "msub" => format!("{}{}", child(0), script(&child(1), false)),
        "msubsup" => format!(
            "{}{}{}",
            child(0),
            script(&child(1), false),
            script(&child(2), true)
        ),
        "mfrac"
            if node
                .attribute("linethickness")
                .is_some_and(|value| value == "0" || value == "0em") =>
        {
            format!("{} choose {}", child(0), child(1))
        }
        "mfrac" => format!("{}⁄{}", fraction_part(&child(0)), fraction_part(&child(1))),
        "msqrt" => format!("√({})", render_math_children(node, "")),
        "mroot" => format!("{}√({})", script(&child(1), true), child(0)),
        "mspace" => " ".to_owned(),
        "mtr" => render_math_children(node, "  "),
        "mtable" => render_math_children(node, "; "),
        _ => render_math_children(node, ""),
    }
}

fn render_math_children(node: Node<'_, '_>, separator: &str) -> String {
    let mut output = String::new();
    for child in node.children().filter(Node::is_element) {
        if !output.is_empty() {
            output.push_str(separator);
        }
        output.push_str(&render_math_node(child));
    }
    output
}

/// One line of a LaTeX environment: a frame for its `\begin` and `\end`
/// lines, which plain rows keep as typed, then its math, indented under
/// the frame except in plain rows.
pub fn environment_line(source: &str, plain: bool) -> String {
    let trimmed = source.trim();
    if plain && (trimmed.starts_with("\\begin{") || trimmed.starts_with("\\end{")) {
        return trimmed.to_owned();
    }
    if let Some(name) = trimmed
        .strip_prefix("\\begin{")
        .and_then(|s| s.strip_suffix('}'))
    {
        return format!("╭─ {name}");
    }
    if trimmed.starts_with("\\end{") && trimmed.ends_with('}') {
        return "╰─".into();
    }
    let body = trimmed.strip_suffix("\\\\").unwrap_or(trimmed).trim();
    let body = body.replace('&', "");
    if plain {
        render(&body)
    } else {
        format!("  {}", render(&body))
    }
}

fn render(source: &str) -> String {
    Parser {
        chars: source.chars().collect(),
        pos: 0,
        depth: 0,
    }
    .sequence(false)
}

struct Parser {
    chars: Vec<char>,
    pos: usize,
    depth: usize,
}

impl Parser {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn take(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += 1;
        Some(ch)
    }

    fn sequence(&mut self, group: bool) -> String {
        let mut out = String::new();
        while let Some(ch) = self.peek() {
            if group && ch == '}' {
                self.pos += 1;
                return out;
            }
            match ch {
                '{' if self.depth >= MAX_NESTING => {
                    self.pos += 1;
                    out.push('{');
                }
                '{' => {
                    self.pos += 1;
                    self.depth += 1;
                    out.push_str(&self.sequence(true));
                    self.depth -= 1;
                }
                '^' | '_' => {
                    self.pos += 1;
                    let value = self.argument();
                    out.push_str(&script(&value, ch == '^'));
                }
                '\\' => {
                    self.pos += 1;
                    out.push_str(&self.command());
                }
                '~' => {
                    self.pos += 1;
                    out.push(' ');
                }
                '\n' | '\r' | '\t' => {
                    self.pos += 1;
                    out.push(' ');
                }
                _ => {
                    self.pos += 1;
                    out.push(ch);
                }
            }
        }
        if group {
            out.insert(0, '{');
        }
        out
    }

    fn argument(&mut self) -> String {
        while self.peek() == Some(' ') {
            self.pos += 1;
        }
        if self.depth >= MAX_NESTING {
            return self.take().map(String::from).unwrap_or_default();
        }
        self.depth += 1;
        let value = self.argument_value();
        self.depth -= 1;
        value
    }

    fn argument_value(&mut self) -> String {
        match self.peek() {
            Some('{') => {
                self.pos += 1;
                self.sequence(true)
            }
            Some('\\') => {
                self.pos += 1;
                self.command()
            }
            Some(ch) => {
                self.pos += 1;
                ch.to_string()
            }
            None => String::new(),
        }
    }

    fn command(&mut self) -> String {
        let start = self.pos;
        while self.peek().is_some_and(char::is_alphabetic) {
            self.pos += 1;
        }
        if start == self.pos {
            return match self.take() {
                Some(',') | Some(';') => " ".into(),
                Some('!') => String::new(),
                Some(ch) => ch.to_string(),
                None => "\\".into(),
            };
        }
        let name: String = self.chars[start..self.pos].iter().collect();
        match name.as_str() {
            "frac" | "dfrac" | "tfrac" => {
                let numerator = self.argument();
                let denominator = self.argument();
                if denominator.is_empty() {
                    return format!("\\{name}{{{numerator}}}");
                }
                format!(
                    "{}⁄{}",
                    fraction_part(&numerator),
                    fraction_part(&denominator)
                )
            }
            "sqrt" => {
                let index = if self.peek() == Some('[') {
                    self.pos += 1;
                    let start = self.pos;
                    while self.peek().is_some_and(|c| c != ']') {
                        self.pos += 1;
                    }
                    let index: String = self.chars[start..self.pos].iter().collect();
                    if self.peek() == Some(']') {
                        self.pos += 1;
                    }
                    Some(index)
                } else {
                    None
                };
                let value = self.argument();
                match index.as_deref() {
                    Some("3") => format!("∛({value})"),
                    Some("4") => format!("∜({value})"),
                    Some(index) => format!("{}√({value})", script(index, true)),
                    None => format!("√({value})"),
                }
            }
            "text" | "mathrm" | "mathit" | "mathbf" | "operatorname" | "mathcal" => self.argument(),
            "mathbb" => blackboard(&self.argument()),
            "left" | "right" => String::new(),
            "overline" | "bar" => accent(&self.argument(), '\u{0305}'),
            "hat" => accent(&self.argument(), '\u{0302}'),
            "vec" => accent(&self.argument(), '\u{20d7}'),
            "dot" => accent(&self.argument(), '\u{0307}'),
            "quad" | "qquad" => " ".into(),
            _ => symbol(&name).map(str::to_owned).unwrap_or_else(|| {
                if self.peek() == Some('{') {
                    format!("\\{name}{{{}}}", self.argument())
                } else {
                    format!("\\{name}")
                }
            }),
        }
    }
}

fn fraction_part(text: &str) -> String {
    if text.chars().count() == 1 || text.chars().all(char::is_alphanumeric) {
        text.into()
    } else {
        format!("({text})")
    }
}

fn script(value: &str, upper: bool) -> String {
    let translated: Option<String> = value
        .chars()
        .map(|c| {
            let from = if upper {
                "0123456789+-=()ni"
            } else {
                "0123456789+-=()aeioxr"
            };
            let to = if upper {
                "⁰¹²³⁴⁵⁶⁷⁸⁹⁺⁻⁼⁽⁾ⁿⁱ"
            } else {
                "₀₁₂₃₄₅₆₇₈₉₊₋₌₍₎ₐₑᵢₒₓᵣ"
            };
            from.chars()
                .position(|candidate| candidate == c)
                .and_then(|i| to.chars().nth(i))
        })
        .collect();
    translated.unwrap_or_else(|| {
        if upper {
            format!("⁽{value}⁾")
        } else {
            format!("₍{value}₎")
        }
    })
}

/// Characters with a Unicode superscript form, and those forms.
const SUPERSCRIPT_FROM: &str = "0123456789+-=()abcdefghijklmnoprstuvwxyzABDEGHIJKLMNOPRTUVW";
const SUPERSCRIPT_TO: &str = "⁰¹²³⁴⁵⁶⁷⁸⁹⁺⁻⁼⁽⁾ᵃᵇᶜᵈᵉᶠᵍʰⁱʲᵏˡᵐⁿᵒᵖʳˢᵗᵘᵛʷˣʸᶻᴬᴮᴰᴱᴳᴴᴵᴶᴷᴸᴹᴺᴼᴾᴿᵀᵁⱽᵂ";
/// Characters with a Unicode subscript form, and those forms.
const SUBSCRIPT_FROM: &str = "0123456789+-=()aehijklmnoprstuvx";
const SUBSCRIPT_TO: &str = "₀₁₂₃₄₅₆₇₈₉₊₋₌₍₎ₐₑₕᵢⱼₖₗₘₙₒₚᵣₛₜᵤᵥₓ";

/// An Org superscript (`upper`) or subscript in Unicode script characters,
/// or `None` when some character has no script form. Math keeps `script`,
/// whose smaller table falls back to parentheses.
pub fn org_script(value: &str, upper: bool) -> Option<String> {
    let mut output = String::new();
    org_script_into(value, upper, &mut output).then_some(output)
}

/// Append Unicode script characters using the same table as the reference
/// renderer. An unconvertible value leaves the caller's reused buffer intact.
pub(crate) fn org_script_into(value: &str, upper: bool, output: &mut String) -> bool {
    let (from, to) = if upper {
        (SUPERSCRIPT_FROM, SUPERSCRIPT_TO)
    } else {
        (SUBSCRIPT_FROM, SUBSCRIPT_TO)
    };
    let translated = |ch| {
        from.chars()
            .position(|candidate| candidate == ch)
            .and_then(|index| to.chars().nth(index))
    };
    let start = output.len();
    for ch in value.chars() {
        let Some(scripted) = translated(ch) else {
            output.truncate(start);
            return false;
        };
        output.push(scripted);
    }
    true
}

fn accent(value: &str, mark: char) -> String {
    value.chars().map(|ch| format!("{ch}{mark}")).collect()
}

fn blackboard(value: &str) -> String {
    value
        .chars()
        .map(|ch| match ch {
            'R' => 'ℝ',
            'N' => 'ℕ',
            'Z' => 'ℤ',
            'Q' => 'ℚ',
            'C' => 'ℂ',
            'P' => 'ℙ',
            _ => ch,
        })
        .collect()
}

fn symbol(name: &str) -> Option<&'static str> {
    Some(match name {
        "alpha" => "α",
        "beta" => "β",
        "gamma" => "γ",
        "delta" => "δ",
        "epsilon" | "varepsilon" => "ε",
        "zeta" => "ζ",
        "eta" => "η",
        "theta" | "vartheta" => "θ",
        "iota" => "ι",
        "kappa" => "κ",
        "lambda" => "λ",
        "mu" => "μ",
        "nu" => "ν",
        "xi" => "ξ",
        "pi" | "varpi" => "π",
        "rho" | "varrho" => "ρ",
        "sigma" => "σ",
        "tau" => "τ",
        "upsilon" => "υ",
        "phi" | "varphi" => "φ",
        "chi" => "χ",
        "psi" => "ψ",
        "omega" => "ω",
        "Gamma" => "Γ",
        "Delta" => "Δ",
        "Theta" => "Θ",
        "Lambda" => "Λ",
        "Xi" => "Ξ",
        "Pi" => "Π",
        "Sigma" => "Σ",
        "Phi" => "Φ",
        "Psi" => "Ψ",
        "Omega" => "Ω",
        "P" | "PP" => "ℙ",
        "infty" => "∞",
        "partial" => "∂",
        "nabla" => "∇",
        "sum" => "∑",
        "prod" => "∏",
        "int" => "∫",
        "oint" => "∮",
        "cdot" => "·",
        "times" => "×",
        "star" => "⋆",
        "pm" => "±",
        "mp" => "∓",
        "div" => "÷",
        "le" | "leq" => "≤",
        "ge" | "geq" => "≥",
        "ne" | "neq" => "≠",
        "approx" => "≈",
        "equiv" => "≡",
        "sim" => "∼",
        "cong" => "≅",
        "propto" => "∝",
        "in" => "∈",
        "notin" => "∉",
        "subset" => "⊂",
        "subseteq" => "⊆",
        "supset" => "⊃",
        "supseteq" => "⊇",
        "cup" => "∪",
        "cap" => "∩",
        "emptyset" | "varnothing" => "∅",
        "forall" => "∀",
        "exists" => "∃",
        "neg" | "lnot" => "¬",
        "land" | "wedge" => "∧",
        "lor" | "vee" => "∨",
        "to" | "rightarrow" => "→",
        "leftarrow" => "←",
        "leftrightarrow" => "↔",
        "Rightarrow" | "implies" => "⇒",
        "Leftarrow" => "⇐",
        "Leftrightarrow" | "iff" => "⇔",
        "ldots" | "dots" => "…",
        "cdots" => "⋯",
        "mid" => "∣",
        "angle" => "∠",
        "perp" => "⊥",
        _ => return None,
    })
}

#[cfg(test)]
mod tests;
