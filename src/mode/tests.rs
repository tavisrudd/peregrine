use super::*;
use crate::document::OutlineDocument;
use crate::paths::{excluded_listing_path, hidden_extensions, is_binary};
use crate::test_fixtures::is_tui_test_suite;
use pere_core::command_name::NameDisplay;
use pere_core::mode::Grammar;
use pere_core::mode::{OutlinePresentation, PROBE_BYTES, STDIN_NAME, package};
use pere_core::rules::{PathMatch, without_version_suffix};
use pere_lang::modes::*;
use pere_modes::modes::*;
use pere_syntax::prog::PROG_MODE;
use std::path::PathBuf;
mod core_guard;
mod detection;
mod loader_golden;
mod packages;

/// Every native file type rule, in the order the loader tries them.
fn native_rules() -> impl Iterator<Item = &'static (Pattern<'static>, &'static MajorMode)> {
    crate::test_fixtures::CATALOG
        .native_rules()
        .collect::<Vec<_>>()
        .into_iter()
}

#[test]
fn configuration_names_share_format_detection_and_only_fallback_to_conf() {
    for name in [
        "app.conf",
        "app.CONF",
        "app.ini",
        "app.cfg",
        "app.properties",
        "app.desktop",
        "app.service",
        "app.socket",
        "app.timer",
        "app.target",
        "app.mount",
        "app.automount",
        "app.network",
        "app.netdev",
        ".env",
        ".editorconfig",
        ".gitconfig",
        ".gitmodules",
        ".npmrc",
        ".yarnrc",
        "config",
        "app/config",
    ] {
        let mode = mode_for(Path::new(name));
        assert_eq!(mode, &CONF_MODE, "{name}");
        assert_eq!(mode.highlight().syntax(), None);
        assert_eq!(mode.highlight().fallback_syntax(), Some("DotENV"));
        assert!(mode.row_projection().configurable_wrap());
    }
    assert_eq!(mode_for(Path::new("unknown.document")), &FUNDAMENTAL_MODE);
    assert_eq!(mode_for(Path::new("data.toml")), &TOML_MODE);
    assert_eq!(mode_for(Path::new("data.yaml")), &YAML_MODE);
    assert_eq!(mode_for(Path::new("config.toml")), &TOML_MODE);
    assert_eq!(mode_for(Path::new("configs")), &FUNDAMENTAL_MODE);
    assert!(file_globs(&CONF_MODE).contains(&"config".to_owned()));
}

#[test]
fn emacs_name_globs_system_paths_and_backup_suffixes() {
    for (name, expected) in [
        ("GNUmakefile", &MAKEFILE_MODE),
        ("BSDmakefile", &MAKEFILE_MODE),
        ("Imakefile", &MAKEFILE_MODE),
        ("Makefile.in", &MAKEFILE_MODE),
        ("main.c.orig", &C_MODE),
        ("notes.org~", &ORG_MODE),
        ("init.el.~3~", &EMACS_LISP_MODE),
        ("lib.rs.BAK", &RUST_MODE),
        ("app.conf.bak", &CONF_MODE),
        ("app.conf.local", &CONF_MODE),
        ("config.local", &CONF_MODE),
        ("main.cf", &CONF_MODE),
        ("web.config", &CONF_MODE),
        ("config.h.in", &C_MODE),
        ("config.toml", &TOML_MODE),
        ("Dockerfile.prod", &DOCKERFILE_MODE),
        ("Dockerfile.md", &MARKDOWN_MODE),
        ("build.Dockerfile", &DOCKERFILE_MODE),
        ("index.html.erb", &HTML_MODE),
        ("kdeglobalsrc", &CONF_MODE),
        ("/etc/fstab", &CONF_MODE),
        ("/etc/pam.d/sshd", &CONF_MODE),
        ("/etc/hosts.allow", &CONF_MODE),
        ("/etc/profile", &BASH_MODE),
        ("/etc/pam.d/nested/sshd", &FUNDAMENTAL_MODE),
        ("libfoo.so.1.2", &FUNDAMENTAL_MODE),
        ("python3.12", &FUNDAMENTAL_MODE),
        ("~", &FUNDAMENTAL_MODE),
        (".in", &FUNDAMENTAL_MODE),
    ] {
        assert_eq!(mode_for(Path::new(name)), expected, "{name}");
    }
    assert!(file_globs(&CONF_MODE).contains(&"*.conf.*".to_owned()));
    assert!(file_globs(&MAKEFILE_MODE).contains(&"*makefile".to_owned()));
}

#[test]
fn language_modes_have_their_file_type_rules() {
    for (name, expected) in [
        ("lib/Foo.pm", &PERL_MODE),
        ("boot.S", &ASM_MODE),
        ("start.s", &ASM_MODE),
        ("plot.R", &R_MODE),
        ("ls.1", &NROFF_MODE),
        ("libfoo.so.1.2", &FUNDAMENTAL_MODE),
        ("lib.star", &STARLARK_MODE),
    ] {
        assert_eq!(mode_for(Path::new(name)), expected, "{name}");
    }
    for mode in [&RUBY_MODE, &ZIG_MODE, &TCL_MODE] {
        assert!(mode.derives_from(&PROG_MODE), "{mode:?}");
        assert!(mode.highlight().syntax().is_some(), "{mode:?}");
    }
    assert!(XML_MODE.derives_from(&TEXT_MODE));
}

#[test]
fn directory_mode_has_entries_without_org_action_capabilities() {
    assert!(DIRECTORY_MODE.entries().is_some());
    assert!(DIRECTORY_MODE.document().is_some());
    assert!(DIRECTORY_MODE.special().is_some());
    assert!(DIRECTORY_MODE.query_blocks().is_none());
    assert!(DIRECTORY_MODE.query_entries().is_none());
    assert!(DIRECTORY_MODE.offered_minor_modes().next().is_none());
    assert!(
        !DIRECTORY_MODE
            .lineage_names()
            .any(|name| name == ORG_MODE.name)
    );
}

#[test]
fn outline_presentation_inherits_a_mode_label() {
    struct Preamble;
    impl OutlinePresentation for Preamble {
        fn front_matter_label(&self) -> &'static str {
            "Preamble"
        }
    }
    static PARENT: MajorMode = MajorMode {
        outline_presentation: Some(&Preamble),
        ..MajorMode::BASE
    };
    static CHILD: MajorMode = MajorMode {
        parent: Some(&PARENT),
        ..MajorMode::BASE
    };
    assert_eq!(
        CHILD.outline_presentation().front_matter_label(),
        "Preamble"
    );
    assert_eq!(
        RUST_MODE.outline_presentation().front_matter_label(),
        "Front Matter"
    );
    assert_eq!(
        ORG_MODE.outline_presentation().front_matter_label(),
        "Front Matter"
    );
}

