use super::{
    Cli, OutputChoice, OutputStyle, initial_target, normalize_file_locations, output_style,
};
use crate::render::Decorations;
use clap::{Command, CommandFactory, Parser};

#[cfg(target_os = "linux")]
#[test]
fn non_tui_commands_never_start_listener_detect_wait_or_change_affinity() {
    const CASE: &str = "PERE_TEST_NON_TUI_ARGUMENTS";
    if let Ok(arguments) = std::env::var(CASE) {
        let _audit = crate::startup_audit::forbid();
        let arguments: Vec<String> = serde_json::from_str(&arguments).unwrap();
        super::run_arguments(
            arguments.into_iter().map(Into::into).collect(),
            crate::BuildIdentity::DEV,
            crate::test_fixtures::CATALOG.clone(),
        );
        return;
    }
    use std::{
        io::Write,
        process::{Command, Stdio},
    };
    let fixture = crate::test_fixtures::FixtureDir::new(&[
        ("host.org", br#"* Members
#+BEGIN: pere-query :scope "." :entries files :query "(contains GROUPS \"C14\")" :format table :columns "@title,CARD_ID"
stale stored row
#+END:
"#),
        ("member.org", b"#+title: Current member\n* COMMENT meta\n:PROPERTIES:\n:CARD_ID: C22\n:GROUPS: C14\n:END:\n* Content\n"),
        ("plain.org", b"* Alpha\nPlain body\n"),
    ]);
    let repository = fixture.path().to_owned();
    crate::worker::WorkerJob::spawn("Non-TUI CLI fixture", move |permit| {
        for arguments in [&["init", "--quiet"][..], &["add", "--", "plain.org"][..]] {
            let output = permit
                .run(
                    crate::worker::git_command()
                        .current_dir(&repository)
                        .args(arguments),
                    std::time::Duration::from_secs(5),
                    1024 * 1024,
                )
                .map_err(|error| error.to_string())?;
            if !output.success() {
                return Err("could not prepare isolated Git fixture".into());
            }
        }
        Ok(())
    })
    .wait_result()
    .unwrap();
    let plain = fixture
        .path()
        .join("plain.org")
        .to_string_lossy()
        .into_owned();
    let host = fixture
        .path()
        .join("host.org")
        .to_string_lossy()
        .into_owned();
    let cases = [
        vec!["pere", &plain],
        vec!["pere", &plain, "--print"],
        vec!["pere", &plain, "--plain"],
        vec!["pere", &plain, "--pretty"],
        vec!["pere", "peek", "Alpha", &plain],
        vec!["pere", &host, "--print", "--plain"],
        vec!["pere", "fix-org-links", "--dry-run", &plain],
        vec!["pere", "--stdin", "--plain"],
    ];
    for mode in ["off", "on"] {
        for arguments in &cases {
            let mut child = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "cli::tests::non_tui_commands_never_start_listener_detect_wait_or_change_affinity", "--nocapture"])
                .env(CASE, serde_json::to_string(arguments).unwrap())
                .current_dir(fixture.path())
                .env("PERE_UI_ACTIVE_WAIT", mode)
                .env("PERE_UI_WAIT_HINT", "0x00")
                .env_remove("PERE_WORKER_AFFINITY")
                .env("XDG_CONFIG_HOME", fixture.path().join("config"))
                .env("XDG_STATE_HOME", fixture.path().join("state"))
                .env("XDG_DATA_HOME", fixture.path().join("data"))
                .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped())
                .spawn().unwrap();
            let mut input = child.stdin.take().unwrap();
            if arguments.contains(&"--stdin") {
                input.write_all(b"* Piped\nPipe body\n").unwrap();
            }
            drop(input);
            let output = child.wait_with_output().unwrap();
            assert!(
                output.status.success(),
                "{mode} {arguments:?}: {:?} {}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            );
            if arguments.contains(&host.as_str()) {
                assert!(String::from_utf8_lossy(&output.stdout).contains("Current member"));
            }
        }
    }
}

#[test]
fn diagnostic_writer_preserves_multiline_layout_and_neutralizes_controls() {
    let mut output = Vec::new();
    super::write_diagnostic(
        &mut output,
        format_args!(
            "nested: \x1b]0;title\x07\nAlready replaced:\n\tα.org\r\nUntouched:\n\tβ\r.org \u{009b}2J \u{202e}end\n"
        ),
    )
    .unwrap();
    assert_eq!(
        String::from_utf8(output).unwrap(),
        "nested: ?]0;title?\nAlready replaced:\n\tα.org\r\nUntouched:\n\tβ?.org ??2J \u{fffd}end\n"
    );
}

#[test]
fn directory_snapshot_error_uses_the_diagnostic_writer() {
    let root = tempfile::tempdir().unwrap();
    let directory = root.path().join("directory-\x1b]0;title\x07");
    std::fs::create_dir(&directory).unwrap();
    let error = crate::worker::WorkerJob::spawn("Directory diagnostic fixture", move |permit| {
        crate::loading::read_file_snapshot(&directory, permit)
            .map(|_| ())
            .map_err(|error| error.to_string())
    })
    .wait_result()
    .unwrap_err();
    assert!(error.contains("target is a directory"));
    assert!(error.contains('\x1b') && error.contains('\x07'));
    let mut output = Vec::new();
    super::write_diagnostic(&mut output, format_args!("{error}\n")).unwrap();
    assert!(!output.contains(&0x1b) && !output.contains(&0x07));
    assert!(
        String::from_utf8(output)
            .unwrap()
            .contains("directory-?]0;title?")
    );
}

