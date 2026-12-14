//! Methods with a jump that does not fit in 16 bits. javac's `Gen.genMethod` generates such a method
//! again with wide jumps; ravac runs the round again, as compiling a body has side effects.

use crate::syntax::{Class, Method};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Class names with the method, or the offset of the lambda.
static METHODS: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());
static COUNT: AtomicUsize = AtomicUsize::new(0);

fn key(method: &Method) -> String {
    method.name.clone() + &method.descriptor()
}

fn lambda_key(offset: usize) -> String {
    format!("lambda@{offset}")
}

pub fn count() -> usize {
    COUNT.load(Ordering::Relaxed)
}

pub(super) fn find(class: &Class, body: impl Fn() -> String) -> bool {
    count() > 0 && {
        let body = body();
        let methods = METHODS.lock().unwrap();
        methods.iter().any(|(c, b)| *c == class.name && *b == body)
    }
}

pub(super) fn contains(class: &Class, method: &Method) -> bool {
    find(class, || key(method))
}

pub(super) fn contains_lambda(class: &Class, offset: usize) -> bool {
    find(class, || lambda_key(offset))
}

pub(super) fn insert(class: &Class, method: &Method, lambda: Option<usize>) {
    let body = lambda.map_or_else(|| key(method), lambda_key);
    if !find(class, || body.clone()) {
        METHODS.lock().unwrap().push((class.name.clone(), body));
        COUNT.fetch_add(1, Ordering::Relaxed);
    }
}
