use super::{run, NarrowStep, Narrowing};
use crate::tui::keymap::Command;

#[test]
fn toggle_widens_when_narrowed_and_narrows_otherwise() {
    let toggle = Command::NarrowToSubtreeToggle;
    assert_eq!(NarrowStep::of(toggle, false), Some(NarrowStep::Narrow));
    assert_eq!(NarrowStep::of(toggle, true), Some(NarrowStep::Widen));
    for narrowed in [false, true] {
        assert_eq!(
            NarrowStep::of(Command::NarrowToSubtree, narrowed),
            Some(NarrowStep::Narrow)
        );
        assert_eq!(
            NarrowStep::of(Command::Widen, narrowed),
            Some(NarrowStep::Widen)
        );
    }
    assert_eq!(NarrowStep::of(Command::OrgCycle, true), None);
}

/// A window narrowed or not; `at_point` is whether a subtree is there.
struct Window {
    narrowed: bool,
    at_point: bool,
}

impl Narrowing for Window {
    fn narrowed(&self) -> bool {
        self.narrowed
    }

    fn narrow_to_subtree(&mut self) -> Result<(), String> {
        if !self.at_point {
            return Err("No subtree at point".to_owned());
        }
        self.narrowed = true;
        Ok(())
    }

    fn widen(&mut self) -> Result<(), String> {
        self.narrowed = false;
        Ok(())
    }
}

#[test]
fn run_toggles_a_window() {
    let mut window = Window {
        narrowed: false,
        at_point: true,
    };
    let toggle = Command::NarrowToSubtreeToggle;
    run(&mut window, toggle).unwrap();
    assert!(window.narrowed);
    run(&mut window, toggle).unwrap();
    assert!(!window.narrowed);
    window.at_point = false;
    assert_eq!(
        run(&mut window, toggle),
        Err("No subtree at point".to_owned())
    );
    // Narrowed with nothing at point still widens.
    window.narrowed = true;
    run(&mut window, toggle).unwrap();
    assert!(!window.narrowed);
}
