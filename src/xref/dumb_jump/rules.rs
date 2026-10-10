//! The per-mode data of `xref-dumb-jump`: definition rules, use contexts
//! and line syntax for each language, after the tables of the Emacs package
//! dumb-jump (`dumb-jump-find-rules`, `dumb-jump-language-contexts`).
//!
//! In a rule, `JJJ` stands for the escaped name; the backend checks that a
//! whole symbol matched. Every rule's `tests` lines must match it with the
//! name `test` (`Test` for a rule of capitalized names), and its `not` lines
//! must not; a unit test checks both, in process and through `rg`.
//!
//! Character classes in rules are ASCII: Unicode classes such as `\p{L}` or
//! `\w` made one Rust rule's `rg` search several times slower.

use std::sync::OnceLock;

use regex::Regex;

/// What a definition defines, as dumb-jump's rule types. A use's context
/// narrows the search to some kinds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DefinitionKind {
    Function,
    Macro,
    Type,
    /// An enum variant.
    Variant,
    /// A struct, class or object field.
    Field,
    Variable,
    Module,
}

/// One kind of line that defines a name.
// Only the tests read the examples, as dumb-jump's `:tests` and `:not`.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) struct DefinitionRule {
    pub(crate) kind: DefinitionKind,
    /// The line's regular expression, with `JJJ` for the name.
    pub(crate) regex: &'static str,
    /// A line the rule matches is no definition when this also matches,
    /// with `JJJ` for the name: a value such as `None` where the rule
    /// expects a type.
    pub(crate) unless: Option<&'static str>,
    /// The rule applies only to names that start with an upper-case
    /// letter, as Rust's enum variants do by convention.
    pub(crate) capitalized: bool,
    /// Lines the rule matches with the name `test`.
    pub(crate) tests: &'static [&'static str],
    /// Lines it must not match.
    pub(crate) not: &'static [&'static str],
}

/// The text around a use that says what kind of definition it needs, as
/// dumb-jump's language contexts.
pub(crate) struct UseContext {
    /// Matches the line's text left of the name; empty matches anything.
    left: &'static str,
    /// Matches the text right of the name; empty matches anything.
    right: &'static str,
    kinds: &'static [DefinitionKind],
}

/// What makes text on one line a comment or a string.
pub(crate) struct LineSyntax {
    pub(crate) line_comments: &'static [&'static str],
    pub(crate) block_comments: &'static [(&'static str, &'static str)],
    /// Characters that open and close a string; a backslash escapes.
    pub(crate) quotes: &'static [char],
    /// How a character literal starts, so a quote inside one opens no
    /// string: `'"'` in Rust and Go, `?"` in Emacs Lisp.
    pub(crate) char_literal: Option<CharLiteral>,
}

/// The form of a character literal.
#[derive(Clone, Copy)]
pub(crate) enum CharLiteral {
    /// Between two of this quote: `'x'`, `'\''`.
    Quoted(char),
    /// After this prefix: `?x`, `?\"`.
    Prefixed(char),
}

/// A language's rules, contexts and line syntax.
pub(crate) struct DefinitionRules {
    pub(crate) rules: &'static [DefinitionRule],
    contexts: &'static [UseContext],
    pub(crate) syntax: LineSyntax,
    compiled: OnceLock<Vec<(Regex, Regex)>>,
}

impl DefinitionRules {
    const fn new(
        rules: &'static [DefinitionRule],
        contexts: &'static [UseContext],
        syntax: LineSyntax,
    ) -> Self {
        Self {
            rules,
            contexts,
            syntax,
            compiled: OnceLock::new(),
        }
    }

    /// `rules` alone, with C-like syntax and no contexts.
    #[cfg(test)]
    pub(crate) const fn for_test(rules: &'static [DefinitionRule]) -> Self {
        Self::new(rules, &[], C_LIKE)
    }

