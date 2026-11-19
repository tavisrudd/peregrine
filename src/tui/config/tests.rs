use super::*;

#[test]
fn extension_directories_are_retained_and_lexically_resolved() {
    let mut config = parse(
        "[extensions]\ndirectories=['extensions/demo', '/absent/extension']",
        None,
    );
    assert!(config.problems.is_empty());
    config.resolve_extensions(Path::new("/private/config/peregrine"));
    assert_eq!(
        config.extension_directories,
        [
            PathBuf::from("/private/config/peregrine/extensions/demo"),
            PathBuf::from("/absent/extension")
        ]
    );
    for invalid in [
        "extensions=[]",
        "[extensions]\ndirectories='path'",
        "[extensions]\ndirectories=['ok', 1]",
        "[extensions]\ndirectories=['']",
        "[extensions]\nunknown=[]",
    ] {
        let config = parse(invalid, None);
        assert!(!config.problems.is_empty(), "{invalid}");
        assert!(config.extension_directories.is_empty());
    }
}

#[cfg(feature = "ext")]
#[test]
fn configured_trigger_validates_on_worker_and_prepares_the_retained_bytes() {
    use crate::ext::{self, call::Policy, host::Host};
    use crate::test_fixtures::FixtureDir;
    use crate::worker::WorkerJob;
    use pere_ext::{ArtifactCache, InProcess, Pool, Prepared, content_hash, fixture};
    use std::sync::Arc;

    let wasm = fixture::calls();
    let metadata = ext::manifest::fixture_manifest(&wasm, "");
    let files = FixtureDir::new(&[
        ("plugin/manifest.toml", metadata.as_bytes()),
        ("plugin/guest.wasm", &wasm),
    ]);
    let mut config = parse("[extensions]\ndirectories=['plugin']", None);
    config.resolve_extensions(files.path());
    let verified = config
        .extension_trigger(crate::test_fixtures::catalog(), Default::default())
        .wait_result()
        .unwrap()
        .pop()
        .unwrap()
        .unwrap();
    assert_ne!(verified.read_thread, std::thread::current().id());
    assert_eq!(verified.manifest.namespace(), "ext");
    assert_eq!(verified.request().content, content_hash(&wasm));
    assert!(Arc::ptr_eq(
        &verified.request().wasm,
        &verified.request().wasm
    ));
    // Compilation must use the verified bytes, even if the path is replaced.
    std::fs::write(files.path().join("plugin/guest.wasm"), b"replaced").unwrap();
    let (host, _reports) = Host::new(Pool::DEFAULT);
    let cache = Arc::new(ArtifactCache::new(files.path().join("cache")));
    let prepared = ext::prepare(
        Arc::clone(&host),
        cache,
        Arc::new(InProcess::default()),
        vec![verified.request()],
    )
    .wait_result()
    .unwrap();
    let artifact = prepared.into_iter().next().unwrap();
    let Prepared::Ready { artifact, .. } = artifact else {
        panic!("retained component must prepare without reopening its path");
    };
    let value = WorkerJob::spawn("Configured extension test", move |permit| {
        let extension = verified
            .install(&host, permit, "ext", artifact)
            .map_err(|e| e.to_string())?;
        host.call(
            permit,
            &extension,
            "noop",
            Policy::Permit,
            |store, instance| {
                instance
                    .get_typed_func::<(), (u32,)>(&mut *store, "noop")?
                    .call(store, ())
            },
        )
        .map_err(|e| e.to_string())
    })
    .wait_result()
    .unwrap();
    assert_eq!(value, (7,));
}

#[cfg(feature = "ext")]
#[test]
fn manifest_roots_and_nested_names_use_the_existing_unshared_registry() {
    use crate::ext::manifest::{Capability, Manifest};
    use crate::tui::keymap::{Keymap, registry};

    let text = crate::ext::manifest::fixture_manifest(
        &[],
        "[[capabilities]]\nkind='command'\nname='ext/nested/hello'\ndoc='Hello.'",
    );
    let metadata = Manifest::parse(&text, &crate::test_fixtures::CATALOG).unwrap();
    let mut keymap = Keymap::document_defaults(crate::test_fixtures::catalog());
    let owner = keymap.claim_namespace(metadata.namespace()).unwrap();
    assert!(keymap.claim_namespace(metadata.namespace()).is_err());
    assert!(keymap.claim_namespace("core").is_err());
    let Capability::Command { name, doc, .. } = &metadata.capabilities()[0] else {
        panic!("command fixture");
    };
    let mut path: Vec<_> = name.split('/').collect();
    let local = path.pop().unwrap();
    let mut spec = registry::spec(local);
    spec.namespace = &path;
    spec.doc = doc;
    assert!(keymap.register_commands(&owner, &[spec]).is_ok());
    let mut outside = registry::spec("other");
    outside.namespace = &["other", "nested"];
    assert!(keymap.register_commands(&owner, &[outside]).is_err());
}

