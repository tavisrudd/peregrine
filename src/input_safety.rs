//! Neutralize terminal controls. File and metadata text is sanitized once at
//! the input boundary, keeping byte offsets stable so links, outlines, and
//! search locations still refer to source bytes. Labels built from untrusted
//! text (paths, decoded outline keys, external tool messages) use
//! [`sanitize_label`]. As a backstop, the frame canvas decodes only SGR
//! sequences from the text it is given and drops every other escape
//! sequence and control character, so nothing can reach the terminal
//! except the cells the program drew.

use std::{
    borrow::Cow,
    fs::File,
    io::{self, Read},
    path::Path,
};

const TEXT_SAMPLE_BYTES: usize = 8 * 1024;

/// Bytes of invalid UTF-8 in `sample`. A sequence cut off at the end of the
/// sample is not counted: the sample boundary can split a valid character.
fn invalid_utf8_bytes(sample: &[u8]) -> usize {
    let mut invalid = 0;
    let mut start = 0;
    while let Err(error) = std::str::from_utf8(&sample[start..]) {
        let Some(length) = error.error_len() else {
            break;
        };
        invalid += length;
        start += error.valid_up_to() + length;
    }
    invalid
}

/// Whether the leading sample of a file is binary rather than text. Binary
/// means a NUL byte (compiled code, most images, UTF-16 text), a UTF-16 byte
/// order mark, more than a tenth of the bytes invalid UTF-8, or more than
/// half of them control characters. Text with fewer stray bytes is shown
/// with each control character and invalid byte as `?` (see
/// [`sanitize_bytes`]).
pub(crate) fn looks_binary(bytes: &[u8]) -> bool {
    let sample = &bytes[..bytes.len().min(TEXT_SAMPLE_BYTES)];
    if sample.contains(&0) || sample.starts_with(b"\xff\xfe") || sample.starts_with(b"\xfe\xff") {
        return true;
    }
    if invalid_utf8_bytes(sample) * 10 > sample.len() {
        return true;
    }
    let controls = sample
        .iter()
        .filter(|byte| {
            (**byte < 0x20 && !matches!(**byte, b'\n' | b'\r' | b'\t')) || **byte == 0x7f
        })
        .count();
    controls * 2 > sample.len()
}

pub(crate) fn read_text_bytes(path: &Path) -> io::Result<Vec<u8>> {
    if let Some(bytes) = crate::paths::stdin_bytes(path) {
        return Ok(bytes);
    }
    read_text(File::open(path)?)
}

/// All the text `reader` holds, refusing binary content and replacing
/// invalid UTF-8 (see [`replace_invalid_utf8`]).
pub(crate) fn read_text(mut file: impl Read) -> io::Result<Vec<u8>> {
    read_text_checked(&mut file, || Ok(()))
}

/// Read text in bounded chunks, checking cancellation between each read.
pub(crate) fn read_text_checked(
    mut file: impl Read,
    mut check: impl FnMut() -> io::Result<()>,
) -> io::Result<Vec<u8>> {
    check()?;
    let mut sample = [0_u8; TEXT_SAMPLE_BYTES];
    let sampled = file.read(&mut sample)?;
    if looks_binary(&sample[..sampled]) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "binary file"));
    }
    let mut bytes = Vec::with_capacity(sampled);
    bytes.extend_from_slice(&sample[..sampled]);
    let mut chunk = [0_u8; 64 * 1024];
    loop {
        check()?;
        let count = file.read(&mut chunk)?;
        if count == 0 {
            break;
        }
        bytes.extend_from_slice(&chunk[..count]);
    }
    // The sample check already covered the first block unless the first read
    // came back short.
    if sampled < TEXT_SAMPLE_BYTES && bytes.len() > sampled && looks_binary(&bytes) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "binary file"));
    }
    replace_invalid_utf8(&mut bytes);
    Ok(bytes)
}

/// Replace every byte of each invalid UTF-8 sequence with `?`, keeping byte
/// offsets. `looks_binary` only checks a leading sample, so without this a
/// raw 8-bit C1 byte (0x9B CSI, 0x9D OSC) later in a file would reach the
/// terminal on output paths that write bytes as they are.
pub(crate) fn replace_invalid_utf8(bytes: &mut [u8]) -> bool {
    let mut changed = false;
    let mut start = 0;
    while let Err(error) = std::str::from_utf8(&bytes[start..]) {
        let bad = start + error.valid_up_to();
        let end = error.error_len().map_or(bytes.len(), |length| bad + length);
        bytes[bad..end].fill(b'?');
        changed = true;
        start = end;
    }
    changed
}

/// Whether the three bytes at `index` encode a bidi embedding, override or
/// isolate control: U+202A to U+202E or U+2066 to U+2069.
fn bidi_control_at(bytes: &[u8], index: usize) -> bool {
    bytes[index] == 0xE2
        && match bytes.get(index + 1) {
            Some(0x80) => bytes
                .get(index + 2)
                .is_some_and(|last| (0xAA..=0xAE).contains(last)),
            Some(0x81) => bytes
                .get(index + 2)
                .is_some_and(|last| (0xA6..=0xA9).contains(last)),
            _ => false,
        }
}