#[test]
fn binary_files_are_hidden_by_extension_or_content() {
    let root = std::env::temp_dir().join(format!("pere-binary-rule-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let write = |name: &str, bytes: &[u8]| {
        let path = root.join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    };
    for name in [
        "a.png", "b.PNG", "c.Gz", "d.tar", "e.PdF", "f.wasm", "g.beam", "h.ELC",
    ] {
        assert!(is_binary(&write(name, b"plain text")), "{name}");
    }
    for name in ["k.svg", "l.rs", "i.weird", "j.org", "Makefile"] {
        assert!(!is_binary(&write(name, b"text\n")), "{name}");
    }
    assert!(is_binary(&write("blob", b"ab\0cd")));
    assert!(!is_binary(&write("notes", b"just words\n")));
    assert!(!is_binary(&root.join("missing")));
    // A missing file with a binary extension is still hidden by name alone.
    assert!(is_binary(&root.join("gone.zip")));
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn loader_picks_modes_from_file_type_rules() {
    for (path, mode) in [
        ("note.org", &ORG_MODE),
        ("NOTE.ORG", &ORG_MODE),
        ("old.org_archive", &ORG_MODE),
        ("README.md", &MARKDOWN_MODE),
        ("notes.markdown", &MARKDOWN_MODE),
        ("notes.txt", &TEXT_MODE),
        ("config.yaml", &YAML_MODE),
        ("config.YML", &YAML_MODE),
        ("src/main.rs", &RUST_MODE),
        ("tool.py", &PYTHON_MODE),
        ("app.js", &JS_MODE),
        ("app.cjs", &JS_MODE),
        ("app.jsx", &JS_MODE),
        ("app.mjs", &JS_MODULE_MODE),
        ("app.ts", &TYPESCRIPT_MODE),
        ("app.mts", &TYPESCRIPT_MODE),
        ("app.cts", &TYPESCRIPT_MODE),
        ("app.tsx", &TSX_MODE),
        ("main.go", &GO_MODE),
        ("Main.hs", &HASKELL_MODE),
        ("Main.hs-boot", &HASKELL_MODE),
        ("Main.lhs", &FUNDAMENTAL_MODE),
        ("Main.hsc", &FUNDAMENTAL_MODE),
        ("data.json", &JSON_MODE),
        ("data.jsonc", &JSON_MODE),
        ("Cargo.toml", &TOML_MODE),
        ("init.el", &EMACS_LISP_MODE),
        ("Makefile", &MAKEFILE_MODE),
        ("flake.nix", &NIX_MODE),
        (LOG_PATH, &LOG_MODE),
        (HELP_PATH, &HELP_MODE),
        (INTERACTION_STATS_PATH, &INTERACTION_STATS_MODE),
        ("/tmp/dir/*files*.org", &FILES_MODE),
        ("/repo/.git/peregrine-commit/abc1234", &GIT_SHOW_MODE),
    ] {
        assert_eq!(mode_for(Path::new(path)), mode, "{path}");
    }
}

#[test]
fn borrowed_path_matching_preserves_ordered_rule_semantics() {
    fn reference(pattern: &Pattern, path: &Path) -> bool {
        match pattern {
            Pattern::Path(expected) => path == Path::new(expected),
            Pattern::Name(expected) => path.file_name().is_some_and(|name| name == *expected),
            Pattern::Extension(expected) => path
                .extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| extension.eq_ignore_ascii_case(expected)),
            Pattern::Commit => (|| {
                let sha = path.file_name()?.to_str()?;
                if !(7..=40).contains(&sha.len())
                    || !sha.bytes().all(|byte| byte.is_ascii_hexdigit())
                    || path.parent()?.file_name()? != "peregrine-commit"
                    || path.parent()?.parent()?.file_name()? != ".git"
                {
                    return None;
                }
                path.parent()?.parent()?.parent()?;
                Some(())
            })()
            .is_some(),
            Pattern::NameGlob(glob) => path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| glob_regex(glob, ".*").is_match(name)),
            Pattern::PathGlob(glob) => path
                .to_str()
                .is_some_and(|text| glob_regex(glob, "[^/]*").is_match(text)),
        }
    }
    fn glob_regex(glob: &str, star: &str) -> regex::Regex {
        let parts: Vec<String> = glob.split('*').map(regex::escape).collect();
        regex::Regex::new(&format!("^{}$", parts.join(star))).unwrap()
    }

    let mut paths: Vec<PathBuf> = [
        "",
        "/",
        ".",
        "..",
        "/a/..",
        "/a/../",
        "a/./",
        "a.rs/..",
        ".rs",
        "a.rs/",
        "a.rs/.",
        "a.Rs",
        "a.rs.",
        "a.tar.rs",
        "a.rs/unknown",
        "a.unknown",
        "*FILES*.org",
        "nested/*directory*.org",
        "nested/*directory*.ORG",
        "nested/*files*.org/",
        "/repo/.git/peregrine-commit/abcdef0",
        "/repo/.git/peregrine-commit/ABCDEF0",
        "/repo/.git/peregrine-commit/abcdef",
        "/repo/.git/peregrine-commit/abcdefg",
        "/repo/.git/peregrine-commit/abcdef0.rs",
        "/repo/.GIT/peregrine-commit/abcdef0",
        "/repo/peregrine-commit/abcdef0",
        "/repo/.git/peregrine-commit/0123456789012345678901234567890123456789",
        "/repo/.git/peregrine-commit/01234567890123456789012345678901234567890",
    ]
    .into_iter()
    .map(PathBuf::from)
    .collect();
    for (pattern, _) in native_rules() {
        match pattern {
            Pattern::Path(path) => paths.push(PathBuf::from(*path)),
            Pattern::Name(name) => paths.push(Path::new("nested").join(*name)),
            Pattern::Extension(extension) => {
                paths.push(PathBuf::from(format!("nested/file.{extension}")));
                paths.push(PathBuf::from(format!(
                    "nested/file.{}",
                    extension.to_uppercase()
                )));
            }
            Pattern::Commit => {}
            Pattern::NameGlob(glob) => {
                paths.push(Path::new("nested").join(glob.replace('*', "")));
                paths.push(Path::new("nested").join(glob.replace('*', "x/y")));
                paths.push(Path::new("nested").join(glob.replace('*', "ab")));
            }
            Pattern::PathGlob(glob) => {
                paths.push(PathBuf::from(glob.replace('*', "")));
                paths.push(PathBuf::from(glob.replace('*', "x/y")));
                paths.push(PathBuf::from(glob.replace('*', "ab")));
            }
        }
    }
    #[cfg(unix)]
    {
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
        for bytes in [
            b"nested/\xff.rs".as_slice(),
            b"nested/file.\xff",
            b"\xff/.git/peregrine-commit/abcdef0",
        ] {
            paths.push(PathBuf::from(OsStr::from_bytes(bytes)));
        }
    }
    for path in &paths {
        let facts = PathMatch::new(path);
        for (pattern, _) in native_rules() {
            assert_eq!(
                pattern.matches(&facts),
                reference(pattern, path),
                "{path:?}"
            );
        }
        // The early tiers in order, then the name without a backup suffix,
        // then the generic late rules.
        let first = |tiers: &[package::Tier]| {
            tiers.iter().find_map(|tier| {
                crate::test_fixtures::APPLICATION_PACKAGES
                    .iter()
                    .rev()
                    .find_map(|package| {
                        package
                            .rules
                            .tier(*tier)
                            .iter()
                            .find(|(pattern, _)| reference(pattern, path))
                            .map(|(_, mode)| *mode)
                    })
            })
        };
        let stripped = || {
            let name = path.file_name()?.to_str()?;
            path.to_str()?.ends_with(name).then_some(())?;
            Some(mode_for(
                &path.with_file_name(without_version_suffix(name)?),
            ))
        };
        let expected = first(&package::Tier::EARLY)
            .or_else(stripped)
            .or_else(|| first(&[package::Tier::Late]))
            .unwrap_or(&FUNDAMENTAL_MODE);
        assert_eq!(mode_for(path), expected, "{path:?}");
    }
}

