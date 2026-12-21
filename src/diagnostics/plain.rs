//! Plain text for a raw diagnostic, as javac's basic formatter prints the same diagnostic.
//!
//! The raw text must come from `Classes::rich_raw`, which names types as the rich formatter
//! does and appends its where clauses.

use crate::messages;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Classes whose bodies failed without a plain diagnostic. The next round compiles them
/// collecting their diagnostics, as with -XDrawDiagnostics, and prints those as plain text. It
/// runs again because compiling a body has side effects.
static COLLECTED: Mutex<Vec<String>> = Mutex::new(Vec::new());
static COUNT: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn collected_count() -> usize {
    COUNT.load(Ordering::Relaxed)
}

pub(crate) fn collected(class: &str) -> bool {
    collected_count() > 0 && COLLECTED.lock().unwrap().iter().any(|c| c == class)
}

pub(crate) fn collect(class: &str) {
    let mut classes = COLLECTED.lock().unwrap();
    if !classes.iter().any(|c| c == class) {
        classes.push(class.to_owned());
        COUNT.fetch_add(1, Ordering::Relaxed);
    }
}

/// The plain text of `raw`, a diagnostic such as `compiler.err.key: arg, (compiler.misc.key: arg)`
/// followed by where clauses on lines that start with `- `.
pub(crate) fn render(raw: &str) -> String {
    let raw = captures(&type_vars(raw));
    let mut lines = raw.split('\n');
    let mut text = diagnostic(lines.next().unwrap_or_default(), true);
    for line in lines {
        match line.strip_prefix("- ") {
            Some(clause) => {
                let (key, args, details) = parse(clause);
                let args: Vec<_> = args.iter().map(|a| argument(a)).collect();
                text.push_str("\n  ");
                text.push_str(&messages::text(key, &display(&args)));
                for detail in details {
                    text.push_str("\n    ");
                    text.push_str(&argument(detail));
                }
            }
            None => {
                text.push('\n');
                text.push_str(line);
            }
        }
    }
    text
}

fn diagnostic(raw: &str, top: bool) -> String {
    let raw = raw.strip_prefix("- ").unwrap_or(raw);
    let (key, args, details) = parse(raw);
    if !key.starts_with("compiler.") || !messages::exists(key) {
        return raw.to_owned();
    }
    let args: Vec<_> = args.iter().map(|a| argument(a)).collect();
    let details: Vec<_> = details.iter().map(|d| argument(d)).collect();
    let text = messages::multiline(key, &display(&args), &details);
    match key.strip_prefix("compiler.warn.") {
        Some(_) if top => format!("warning: {text}"),
        _ => text,
    }
}

fn display(args: &[String]) -> Vec<&dyn std::fmt::Display> {
    args.iter().map(|a| a as &dyn std::fmt::Display).collect()
}

fn argument(arg: &str) -> String {
    if let Some(inner) = arg.strip_prefix('(').and_then(|a| a.strip_suffix(')'))
        && inner.starts_with("compiler.")
        && closes_at_end(arg)
    {
        return diagnostic(inner, false);
    }
    if let Some(kind) = arg.strip_prefix("kindname.") {
        return messages::kind(false, kind);
    }
    if arg.starts_with("compiler.misc.") && !arg.contains(' ') && messages::exists(arg) {
        return messages::text(arg, &[]);
    }
    inline_types(arg)
}

/// Whether the parenthesis that opens `arg` closes at its end.
fn closes_at_end(arg: &str) -> bool {
    scan(arg)
        .find(|&(_, b, depth)| b == b')' && depth == 0)
        .is_some_and(|(i, ..)| i == arg.len() - 1)
}