fn help_text(mut command: Command, width: usize, long: bool) -> String {
    let mut output = Vec::new();
    command = command.term_width(width).color(clap::ColorChoice::Never);
    if long {
        command.write_long_help(&mut output).unwrap();
    } else {
        command.write_help(&mut output).unwrap();
    }
    pere_text::strip_ansi(&String::from_utf8(output).unwrap())
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
fn cli_help_groups_options_and_displays_commands_at_desktop_and_phone_widths() {
    for width in [100, 54] {
        for long in [false, true] {
            let help = help_text(
                super::cli_command(Some(crate::BuildIdentity::DEV)),
                width,
                long,
            );
            for command in [
                "pere peek TARGET [FILE] [OPTIONS]",
                "pere pick [DIR] [OPTIONS]",
                "pere fix-org-links [OPTIONS] [PATH...]",
                "pere tmux-pick [OPTIONS]",
                "pere zoxide [OPTIONS] [QUERY...]",
                "Use pere peek --help, pere pick --help, pere zoxide --help, pere tmux-pick --help or pere fix-org-links --help",
                "Use ./peek, ./pick, ./zoxide, ./tmux-pick or ./fix-org-links",
            ] {
                assert!(
                    help.contains(command),
                    "width={width}: missing {command:?}\n{help}"
                );
            }
            let headings = [
                "Output:",
                "Navigation:",
                "Layout:",
                "Standard input:",
                "Internal / developer:",
            ];
            let positions: Vec<_> = headings
                .iter()
                .map(|heading| {
                    help.find(heading)
                        .unwrap_or_else(|| panic!("missing {heading}\n{help}"))
                })
                .collect();
            assert!(positions.windows(2).all(|pair| pair[0] < pair[1]), "{help}");
            assert!(help.find("Commands:").unwrap() < positions[0], "{help}");
            let internal = positions[4];
            for option in ["--source-context", "--bench", "--frontend-fd"] {
                assert!(
                    help.find(option)
                        .is_some_and(|position| position > internal),
                    "{option} should follow the internal heading\n{help}"
                );
            }
        }
    }
}

#[test]
fn subcommand_help_uses_its_invocation_and_keeps_shared_options() {
    for width in [100, 54] {
        for long in [false, true] {
            let pick = help_text(super::PickCli::command(), width, long);
            assert!(pick.contains("Usage: pere pick"), "{pick}");
            assert!(pick.contains("--query"), "{pick}");
            assert!(pick.contains("--format"), "{pick}");
            let fix = help_text(super::FixOrgLinksCli::command(), width, long);
            assert!(fix.contains("Usage: pere fix-org-links"), "{fix}");
            assert!(fix.contains("--dry-run"), "{fix}");
            let peek = help_text(
                super::peek_command(Some(crate::BuildIdentity::DEV)),
                width,
                long,
            );
            assert!(
                peek.contains("Usage: pere peek TARGET [FILE] [OPTIONS]"),
                "{peek}"
            );
            assert!(peek.contains("--jump"), "{peek}");
            assert!(!peek.contains("pere pick [DIR]"), "{peek}");
            assert!(peek.contains("Only an Org ID may omit FILE"), "{peek}");
            let peek_words = peek.split_whitespace().collect::<Vec<_>>().join(" ");
            assert!(
                peek_words.contains("TARGET supplies --jump, and peek always enables --zoom."),
                "{peek}"
            );
        }
    }
    for help_flag in ["-h", "--help"] {
        let peek_error = super::parse_invocation(
            ["pere", "peek", help_flag].map(std::ffi::OsString::from),
            crate::BuildIdentity::DEV,
        )
        .unwrap_err();
        assert_eq!(peek_error.kind(), clap::error::ErrorKind::DisplayHelp);
        assert!(
            peek_error
                .to_string()
                .contains("Usage: pere peek TARGET [FILE] [OPTIONS]")
        );
    }
    for help_flag in ["-h", "--help"] {
        let error = super::parse_invocation(
            ["pere", "peek", "42", "notes.org", help_flag].map(std::ffi::OsString::from),
            crate::BuildIdentity::DEV,
        )
        .unwrap_err();
        assert_eq!(error.kind(), clap::error::ErrorKind::DisplayHelp);
        assert!(
            error
                .to_string()
                .contains("Usage: pere peek TARGET [FILE] [OPTIONS]")
        );
    }
    let (literal, peek) = super::parse_invocation(
        ["pere", "peek", "42", "--", "--help"].map(std::ffi::OsString::from),
        crate::BuildIdentity::DEV,
    )
    .unwrap();
    assert!(peek && literal.zoom);
    assert_eq!(literal.jump.as_deref(), Some("42"));
    assert_eq!(literal.files, [std::path::PathBuf::from("--help")]);
    let pick_error = pick_invocation(&["pere", "pick", "--help"]).unwrap_err();
    assert_eq!(pick_error.kind(), clap::error::ErrorKind::DisplayHelp);
    assert!(pick_error.to_string().contains("Usage: pere pick"));
    let fix_error = super::FixOrgLinksCli::try_parse_from(["pere", "--help"]).unwrap_err();
    assert_eq!(fix_error.kind(), clap::error::ErrorKind::DisplayHelp);
    assert!(fix_error.to_string().contains("Usage: pere fix-org-links"));
}

#[test]
fn file_location_admission_normalizes_all_paths_and_respects_explicit_targets() {
    use crate::{navigation_target::InitialTarget, test_fixtures::FixtureDir};
    let files = FixtureDir::new(&[
        ("first file.org", b"* First\n"),
        ("second.md", b"Second\n"),
        ("literal.org:7", b"literal\n"),
    ]);
    let first = files.path().join("first file.org");
    let second = files.path().join("second.md");
    let mut paths = vec![
        first.with_file_name("first file.org:2:3"),
        second.with_file_name("second.md:9"),
    ];
    let location = normalize_file_locations(&mut paths).unwrap();
    assert_eq!(paths, [first.clone(), second]);
    assert_eq!((location.line, location.column), (2, 3));
    assert!(matches!(
        initial_target(
            &Cli::try_parse_from(["pere", "x.org"]).unwrap(),
            Some(&location),
            false,
        )
        .unwrap(),
        Some(InitialTarget::Source { line: 2, column: 3 })
    ));
    assert!(matches!(
        initial_target(
            &Cli::try_parse_from(["pere", "x.org", "--jump", "4"]).unwrap(),
            Some(&location),
            false,
        )
        .unwrap(),
        Some(InitialTarget::Jump(_))
    ));
    assert!(matches!(
        initial_target(
            &Cli::try_parse_from(["pere", "x.org", "--search", "term"]).unwrap(),
            Some(&location),
            false,
        )
        .unwrap(),
        Some(InitialTarget::Search(_))
    ));
    assert!(
        initial_target(
            &Cli::try_parse_from(["pere", "x.org", "--print"]).unwrap(),
            Some(&location),
            true,
        )
        .unwrap()
        .is_none()
    );
    let redirected = output_style(OutputChoice {
        print: false,
        plain: false,
        pretty: false,
        terminal: false,
        color_forced: false,
    });
    assert!(redirected.to_stdout);
    assert!(
        initial_target(
            &Cli::try_parse_from(["pere", "x.org"]).unwrap(),
            Some(&location),
            redirected.to_stdout,
        )
        .unwrap()
        .is_none()
    );
    let mut literal = vec![files.path().join("literal.org:7")];
    assert!(normalize_file_locations(&mut literal).is_none());
    assert_eq!(literal[0], files.path().join("literal.org:7"));
}

fn choice(flags: &str, terminal: bool, color_forced: bool) -> OutputChoice {
    OutputChoice {
        print: flags.contains("print"),
        plain: flags.contains("plain"),
        pretty: flags.contains("pretty"),
        terminal,
        color_forced,
    }
}

fn style(to_stdout: bool, decorations: Decorations, color: bool) -> OutputStyle {
    OutputStyle {
        to_stdout,
        decorations,
        color,
    }
}

fn invocation(arguments: &[&str]) -> Result<(Cli, bool), clap::Error> {
    super::parse_invocation(
        arguments
            .iter()
            .map(|argument| std::ffi::OsString::from(*argument)),
        crate::BuildIdentity::DEV,
    )
}

fn pick_invocation(arguments: &[&str]) -> Result<Option<super::PickCli>, clap::Error> {
    super::parse_pick_invocation(
        &arguments
            .iter()
            .map(|argument| std::ffi::OsString::from(*argument))
            .collect::<Vec<_>>(),
    )
}

#[test]
fn pick_has_its_own_options_and_reserves_only_the_first_literal_argument() {
    let args = pick_invocation(&["pere", "pick"]).unwrap().unwrap();
    assert!(args.directory.is_none());
    assert!(args.query.is_empty());
    assert!(!args.single);
    std::assert_matches!(args.format, super::PickFormat::Text);
    assert!(args.types.is_empty());
    assert!(args.height.is_none());
    let args = pick_invocation(&[
        "pere",
        "pick",
        "src",
        "--query",
        "# EntryWindow",
        "--single",
        "--format",
        "jsonl",
    ])
    .unwrap()
    .unwrap();
    assert_eq!(args.directory, Some("src".into()));
    assert_eq!(args.query, "# EntryWindow");
    assert!(args.single);
    std::assert_matches!(args.format, super::PickFormat::Jsonl);
    let typed = pick_invocation(&[
        "pere",
        "pick",
        "--types",
        "directory,file",
        "--format",
        "paths0",
    ])
    .unwrap()
    .unwrap();
    std::assert_matches!(
        typed.types.as_slice(),
        [super::PickType::Directory, super::PickType::File]
    );
    std::assert_matches!(
        pick_invocation(&["pere", "pick", "--format", "paths0"])
            .unwrap()
            .unwrap()
            .format,
        super::PickFormat::Paths0
    );
    for arguments in [
        vec!["pere", "./pick"],
        vec!["pere", "--", "pick"],
        vec!["pere", "--plain", "pick"],
        vec!["pere", "notes.org", "--name", "pick"],
    ] {
        assert!(pick_invocation(&arguments).unwrap().is_none());
        assert!(invocation(&arguments).is_ok());
    }
    assert_eq!(
        pick_invocation(&["pere", "pick", "--help"])
            .unwrap_err()
            .kind(),
        clap::error::ErrorKind::DisplayHelp
    );
}

#[test]
fn zoxide_is_the_single_directory_zoxide_pick_rooted_at_the_invocation() {
    let args = pick_invocation(&["pere", "zoxide"]).unwrap().unwrap();
    assert!(args.zoxide && args.single && args.root_at_invocation);
    assert!(args.query.is_empty() && args.directory.is_none());
    std::assert_matches!(args.format, super::PickFormat::Text);
    std::assert_matches!(args.types.as_slice(), [super::PickType::Directory]);
    let args = pick_invocation(&[
        "pere", "zoxide", "--format", "jsonl", "--height", "12", "--", "src", "-x",
    ])
    .unwrap()
    .unwrap();
    assert_eq!(args.query, "src -x");
    std::assert_matches!(args.format, super::PickFormat::Jsonl);
    let cwd = std::path::Path::new("/invocation");
    let launch = args.launch(cwd, &crate::test_fixtures::CATALOG).unwrap();
    std::assert_matches!(
        launch.root,
        crate::tui::entry_view::EntryRootStart::Explicit(ref root) if root == cwd
    );
    for arguments in [vec!["pere", "./zoxide"], vec!["pere", "--", "zoxide"]] {
        assert!(pick_invocation(&arguments).unwrap().is_none());
    }
    for arguments in [
        vec!["pere", "zoxide", "--types", "file"],
        vec!["pere", "zoxide", "--resume", "x"],
    ] {
        assert!(pick_invocation(&arguments).is_err(), "{arguments:?}");
    }
}

#[test]
fn pick_parses_standalone_height_values_without_a_viewer_flag() {
    for (value, expected) in [
        ("12", crate::tui::terminal_region::Height::Rows(12)),
        ("35%", crate::tui::terminal_region::Height::Percent(35)),
        ("auto", crate::tui::terminal_region::Height::Auto),
    ] {
        let args = pick_invocation(&["pere", "pick", "--height", value])
            .unwrap()
            .unwrap();
        assert_eq!(args.height, Some(expected));
    }
    for value in ["0", "101%", "invalid"] {
        assert!(pick_invocation(&["pere", "pick", "--height", value]).is_err());
    }
    assert!(pick_invocation(&["pere", "pick", "--height"]).is_err());
}

#[test]
fn pick_rejects_viewer_options_multiple_directories_and_unknown_formats() {
    for flag in [
        "--print",
        "--plain",
        "--pretty",
        "--tree",
        "--tui",
        "--stdin",
        "--zoom",
        "--jump",
        "--search",
        "--frontend-fd",
        "--cwd",
        "--mime",
        "--source-context",
    ] {
        assert!(pick_invocation(&["pere", "pick", flag]).is_err(), "{flag}");
    }
    assert!(pick_invocation(&["pere", "pick", "one", "two"]).is_err());
    assert!(pick_invocation(&["pere", "pick", "--format", "csv"]).is_err());
    assert!(pick_invocation(&["pere", "pick", "--types", "other"]).is_err());
}

#[test]
fn pick_directory_resolution_retains_raw_lookup_spelling() {
    use crate::test_fixtures::FixtureDir;
    use std::os::unix::{ffi::OsStringExt, fs::symlink};
    let fixture = FixtureDir::new(&[("actual/child/file.txt", b"body"), ("file.txt", b"file")]);
    symlink(
        fixture.path().join("actual/child"),
        fixture.path().join("alias"),
    )
    .unwrap();
    let args = pick_invocation(&["pere", "pick", "alias/.."])
        .unwrap()
        .unwrap();
    let launch = args
        .launch(fixture.path(), &crate::test_fixtures::CATALOG)
        .unwrap();
    let super::tui::entry_view::EntryRootStart::Explicit(root) = launch.root else {
        panic!("explicit root expected")
    };
    assert_eq!(
        root.as_os_str(),
        fixture.path().join("alias/..").as_os_str()
    );
    assert_eq!(
        std::fs::canonicalize(&root).unwrap(),
        fixture.path().join("actual")
    );
    assert!(
        pick_invocation(&["pere", "pick", "file.txt"])
            .unwrap()
            .unwrap()
            .launch(fixture.path(), &crate::test_fixtures::CATALOG)
            .is_err()
    );
    assert!(
        pick_invocation(&["pere", "pick", "-"])
            .unwrap()
            .unwrap()
            .launch(fixture.path(), &crate::test_fixtures::CATALOG)
            .is_err()
    );
    let raw_name = std::ffi::OsString::from_vec(b"raw-\xff".to_vec());
    let args = super::parse_pick_invocation(&["pere".into(), "pick".into(), raw_name.clone()])
        .unwrap()
        .unwrap();
    assert_eq!(args.directory.unwrap().as_os_str(), raw_name);
}

#[test]
fn peek_delegates_target_and_output_options() {
    for target in [
        "42",
        "line:42",
        "id:org:example",
        "org:example",
        "heading:Review",
        "<<anchor>>",
    ] {
        for flag in ["--print", "--plain", "--pretty", "--zoom"] {
            let (args, peek) = invocation(&["pere", "peek", target, "notes.org", flag]).unwrap();
            let existing =
                Cli::try_parse_from(["pere", "notes.org", "--jump", target, "--zoom", flag]);
            // A redundant --zoom is accepted by peek without injecting a duplicate.
            assert!(peek);
            assert!(args.zoom);
            assert_eq!(args.jump.as_deref(), Some(target));
            assert_eq!(args.files, [std::path::PathBuf::from("notes.org")]);
            if flag != "--zoom" {
                let existing = existing.unwrap();
                for terminal in [false, true] {
                    let output = |args: &Cli| {
                        output_style(OutputChoice {
                            print: args.print,
                            plain: args.plain,
                            pretty: args.pretty,
                            terminal,
                            color_forced: false,
                        })
                    };
                    assert_eq!(output(&args), output(&existing));
                }
            }
        }
    }
    for terminal in [false, true] {
        let (args, _) = invocation(&["pere", "peek", "heading:Review", "notes.org"]).unwrap();
        assert_eq!(
            output_style(OutputChoice {
                print: args.print,
                plain: args.plain,
                pretty: args.pretty,
                terminal,
                color_forced: false
            })
            .to_stdout,
            !terminal
        );
    }
}

#[test]
fn peek_errors_and_literal_paths_keep_invocations_distinct() {
    for arguments in [
        vec!["pere", "peek"],
        vec!["pere", "peek", "--plain"],
        vec!["pere", "peek", "x", "a.org", "--search", "query"],
        vec!["pere", "peek", "x", "a.org", "--bench"],
        vec!["pere", "peek", "x", "a.org", "--jump", "y"],
    ] {
        let error = invocation(&arguments).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("Usage: pere peek TARGET [FILE] [OPTIONS]"),
            "{arguments:?}: {error}"
        );
    }
    assert_eq!(
        invocation(&["pere", "peek", "--help"]).unwrap_err().kind(),
        clap::error::ErrorKind::DisplayHelp
    );
    for arguments in [
        vec!["pere", "./peek"],
        vec!["pere", "--", "peek"],
        vec!["pere", "--plain", "peek"],
        vec!["pere", "notes.org", "--name", "peek"],
    ] {
        assert!(!invocation(&arguments).unwrap().1);
    }
    for arguments in [
        vec!["pere", "peek", "heading:Review"],
        vec!["pere", "peek", "line:0", "notes.org"],
        vec!["pere", "peek", "id:"],
        vec!["pere", "peek", "", "notes.org"],
        vec!["pere", "peek", "heading:", "notes.org"],
        vec!["pere", "peek", "<<>>", "notes.org"],
        vec!["pere", "peek", "x", "a.org", "b.org"],
    ] {
        let (mut args, _) = invocation(&arguments).unwrap();
        assert!(
            args.peek_input(std::path::Path::new(".")).is_err(),
            "{arguments:?}"
        );
    }
    use std::os::unix::ffi::OsStringExt;
    let file = std::ffi::OsString::from_vec(b"notes-\xff.org".to_vec());
    let (args, _) = super::parse_invocation(
        [
            "pere".into(),
            "peek".into(),
            "line:1".into(),
            file.clone(),
            "--plain".into(),
        ],
        crate::BuildIdentity::DEV,
    )
    .unwrap();
    assert_eq!(args.files, [std::path::PathBuf::from(file)]);
}

