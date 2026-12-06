//! Tokenlisten til en kildefil. Forseglet ligger den i egne sider fra `mmap`, så minnet går
//! tilbake til systemet når filen er parset. mimalloc gjenbruker ikke frigjorte mellomstore
//! blokker til de små blokkene i syntakstreet.

use std::cell::RefCell;
use std::ops::Deref;

pub type Word<'a> = (usize, &'a str);

pub struct Words<'a> {
    list: Vec<Word<'a>>,
    sealed: Option<Mapped<'a>>,
}

struct Mapped<'a> {
    words: &'a [Word<'a>],
    bytes: usize,
}

/// Under denne størrelsen havner listen i mimallocs små sider, som treet gjenbruker.
const MAPPED_FROM: usize = 8 << 10;

thread_local! {
    static SPARE: RefCell<Vec<Word<'static>>> = const { RefCell::new(Vec::new()) };
}

impl<'a> Words<'a> {
    /// Tom liste, med plassen etter trådens forrige forseglede liste.
    pub fn new() -> Self {
        let spare = SPARE.take();
        // SAFETY: listen er tom, så ingen referanse med den gamle levetiden finnes igjen.
        let list = unsafe { std::mem::transmute::<Vec<Word<'static>>, Vec<Word<'a>>>(spare) };
        Self { list, sealed: None }
    }

    pub fn list(&mut self) -> &mut Vec<Word<'a>> {
        if let Some(mapped) = self.sealed.take() {
            self.list = mapped.words.to_vec();
        }
        &mut self.list
    }

    pub fn push(&mut self, word: Word<'a>) {
        self.list().push(word);
    }

    pub fn as_slice(&self) -> &[Word<'a>] {
        self
    }

    /// Flytter listen til nøyaktig plass og gir arbeidslisten til trådens neste fil.
    pub fn seal(&mut self) {
        if self.sealed.is_some() {
            return;
        }
        let mut list = std::mem::take(&mut self.list);
        let bytes = std::mem::size_of_val(list.as_slice());
        if bytes < MAPPED_FROM {
            self.list = list.as_slice().into();
        } else if let Some(mapped) = Mapped::copy(&list) {
            self.sealed = Some(mapped);
        } else {
            self.list = list;
            return;
        }
        list.clear();
        // SAFETY: som i `new`.
        SPARE.set(unsafe { std::mem::transmute::<Vec<Word<'a>>, Vec<Word<'static>>>(list) });
    }
}

impl<'a> Deref for Words<'a> {
    type Target = [Word<'a>];

    fn deref(&self) -> &Self::Target {
        match &self.sealed {
            Some(mapped) => mapped.words,
            None => &self.list,
        }
    }
}

impl<'a> Mapped<'a> {
    #[cfg(unix)]
    fn copy(list: &[Word<'a>]) -> Option<Self> {
        let bytes = std::mem::size_of_val(list);
        // SAFETY: en ny, privat avbildning; sidegrensen er justert for `Word`.
        unsafe {
            let start = libc::mmap(
                std::ptr::null_mut(),
                bytes,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANON,
                -1,
                0,
            );
            if start == libc::MAP_FAILED {
                return None;
            }
            let start = start.cast::<Word<'a>>();
            std::ptr::copy_nonoverlapping(list.as_ptr(), start, list.len());
            Some(Self {
                words: std::slice::from_raw_parts(start, list.len()),
                bytes,
            })
        }
    }

    #[cfg(not(unix))]
    fn copy(_: &[Word<'a>]) -> Option<Self> {
        None
    }
}

impl Drop for Mapped<'_> {
    fn drop(&mut self) {
        #[cfg(unix)]
        // SAFETY: avbildningen ble laget i `copy` med samme lengde.
        unsafe {
            libc::munmap(self.words.as_ptr() as *mut _, self.bytes);
        }
    }
}
