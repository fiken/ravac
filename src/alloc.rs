//! Global allocator. A forked child uses a separate mimalloc heap so new objects do not fill gaps
//! in inherited pages and trigger copy-on-write.

use std::alloc::{GlobalAlloc, Layout};
use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicPtr, Ordering};

unsafe extern "C" {
    fn mi_heap_new() -> *mut c_void;
    fn mi_heap_malloc_aligned(heap: *mut c_void, size: usize, align: usize) -> *mut u8;
    fn mi_heap_zalloc_aligned(heap: *mut c_void, size: usize, align: usize) -> *mut u8;
    fn mi_heap_realloc_aligned(heap: *mut c_void, p: *mut u8, size: usize, align: usize)
    -> *mut u8;
}

/// Heap for new allocations. Null selects mimalloc's default heap.
static HEAP: AtomicPtr<c_void> = AtomicPtr::new(null_mut());

/// Called in the child immediately after fork. Any thread can use a mimalloc v3 heap.
#[cfg(unix)]
pub fn use_fresh_heap() {
    // SAFETY: mimalloc is initialized and the heap lives until the process exits.
    HEAP.store(unsafe { mi_heap_new() }, Ordering::Relaxed);
}

pub struct Allocator;

// SAFETY: delegates to mimalloc. Blocks from any heap can be freed with `mi_free`.
unsafe impl GlobalAlloc for Allocator {
    #[inline]
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let heap = HEAP.load(Ordering::Relaxed);
        if heap.is_null() {
            unsafe { mimalloc::MiMalloc.alloc(layout) }
        } else {
            unsafe { mi_heap_malloc_aligned(heap, layout.size(), layout.align()) }
        }
    }

    #[inline]
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let heap = HEAP.load(Ordering::Relaxed);
        if heap.is_null() {
            unsafe { mimalloc::MiMalloc.alloc_zeroed(layout) }
        } else {
            unsafe { mi_heap_zalloc_aligned(heap, layout.size(), layout.align()) }
        }
    }

    #[inline]
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { mimalloc::MiMalloc.dealloc(ptr, layout) }
    }

    #[inline]
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new: usize) -> *mut u8 {
        let heap = HEAP.load(Ordering::Relaxed);
        if heap.is_null() {
            unsafe { mimalloc::MiMalloc.realloc(ptr, layout, new) }
        } else {
            unsafe { mi_heap_realloc_aligned(heap, ptr, new, layout.align()) }
        }
    }
}