#[test]
fn peek_stdin_forms_share_normalization_and_reject_named_files() {
    let inputs = [
        vec!["pere", "peek", "heading:Review", "--stdin", "--plain"],
        vec!["pere", "peek", "heading:Review", "-", "--plain"],
        vec!["pere", "peek", "heading:Review", "-", "--stdin", "--plain"],
    ];
    for input in inputs {
        let (mut args, peek) = invocation(&input).unwrap();
        assert!(peek);
        args.normalize_stdin().unwrap();
        args.peek_input(std::path::Path::new(".")).unwrap();
        assert_eq!(args.files, [std::path::PathBuf::from("-")]);
        assert_eq!(args.jump.as_deref(), Some("heading:Review"));
        assert!(args.zoom && args.plain);
    }
    let (mut args, _) =
        invocation(&["pere", "peek", "heading:Review", "notes.org", "--stdin"]).unwrap();
    assert_eq!(
        args.normalize_stdin().unwrap_err(),
        "--stdin cannot be combined with a FILE (use one or the other)"
    );
}

#[test]
fn file_free_peek_uses_git_root_and_existing_id_resolution() {
    use crate::{
        navigation_target::{InitialTarget, JumpTarget},
        org_scan::resolve_input_path,
        test_fixtures::FixtureDir,
    };
    let document = b"* Review\n:PROPERTIES:\n:ID: org:example\n:END:\nbody\n";
    let fixture = FixtureDir::new(&[
        (".git", b"gitdir: elsewhere\n"),
        ("notes/entry.org", document),
        ("subdir/child/place.txt", b"subdir"),
    ]);
    let nested = fixture.path().join("subdir/child");
    for directory in [fixture.path(), nested.as_path()] {
        let (mut args, _) = invocation(&["pere", "peek", "id:org:example"]).unwrap();
        args.peek_input(directory).unwrap();
        assert_eq!(args.files, [fixture.path().to_owned()]);
        let target = InitialTarget::Jump(JumpTarget::Id("org:example".into()));
        let resolved = resolve_input_path(
            &args.files[0],
            Some(&target),
            &crate::test_fixtures::CATALOG,
        )
        .unwrap();
        assert_eq!(resolved.path, fixture.path().join("notes/entry.org"));
        assert!(resolved.duplicate.is_none());
    }
    let absent = InitialTarget::Jump(JumpTarget::Id("org:missing".into()));
    assert_eq!(
        resolve_input_path(
            fixture.path(),
            Some(&absent),
            &crate::test_fixtures::CATALOG
        )
        .unwrap_err()
        .kind(),
        std::io::ErrorKind::NotFound
    );
    assert_eq!(super::peek_search_root(&nested), fixture.path());
    let outside = FixtureDir::new(&[("nested/file.org", document)]);
    assert_eq!(super::peek_search_root(outside.path()), outside.path());
    let (mut explicit, _) = invocation(&["pere", "peek", "id:org:example", "subdir"]).unwrap();
    explicit.peek_input(fixture.path()).unwrap();
    assert_eq!(explicit.files, [std::path::PathBuf::from("subdir")]);
}