    /// The kinds of definition a use needs, from the text `left` and
    /// `right` of its name: the first context that matches decides.
    pub(crate) fn context_kinds(
        &self,
        left: &str,
        right: &str,
    ) -> Option<&'static [DefinitionKind]> {
        let compiled = self.compiled.get_or_init(|| {
            self.contexts
                .iter()
                .map(|context| {
                    let compile = |pattern: &str| Regex::new(pattern).expect("context regex");
                    (compile(context.left), compile(context.right))
                })
                .collect()
        });
        self.contexts
            .iter()
            .zip(compiled)
            .find(|(_, (l, r))| l.is_match(left) && r.is_match(right))
            .map(|(context, _)| context.kinds)
    }
}

use DefinitionKind::*;

const fn rule(
    kind: DefinitionKind,
    regex: &'static str,
    tests: &'static [&'static str],
    not: &'static [&'static str],
) -> DefinitionRule {
    DefinitionRule {
        kind,
        regex,
        unless: None,
        capitalized: false,
        tests,
        not,
    }
}

const fn context(
    left: &'static str,
    right: &'static str,
    kinds: &'static [DefinitionKind],
) -> UseContext {
    UseContext { left, right, kinds }
}

/// C-family comments and double-quoted strings.
const C_LIKE: LineSyntax = LineSyntax {
    line_comments: &["//"],
    block_comments: &[("/*", "*/")],
    quotes: &['"'],
    char_literal: Some(CharLiteral::Quoted('\'')),
};

pub(crate) static RUST: DefinitionRules = DefinitionRules::new(
    &[
        rule(
            Function,
            r#"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:default\s+)?(?:const\s+)?(?:async\s+)?(?:unsafe\s+)?(?:extern\s+(?:"[^"]*"\s+)?)?fn\s+JJJ"#,
            &[
                "fn test() {}",
                "pub(crate) const fn test() -> u8 {",
                "    pub async unsafe fn test<T>(x: T) {",
                r#"extern "C" fn test() {}"#,
                "    fn test(&self);",
            ],
            &[
                "fn tester() {}",
                "    test();",
                "// fn test() {}",
                "let f = test;",
            ],
        ),
        rule(
            Macro,
            r"^\s*(?:#\[macro_export\]\s*)?macro_rules!\s*JJJ",
            &["macro_rules! test {", "#[macro_export] macro_rules! test {"],
            &["test!(x);", "macro_rules! tester {"],
        ),
        rule(
            Type,
            r"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:unsafe\s+)?(?:struct|enum|union|trait|type)\s+JJJ",
            &[
                "pub struct test {",
                "enum test {",
                "pub(crate) trait test: Sync {",
                "    type test = u8;",
                "unsafe trait test {}",
            ],
            &["struct tester;", "impl test for X {", "let test: u8;"],
        ),
        DefinitionRule {
            capitalized: true,
            ..rule(
                Variant,
                // A struct variant continued on the next line is not
                // matched: `Name {` also starts every struct literal.
                r"^\s*JJJ\s*(?:(?:\(.*\)|\{.*\}|=\s*-?\d+)?\s*,|\()\s*$",
                &[
                    "    Test,",
                    "    Test(u8, String),",
                    "    Test { a: u8 },",
                    "    Test = 3,",
                    "    Test(",
                ],
                &["    Test(x)", "    Tester,", "    Test => 1,", "Test();"],
            )
        },
        rule(
            Variable,
            r"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:const|static(?:\s+mut)?)\s+JJJ",
            &["pub const test: u8 = 1;", "static mut test: X = X;"],
            &[
                "const fn test() {}",
                "let test = 1;",
                "const tester: u8 = 1;",
            ],
        ),
        rule(
            Module,
            r"^\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+JJJ",
            &["pub mod test;", "mod test {"],
            &["use test;", "mod tester;"],
        ),
        DefinitionRule {
            unless: Some(r"JJJ\s*:\s*None\s*,"),
            ..rule(
                // A field declaration's type, not a literal field's value:
                // only module path segments before a type's name.
                Field,
                r"^\s*(?:pub(?:\([^)]*\))?\s+)?JJJ\s*:\s*(?:[a-z_][a-z0-9_]*::)*(?:[A-Z][A-Za-z0-9_]*(?:<[^;=]*)?|(?:[ui](?:8|16|32|64|128|size)|f32|f64|bool|char|str|dyn|impl|fn)\b[^;=(]*|[&\[*(][^;=]*),\s*(?://.*)?$",
                &[
                    "    test: usize,",
                    "    pub(crate) test: Option<PathBuf>,",
                    "    test: &'static [&'static str],",
                    "    test: std::path::PathBuf,",
                    "    test: Box<dyn Fn(u8)>,",
                    "    test: u8, // a note",
                ],
                &[
                    "    test: 0,",
                    "    test: value,",
                    "    test: Vec::new(),",
                    "    test: Search::Definitions,",
                    "    test: None,",
                    "    test: Foo { a: 1 },",
                    "    test::call(),",
                    "let test: u8 = 1;",
                ],
            )
        },
    ],
    &[
        context("", r"^!", &[Macro]),
        context(r"\.\s*$", r"^\s*(?:::<[^>]*>\s*)?\(", &[Function]),
        context(r"\.\s*$", "", &[Field]),
        context("", r"^\s*::", &[Type, Module]),
        context("", r"^\s*[({]", &[Function, Type, Variant]),
        context(
            r"(?:->|\bdyn|\bimpl|<|\bas|\bwhere|(?:^|[^:]):)\s*$",
            "",
            &[Type],
        ),
    ],
    C_LIKE,
);

