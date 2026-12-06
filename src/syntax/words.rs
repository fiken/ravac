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
        unmap(self.words.as_ptr() as usize, self.bytes);
    }
}

#[cfg(unix)]
thread_local! {
    /// Avbildninger tråden har lagt til side for frigjøring.
    static PENDING: RefCell<Vec<(usize, usize)>> = const { RefCell::new(Vec::new()) };
}

/// Gir sidene tilbake fra en egen tråd, så `munmap` ikke tar tid fra tråden som parser.
/// Avbildningene sendes samlet; en sending vekker tråden og koster like mye som ett kall. Et
/// fork-barn har ikke tråden og frigjør selv.
#[cfg(unix)]
fn unmap(start: usize, bytes: usize) {
    const BATCH: usize = 64;
    if crate::parallel::in_child() {
        return release(vec![(start, bytes)]);
    }
    let batch = PENDING.with_borrow_mut(|pending| {
        pending.push((start, bytes));
        (pending.len() >= BATCH).then(|| std::mem::take(pending))
    });
    if let Some(batch) = batch {
        hand_over(batch);
    }
}

/// Sender det tråden har lagt til side. Kalles når en omgang med parsing er ferdig.
pub fn release_pending() {
    #[cfg(unix)]
    {
        let batch = PENDING.take();
        if !batch.is_empty() {
            hand_over(batch);
        }
    }
}

#[cfg(unix)]
fn hand_over(batch: Vec<(usize, usize)>) {
    use std::sync::{OnceLock, mpsc};
    static QUEUE: OnceLock<Option<mpsc::Sender<Vec<(usize, usize)>>>> = OnceLock::new();
    let queue = QUEUE.get_or_init(|| {
        let (sender, receiver) = mpsc::channel();
        std::thread::Builder::new()
            .spawn(move || receiver.into_iter().for_each(release))
            .ok()
            .map(|_| sender)
    });
    let Some(queue) = queue else {
        return release(batch);
    };
    if let Err(mpsc::SendError(batch)) = queue.send(batch) {
        release(batch);
    }
}

#[cfg(unix)]
fn release(batch: Vec<(usize, usize)>) {
    for (start, bytes) in batch {
        // SAFETY: avbildningen ble laget i `Mapped::copy` med samme lengde, og ingen bruker den.
        unsafe { libc::munmap(start as *mut _, bytes) };
    }
}
