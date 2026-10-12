//! Bounded text reads with shared binary admission and UTF-8 repair.
//! Pure sanitation and byte interpretation live in [`crate::text`].

use crate::text::{looks_binary, replace_invalid_utf8, TEXT_SAMPLE_BYTES};
use std::{
    fs::File,
    io::{self, Read},
    path::Path,
};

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::sanitize_bytes;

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