#[test]
fn multiple_files_preserve_arguments_and_target_the_first_file() {
    let args = Cli::try_parse_from([
        "pere", "one.org", "two.md", "three.rs", "--jump", "line:3", "--zoom",
    ])
    .unwrap();
    assert_eq!(
        args.files,
        ["one.org", "two.md", "three.rs"].map(std::path::PathBuf::from)
    );
    assert_eq!(args.multiple_files_error(), Ok(()));
    assert_eq!(args.jump.as_deref(), Some("line:3"));
    assert!(args.zoom);
    let args = Cli::try_parse_from(["pere", "one.org", "two.md", "--search", "body"]).unwrap();
    assert_eq!(args.multiple_files_error(), Ok(()));
    assert_eq!(args.search.as_deref(), Some("body"));
}

#[test]
fn multiple_files_reject_stdout_and_stdin_combinations() {
    for flag in ["--print", "--plain", "--pretty", "--tree", "--bench"] {
        let args = Cli::try_parse_from(["pere", "one.org", "two.md", flag]).unwrap();
        assert!(
            args.multiple_files_error()
                .unwrap_err()
                .contains("interactive viewer")
        );
    }
    for files in [["-", "two.md"], ["one.org", "-"]] {
        let args = Cli::try_parse_from(["pere", files[0], files[1]]).unwrap();
        assert!(
            args.multiple_files_error()
                .unwrap_err()
                .contains("standard input")
        );
    }
}

