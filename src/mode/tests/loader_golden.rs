//! The recorded table of what the mode loader picks: for every file type
//! rule's sample names (each with its backup and version suffixes), for the
//! names a wildcard rule matches when they also carry another rule's
//! extension or file name, for every interpreter and content signature, and
//! for every `--type` name. It pins precedence, so a change to how the rules
//! are stored or ordered cannot change a selection unnoticed. Rows are
//! sorted, so the table does not depend on the order rules are declared in.
//! After an intended change to a selection, regenerate the table with
//! `PERE_BLESS_LOADER_GOLDEN=1` and review the diff.

use super::*;

const RECORDED: &str = include_str!("loader_golden.txt");

/// The backup and version suffixes the loader strips before retrying.
const BACKUP_SUFFIXES: &[&str] = &["~", ".~2~", ".orig", ".in", ".bak", ".1.2"];
const NESTED_SUFFIXES: &[&str] = &["~.orig", ".in~", ".~2~.bak", ".1.2.orig~"];

/// Interpreter names a shebang may name, with versioned forms.
const INTERPRETERS: &[&str] = &[
    "python",
    "python3",
    "python3.12",
    "python2-7",
    "ruby",
    "ruby3.2",
    "jruby",
    "rbx",
    "perl",
    "perl5",
    "miniperl",
    "php",
    "php8.2",
    "lua",
    "lua5.4",
    "luajit",
    "sh",
    "sh5",
    "bash",
    "bash2",
    "rbash",
    "dash",
    "ash",
    "csh",
    "jsh",
    "ksh",
    "wsh",
    "zsh",
    "mksh",
    "dtksh",
    "pdksh",
    "wksh",
    "es",
    "tcsh",
    "itcsh",
    "oash",
    "rc",
    "rpm",
    "node",
    "nodejs",
    "gjs",
    "rhino",
    "make",
    "awk",
    "gawk",
    "nawk",
    "mawk",
    "wish",
    "wishx",
    "tcl",
    "tclsh",
    "expect",
    "guile",
    "scm",
    "clisp",
    "sbcl",
    "fish",
    "pwsh",
    "Rscript",
    "julia",
    "elixir",
    "escript",
    "groovy",
    "crystal",
    "emacs",
    "nu",
    "pythonx",
    "unknown",
];

/// Content signatures, as (label, leading bytes).
const SIGNATURES: &[(&str, &[u8])] = &[
    ("png", b"\x89PNG\r\n\x1a\nrest"),
    ("jpeg", b"\xff\xd8\xffrest"),
    ("gif87a", b"GIF87a rest"),
    ("gif89a", b"GIF89a rest"),
    ("tiff-le", b"II*\0rest"),
    ("tiff-be", b"MM\0*rest"),
    ("webp", b"RIFF\0\0\0\0WEBPrest"),
    ("zip", b"PK\x03\x04rest"),
    ("zip-empty", b"PK\x05\x06rest"),
    ("html-doctype", b"<!DOCTYPE html>\n<html></html>\n"),
    ("html-element", b"<html>\n</html>\n"),
    (
        "html-after-xml",
        b"<?xml version=\"1.0\"?>\n<!-- c -->\n<html>\n",
    ),
    ("xml", b"<?xml version=\"1.0\"?>\n<root/>\n"),
    ("yaml-directive", b"%YAML 1.2\n---\na: 1\n"),
    ("yaml-document", b"---\na: 1\n"),
    ("plain", b"just words\n"),
];

/// File names the content probes run under: no rule, a weak text rule, the
/// configuration rule, a strong rule and a document rule.
const CONTENT_NAMES: &[&str] = &[
    "blob",
    "notes.txt",
    "app.conf",
    "main.rs",
    "x.yaml",
    "doc.org",
];

fn name(mode: &'static MajorMode) -> String {
    mode.name.render(NameDisplay::DropCore)
}

/// Every built-in file type rule, early and late.
fn rules() -> Vec<(Pattern<'static>, &'static MajorMode)> {
    native_rules().copied().collect()
}

