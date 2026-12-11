//! Global allocator. A forked child uses a separate mimalloc heap so new objects do not fill gaps
//! in inherited pages and trigger copy-on-write.

use std::alloc::{GlobalAlloc, Layout};
use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicPtr, Ordering};

unsafe extern "C" {
    fn mi_malloc(size: usize) -> *mut u8;
    fn mi_zalloc(size: usize) -> *mut u8;
    fn mi_realloc(p: *mut u8, size: usize) -> *mut u8;
    fn mi_malloc_aligned(size: usize, align: usize) -> *mut u8;
    fn mi_zalloc_aligned(size: usize, align: usize) -> *mut u8;
    fn mi_realloc_aligned(p: *mut u8, size: usize, align: usize) -> *mut u8;
    fn mi_heap_new() -> *mut c_void;
    fn mi_heap_malloc(heap: *mut c_void, size: usize) -> *mut u8;
    fn mi_heap_zalloc(heap: *mut c_void, size: usize) -> *mut u8;
    fn mi_heap_realloc(heap: *mut c_void, p: *mut u8, size: usize) -> *mut u8;
    fn mi_heap_malloc_aligned(heap: *mut c_void, size: usize, align: usize) -> *mut u8;
    fn mi_heap_zalloc_aligned(heap: *mut c_void, size: usize, align: usize) -> *mut u8;
    fn mi_heap_realloc_aligned(heap: *mut c_void, p: *mut u8, size: usize, align: usize)
    -> *mut u8;
}

/// Heap for new allocations. Null selects mimalloc's default heap.
static HEAP: AtomicPtr<c_void> = AtomicPtr::new(null_mut());

/// mimalloc aligns every block of at least 16 bytes to 16 and smaller blocks to 8. The aligned
/// entry points over-allocate blocks above 1 KiB that are not a power of two.
const NATURAL_ALIGN: usize = 16;

#[inline]
fn natural(align: usize, size: usize) -> bool {
    align <= NATURAL_ALIGN && align <= size
}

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
        let (size, align) = (layout.size(), layout.align());
        let heap = HEAP.load(Ordering::Relaxed);
        unsafe {
            match (heap.is_null(), natural(align, size)) {
                (true, true) => mi_malloc(size),
                (true, false) => mi_malloc_aligned(size, align),
                (false, true) => mi_heap_malloc(heap, size),
                (false, false) => mi_heap_malloc_aligned(heap, size, align),
            }
        }
    }

    #[inline]
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let (size, align) = (layout.size(), layout.align());
        let heap = HEAP.load(Ordering::Relaxed);
        unsafe {
            match (heap.is_null(), natural(align, size)) {
                (true, true) => mi_zalloc(size),
                (true, false) => mi_zalloc_aligned(size, align),
                (false, true) => mi_heap_zalloc(heap, size),
                (false, false) => mi_heap_zalloc_aligned(heap, size, align),
            }
        }
    }

    #[inline]
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { mimalloc::MiMalloc.dealloc(ptr, layout) }
    }

    #[inline]
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new: usize) -> *mut u8 {
        let align = layout.align();
        let heap = HEAP.load(Ordering::Relaxed);
        unsafe {
            match (heap.is_null(), natural(align, new)) {
                (true, true) => mi_realloc(ptr, new),
                (true, false) => mi_realloc_aligned(ptr, new, align),
                (false, true) => mi_heap_realloc(heap, ptr, new),
                (false, false) => mi_heap_realloc_aligned(heap, ptr, new, align),
            }
        }
    }
}