#[test]
fn output_style_follows_the_decision_table() {
    use Decorations::{Plain, Terminal};
    // No terminal: stdout, plain unless explicit --pretty forces colour.
    assert_eq!(
        output_style(choice("", false, false)),
        style(true, Plain, false)
    );
    assert_eq!(
        output_style(choice("print", false, false)),
        style(true, Plain, false)
    );
    assert_eq!(
        output_style(choice("pretty", false, false)),
        style(true, Terminal, true)
    );
    assert_eq!(
        output_style(choice("pretty", false, true)),
        style(true, Terminal, true)
    );
    assert_eq!(
        output_style(choice("plain", false, true)),
        style(true, Plain, false)
    );
    // A terminal: the viewer, unless a flag asks for stdout; then pretty.
    assert_eq!(
        output_style(choice("", true, false)),
        style(false, Terminal, true)
    );
    assert_eq!(
        output_style(choice("print", true, false)),
        style(true, Terminal, true)
    );
    assert_eq!(
        output_style(choice("pretty", true, false)),
        style(true, Terminal, true)
    );
    assert_eq!(
        output_style(choice("plain", true, true)),
        style(true, Plain, false)
    );
}

#[test]
fn a_directory_needs_a_terminal_and_no_output_flags() {
    let parse = |flags: &[&str]| {
        let mut args = vec!["pere", "notes"];
        args.extend_from_slice(flags);
        Cli::try_parse_from(args).unwrap()
    };
    assert_eq!(parse(&[]).directory_picker_error(true), Ok(()));
    assert_eq!(parse(&["--tui"]).directory_picker_error(true), Ok(()));
    let no_terminal = parse(&[]).directory_picker_error(false).unwrap_err();
    assert!(no_terminal.contains("needs a terminal"), "{no_terminal}");
    for flag in ["--print", "--plain", "--pretty", "--tree", "--bench"] {
        let error = parse(&[flag]).directory_picker_error(true).unwrap_err();
        assert!(error.contains(flag), "{flag}: {error}");
    }
    // --search seeds the listing's query.
    assert_eq!(
        parse(&["--search", "x"]).directory_picker_error(true),
        Ok(())
    );
    let error = parse(&["--jump", "line:3"])
        .directory_picker_error(true)
        .unwrap_err();
    assert!(error.contains("--jump"), "{error}");
}

