use super::*;
use pere_lang::modes::{
    BASH_MODE, C_MODE, EMACS_LISP_MODE, GO_MODE, JS_MODE, LEAN_MODE, NUSHELL_MODE, PYTHON_MODE,
    RUST_MODE, TSX_MODE, TYPESCRIPT_MODE,
};

/// The 1-based line `name`'s reference resolves to, with point at the
/// start of the `nth` occurrence of `at` in `source` plus `offset`.
fn resolved(
    mode: &'static MajorMode,
    source: &str,
    at: &str,
    nth: usize,
    name: &str,
) -> Option<usize> {
    let point = source
        .match_indices(at)
        .nth(nth)
        .unwrap_or_else(|| panic!("no occurrence {nth} of {at:?}"))
        .0
        + at.find(name).unwrap_or(0);
    let (grammar, language) = mode.locals().unwrap();
    let pieces = mode.parses_in_pieces();
    let line = |text: &str| {
        resolve(
            grammar,
            &language,
            pieces,
            text.as_bytes(),
            point,
            name,
            &WorkerPermit::for_test(),
        )
        .unwrap()
        .map(|byte| 1 + text[..byte].matches('\n').count())
    };
    let whole = line(source);
    if pieces {
        // The same lookup with the buffer padded past the partial
        // parse's threshold must give the same answer.
        let filler = match mode.label {
            "Rust" => "\nfn filler() {}\n",
            "Python" => "\ndef filler():\n    pass\n",
            "Go" => "\nfunc filler() {}\n",
            _ => "\nfunction filler() {}\n",
        };
        let mut padded = source.to_owned();
        while padded.len() < PARTIAL_PARSE_MIN {
            padded.push_str(filler);
        }
        assert_eq!(
            line(&padded),
            whole,
            "partial parse differs for {name:?} at {at:?}"
        );
    }
    whole
}

/// Times resolutions in a large Rust file, splitting out the parse.
/// `PERE_LOCALS_FILE` names the file (default `src/tui.rs`),
/// `PERE_LOCALS_AT` a unique text whose first word is the name looked up
/// (default: `runtime` near the file's end), `PERE_LOCALS_ROUNDS` the
/// rounds. The live file is for exploratory runs; comparisons use
/// the frozen-repository recipe in `docs/context/measurement.org`.
/// Run with `scripts/guarded-cargo test --profile profiling locals_cost
/// -- --ignored --nocapture`.
#[test]
#[ignore]
fn locals_cost() {
    let var = |name: &str| std::env::var(name).ok();
    let path = var("PERE_LOCALS_FILE").unwrap_or_else(|| "src/tui.rs".into());
    let rounds: usize = var("PERE_LOCALS_ROUNDS").map_or(3, |rounds| rounds.parse().unwrap());
    let source = std::fs::read(&path).unwrap();
    let text = String::from_utf8_lossy(&source);
    let (point, name) = match var("PERE_LOCALS_AT") {
        Some(at) => {
            let point = text.find(&at).expect("PERE_LOCALS_AT not found");
            let name: String = at
                .chars()
                .take_while(|ch| RUST_MODE.symbol_char(*ch))
                .collect();
            (point, name)
        }
        None => (source.len().saturating_sub(10), "runtime".to_owned()),
    };
    let (grammar, language) = RUST_MODE.locals().unwrap();
    for _ in 0..rounds {
        // Resolve first: freeing the timing parse's tree just before
        // would charge glibc's heap consolidation to the next allocation.
        let started = std::time::Instant::now();
        let found = resolve(
            grammar,
            &language,
            RUST_MODE.parses_in_pieces(),
            &source,
            point,
            &name,
            &WorkerPermit::for_test(),
        );
        let resolved = started.elapsed();
        let started = std::time::Instant::now();
        let mut parser = Parser::new();
        parser.set_language(&language).unwrap();
        let tree = parser.parse(&source, None).unwrap();
        let parse = started.elapsed();
        drop(tree);
        println!(
            "{path}: {} bytes, parse {parse:?}, resolve {resolved:?}, {name} -> {found:?}",
            source.len(),
        );
    }
}

