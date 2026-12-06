//! Celler som fylles etter at resten av treet er bygd. Et fork-barn skriver ikke til cellene
//! det har arvet, men legger innholdet i en egen tabell (`SIDE`): barnets celler ligger spredt
//! over alle de arvede blokkene, så hver skriving ville kopiert en side.

use std::alloc::{Layout, alloc, handle_alloc_error};
use std::cell::{Cell, OnceCell, RefCell};
use std::ptr::NonNull;

use crate::hash::HashMap;
use crate::parallel::in_child;

const CHUNK: usize = 64 << 10;
const ALIGN: usize = 16;

thread_local! {
    /// Ledig del av trådens blokk: (neste, slutt).
    static FREE: Cell<(usize, usize)> = const { Cell::new((0, 0)) };
}

thread_local! {
    /// Det et fork-barn har fylt inn: nøkkel → `Box<T>` for cellens type.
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
        // SAFETY: lagt inn av `side_set` med samme type for denne nøkkelen.
        drop(unsafe { Box::from_raw(value.cast::<T>().as_ptr()) });
    }
}

/// En `OnceCell` inne i arvet data, som et fork-barn fyller i sin egen tabell. Nøkkelen er
/// cellens adresse med laveste bit satt, så den ikke kolliderer med en `Late` på samme adresse.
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
        // SAFETY: verdien lever til `clear`, som krever `&mut self`.
        unsafe { value.as_ref() }
    }

    pub fn get_mut(&mut self) -> Option<&mut T> {
        if self.0.get().is_none() && in_child() {
            // SAFETY: som over; eneste lån.
            return side(self.key()).map(|mut value| unsafe { value.as_mut() });
        }
        self.0.get_mut()
    }

    /// Tømmer cellen. Skriver ikke til en celle som alt er tom.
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

    fn key(&self) -> usize {
        self.0.as_ptr() as usize
    }

    pub fn get(&self) -> Option<&T> {
        match self.cell().get() {
            Some(value) => Some(value),
            // SAFETY: verdien lever til `clear` eller `drop`.
            None if in_child() => side(self.key()).map(|value| unsafe { value.as_ref() }),
            None => None,
        }
    }

    pub fn get_mut(&mut self) -> Option<&mut T> {
        // SAFETY: eneste eier, lånt muterbart.
        match unsafe { self.0.as_mut() }.get_mut() {
            Some(value) => Some(value),
            // SAFETY: som i `get`; eneste lån.
            None if in_child() => side(self.key()).map(|mut value| unsafe { value.as_mut() }),
            None => None,
        }
    }

    /// Dropper innholdet. Skriver ikke til en celle som alt er tom.
    ///
    /// # Safety
    /// Ingen lån av innholdet lever.
    pub unsafe fn clear(&self) {
        if self.cell().get().is_some() {
            // SAFETY: eneste eier, og kalleren garanterer at innholdet ikke er lånt.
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

    /// Endrer innholdet, om cellen er fylt.
    ///
    /// # Safety
    /// Ingen lån av innholdet lever.
    pub unsafe fn update(&self, change: impl FnOnce(&mut T)) {
        // SAFETY: eneste eier, og kalleren garanterer at innholdet ikke er lånt.
        if let Some(value) = unsafe { (*self.0.as_ptr()).get_mut() } {
            change(value);
        } else if in_child()
            && let Some(mut value) = side::<T>(self.key())
        {
            // SAFETY: som over.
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
        // SAFETY: innholdet droppes én gang; plassen brukes ikke igjen.
        unsafe { self.0.drop_in_place() };
        if in_child() {
            side_clear::<T>(self.key());
        }
    }
}
