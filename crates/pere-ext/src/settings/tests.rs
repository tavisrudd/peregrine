use super::*;

#[test]
fn settings_round_trip_through_their_text_form() {
    for mode in [Mode::Deadline, Mode::Free] {
        for kind in [Kind::Component, Kind::Module] {
            let settings = Settings::new(mode, Compiler::Cranelift, kind);
            assert_eq!(Settings::decode(settings.encode()), Some(settings));
        }
    }
    assert_eq!(
        Settings::new(Mode::Deadline, Compiler::Cranelift, Kind::Component).encode(),
        "deadline-cranelift-component"
    );
    assert_eq!(Settings::decode("deadline-cranelift-component-x"), None);
    assert_eq!(Settings::decode("deadline-winch-component"), None);
    assert_eq!(Settings::decode("deadline-cranelift"), None);
}
