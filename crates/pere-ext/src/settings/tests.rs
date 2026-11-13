use super::*;

#[test]
fn settings_round_trip_through_their_text_form() {
    let mut names = std::collections::HashSet::new();
    for mode in [Mode::Deadline, Mode::Free] {
        for kind in [Kind::Component, Kind::Module] {
            let settings = Settings::new(mode, Compiler::Cranelift, kind);
            assert_eq!(Settings::decode(settings.encode()), Some(settings));
            assert!(Settings::ALL.contains(&settings), "{settings:?} not in ALL");
            names.insert(settings.encode());
        }
    }
    assert_eq!(names.len(), Settings::ALL.len());
    assert_eq!(
        Settings::new(Mode::Deadline, Compiler::Cranelift, Kind::Component).encode(),
        "deadline-cranelift-component"
    );
    assert_eq!(Settings::decode("deadline-cranelift-component-x"), None);
    assert_eq!(Settings::decode("deadline-winch-component"), None);
    assert_eq!(Settings::decode("deadline-cranelift"), None);
}
