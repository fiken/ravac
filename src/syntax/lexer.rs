//! Tokens: identifiers, keywords, doc comments and tokenizing a source range.

use super::*;

pub(super) fn identifier(word: &str) -> bool {
    if word.as_bytes().first().is_some_and(u8::is_ascii_uppercase) {
        return true;
    }
    let Some(first) = word.chars().next() else {
        return false;
    };
    if !identifiers::start(first) {
        return false;
    }
    !matches!(
        word,
        "abstract"
            | "assert"
            | "boolean"
            | "break"
            | "byte"
            | "case"
            | "catch"
            | "char"
            | "class"
            | "const"
            | "continue"
            | "default"
            | "do"
            | "double"
            | "else"
            | "enum"
            | "extends"
            | "final"
            | "finally"
            | "float"
            | "for"
            | "goto"
            | "if"
            | "implements"
            | "import"
            | "instanceof"
            | "int"
            | "interface"
            | "long"
            | "native"
            | "new"
            | "package"
            | "private"
            | "protected"
            | "public"
            | "return"
            | "short"
            | "static"
            | "strictfp"
            | "super"
            | "switch"
            | "synchronized"
            | "this"
            | "throw"
            | "throws"
            | "transient"
            | "try"
            | "void"
            | "volatile"
            | "while"
            | "true"
            | "false"
            | "null"
    )
}

pub(crate) fn valid_qualified_name(name: &str) -> bool {
    name.split('.')
        .all(|word| word != "_" && identifier(word) && word.chars().skip(1).all(identifiers::part))
}

/// `SourceVersion.isIdentifier`, which accepts keywords.
pub(crate) fn valid_identifier(word: &str) -> bool {
    let mut chars = word.chars();
    chars.next().is_some_and(identifiers::start) && chars.all(identifiers::part)
}

pub(super) fn type_identifier(word: &str, release: u8) -> bool {
    identifier(word)
        && (release < 14 || word != "yield")
        && (word != "var" || release < 10)
        && (word != "record" || release < 16)
        && (release < 17 || !matches!(word, "sealed" | "permits"))
}

pub(super) fn identifier_token(word: &str) -> bool {
    word == "yield" || identifier(word)
}

/// Type names javac prohibits referencing in `release` (`illegal.ref.to.restricted.type`).
pub(crate) fn restricted_reference(word: &str, release: u8) -> bool {
    matches!(word, "var" | "yield") && restricted_type(word, release).is_some()
}

/// Release javac reports when `word` is a restricted type name in `release`.
pub(super) fn restricted_type(word: &str, release: u8) -> Option<u8> {
    match word {
        "var" if release >= 10 => Some(10),
        "yield" if release >= 14 => Some(14),
        "record" if release >= 16 => Some(14),
        "sealed" | "permits" if release >= 17 => Some(15),
        _ => None,
    }
}

pub(super) const ILLEGAL_TOKEN: &str = "<illegal character>";

fn deprecated_doc(comment: &str) -> bool {
    let Some(doc) = comment.strip_prefix('*') else {
        return false;
    };
    let whitespace = [' ', '\t', '\x0c'];
    doc.contains("@deprecated")
        && doc.trim_matches('*').split(['\r', '\n']).any(|line| {
            line.trim_start_matches(whitespace)
                .trim_start_matches('*')
                .trim_start_matches(whitespace)
                .strip_prefix("@deprecated")
                .is_some_and(|rest| {
                    rest.is_empty() || rest.starts_with(whitespace) || rest.starts_with('\x1a')
                })
        })
}

impl<'a> Source<'a> {
    pub(super) fn tokenize(
        &mut self,
        names: &'a elsa::sync::FrozenVec<Box<str>>,
        doc_comments: Option<bool>,
    ) -> Result<()> {
        let end = self.tokenize_range(names, doc_comments, 0..self.text.len())?;
        self.words.push((end, ""));
        Ok(())
    }