#[test]
fn borrowed_mode_lookup_allocates_nothing() {
    let paths = [
        Path::new(LOG_PATH),
        Path::new("nested/*directory*.org"),
        Path::new("nested/file.RS"),
        Path::new("nested/file.unknown"),
        Path::new("/repo/.git/peregrine-commit/abcdef0"),
        Path::new("nested/Makefile.in.~2~"),
        Path::new("/etc/pam.d/sshd"),
        Path::new("nested/app.conf.local"),
    ];
    // Lazily built tables allocate on the first lookup; count only later ones.
    for path in paths {
        std::hint::black_box(mode_for(path));
    }
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            for path in paths {
                std::hint::black_box(mode_for(std::hint::black_box(path)));
            }
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn comment_link_capability_is_inherited_without_fundamental_processing() {
    assert!(FUNDAMENTAL_MODE.comment_links().is_none());
    for mode in [&TEXT_MODE, &PROG_MODE, &RUST_MODE, &PYTHON_MODE, &YAML_MODE] {
        let syntax = mode
            .comment_links()
            .expect("family supplies comment-link syntax");
        assert_eq!(syntax.comment_start("  // link"), Some(2));
        assert_eq!(syntax.comment_start("let url = \"https://host\""), None);
    }
}

#[test]
fn yaml_retains_fundamental_wrapping_and_exposes_literal_regions() {
    assert!(YAML_MODE.derives_from(&FUNDAMENTAL_MODE));
    assert!(YAML_MODE.row_projection().configurable_wrap());
    let regions = YAML_MODE
        .highlight()
        .embedded_regions(b"run: |\n  echo hello\n", &mut || false)
        .unwrap();
    assert_eq!(regions.len(), 1);
    assert_eq!(regions[0].lines, 1..2);
    assert_eq!(regions[0].syntax, Some("sh"));
}

#[test]
fn mime_types_give_the_mode_a_file_name_would() {
    let dir = Path::new("/work");
    for (mime, mode) in crate::test_fixtures::APPLICATION_PACKAGES
        .iter()
        .flat_map(|package| package.mime_types)
    {
        let path = stdin_path(dir, mode_for_type(mime).unwrap());
        assert_eq!(path.parent(), Some(dir), "{mime}");
        assert_eq!(mode_for(&path), *mode, "{mime}");
    }
    let mode = mode_for_type("Text/Markdown; charset=utf-8").unwrap();
    assert_eq!(mode_for(&stdin_path(dir, mode)), &MARKDOWN_MODE);
    let error = mode_for_type("image/png").unwrap_err().to_string();
    assert!(error.contains("image/png"), "{error}");
    assert!(error.contains("text/markdown") && error.contains("text/x-org"));
    assert!(error.contains("short names: ") && error.contains(" org,") && error.contains(" md"));
}

#[test]
fn short_names_come_from_the_mode_table() {
    for (name, mode) in crate::test_fixtures::CATALOG.short_names() {
        assert!(std::ptr::eq(mode_for_type(name).unwrap(), mode), "{name}");
    }
    for (name, mode) in [
        ("org", &ORG_MODE),
        ("markdown", &MARKDOWN_MODE),
        ("MD", &MARKDOWN_MODE),
        ("text", &TEXT_MODE),
        ("rust", &RUST_MODE),
        ("haskell", &HASKELL_MODE),
        ("hs", &HASKELL_MODE),
        ("rs", &RUST_MODE),
        ("emacs-lisp", &EMACS_LISP_MODE),
    ] {
        assert!(std::ptr::eq(mode_for_type(name).unwrap(), mode), "{name}");
    }
    assert!(mode_for_type("log").is_err());
}

#[test]
fn capabilities_are_inherited_along_the_parent_chain() {
    assert!(LOG_MODE.derives_from(&ORG_MODE));
    assert!(LOG_MODE.derives_from(&FUNDAMENTAL_MODE));
    assert!(!ORG_MODE.derives_from(&PROG_MODE));
    assert!(LOG_MODE.document().is_some());
    assert!(FILES_MODE.document().is_some());
    assert!(TEXT_MODE.document().is_none());
    assert!(RUST_MODE.document().is_none());
    assert!(GIT_SHOW_MODE.document().is_none());
    assert!(GIT_SHOW_MODE.symbols().is_some());
    assert_eq!(&*RUST_MODE.prepare("fn main() {}", None), "fn main() {}");
    assert_eq!(TSX_MODE.icon().glyph, TYPESCRIPT_MODE.icon().glyph);
    assert_eq!(JS_MODULE_MODE.icon().glyph, JS_MODE.icon().glyph);
    assert_eq!(FILES_MODE.icon().glyph, FUNDAMENTAL_MODE.icon().glyph);
    assert!(TSX_MODE.symbols().is_some());
    assert!(JS_MODULE_MODE.symbols().is_some());
    assert!(PROG_MODE.symbols().is_none());
    assert!(ORG_MODE.symbols().is_none());
    assert!(RUST_MODE.highlight().typed_rows());
    assert!(EMACS_LISP_MODE.highlight().full_pass());
    assert!(!PYTHON_MODE.highlight().full_pass());
    assert_eq!(JS_MODULE_MODE.highlight().syntax(), Some("TypeScript"));
    assert_eq!(JS_MODE.highlight().syntax(), Some("js"));
    assert!(TSX_MODE.definition_rules().is_some());
    assert!(JSON_MODE.definition_rules().is_none());
    assert_eq!(file_globs(&RUST_MODE), ["*.rs"]);
    assert_eq!(file_globs(&HASKELL_MODE), ["*.hs", "*.hs-boot"]);
    assert_eq!(
        file_globs(&TYPESCRIPT_MODE),
        ["*.ts", "*.mts", "*.cts", "*.tsx"]
    );
    assert_eq!(
        file_globs(&JS_MODULE_MODE),
        ["*.js", "*.jsx", "*.cjs", "*.mjs"]
    );
    assert_eq!(file_globs(&JS_MODE), file_globs(&JS_MODULE_MODE));
    assert_eq!(file_globs(&TSX_MODE), file_globs(&TYPESCRIPT_MODE));
    assert_eq!(file_globs(&ORG_MODE), ["*.org", "*.org_archive"]);
    let anchor = |mode: &'static MajorMode| {
        OutlineDocument::from_source(mode, "# Remote Heading\n", Path::new("test.md"))
            .anchor_line("#remote-heading")
    };
    assert_eq!(anchor(&MARKDOWN_MODE), Some(1));
    assert_eq!(anchor(&ORG_MODE), None);
    assert!(LOG_MODE.org_source());
    assert!(!MARKDOWN_MODE.org_source());
    assert!(!TEXT_MODE.org_source());
    assert_eq!(org_source_globs(), ["*.org", "*.org_archive"]);
    assert!(LOG_MODE.is_generated());
    assert!(HELP_MODE.is_generated() && HELP_MODE.derives_from(&ORG_MODE));
    assert!(HELP_MODE.org_source());
    assert!(LOG_MODE.generator().is_some_and(|log| log.opens_at_end()));
    assert!(
        HELP_MODE
            .generator()
            .is_some_and(|help| !help.opens_at_end())
    );
    assert!(!ORG_MODE.is_generated());
    assert!(
        GIT_SHOW_MODE
            .special()
            .is_some_and(|special| special.load(Path::new("x"), 80).is_some())
    );
    assert!(FILES_MODE.is_transient());
    assert!(!LOG_MODE.is_transient());
    assert!(TALLY_MODE.is_generated());
    assert_eq!(
        GIT_SHOW_MODE
            .buffer_name(Path::new("/repo/.git/peregrine-commit/abc1234"))
            .as_deref(),
        Some("commit abc1234")
    );
    assert_eq!(
        FILES_MODE
            .buffer_name(Path::new("/a/*files*.org"))
            .as_deref(),
        Some("*files*")
    );
    assert_eq!(RUST_MODE.buffer_name(Path::new("src/main.rs")), None);
    assert_eq!(
        LOG_MODE
            .lineage_names()
            .map(|name| name.render(NameDisplay::Qualified))
            .collect::<Vec<_>>(),
        [
            "core/log-mode",
            "core/org-mode",
            "core/outline-mode",
            "core/text-mode",
            "core/fundamental-mode"
        ]
    );
}

#[test]
fn interaction_statistics_generator_uses_only_the_captured_snapshot() {
    use crate::tui::interaction_statistics::{Kind, Outcome, Statistics};
    let log = crate::tui::message_log::MessageLog::default();
    let mut session = SessionData::with_log(&log);
    let generator = INTERACTION_STATS_MODE.generator().unwrap();
    assert_eq!(generator.version(&session), 0);
    assert!(
        generator
            .request(&session)
            .prepare_for_test()
            .projection
            .contains("No snapshot captured")
    );
    let mut statistics = Statistics::default();
    statistics.record(
        Kind::Key,
        Outcome::Presented,
        std::time::Duration::from_millis(5),
    );
    let snapshot = statistics.snapshot(54);
    let projection = std::sync::Arc::new(snapshot.projection);
    session.interaction_statistics = Some((snapshot.version, &projection));
    let frozen = generator.request(&session).prepare_for_test().projection;
    assert_eq!(generator.version(&session), 1);
    statistics.record(
        Kind::Wheel,
        Outcome::Cancelled,
        std::time::Duration::from_millis(8),
    );
    assert_eq!(generator.version(&session), 1);
    assert_eq!(
        &*generator.request(&session).prepare_for_test().projection,
        &*frozen
    );
    let refreshed = statistics.snapshot(54);
    let refreshed_projection = std::sync::Arc::new(refreshed.projection);
    session.interaction_statistics = Some((refreshed.version, &refreshed_projection));
    assert_eq!(generator.version(&session), 2);
    assert_ne!(
        &*generator.request(&session).prepare_for_test().projection,
        &*frozen
    );
    assert_eq!(
        INTERACTION_STATS_MODE
            .buffer_name(Path::new(INTERACTION_STATS_PATH))
            .as_deref(),
        Some("*interaction-stats*")
    );
    assert!(INTERACTION_STATS_MODE.derives_from(&ORG_MODE));
    assert!(!generator.opens_at_end());
}

#[test]
fn every_mode_is_registered_once_with_a_unique_name() {
    for (index, mode) in builtin_modes().iter().enumerate() {
        assert!(
            builtin_modes()[index + 1..]
                .iter()
                .all(|other| other.name != mode.name),
            "{mode:?}"
        );
        assert!(mode.derives_from(&FUNDAMENTAL_MODE), "{mode:?}");
    }
    for (_, mode) in native_rules() {
        assert!(builtin_modes().contains(mode), "{mode:?}");
    }
    // Modes reached by file loading or an entry factory are commands.
    for mode in &builtin_modes() {
        assert!(!mode.label.is_empty(), "{mode:?}");
        // Ordinary file modes and entry factories are interactive mode
        // commands; other generated buffers open through their own command.
        // A base that no file type picks, only other modes derive from
        // (`outline-mode`), may be no command.
        let base = !native_rules().any(|(_, picked)| std::ptr::eq(*picked, *mode))
            && builtin_modes().iter().any(|child| {
                child
                    .parent
                    .is_some_and(|parent| std::ptr::eq(parent, *mode))
            });
        if !(base && mode.doc.is_none()) {
            assert_eq!(
                mode.doc.is_some(),
                !mode.is_special() || mode.entries().is_some(),
                "{mode:?}"
            );
        }
    }
    let commands = || {
        crate::test_fixtures::CATALOG
            .mode_commands()
            .collect::<Vec<_>>()
    };
    assert!(commands().contains(&&ORG_MODE));
    assert!(commands().contains(&&DIRECTORY_MODE));
    assert!(!commands().contains(&&LOG_MODE));
}