pub(crate) static PYTHON: DefinitionRules = DefinitionRules::new(
    &[
        rule(
            Function,
            r"^\s*(?:async\s+)?def\s+JJJ",
            &["def test(x):", "    async def test(self):"],
            &["def tester():", "test()", "# def test():"],
        ),
        rule(
            Type,
            r"^\s*class\s+JJJ",
            &["class test:", "class test(Base):"],
            &["class tester:", "x = test()"],
        ),
        rule(
            Variable,
            r"^\s*JJJ\s*(?::[^=]+)?=(?:[^=]|$)",
            &["test = 1", "test: int = 1", "    test = other"],
            &["test == 1", "tester = 1", "x.test = 1", "f(test=1)"],
        ),
        rule(
            Field,
            r"^\s*self\.JJJ\s*(?::[^=]+)?=(?:[^=]|$)",
            &["        self.test = 1", "        self.test: int = 0"],
            &["        self.test == 1", "        self.tester = 1"],
        ),
        rule(
            Field,
            r"^\s+JJJ\s*:\s*[A-Za-z0-9_\[\]., |]+$",
            &["    test: int", "    test: list[str]"],
            &["    test: int = 1", "    tester: int"],
        ),
    ],
    &[
        context(r"\.\s*$", r"^\s*\(", &[Function]),
        context(r"\.\s*$", "", &[Field, Function]),
        context("", r"^\s*\(", &[Function, Type]),
        context(r"(?:->|\bexcept)\s*$", "", &[Type]),
    ],
    LineSyntax {
        line_comments: &["#"],
        block_comments: &[],
        quotes: &['"', '\''],
        char_literal: None,
    },
);

