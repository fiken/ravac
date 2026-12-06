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

pub fn set_raw() {
    RAW.store(true, Ordering::Relaxed);
}

pub fn raw() -> bool {
    RAW.load(Ordering::Relaxed)
}

/// En feil fra ravac uten kildeposisjon. Uten rå diagnostikk starter den med javacs
/// `error: `, så byggeverktøy som Maven tar den med.
pub fn ravac_error(message: &str) -> String {
    if raw() {
        format!("ravac: {message}")
    } else {
        format!("error: ravac: {message}")
    }
}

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

static HELD: std::sync::Mutex<Option<Vec<String>>> = std::sync::Mutex::new(None);

/// Holder diagnosene tilbake til `release`, så en kompilering som må startes på nytt ikke
/// har skrevet noe.
pub fn hold() {
    *HELD.lock().unwrap() = Some(Vec::new());
}

/// Skriver det som ble holdt tilbake, eller forkaster det.
pub fn release(print: bool) {
    let held = HELD.lock().unwrap().take();
    for line in held.into_iter().flatten() {
        if print {
            emit(format_args!("{line}"));
        } else {
            PRINTED.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

pub fn diagnostic(args: fmt::Arguments<'_>) {
    PRINTED.fetch_add(1, Ordering::Relaxed);
    if let Some(held) = &mut *HELD.lock().unwrap() {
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

macro_rules! diagnosticln {
    ($($arg:tt)*) => { $crate::console::diagnostic(format_args!($($arg)*)) };
}