#[test]
fn a_large_buffer_parses_only_the_items_that_can_bind_the_name() {
    let mut source = String::from("fn first() {}\n\nconst LIMIT: u32 = 3;\n");
    while source.len() < PARTIAL_PARSE_MIN {
        source.push_str("\nfn filler() {}\n");
    }
    source.push_str("\nfn user(count: u32) -> u32 {\n    count + LIMIT\n}\n");
    let bytes = source.as_bytes();
    let point = source.find("count + LIMIT").unwrap();
    let items = relevant_items(bytes, point, "LIMIT").unwrap();
    let texts: Vec<_> = items
        .iter()
        .map(|item| source[item.clone()].trim())
        .collect();
    assert_eq!(
        texts,
        [
            "const LIMIT: u32 = 3;",
            "fn user(count: u32) -> u32 {\n    count + LIMIT\n}"
        ]
    );
    let language = RUST_MODE.locals().unwrap().1;
    let mut parser = Parser::new();
    parser.set_language(&language).unwrap();
    let permit = WorkerPermit::for_test();
    let tree = parse(&mut parser, bytes, &items, &permit).unwrap().unwrap();
    assert!(!tree.root_node().has_error());
    // A name that occurs everywhere covers too much to parse in part.
    assert!(relevant_items(bytes, point, "fn").is_none());
}

#[test]
fn every_locals_query_compiles_against_its_grammar() {
    for mode in [
        &RUST_MODE,
        &PYTHON_MODE,
        &JS_MODE,
        &TYPESCRIPT_MODE,
        &TSX_MODE,
        &GO_MODE,
        &EMACS_LISP_MODE,
        &C_MODE,
        &BASH_MODE,
        &NUSHELL_MODE,
        &LEAN_MODE,
    ] {
        let (grammar, language) = mode.locals().unwrap();
        if let Err(error) = Query::new(&language, grammar.query()) {
            panic!("{}: {error}", mode.label);
        }
    }
}

#[test]
fn rust_bindings_resolve_by_scope_and_shadowing() {
    let source = "\
fn helper(count: usize) -> usize {
    let total = count;
    let (left, mut right) = (1, 2);
    if let Some(found) = option {
        use_it(found, left, right);
    }
    let total = total + 1;
    let add = |step: usize, other| step + total + other;
    for item in items {
        match item {
            Kind::Pair { first, second: renamed } => first + renamed,
            Some(inner) => inner,
        }
    }
    {
        let count = 3;
        count
    }
    count + helper(total)
}
";
    let rust = &RUST_MODE;
    assert_eq!(resolved(rust, source, "total = count", 0, "count"), Some(1));
    assert_eq!(resolved(rust, source, "use_it(found", 0, "found"), Some(4));
    assert_eq!(resolved(rust, source, "found, left", 0, "left"), Some(3));
    assert_eq!(resolved(rust, source, "left, right)", 0, "right"), Some(3));
    // The later `let total` shadows the first for code after it.
    assert_eq!(resolved(rust, source, "step + total", 0, "total"), Some(7));
    assert_eq!(resolved(rust, source, "step + total", 0, "step"), Some(8));
    assert_eq!(resolved(rust, source, "+ other;", 0, "other"), Some(8));
    assert_eq!(resolved(rust, source, "match item", 0, "item"), Some(9));
    assert_eq!(
        resolved(rust, source, "first + renamed", 0, "first"),
        Some(11)
    );
    assert_eq!(resolved(rust, source, "+ renamed", 0, "renamed"), Some(11));
    assert_eq!(resolved(rust, source, "=> inner", 0, "inner"), Some(12));
    // The block's own `count` shadows the parameter inside it only.
    assert_eq!(
        resolved(rust, source, "        count\n", 0, "count"),
        Some(16)
    );
    assert_eq!(
        resolved(rust, source, "count + helper", 0, "count"),
        Some(1)
    );
    // A function in the file is visible to its callers.
    assert_eq!(
        resolved(rust, source, "helper(total)", 0, "helper"),
        Some(1)
    );
    // A shadowing `let` reads the outer binding on its right-hand side,
    // and point on a binding resolves to the binding itself.
    assert_eq!(resolved(rust, source, "total + 1", 0, "total"), Some(2));
    assert_eq!(
        resolved(rust, source, "let total = total", 0, "total"),
        Some(7)
    );
}

