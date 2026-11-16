//! Native command bodies registered by a package and answered through the
//! effect contract, on a real session.

use crate::tui::commands::registered;
use crate::tui::frame_state::{Fixture, SessionRuntime, session};
use crate::tui::keymap::Command;

fn command(runtime: &SessionRuntime, name: &str) -> Command {
    let command = runtime
        .registry
        .lookup(name)
        .unwrap_or_else(|| panic!("{name} is registered"));
    assert!(matches!(command, Command::Registered(_)));
    command
}

fn point(runtime: &SessionRuntime) -> usize {
    runtime
        .navigation
        .selected_view()
        .command_source()
        .expect("document source")
        .1
}

#[test]
fn a_package_native_body_moves_point_through_the_shared_applier() {
    let fixture = Fixture::new("native-effects-move");
    let mut runtime = session(&fixture, 100);
    assert_eq!(point(&runtime), 0);
    let next = command(&runtime, "core/tally-next-line");
    registered(&mut runtime, next).unwrap();
    // The fixture's first line is `* Alpha`.
    assert_eq!(point(&runtime), "* Alpha\n".len());
    registered(&mut runtime, next).unwrap();
    assert_eq!(point(&runtime), "* Alpha\n* Alpha 0\n".len());
}

#[test]
fn package_commands_belong_to_no_window_until_a_mode_names_them() {
    let fixture = Fixture::new("native-effects-owner");
    let runtime = session(&fixture, 100);
    let next = command(&runtime, "core/tally-next-line");
    let context = crate::tui::command_context(&runtime);
    let stack = crate::tui::keymap::registry::CommandStack::new(&context, &runtime.registry);
    assert!(!stack.registers(next));
}

#[test]
fn an_answer_with_an_invalid_point_is_refused_whole() {
    let fixture = Fixture::new("native-effects-refused");
    let mut runtime = session(&fixture, 100);
    let past_end = command(&runtime, "core/tally-past-end");
    registered(&mut runtime, past_end).unwrap();
    assert_eq!(point(&runtime), 0);
    assert!(
        runtime
            .messages
            .entries()
            .any(|entry| format!("{entry:?}").contains("Command returned an invalid effect"))
    );
}

#[test]
fn native_dispatch_allocates_nothing_once_warm() {
    let fixture = Fixture::new("native-effects-allocation");
    let mut runtime = session(&fixture, 100);
    let nothing = command(&runtime, "core/tally-nothing");
    registered(&mut runtime, nothing).unwrap();
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..16 {
            registered(&mut runtime, nothing).unwrap();
        }
    });
    assert_eq!(allocations, 0);
}
