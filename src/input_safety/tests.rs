use super::*;
use pere_text::sanitize_bytes;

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

    let path = std::env::temp_dir().join(format!("pere-late-c1-{}.rs", std::process::id()));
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
    let path = std::env::temp_dir().join(format!("pere-ctl-text-{}.txt", std::process::id()));
    std::fs::write(&path, b"a\x1bb\x1bc\x1bd\x1b plain text\n").unwrap();
    let mut bytes = read_text_bytes(&path).unwrap();
    std::fs::remove_file(path).unwrap();
    sanitize_bytes(&mut bytes);
    assert_eq!(bytes, b"a?b?c?d? plain text\n");
}

#[test]
fn file_reader_rejects_binary_before_returning_bytes() {
    let path = std::env::temp_dir().join(format!("pere-binary-input-{}.dat", std::process::id()));
    std::fs::write(&path, b"source-looking header\n\0binary payload").unwrap();
    let error = read_text_bytes(&path).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert!(error.to_string().contains("binary file"));
    std::fs::remove_file(path).unwrap();
}