    /// Tokenizes `range`, which must start outside comments and literals. Returns the stop
    /// position.
    pub(super) fn tokenize_range(
        &mut self,
        names: &'a elsa::sync::FrozenVec<Box<str>>,
        doc_comments: Option<bool>,
        range: std::ops::Range<usize>,
    ) -> Result<usize> {
        let source = &self.text[..range.end];
        let mut i = range.start;
        let mut pending = self.doc_comments.len();
        let mut deprecated = false;
        let mut templates: Vec<(bool, usize)> = Vec::new();
        while i < source.len() {
            let tail = &source[i..];
            let byte = tail.as_bytes()[0];
            if byte.is_ascii_whitespace() {
                i += 1;
                continue;
            }
            if byte == b'/' && tail.starts_with("//") {
                let mut length = tail.find(['\r', '\n']).unwrap_or(tail.len());
                if doc_comments == Some(true) && tail.starts_with("///") {
                    let first_line = length;
                    length = doc_comments::line_group_end(tail, length);
                    if i != 0 || length > first_line {
                        self.doc_comments.push(doc_comments::Comment::at(i));
                    }
                }
                i += length;
                continue;
            }
            if byte == b'/' && let Some(comment) = tail.strip_prefix("/*") {
                let Some(end) = comment.find("*/") else {
                    self.lexical_errors.push((i, i, LexicalError::UnclosedComment));
                    self.token_ends.insert(i, source.len());
                    self.words.push((i, ILLEGAL_TOKEN));
                    i = source.len();
                    break;
                };
                if doc_comments.is_some() && comment.starts_with('*') {
                    self.doc_comments.push(doc_comments::Comment::at(i));
                }
                deprecated |= deprecated_doc(&comment[..end]);
                i += 4 + end;
                continue;
            }
            if pending < self.doc_comments.len() {
                let group = &mut self.doc_comments[pending..];
                group.reverse();
                for comment in group {
                    comment.token = i;
                }
                pending = self.doc_comments.len();
            }
            if std::mem::take(&mut deprecated) {
                self.deprecated_docs.push(i);
            }
            if byte == 0x1a {
                break;
            }
            let mut continuation = None;
            if let Some((_, depth)) = templates.last_mut() {
                match byte {
                    b'{' => *depth += 1,
                    b'}' if *depth == 0 => continuation = templates.pop().map(|(block, _)| block),
                    b'}' => *depth -= 1,
                    _ => {}
                }
            }
            let len = if matches!(byte, b'"' | 39) || continuation.is_some() {
                let before = self.lexical_errors.len();
                let template = continuation.is_some()
                    || byte == b'"'
                        && matches!(self.release, 21 | 22)
                        && self.words.last().is_some_and(|&(_, t)| t == ".");
                let previous_error = self.words.last().is_some_and(|w| w.1 == ILLEGAL_TOKEN);
                let len = strings::length(
                    tail,
                    template,
                    continuation,
                    self.compiler_release >= 23,
                    previous_error,
                    |offset, error| {
                        self.lexical_errors.push((i, i + offset, error));
                    },
                );
                if byte == 39 && self.compiler_release >= 25
                    && tail[1..len].chars().next().is_some_and(|ch| ch.len_utf16() > 1)
                {
                    self.lexical_errors.push((i, i, LexicalError::MultipleSurrogates));
                }
                if self.release < 15 && !tail.starts_with("\"\"\"") {
                    let mut bytes = tail[..len].bytes().enumerate();
                    while let Some((_, ch)) = bytes.next() {
                        if ch == b'\\' && let Some((offset, b's')) = bytes.next() {
                            if !self.lexical_errors.iter().any(|e| matches!(e.2, LexicalError::SpaceEscape(_))) {
                                self.lexical_errors.push((i, i + offset, LexicalError::SpaceEscape(self.release)));
                            }
                            break;
                        }
                    }
                }
                if template && tail[..len].ends_with(r"\{") {
                    templates.push((
                        continuation.unwrap_or_else(|| tail.starts_with("\"\"\"")),
                        0,
                    ));
                }
                if self.lexical_errors.len() != before {
                    self.token_ends.insert(i, i + len);
                    self.words.push((i, ILLEGAL_TOKEN));
                    i += len;
                    continue;
                }
                len
            } else if byte.is_ascii_digit()
                || (byte == b'.' || !byte.is_ascii()) && numbers::is_literal(tail)
            {
                let len = numbers::length(tail, self.compiler_release);
                let token = &tail[..len];
                let first = self.lexical_errors.len();
                if !token.is_ascii() {
                    for (offset, ch) in token.char_indices() {
                        if !ch.is_ascii() {
                            self.lexical_errors
                                .push((i, i + offset, LexicalError::NonasciiDigit));
                        }
                    }
                }
                // javac's scanner reports these wherever the literal stands.
                if token.bytes().any(|b| b == b'_' || b.is_ascii_alphabetic()) {
                    numbers::literal(token, false, self.compiler_release, |offset, error| {
                        if error.lexical() {
                            self.lexical_errors
                                .push((i, i + offset, LexicalError::Number(error)));
                        }
                    });
                }
                if !token.is_ascii() {
                    // javac's scanner reports the digits in order before the literal as a
                    // whole, and its log keeps one error for each position.
                    let mut errors = self.lexical_errors.split_off(first);
                    errors.sort_by_key(|(_, pos, error)| {
                        let whole = !matches!(
                            error,
                            LexicalError::NonasciiDigit
                                | LexicalError::Number(crate::diagnostics::NumberError::Underscore)
                        );
                        (whole, *pos)
                    });
                    for error in errors {
                        if self.lexical_errors[first..].iter().all(|e| e.1 != error.1) {
                            self.lexical_errors.push(error);
                        }
                    }
                }
                if numbers::empty_hex_fraction(token) {
                    self.token_ends.insert(i, i + len);
                    self.words.push((i, ILLEGAL_TOKEN));
                    i += len;
                    continue;
                }
                len
            } else if identifiers::start(tail.chars().next().unwrap()) {
                let (len, word) = identifiers::scan(tail, names);
                if len != word.len() {
                    self.token_ends.insert(i, i + len);
                }
                self.words.push((i, word));
                i += len;
                continue;
            } else if tail.as_bytes().first_chunk() == Some(b">>>=") {
                4
            } else if matches!(tail.as_bytes().first_chunk(), Some(b"..." | b"<<=" | b">>=")) {
                3
            } else if tail.as_bytes().first_chunk() == Some(b"..") {
                self.lexical_errors
                    .push((i, i + 1, LexicalError::IllegalDot));
                2
            } else if matches!(
                tail.as_bytes().first_chunk(),
                Some(b"==" | b"!=" | b"<=" | b">=" | b"++" | b"--" | b"&&" | b"||" | b"::"
                    | b"->" | b"+=" | b"-=" | b"*=" | b"/=" | b"%=" | b"&=" | b"|=" | b"^=")
            ) {
                2
            } else if b"(){}[];:.,=+-*/%<>@!?|&^~".contains(&byte) {
                1
            } else {
                let ch = tail.chars().next().unwrap();
                let label = if let Some(unit) = self.surrogates.get(&i) {
                    format!("\\u{unit:04x}")
                } else if ch.is_ascii_graphic() {
                    ch.to_string()
                } else {
                    ch.encode_utf16(&mut [0; 2])
                        .iter()
                        .map(|u| format!("\\u{u:04x}"))
                        .collect()
                };
                self.lexical_errors
                    .push((i, i, LexicalError::IllegalChar(label)));
                self.token_ends.insert(i, i + ch.len_utf8());
                self.words.push((i, ILLEGAL_TOKEN));
                i += ch.len_utf8();
                continue;
            };
            self.words.push((i, &tail[..len]));
            i += len;
        }
        Ok(i)
    }
}

pub(crate) fn primitive_keyword(word: &str) -> bool {
    matches!(
        word,
        "void" | "boolean" | "byte" | "char" | "short" | "int" | "long" | "float" | "double"
    )
}