/// Every built-in mode.
fn modes() -> Vec<&'static MajorMode> {
    builtin_modes().to_vec()
}

/// Every MIME type the loader knows.
fn mime_types() -> Vec<&'static str> {
    crate::test_fixtures::APPLICATION_PACKAGES
        .iter()
        .flat_map(|package| package.mime_types)
        .map(|(mime, _)| *mime)
        .collect()
}

/// A glob with each `*` filled with `fill`.
fn filled(glob: &str, fill: &str) -> String {
    glob.replace('*', fill)
}

/// The sample names of one rule, before suffixes.
fn samples(pattern: Pattern<'static>) -> Vec<String> {
    match pattern {
        Pattern::Path(path) => vec![path.to_owned()],
        Pattern::Commit => vec![
            "/repo/.git/peregrine-commit/0123abc".to_owned(),
            "/repo/.git/peregrine-commit/0123456789abcdef0123456789abcdef01234567".to_owned(),
        ],
        Pattern::Name(name) => vec![name.to_owned(), format!("dir/{name}")],
        Pattern::Extension(extension) => vec![
            format!("file.{extension}"),
            format!("dir/file.{}", extension.to_ascii_uppercase()),
        ],
        Pattern::NameGlob(glob) => vec![
            filled(glob, "x"),
            filled(glob, ""),
            format!("dir/{}", filled(glob, "x")),
        ],
        Pattern::PathGlob(glob) => vec![filled(glob, "x"), filled(glob, "")],
    }
}