#[test]
fn rust_fields_paths_types_and_outside_names_pass() {
    let source = "\
fn run(value: Item) {
    let len = value.len;
    Kind::len(value);
    imported(value);
    let Some(x) = make() else { return };
}
";
    let rust = &RUST_MODE;
    // A field shares a local's name but is not a scoped reference.
    assert_eq!(resolved(rust, source, "value.len", 0, "len"), None);
    assert_eq!(resolved(rust, source, "Kind::len", 0, "len"), None);
    assert_eq!(resolved(rust, source, "imported(", 0, "imported"), None);
    // The variant name in a pattern binds nothing.
    assert_eq!(resolved(rust, source, "Some(x)", 0, "Some"), None);
    assert_eq!(resolved(rust, source, "let len", 0, "len"), Some(2));
}

#[test]
fn python_bindings_resolve_by_scope() {
    let source = "\
import os

def outer(path, *rest, flag=os.sep, **options):
    total = 0
    for index, item in enumerate(rest):
        total += item
    squares = [n * n for n in rest]
    with open(path) as handle:
        data = handle.read()
    def inner(total):
        return total + data
    self.value = total
    return inner(total), options, flag, os
";
    let python = &PYTHON_MODE;
    assert_eq!(resolved(python, source, "open(path)", 0, "path"), Some(3));
    assert_eq!(
        resolved(python, source, "enumerate(rest)", 0, "rest"),
        Some(3)
    );
    assert_eq!(resolved(python, source, "+= item", 0, "item"), Some(5));
    assert_eq!(resolved(python, source, "n * n", 0, "n"), Some(7));
    assert_eq!(
        resolved(python, source, "handle.read", 0, "handle"),
        Some(8)
    );
    assert_eq!(
        resolved(python, source, "total + data", 0, "total"),
        Some(10)
    );
    assert_eq!(resolved(python, source, "+ data", 0, "data"), Some(9));
    assert_eq!(
        resolved(python, source, "inner(total), options", 0, "total"),
        Some(4)
    );
    assert_eq!(
        resolved(python, source, "inner(total), options", 0, "inner"),
        Some(10)
    );
    assert_eq!(
        resolved(python, source, "options, flag", 0, "options"),
        Some(3)
    );
    assert_eq!(resolved(python, source, "flag, os", 0, "flag"), Some(3));
    // Attributes and imported names are for other backends.
    assert_eq!(resolved(python, source, "self.value", 0, "value"), None);
    assert_eq!(resolved(python, source, "flag, os", 0, "os"), None);
}

