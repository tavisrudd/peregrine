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
    let (body, labels) = extract_labels(body.trim());
    let mut result = render_mathml_text(&body).unwrap_or_else(|| render(&body));
    for label in labels {
        if !result.is_empty() {
            result.push(' ');
        }
        result.push_str("<<");
        result.push_str(label);
        result.push_str(">>");
    }
    result
}

fn extract_labels(source: &str) -> (Cow<'_, str>, Vec<&str>) {
    let mut cursor = 0;
    let mut result = String::new();
    let mut labels = Vec::new();
    while let Some(relative) = source[cursor..].find("\\label{") {
        let start = cursor + relative;
        let label_start = start + "\\label{".len();
        let Some(relative_end) = source[label_start..].find('}') else {
            break;
        };
        result.push_str(&source[cursor..start]);
        let label_end = label_start + relative_end;
        labels.push(&source[label_start..label_end]);
        cursor = label_end + 1;
    }
    if labels.is_empty() {
        (Cow::Borrowed(source), labels)
    } else {
        result.push_str(&source[cursor..]);
        (Cow::Owned(result), labels)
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
    }
    .sequence(false)
}

struct Parser {
    chars: Vec<char>,
    pos: usize,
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
                '{' => {
                    self.pos += 1;
                    out.push_str(&self.sequence(true));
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
    translated.unwrap_or_else(|| format!("{}({value})", if upper { '^' } else { '_' }))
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
            "ℙ²+ℙ_(C)(V)+H^(⋆ 3)"
        );
    }

    #[test]
    fn unknown_and_unrepresentable_math_remains_readable() {
        assert_eq!(fragment("$x^{abc}+\\unknown{x}$"), "x^(abc)+\\unknown{x}");
        assert_eq!(fragment("$x_{ij}$"), "x_(ij)");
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
    fn equation_labels_become_visible_anchors() {
        assert_eq!(fragment(r"\[x=1.\label{eq:sample}\]"), "x=1. <<eq:sample>>");
    }
}