#[test]
fn plain_and_pretty_conflict_and_no_pretty_is_plain() {
    assert!(Cli::try_parse_from(["pere", "a.org", "--plain", "--pretty"]).is_err());
    assert!(Cli::try_parse_from(["pere", "a.org", "--no-pretty", "--pretty"]).is_err());
    assert!(
        Cli::try_parse_from(["pere", "a.org", "--no-pretty"])
            .unwrap()
            .plain
    );
    assert!(Cli::try_parse_from(["pere", "a.org", "--tui", "--pretty"]).is_err());
}

#[test]
fn fps_policy_is_explicit_for_every_interactive_cli_route() {
    for policy in ["none", "no", "auto", "30", "60", "120"] {
        let expected = policy.parse::<crate::tui::FpsPolicy>().unwrap();
        for mut arguments in [
            vec!["pere"],
            vec!["pere", "notes.org"],
            vec!["pere", "source.rs", "--tui"],
            vec!["pere", "directory/"],
            vec!["pere", "--frontend-fd", "3", "cards:C1"],
        ] {
            arguments.extend(["--fps", policy]);
            assert_eq!(Cli::try_parse_from(arguments).unwrap().fps, Some(expected));
        }
        assert_eq!(
            super::PickCli::try_parse_from(["pere pick", "--fps", policy])
                .unwrap()
                .fps,
            Some(expected)
        );
    }
    assert_eq!(
        Cli::try_parse_from(["pere", "notes.org"]).unwrap().fps,
        None
    );
    assert_eq!(
        super::PickCli::try_parse_from(["pere pick"]).unwrap().fps,
        None
    );
    for invalid in ["0", "240", "unrestricted", "fast"] {
        assert!(Cli::try_parse_from(["pere", "--fps", invalid]).is_err());
        assert!(super::PickCli::try_parse_from(["pere pick", "--fps", invalid]).is_err());
    }
    for incompatible in ["--print", "--plain", "--pretty", "--tree", "--bench"] {
        assert!(Cli::try_parse_from(["pere", "notes.org", "--fps", "auto", incompatible]).is_err());
    }
}

