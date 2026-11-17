use pere_lang::outline::elisp::*;
use pere_syntax::outline::Symbol;

fn parsed(source: &str) -> Vec<Symbol> {
    let mode = crate::mode::mode_for(std::path::Path::new("grouped.el"));
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&mode.grammar().unwrap().language())
        .unwrap();
    let tree = parser.parse(source, None).unwrap();
    assert!(!tree.root_node().has_error());
    outline(tree.root_node(), source.as_bytes())
}

fn grouped(depth: usize, body: &str) -> String {
    format!("{}{body}{}", "(progn ".repeat(depth), ")".repeat(depth))
}

#[test]
fn grouping_forms_keep_definition_order_and_labels() {
    let symbols = parsed(
        "(defun root () nil)\n\
(progn (defvar first nil)\n\
  (eval-and-compile (defmacro second () nil)\n\
    (with-eval-after-load 'feature (defalias 'third #'ignore)\n\
      (cl-defstruct (fourth (:constructor create-fourth)) field))\n\
    (defconst fifth nil))\n\
  (defun sixth () (defun hidden () nil)))\n\
(ignore (defun also-hidden () nil))\n\
(defun after () nil)\n",
    );
    let expected = [
        "defun root",
        "defvar first",
        "defmacro second",
        "defalias third",
        "cl-defstruct fourth",
        "defconst fifth",
        "defun sixth",
        "defun after",
    ];
    assert_eq!(
        symbols
            .iter()
            .map(|symbol| symbol.label.as_str())
            .collect::<Vec<_>>(),
        expected
    );
    assert_eq!(
        symbols
            .iter()
            .map(|symbol| symbol.name.as_str())
            .collect::<Vec<_>>(),
        [
            "root", "first", "second", "third", "fourth", "fifth", "sixth", "after"
        ]
    );
    for symbol in &symbols {
        assert_eq!(symbol.depth, 0);
        assert_eq!(symbol.qualified, symbol.label);
    }
    assert_eq!(
        symbols.iter().map(|symbol| symbol.line).collect::<Vec<_>>(),
        [1, 2, 3, 4, 5, 6, 7, 9]
    );
}

#[test]
fn grouping_limit_keeps_boundary_definitions_and_later_siblings() {
    let within = grouped(MAX_GROUPING_DEPTH, "(defun at-limit () nil)");
    let edge = grouped(
        MAX_GROUPING_DEPTH,
        "(progn (defun hidden () nil)) (defun edge-sibling () nil)",
    );
    let beyond = grouped(MAX_GROUPING_DEPTH + 1, "(defun also-hidden () nil)");
    let symbols = parsed(&format!("{within}\n{edge}\n{beyond}\n(defun tail () nil)"));
    assert_eq!(symbols.len(), 4);
    assert_eq!(symbols[0].label, "defun at-limit");
    assert_eq!(
        symbols[1].label,
        format!("… grouping beyond {MAX_GROUPING_DEPTH} levels omitted")
    );
    assert_eq!(symbols[1].line, 2);
    assert_eq!(symbols[2].label, "defun edge-sibling");
    assert_eq!(symbols[3].label, "defun tail");
    assert!(symbols.iter().all(|symbol| symbol.depth == 0));
}

#[test]
fn deeply_grouped_elisp_survives_a_two_mib_worker_stack() {
    const CHILD: &str = "PERE_ELISP_GROUPING_CHILD";
    if std::env::var_os(CHILD).is_some() {
        let source = format!(
            "(defun before () nil)\n{}(defun hidden () nil){}\n(defun after () nil)\n",
            "(progn ".repeat(100_000),
            ")".repeat(100_000),
        );
        let symbols = crate::worker::WorkerJob::spawn("Elisp grouping regression", move |_| {
            let mode = crate::mode::mode_for(std::path::Path::new("deep.el"));
            let mut parser = tree_sitter::Parser::new();
            parser
                .set_language(&mode.grammar().unwrap().language())
                .unwrap();
            let tree = parser.parse(source.as_bytes(), None).unwrap();
            Ok(outline(tree.root_node(), source.as_bytes()))
        })
        .wait_result()
        .unwrap();
        assert_eq!(symbols.first().unwrap().label, "defun before");
        assert_eq!(symbols.last().unwrap().label, "defun after");
        assert_eq!(symbols.len(), 3);
        assert!(symbols[1].label.contains("omitted"));
        return;
    }
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            "source_outline::elisp::tests::deeply_grouped_elisp_survives_a_two_mib_worker_stack",
            "--nocapture",
        ])
        .env(CHILD, "1")
        .env("RUST_MIN_STACK", (2 * 1024 * 1024).to_string());
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: setrlimit reads a stack-allocated plain C structure and
        // takes no locks; suppress a core file if the child aborts.
        unsafe {
            command.pre_exec(|| {
                let limit = libc::rlimit {
                    rlim_cur: 0,
                    rlim_max: 0,
                };
                if libc::setrlimit(libc::RLIMIT_CORE, &limit) == 0 {
                    Ok(())
                } else {
                    Err(std::io::Error::last_os_error())
                }
            });
        }
    }
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
