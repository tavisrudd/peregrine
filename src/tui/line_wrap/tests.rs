use super::*;

#[test]
fn commands_are_named_and_follow_the_mode_projection_capability() {
    use crate::command_name::NameDisplay;
    use crate::document::mode::{MARKDOWN_MODE, ORG_MODE};
    use crate::mode::LOG_MODE;
    use crate::tui::keymap::CommandContext;
    use pere_lang::modes::RUST_MODE;
    use pere_modes::modes::YAML_MODE;
    use pere_syntax::prog::FUNDAMENTAL_MODE;
    for (command, name) in [
        (Command::ToggleLineWrap, "core/toggle-line-wrap"),
        (Command::LineWrapReset, "core/line-wrap-reset"),
    ] {
        assert_eq!(command.identity().render(NameDisplay::Qualified), name);
        for mode in [&FUNDAMENTAL_MODE, &RUST_MODE, &YAML_MODE] {
            let mut context = CommandContext::for_mode(mode);
            assert!(command.available(&context), "{mode:?}");
            context.window_input = false;
            assert!(!command.available(&context));
        }
        for mode in [&LOG_MODE, &ORG_MODE, &MARKDOWN_MODE] {
            assert!(
                !command.available(&CommandContext::for_mode(mode)),
                "{mode:?}"
            );
        }
    }
}

#[test]
fn commands_share_the_buffer_override_and_preserve_it_through_reload() {
    use crate::tui::{App, FileLink, SourceView, navigation::Visit};
    use pere_syntax::prog::FUNDAMENTAL_MODE;
    let scratch = crate::test_fixtures::FixtureDir::new(&[(
        "wide.txt",
        b"alpha beta gamma delta epsilon zeta eta theta iota kappa\n",
    )]);
    let path = scratch.path().join("wide.txt");
    let mut nav = Navigation::new(
        App::placeholder(&path, 30, 12, &crate::test_fixtures::catalog()),
        None,
        false,
        path.clone(),
    );
    nav.source_layout = Defaults { style: Style::Off };
    let link = FileLink {
        path: path.clone(),
        revision: None,
        line: None,
        search: None,
        column: None,
    };
    let mut source = SourceView::open_in_mode(&link, &FUNDAMENTAL_MODE, 30, 12).unwrap();
    source
        .wait_for_first_viewport(&crate::worker::WorkerPermit::for_test())
        .unwrap();
    nav.install_initial_source(source);
    let peer = nav.source_view.as_ref().unwrap().attached_view(20, 12);
    assert!(!peer.buffer.line_wrap.effective());
    dispatch(&mut nav, Command::ToggleLineWrap);
    assert_eq!(peer.buffer.line_wrap.local(), Some(Style::Indented));
    assert!(peer.buffer.line_wrap.effective());
    let mark = nav.source_view.as_ref().unwrap().mark();
    std::fs::write(
        &path,
        "alpha beta gamma delta epsilon zeta eta theta iota kappa\nsecond line\n",
    )
    .unwrap();
    let Some(Visit::Pending(pending)) = nav.reload(30, 12) else {
        panic!("reload");
    };
    let opened = pending.job.wait_result().unwrap();
    assert!(nav.finish_reload(*pending.reload.unwrap(), opened));
    let restored = nav.source_view.as_ref().unwrap();
    assert_eq!(restored.buffer.line_wrap.local(), Some(Style::Indented));
    assert!(
        restored
            .buffer
            .line_wrap
            .shares_storage(&peer.buffer.line_wrap)
    );
    assert_eq!(restored.mark().source_column, mark.source_column);
    dispatch(&mut nav, Command::LineWrapReset);
    assert_eq!(peer.buffer.line_wrap.local(), None);
    assert!(!peer.buffer.line_wrap.effective());
    assert!(
        !nav.source_view
            .as_ref()
            .unwrap()
            .buffer
            .line_wrap
            .effective()
    );
}

#[test]
fn overrides_are_shared_but_other_buffers_and_defaults_stay_independent() {
    let mut settings = Settings::default();
    assert!(settings.configure(Defaults { style: Style::Off }));
    let peer = settings.clone();
    let separate = Settings::default();
    assert!(!settings.effective());
    settings.toggle();
    assert_eq!(peer.local(), Some(Style::Indented));
    assert!(peer.effective());
    peer.toggle();
    assert!(!settings.effective());
    assert!(separate.effective());
    settings.reset();
    assert_eq!(peer.local(), None);
    assert!(!peer.effective());
    assert!(settings.shares_storage(&peer));
}

#[test]
fn toggling_restores_the_previous_module_and_reset_inherits_the_global_one() {
    let settings = Settings::default();
    settings.set_style(Style::Character);
    settings.toggle();
    assert_eq!(settings.style(), Style::Off);
    settings.toggle();
    assert_eq!(settings.style(), Style::Character);
    settings.reset();
    assert_eq!(settings.style(), Style::Indented);
    assert_eq!(settings.local(), None);
    let settings = Settings::new(
        Defaults {
            style: Style::Character,
        },
        None,
    );
    settings.toggle();
    settings.toggle();
    assert_eq!(settings.style(), Style::Character);
}

#[test]
fn configuration_preserves_overrides_and_steady_reads_allocate_nothing() {
    let mut settings = Settings::default();
    settings.toggle();
    assert!(settings.configure(Defaults { style: Style::Off }));
    assert_eq!(settings.local(), Some(Style::Off));
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            assert!(!settings.effective());
            assert_eq!(settings.options(), WrapOptions::CHARACTER);
            settings.toggle();
            settings.reset();
        }
    });
    assert_eq!(allocations, 0);
}
