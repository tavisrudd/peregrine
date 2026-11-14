//! Compare reuse with no application-owned blocks remaining between rounds.
use std::alloc::{GlobalAlloc, Layout, System};

// Match the viewer: Rust runtime and thread metadata also use mimalloc.
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

const ROUNDS: usize = 8;
const BYTES: usize = 2 * 1024 * 1024;

fn pages() -> usize {
    core::arch::wasm32::memory_size(0)
}

fn cycle(allocator: &impl GlobalAlloc, collect: bool) {
    let layout = Layout::from_size_align(BYTES, 16).unwrap();
    // SAFETY: this probe owns the allocation, touches only its layout and
    // returns it to the same allocator before starting the next round.
    unsafe {
        let pointer = allocator.alloc(layout);
        assert!(!pointer.is_null());
        std::ptr::write_bytes(pointer, 0x5a, BYTES);
        std::hint::black_box(std::slice::from_raw_parts(pointer, BYTES));
        allocator.dealloc(pointer, layout);
        if collect {
            unsafe extern "C" {
                fn mi_collect(force: bool);
            }
            mi_collect(true);
        }
    }
}

fn measure(label: &str, allocator: &impl GlobalAlloc, collect: bool) {
    cycle(allocator, collect);
    let before = pages();
    for _ in 0..ROUNDS {
        cycle(allocator, collect);
    }
    let after = pages();
    println!(
        "MEMORY {label}: rounds={ROUNDS} block_bytes={BYTES} live_blocks=0 before_kib={} after_kib={} growth_kib={}",
        before * 64,
        after * 64,
        (after - before) * 64
    );
}

fn measure_threads(label: &str, mimalloc: bool, done: bool) {
    let run = move || {
        std::thread::spawn(move || {
            if mimalloc {
                cycle(&mimalloc::MiMalloc, true);
            } else {
                cycle(&System, false);
            }
            if done {
                unsafe extern "C" {
                    fn mi_thread_done();
                }
                // SAFETY: no probe-owned allocation remains on this thread.
                unsafe {
                    mi_thread_done();
                }
            }
        })
        .join()
        .unwrap()
    };
    run();
    let before = pages();
    for _ in 0..ROUNDS {
        run();
    }
    let after = pages();
    println!(
        "MEMORY {label}: rounds={ROUNDS} live_blocks=0 before_kib={} after_kib={} growth_kib={}",
        before * 64,
        after * 64,
        (after - before) * 64
    );
}

fn measure_bulk(label: &str, allocator: &impl GlobalAlloc, count: usize) {
    let layout = Layout::from_size_align(BYTES, 16).unwrap();
    let run = || {
        let mut blocks = Vec::new();
        for _ in 0..count {
            // SAFETY: each pointer is initialized within its layout and freed below.
            unsafe {
                let p = allocator.alloc(layout);
                assert!(!p.is_null());
                std::ptr::write_bytes(p, 0x5a, BYTES);
                blocks.push(p);
            }
        }
        for p in blocks {
            // SAFETY: all pointers belong to this allocator and layout.
            unsafe {
                allocator.dealloc(p, layout);
            }
        }
        unsafe extern "C" {
            fn mi_collect(force: bool);
        }
        // SAFETY: the collection API takes no pointers.
        unsafe {
            mi_collect(true);
        }
    };
    run();
    let before = pages();
    for _ in 0..4 {
        run();
    }
    let after = pages();
    println!(
        "MEMORY {label}: blocks={count} live_blocks=0 before_kib={} after_kib={} growth_kib={}",
        before * 64,
        after * 64,
        (after - before) * 64
    );
}