#[test]
fn script_bindings_resolve_by_scope() {
    let source = "\
function make(first, { second, third: renamed }, [fourth], fifth = first) {
  const { sixth } = load();
  for (const item of list) {
    use(item, first, second, renamed, fourth, fifth, sixth);
  }
  const arrow = value => value + helper(first);
  try { risky(); } catch (error) { report(error); }
  return obj.first;
}
function helper(first) { return first; }
";
    for grammar in [&JS_MODE, &TYPESCRIPT_MODE, &TSX_MODE] {
        let at = |name| resolved(grammar, source, "use(item", 0, name);
        assert_eq!(at("item"), Some(3));
        assert_eq!(
            resolved(grammar, source, "first, second", 0, "first"),
            Some(1)
        );
        assert_eq!(
            resolved(grammar, source, "second, renamed", 0, "second"),
            Some(1)
        );
        assert_eq!(
            resolved(grammar, source, "renamed, fourth", 0, "renamed"),
            Some(1)
        );
        assert_eq!(
            resolved(grammar, source, "fourth, fifth", 0, "fourth"),
            Some(1)
        );
        assert_eq!(
            resolved(grammar, source, "fifth, sixth", 0, "fifth"),
            Some(1)
        );
        assert_eq!(resolved(grammar, source, "sixth);", 0, "sixth"), Some(2));
        assert_eq!(
            resolved(grammar, source, "value + helper", 0, "value"),
            Some(6)
        );
        assert_eq!(
            resolved(grammar, source, "helper(first)", 0, "helper"),
            Some(10)
        );
        assert_eq!(
            resolved(grammar, source, "report(error)", 0, "error"),
            Some(7)
        );
        assert_eq!(resolved(grammar, source, "obj.first", 0, "first"), None);
        assert_eq!(
            resolved(grammar, source, "return first", 0, "first"),
            Some(10)
        );
    }
    let typed = "function typed(count: number, label?: string) { return count + label; }\n";
    for grammar in [&TYPESCRIPT_MODE, &TSX_MODE] {
        assert_eq!(
            resolved(grammar, typed, "count + label", 0, "count"),
            Some(1)
        );
        assert_eq!(resolved(grammar, typed, "+ label", 0, "label"), Some(1));
    }
}

#[test]
fn go_bindings_resolve_by_scope() {
    let source = "\
package main

func run(items []string, extra ...int) int {
\tcount, err := parse(items)
\tvar total int
\tfor index, item := range items {
\t\ttotal += len(item) + index
\t}
\tswitch value := thing.(type) {
\tcase int:
\t\treturn value
\t}
\treturn count + total + len(extra) + helper(err)
}

func helper(err error) int { return 0 }
";
    let go = &GO_MODE;
    assert_eq!(resolved(go, source, "parse(items)", 0, "items"), Some(3));
    assert_eq!(resolved(go, source, "len(item)", 0, "item"), Some(6));
    assert_eq!(resolved(go, source, "+ index", 0, "index"), Some(6));
    assert_eq!(resolved(go, source, "total +=", 0, "total"), Some(5));
    assert_eq!(resolved(go, source, "return value", 0, "value"), Some(9));
    assert_eq!(resolved(go, source, "count + total", 0, "count"), Some(4));
    assert_eq!(resolved(go, source, "len(extra)", 0, "extra"), Some(3));
    assert_eq!(resolved(go, source, "helper(err)", 0, "err"), Some(4));
    assert_eq!(resolved(go, source, "helper(err)", 0, "helper"), Some(16));
}

#[test]
fn elisp_bindings_resolve_by_scope() {
    let source = "\
(defvar pere-count 0)

(defun pere-run (file &optional count)
  (let ((buffer (find-file file))
        (count (or count pere-count)))
    (dolist (line (pere-lines buffer))
      (pere-show line count))
    (when-let ((name (buffer-name buffer)))
      (message name))
    (lambda (count) count)
    (pere-run file count)))
";
    let elisp = &EMACS_LISP_MODE;
    assert_eq!(
        resolved(elisp, source, "(find-file file)", 0, "file"),
        Some(3)
    );
    assert_eq!(resolved(elisp, source, "(or count", 0, "count"), Some(3));
    assert_eq!(
        resolved(elisp, source, "count pere-count", 0, "pere-count"),
        Some(1)
    );
    assert_eq!(
        resolved(elisp, source, "(pere-lines buffer)", 0, "buffer"),
        Some(4)
    );
    assert_eq!(resolved(elisp, source, "line count))", 0, "line"), Some(6));
    assert_eq!(resolved(elisp, source, "line count))", 0, "count"), Some(5));
    assert_eq!(
        resolved(elisp, source, "(message name)", 0, "name"),
        Some(8)
    );
    assert_eq!(
        resolved(elisp, source, "(count) count)", 0, "count"),
        Some(10)
    );
    assert_eq!(
        resolved(elisp, source, "(pere-run file", 0, "pere-run"),
        Some(3)
    );
    assert_eq!(
        resolved(elisp, source, "(pere-run file count)", 0, "count"),
        Some(5)
    );
    assert_eq!(resolved(elisp, source, "(message", 0, "message"), None);
    let starred = "(let* ((a 1) (b a)) (list a b))\n";
    assert_eq!(resolved(elisp, starred, "(b a)", 0, "a"), Some(1));
    let plain = "(let ((a 1)) (let ((a 2) (b a)) b))\n";
    let point = plain.find("(b a)").unwrap() + 3;
    let (grammar, language) = elisp.locals().unwrap();
    let byte = resolve(
        grammar,
        &language,
        false,
        plain.as_bytes(),
        point,
        "a",
        &WorkerPermit::for_test(),
    );
    assert_eq!(byte.unwrap(), Some(plain.find("(a 1)").unwrap() + 1));
}