/// The package files: the mode packages (`src/mode/packages.rs`) and their
/// descriptors (`src/mode.rs`); and in `pere-core`, the loader sources: the
/// mode interfaces with `MajorMode` (`mode.rs`, whose `Grammar` compares
/// grammar names), the package type (`mode/package.rs`), the catalog
/// (`mode/catalog.rs`), content detection (`mode/detection.rs`) and the rule
/// patterns the loader matches paths with (`rules.rs`, which reads
/// extensions), all held by `pere_core_names_no_mode_grammar_or_package` to
/// naming no mode at all; and `pere-syntax`'s package of the ancestor modes.
/// A package crate ([`PACKAGE_CRATES`]) is a package file throughout.
const PACKAGE_AND_CATALOG_SOURCES: &[&str] = &[
    "crates/pere-core/src/mode.rs",
    "crates/pere-core/src/mode/catalog.rs",
    "crates/pere-core/src/mode/detection.rs",
    "crates/pere-core/src/mode/package.rs",
    "crates/pere-core/src/rules.rs",
    "src/mode.rs",
    "src/mode/packages.rs",
    "src/mode/survey.rs",
    "crates/pere-syntax/src/prog.rs",
];

/// The source trees of the crates that hold a mode package and nothing
/// else, such as the language modes' crate.
const PACKAGE_CRATES: &[&str] = &[
    "crates/pere-lang/src/",
    "crates/pere-modes/src/",
    "crates/pere-sample-mode/src/",
];

/// The catalog's source, whose `Self::new` would build a catalog.
const CATALOG_SOURCE: &str = "crates/pere-core/src/mode/catalog.rs";

/// The `pere` binary's sources, outside the library: its entry point and the
/// package list it builds the application's catalog from.
const BINARY_SOURCES: &[&str] = &[
    "crates/pere-bin/src/main.rs",
    "crates/pere-bin/src/application_packages.rs",
];

/// The one place a package list may be read outside the binary: the test
/// fixture catalog, which includes the binary's list.
const PACKAGE_LIST_FILE: &str = "application_packages.rs";

/// Only the `pere` binary lists the packages. No production code in the
/// library, the package and catalog files included, holds a list of packages,
/// includes the binary's list, or builds a catalog of its own (by calling
/// `Catalog::new`, or through a default or built-in catalog); the library
/// receives the application's catalog from `peregrine::run`.
#[cfg_attr(
    pere_embed_test_corpus,
    ignore = "source scans require the build checkout"
)]
#[test]
fn only_the_binary_lists_the_packages() {
    let sources = crate::test_fixtures::sources();
    let (_, main) = sources
        .iter()
        .find(|(path, _)| *path == "crates/pere-bin/src/main.rs")
        .expect("the binary's entry point");
    assert!(
        main.contains(&format!("include!(\"{PACKAGE_LIST_FILE}\")")),
        "the binary lists no packages"
    );
    for (path, text) in sources {
        if BINARY_SOURCES.contains(path) || crate::test_fixtures::is_test_only_source(path) {
            continue;
        }
        if let Err(violation) = check_library_catalog(path, text) {
            panic!("{violation}");
        }
    }
}

/// The binary and fixture share the real package module and list, with no
/// per-package export or import surface to update when a package is added.
#[cfg_attr(
    pere_embed_test_corpus,
    ignore = "source scans require the build checkout"
)]
#[test]
fn package_list_uses_the_public_package_module() {
    let sources = crate::test_fixtures::sources();
    let source = |path: &str| sources.iter().find(|(name, _)| *name == path).unwrap().1;
    let binary = source(BINARY_SOURCES[0]);
    let fixture = source("src/test_fixtures.rs");
    let list = crate::test_fixtures::production_code(source(BINARY_SOURCES[1]));
    assert!(binary.contains("use pere_core::mode::{Catalog, ModePackage};"));
    assert!(binary.contains("use peregrine::mode::packages;"));
    assert!(binary.contains("include!(\"application_packages.rs\")"));
    assert!(fixture.contains("use crate::mode::packages;"));
    assert!(fixture.contains("include!(\"../crates/pere-bin/src/application_packages.rs\")"));
    let entry =
        regex::Regex::new(r"&(?:packages|pere_syntax::prog|pere_modes|pere_lang)::[A-Z][A-Z0-9_]*")
            .unwrap();
    assert!(entry.is_match(&list));
    assert!(
        entry
            .replace_all(&list, "")
            .chars()
            .all(|c| c.is_whitespace() || "&[],".contains(c))
    );
    let names = crate::test_fixtures::package_statics_in(include_str!("packages.rs"));
    assert!(package_export_topology(
        source("src/mode.rs"),
        source("src/mode/packages.rs"),
        &names
    ));
}

/// Check the actual module and its top-level public package declarations.
fn package_export_topology(mode: &str, packages: &str, names: &[&str]) -> bool {
    let mode = crate::test_fixtures::production_code(mode);
    let reexport = regex::Regex::new(r"(?s)\bpub\s+use\s+[^;]*\bpackages\b").unwrap();
    let package_reexport = regex::Regex::new(r"\bpub\s+use\b").unwrap();
    if !mode.lines().any(|line| line.trim() == "pub mod packages;")
        || reexport.is_match(&mode)
        || package_reexport.is_match(&crate::test_fixtures::production_code(packages))
    {
        return false;
    }
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&tree_sitter_rust::LANGUAGE.into())
        .unwrap();
    let tree = parser.parse(packages, None).unwrap();
    let root = tree.root_node();
    let mut cursor = root.walk();
    let declarations: Vec<_> = root
        .named_children(&mut cursor)
        .filter(|node| node.kind() == "static_item")
        .filter_map(|node| {
            let text = node.utf8_text(packages.as_bytes()).ok()?;
            text.starts_with("pub static ")
                .then(|| node.child_by_field_name("name"))?
                .and_then(|name| name.utf8_text(packages.as_bytes()).ok())
        })
        .collect();
    !names.is_empty() && names.iter().all(|name| declarations.contains(name))
}

#[test]
fn package_export_topology_rejects_restricted_exports() {
    let statics = "pub static ORG: ModePackage = PACKAGE; pub static LANG: ModePackage = PACKAGE;";
    let names = ["ORG", "LANG"];
    assert!(package_export_topology(
        "pub mod packages;",
        statics,
        &names
    ));
    for (mode, packages) in [
        (
            "mod inner; pub mod packages { pub use super::inner::{ORG, LANG}; }",
            statics,
        ),
        ("pub mod packages;\npub use packages::ORG;", statics),
        (
            "pub mod packages;",
            "mod inner { pub static ORG: ModePackage = PACKAGE; pub static LANG: ModePackage = PACKAGE; } pub use inner::{ORG, LANG};",
        ),
        (
            "pub mod packages;",
            "pub static ORG: ModePackage = PACKAGE; pub(crate) static LANG: ModePackage = PACKAGE;",
        ),
    ] {
        assert!(!package_export_topology(mode, packages, &names));
    }
}

/// The one way the production part of the library file at `path` builds or
/// lists the application's packages itself, if any.
fn check_library_catalog(path: &str, text: &str) -> Result<(), String> {
    let production = crate::test_fixtures::production_part(text);
    let reader = regex::Regex::new(
        r"\bPACKAGES\b|\b(?:static|const)\s+\w+\s*:\s*&(?:'static\s+)?\[\s*&(?:'static\s+)?ModePackage\b|\bCatalog::(?:default|BUILTIN)\b|\bCatalog::new\(|\bimpl\s+Default\s+for\s+(?:crate::mode::|mode::)?Catalog\b|application_packages\.rs",
    )
    .unwrap();
    // A type annotation on an array or slice initializer can span lines.
    // Parameters and fields have no `= [..]` initializer and are permitted.
    let list_literal = regex::Regex::new(
        r"(?s)\[\s*&(?:'static\s+)?(?:\w+::)*ModePackage\s*(?:;[^\]]+)?\]\s*=\s*&?\s*\[",
    )
    .unwrap();
    let self_new_list = regex::Regex::new(r"\bSelf::new\s*\(\s*&?\s*\[").unwrap();
    // Infer unannotated literals from the package statics declared by the
    // mode package owner, including qualified names and later list elements.
    let names = crate::test_fixtures::package_statics()
        .into_iter()
        .map(regex::escape)
        .collect::<Vec<_>>()
        .join("|");
    let package_literal = regex::Regex::new(&format!(
        r"(?s)\[[^\[\];]*&\s*(?:\w+::)*(?:{names})\b[^\[\];]*\]"
    ))
    .unwrap();
    let code = crate::test_fixtures::production_code(text);
    if list_literal.is_match(&code)
        || package_literal.is_match(&code)
        || (path == CATALOG_SOURCE && self_new_list.is_match(&code))
    {
        return Err(format!("lists the packages or builds a catalog: {path}"));
    }
    for (index, line) in production.lines().enumerate() {
        let line = line.trim();
        if line.starts_with("//") {
            continue;
        }
        // The constructor's own definition is not a call.
        if line.starts_with("pub const fn new(") {
            continue;
        }
        if reader.is_match(line) {
            return Err(format!(
                "lists the packages or builds a catalog: {path}:{}: {line}",
                index + 1
            ));
        }
    }
    Ok(())
}

