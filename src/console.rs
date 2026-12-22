use std::{
    borrow::Cow,
    ffi::OsString,
    fmt,
    sync::OnceLock,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
};

static LINE_SEPARATOR: OnceLock<String> = OnceLock::new();
static PRINTED: AtomicUsize = AtomicUsize::new(0);
static RAW: AtomicBool = AtomicBool::new(false);

/// Writes to standard error, or standard output. Like javac's `PrintWriter` it ignores write
/// errors, such as a closed pipe.
pub fn write(error: bool, args: fmt::Arguments<'_>) {
    use std::io::Write;
    let _ = if error {
        std::io::stderr().write_fmt(args)
    } else {
        std::io::stdout().write_fmt(args)
    };
}

// These shadow std's macros in the whole crate. Those panic on write errors.
macro_rules! eprint {
    ($($arg:tt)*) => { $crate::console::write(true, format_args!($($arg)*)) };
}
macro_rules! eprintln {
    ($($arg:tt)*) => { $crate::console::write(true, format_args!("{}\n", format_args!($($arg)*))) };
}
macro_rules! print {
    ($($arg:tt)*) => { $crate::console::write(false, format_args!($($arg)*)) };
}
macro_rules! println {
    ($($arg:tt)*) => { $crate::console::write(false, format_args!("{}\n", format_args!($($arg)*))) };
}

pub fn set_raw() {
    RAW.store(true, Ordering::Relaxed);
}

pub fn raw() -> bool {
    RAW.load(Ordering::Relaxed)
}

static RICH: AtomicBool = AtomicBool::new(false);

/// Makes raw diagnostics as javac's rich formatter sees them, and prints them as plain text.
pub fn set_rich(on: bool) {
    crate::diagnostics::notes::clear();
    RAW.store(on, Ordering::Relaxed);
    RICH.store(on, Ordering::Relaxed);
}

pub fn rich() -> bool {
    RICH.load(Ordering::Relaxed)
}

/// Ravac error without a source position. In normal diagnostic mode javac's `error: ` prefix lets
/// build tools such as Maven recognize it.
pub fn ravac_error(message: &str) -> String {
    if raw() && !rich() {
        format!("ravac: {message}")
    } else {
        format!("error: ravac: {message}")
    }
}

/// Number of diagnostics written so far. Forked children count output as noise.
pub fn printed() -> usize {
    PRINTED.load(Ordering::Relaxed)
}

pub fn configure(vm: &[OsString]) {
    let separator = vm
        .iter()
        .rev()
        .filter_map(|option| option.to_str())
        .find_map(|option| {
            if option == "-Dline.separator" {
                Some("")
            } else {
                option.strip_prefix("-Dline.separator=")
            }
        });
    if let Some(separator) = separator {
        let _ = LINE_SEPARATOR.set(separator.into());
    }
}

fn separator() -> &'static str {
    LINE_SEPARATOR
        .get()
        .map(String::as_str)
        .unwrap_or(if cfg!(windows) { "\r\n" } else { "\n" })
}

pub fn text(value: &str) -> Cow<'_, str> {
    if separator() == "\n" || !value.contains('\n') {
        Cow::Borrowed(value)
    } else {
        Cow::Owned(value.replace('\n', separator()))
    }
}

pub fn usage() {
    print!("{}{}", text(crate::options::USAGE), separator());
}

/// A deferring round inside `capture` holds its output in a level of its own.
static HELD: std::sync::Mutex<Vec<Vec<String>>> = std::sync::Mutex::new(Vec::new());

/// Holds diagnostics until `release`, allowing compilation to restart before anything is printed.
pub fn hold() {
    HELD.lock().unwrap().push(Vec::new());
}

/// Capture a module's diagnostics until earlier cross-module header
/// collisions have been checked.
pub fn capture<T>(run: impl FnOnce() -> T) -> (T, Vec<String>) {
    hold();
    let result = run();
    flush();
    let lines = HELD.lock().unwrap().pop().unwrap_or_default();
    PRINTED.fetch_sub(lines.len(), Ordering::Relaxed);
    (result, lines)
}

/// Takes the output held last without printing it.
pub fn take_held() -> Vec<String> {
    let held = HELD.lock().unwrap().pop().unwrap_or_default();
    PRINTED.fetch_sub(held.len(), Ordering::Relaxed);
    held
}