/// The 1-based lines of the uses of the binding `name` refers to at the
/// first occurrence of `at`.
fn uses(mode: &'static MajorMode, source: &str, at: &str, name: &str) -> Option<Vec<usize>> {
    let point = source.find(at).unwrap() + at.find(name).unwrap_or(0);
    let (grammar, language) = mode.locals().unwrap();
    references(
        grammar,
        &language,
        mode.parses_in_pieces(),
        source.as_bytes(),
        point,
        name,
        &WorkerPermit::for_test(),
    )
    .unwrap()
    .map(|starts| {
        starts
            .into_iter()
            .map(|byte| 1 + source[..byte].matches('\n').count())
            .collect()
    })
}

#[test]
fn references_list_the_uses_of_one_binding() {
    let source = "\
fn run(count: u32) -> u32 {
    let total = count + 1;
    let doubled = total * 2;
    {
        let total = 0;
        total
    }
    total + doubled + other.total
}
fn elsewhere() -> u32 { total }
";
    // The outer `total`: its binding and its uses, not the shadowing
    // block's, not a field, not another function's name.
    assert_eq!(
        uses(&RUST_MODE, source, "total * 2", "total"),
        Some(vec![2, 3, 8])
    );
    // The inner one, from its own use.
    assert_eq!(
        uses(&RUST_MODE, source, "        total\n", "total"),
        Some(vec![5, 6])
    );
    assert_eq!(
        uses(&RUST_MODE, source, "count + 1", "count"),
        Some(vec![1, 2])
    );
    // A field, or a name with no local binding, passes on.
    assert_eq!(uses(&RUST_MODE, source, "other.total", "total"), None);
    assert_eq!(uses(&RUST_MODE, source, "{ total }", "total"), None);
    // A file-level function's uses are another backend's.
    assert_eq!(uses(&RUST_MODE, source, "fn elsewhere", "elsewhere"), None);
}

