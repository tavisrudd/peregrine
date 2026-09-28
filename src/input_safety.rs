//! Neutralize terminal controls once at the input boundary. Keep byte offsets
//! stable so links, outlines, and search locations still refer to source bytes.

use std::{
    borrow::Cow,
    fs::File,
    io::{self, Read},
    path::Path,
};

const TEXT_SAMPLE_BYTES: usize = 8 * 1024;

pub(crate) fn looks_binary(bytes: &[u8]) -> bool {
    let sample = &bytes[..bytes.len().min(TEXT_SAMPLE_BYTES)];
    if sample.contains(&0)
        || std::str::from_utf8(sample)
            .err()
            .is_some_and(|error| error.error_len().is_some())
    {
        return true;
    }
    let controls = sample
        .iter()
        .filter(|byte| {
            (**byte < 0x20 && !matches!(**byte, b'\n' | b'\r' | b'\t')) || **byte == 0x7f
        })
        .count();
    controls >= 4 && controls * 100 >= sample.len()
}

pub(crate) fn read_text_bytes(path: &Path) -> io::Result<Vec<u8>> {
    let mut file = File::open(path)?;
    let mut sample = [0_u8; TEXT_SAMPLE_BYTES];
    let sampled = file.read(&mut sample)?;
    if looks_binary(&sample[..sampled]) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{} is a binary file", path.display()),
        ));
    }
    let mut bytes = Vec::with_capacity(sampled);
    bytes.extend_from_slice(&sample[..sampled]);
    file.read_to_end(&mut bytes)?;
    if looks_binary(&bytes) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{} is a binary file", path.display()),
        ));
    }
    Ok(bytes)
}

fn unsafe_control(bytes: &[u8], index: usize) -> usize {
    let byte = bytes[index];
    if byte == 0xC2
        && bytes
            .get(index + 1)
            .is_some_and(|next| (0x80..=0x9F).contains(next))
    {
        return 2;
    }
    if (byte < 0x20 && !matches!(byte, b'\n' | b'\r' | b'\t')) || byte == 0x7F {
        return 1;
    }
    0
}

pub(crate) fn sanitize_bytes(bytes: &mut [u8]) -> bool {
    let mut changed = false;
    let mut index = 0;
    while index < bytes.len() {
        let count = unsafe_control(bytes, index);
        if count == 0 {
            index += 1;
            continue;
        }
        bytes[index..index + count].fill(b'?');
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

pub(crate) fn sanitize_owned(text: String) -> String {
    sanitize_text(Cow::Owned(text)).into_owned()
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
    fn file_reader_rejects_binary_before_returning_bytes() {
        let path = std::env::temp_dir().join(format!("ov-binary-input-{}.dat", std::process::id()));
        std::fs::write(&path, b"source-looking header\n\0binary payload").unwrap();
        let error = read_text_bytes(&path).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(error.to_string().contains("binary file"));
        std::fs::remove_file(path).unwrap();
    }
}