fn measure_detached(label: &str, mimalloc: bool) {
    let run = || {
        let (tx, rx) = std::sync::mpsc::channel();
        drop(std::thread::spawn(move || {
            if mimalloc {
                cycle(&mimalloc::MiMalloc, true);
            } else {
                cycle(&System, false);
            }
            tx.send(()).unwrap();
        }));
        rx.recv().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    run();
    let before = pages();
    for _ in 0..ROUNDS {
        run();
    }
    let after = pages();
    println!(
        "MEMORY {label}: rounds={ROUNDS} live_blocks=0 before_kib={} after_kib={} growth_kib={}",
        before * 64,
        after * 64,
        (after - before) * 64
    );
}

fn measure_transfer(label: &str, mimalloc: bool, done: bool) {
    let run = || {
        let address = std::thread::spawn(move || {
            let layout = Layout::from_size_align(BYTES, 16).unwrap();
            // SAFETY: ownership crosses the join, then returns to the same allocator.
            unsafe {
                let pointer = if mimalloc {
                    mimalloc::MiMalloc.alloc(layout)
                } else {
                    System.alloc(layout)
                };
                assert!(!pointer.is_null());
                std::ptr::write_bytes(pointer, 0x5a, BYTES);
                if done {
                    unsafe extern "C" {
                        fn mi_thread_done();
                    }
                    mi_thread_done();
                }
                pointer as usize
            }
        })
        .join()
        .unwrap();
        let layout = Layout::from_size_align(BYTES, 16).unwrap();
        // SAFETY: the joined thread handed this allocation to its caller.
        unsafe {
            if mimalloc {
                mimalloc::MiMalloc.dealloc(address as *mut u8, layout);
            } else {
                System.dealloc(address as *mut u8, layout);
            }
            unsafe extern "C" {
                fn mi_collect(force: bool);
            }
            mi_collect(true);
        }
    };
    run();
    let before = pages();
    for _ in 0..ROUNDS {
        run();
    }
    let after = pages();
    println!(
        "MEMORY {label}: rounds={ROUNDS} live_blocks=0 before_kib={} after_kib={} growth_kib={}",
        before * 64,
        after * 64,
        (after - before) * 64
    );
}

fn measure_small_transfer(label: &str, mimalloc: bool, done: bool) {
    let run = || {
        let addresses = std::thread::spawn(move || {
            let layout = Layout::from_size_align(8192, 16).unwrap();
            let mut addresses = Vec::new();
            for _ in 0..256 {
                // SAFETY: each allocation crosses the join and is freed below.
                unsafe {
                    let pointer = if mimalloc {
                        mimalloc::MiMalloc.alloc(layout)
                    } else {
                        System.alloc(layout)
                    };
                    assert!(!pointer.is_null());
                    std::ptr::write_bytes(pointer, 0x5a, 8192);
                    addresses.push(pointer as usize);
                }
            }
            if done {
                unsafe extern "C" {
                    fn mi_thread_done();
                }
                // SAFETY: live blocks remain valid after heap abandonment.
                unsafe {
                    mi_thread_done();
                }
            }
            addresses
        })
        .join()
        .unwrap();
        let layout = Layout::from_size_align(8192, 16).unwrap();
        for address in addresses {
            // SAFETY: these pointers belong to the allocator used by the worker.
            unsafe {
                if mimalloc {
                    mimalloc::MiMalloc.dealloc(address as *mut u8, layout);
                } else {
                    System.dealloc(address as *mut u8, layout);
                }
            }
        }
    };
    run();
    let before = pages();
    for _ in 0..32 {
        run();
    }
    let after = pages();
    println!(
        "MEMORY {label}: rounds=32 live_blocks=0 before_kib={} after_kib={} growth_kib={}",
        before * 64,
        after * 64,
        (after - before) * 64
    );
}

fn main() {
    // One case per fresh guest: earlier large allocations must not hide growth.
    let case = std::env::args()
        .nth(1)
        .filter(|arg| arg != "--interactive")
        .unwrap_or_else(|| "mimalloc-small-transfer".to_owned());
    match case.as_str() {
        "system" => measure("system", &System, false),
        "mimalloc" => measure("mimalloc", &mimalloc::MiMalloc, false),
        "mimalloc-collect" => measure("mimalloc-collect", &mimalloc::MiMalloc, true),
        "system-threads" => measure_threads(&case, false, false),
        "mimalloc-threads" => measure_threads(&case, true, false),
        "mimalloc-threads-done" => measure_threads(&case, true, true),
        "system-transfer" => measure_transfer(&case, false, false),
        "mimalloc-transfer" => measure_transfer(&case, true, false),
        "mimalloc-transfer-done" => measure_transfer(&case, true, true),
        "system-detached" => measure_detached(&case, false),
        "mimalloc-detached" => measure_detached(&case, true),
        "system-bulk" => measure_bulk(&case, &System, 24),
        "mimalloc-bulk" => measure_bulk(&case, &mimalloc::MiMalloc, 24),
        "system-small-transfer" => measure_small_transfer(&case, false, false),
        "mimalloc-small-transfer" => measure_small_transfer(&case, true, false),
        "mimalloc-small-transfer-done" => measure_small_transfer(&case, true, true),
        _ => panic!("Unknown allocator case: {case}"),
    }
}