#[test]
fn review_cases_resolve_to_the_binding_the_language_sees() {
    let guard = "fn f(y: i32) {\n    match o {\n        Some(x) if y > 0 => y,\n        _ => 0,\n    }\n}\n";
    assert_eq!(resolved(&RUST_MODE, guard, "=> y", 0, "y"), Some(1));
    let if_let = "fn f(foo: Option<i32>) {\n    if let Some(foo) = foo {\n        foo;\n    }\n}\n";
    assert_eq!(resolved(&RUST_MODE, if_let, "= foo {", 0, "foo"), Some(1));
    assert_eq!(
        resolved(&RUST_MODE, if_let, "        foo;", 0, "foo"),
        Some(2)
    );
    // A later `let` is not seen before it: the name passes on.
    let later = "use std::cmp::max;\nfn f(a: i32) {\n    let m = max(a, 1);\n    let max = m;\n}\n";
    assert_eq!(resolved(&RUST_MODE, later, "max(a", 0, "max"), None);
    // Items are hoisted.
    let item = "fn f() -> u32 {\n    LIMIT\n}\nconst LIMIT: u32 = 3;\n";
    assert_eq!(resolved(&RUST_MODE, item, "    LIMIT", 0, "LIMIT"), Some(4));

    let python = "\
x = 1
class C:
    x = 2
    y = x
    def m(self):
        self.a = 1
        cfg.b = x
        return self, arr[i], LATER
    def n(self):
        return m
def f(i, arr, d=x):
    return arr[i]
LATER = 3
";
    assert_eq!(
        resolved(&PYTHON_MODE, python, "return self", 0, "self"),
        Some(5)
    );
    assert_eq!(resolved(&PYTHON_MODE, python, "cfg.b = x", 0, "x"), Some(1));
    assert_eq!(resolved(&PYTHON_MODE, python, "y = x", 0, "x"), Some(3));
    assert_eq!(resolved(&PYTHON_MODE, python, "return m", 0, "m"), None);
    assert_eq!(resolved(&PYTHON_MODE, python, "d=x", 0, "x"), Some(1));
    assert_eq!(
        resolved(&PYTHON_MODE, python, "arr[i]\nLATER", 0, "i"),
        Some(11)
    );
    assert_eq!(
        resolved(&PYTHON_MODE, python, "arr[i]\nLATER", 0, "arr"),
        Some(11)
    );
    assert_eq!(
        resolved(&PYTHON_MODE, python, ", LATER", 0, "LATER"),
        Some(13)
    );

    let script = "function f(a = d, { b = d }) { var later; return [a, b, later, hoisted]; }\nvar hoisted = 1;\nconst d = 2;\n";
    assert_eq!(resolved(&JS_MODE, script, "a = d,", 0, "d"), None);
    assert_eq!(
        resolved(&JS_MODE, script, "hoisted]", 0, "hoisted"),
        Some(2)
    );
    assert_eq!(resolved(&JS_MODE, script, "b, later", 0, "b"), Some(1));
}

fn valid_locals_fixture(mode: &'static MajorMode, source: &str) -> String {
    let (_, language) = mode.locals().unwrap();
    let mut parser = Parser::new();
    parser.set_language(&language).unwrap();
    let tree = parser.parse(source, None).unwrap();
    assert!(
        !tree.root_node().has_error(),
        "{} fixture did not parse: {}",
        mode.label,
        tree.root_node().to_sexp()
    );
    tree.root_node().to_sexp()
}

#[test]
fn c_locals_keep_parameters_shadowing_and_loop_lifetimes() {
    let source = "int run(int value) {\n\
    int outer = value;\n\
    {\n\
        int value = outer;\n\
        consume(value);\n\
    }\n\
    for (int index = 0; index < 2; index++) {\n\
        consume(index);\n\
    }\n\
    consume(index);\n\
    return value;\n\
}\n";
    valid_locals_fixture(&C_MODE, source);
    assert_eq!(resolved(&C_MODE, source, "= value", 0, "value"), Some(1));
    assert_eq!(resolved(&C_MODE, source, "= outer", 0, "outer"), Some(2));
    assert_eq!(
        resolved(&C_MODE, source, "consume(value)", 0, "value"),
        Some(4)
    );
    assert_eq!(
        resolved(&C_MODE, source, "consume(index)", 0, "index"),
        Some(7)
    );
    assert_eq!(
        resolved(&C_MODE, source, "consume(index)", 1, "index"),
        None
    );
    assert_eq!(
        resolved(&C_MODE, source, "return value", 0, "value"),
        Some(1)
    );

    let initializer = "int run(int value) {\n    {\n        int value = value + 1;\n        consume(value);\n    }\n    return value;\n}\n";
    valid_locals_fixture(&C_MODE, initializer);
    // C's new name is already in scope in its own initializer.
    assert_eq!(
        resolved(&C_MODE, initializer, "= value", 0, "value"),
        Some(3)
    );
    assert_eq!(
        resolved(&C_MODE, initializer, "consume(value)", 0, "value"),
        Some(3)
    );
    assert_eq!(
        resolved(&C_MODE, initializer, "return value", 0, "value"),
        Some(1)
    );

    let later =
        "int run(void) {\n    consume(later);\n    int later = 1;\n    consume(later);\n}\n";
    valid_locals_fixture(&C_MODE, later);
    assert_eq!(resolved(&C_MODE, later, "consume(later)", 0, "later"), None);
    assert_eq!(
        resolved(&C_MODE, later, "consume(later)", 1, "later"),
        Some(3)
    );
}