#[test]
fn escape_time_flag_accepts_zero_through_one_thousand_on_viewer_and_pick() {
    for value in ["0", "10", "1000"] {
        assert_eq!(
            Cli::try_parse_from(["pere", "notes.org", "--escape-time", value])
                .unwrap()
                .escape_time,
            Some(value.parse().unwrap())
        );
        assert_eq!(
            super::PickCli::try_parse_from(["pere pick", "--escape-time", value])
                .unwrap()
                .escape_time,
            Some(value.parse().unwrap())
        );
    }
    for value in ["-1", "1001", "nope"] {
        assert!(Cli::try_parse_from(["pere", "notes.org", "--escape-time", value]).is_err());
        assert!(super::PickCli::try_parse_from(["pere pick", "--escape-time", value]).is_err());
    }
    assert_eq!(
        Cli::try_parse_from(["pere", "notes.org"])
            .unwrap()
            .escape_time,
        None
    );
    assert_eq!(
        super::PickCli::try_parse_from(["pere pick"])
            .unwrap()
            .escape_time,
        None
    );
}

#[test]
fn standalone_invocation_and_interactive_flags_remain_available() {
    assert!(Cli::try_parse_from(["pere"]).unwrap().files.is_empty());
    let args = Cli::try_parse_from(["pere", "example.org", "--bench"]).unwrap();
    assert_eq!(args.bench, Some(1000));
    assert!(Cli::try_parse_from(["pere", "example.org", "--tui", "--plain"]).is_err());
    assert_eq!(
        Cli::try_parse_from(["pere", "example.org", "--jump", "line:42"])
            .unwrap()
            .jump
            .as_deref(),
        Some("line:42")
    );
    assert_eq!(
        Cli::try_parse_from(["pere", "example.org", "--search", "needle"])
            .unwrap()
            .search
            .as_deref(),
        Some("needle")
    );
    assert!(
        Cli::try_parse_from(["pere", "example.org", "--jump", "42", "--search", "needle"]).is_err()
    );
    assert!(
        Cli::try_parse_from(["pere", "example.org", "--tree"])
            .unwrap()
            .tree
    );
    assert!(
        Cli::try_parse_from([
            "pere",
            "example.org",
            "--jump",
            "id:org:abc",
            "--zoom",
            "--print"
        ])
        .unwrap()
        .zoom
    );
    assert!(Cli::try_parse_from(["pere", "example.org", "--zoom"]).is_err());
    assert!(Cli::try_parse_from(["pere", "example.org", "--tree", "--tui"]).is_err());
    let fill = Cli::try_parse_from(["pere", "example.md", "--fill-column", "90"]).unwrap();
    assert_eq!(fill.fill_column, Some(90));
    assert!(Cli::try_parse_from(["pere", "example.org", "--fill-column", "19"]).is_err());
}
#[test]
fn frontend_arguments_reject_silently_ignored_options() {
    for option in ["--width", "--fill-column"] {
        assert!(
            Cli::try_parse_from(["pere", "--frontend-fd", "3", option, "80", "cards:C1"]).is_err()
        );
    }
    let args = Cli::try_parse_from(["pere", "--frontend-fd", "3", "cards:C1", "cards:C2"]).unwrap();
    assert!(args.frontend_error(false).is_some());
    let printed = Cli::try_parse_from([
        "pere",
        "--frontend-fd",
        "3",
        "--pretty",
        "cards:C1",
        "cards:C2",
    ])
    .unwrap();
    assert!(printed.frontend_error(false).is_some());
    let args = Cli::try_parse_from(["pere", "--frontend-fd", "3", "cards:C1"]).unwrap();
    assert!(args.frontend_error(true).is_some());
    assert!(args.frontend_error(false).is_none());
}

