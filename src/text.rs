//! Pure text and byte utilities shared by input and presentation.

/// End of the escape sequence starting at `start` (an ESC byte). CSI ends at
/// its final byte, or before the first byte that cannot belong to it; OSC,
/// DCS, APC, PM and SOS strings end after BEL or ST; any other escape is two
/// bytes long.
pub(crate) fn escape_end(row: &[u8], start: usize) -> usize {
    let Some(&kind) = row.get(start + 1) else {
        return start + 1;
    };
    match kind {
        b'[' => {
            let mut index = start + 2;
            while let Some(&byte) = row.get(index) {
                if (0x40..=0x7E).contains(&byte) {
                    return index + 1;
                }
                if !(0x20..=0x3F).contains(&byte) {
                    return index;
                }
                index += 1;
            }
            row.len()
        }
        b']' | b'P' | b'_' | b'^' | b'X' => {
            let mut index = start + 2;
            while let Some(&byte) = row.get(index) {
                if byte == 0x07 {
                    return index + 1;
                }
                if byte == 0x1B {
                    return if row.get(index + 1) == Some(&b'\\') {
                        index + 2
                    } else {
                        index
                    };
                }
                index += 1;
            }
            row.len()
        }
        0x20..=0x7E => start + 2,
        _ => start + 1,
    }
}

/// Remove every escape sequence, using the same sequence grammar as the row
/// backstop ([`escape_end`]).
pub(crate) fn strip_ansi(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    let mut index = 0;
    while let Some(offset) = bytes[index..].iter().position(|byte| *byte == 0x1B) {
        let start = index + offset;
        out.push_str(&text[copied..start]);
        index = escape_end(bytes, start);
        copied = index;
    }
    out.push_str(&text[copied..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_ansi_ends_every_escape_at_its_own_end() {
        assert_eq!(strip_ansi("\x1b[0Kabc m x"), "abc m x");
        assert_eq!(strip_ansi("\x1b[1;31mred\x1b[0m plain"), "red plain");
        assert_eq!(
            strip_ansi("a\x1b]8;;file:///x\x1b\\link\x1b]8;;\x07b"),
            "alinkb"
        );
        assert_eq!(strip_ansi("lone\x1b"), "lone");
        assert_eq!(strip_ansi("é\x1bé"), "éé");
    }
}