#[test]
fn bash_expansions_resolve_local_declarations_without_literal_words() {
    let source = "value=outer\n\
run() {\n\
    local value=$value\n\
    { echo \"$value\"; }\n\
    echo value\n\
}\n\
echo \"$value\"\n";
    valid_locals_fixture(&BASH_MODE, source);
    assert_eq!(resolved(&BASH_MODE, source, "=$value", 0, "value"), Some(1));
    assert_eq!(
        resolved(&BASH_MODE, source, "echo \"$value\"", 0, "value"),
        Some(3)
    );
    assert_eq!(
        resolved(&BASH_MODE, source, "echo \"$value\"", 1, "value"),
        Some(1)
    );
    assert_eq!(resolved(&BASH_MODE, source, "echo value", 0, "value"), None);
    assert_eq!(resolved(&BASH_MODE, source, "run()", 0, "run"), None);
}

#[test]
fn nushell_bindings_keep_initializer_and_closure_scopes() {
    let source = concat!(
        "let value = 1\n",
        "def run [value: int] {\n",
        "    let value = $value + 1\n",
        "    let closure = {|value| $value}\n",
        "    $value\n",
        "}\n",
        "$value\n",
    );
    let syntax = valid_locals_fixture(&NUSHELL_MODE, source);
    assert_eq!(
        resolved(&NUSHELL_MODE, source, "= $value", 0, "value"),
        Some(2)
    );
    assert_eq!(
        resolved(&NUSHELL_MODE, source, "| $value}", 0, "value"),
        Some(4)
    );
    assert_eq!(
        resolved(&NUSHELL_MODE, source, "    $value", 0, "value"),
        Some(3),
        "Nu fixture syntax: {syntax}"
    );
    assert_eq!(
        resolved(&NUSHELL_MODE, source, "}\n$value", 0, "value"),
        Some(1)
    );
    assert_eq!(resolved(&NUSHELL_MODE, source, "def run", 0, "run"), None);
}

#[test]
fn lean_parameters_let_initializers_and_lambdas_keep_their_scopes() {
    let source = concat!(
        "def run (value : Nat) :=\n",
        "  let value := value + 1;\n",
        "  let apply := fun value => value;\n",
        "  apply value\n",
    );
    valid_locals_fixture(&LEAN_MODE, source);
    assert_eq!(
        resolved(&LEAN_MODE, source, ":= value", 0, "value"),
        Some(1)
    );
    assert_eq!(
        resolved(&LEAN_MODE, source, "=> value", 0, "value"),
        Some(3)
    );
    assert_eq!(
        resolved(&LEAN_MODE, source, "apply value", 0, "value"),
        Some(2)
    );
    assert_eq!(
        resolved(&LEAN_MODE, source, "apply value", 0, "apply"),
        Some(3)
    );
    assert_eq!(resolved(&LEAN_MODE, source, "def run", 0, "run"), None);

    // A dotted declaration does not introduce its qualifier as a local.
    let qualified = "def Foo.bar := 1\ndef run := Foo\n";
    valid_locals_fixture(&LEAN_MODE, qualified);
    assert_eq!(resolved(&LEAN_MODE, qualified, ":= Foo", 0, "Foo"), None);
}