pub(crate) static GO: DefinitionRules = DefinitionRules::new(
    &[
        rule(
            Function,
            r"^\s*func\s+(?:\([^)]*\)\s*)?JJJ\s*[(\[]",
            &[
                "func test() {",
                "func (r *Repo) test(x int) error {",
                "func test[T any](x T) {",
            ],
            &["func tester() {", "test()", "return test(x)"],
        ),
        rule(
            Type,
            r"^\s*type\s+JJJ",
            &["type test struct {", "type test = int"],
            &["type tester struct {"],
        ),
        rule(
            Type,
            r"^\s+JJJ\s+(?:struct|interface)\b",
            &["\ttest struct {", "\ttest interface {"],
            &["\ttester struct {"],
        ),
        rule(
            Variable,
            r"^\s*(?:var|const)\s+JJJ",
            &["var test = 1", "const test int = 1"],
            &["var tester = 1"],
        ),
        rule(
            Variable,
            r"^\s*(?:[A-Za-z_][A-Za-z0-9_]*\s*,\s*)*JJJ(?:\s*,\s*[A-Za-z_][A-Za-z0-9_]*)*\s*:=",
            &["\ttest := 1", "\ta, test := f()", "\ttest, err := f()"],
            &["\ttester := 1", "\ttest = 1"],
        ),
        rule(
            Variable,
            r"^\s+JJJ(?:\s+[A-Za-z0-9_.\[\]*]+)?\s*=(?:[^=]|$)",
            &["\ttest = iota", "\ttest int = 3"],
            &["\ttest == 1", "\tx.test = 1"],
        ),
        rule(
            Field,
            r"^\s+JJJ\s+[*\[\]]*[A-Za-z_][A-Za-z0-9_.\[\]*]*(?:\s+`[^`]*`)?\s*(?://.*)?$",
            &["\ttest string", "\ttest *Repo `json:\"t\"`", "\ttest []int"],
            &["\ttest(x)", "\ttester string", "\treturn test"],
        ),
        rule(
            Module,
            r"^\s*package\s+JJJ",
            &["package test"],
            &["package tester"],
        ),
    ],
    &[
        context(r"\.\s*$", r"^\s*\(", &[Function]),
        context(r"\.\s*$", "", &[Field, Type, Variable]),
        context("", r"^\s*\(", &[Function, Type]),
    ],
    LineSyntax {
        line_comments: &["//"],
        block_comments: &[("/*", "*/")],
        quotes: &['"', '`'],
        char_literal: Some(CharLiteral::Quoted('\'')),
    },
);

/// JavaScript and TypeScript.
pub(crate) static SCRIPT: DefinitionRules = DefinitionRules::new(
    &[
        rule(
            Function,
            r"^\s*(?:(?:export|default|declare|async)\s+)*function\s*\*?\s*JJJ",
            &[
                "function test(x) {",
                "export default async function test() {",
                "function* test() {",
            ],
            &["function tester() {", "test(x);", "// function test() {"],
        ),
        rule(
            Function,
            r"^\s*(?:(?:export|declare)\s+)*(?:const|let|var)\s+JJJ\s*(?::[^=]+)?=\s*(?:async\s+)?(?:function\b|\([^)]*\)\s*(?::[^=]+)?=>|[A-Za-z_$][A-Za-z0-9_$]*\s*=>)",
            &[
                "const test = (x) => x;",
                "export const test = async function () {",
                "let test = x => x;",
            ],
            &["const test = 1;", "const tester = () => 1;"],
        ),
        rule(
            Function,
            r"^\s*(?:(?:static|async|get|set|public|private|protected|readonly|override|abstract)\s+)*\*?JJJ\s*(?:<[^>]*>)?\([^)]*\)\s*(?:\{|:\s*[^{;]+(?:\{|;))\s*$",
            &[
                "  test(x) {",
                "  static async test(a, b) {",
                "  test(x: number): void {",
                "  test(x: number): void;",
            ],
            &["  test(x);", "  tester() {", "  this.test(x) {"],
        ),
        rule(
            Function,
            r"^\s*JJJ\s*:\s*(?:async\s+)?(?:function\b|\([^)]*\)\s*=>)",
            &["  test: function (x) {", "  test: async (x) => x,"],
            &["  test: 1,", "  tester: function () {"],
        ),
        rule(
            Type,
            r"^\s*(?:(?:export|default|declare|abstract)\s+)*(?:class|interface|type|enum)\s+JJJ",
            &[
                "class test {",
                "export interface test {",
                "type test = string;",
                "export enum test {",
            ],
            &["class tester {", "new test();"],
        ),
        rule(
            Module,
            r"^\s*(?:(?:export|declare)\s+)*(?:namespace|module)\s+JJJ",
            &["namespace test {", "declare module test {"],
            &["namespace tester {"],
        ),
        rule(
            Variable,
            r"^\s*(?:(?:export|declare)\s+)*(?:const|let|var)\s+JJJ",
            &["const test = 1;", "export let test;", "var test, other;"],
            &["const tester = 1;", "test = 1;"],
        ),
        rule(
            Field,
            r"^\s*(?:(?:static|readonly|public|private|protected|declare|override)\s+)*#?JJJ\s*[?!]?\s*(?::|=[^=>])",
            &[
                "  test = 1;",
                "  private test: string;",
                "  test?: number;",
                "  #test = 0;",
            ],
            &["  test == 1", "  test => 1", "  test(x)", "  tester: 1"],
        ),
    ],
    &[
        context(r"\.\s*$", r"^\s*(?:<[^>]*>)?\(", &[Function]),
        context(r"\.\s*$", "", &[Field, Function]),
        context(r"\bnew\s+$", "", &[Type]),
        context(
            r"(?:\bextends|\bimplements|\binstanceof|<|\bas|:)\s*$",
            "",
            &[Type],
        ),
        context("", r"^\s*\(", &[Function]),
    ],
    LineSyntax {
        line_comments: &["//"],
        block_comments: &[("/*", "*/")],
        quotes: &['"', '\'', '`'],
        char_literal: None,
    },
);

