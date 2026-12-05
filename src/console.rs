use std::{
    borrow::Cow,
    ffi::OsString,
    fmt,
    sync::OnceLock,
    sync::atomic::{AtomicUsize, Ordering},
};

static LINE_SEPARATOR: OnceLock<String> = OnceLock::new();
static PRINTED: AtomicUsize = AtomicUsize::new(0);

/// Antall diagnoser skrevet så langt; fork-barn regner utskrift som støy.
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
    print!("{}{}", text(crate::USAGE), separator());
}

pub fn diagnostic(args: fmt::Arguments<'_>) {
    PRINTED.fetch_add(1, Ordering::Relaxed);
    if separator() == "\n" {
        eprintln!("{args}");
    } else {
        eprint!("{}{}", text(&args.to_string()), separator());
    }
}

macro_rules! diagnosticln {
    ($($arg:tt)*) => { $crate::console::diagnostic(format_args!($($arg)*)) };
}