#[test]
fn editor_provider_declarations_validate_independently_and_reject_detached_terminal() {
    use super::super::external::editor::{Completion, TerminalUse};
    let configured = parse("[editor]\nterminal='none'\ncompletion='await'", None);
    assert!(configured.problems.is_empty());
    assert_eq!(configured.editor.terminal, Some(TerminalUse::None));
    assert_eq!(configured.editor.completion, Some(Completion::Await));
    let invalid = parse("[editor]\nterminal='session'\ncompletion='detached'", None);
    assert_eq!(invalid.editor, Default::default());
    assert_eq!(invalid.problems.len(), 1);
    assert!(invalid.problems[0].contains("requires completion=await"));
    for text in [
        "[editor]\nterminal='unknown'",
        "[editor]\ncompletion=true",
        "[editor]\nwait=true",
    ] {
        assert!(!parse(text, None).problems.is_empty());
    }
}

#[test]
fn telemetry_settings_accept_bounds_and_reject_each_invalid_value() {
    assert_eq!(parse("", None).telemetry, Telemetry::default());
    for (capture, queued, span, recent) in [(32, 1, 256, 64), (256, 1024, 262_144, 65_536)] {
        let config = parse(
            &format!(
                "[telemetry]\ncapture-capacity={capture}\nqueued-batches={queued}\nspan-capacity={span}\nrecent-capacity={recent}"
            ),
            None,
        );
        assert!(config.problems.is_empty());
        assert_eq!(
            config.telemetry,
            Telemetry {
                capture_capacity: capture,
                queued_batches: queued,
                span_capacity: span,
                recent_capacity: recent
            }
        );
    }
    for (key, minimum, maximum) in [
        ("capture-capacity", 32, 256),
        ("queued-batches", 1, 1024),
        ("span-capacity", 256, 262_144),
        ("recent-capacity", 64, 65_536),
    ] {
        for value in [
            "-1".to_owned(),
            (minimum - 1).to_string(),
            (maximum + 1).to_string(),
            "true".to_owned(),
            "1.5".to_owned(),
            "'64'".to_owned(),
            "[]".to_owned(),
        ] {
            let config = parse(&format!("[telemetry]\n{key}={value}"), None);
            assert_eq!(config.telemetry, Telemetry::default());
            assert_eq!(config.problems.len(), 1);
        }
    }
    assert_eq!(parse("[telemetry]\nunknown=64", None).problems.len(), 1);
    assert_eq!(parse("telemetry=64", None).problems.len(), 1);
    let mixed = parse("[telemetry]\ncapture-capacity=1\nrecent-capacity=64", None);
    assert_eq!(
        mixed.telemetry.capture_capacity,
        Telemetry::default().capture_capacity
    );
    assert_eq!(mixed.telemetry.recent_capacity, 64);
    assert_eq!(mixed.problems.len(), 1);
}

#[test]
fn display_frame_rate_accepts_none_auto_or_supported_integers() {
    use super::super::frame_rate::FpsPolicy;
    let config = parse("", None);
    assert_eq!(config.frame_rate, None);
    assert!(config.problems.is_empty());
    assert_eq!(
        parse("[display]\nframe-rate='auto'", None).frame_rate,
        Some(FpsPolicy::Auto)
    );
    for spelling in ["none", "no"] {
        assert_eq!(
            parse(&format!("[display]\nframe-rate='{spelling}'"), None).frame_rate,
            Some(FpsPolicy::Unrestricted)
        );
    }
    for rate in [30, 60, 120] {
        let config = parse(&format!("[display]\nframe-rate={rate}"), None);
        assert_eq!(config.frame_rate, FpsPolicy::from_fps(rate));
        assert!(config.problems.is_empty());
    }
    for value in [
        "0", "1", "5", "10", "15", "240", "241", "-1", "60.0", "true", "'60'", "'fast'", "[]",
    ] {
        let config = parse(&format!("[display]\nframe-rate={value}"), None);
        assert_eq!(config.frame_rate, None);
        assert_eq!(config.problems.len(), 1);
    }
    assert!(!parse("[display]\nunknown=60", None).problems.is_empty());
    assert!(!parse("display=60", None).problems.is_empty());
}