#[test]
fn the_binary_list_guard_catches_each_kind_of_reader() {
    let check = |path: &str, line: &str| check_library_catalog(path, line).is_err();
    for line in [
        "pub(crate) static PACKAGES: &[&ModePackage] = &[&ORG, &BASE];",
        "static LIST: &[&'static ModePackage] = &[&ORG];",
        "let list: [&ModePackage; 1] = [&ORG];",
        "let list = [&ORG, &BASE];",
        "let list = &[&crate::mode::packages::ORG];",
        "const LIST: [ &pere_core::mode::ModePackage; 1 ] = [ &ORG ];",
        "let list: &[&ModePackage] = &[&ORG];",
        "let list: [\n &ModePackage; 1\n] = [\n &ORG\n];",
        "let catalog = Catalog::default();",
        "let catalog = pere_core::mode::Catalog::default();",
        "pub(crate) const BUILTIN: Self = Self::new(PACKAGES);",
        "let catalog = Catalog::BUILTIN;",
        "impl Default for Catalog {",
        "let catalog = pere_core::mode::Catalog::new(LIST);",
        "static LIST: &[&ModePackage] = include!(\"../application_packages.rs\");",
    ] {
        for path in ["src/mode.rs", "src/mode/packages.rs", "src/cli.rs"] {
            assert!(check(path, line), "missed in {path}: {line}");
        }
    }
    assert!(check(
        CATALOG_SOURCE,
        "const BUILTIN: Self = Self::new(&[&ORG]);"
    ));
    for line in [
        "pub const fn new(packages: &'static [&'static ModePackage]) -> Self {",
        "pub const fn claims_every_role(packages: &[&ModePackage]) -> bool {",
        "let catalog = Arc::new(catalog);",
        "// Catalog::default() is gone.",
        "for package in self.packages.iter() {",
    ] {
        assert!(!check(CATALOG_SOURCE, line), "flagged: {line}");
    }
}

/// Only the packages and the catalog know modes and file types. Outside
/// [`PACKAGE_AND_CATALOG_SOURCES`], no production code reads a path's
/// extension, names a file-type extension in a comparison, a match arm or
/// a glob, names a particular mode, by its static, by its qualified name
/// (a `"core/org-mode"` literal, a name built in place or looked up by a
/// literal) or by a mode-layer constant that stands for one, reads a
/// static mode list, a package or the package list, builds a catalog of
/// its own packages, or compares mode names or labels;
/// `ViewKind` stays gone. Code asks the session's catalog (its roles, its
/// modes, its globs) or a mode's capabilities instead. The exceptions are
/// exact: listing exclusions and the file picker's junk-file filter (file
/// filters, not modes),
/// the language names of code blocks, which are a block's language rather
/// than the buffer's mode, the mode-layer constants in
/// [`MODE_LAYER_NAMES`] and the literals in [`MODE_NAME_LITERALS`].
#[cfg_attr(
    pere_embed_test_corpus,
    ignore = "source scans require the build checkout"
)]
#[test]
fn only_packages_and_the_catalog_name_modes_or_file_types() {
    let sources = crate::test_fixtures::sources();
    assert!(sources.len() > 10, "found {}", sources.len());
    assert!(
        sources
            .iter()
            .any(|(path, _)| *path == "crates/pere-render/src/lib.rs")
    );
    for (path, text) in sources {
        // Test-only modules have no production code, and the packages and
        // the catalog are the one place that may name modes and file types.
        if PACKAGE_AND_CATALOG_SOURCES.contains(path)
            || PACKAGE_CRATES.iter().any(|root| path.starts_with(root))
            || BINARY_SOURCES.contains(path)
            || crate::test_fixtures::is_test_only_source(path)
        {
            continue;
        }
        if let Err(violation) = check_production_source(path, text) {
            panic!("{violation}");
        }
    }
}

#[test]
fn workspace_crate_sources_cannot_select_file_types_or_modes() {
    let path = "crates/pere-render/src/lib.rs";
    assert!(check_production_source(path, "let ext = path.extension();").is_err());
    assert!(check_production_source(path, "if mode == &ORG_MODE {").is_err());
}

#[test]
fn the_loader_guard_skips_only_registered_tui_test_suites() {
    let registered = "mod canvas;\n\n#[cfg(test)]\nmod tests;\n";
    let production = "mod canvas;\nmod tests;\n";
    let sources = |root| [("src/tui.rs", root)];
    assert!(is_tui_test_suite(
        "src/tui/tests/frame_focus.rs",
        &sources(registered)
    ));
    assert!(is_tui_test_suite("src/tui/tests.rs", &sources(registered)));
    // A production sibling of the suites is still scanned and caught.
    for sibling in [
        "src/tui/testsuite.rs",
        "src/tui/window.rs",
        "src/tests/x.rs",
    ] {
        assert!(!is_tui_test_suite(sibling, &sources(registered)));
        assert!(check_production_source(sibling, "if mode == &ORG_MODE {").is_err());
    }
    // Without the test-only registration the suites are production.
    assert!(!is_tui_test_suite(
        "src/tui/tests/frame_focus.rs",
        &sources(production)
    ));
    assert!(!is_tui_test_suite("src/tui/tests/frame_focus.rs", &[]));
}

/// Extensions a file type rule might name, besides the loader's own.
const COMMON_EXTENSIONS: &[&str] = &[
    "nix", "yaml", "yml", "sh", "bash", "zsh", "fish", "c", "h", "cc", "cpp", "hpp", "java", "kt",
    "rb", "lua", "html", "htm", "css", "scss", "xml", "tex", "csv", "tsv", "sql", "zig", "hs",
    "ml", "clj", "ex", "exs", "erl", "php", "swift", "scala", "dart", "jl", "ini", "cfg", "conf",
    "lock", "log", "pdf", "png", "svg", "rst", "adoc", "diff", "patch",
];

/// The mode-layer constants code outside the packages may name: the virtual
/// buffer paths and names the viewer opens. None stands for a mode.
const MODE_LAYER_NAMES: &[&str] = &[
    "HELP_PATH",
    "INTERACTION_STATS_PATH",
    "LAUNCHER_NAME",
    "LOG_PATH",
    "SELECTIONS_PATH",
    "STDIN_NAME",
];

/// Qualified mode-name literals code outside the packages may spell, each
/// as (file, literal, reason). Test code is skipped as a whole; the extension
/// manifest resolves the parent name its manifest declares through
/// `Catalog::mode_named` with no literal, so it needs no entry.
const MODE_NAME_LITERALS: &[(&str, &str, &str)] = &[
    (
        "src/directory/query.rs",
        r#""core/directory-mode""#,
        "the directory listing's candidate producer identity, a key that selects no mode",
    ),
    (
        "src/tui/selection.rs",
        r#""core/picker-mode""#,
        "the picker's candidate producer identity, a key that selects no mode",
    ),
];