fn is_bidi_control(ch: char) -> bool {
    matches!(ch, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

/// Byte length of the unsafe sequence at `index`, or 0 when the byte is safe.
/// Unsafe: C0 controls other than newline and tab, a carriage return not
/// followed by a newline, DEL, C1 controls, and bidi controls.
pub(crate) fn unsafe_control(bytes: &[u8], index: usize) -> usize {
    let byte = bytes[index];
    if byte == 0xC2
        && bytes
            .get(index + 1)
            .is_some_and(|next| (0x80..=0x9F).contains(next))
    {
        return 2;
    }
    if bidi_control_at(bytes, index) {
        return 3;
    }
    if byte == b'\r' {
        // A bare carriage return would move the cursor back to column 0 and
        // let later text overwrite earlier text. CRLF line ends stay.
        return usize::from(bytes.get(index + 1) != Some(&b'\n'));
    }
    if (byte < 0x20 && !matches!(byte, b'\n' | b'\t')) || byte == 0x7F {
        return 1;
    }
    0
}

/// Replace unsafe controls in place. Single-byte and C1 controls become `?`;
/// a bidi control becomes U+FFFD, which has the same UTF-8 length. Byte
/// offsets therefore never move.
pub(crate) fn sanitize_bytes(bytes: &mut [u8]) -> bool {
    let mut changed = replace_invalid_utf8(bytes);
    let mut index = 0;
    while index < bytes.len() {
        let count = unsafe_control(bytes, index);
        if count == 0 {
            index += 1;
            continue;
        }
        if count == 3 {
            bytes[index..index + 3].copy_from_slice("\u{FFFD}".as_bytes());
        } else {
            bytes[index..index + count].fill(b'?');
        }
        index += count;
        changed = true;
    }
    changed
}

pub(crate) fn sanitize_text(text: Cow<'_, str>) -> Cow<'_, str> {
    if !(0..text.len()).any(|index| unsafe_control(text.as_bytes(), index) != 0) {
        return text;
    }
    let mut bytes = text.into_owned().into_bytes();
    sanitize_bytes(&mut bytes);
    Cow::Owned(String::from_utf8(bytes).expect("sanitizing valid UTF-8 preserves validity"))
}

fn label_unsafe(ch: char) -> bool {
    ch.is_control() || is_bidi_control(ch)
}

/// Make untrusted text safe to show as a one-line label, such as a file name,
/// a decoded JSON key or an `rg` snippet. A tab becomes a space; every other
/// control character, C1 control and bidi control becomes `?`. Clean text is
/// returned borrowed.
pub(crate) fn sanitize_label(text: &str) -> Cow<'_, str> {
    if !text.chars().any(label_unsafe) {
        return Cow::Borrowed(text);
    }
    Cow::Owned(
        text.chars()
            .map(|ch| match ch {
                '\t' => ' ',
                ch if label_unsafe(ch) => '?',
                ch => ch,
            })
            .collect(),
    )
}

pub(crate) fn sanitize_label_owned(text: String) -> String {
    if text.chars().any(label_unsafe) {
        sanitize_label(&text).into_owned()
    } else {
        text
    }
}

/// A one-line, sanitized message from an external tool's stderr.
pub(crate) fn external_message(bytes: &[u8]) -> String {
    sanitize_label_owned(String::from_utf8_lossy(bytes).trim().replace('\n', " "))
}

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn controls_are_neutralized_without_changing_offsets() {
        let source = "one\x1b[31m\nheading\u{009b}2m\tend";
        let safe = sanitize_text(Cow::Borrowed(source));
        assert_eq!(safe.len(), source.len());
        assert_eq!(safe.find("heading"), source.find("heading"));
        assert!(!safe.contains('\x1b'));
        assert!(!safe.contains('\u{009b}'));
        assert!(safe.contains('\n'));
        assert!(safe.contains('\t'));
    }

    #[test]
    fn bare_carriage_return_and_bidi_are_replaced_in_place() {
        let source = "rm -rf / is dangerous\rSAFE TEXT\r\nbidi \u{202E}reversed\u{2069} end\r";
        let safe = sanitize_text(Cow::Borrowed(source));
        assert_eq!(safe.len(), source.len());
        assert_eq!(safe.find("SAFE TEXT"), source.find("SAFE TEXT"));
        assert!(safe.contains("dangerous?SAFE TEXT\r\n"));
        assert!(safe.ends_with("end?"));
        assert!(!safe.contains('\u{202E}'));
        assert!(!safe.contains('\u{2069}'));
        assert!(safe.contains("\u{FFFD}reversed\u{FFFD}"));
    }

    #[test]
    fn late_invalid_utf8_and_raw_c1_bytes_are_replaced() {
        let mut bytes = "fn x() {}\n".repeat(2000).into_bytes();
        let tail = bytes.len();
        bytes.extend_from_slice(b"// \x9b2J \x9d0;TITLE\x07 \xc3 end\n");
        let mut sanitized = bytes.clone();
        assert!(sanitize_bytes(&mut sanitized));
        assert_eq!(sanitized.len(), bytes.len());
        assert_eq!(&sanitized[tail..], b"// ?2J ?0;TITLE? ? end\n");
        assert!(std::str::from_utf8(&sanitized).is_ok());

        let path = std::env::temp_dir().join(format!("ov-late-c1-{}.rs", std::process::id()));
        std::fs::write(&path, &bytes).unwrap();
        let read = read_text_bytes(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        assert!(std::str::from_utf8(&read).is_ok());
        assert!(!read.contains(&0x9b) && !read.contains(&0x9d));
        let mut truncated = b"ok \xe2\x80".to_vec();
        assert!(replace_invalid_utf8(&mut truncated));
        assert_eq!(truncated, b"ok ??");
    }

    #[test]
    fn labels_replace_every_control() {
        let name = "evil\x1b]2;PWNED\x07\tname\r\n\u{009b}31m\u{202E}.txt";
        let label = sanitize_label(name);
        assert_eq!(label, "evil?]2;PWNED? name???31m?.txt");
        assert!(matches!(sanitize_label("plain/name.org"), Cow::Borrowed(_)));
        assert_eq!(sanitize_label_owned("a\x1bb".to_owned()), "a?b");
        assert_eq!(
            external_message(b"fatal: bad\x1b]2;x\x07\nhint: more\n"),
            "fatal: bad?]2;x? hint: more"
        );
    }

    #[test]
    fn clean_text_stays_borrowed() {
        assert!(matches!(
            sanitize_text(Cow::Borrowed("plain\ntext")),
            Cow::Borrowed(_)
        ));
    }

    #[test]
    fn binary_detection_rejects_bytecode_and_accepts_source() {
        assert!(looks_binary(b"\xa7\r\r\n\0\0\0\0python bytecode"));
        assert!(looks_binary(b"\xff\xfeinvalid utf8"));
        assert!(!looks_binary(b"fn main() { println!(\"hello\"); }\n"));
        assert!(!looks_binary("α = 1\n".as_bytes()));
    }

    #[test]
    fn binary_detection_boundary() {
        // Text with a few terminal controls, CRLF line ends or stray Latin-1
        // bytes is text; it is shown sanitized.
        assert!(!looks_binary(b"a\x1bb\x1bc\x1bd\x1b plain text\n"));
        assert!(!looks_binary(b"ding\x07\x07\x07\x07 done\n"));
        assert!(!looks_binary(b"\x1b[31mred\x1b[0m \x1b[1mbold\x1b[0m\n"));
        assert!(!looks_binary(b"line one\r\nline two\r\n\r\n"));
        assert!(!looks_binary(
            b"caf\xe9 cr\xe8me br\xfbl\xe9e, then plain words for the rest of it\n"
        ));
        assert!(!looks_binary(b""));
        // A multibyte character cut off by the sample boundary is not invalid.
        let mut long = "é".repeat(TEXT_SAMPLE_BYTES);
        long.push('\n');
        assert!(!looks_binary(&long.as_bytes()[1..]));
        assert!(!looks_binary(long.as_bytes()));

        // UTF-16, images, compiled code and mostly-control data are binary.
        assert!(looks_binary(b"\xff\xfeh\0i\0\n\0"));
        assert!(looks_binary(b"\xfe\xff\0h\0i"));
        assert!(looks_binary(b"\xff\xfe\x2d\x4e\x87\x65")); // 中文 without NUL
        assert!(looks_binary(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"));
        assert!(looks_binary(b"\xff\xd8\xff\xe0\0\x10JFIF\0"));
        assert!(looks_binary(b"GIF89a\x01\0\x01\0\x80\0\0"));
        assert!(looks_binary(b"\x7fELF\x02\x01\x01\0\0\0\0\0\0\0\0\0"));
        assert!(looks_binary(b"\xcf\xfa\xed\xfe\x07\0\0\x01"));
        assert!(looks_binary(b"\x1b\x1b\x1b\x07\x08 x\x01\x02"));
        let random: Vec<u8> = (0..4096_u32)
            .map(|index| (index.wrapping_mul(2_654_435_761) >> 13) as u8 | 0x80)
            .collect();
        assert!(looks_binary(&random));
    }

    #[test]
    fn file_reader_shows_text_with_controls_sanitized() {
        let path = std::env::temp_dir().join(format!("ov-ctl-text-{}.txt", std::process::id()));
        std::fs::write(&path, b"a\x1bb\x1bc\x1bd\x1b plain text\n").unwrap();
        let mut bytes = read_text_bytes(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        sanitize_bytes(&mut bytes);
        assert_eq!(bytes, b"a?b?c?d? plain text\n");
    }

    #[test]
    fn file_reader_rejects_binary_before_returning_bytes() {
        let path = std::env::temp_dir().join(format!("ov-binary-input-{}.dat", std::process::id()));
        std::fs::write(&path, b"source-looking header\n\0binary payload").unwrap();
        let error = read_text_bytes(&path).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(error.to_string().contains("binary file"));
        std::fs::remove_file(path).unwrap();
    }
}
