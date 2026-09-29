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
    if nesting_bound(&body) > MAX_MATHML_NESTING {
        return render(&body);
    }
    render_mathml_text(&body).unwrap_or_else(|| render(&body))
}

/// Deepest group, script or command-argument nesting the local parser
/// follows. Deeper input is shown as the raw text it came from, so a hostile
/// document cannot overflow the stack of the thread that renders it.
const MAX_NESTING: usize = 64;

/// Largest nesting bound handed to `pulldown-latex`, `roxmltree` and the
/// MathML walk, which all recurse per level. Larger fragments use the local
/// parser instead.
const MAX_MATHML_NESTING: usize = 64;

/// An upper bound on how deep a fragment can nest: every level starts with a
/// brace, a command or a script marker. Counting them is cheaper and safer
/// than measuring the depth each parser would reach.
fn nesting_bound(source: &str) -> usize {
    source
        .bytes()
        .filter(|byte| matches!(byte, b'{' | b'\\' | b'^' | b'_'))
        .count()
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

pub fn environment_line(source: &str) -> String {
    let trimmed = source.trim();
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
    format!("  {}", render(&body))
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
mod tests {
    use super::*;

    #[test]
    fn common_equations_render_as_text() {
        assert_eq!(fragment("$E=mc^2$"), "E=mc²");
        assert_eq!(fragment("\\(x_i+\\alpha\\)"), "xᵢ+α");
        assert_eq!(
            fragment("\\[\\frac{a+b}{c}=\\sqrt{x^2+y^2}\\]"),
            "(a+b)⁄c=√(x²+y²)"
        );
        assert_eq!(fragment("$\\mathbb{R}\\to\\infty$"), "ℝ→∞");
        assert_eq!(
            fragment("\\(\\PP^2+\\P_C(V)+H^{\\star 3}\\)"),
            "ℙ²+ℙ₍C₎(V)+H⁽⋆ 3⁾"
        );
    }

    #[test]
    fn unknown_and_unrepresentable_math_remains_readable() {
        assert_eq!(fragment("$x^{abc}+\\unknown{x}$"), "x⁽abc⁾+\\unknown{x}");
        assert_eq!(fragment("$x_{ij}$"), "x₍ij₎");
        assert!(fragment(r"\[\sum_{d\in F}a_d\]").contains("∑₍d∈F₎"));
    }

    #[test]
    fn parser_covers_structured_equations() {
        assert_eq!(
            fragment(r"\(A\setminus B + \binom{n}{k}\)"),
            "A∖B+(n choose k)"
        );
        assert_eq!(
            fragment(r"\(\begin{pmatrix}a & b \\ c & d\end{pmatrix}\)"),
            "(a  b; c  d)"
        );
        assert_eq!(fragment(r"\(\overbrace{x+y}^{\text{sum}}\)"), "x+y⏞sum");
    }

    #[test]
    fn deep_nesting_falls_back_to_raw_text_without_overflowing() {
        // Run on a thread with the default 2 MiB stack, like the background
        // stage renderers; debug frames make this the conservative case.
        std::thread::spawn(|| {
            let deep = 100_000;
            for source in [
                format!("${}x$", "{".repeat(deep)),
                format!("${}x{}$", "{".repeat(deep), "}".repeat(deep)),
                format!("${} x$", "\\sqrt".repeat(deep)),
                format!("${} x$", "\\frac".repeat(deep)),
                format!("${}y{}$", "x^{".repeat(deep), "}".repeat(deep)),
                format!("${}x{}$", "\\left(".repeat(deep), "\\right)".repeat(deep)),
            ] {
                assert!(fragment(&source).contains('x'));
            }
            assert!(environment_line(&"{".repeat(deep)).contains('{'));
            // Right at the MathML limit the full renderer still runs.
            let edge = MAX_MATHML_NESTING;
            let at_limit = format!("${}x{}$", "{".repeat(edge), "}".repeat(edge));
            assert_eq!(fragment(&at_limit), "x");
            let sqrt = format!("${} x$", "\\sqrt".repeat(MAX_MATHML_NESTING));
            assert!(fragment(&sqrt).starts_with('√'));
            // Ordinary math is unchanged.
            assert_eq!(fragment("$x^{2^{3}}$"), "x⁽2³⁾");
        })
        .join()
        .unwrap();
    }

    #[test]
    fn equation_labels_are_hidden_from_pretty_math() {
        assert_eq!(fragment(r"\[x=1.\label{eq:sample}\]"), "x=1.");
    }
}
