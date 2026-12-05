//! Global allokator. Et fork-barn allokerer fra et eget mimalloc-heap, så nye objekter ikke
//! fyller hull i arvede sider og tvinger frem kopier av dem.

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

/// Heapet nye allokeringer går til; null er mimallocs standardheap.
static HEAP: AtomicPtr<c_void> = AtomicPtr::new(null_mut());

/// Kalles i barnet rett etter fork. Heapene i mimalloc v3 kan brukes fra alle tråder.
#[cfg(unix)]
pub fn use_fresh_heap() {
    // SAFETY: mimalloc er initialisert; heapet lever ut prosessen.
    HEAP.store(unsafe { mi_heap_new() }, Ordering::Relaxed);
}

pub struct Allocator;

// SAFETY: videresender til mimalloc; blokker fra alle heap frigjøres med `mi_free`.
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
