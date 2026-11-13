//! Buffers returned through the canonical ABI remain owned until instance drop.
pub fn keep(words: *const u32, heap: *const u8) {
    keep_views::keep(words as usize, heap as usize);
}
mod keep_views {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;

    struct Keep {
        kept: [Cell<usize>; 2],
    }

    // SAFETY: a wasm32 guest instance runs one thread.
    unsafe impl Sync for Keep {}

    #[global_allocator]
    static ALLOC: Keep = Keep {
        kept: [Cell::new(0), Cell::new(0)],
    };

    pub fn keep(words: usize, text: usize) {
        ALLOC.kept[0].set(words);
        ALLOC.kept[1].set(text);
    }

    unsafe impl GlobalAlloc for Keep {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            unsafe { System.alloc(layout) }
        }
        unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
            unsafe { System.alloc_zeroed(layout) }
        }
        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            let at = ptr as usize;
            if at == self.kept[0].get() || at == self.kept[1].get() {
                return;
            }
            unsafe { System.dealloc(ptr, layout) }
        }
        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
            unsafe { System.realloc(ptr, layout, new_size) }
        }
    }
}
