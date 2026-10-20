//! Browser command admission: only the packaged rg may run as a single child.
use std::{ffi::OsStr, io, process::Command};

pub(super) fn unsupported(operation: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        format!("browser demo does not support {operation}"),
    )
}

pub(super) fn prepare(command: &mut Command) -> io::Result<()> {
    if ![OsStr::new("rg"), OsStr::new("/bin/rg")].contains(&command.get_program()) {
        return Err(unsupported("external programs other than packaged rg"));
    }
    let mut value = false;
    for argument in command.get_args() {
        if value {
            value = false;
            continue;
        }
        let bytes = argument.as_encoded_bytes();
        if bytes == b"--" {
            break;
        }
        if bytes == b"--pre"
            || bytes.starts_with(b"--pre=")
            || bytes.starts_with(b"--pre-glob")
            || bytes == b"--hostname-bin"
            || bytes.starts_with(b"--hostname-bin=")
            || bytes == b"--search-zip"
            || bytes.starts_with(b"--search-zip=")
        {
            return Err(unsupported("rg subprocess integrations"));
        }
        if bytes.starts_with(b"--") {
            value = matches!(
                bytes,
                b"--regexp"
                    | b"--file"
                    | b"--glob"
                    | b"--iglob"
                    | b"--ignore-file"
                    | b"--type"
                    | b"--type-not"
                    | b"--type-add"
                    | b"--type-clear"
                    | b"--encoding"
                    | b"--engine"
                    | b"--threads"
                    | b"--max-count"
                    | b"--max-columns"
                    | b"--max-filesize"
                    | b"--context"
                    | b"--before-context"
                    | b"--after-context"
                    | b"--context-separator"
                    | b"--field-context-separator"
                    | b"--field-match-separator"
                    | b"--replace"
                    | b"--sort"
                    | b"--sortr"
                    | b"--path-separator"
                    | b"--color"
                    | b"--colors"
                    | b"--hyperlink-format"
            );
        } else if bytes.starts_with(b"-") {
            for (index, flag) in bytes.iter().copied().enumerate().skip(1) {
                if flag == b'z' {
                    return Err(unsupported("rg subprocess integrations"));
                }
                // A short option's value consumes the rest of this argument,
                // or the next one. Never interpret its pattern as more flags.
                if b"efgtrEmMABCj".contains(&flag) {
                    value = index + 1 == bytes.len();
                    break;
                }
            }
        }
    }
    // rg reads no configuration unless this variable names one. Remove it
    // rather than appending --no-config after a caller's possible `--`.
    command.env_remove("RIPGREP_CONFIG_PATH");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admits_search_and_listing_without_changing_arguments() {
        let mut command = Command::new("rg");
        command
            .args(["--no-config", "--regexp", "--pre=literal", "--", "-z"])
            .env("RIPGREP_CONFIG_PATH", "/unsafe-config");
        let arguments: Vec<_> = command.get_args().map(OsStr::to_owned).collect();
        prepare(&mut command).unwrap();
        assert_eq!(command.get_args().collect::<Vec<_>>(), arguments);
        assert!(command
            .get_envs()
            .any(|(name, value)| name == "RIPGREP_CONFIG_PATH" && value.is_none()));
        let mut listing = Command::new("/bin/rg");
        listing.args(["--files", "--null", "-g", "!**/target/**"]);
        prepare(&mut listing).unwrap();
        for arguments in [
            vec!["-e-z"],
            vec!["-e", "--pre=literal"],
            vec!["--", "--pre=filename"],
        ] {
            let mut search = Command::new("rg");
            search.args(arguments);
            prepare(&mut search).unwrap();
        }
    }

    #[test]
    fn rejects_programs_and_ripgrep_descendant_launchers() {
        for program in ["sh", "git", "/workspace/rg", "rg-other"] {
            assert_eq!(
                prepare(&mut Command::new(program)).unwrap_err().kind(),
                io::ErrorKind::Unsupported
            );
        }
        for arguments in [
            vec!["--pre", "helper"],
            vec!["--pre=helper"],
            vec!["--pre-glob=*.pdf"],
            vec!["--hostname-bin=helper"],
            vec!["--hostname-bin", "helper"],
            vec!["--search-zip"],
            vec!["-z"],
            vec!["-lz"],
            vec!["-ze", "pattern"],
        ] {
            let mut command = Command::new("rg");
            command.args(arguments);
            assert_eq!(
                prepare(&mut command).unwrap_err().kind(),
                io::ErrorKind::Unsupported
            );
        }
    }
}