/// Captured and intersection types inside a type, which the rich formatter names `CAP#1` and
/// `INT#1`.
fn inline_types(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("compiler.misc.") {
        out.push_str(&rest[..start]);
        let tail = &rest[start..];
        let replaced = [
            ("compiler.misc.captured.type: ", "CAP#"),
            ("compiler.misc.intersection.type: ", "INT#"),
        ]
        .into_iter()
        .find_map(|(key, label)| {
            let digits = tail.strip_prefix(key)?;
            let n = digits.bytes().take_while(u8::is_ascii_digit).count();
            (n > 0).then(|| (format!("{label}{}", &digits[..n]), key.len() + n))
        });
        match replaced {
            Some((label, len)) => {
                out.push_str(&label);
                rest = &tail[len..];
            }
            None => {
                out.push_str("compiler.misc.");
                rest = &tail["compiler.misc.".len()..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Names `compiler.misc.type.captureof: 1, ? extends T`, a capture outside the where clauses,
/// `CAP#1` as the rich formatter does.
fn captures(raw: &str) -> String {
    const KEY: &str = "compiler.misc.type.captureof: ";
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(start) = rest.find(KEY) {
        out.push_str(&rest[..start]);
        let tail = &rest[start + KEY.len()..];
        let n = tail.bytes().take_while(u8::is_ascii_digit).count();
        let Some(wildcard) = tail[n..].strip_prefix(", ?").filter(|_| n > 0) else {
            out.push_str(KEY);
            rest = tail;
            continue;
        };
        out.push_str("CAP#");
        out.push_str(&tail[..n]);
        let Some(bound) = [" extends ", " super "]
            .into_iter()
            .find_map(|b| wildcard.strip_prefix(b))
        else {
            rest = wildcard;
            continue;
        };
        let mut depth = 0;
        let end = bound
            .char_indices()
            .find(|&(_, c)| match c {
                '<' => {
                    depth += 1;
                    false
                }
                '>' if depth > 0 => {
                    depth -= 1;
                    false
                }
                ',' | '>' | ')' | ' ' => depth == 0,
                _ => false,
            })
            .map_or(bound.len(), |(i, _)| i);
        rest = &bound[end..];
    }
    out.push_str(rest);
    out
}

/// Names `compiler.misc.type.var: T, 1`, a type variable that shares its name with another,
/// `T#1` as the rich formatter does. Like javac, it numbers only the names that the where
/// clauses list more than once, which a simplified message may no longer do.
fn type_vars(raw: &str) -> String {
    const KEY: &str = "compiler.misc.type.var: ";
    let clauses = raw
        .lines()
        .find(|l| l.starts_with("- compiler.misc.where.description.typevar"));
    let numbered = |name: &str| clauses.is_none_or(|c| c.contains(&format!("{KEY}{name}, ")));
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(start) = rest.find(KEY) {
        out.push_str(&rest[..start]);
        let tail = &rest[start + KEY.len()..];
        let name = tail.find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$')).unwrap_or(tail.len());
        let digits = tail[name..].strip_prefix(", ").unwrap_or_default();
        let n = digits.bytes().take_while(u8::is_ascii_digit).count();
        if name == 0 || n == 0 {
            out.push_str(KEY);
            rest = tail;
            continue;
        }
        out.push_str(&tail[..name]);
        if numbered(&tail[..name]) {
            out.push('#');
            out.push_str(&digits[..n]);
        }
        rest = &digits[n..];
    }
    out.push_str(rest);
    out
}

/// Splits `key: arg, arg,{(detail),(detail)}` into the key, the arguments and the details.
fn parse(raw: &str) -> (&str, Vec<&str>, Vec<&str>) {
    let Some((key, rest)) = raw.split_once(": ") else {
        return (raw, vec![], vec![]);
    };
    let (rest, details) = match details_start(rest) {
        Some(i) => (&rest[..i], split(&rest[i + 2..rest.len() - 1], ",")),
        None => (rest, vec![]),
    };
    (key, split(rest, ", "), details)
}

/// Where `,{` opens the details that run to the end of `text`.
fn details_start(text: &str) -> Option<usize> {
    if !text.ends_with('}') {
        return None;
    }
    let bytes = text.as_bytes();
    scan(text)
        .find(|&(i, b, depth)| {
            b == b',' && depth == 0 && bytes.get(i + 1) == Some(&b'{')
                && balanced(&text[i + 2..text.len() - 1])
        })
        .map(|(i, ..)| i)
}

fn balanced(text: &str) -> bool {
    let mut last = 0;
    for (_, _, depth) in scan(text) {
        if depth < 0 {
            return false;
        }
        last = depth;
    }
    last == 0
}

/// Splits `text` at each `separator` outside parentheses, braces and literals.
fn split<'t>(text: &'t str, separator: &str) -> Vec<&'t str> {
    let mut parts = vec![];
    let mut start = 0;
    for (i, _, depth) in scan(text) {
        if i >= start && depth == 0 && text.as_bytes()[i..].starts_with(separator.as_bytes()) {
            parts.push(&text[start..i]);
            start = i + separator.len();
        }
    }
    if start < text.len() || !parts.is_empty() {
        parts.push(&text[start..]);
    }
    parts
}

/// The bytes of `text` outside quoted literals, each with the depth of parentheses and braces
/// after it.
fn scan(text: &str) -> impl Iterator<Item = (usize, u8, i32)> + '_ {
    let bytes = text.as_bytes();
    let (mut i, mut depth, mut quote) = (0, 0i32, None);
    std::iter::from_fn(move || {
        while i < bytes.len() {
            // Pretty shortens a long argument to its first ten characters, `[...]` and its last
            // five, which lose the other half of their brackets and quotes.
            if bytes[i..].starts_with(b"[...]") {
                (depth, quote) = (0, None);
                i += 5;
                i += text[i..].chars().take(5).map(char::len_utf8).sum::<usize>();
                continue;
            }
            let (at, b) = (i, bytes[i]);
            i += 1;
            match (quote, b) {
                (Some(_), b'\\') => i += 1,
                (Some(q), _) if b == q => quote = None,
                (Some(_), _) => {}
                (None, b'"' | b'\'') => quote = Some(b),
                (None, _) => {
                    match b {
                        b'(' | b'{' => depth += 1,
                        b')' | b'}' => depth -= 1,
                        _ => {}
                    }
                    return Some((at, b, depth));
                }
            }
        }
        None
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_details() {
        let (key, args, details) =
            parse("compiler.err.cant.apply.symbols: kindname.method, m, int,{(a: b),(c: d, e)}");
        assert_eq!(key, "compiler.err.cant.apply.symbols");
        assert_eq!(args, ["kindname.method", "m", "int"]);
        assert_eq!(details, ["(a: b)", "(c: d, e)"]);
    }

    #[test]
    fn skips_brackets_of_shortened_and_quoted_arguments() {
        let (_, args, details) = parse(
            "compiler.err.cant.apply.symbols: kindname.method, take, (a,b)->Int[...]th()),String,{(a: b),(c: d)}",
        );
        assert_eq!(args, ["kindname.method", "take", "(a,b)->Int[...]th()),String"]);
        assert_eq!(details, ["(a: b)", "(c: d)"]);
        let (_, args, details) = parse("k: x, ()->\"(\",String,{(a: '}')}");
        assert_eq!(args, ["x", "()->\"(\",String"]);
        assert_eq!(details, ["(a: '}')"]);
    }

    #[test]
    fn numbers_only_names_the_where_clauses_repeat() {
        let raw = "x: compiler.misc.type.var: T, 1, compiler.misc.type.var: U, 2\n- compiler.misc.where.description.typevar.1: T,compiler.misc.type.var: U, 1,compiler.misc.type.var: U, 2,{}";
        assert!(type_vars(raw).starts_with("x: T, U#2\n"));
    }

    #[test]
    fn names_raw_captures() {
        assert_eq!(
            captures(
                "Out<List<compiler.misc.type.captureof: 1, ? extends List<? super A>>>.Dep<A>, B"
            ),
            "Out<List<CAP#1>>.Dep<A>, B"
        );
        assert_eq!(
            captures("x: compiler.misc.type.captureof: 2, ?, B"),
            "x: CAP#2, B"
        );
    }

    #[test]
    fn names_captures() {
        assert_eq!(
            inline_types("List<compiler.misc.captured.type: 12>"),
            "List<CAP#12>"
        );
    }
}