pub(crate) static EMACS_LISP: DefinitionRules = DefinitionRules::new(
    &[
        rule(
            Function,
            r"^\s*\((?:cl-)?(?:defun\*?|defsubst|defgeneric|defmethod|define-inline)\s+JJJ",
            &[
                "(defun test (x)",
                "(cl-defmethod test ((x string))",
                "  (defsubst test ()",
            ],
            &[
                "(defun tester (x)",
                "(defun test-x ()",
                "(test 1)",
                ";; (defun test ()",
            ],
        ),
        rule(
            Function,
            r"^\s*\(define-(?:derived|minor|globalized-minor|generic)-mode\s+JJJ",
            &[
                "(define-minor-mode test",
                "(define-derived-mode test prog-mode \"T\"",
            ],
            &["(define-minor-mode test-mode"],
        ),
        rule(
            Function,
            r"^\s*\((?:defalias|fset)\s+'JJJ",
            &["(defalias 'test #'other)"],
            &["(defalias 'tester #'other)"],
        ),
        rule(
            Macro,
            r"^\s*\((?:cl-)?defmacro\s+JJJ",
            &["(defmacro test (&rest body)", "(cl-defmacro test ()"],
            &["(defmacro tester ()"],
        ),
        rule(
            Variable,
            r"^\s*\((?:defvar|defvar-local|defconst|defcustom|defface|defgroup)\s+JJJ",
            &[
                "(defvar test nil",
                "(defcustom test 3",
                "(defvar test)",
                "(defface test",
            ],
            &["(defvar test-x nil", "(setq test 1)"],
        ),
        rule(
            Type,
            r"^\s*\((?:cl-defstruct|defclass)\s+\(?JJJ",
            &[
                "(cl-defstruct test a b)",
                "(cl-defstruct (test (:constructor nil))",
            ],
            &["(cl-defstruct tester a)"],
        ),
        rule(
            Module,
            r"^\s*\((?:provide\s+'|use-package\s+)JJJ",
            &["(provide 'test)", "(use-package test"],
            &["(require 'test)", "(provide 'test-x)"],
        ),
    ],
    &[
        context(r"#'$", "", &[Function, Macro]),
        context(r"\(\s*$", "", &[Function, Macro]),
        context(r"'$", "", &[]),
        context(r"(?:^|\s)$", "", &[Variable]),
    ],
    LineSyntax {
        line_comments: &[";"],
        block_comments: &[],
        quotes: &['"'],
        char_literal: Some(CharLiteral::Prefixed('?')),
    },
);
