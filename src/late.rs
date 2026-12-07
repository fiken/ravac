//! Cells filled after building the rest of the tree. A forked child stores values in its private
//! table (`SIDE`) because writing to cells scattered across inherited blocks would copy a page per
//! write.

use std::alloc::{Layout, alloc, handle_alloc_error};
use std::cell::{Cell, OnceCell, RefCell};
use std::ptr::NonNull;

use crate::hash::HashMap;
use crate::parallel::in_child;

const CHUNK: usize = 64 << 10;
const ALIGN: usize = 16;

thread_local! {
    /// Free portion of the thread's block (next, end).
    static FREE: Cell<(usize, usize)> = const { Cell::new((0, 0)) };
}

thread_local! {
    /// Values filled by a forked child, mapping each key to a `Box<T>` of its cell's type.
    static SIDE: RefCell<HashMap<usize, NonNull<()>>> = RefCell::default();
}

fn side<T>(key: usize) -> Option<NonNull<T>> {
    SIDE.with_borrow(|side| side.get(&key).map(|value| value.cast()))
}

fn side_set<T>(key: usize, value: T) -> NonNull<T> {
    let value = NonNull::from(Box::leak(Box::new(value)));
    SIDE.with_borrow_mut(|side| side.insert(key, value.cast()));
    value
}

fn side_clear<T>(key: usize) {
    if let Some(value) = SIDE.with_borrow_mut(|side| side.remove(&key)) {
        // SAFETY: `side_set` inserted this key with the same type.
        drop(unsafe { Box::from_raw(value.cast::<T>().as_ptr()) });
    }
}

/// A `OnceCell` in inherited data filled by a forked child in its own table. Setting the low bit of
/// the cell address distinguishes its key from a `Late` at the same address.
pub struct Lazy<T>(OnceCell<T>);

impl<T> Lazy<T> {
    fn key(&self) -> usize {
        std::ptr::from_ref(self) as usize | 1
    }

    pub fn get_or_init(&self, init: impl FnOnce() -> T) -> &T {
        if let Some(value) = self.0.get() {
            return value;
        }
        if !in_child() {
            return self.0.get_or_init(init);
        }
        let value = side(self.key()).unwrap_or_else(|| side_set(self.key(), init()));
        // SAFETY: the value lives until `clear`, which requires `&mut self`.
        unsafe { value.as_ref() }
    }

    pub fn get_mut(&mut self) -> Option<&mut T> {
        if self.0.get().is_none() && in_child() {
            // SAFETY: same lifetime as above, with an exclusive borrow.
            return side(self.key()).map(|mut value| unsafe { value.as_mut() });
        }
        self.0.get_mut()
    }

    /// Clears the cell, avoiding writes to an already empty cell.
    pub fn clear(&mut self) {
        if self.0.get().is_some() {
            self.0 = OnceCell::new();
        }
        if in_child() {
            side_clear::<T>(self.key());
        }
    }
}

impl<T> Default for Lazy<T> {
    fn default() -> Self {
        Self(OnceCell::new())
    }
}

impl<T> Drop for Lazy<T> {
    fn drop(&mut self) {
        if in_child() {
            side_clear::<T>(self.key());
        }
    }
}

/// Each cell has a single owner. Its storage is never reclaimed.
pub struct Late<T>(NonNull<OnceCell<T>>);

// SAFETY: the cell has one owner, like a `Box`.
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
            // SAFETY: the size is nonzero.
            let block = unsafe { alloc(chunk) };
            if block.is_null() {
                handle_alloc_error(chunk);
            }
            start = block as usize;
            end = start + CHUNK;
        }
        FREE.set((start + layout.size(), end));
        let cell = start as *mut OnceCell<T>;
        // SAFETY: the space is free, large enough and properly aligned.
        unsafe {
            cell.write(OnceCell::new());
            Self(NonNull::new_unchecked(cell))
        }
    }

    fn cell(&self) -> &OnceCell<T> {
        // SAFETY: the cell lives as long as its owner.
        unsafe { self.0.as_ref() }
    }

    fn key(&self) -> usize {
        self.0.as_ptr() as usize
    }

    pub fn get(&self) -> Option<&T> {
        match self.cell().get() {
            Some(value) => Some(value),
            // SAFETY: the value lives until `clear` or `drop`.
            None if in_child() => side(self.key()).map(|value| unsafe { value.as_ref() }),
            None => None,
        }
    }

    pub fn get_mut(&mut self) -> Option<&mut T> {
        // SAFETY: the sole owner is mutably borrowed.
        match unsafe { self.0.as_mut() }.get_mut() {
            Some(value) => Some(value),
            // SAFETY: same as `get`, with an exclusive borrow.
            None if in_child() => side(self.key()).map(|mut value| unsafe { value.as_mut() }),
            None => None,
        }
    }

    /// Drops the contents, avoiding writes to an already empty cell.
    ///
    /// # Safety
    /// No borrows of the contents may remain.
    pub unsafe fn clear(&self) {
        if self.cell().get().is_some() {
            // SAFETY: there is a single owner and the caller guarantees the contents are not
            // borrowed.
            unsafe { *self.0.as_ptr() = OnceCell::new() };
        }
        if in_child() {
            side_clear::<T>(self.key());
        }
    }

    pub fn set(&self, value: T) -> Result<(), T> {
        if !in_child() {
            return self.cell().set(value);
        }
        if self.get().is_some() {
            return Err(value);
        }
        side_set(self.key(), value);
        Ok(())
    }

    /// Modifies the contents if the cell is populated.
    ///
    /// # Safety
    /// No borrows of the contents may remain.
    pub unsafe fn update(&self, change: impl FnOnce(&mut T)) {
        // SAFETY: there is a single owner and the caller guarantees the contents are not borrowed.
        if let Some(value) = unsafe { (*self.0.as_ptr()).get_mut() } {
            change(value);
        } else if in_child()
            && let Some(mut value) = side::<T>(self.key())
        {
            // SAFETY: same as above.
            change(unsafe { value.as_mut() });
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
        // SAFETY: the contents are dropped once and the storage is never reused.
        unsafe { self.0.drop_in_place() };
        if in_child() {
            side_clear::<T>(self.key());
        }
    }
}