/// The one violation of the package rule in `text`, the production part
/// of the file at `path`, if any.
fn check_production_source(path: &str, text: &str) -> Result<(), String> {
    let production = crate::test_fixtures::production_part(text);
    // A static mode list, a package, the package list or a role, by name;
    // or a catalog built from packages named here, or a default one.
    let package_list = regex::Regex::new(
        r"\b(?:PACKAGES|ModePackage)\b|\bmode::(?:MODES|packages?|Role|Roles)\b|\bCatalog::(?:new\(|default\b|BUILTIN\b)",
    )
    .unwrap();
    // A mode-layer constant, qualified or imported, such as an alias that
    // stands for a mode under another name.
    let mode_constant = regex::Regex::new(r"\bmode::([A-Z][A-Z0-9_]*)\b").unwrap();
    let mode_imports = regex::Regex::new(r"(?s)\bmode::\{([^}]*)\}").unwrap();
    // A mode named by its qualified name: a `"<namespace>/<name>-mode"`
    // literal, a mode name built in place, or any literal looked up by name.
    let mode_name = regex::Regex::new(
        r#""[a-z][a-z0-9-]*(?:/[a-z0-9-]+)*/[a-z0-9-]+-mode"|\bcore\(\s*"[a-z0-9-]+-mode"\s*\)|\bmode_named\(\s*""#,
    )
    .unwrap();
    let constant = regex::Regex::new(r"\b[A-Z][A-Z0-9_]+\b").unwrap();
    for imports in mode_imports.captures_iter(&production) {
        if let Some(name) = constant
            .find_iter(&imports[1])
            .map(|name| name.as_str())
            .find(|name| !MODE_LAYER_NAMES.contains(name))
        {
            return Err(format!("imports a mode-layer constant: {path}: {name}"));
        }
    }
    let extensions: Vec<_> = native_rules()
        .filter_map(|(pattern, _)| match pattern {
            Pattern::Extension(extension) => Some(regex::escape(extension)),
            _ => None,
        })
        .chain(COMMON_EXTENSIONS.iter().map(|name| (*name).to_owned()))
        .collect();
    let extension = format!(r"(?:{})", extensions.join("|"));
    // A string that is an extension, with or without its dot: in a
    // comparison, as a match arm or alternative, or as a suffix test.
    let bare = format!(r#""\.?{extension}""#);
    let file_type = regex::Regex::new(&format!(
        r"(?:==|!=)\s*{bare}|{bare}\)*\s*(?:==|!=|=>|\|)|\|\s*{bare}|matches!\(.*{bare}|(?:ends_with|strip_suffix|eq_ignore_ascii_case)\(\s*{bare}"
    ))
    .unwrap();
    // Any dotted suffix in a suffix test, and any extension glob.
    let suffix =
        regex::Regex::new(r#"(?:ends_with|strip_suffix)\(\s*"\.\w+"|"!?\*\.\w+"|--glob=\*\."#)
            .unwrap();
    let reads_extension = regex::Regex::new(r"(?:\.|::)extension\b").unwrap();
    let named_mode = regex::Regex::new(r"\b[A-Z][A-Z_]*_MODE\b").unwrap();
    // `.name` or `.label` on either side of a comparison, or matched.
    let field = r"[\w.&*()]*\.(?:name|label)\b";
    let compares_names = regex::Regex::new(&format!(
        r"\.(?:name|label)\s*(?:==|!=)|(?:==|!=)\s*{field}|matches!\(\s*{field}"
    ))
    .unwrap();
    // Exact exceptions: (file, function, what it may do there).
    let in_function = |name: &str| function_lines(&production, name);
    let junk_filter = if path == "src/tui/file_picker.rs" {
        in_function("known_junk")
    } else {
        0..0
    };
    let listing_exclusion = if path == "src/paths.rs" {
        [
            in_function("excluded_listing_path"),
            in_function("is_binary"),
        ]
    } else {
        [0..0, 0..0]
    };
    let block_languages = if path == "src/render/code.rs" {
        in_function("syntax_extension")
    } else {
        0..0
    };
    const MARKDOWN_BLOCK: &str =
        r#"markdown: syntax_language.is_some_and(|lang| matches!(lang, "md" | "markdown")),"#;
    for (index, line) in production.lines().enumerate() {
        let line = line.trim();
        if line.starts_with("//") {
            continue;
        }
        let at = |what: &str| format!("{what}: {path}:{}: {line}", index + 1);
        if line.contains("ViewKind") {
            return Err(at("names ViewKind"));
        }
        if named_mode.is_match(line) {
            return Err(at("names a mode"));
        }
        if mode_name.find_iter(line).any(|found| {
            !MODE_NAME_LITERALS
                .iter()
                .any(|(file, literal, _)| *file == path && found.as_str() == *literal)
        }) {
            return Err(at("names a mode by its qualified name"));
        }
        if package_list.is_match(line) {
            return Err(at("reads a mode list or package"));
        }
        if mode_constant
            .captures_iter(line)
            .any(|name| !MODE_LAYER_NAMES.contains(&&name[1]))
        {
            return Err(at("names a mode-layer constant"));
        }
        if compares_names.is_match(line) {
            return Err(at("compares mode names"));
        }
        if reads_extension.is_match(line)
            && !junk_filter.contains(&index)
            && !listing_exclusion.iter().any(|range| range.contains(&index))
        {
            return Err(at("reads an extension"));
        }
        let block_language = block_languages.contains(&index)
            || path == "src/render/code.rs" && line == MARKDOWN_BLOCK;
        // A LaTeX command name can coincide with a filename extension.
        // This exact mathematical symbol mapping does not select a mode.
        let math_symbol = path == "src/latex.rs" && line == "\"nu\" => \"ν\",";
        if (file_type.is_match(line) || suffix.is_match(line)) && !block_language && !math_symbol {
            return Err(at("names a file type"));
        }
    }
    Ok(())
}

/// The zero-based lines of the function `name` in `source`, from its
/// signature to the closing brace at the signature's indentation.
fn function_lines(source: &str, name: &str) -> std::ops::Range<usize> {
    let lines: Vec<_> = source.lines().collect();
    let signature = format!("fn {name}(");
    let Some(start) = lines.iter().position(|line| line.contains(&signature)) else {
        return 0..0;
    };
    let indent = lines[start].len() - lines[start].trim_start().len();
    let end = lines[start..]
        .iter()
        .position(|line| line.len() - line.trim_start().len() == indent && line.trim() == "}")
        .map_or(lines.len(), |offset| start + offset + 1);
    start..end
}

#[test]
fn the_loader_guard_catches_each_kind_of_violation() {
    let check = |path: &str, line: &str| check_production_source(path, line).is_err();
    for line in [
        "let kind = ViewKind::of(path);",
        "if mode == &ORG_MODE {",
        "if mode.name == \"org-mode\" {",
        "if \"org-mode\" == mode.name {",
        "if matches!(mode.name, \"org-mode\") {",
        "if mode.label != \"Org\" {",
        "let found = path.extension();",
        "let found = path.to_str().and_then(Path::extension);",
        "Some(\"nix\") => true,",
        "\"yaml\" | \"yml\" => true,",
        "if extension == \"org\" {",
        "if name.ends_with(\".weird\") {",
        "let glob = \"*.org\";",
        // Static mode lists, packages and the aliases that stood for a mode.
        "for mode in crate::mode::MODES {",
        "let catalog = pere_core::mode::Catalog::new(crate::mode::PACKAGES);",
        "let catalog = pere_core::mode::Catalog::default();",
        "let catalog = pere_core::mode::Catalog::BUILTIN;",
        "let catalog = Catalog::new(&[&LANG]);",
        "fn register(package: &ModePackage) {}",
        "let viewer = crate::mode::packages::VIEWER;",
        "let launcher = mode::Role::Launcher;",
        "const OPEN: Command = Command::SetMajorMode(crate::mode::DIRECTORY_LISTING);",
        "let glob = crate::mode::ORG_FILE_GLOB;",
        "use crate::mode::{MajorMode, DIRECTORY_LISTING};",
        "use crate::{\n    mode::{\n        Catalog,\n        DIRECTORY_LISTING,\n    },\n};",
        // A specific mode spelled by its qualified name.
        "let org = catalog.mode_named(\"core/org-mode\");",
        "let org = catalog.mode_named(\"org-mode\");",
        "let ext = catalog.mode_named(\"acme/tools/widget-mode\");",
        "const ORG: &str = \"core/org-mode\";",
        "let name = Name::core(\"org-mode\");",
        "if mode.name == core(\"org-mode\") {",
    ] {
        assert!(check("src/cli.rs", line), "missed: {line}");
    }
    // The catalog, the mode-layer names and terminal modes are fine.
    for line in [
        "let mode = nav.registry.modes.launcher();",
        "let path = crate::mode::HELP_PATH;",
        "use crate::mode::{Catalog, MajorMode, STDIN_NAME};",
        "MODES.enter(output, &mut tty)",
        "let parent = catalog.mode_named(&name);",
    ] {
        assert!(!check("src/cli.rs", line), "flagged: {line}");
    }
    // The allowed literals are exact: their file, their spelling.
    let producer = "producer: \"core/directory-mode\",";
    assert!(!check("src/directory/query.rs", producer));
    assert!(check("src/cli.rs", producer));
    assert!(check(
        "src/directory/query.rs",
        "producer: \"core/org-mode\","
    ));
    // The exceptions are exact.
    assert!(check("src/paths.rs", "let found = path.extension();"));
    for name in ["excluded_listing_path", "is_binary"] {
        let source =
            format!("fn {name}(path: &Path) -> bool {{\n    path.extension().is_some()\n}}");
        assert!(!check("src/paths.rs", &source));
    }
    assert!(check(
        "src/tui/file_picker.rs",
        "let found = path.extension();"
    ));
    assert!(!check(
        "src/tui/file_picker.rs",
        "fn known_junk(path: &Path) -> bool {\n    path.extension().is_some()\n}"
    ));
    assert!(check("src/render/code.rs", "\"md\" => true,"));
    assert!(!check(
        "src/render/code.rs",
        "fn syntax_extension(language: &str) -> &str {\n    match language {\n        \"md\" => \"md\",\n    }\n}"
    ));
    assert!(check(
        "src/other.rs",
        "&& matches!(w.text(node), b\"zip\" | b\"str\")"
    ));
    assert!(check(
        "src/ts_highlight/python.rs",
        "if matches!(extension, \"rs\") {"
    ));
    assert!(!check("src/cli.rs", "let label = format!(\"x\");"));
}

#[test]
fn file_type_icons_are_shared_by_listings_and_modes() {
    let cases = [
        ("main.go", &GO_MODE),
        ("go.mod", &GO_MODULE_MODE),
        ("go.sum", &GO_MODULE_MODE),
        ("flake.nix", &NIX_MODE),
        ("Makefile", &MAKEFILE_MODE),
        ("guide.md", &MARKDOWN_MODE),
        ("flake.lock", &LOCK_MODE),
        (".lock", &LOCK_MODE),
        ("LICENSE.md", &MARKDOWN_MODE),
        ("LICENSE.txt", &TEXT_MODE),
        ("LICENSE", &LICENSE_MODE),
        ("script.sh", &BASH_MODE),
        ("file.c", &C_MODE),
        ("file.cpp", &CPP_MODE),
        ("config.toml", &TOML_MODE),
        ("data.json", &JSON_MODE),
        ("file.py", &PYTHON_MODE),
        ("photo.png", &IMAGE_MODE),
        ("bundle.zip", &ARCHIVE_MODE),
        ("paper.pdf", &PDF_MODE),
        ("Dockerfile", &DOCKERFILE_MODE),
        ("style.css", &CSS_MODE),
        ("index.html", &HTML_MODE),
    ];
    for (name, expected) in cases {
        let path = Path::new(name);
        let mode = mode_for_content(path, b"ordinary text\n");
        assert_eq!(mode, expected, "{name}");
        let icon = expected.icon();
        let listing = listing_icon(path, false);
        assert_eq!(
            (listing.glyph, listing.face),
            (icon.glyph, icon.listing),
            "{name}"
        );
    }
    for mode in builtin_modes() {
        assert_eq!(
            unicode_width::UnicodeWidthStr::width(mode.icon().glyph),
            1,
            "{mode:?}"
        );
    }
    assert_eq!(mode_for(Path::new("unknown.ext")), &FUNDAMENTAL_MODE);
}

/// Each mode's `M-.` backend selection, as `name: backend backend …`.
fn xref_selection() -> String {
    builtin_modes()
        .iter()
        .map(|mode| {
            let backends: Vec<&str> = crate::xref::backends(mode)
                .map(|backend| backend.name().local)
                .collect();
            format!("{}: {}", mode.name.local, backends.join(" "))
                .trim_end()
                .to_owned()
                + "\n"
        })
        .collect()
}

/// The `M-.` backends each built-in mode gets. Where an outline comes from
/// must not change this: the tags, locals and ctags backends ask the mode's
/// grammar, never its `Symbols`.
#[test]
fn xref_backend_selection_is_pinned_per_mode() {
    let expected = concat!(
        "outline-mode: xref-ctags\n",
        "org-mode:\n",
        "markdown-mode:\n",
        "fundamental-mode: xref-ctags\n",
        "text-mode: xref-ctags\n",
        "prog-mode: xref-ctags\n",
        "nix-mode: xref-ctags\n",
        "makefile-mode: xref-ctags\n",
        "lock-mode: xref-ctags\n",
        "license-mode: xref-ctags\n",
        "image-mode: xref-ctags\n",
        "archive-mode: xref-ctags\n",
        "pdf-mode: xref-ctags\n",
        "dockerfile-mode: xref-ctags\n",
        "css-mode: xref-ctags\n",
        "html-mode: xref-ctags\n",
        "cpp-mode: xref-ctags\n",
        "yaml-mode: xref-ctags\n",
        "conf-mode: xref-ctags\n",
        "xml-mode: xref-ctags\n",
        "perl-mode: xref-ctags\n",
        "ruby-mode: xref-ctags\n",
        "lua-mode: xref-ctags\n",
        "php-mode: xref-ctags\n",
        "java-mode: xref-ctags\n",
        "csharp-mode: xref-ctags\n",
        "elixir-mode: xref-ctags\n",
        "heex-mode: xref-ctags\n",
        "tcl-mode: xref-ctags\n",
        "singular-mode: xref-ctags\n",
        "awk-mode: xref-ctags\n",
        "scheme-mode: xref-ctags\n",
        "lisp-mode: xref-ctags\n",
        "cmake-mode: xref-ctags\n",
        "fortran-mode: xref-ctags\n",
        "f90-mode: xref-ctags\n",
        "pascal-mode: xref-ctags\n",
        "asm-mode: xref-ctags\n",
        "diff-mode: xref-ctags\n",
        "rst-mode: xref-ctags\n",
        "bat-mode: xref-ctags\n",
        "bibtex-mode: xref-ctags\n",
        "nroff-mode: xref-ctags\n",
        "vhdl-mode: xref-ctags\n",
        "verilog-mode: xref-ctags\n",
        "zig-mode: xref-ctags\n",
        "kotlin-mode: xref-ctags\n",
        "swift-mode: xref-ctags\n",
        "scala-mode: xref-ctags\n",
        "dart-mode: xref-ctags\n",
        "julia-mode: xref-ctags\n",
        "ocaml-mode: xref-ctags\n",
        "fsharp-mode: xref-ctags\n",
        "erlang-mode: xref-ctags\n",
        "clojure-mode: xref-ctags\n",
        "elm-mode: xref-ctags\n",
        "nim-mode: xref-ctags\n",
        "crystal-mode: xref-ctags\n",
        "r-mode: xref-ctags\n",
        "groovy-mode: xref-ctags\n",
        "terraform-mode: xref-ctags\n",
        "protobuf-mode: xref-ctags\n",
        "graphql-mode: xref-ctags\n",
        "solidity-mode: xref-ctags\n",
        "svelte-mode: xref-ctags\n",
        "vue-mode: xref-ctags\n",
        "powershell-mode: xref-ctags\n",
        "fish-mode: xref-ctags\n",
        "typst-mode: xref-ctags\n",
        "sass-mode: xref-ctags\n",
        "coffee-mode: xref-ctags\n",
        "d-mode: xref-ctags\n",
        "puppet-mode: xref-ctags\n",
        "racket-mode: xref-ctags\n",
        "glsl-mode: xref-ctags\n",
        "wgsl-mode: xref-ctags\n",
        "jsonnet-mode: xref-ctags\n",
        "odin-mode: xref-ctags\n",
        "starlark-mode: xref-ctags\n",
        "rust-mode: xref-locals xref-lsp xref-dumb-jump\n",
        "python-mode: xref-locals xref-dumb-jump\n",
        "js-mode: xref-locals xref-dumb-jump\n",
        "js-module-mode: xref-locals xref-dumb-jump\n",
        "typescript-mode: xref-locals xref-dumb-jump\n",
        "tsx-mode: xref-locals xref-dumb-jump\n",
        "go-mode: xref-locals xref-dumb-jump\n",
        "c-mode: xref-locals xref-dumb-jump\n",
        "bash-mode: xref-locals xref-dumb-jump\n",
        "sql-mode: xref-dumb-jump\n",
        "haskell-mode: xref-dumb-jump\n",
        "lean-mode: xref-locals xref-dumb-jump\n",
        "nushell-mode: xref-locals xref-dumb-jump\n",
        "latex-mode: xref-dumb-jump\n",
        "json-mode:\n",
        "toml-mode:\n",
        "emacs-lisp-mode: xref-locals xref-dumb-jump\n",
        "go-module-mode: xref-ctags\n",
        "cython-mode: xref-ctags\n",
        "snakemake-mode: xref-ctags\n",
        "xonsh-mode: xref-ctags\n",
        "files-mode:\n",
        "directory-mode:\n",
        "special-mode: xref-ctags\n",
        "git-show-mode: xref-ctags\n",
        "log-mode:\n",
        "help-mode:\n",
        "selections-mode:\n",
        "interaction-stats-mode:\n",
        "inspection-mode:\n",
        "tally-mode:\n",
    );
    assert_eq!(xref_selection(), expected);
}

/// The grammar capability alone enables the tree-sitter definition
/// backends and suppresses ctags; a mode whose outline has no grammar
/// handle keeps them.
#[test]
fn grammar_is_reachable_without_symbols() {
    static GRAMMAR_ONLY: MajorMode = MajorMode {
        name: Name::core("grammar-only-mode"),
        grammar: Some(&RUST_GRAMMAR),
        parent: Some(&PROG_MODE),
        capabilities: pere_core::capabilities![
            pere_syntax::tags::TagsGrammar => &RUST_TAGS,
            pere_syntax::locals::LocalsGrammar => &RUST_LOCALS,
        ],
        ..MajorMode::BASE
    };
    static OUTLINE_WITHOUT_GRAMMAR: MajorMode = MajorMode {
        name: Name::core("outline-without-grammar-mode"),
        parent: Some(&PROG_MODE),
        capabilities: pere_core::capabilities![
            dyn pere_syntax::outline::Symbols => &pere_lang::modes::RUST_OUTLINE,
            pere_syntax::tags::TagsGrammar => &RUST_TAGS,
            pere_syntax::locals::LocalsGrammar => &RUST_LOCALS,
        ],
        ..MajorMode::BASE
    };
    assert!(GRAMMAR_ONLY.symbols().is_none());
    assert!(GRAMMAR_ONLY.tags().is_some() && GRAMMAR_ONLY.locals().is_some());
    let applies = |mode: &'static MajorMode, name: &str| {
        crate::xref::backends(mode).any(|backend| backend.name().local == name)
    };
    assert!(!applies(&GRAMMAR_ONLY, "xref-ctags"));
    assert!(applies(&GRAMMAR_ONLY, "xref-locals"));
    assert!(OUTLINE_WITHOUT_GRAMMAR.grammar().is_none());
    assert!(OUTLINE_WITHOUT_GRAMMAR.tags().is_none());
    assert!(applies(&OUTLINE_WITHOUT_GRAMMAR, "xref-ctags"));
}

/// A built-in grammar's name is the one its generated parser records, when
/// it records one, so an extension names it the way the grammar does.
#[test]
fn grammar_names_match_the_parsers_own() {
    let mut seen = Vec::new();
    for mode in builtin_modes() {
        let Some(grammar) = mode.grammar() else {
            continue;
        };
        if let Some(own) = grammar.language().name() {
            assert_eq!(grammar.name, own, "{}", mode.name.local);
        }
        seen.push(grammar.name);
    }
    assert!(seen.contains(&"rust"));
}

#[test]
fn grammar_identity_includes_the_language() {
    let rust = Grammar::new("shared", || tree_sitter_rust::LANGUAGE.into());
    let same = Grammar::new("shared", || tree_sitter_rust::LANGUAGE.into());
    let python = Grammar::new("shared", || tree_sitter_python::LANGUAGE.into());
    let renamed = Grammar::new("other", || tree_sitter_rust::LANGUAGE.into());
    assert!(rust == same);
    assert!(rust != python);
    assert!(rust != renamed);
}

#[test]
fn stdin_names_round_trip_through_a_registered_mode() {
    use crate::tui::keymap::registry::{DerivedMode, registered_catalog};
    let (catalog, registered) = registered_catalog(DerivedMode::of(&ORG_MODE));
    let dir = Path::new("/stdin-directory");
    let path = catalog.stdin_path(dir, registered);
    assert_eq!(path, dir.join(format!("{STDIN_NAME}.derived")));
    assert_eq!(catalog.mode_for(&path), registered);
    // Built-in naming is unchanged under the session catalog.
    assert_eq!(
        catalog.mode_for(&catalog.stdin_path(dir, &ORG_MODE)),
        &ORG_MODE
    );
}

#[test]
fn nested_backup_suffixes_retry_only_once() {
    for name in ["x.unknown~~~~", "x.unknown.1.2.orig.~2~"] {
        let mut visits = 0;
        let mode = crate::test_fixtures::CATALOG
            .mode_by_name_counted(Path::new(name), &mut || visits += 1);
        assert_eq!(mode, &FUNDAMENTAL_MODE, "{name}");
        assert_eq!(visits, 2, "{name}");
    }
}

#[test]
fn guard_scans_after_test_modules() {
    for module in [
        "#[cfg(test)]\nmod tests;",
        "#[cfg(test)]\nmod tests { fn nested() { let s = \"}\"; } }",
    ] {
        let source = format!("{module}\nif mode == &ORG_MODE {{ }}\n");
        assert!(check_production_source("src/example.rs", &source).is_err());
        let production = crate::test_fixtures::production_part(&source);
        assert!(!production.contains("nested"));
        assert!(production.contains("ORG_MODE"));
    }
}

#[test]
fn org_projection_modes_register_the_prepared_block_scanner() {
    let expected = ORG_MODE.get::<dyn PreparedBlocks>().unwrap();
    let mut saw_directory = false;
    for mode in crate::test_fixtures::CATALOG.modes() {
        let Some(document) = mode.get::<dyn Document>() else {
            continue;
        };
        if document.org_source() || document.markdown_dialect() {
            let blocks = mode
                .get::<dyn PreparedBlocks>()
                .expect("Org projection needs blocks");
            assert!(std::ptr::eq(blocks, expected), "{mode:?}");
            saw_directory |= std::ptr::eq(mode, &DIRECTORY_MODE);
        }
    }
    assert!(saw_directory, "directory mode must be checked");
}

#[test]
fn org_projection_modes_register_the_org_elements() {
    let org = ORG_MODE.get::<dyn Document>().unwrap();
    let markdown = MARKDOWN_MODE.get::<dyn Document>().unwrap();
    let expected = ORG_MODE.get::<dyn Elements>().unwrap();
    let mut saw_markdown = false;
    for mode in crate::test_fixtures::CATALOG.modes() {
        let Some(document) = mode.get::<dyn Document>() else {
            continue;
        };
        if (std::ptr::eq(document, org) || std::ptr::eq(document, markdown))
            && !std::ptr::eq(mode, &DIRECTORY_MODE)
        {
            let elements = mode
                .get::<dyn Elements>()
                .expect("Org projection needs elements");
            assert!(std::ptr::eq(elements, expected), "{mode:?}");
            saw_markdown |= std::ptr::eq(mode, &MARKDOWN_MODE);
        }
    }
    assert!(saw_markdown);
    assert!(DIRECTORY_MODE.get::<dyn Elements>().is_none());
}

#[test]
fn no_mode_lists_a_capability_twice() {
    for mode in crate::test_fixtures::CATALOG.modes() {
        for (index, entry) in mode.capabilities.iter().enumerate() {
            assert!(
                !mode.capabilities[..index]
                    .iter()
                    .any(|earlier| earlier.same_key(entry)),
                "{mode:?} lists capability {index} twice"
            );
        }
    }
}

/// The loader's `session_buffer` flag, which core reads, says the same as
/// the `dyn Special` capability the viewer reads.
#[test]
fn session_buffers_are_the_modes_with_a_special_capability() {
    for mode in crate::test_fixtures::CATALOG.modes() {
        assert_eq!(mode.is_session_buffer(), mode.is_special(), "{mode:?}");
    }
}

/// The extensions listings hid before the packages owned the list; the
/// packages' declarations must hide exactly these.
const PINNED_HIDDEN: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "webp", "bmp", "ico", "tif", "tiff", "psd", "heic", "avif", "mp3",
    "wav", "flac", "ogg", "m4a", "mp4", "mkv", "mov", "avi", "webm", "gz", "tgz", "bz2", "xz",
    "zst", "lz4", "zip", "7z", "rar", "tar", "jar", "war", "ttf", "otf", "woff", "woff2", "eot",
    "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "odt", "exe", "dll", "so", "dylib", "a",
    "o", "obj", "class", "pyc", "pyo", "elc", "beam", "wasm", "bin", "dat", "db", "sqlite",
    "sqlite3", "iso", "dmg",
];

#[test]
fn listing_hides_exactly_the_pinned_extensions_in_any_case() {
    for extension in PINNED_HIDDEN {
        for name in [
            format!("x.{extension}"),
            format!("X.{}", extension.to_uppercase()),
        ] {
            assert!(excluded_listing_path(Path::new(&name)), "{name}");
        }
    }
    let mut declared: Vec<_> = hidden_extensions().to_vec();
    let mut pinned = PINNED_HIDDEN.to_vec();
    declared.sort_unstable();
    pinned.sort_unstable();
    assert_eq!(declared, pinned);
    for shown in [
        "a.svg", "a.rs", "a.org", "a.md", "a.txt", "a.toml", "Makefile", "a",
    ] {
        assert!(!excluded_listing_path(Path::new(shown)), "{shown}");
    }
}

#[test]
fn run_installs_listing_visibility_before_any_command_dispatch() {
    // Every command is reached through `run`; a listing before the install
    // would panic in a non-test build, where no fixture catalog stands in.
    let source = include_str!("../lib.rs");
    let body = &source[source.find("pub fn run(").expect("run")..];
    let install = body.find("install_listing_visibility").expect("install");
    let dispatch = body.find("cli::run(").expect("dispatch");
    assert!(install < dispatch);
}