fn table() -> String {
    let rules = rules();
    let mut rows: Vec<String> = Vec::new();
    let mut path_row = |path: &str| {
        rows.push(format!(
            "path {path} -> {}",
            name(builtin_mode_for(Path::new(path)))
        ));
    };
    // Keep the original single-suffix coverage for every rule, and exercise
    // each suffix and representative nested chains for one sample per mode.
    let mut covered_modes = Vec::new();
    for (pattern, mode) in &rules {
        for (index, sample) in samples(*pattern).into_iter().enumerate() {
            path_row(&sample);
            if index == 0 {
                for suffix in ["~", ".orig", ".1.2"] {
                    path_row(&format!("{sample}{suffix}"));
                }
                if !covered_modes.contains(mode) && builtin_mode_for(Path::new(&sample)) == *mode {
                    covered_modes.push(*mode);
                    for suffix in BACKUP_SUFFIXES.iter().chain(NESTED_SUFFIXES) {
                        path_row(&format!("{sample}{suffix}"));
                    }
                }
            }
        }
    }
    for path in [
        "Makefile.in.~2~",
        "page.1.in~",
        "Dockerfile.in~",
        "x.conf.in~",
        "CMakeLists.txt.in.orig",
        "foo.c.orig~",
    ] {
        path_row(path);
    }
    // One extension and one file name per mode, in a name a trailing
    // wildcard of another rule also matches: these rows show which tier
    // wins when two kinds of rule match the same file.
    let mut crossing: Vec<String> = Vec::new();
    for mode in modes() {
        let first = |pick: fn(&Pattern<'static>) -> Option<String>| {
            rules
                .iter()
                .filter(|(_, owner)| *owner == mode)
                .filter_map(|(pattern, _)| pick(pattern))
                .min()
        };
        if let Some(extension) = first(|pattern| match pattern {
            Pattern::Extension(extension) => Some(format!("x.{extension}")),
            _ => None,
        }) {
            crossing.push(extension);
        }
        if let Some(name) = first(|pattern| match pattern {
            Pattern::Name(name) => Some((*name).to_owned()),
            _ => None,
        }) {
            crossing.push(name);
        }
    }
    for (pattern, _) in &rules {
        let (Pattern::NameGlob(glob) | Pattern::PathGlob(glob)) = pattern else {
            continue;
        };
        if let Some(stem) = glob.strip_suffix('*') {
            for tail in &crossing {
                path_row(&format!("{stem}{tail}"));
            }
        }
    }
    // Shebangs, direct and through env, under a name no rule matches and a
    // name a text rule matches.
    for interpreter in INTERPRETERS {
        for line in [
            format!("#!/usr/bin/{interpreter}\n"),
            format!("#!/usr/bin/env {interpreter}\n"),
            format!("#!/usr/bin/env -S {interpreter} -x\n"),
        ] {
            for file in ["script", "notes.txt"] {
                rows.push(format!(
                    "content {file:?} {line:?} -> {}",
                    name(builtin_mode_for_content(Path::new(file), line.as_bytes()))
                ));
            }
        }
    }
    // Signatures and magic under each kind of file name.
    for (label, bytes) in SIGNATURES {
        for file in CONTENT_NAMES {
            rows.push(format!(
                "signature {file:?} {label} -> {}",
                name(builtin_mode_for_content(Path::new(file), bytes))
            ));
        }
    }
    // Mode cookies and Local Variables naming each mode, and the aliases.
    let mut named: Vec<String> = ["sh", "sh-mode", "shell", "shell-mode", "core/org-mode"]
        .iter()
        .map(|alias| (*alias).to_owned())
        .collect();
    for mode in modes() {
        let local = mode.name.local;
        named.push(local.to_owned());
        named.push(local.strip_suffix("-mode").unwrap_or(local).to_owned());
        named.push(mode.name.render(NameDisplay::Qualified));
    }
    for written in &named {
        for (form, text) in [
            ("cookie", format!("-*- {written} -*-\n")),
            ("cookie-mode", format!("# -*- mode: {written} -*-\n")),
            (
                "local-variables",
                format!("text\n# Local Variables:\n# mode: {written}\n# End:\n"),
            ),
        ] {
            rows.push(format!(
                "{form} {written:?} -> {}",
                name(builtin_mode_for_content(Path::new("blob"), text.as_bytes()))
            ));
        }
    }
    // `--type` names: every MIME type, every mode's short name and every
    // extension, in their written case and upper case.
    let mut types: Vec<String> = mime_types().iter().map(|mime| (*mime).to_owned()).collect();
    for mode in modes() {
        let local = mode.name.local;
        types.push(local.strip_suffix("-mode").unwrap_or(local).to_owned());
    }
    for (pattern, _) in &rules {
        if let Pattern::Extension(extension) = pattern {
            types.push((*extension).to_owned());
        }
    }
    for written in types {
        for text in [written.clone(), written.to_ascii_uppercase()] {
            let picked = mode_for_type(&text).map_or_else(|_| "unknown".to_owned(), name);
            rows.push(format!("type {text:?} -> {picked}"));
        }
    }
    // The buffer name standard input gets for each mode.
    for mode in modes() {
        rows.push(format!(
            "stdin {} -> {}",
            name(mode),
            stdin_path(Path::new("dir"), mode).display()
        ));
    }
    // The roles the loader's callers ask for.
    rows.push(format!(
        "role launcher -> {}",
        name(crate::test_fixtures::CATALOG.launcher())
    ));
    rows.push(format!(
        "role placeholder -> {}",
        name(crate::test_fixtures::CATALOG.fallback())
    ));
    rows.sort();
    rows.dedup();
    let mut out = rows.join("\n");
    out.push('\n');
    out
}

#[test]
fn loader_selections_match_the_recorded_table() {
    let table = table();
    if std::env::var_os("PERE_BLESS_LOADER_GOLDEN").is_some() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/mode/tests/loader_golden.txt"
        );
        std::fs::write(path, &table).unwrap();
        return;
    }
    if table != RECORDED {
        let now: Vec<&str> = table.lines().collect();
        let before: Vec<&str> = RECORDED.lines().collect();
        let added: Vec<_> = now
            .iter()
            .filter(|line| !before.contains(line))
            .take(20)
            .collect();
        let removed: Vec<_> = before
            .iter()
            .filter(|line| !now.contains(line))
            .take(20)
            .collect();
        panic!(
            "loader selections changed ({} rows now, {} recorded); new rows: {added:#?}; missing rows: {removed:#?}",
            now.len(),
            before.len()
        );
    }
}
