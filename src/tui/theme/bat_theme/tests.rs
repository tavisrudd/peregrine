use super::*;
use std::collections::HashMap;

/// The theme chosen by `vars` and files at `files`, with `HOME=/home/u`.
fn chosen(vars: &[(&str, &str)], files: &[(&str, &str)]) -> Option<BatTheme> {
    let vars: HashMap<String, String> = [("HOME", "/home/u")]
        .iter()
        .chain(vars)
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect();
    let files: HashMap<PathBuf, String> = files
        .iter()
        .map(|(path, text)| (PathBuf::from(path), (*text).to_owned()))
        .collect();
    user_bat_theme(
        |name| vars.get(name).cloned(),
        |path| files.get(path).cloned(),
    )
}

fn name(vars: &[(&str, &str)], files: &[(&str, &str)]) -> Option<String> {
    chosen(vars, files).map(|theme| theme.name)
}

const USER_CONFIG: &str = "/home/u/.config/bat/config";

#[test]
fn no_theme_setting_leaves_the_default() {
    assert_eq!(chosen(&[], &[]), None);
    let config = "# a comment\n--style=plain\n--paging never\n";
    assert_eq!(chosen(&[], &[(USER_CONFIG, config)]), None);
}

#[test]
fn bat_theme_names_the_theme() {
    assert_eq!(
        chosen(&[("BAT_THEME", "Monokai Extended Bright")], &[]),
        Some(BatTheme {
            name: "Monokai Extended Bright".to_owned(),
            source: "BAT_THEME".to_owned(),
        })
    );
}

#[test]
fn config_file_options_in_both_spellings_and_quotings() {
    for line in [
        "--theme=\"Solarized (dark)\"",
        "--theme='Solarized (dark)'",
        "--theme \"Solarized (dark)\"",
        "--theme=Solarized\\ (dark)",
        "--italic-text=always --theme=\"Solarized (dark)\"",
    ] {
        let config = format!("# Specify desired highlighting theme\n{line}\n");
        assert_eq!(
            name(&[], &[(USER_CONFIG, &config)]).as_deref(),
            Some("Solarized (dark)"),
            "{line}"
        );
    }
    let theme = chosen(&[], &[(USER_CONFIG, "--theme=TwoDark\n")]).unwrap();
    assert!(
        theme.source.ends_with(".config/bat/config"),
        "{}",
        theme.source
    );
}

#[test]
fn later_settings_win_in_bats_order() {
    let system = ("/etc/bat/config", "--theme=Nord\n");
    assert_eq!(name(&[], &[system]).as_deref(), Some("Nord"));
    let user = (USER_CONFIG, "--theme=TwoDark\n");
    assert_eq!(name(&[], &[system, user]).as_deref(), Some("TwoDark"));
    let env = [("BAT_THEME", "Dracula")];
    assert_eq!(name(&env, &[system, user]).as_deref(), Some("Dracula"));
    // `$BAT_OPTS` replaces both files.
    let opts = [("BAT_OPTS", "--theme=GitHub")];
    assert_eq!(name(&opts, &[system, user]).as_deref(), Some("GitHub"));
    // An empty variable sets nothing.
    let empty = [("BAT_THEME", "")];
    assert_eq!(name(&empty, &[user]).as_deref(), Some("TwoDark"));
}

#[test]
fn config_file_location_follows_bat() {
    let config = "--theme=Nord\n";
    let at = |vars: &[(&str, &str)], path: &str| name(vars, &[(path, config)]);
    let explicit = [("BAT_CONFIG_PATH", "/etc/mine")];
    assert_eq!(at(&explicit, "/etc/mine").as_deref(), Some("Nord"));
    let dir = [("BAT_CONFIG_DIR", "/opt/bat")];
    assert_eq!(at(&dir, "/opt/bat/config").as_deref(), Some("Nord"));
    let xdg = [("XDG_CONFIG_HOME", "/xdg")];
    assert_eq!(at(&xdg, "/xdg/bat/config").as_deref(), Some("Nord"));
    assert_eq!(at(&xdg, USER_CONFIG), None);
    // A relative XDG directory is ignored, as the XDG spec says.
    let relative = [("XDG_CONFIG_HOME", "xdg")];
    assert_eq!(at(&relative, USER_CONFIG).as_deref(), Some("Nord"));
}

#[test]
fn dark_and_light_preferences_without_a_terminal_query() {
    let dark = [("BAT_THEME_DARK", "Nord"), ("BAT_THEME_LIGHT", "GitHub")];
    // `auto`, bat's default, takes the dark theme.
    assert_eq!(
        chosen(&dark, &[]),
        Some(BatTheme {
            name: "Nord".to_owned(),
            source: "BAT_THEME_DARK".to_owned(),
        })
    );
    let light = [("BAT_THEME", "light"), dark[0], dark[1]];
    assert_eq!(name(&light, &[]).as_deref(), Some("GitHub"));
    // A preference with no theme for it takes bat's default for it.
    assert_eq!(
        name(&[("BAT_THEME", "light")], &[]).as_deref(),
        Some("Monokai Extended Light")
    );
    assert_eq!(
        name(&[("BAT_THEME", "default")], &[]).as_deref(),
        Some("Monokai Extended")
    );
}

#[test]
fn shell_words_split_like_a_shell() {
    assert_eq!(
        shell_words("  a  'b c' \"d \\\" e\" f\\ g "),
        ["a", "b c", "d \" e", "f g"]
    );
    assert_eq!(shell_words("''"), [""]);
    assert!(shell_words("   ").is_empty());
}

/// Start-up captures only [`VARIABLES`], so every variable read must be one.
#[test]
fn every_variable_read_is_captured() {
    let read = std::cell::RefCell::new(Vec::new());
    for opts in [None, Some("--theme=Nord")] {
        user_bat_theme(
            |name| {
                read.borrow_mut().push(name.to_owned());
                (name == "BAT_OPTS").then_some(opts?.to_owned())
            },
            |_| None,
        );
    }
    let read = read.into_inner();
    assert!(read.iter().any(|name| name == "BAT_CONFIG_DIR"), "{read:?}");
    for name in &read {
        assert!(VARIABLES.contains(&name.as_str()), "{name} is not captured");
    }
}
