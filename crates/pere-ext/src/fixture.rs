//! Hand-assembled Wasm for the tests, so they need no guest build and no
//! text-format parser.

/// A core module with one function (an empty loop), an optional memory of
/// `memory_pages` minimum pages, and a custom section carrying `salt`, which
/// changes the content hash without changing the code.
pub(crate) fn module(salt: &[u8], memory_pages: Option<u8>) -> Vec<u8> {
    assert!(salt.len() < 80 && memory_pages.is_none_or(|p| p < 128));
    let mut wasm = b"\0asm\x01\0\0\0".to_vec();
    // Type section: one function type, no parameters and no results.
    wasm.extend_from_slice(&[0x01, 0x04, 0x01, 0x60, 0x00, 0x00]);
    // Function section: one function of type 0.
    wasm.extend_from_slice(&[0x03, 0x02, 0x01, 0x00]);
    if let Some(pages) = memory_pages {
        // Memory section: one memory, no maximum.
        wasm.extend_from_slice(&[0x05, 0x03, 0x01, 0x00, pages]);
    }
    // Code section: one body, no locals, `loop br 0 end end`.
    wasm.extend_from_slice(&[
        0x0a, 0x09, 0x01, 0x07, 0x00, 0x03, 0x40, 0x0c, 0x00, 0x0b, 0x0b,
    ]);
    // Custom section "salt".
    wasm.push(0x00);
    wasm.push(u8::try_from(5 + salt.len()).unwrap());
    wasm.push(4);
    wasm.extend_from_slice(b"salt");
    wasm.extend_from_slice(salt);
    wasm
}

/// A component that embeds [`module`] as its one core module.
pub(crate) fn component(salt: &[u8], memory_pages: Option<u8>) -> Vec<u8> {
    let inner = module(salt, memory_pages);
    let mut wasm = b"\0asm\x0d\0\x01\0".to_vec();
    // Core module section.
    wasm.push(0x01);
    wasm.push(u8::try_from(inner.len()).unwrap());
    wasm.extend_from_slice(&inner);
    wasm
}

/// A component that embeds [`module`] and instantiates it twice, so it
/// holds two of each of the module's memories.
pub(crate) fn component_instantiating_twice(salt: &[u8], memory_pages: Option<u8>) -> Vec<u8> {
    let mut wasm = component(salt, memory_pages);
    // Core instance section: two instances of core module 0, no arguments.
    wasm.extend_from_slice(&[0x02, 0x07, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00]);
    wasm
}
