//! The recorded table of every built-in major mode's own key bindings and
//! `M-x` listing. It pins what the mode descriptors register, so a change
//! to how a descriptor names its commands cannot change them unnoticed.
//! After an intended change to a mode's keys or commands, regenerate the
//! table with `PERE_BLESS_MAJOR_BINDINGS=1` and review the diff.

use super::*;
use crate::tui::help::CommandBindings;
use crate::tui::keymap::BindingInputs;

const RECORDED: &str = include_str!("major_bindings.txt");

/// A command as the registry records it: its qualified name and argument.
fn recorded(registry: &Registry, command: Command) -> String {
    let recorded = registry.encode(command).unwrap();
    match recorded.argument {
        Some(argument) => format!("{} {argument}", recorded.name),
        None => recorded.name,
    }
}

/// What `M-x` lists in a buffer of `mode`, with the keys it shows.
fn m_x(keymap: &Keymap, mode: &'static MajorMode) -> Vec<String> {
    let context = open_context(mode);
    let bindings = CommandBindings::for_hosted(keymap, mode, None, BindingInputs::Keyboard);
    let stack = CommandStack::new(&context, keymap.registry());
    let catalog = crate::test_fixtures::CATALOG.clone();
    let modes = catalog.mode_commands().map(Command::SetMajorMode);
    let mut seen: Vec<Command> = Vec::new();
    let mut out = Vec::new();
    for command in stack.commands().chain(modes) {
        if command.available(&context) && !seen.iter().any(|s| s.is_same_command(command)) {
            seen.push(command);
            out.push(format!(
                "{} [{}]",
                recorded(keymap.registry(), command),
                bindings.keys_of(command)
            ));
        }
    }
    out.sort();
    out
}

fn table() -> String {
    let keymap = Keymap::document_defaults(crate::test_fixtures::catalog());
    let registry = keymap.registry();
    let base = m_x(&keymap, &pere_syntax::prog::FUNDAMENTAL_MODE);
    let mut out = String::from("* M-x in core/fundamental-mode\n");
    for line in &base {
        out.push_str(&format!("  {line}\n"));
    }
    // Sections in name order, so the table does not depend on the order
    // the mode packages list their modes in.
    let mut modes: Vec<&'static MajorMode> = builtin_modes().to_vec();
    modes.sort_by_key(|mode| mode.name.render(NameDisplay::Qualified));
    for mode in modes {
        let mut own: Vec<String> = keymap
            .bindings(Scope::Major(mode.name))
            .into_iter()
            .map(|(keys, command)| format!("  bind {keys} -> {}", recorded(registry, command)))
            .collect();
        own.sort();
        let listed = m_x(&keymap, mode);
        let added = listed.iter().filter(|line| !base.contains(line));
        let removed = base.iter().filter(|line| !listed.contains(line));
        let mut lines = own;
        lines.extend(added.map(|line| format!("  m-x + {line}")));
        lines.extend(removed.map(|line| format!("  m-x - {line}")));
        if !lines.is_empty() {
            out.push_str(&format!("* {}\n", mode.name.render(NameDisplay::Qualified)));
            for line in lines {
                out.push_str(&line);
                out.push('\n');
            }
        }
    }
    out
}

#[test]
fn major_mode_bindings_and_m_x_match_the_recorded_table() {
    let table = table();
    if std::env::var_os("PERE_BLESS_MAJOR_BINDINGS").is_some() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/tui/keymap/registry/tests/major_bindings.txt"
        );
        std::fs::write(path, &table).unwrap();
        return;
    }
    if table != RECORDED {
        let differing: Vec<_> = table
            .lines()
            .zip(RECORDED.lines())
            .filter(|(now, before)| now != before)
            .take(10)
            .collect();
        panic!(
            "major-mode bindings or M-x changed ({} lines now, {} recorded); first differences: {differing:#?}",
            table.lines().count(),
            RECORDED.lines().count()
        );
    }
}