#[test]
fn escape_time_config_and_startup_precedence_are_explicit() {
    assert_eq!(parse("", None).escape_time, None);
    for value in [0, 1, 10, 1000] {
        let config = parse(&format!("[input]\nescape-time={value}"), None);
        assert_eq!(config.escape_time, Some(value));
        assert!(config.problems.is_empty());
    }
    for value in ["-1", "1001", "true", "1.5", "'10'", "[]"] {
        let config = parse(&format!("[input]\nescape-time={value}"), None);
        assert_eq!(config.escape_time, None);
        assert_eq!(config.problems.len(), 1);
    }
    assert_eq!(parse("[input]\nother=10", None).problems.len(), 1);
    assert_eq!(parse("input=10", None).problems.len(), 1);
    assert_eq!(
        resolve_escape_time(None, Some(42), true),
        Duration::from_millis(42)
    );
    assert_eq!(resolve_escape_time(Some(0), Some(42), true), Duration::ZERO);
    assert_eq!(
        resolve_escape_time(None, None, true),
        Duration::from_millis(1)
    );
    assert_eq!(
        resolve_escape_time(None, None, false),
        Duration::from_millis(10)
    );
    assert_eq!(
        resolve_escape_time(Some(17), Some(42), true),
        Duration::from_millis(17)
    );
}

#[test]
fn the_log_is_off_unless_config_turns_it_on() {
    let state = Path::new("/s/peregrine");
    for text in ["", "[log]\n", "[log]\nenabled = false\n"] {
        assert_eq!(parse(text, Some(state)), Config::default(), "{text}");
    }
    let on = parse("[log]\nenabled = true\n", Some(state));
    assert_eq!(on.log_dir.as_deref(), Some(state));
    assert!(on.problems.is_empty());
    let bad = parse("[log]\nenabled = 1\nverbose = true\n[x]\n", Some(state));
    assert_eq!(bad.log_dir, None);
    assert_eq!(bad.problems.len(), 3, "{:?}", bad.problems);
    assert_eq!(parse("[log\n", None).problems.len(), 1);
}

#[test]
fn the_window_minimum_defaults_and_reads_the_setting() {
    assert_eq!(parse("", None).windows_min_width, 10);
    let set = parse("[windows]\nmin-width = 24\n", None);
    assert_eq!(set.windows_min_width, 24);
    assert!(set.problems.is_empty());
    let floor = parse("[windows]\nmin-width = 4\n", None);
    assert_eq!(floor.windows_min_width, 4);
    assert!(floor.problems.is_empty());
}

#[test]
fn a_bad_window_minimum_falls_back_with_one_warning() {
    for text in [
        "[windows]\nmin-width = 3\n",
        "[windows]\nmin-width = -5\n",
        "[windows]\nmin-width = \"wide\"\n",
        "[windows]\nmin-width = 12.5\n",
    ] {
        let config = parse(text, None);
        assert_eq!(config.windows_min_width, 10, "{text}");
        assert_eq!(config.problems.len(), 1, "{text}: {:?}", config.problems);
    }
    let unknown = parse("[windows]\nmax-width = 90\n", None);
    assert_eq!(unknown.windows_min_width, 10);
    assert_eq!(unknown.problems.len(), 1);
    assert_eq!(parse("windows = 3\n", None).problems.len(), 1);
}

#[test]
fn source_wrapping_selects_one_module_and_rejects_overlapping_settings() {
    use super::super::line_wrap::Style;
    assert_eq!(parse("", None).source_line_wrap_style, Style::Indented);
    for style in [Style::Indented, Style::Character, Style::Off] {
        let settings = parse(
            &format!("[source]\nline-wrap-style = '{}'", style.name()),
            None,
        );
        assert_eq!(settings.source_line_wrap_style, style);
        assert!(settings.problems.is_empty());
    }
    for text in [
        "source = false",
        "[source]\nline-wrap-style = 1",
        "[source]\nline-wrap-style = 'word'",
        "[source]\nwrap = true",
        "[source]\nwrap-style = 'character'",
        "[source]\ncontinuation-indent = 2",
        "[source]\nmax-continuation-indent = 20",
    ] {
        let settings = parse(text, None);
        assert_eq!(settings.source_line_wrap_style, Style::Indented);
        assert_eq!(settings.problems.len(), 1, "{text}");
    }
}

#[test]
fn both_tables_read_together() {
    let state = Path::new("/s/peregrine");
    let both = parse(
        "[log]\nenabled = true\n[windows]\nmin-width = 30\n",
        Some(state),
    );
    assert_eq!(both.log_dir.as_deref(), Some(state));
    assert_eq!(both.windows_min_width, 30);
    assert!(both.problems.is_empty());
}

#[test]
fn the_fill_column_default_reads_the_setting() {
    assert_eq!(parse("", None).fill_column, None);
    let config = parse("[fill]\ncolumn = 100\n", None);
    assert!(config.problems.is_empty());
    assert_eq!(config.fill_column, Some(100));
}

#[test]
fn a_bad_fill_column_keeps_the_built_in_one() {
    for text in [
        "[fill]\ncolumn = 10\n",
        "[fill]\ncolumn = 501\n",
        "[fill]\ncolumn = \"wide\"\n",
        "[fill]\norg-column = 100\n",
        "fill = 100\n",
    ] {
        let config = parse(text, None);
        assert_eq!(config.problems.len(), 1, "{text}: {:?}", config.problems);
        assert_eq!(config.fill_column, None, "{text}");
    }
}
