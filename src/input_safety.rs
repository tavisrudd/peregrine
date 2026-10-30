//! Bounded text reads with shared binary admission and UTF-8 repair.
//! Pure sanitation and byte interpretation live in [`pere_text`].

use pere_text::{looks_binary, replace_invalid_utf8, TEXT_SAMPLE_BYTES};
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
mod tests;
