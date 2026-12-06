//! Celler som fylles etter at resten av treet er bygd. De ligger samlet i egne blokker, så
//! et fork-barn som fyller sine skitner få arvede sider.

use std::alloc::{Layout, alloc, handle_alloc_error};
use std::cell::{Cell, OnceCell};
use std::ptr::NonNull;

const CHUNK: usize = 64 << 10;
const ALIGN: usize = 16;

thread_local! {
    /// Ledig del av trådens blokk: (neste, slutt).
    static FREE: Cell<(usize, usize)> = const { Cell::new((0, 0)) };
}

/// Én eier per celle. Plassen gis ikke tilbake.
pub struct Late<T>(NonNull<OnceCell<T>>);

// SAFETY: cellen har én eier, som en `Box`.
unsafe impl<T: Send> Send for Late<T> {}

impl<T> Late<T> {
    pub fn new() -> Self {
        let layout = Layout::new::<OnceCell<T>>();
        assert!(layout.size() <= CHUNK && layout.align() <= ALIGN);
        let (next, end) = FREE.get();
        let mut start = next.next_multiple_of(layout.align());
        let mut end = end;
        if start + layout.size() > end {
            let chunk = Layout::from_size_align(CHUNK, ALIGN).unwrap();
            // SAFETY: størrelsen er ikke null.
            let block = unsafe { alloc(chunk) };
            if block.is_null() {
                handle_alloc_error(chunk);
            }
            start = block as usize;
            end = start + CHUNK;
        }
        FREE.set((start + layout.size(), end));
        let cell = start as *mut OnceCell<T>;
        // SAFETY: plassen er ledig, stor nok og riktig justert.
        unsafe {
            cell.write(OnceCell::new());
            Self(NonNull::new_unchecked(cell))
        }
    }

    fn cell(&self) -> &OnceCell<T> {
        // SAFETY: cellen lever like lenge som eieren.
        unsafe { self.0.as_ref() }
    }

    pub fn get(&self) -> Option<&T> {
        self.cell().get()
    }

    pub fn get_mut(&mut self) -> Option<&mut T> {
        // SAFETY: eneste eier, lånt muterbart.
        unsafe { self.0.as_mut() }.get_mut()
    }

    /// Dropper innholdet.
    ///
    /// # Safety
    /// Ingen lån av innholdet lever.
    pub unsafe fn clear(&self) {
        // SAFETY: eneste eier, og kalleren garanterer at innholdet ikke er lånt.
        unsafe { *self.0.as_ptr() = OnceCell::new() };
    }

    pub fn set(&self, value: T) -> Result<(), T> {
        self.cell().set(value)
    }

    /// Endrer innholdet, om cellen er fylt.
    ///
    /// # Safety
    /// Ingen lån av innholdet lever.
    pub unsafe fn update(&self, change: impl FnOnce(&mut T)) {
        // SAFETY: eneste eier, og kalleren garanterer at innholdet ikke er lånt.
        if let Some(value) = unsafe { (*self.0.as_ptr()).get_mut() } {
            change(value);
        }
    }
}

impl<T> Default for Late<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Drop for Late<T> {
    fn drop(&mut self) {
        // SAFETY: innholdet droppes én gang; plassen brukes ikke igjen.
        unsafe { self.0.drop_in_place() };
    }
}
