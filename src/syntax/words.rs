//! Source file token list. Once sealed, it occupies dedicated `mmap` pages returned to the system
//! after parsing. mimalloc cannot reuse freed medium-sized blocks for the syntax tree's small
//! allocations.

use std::cell::RefCell;
use std::ops::{Deref, Index, Range, RangeFrom};
#[cfg(unix)]
use std::sync::atomic::{AtomicBool, Ordering};

pub type Word<'a> = (usize, &'a str);

/// The parser's view of a token list. Like javac's lexer, it yields the end-of-file token for any
/// position past the end, so lookahead near the end of a truncated file needs no bounds checks.
#[derive(Clone, Copy)]
pub struct Tokens<'a>(pub &'a [Word<'a>]);

const END_OF_FILE: Word<'static> = (0, "");

impl<'a> Deref for Tokens<'a> {
    type Target = [Word<'a>];

    fn deref(&self) -> &Self::Target {
        self.0
    }
}

impl<'a> Index<usize> for Tokens<'a> {
    type Output = Word<'a>;

    #[inline]
    fn index(&self, index: usize) -> &Word<'a> {
        match self.0.get(index) {
            Some(word) => word,
            None => self.0.last().unwrap_or(&END_OF_FILE),
        }
    }
}

impl<'a> Index<Range<usize>> for Tokens<'a> {
    type Output = [Word<'a>];

    fn index(&self, range: Range<usize>) -> &[Word<'a>] {
        let end = range.end.min(self.0.len());
        &self.0[range.start.min(end)..end]
    }
}

/// The tail from `range.start`, which always holds the end-of-file token.
impl<'a> Index<RangeFrom<usize>> for Tokens<'a> {
    type Output = [Word<'a>];

    fn index(&self, range: RangeFrom<usize>) -> &[Word<'a>] {
        &self.0[range.start.min(self.0.len().saturating_sub(1))..]
    }
}

pub struct Words<'a> {
    list: Vec<Word<'a>>,
    sealed: Option<Mapped<'a>>,
    /// Sorted (opening brace, end) pairs for blocks outside deferrable blocks. A zero end marks a
    /// block that cannot be deferred.
    blocks: Option<Vec<(u32, u32)>>,
}

struct Mapped<'a> {
    words: &'a [Word<'a>],
    bytes: usize,
}

/// Below this size the list occupies small mimalloc pages reusable by the tree.
const MAPPED_FROM: usize = 8 << 10;

thread_local! {
    static SPARE: RefCell<Vec<Word<'static>>> = const { RefCell::new(Vec::new()) };
}

impl<'a> Words<'a> {
    /// Empty list reusing storage from the thread's previous sealed list.
    pub fn new() -> Self {
        let spare = SPARE.take();
        // SAFETY: the list is empty, so no reference with the old lifetime remains.
        let list = unsafe { std::mem::transmute::<Vec<Word<'static>>, Vec<Word<'a>>>(spare) };
        Self {
            list,
            sealed: None,
            blocks: None,
        }
    }

    pub fn list(&mut self) -> &mut Vec<Word<'a>> {
        self.blocks = None;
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

    /// Finds blocks that can be parsed later (see `Parser::deferrable_body`) on the tokenizing
    /// thread, saving the parser a scan of each method body. Returns whether the file has a
    /// `q.new I() {}`, whose parent is resolved by compiling the class around it.
    pub fn index_blocks(&mut self) -> bool {
        let words: &[Word<'a>] = self;
        if words.len() > u32::MAX as usize {
            return false;
        }
        let mut qualified = false;
        let mut blocks: Vec<(u32, u32)> = Vec::new();
        let mut open: Vec<u32> = Vec::new();
        // Number of open blocks, counted from the outside, that contain something preventing
        // deferral.
        let mut blocked = 0;
        for (i, &(_, word)) in words.iter().enumerate() {
            let bytes = word.as_bytes();
            let hinders = match bytes.len() {
                0 => true,
                1 => match bytes[0] {
                    b'{' => {
                        open.push(blocks.len() as u32);
                        blocks.push((i as u32, 0));
                        false
                    }
                    b'}' => {
                        if let Some(block) = open.pop() {
                            if open.len() >= blocked {
                                // The parser never queries blocks inside a deferred block.
                                blocks[block as usize].1 = i as u32 + 1;
                                blocks.truncate(block as usize + 1);
                            }
                            blocked = blocked.min(open.len());
                        }
                        false
                    }
                    b')' => grouped_qualifier(words, i),
                    b'@' | b'_' | b'&' => true,
                    _ => false,
                },
                3 if word == "new" && anonymous_class(words, i) => {
                    qualified |= i > 0 && words[i - 1].1 == ".";
                    true
                }
                4 => word == "enum",
                5 => word == "class" && (i == 0 || words[i - 1].1 != "."),
                6 => word == "assert" || word == "record",
                9 => word == "interface",
                _ => false,
            };
            if hinders {
                blocked = open.len();
            }
        }
        blocks.shrink_to_fit();
        self.blocks = Some(blocks);
        qualified
    }

    /// End of the block opening at `open` if deferrable. Outer `None` means blocks have not been
    /// indexed.
    pub fn deferrable_block(&self, open: usize) -> Option<Option<usize>> {
        let blocks = self.blocks.as_ref()?;
        let block = blocks
            .binary_search_by_key(&open, |&(start, _)| start as usize)
            .ok()?;
        Some(match blocks[block].1 {
            0 => None,
            end => Some(end as usize),
        })
    }

    /// Moves the list into exactly sized storage and leaves the working list for the thread's next
    /// file.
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
        // SAFETY: same as in `new`.
        SPARE.set(unsafe { std::mem::transmute::<Vec<Word<'a>>, Vec<Word<'static>>>(list) });
    }
}

