//! Hand-assembled Wasm for the tests, so they need no guest build, no
//! text-format parser and no binaries in Git. Public, but hidden, under the
//! `cranelift` feature, because the viewer's extension tests use it too.

/// A core module with one function (an empty loop), an optional memory of
/// `memory_pages` minimum pages, and a custom section carrying `salt`, which
/// changes the content hash without changing the code.
pub fn module(salt: &[u8], memory_pages: Option<u8>) -> Vec<u8> {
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
pub fn component(salt: &[u8], memory_pages: Option<u8>) -> Vec<u8> {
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
pub fn component_instantiating_twice(salt: &[u8], memory_pages: Option<u8>) -> Vec<u8> {
    let mut wasm = component(salt, memory_pages);
    // Core instance section: two instances of core module 0, no arguments.
    wasm.extend_from_slice(&[0x02, 0x07, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00]);
    wasm
}

/// The names [`calls`] exports, each a component function without
/// parameters. `noop` returns 7; the others never return normally.
pub const CALLS: [&str; 6] = ["noop", "spin", "recurse", "grow", "grow-ignoring", "panic"];

/// A component for guest-call tests. Its core module has one memory of one
/// page and exports, lifted under the same names:
/// - `noop`: returns the `u32` 7;
/// - `spin`: loops forever (`loop br 0`), the runaway guest;
/// - `recurse`: calls itself until the stack overflows;
/// - `grow`: grows memory 16 pages at a time while growth succeeds, then
///   reaches `unreachable`, as a Rust guest panics on a failed allocation;
/// - `grow-ignoring`: grows memory 16 pages at a time forever, dropping
///   each result;
/// - `panic`: `unreachable`, which is what a Rust guest's panic compiles to.
pub fn calls() -> Vec<u8> {
    let mut module = b"\0asm\x01\0\0\0".to_vec();
    // Types: 0 is [] -> [], 1 is [] -> [i32].
    section(
        &mut module,
        1,
        &[0x02, 0x60, 0x00, 0x00, 0x60, 0x00, 0x01, 0x7f],
    );
    // Functions, in `CALLS` order.
    section(&mut module, 3, &[0x06, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00]);
    // One memory of one page, no maximum.
    section(&mut module, 5, &[0x01, 0x00, 0x01]);
    let mut exports = vec![u8::try_from(CALLS.len()).unwrap()];
    for (index, name) in CALLS.iter().enumerate() {
        name_bytes(&mut exports, name);
        exports.extend_from_slice(&[0x00, u8::try_from(index).unwrap()]);
    }
    section(&mut module, 7, &exports);
    let bodies: [&[u8]; 6] = [
        // i32.const 7
        &[0x41, 0x07],
        // loop br 0 end
        &[0x03, 0x40, 0x0c, 0x00, 0x0b],
        // call 2 (itself)
        &[0x10, 0x02],
        // loop (i32.const 16 memory.grow i32.const -1 i32.ne br_if 0) end unreachable
        &[
            0x03, 0x40, 0x41, 0x10, 0x40, 0x00, 0x41, 0x7f, 0x47, 0x0d, 0x00, 0x0b, 0x00,
        ],
        // loop (i32.const 16 memory.grow drop br 0) end
        &[0x03, 0x40, 0x41, 0x10, 0x40, 0x00, 0x1a, 0x0c, 0x00, 0x0b],
        // unreachable
        &[0x00],
    ];
    let mut code = vec![u8::try_from(bodies.len()).unwrap()];
    for body in bodies {
        // No locals, the body, `end`.
        leb(&mut code, body.len() + 2);
        code.push(0x00);
        code.extend_from_slice(body);
        code.push(0x0b);
    }
    section(&mut module, 10, &code);

    let mut wasm = b"\0asm\x0d\0\x01\0".to_vec();
    section(&mut wasm, 1, &module);
    // Core instance 0: module 0, no arguments.
    section(&mut wasm, 2, &[0x01, 0x00, 0x00, 0x00]);
    // Core functions 0..: the instance's exports, by name.
    let mut aliases = vec![u8::try_from(CALLS.len()).unwrap()];
    for name in CALLS {
        aliases.extend_from_slice(&[0x00, 0x00, 0x01, 0x00]);
        name_bytes(&mut aliases, name);
    }
    section(&mut wasm, 6, &aliases);
    // Component types: 0 is func() -> u32, 1 is func().
    section(
        &mut wasm,
        7,
        &[0x02, 0x40, 0x00, 0x00, 0x79, 0x40, 0x00, 0x01, 0x00],
    );
    // Lift each core function with no options.
    let mut lifts = vec![u8::try_from(CALLS.len()).unwrap()];
    for index in 0..CALLS.len() {
        let ty = u8::from(index != 0);
        lifts.extend_from_slice(&[0x00, 0x00, u8::try_from(index).unwrap(), 0x00, ty]);
    }
    section(&mut wasm, 8, &lifts);
    let mut exports = vec![u8::try_from(CALLS.len()).unwrap()];
    for (index, name) in CALLS.iter().enumerate() {
        exports.push(0x00);
        name_bytes(&mut exports, name);
        exports.extend_from_slice(&[0x01, u8::try_from(index).unwrap(), 0x00]);
    }
    section(&mut wasm, 11, &exports);
    wasm
}

fn section(wasm: &mut Vec<u8>, id: u8, body: &[u8]) {
    wasm.push(id);
    leb(wasm, body.len());
    wasm.extend_from_slice(body);
}

fn name_bytes(out: &mut Vec<u8>, name: &str) {
    leb(out, name.len());
    out.extend_from_slice(name.as_bytes());
}

/// Unsigned LEB128.
fn leb(out: &mut Vec<u8>, mut value: usize) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}
