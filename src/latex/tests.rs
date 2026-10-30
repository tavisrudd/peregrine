use super::*;

#[test]
fn org_script_append_preserves_prefix_and_rejects_partial_conversion() {
    let mut output = String::with_capacity(128);
    output.push_str("prefix:");
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        assert!(org_script_into("12-i", true, &mut output));
        assert!(!org_script_into("12Q", true, &mut output));
        assert!(org_script_into("12+x", false, &mut output));
    });
    assert_eq!(output, "prefix:¹²⁻ⁱ₁₂₊ₓ");
    assert_eq!(allocations, 0);
    assert_eq!(org_script("12-i", true).as_deref(), Some("¹²⁻ⁱ"));
    assert_eq!(org_script("12Q", true), None);
}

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
fn deep_nesting_uses_the_local_parser_without_overflowing() {
    // Run on a thread with the default 2 MiB stack, like the background
    // stage renderers; debug frames make this the conservative case.
    std::thread::spawn(|| {
        let deep = 100_000;
        for source in [
            format!("${}x$", "{".repeat(deep)),
            format!("${}x{}$", "{".repeat(deep), "}".repeat(deep)),
            format!("${} x$", "\\sqrt".repeat(deep)),
            format!("${} x$", "\\frac".repeat(deep)),
            format!("${} x$", "\\frac a".repeat(deep)),
            format!("${} x$", "\\mathop".repeat(deep)),
            format!("${}y{}$", "x^{".repeat(deep), "}".repeat(deep)),
            format!("${}x{}$", "\\left(".repeat(deep), "\\right)".repeat(deep)),
            format!(
                "${}x{}$",
                "\\begin{matrix}".repeat(deep),
                "\\end{matrix}".repeat(deep)
            ),
        ] {
            assert!(nesting_depth(&source) > MAX_MATHML_NESTING);
            assert!(fragment(&source).contains('x'));
        }
        assert!(environment_line(&"{".repeat(deep), false).contains('{'));
        // Right at the MathML limit the full renderer still runs.
        let edge = MAX_MATHML_NESTING;
        let at_limit = format!("${}x{}$", "{".repeat(edge - 1), "}".repeat(edge - 1));
        assert!(nesting_depth(&at_limit) <= MAX_MATHML_NESTING);
        assert_eq!(fragment(&at_limit), "x");
        let sqrt = format!("${} x$", "\\sqrt".repeat(MAX_MATHML_NESTING));
        assert_eq!(nesting_depth(&sqrt), MAX_MATHML_NESTING);
        assert!(fragment(&sqrt).starts_with('√'));
        assert_eq!(fragment("$x^{2^{3}}$"), "x⁽2³⁾");
    })
    .join()
    .unwrap();
}

#[test]
fn deep_optional_arguments_exceed_the_full_parser_limit() {
    assert!(nesting_depth(&deep_optional_root()) > MAX_MATHML_NESTING);
    for index in [
        format!("{} a", r"\sqrt".repeat(MAX_MATHML_NESTING + 1)),
        format!("{}a{}", r"\sqrt[".repeat(100), "]{x}".repeat(100)),
    ] {
        assert!(nesting_depth(&format!(r"\sqrt[{index}]{{x}}")) > MAX_MATHML_NESTING);
    }
}

fn deep_optional_root() -> String {
    let depth = 20_000;
    format!(r"\sqrt[{}a{}]{{x}}", "{".repeat(depth), "}".repeat(depth))
}

#[test]
fn deep_optional_arguments_fall_back_in_a_child_process() {
    const CHILD: &str = "PERE_TEST_DEEP_OPTIONAL_MATH_CHILD";
    if std::env::var_os(CHILD).is_some() {
        let body = deep_optional_root();
        let expected = render(&body);
        assert!(expected.contains('x'));
        assert_eq!(fragment(&format!(r"\({body}\)")), expected);
        return;
    }
    // A regressed admission guard can overflow the parser/MathML walk's
    // stack. Keep that abort out of the parent test process.
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "latex::tests::deep_optional_arguments_fall_back_in_a_child_process",
            "--nocapture",
        ])
        .env(CHILD, "1")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "child failed: {}\n{}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}

#[test]
fn optional_arguments_preserve_required_argument_depth() {
    let body = format!("{} x", r"\sqrt[3]".repeat(MAX_MATHML_NESTING + 1));
    assert!(nesting_depth(&body) > MAX_MATHML_NESTING);
    assert_eq!(nesting_depth(r"\sqrt[3]{x}"), 2);
    // Escaped brackets do not end an optional argument, and whitespace
    // before it follows the full parser's trim_start rule.
    assert!(
        nesting_depth(&format!(
            "\\sqrt\n[\\]{}a{}]{{x}}",
            "{".repeat(MAX_MATHML_NESTING + 1),
            "}".repeat(MAX_MATHML_NESTING + 1),
        )) > MAX_MATHML_NESTING
    );
    assert!(nesting_depth(r"\sqrt[{]}]{x}") > MAX_MATHML_NESTING);
}

#[test]
fn long_shallow_equations_keep_the_full_renderer() {
    let maxwell = r"\oint_{\partial\Sigma}\boldsymbol{E}\cdot d\boldsymbol{\ell} = -\frac{d}{dt}\iint_{\Sigma}\boldsymbol{B}\cdot d\boldsymbol{S},\quad \oint_{\partial\Sigma}\boldsymbol{B}\cdot d\boldsymbol{\ell} = \mu_0\iint_{\Sigma}\boldsymbol{J}\cdot d\boldsymbol{S} + \mu_0\varepsilon_0\frac{d}{dt}\iint_{\Sigma}\boldsymbol{E}\cdot d\boldsymbol{S},\quad \nabla\cdot\boldsymbol{E} = \frac{\rho}{\varepsilon_0},\quad \nabla\cdot\boldsymbol{B} = 0";
    let row = r"a_{1}^{2} & b_{2}^{2} & c_{3}^{2} & d_{4}^{2} & e_{5}^{2}";
    let matrix = format!(
        r"\begin{{pmatrix}}{}\end{{pmatrix}}",
        [row; 5].join(r" \\ ")
    );
    let roots = [r"\sqrt[3]{x}"; 100].join("+");
    for body in [maxwell, matrix.as_str(), roots.as_str()] {
        let tokens = body
            .bytes()
            .filter(|byte| matches!(byte, b'{' | b'\\' | b'^' | b'_'))
            .count();
        assert!(tokens > MAX_MATHML_NESTING, "{tokens} tokens: {body}");
        assert!(nesting_depth(body) <= 8, "{}", nesting_depth(body));
        let full = render_mathml_text(body).expect("pulldown renders it");
        assert_eq!(fragment(&format!(r"\[{body}\]")), full);
    }
    assert!(fragment(&format!(r"\[{maxwell}\]")).contains('∬'));
}

#[test]
fn equation_labels_are_hidden_from_pretty_math() {
    assert_eq!(fragment(r"\[x=1.\label{eq:sample}\]"), "x=1.");
}
