//! Neutralize terminal controls once at the input boundary. Keep byte offsets
//! stable so links, outlines, and search locations still refer to source bytes.

use std::borrow::Cow;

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
}