/// A grouped name used as a qualifier needs its opening position during declaration
/// checks. Catch them here so a single `(value).method()` need not restart the whole
/// build. Some other expressions ending in a field access match too.
pub fn grouped_qualifier(words: &[Word<'_>], close: usize) -> bool {
    if !matches!(words.get(close + 1), Some((_, "." | "::"))) {
        return false;
    }
    let mut end = close;
    while end > 0 && words[end - 1].1 == ")" {
        end -= 1;
    }
    while end >= 2 && super::identifier(words[end - 1].1) {
        match words[end - 2].1 {
            "(" => return end == 2 || !super::identifier(words[end - 3].1),
            "." => end -= 2,
            _ => return false,
        }
        if !super::identifier(words[end - 1].1) {
            return opens_group(words, end);
        }
    }
    false
}

/// Whether the parenthesis around the token before `end` groups an expression, unlike the
/// arguments of a call.
fn opens_group(words: &[Word<'_>], end: usize) -> bool {
    let mut depth = 0usize;
    for i in (0..end).rev() {
        match words[i].1 {
            ")" => depth += 1,
            "(" if depth == 0 => {
                return i == 0
                    || !super::identifier(words[i - 1].1) && !matches!(words[i - 1].1, "this" | "super");
            }
            "(" => depth -= 1,
            _ => {}
        }
    }
    true
}

/// `new T(…) {` starts an anonymous class. An array initializer `new T[] {` does not. A token list
/// ending inside the arguments also blocks deferral.
pub fn anonymous_class(words: &[Word<'_>], new: usize) -> bool {
    let mut j = new + 1;
    while !matches!(words[j].1, "(" | "{" | ";" | "") {
        j += 1;
    }
    if words[j].1 != "(" {
        return false;
    }
    let mut parens = 0usize;
    loop {
        match words[j].1 {
            "(" => parens += 1,
            ")" => parens -= 1,
            "" => return true,
            _ => {}
        }
        j += 1;
        if parens == 0 {
            break;
        }
    }
    words[j].1 == "{"
}

/// Whether an argument can change the numbering of anonymous classes. That takes two of them in
/// one call chain or creation, one of them in an argument. May return true when it cannot.
pub fn anonymous_order_matters(words: &[Word<'_>]) -> bool {
    #[derive(Clone, Copy, PartialEq)]
    enum Kind {
        /// Whether `{` after the closing parenthesis starts a class or method body.
        Parens { body: bool },
        Array,
        Block,
        Body,
    }
    /// Counts anonymous classes. `chain` and `argument` cover the current statement only.
    struct Group {
        kind: Kind,
        all: usize,
        chain: usize,
        argument: bool,
    }
    impl Group {
        fn new(kind: Kind) -> Self {
            Self { kind, all: 0, chain: 0, argument: false }
        }
        fn end_statement(&mut self) {
            self.chain = 0;
            self.argument = false;
        }
        fn nested(&self) -> bool {
            matches!(self.kind, Kind::Parens { .. } | Kind::Array)
        }
    }
    let mut open: Vec<Group> = vec![];
    let mut group = Group::new(Kind::Block);
    let mut before = "";
    let mut body = false;
    for (i, &(_, word)) in words.iter().enumerate() {
        let kind = match word {
            "(" => Some(Kind::Parens {
                body: !matches!(
                    before,
                    "if" | "while" | "for" | "switch" | "catch" | "synchronized" | "try"
                ),
            }),
            "[" => Some(Kind::Parens { body: false }),
            "{" => Some(match before {
                ")" if body => Kind::Body,
                "]" | "=" | "," | "{" => Kind::Array,
                _ => Kind::Block,
            }),
            _ => None,
        };
        if let Some(kind) = kind {
            open.push(std::mem::replace(&mut group, Group::new(kind)));
        } else if matches!(word, ")" | "]" | "}") {
            let Some(outer) = open.pop() else { return true };
            let inner = std::mem::replace(&mut group, outer);
            match inner.kind {
                Kind::Body => {
                    group.all += 1;
                    group.chain += 1;
                }
                Kind::Parens { .. } => {
                    group.all += inner.all;
                    group.chain += inner.all;
                    group.argument |= inner.all > 0;
                }
                Kind::Array => {
                    group.all += inner.all;
                    group.chain += inner.chain;
                    group.argument |= inner.argument;
                }
                Kind::Block => {
                    group.all += inner.all;
                    if group.nested() {
                        group.chain += inner.all;
                        group.argument |= inner.all > 0;
                    } else {
                        group.end_statement();
                    }
                }
            }
            if group.argument && group.chain > 1 {
                return true;
            }
            if inner.kind == Kind::Body
                && !group.nested()
                && words.get(i + 1).is_none_or(|next| next.1 != ".")
            {
                group.end_statement();
            }
            body = inner.kind == Kind::Parens { body: true };
        } else if word == ";" && !matches!(group.kind, Kind::Parens { .. }) {
            group.end_statement();
        }
        before = word;
    }
    !open.is_empty()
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
        // SAFETY: a fresh private mapping with its page boundary aligned for `Word`.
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
    /// Mappings set aside by the thread for release.
    static PENDING: RefCell<Vec<(usize, usize)>> = const { RefCell::new(Vec::new()) };
}

/// Releases pages on a separate thread so `munmap` does not delay parsing. Batch mappings because
/// waking the thread costs about as much as one call. A forked child has no release thread and
/// frees pages itself.
#[cfg(unix)]
fn unmap(start: usize, bytes: usize) {
    const BATCH: usize = 64;
    if crate::parallel::in_child() {
        release(vec![(start, bytes)]);
        return;
    }
    let batch = PENDING.with_borrow_mut(|pending| {
        pending.push((start, bytes));
        (pending.len() >= BATCH).then(|| std::mem::take(pending))
    });
    if let Some(batch) = batch {
        hand_over(batch);
    }
}

/// Sends the mappings set aside by this thread after a round of parsing. The release thread exits
/// after them, normally well before a fork has to wait for it.
pub fn release_pending() {
    #[cfg(unix)]
    {
        let batch = PENDING.take();
        if !batch.is_empty() {
            hand_over(batch);
        }
        if let Some(releaser) = &mut *RELEASER.lock().unwrap() {
            releaser.sender = None;
        }
    }
}

/// Token list mappings (address, length) to unmap.
#[cfg(unix)]
pub type Batch = Vec<(usize, usize)>;

#[cfg(unix)]
struct Releaser {
    /// `None` once the thread is to exit.
    sender: Option<std::sync::mpsc::Sender<Batch>>,
    thread: std::thread::JoinHandle<Batch>,
}

#[cfg(unix)]
static RELEASER: std::sync::Mutex<Option<Releaser>> = std::sync::Mutex::new(None);
#[cfg(unix)]
static STOPPING: AtomicBool = AtomicBool::new(false);

#[cfg(unix)]
pub fn hand_over(batch: Batch) {
    let mut releaser = RELEASER.lock().unwrap();
    if releaser.as_ref().is_none_or(|r| r.sender.is_none()) {
        if let Some(finished) = releaser.take() {
            let _ = finished.thread.join();
        }
        let (sender, receiver) = std::sync::mpsc::channel();
        *releaser = std::thread::Builder::new()
            .spawn(move || receiver.into_iter().flat_map(release).collect())
            .ok()
            .map(|thread| Releaser {
                sender: Some(sender),
                thread,
            });
    }
    let unsent = match releaser.as_ref().and_then(|r| r.sender.as_ref()) {
        Some(sender) => sender.send(batch).err().map(|error| error.0),
        None => Some(batch),
    };
    drop(releaser);
    if let Some(batch) = unsent {
        release(batch);
    }
}

/// Stops the release thread, waits until it has exited and returns the mappings it did not get to.
/// The next `hand_over` starts a new thread.
#[cfg(unix)]
pub fn stop_releaser() -> Batch {
    let releaser = RELEASER.lock().unwrap().take();
    let Some(Releaser { sender, thread }) = releaser else {
        return Batch::new();
    };
    STOPPING.store(true, Ordering::Relaxed);
    drop(sender);
    let rest = thread.join().unwrap_or_default();
    STOPPING.store(false, Ordering::Relaxed);
    rest
}

/// False from the start of a release thread until it is joined, even if it has nothing left to do.
#[cfg(unix)]
pub fn releaser_joined() -> bool {
    RELEASER.lock().unwrap().is_none()
}

/// Returns the mappings left when the release thread must stop.
#[cfg(unix)]
fn release(mut batch: Batch) -> Batch {
    while !STOPPING.load(Ordering::Relaxed)
        && let Some((start, bytes)) = batch.pop()
    {
        // SAFETY: `Mapped::copy` created the mapping with the same length and no users remain.
        unsafe { libc::munmap(start as *mut _, bytes) };
    }
    batch
}