#[test]
fn version_names_the_build_identity() {
    let release = crate::BuildIdentity {
        rev: "0123456789ab",
        dirty: true,
        profile: "release",
    };
    for (build, text) in [
        (crate::BuildIdentity::DEV, "(dev)"),
        (release, "(0123456789ab, dirty)"),
    ] {
        for flag in ["-V", "--version"] {
            let arguments = ["pere", flag].map(std::ffi::OsString::from);
            let error = super::parse_invocation(arguments, build).unwrap_err();
            assert_eq!(error.kind(), clap::error::ErrorKind::DisplayVersion);
            assert_eq!(
                error.to_string(),
                format!("pere {} {text}\n", env!("CARGO_PKG_VERSION"))
            );
            // Peek parses with its own command; a version request after the
            // target names the full identity too.
            let arguments = ["pere", "peek", "1", "README.md", flag].map(std::ffi::OsString::from);
            let error = super::parse_invocation(arguments, build).unwrap_err();
            assert_eq!(error.kind(), clap::error::ErrorKind::DisplayVersion);
            assert!(error.to_string().ends_with(&format!("{text}\n")), "{error}");
        }
    }
}

#[test]
fn debug_builds_ignore_an_inherited_revision() {
    // The binary passes its compile-time profile and `PERE_BUILD_REV` and
    // `PERE_BUILD_DIRTY` values here. Dev and test builds report `dev` even
    // when the environment named a revision; release-based builds use it.
    let version = env!("CARGO_PKG_VERSION");
    let dev = crate::BuildIdentity::from_build("debug", Some("abc"), Some("1"));
    assert_eq!(dev, crate::BuildIdentity::DEV);
    assert_eq!(dev.version_text(), format!("{version} (dev)"));
    let release = crate::BuildIdentity::from_build("release", Some("abc"), Some("1"));
    assert_eq!(
        (release.rev, release.dirty, release.profile),
        ("abc", true, "release")
    );
    assert_eq!(release.version_text(), format!("{version} (abc, dirty)"));
    let unknown = crate::BuildIdentity::from_build("release", None, None);
    assert_eq!((unknown.rev, unknown.dirty), ("unknown", false));
    assert_eq!(unknown.version_text(), format!("{version} (unknown)"));
}

/// A release build without a recorded revision (the Nix package) takes the
/// one its package installed beside the executable; a recorded revision,
/// a dev build, and a missing or malformed file are left alone.
#[test]
fn an_unknown_revision_reads_the_installed_identity() {
    let package = tempfile::tempdir().unwrap();
    let bin = package.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let file = bin.join(crate::INSTALLED_IDENTITY);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let unknown = crate::BuildIdentity::from_build("release", None, None);
    // No file yet.
    assert_eq!(unknown.with_installed(&bin), unknown);
    for (text, expected) in [
        ("0123456789ab\n", Some(("0123456789ab", false))),
        ("0123456789ab dirty\n", Some(("0123456789ab", true))),
        ("", None),
        ("abc dirty extra\n", None),
        ("abc clean\n", None),
        ("ab/c\n", None),
        (&"a".repeat(41), None),
    ] {
        std::fs::write(&file, text).unwrap();
        let read = unknown.with_installed(&bin);
        let expected = expected.map_or(unknown, |(rev, dirty)| crate::BuildIdentity {
            rev,
            dirty,
            profile: "release",
        });
        assert_eq!(read, expected, "{text:?}");
    }
    // Only an unknown revision consults the file, once per result cell.
    std::fs::write(&file, "fedcba\n").unwrap();
    let resolve = |identity: crate::BuildIdentity, dir: Option<&std::path::Path>| {
        identity.resolved_from(dir, &std::sync::OnceLock::new())
    };
    let recorded = crate::BuildIdentity::from_build("release", Some("abc"), Some("0"));
    assert_eq!(resolve(recorded, Some(&bin)), recorded);
    assert_eq!(
        resolve(crate::BuildIdentity::DEV, Some(&bin)),
        crate::BuildIdentity::DEV
    );
    assert_eq!(resolve(unknown, None), unknown);
    let cell = std::sync::OnceLock::new();
    assert_eq!(unknown.resolved_from(Some(&bin), &cell).rev, "fedcba");
    std::fs::write(&file, "abcdef\n").unwrap();
    assert_eq!(unknown.resolved_from(Some(&bin), &cell).rev, "fedcba");
}

/// `--result-file` conflicts with every flag that prints instead of opening
/// a session, and `--result-format` needs it.
#[test]
fn result_file_flags_are_usage_errors_with_output_flags() {
    for flag in ["--print", "--plain", "--pretty", "--tree", "--bench"] {
        let error =
            Cli::try_parse_from(["pere", "x.org", "--result-file", "/tmp/r", flag]).unwrap_err();
        assert_eq!(
            error.kind(),
            clap::error::ErrorKind::ArgumentConflict,
            "{flag}"
        );
    }
    let error = Cli::try_parse_from(["pere", "x", "--result-file", "/tmp/r", "--frontend-fd", "3"])
        .unwrap_err();
    assert_eq!(error.kind(), clap::error::ErrorKind::ArgumentConflict);
    let error = Cli::try_parse_from(["pere", "--result-format", "jsonl"]).unwrap_err();
    assert_eq!(
        error.kind(),
        clap::error::ErrorKind::MissingRequiredArgument
    );
    let args = Cli::try_parse_from([
        "pere",
        "--result-file",
        "/tmp/r",
        "--result-format",
        "jsonl",
        "--tui",
    ])
    .unwrap();
    assert_eq!(
        args.result_format,
        Some(crate::session_result::Format::Jsonl)
    );
}
