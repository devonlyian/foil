use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
    thread::LocalKey,
};

/// Install as the integration test's global allocator to measure manual audio callbacks.
pub struct CallbackAllocator;

// Graph retirement runs concurrently even with manual playback. Only heap operations
// on the calling thread count against the callback's real-time contract.
thread_local! {
    static ALLOCATIONS: Cell<usize> = const { Cell::new(0) };
    static REALLOCATIONS: Cell<usize> = const { Cell::new(0) };
    static DEALLOCATIONS: Cell<usize> = const { Cell::new(0) };
}

impl CallbackAllocator {
    /// Returns (allocations, reallocations, deallocations) on this thread.
    pub fn measure(&self, callback: impl FnOnce()) -> (usize, usize, usize) {
        let allocations = ALLOCATIONS.get();
        let reallocations = REALLOCATIONS.get();
        let deallocations = DEALLOCATIONS.get();
        callback();
        (
            ALLOCATIONS.get().wrapping_sub(allocations),
            REALLOCATIONS.get().wrapping_sub(reallocations),
            DEALLOCATIONS.get().wrapping_sub(deallocations),
        )
    }
}

fn record(counter: &'static LocalKey<Cell<usize>>) {
    counter.set(counter.get().wrapping_add(1));
}

// SAFETY: The counters use const, destructor-free TLS and cannot allocate or overflow
// into a panic. All allocator arguments and results pass through to System unchanged.
unsafe impl GlobalAlloc for CallbackAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        record(&ALLOCATIONS);
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        record(&ALLOCATIONS);
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        record(&REALLOCATIONS);
        unsafe { System.realloc(ptr, layout, size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        record(&DEALLOCATIONS);
        unsafe { System.dealloc(ptr, layout) }
    }
}