/// The number of different errors with a position in the output held last.
pub fn held_errors() -> usize {
    let levels = HELD.lock().unwrap();
    let headlines = levels.last().into_iter().flatten().filter_map(|text| text.lines().next());
    headlines.filter(|line| line.contains(": error: ")).collect::<std::collections::HashSet<_>>().len()
}

/// Prints output that `take_held` returned.
pub fn put_back(held: Vec<String>) {
    PRINTED.fetch_add(held.len(), Ordering::Relaxed);
    HELD.lock().unwrap().push(held);
    release(true);
}

/// Discards the output held last, or prints it, unless `capture` still holds it.
pub fn release(print: bool) {
    let mut levels = HELD.lock().unwrap();
    let held = levels.pop().unwrap_or_default();
    if !print {
        PRINTED.fetch_sub(held.len(), Ordering::Relaxed);
    } else if let Some(outer) = levels.last_mut() {
        outer.extend(held);
    } else {
        drop(levels);
        for line in held {
            emit(format_args!("{line}"));
        }
    }
}

/// Discards all held output.
pub fn discard() {
    let held = std::mem::take(&mut *HELD.lock().unwrap());
    PRINTED.fetch_sub(held.iter().map(Vec::len).sum(), Ordering::Relaxed);
}

static REPEATED: AtomicUsize = AtomicUsize::new(0);

/// Drops the next `count` diagnostics, which an earlier round printed.
pub fn skip(count: usize) {
    REPEATED.store(count, Ordering::Relaxed);
}

static DEFERRED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// Keeps diagnostics back until the next one is printed or `deferred` takes them.
pub fn defer(lines: Vec<String>) {
    DEFERRED.lock().unwrap().extend(lines);
}

/// Takes the deferred diagnostics, for what has to be printed before them.
pub fn deferred() -> Vec<String> {
    std::mem::take(&mut *DEFERRED.lock().unwrap())
}

/// Prints the deferred diagnostics.
pub fn flush() {
    for line in deferred() {
        print(format_args!("{line}"));
    }
}

pub fn diagnostic(args: fmt::Arguments<'_>) {
    flush();
    print(args);
}

fn print(args: fmt::Arguments<'_>) {
    if rich() {
        let text = args.to_string();
        let text = crate::diagnostics::notes::strip(&text);
        let text = crate::diagnostics::plain::class_names(&text);
        debug_assert!(!text.lines().next().is_some_and(|line| line.contains(['\u{2}', '\u{3}'])), "{text:?}");
        if text.starts_with("- compiler.") {
            let layout = crate::diagnostics::layout::Layout::javac();
            return print_line(format_args!("{}", layout.format(None, &crate::diagnostics::plain::render(&text))));
        }
        return print_line(format_args!("{text}"));
    }
    print_line(args);
}

fn print_line(args: fmt::Arguments<'_>) {
    PRINTED.fetch_add(1, Ordering::Relaxed);
    if REPEATED.load(Ordering::Relaxed) > 0 {
        REPEATED.fetch_sub(1, Ordering::Relaxed);
        return;
    }
    if let Some(held) = HELD.lock().unwrap().last_mut() {
        held.push(args.to_string());
        return;
    }
    emit(args);
}

fn emit(args: fmt::Arguments<'_>) {
    if separator() == "\n" {
        eprintln!("{args}");
    } else {
        eprint!("{}{}", text(&args.to_string()), separator());
    }
}

static CLOCK: OnceLock<Option<std::sync::Mutex<(std::time::Instant, std::time::Instant)>>> =
    OnceLock::new();

/// With `RAVAC_JOBS_STATS`, prints time since the previous and first marks.
pub fn phase(label: &str) {
    let clock = CLOCK.get_or_init(|| {
        let now = std::time::Instant::now();
        crate::options::env().jobs_stats.then(|| (now, now).into())
    });
    if let Some(clock) = clock {
        let (start, last) = &mut *clock.lock().unwrap();
        let now = std::time::Instant::now();
        eprintln!(
            "ravac-jobs: {label} {:.1} ms, at {:.1} ms",
            (now - *last).as_secs_f64() * 1e3,
            (now - *start).as_secs_f64() * 1e3
        );
        *last = now;
    }
}

macro_rules! diagnosticln {
    ($($arg:tt)*) => { $crate::console::diagnostic(format_args!($($arg)*)) };
}
