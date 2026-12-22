//! Source text of an expression as javac's `Pretty` prints its tree: without comments, with
//! literals by value, adjacent string literals of a concatenation folded as javac's parser
//! does, and Pretty's spaces around operators.

use crate::syntax::{Expr, numbers, strings};
use std::fmt::Write;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Word,
    Literal,
    Text,
    Op,
}

struct Token {
    text: String,
    kind: Kind,
    /// Whitespace or a comment separates it from the previous token.
    space: bool,
}

impl Token {
    fn is(&self, text: &str) -> bool {
        self.kind == Kind::Op && self.text == text
    }

    fn word(&self, text: &str) -> bool {
        self.kind == Kind::Word && self.text == text
    }
}

const OPERATORS: &[&str] = &[
    ">>>=", "<<=", ">>=", "...", "->", "::", "++", "--", "&&", "||", "==", "!=", "<=", ">=", "+=",
    "-=", "*=", "/=", "%=", "&=", "|=", "^=", "<<",
];

const KEYWORDS: &[&str] = &[
    "abstract", "assert", "boolean", "break", "byte", "case", "catch", "char", "class", "const",
    "continue", "default", "do", "double", "else", "enum", "extends", "final", "finally", "float",
    "for", "goto", "if", "implements", "import", "instanceof", "int", "interface", "long",
    "native", "new", "package", "private", "protected", "public", "return", "short", "static",
    "strictfp", "super", "switch", "synchronized", "this", "throw", "throws", "transient", "try",
    "void", "volatile", "while", "true", "false", "null",
];

const PRIMITIVES: &[&str] = &["boolean", "byte", "char", "double", "float", "int", "long", "short"];

const CONTROL: &[&str] = &["if", "for", "while", "switch", "synchronized", "catch", "try"];

/// `contextual_quotes`: javac 25 escapes only the quote of the literal's own kind, javac 21
/// both.
pub(crate) fn simple_text(source: &str, contextual_quotes: bool) -> String {
    let tokens = lex(source, contextual_quotes);
    let generic = generic_brackets(&tokens);
    let mut tokens: Vec<(Token, bool)> = tokens.into_iter().zip(generic).collect();
    merge_shifts(&mut tokens);
    let (tokens, generic): (Vec<_>, Vec<_>) = tokens.into_iter().unzip();
    let (tokens, generic) = fold_strings(tokens, &generic);
    // `toSimpleString` collapses whitespace, also inside literals, and then drops the type
    // Pretty prints as missing.
    let text = print(&tokens, &generic);
    text.split(' ').filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ").replace(MISSING, "")
}

/// `simple_text` of the argument that starts `source`.
pub(crate) fn simple_argument(source: &str, contextual_quotes: bool) -> String {
    let (mut depth, mut end) = (0, 0);
    let mut commas = vec![];
    while end < source.len() {
        let tail = &source[end..];
        if tail.starts_with(char::is_whitespace) {
            end += tail.len() - tail.trim_start().len();
        } else if tail.starts_with("//") {
            end += tail.find(['\r', '\n']).unwrap_or(tail.len());
        } else if let Some(comment) = tail.strip_prefix("/*") {
            end += comment.find("*/").map_or(tail.len(), |close| close + 4);
        } else {
            match tail.as_bytes()[0] {
                b'(' | b'[' | b'{' => depth += 1,
                b')' | b']' | b'}' if depth == 0 => break,
                b')' | b']' | b'}' => depth -= 1,
                b',' if depth == 0 => commas.push(end),
                _ => {}
            }
            end += token(tail, true).0;
        }
    }
    // A comma between type arguments does not end the argument.
    let end = commas.into_iter().find(|&comma| {
        let mut tokens = lex(&source[..end], contextual_quotes);
        let index = lex(&source[..comma], contextual_quotes).len();
        let generic = generic_brackets(&tokens);
        tokens.truncate(index);
        let open = |text: &str| tokens.iter().zip(&generic).filter(|(t, g)| **g && t.is(text)).count();
        open("<") == open(">")
    }).unwrap_or(end);
    simple_text(&source[..end], contextual_quotes)
}

const MISSING: &str = "/*missing*/";

fn lex(source: &str, contextual_quotes: bool) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut space = false;
    let mut i = 0;
    while let Some(c) = source[i..].chars().next() {
        let tail = &source[i..];
        if c.is_whitespace() {
            space = true;
            i += c.len_utf8();
            continue;
        }
        if tail.starts_with("//") {
            space = true;
            i += tail.find(['\r', '\n']).unwrap_or(tail.len());
            continue;
        }
        if let Some(comment) = tail.strip_prefix("/*") {
            space = true;
            i += comment.find("*/").map_or(tail.len(), |end| end + 4);
            continue;
        }
        let (len, kind, text) = token(tail, contextual_quotes);
        tokens.push(Token { text, kind, space });
        space = false;
        i += len;
    }
    tokens
}

/// The length of the token that starts `tail`.
pub(crate) fn token_length(tail: &str) -> usize {
    if tail.is_empty() { 0 } else { token(tail, true).0 }
}

/// The token that starts `tail`, which is not empty: its length, kind and printed text.
fn token(tail: &str, contextual_quotes: bool) -> (usize, Kind, String) {
    let c = tail.chars().next().unwrap();
    if c == '"' || c == '\'' {
        let len = literal_length(tail);
        let raw = &tail[..len];
        match literal(raw, contextual_quotes) {
            Some((text, string)) => (len, if string { Kind::Text } else { Kind::Literal }, text),
            None => (len, Kind::Literal, raw.to_owned()),
        }
    } else if c.is_ascii_digit() || c == '.' && numbers::is_literal(tail) {
        let len = numbers::length(tail, 25).clamp(1, tail.len());
        let len = (len..=tail.len()).find(|&l| tail.is_char_boundary(l)).unwrap_or(tail.len());
        (len, Kind::Literal, number(&tail[..len]))
    } else if c.is_alphabetic() || c == '_' || c == '$' {
        let len = tail
            .find(|ch: char| !(ch.is_alphanumeric() || ch == '_' || ch == '$'))
            .unwrap_or(tail.len());
        (len, Kind::Word, tail[..len].to_owned())
    } else {
        let len = OPERATORS
            .iter()
            .find(|op| tail.starts_with(**op))
            .map_or(c.len_utf8(), |op| op.len());
        (len, Kind::Op, tail[..len].to_owned())
    }
}

/// The length of the string, text block or character literal that starts `tail`.
fn literal_length(tail: &str) -> usize {
    let block = tail.starts_with("\"\"\"");
    let quote = tail.as_bytes()[0];
    let bytes = tail.as_bytes();
    let mut i = if block { 3 } else { 1 };
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 1,
            b'"' if block && tail[i..].starts_with("\"\"\"") => return i + 3,
            b'\r' | b'\n' if !block => return i,
            b if b == quote && !block => return i + 1,
            _ => {}
        }
        i += 1;
    }
    tail.len()
}

/// A literal as Pretty prints its value, and whether it is a string.
fn literal(raw: &str, contextual_quotes: bool) -> Option<(String, bool)> {
    if let Some(inner) = raw.strip_prefix('\'').and_then(|r| r.strip_suffix('\'')) {
        let value = if inner.starts_with('\\') {
            strings::decode(&format!("\"{inner}\"")).ok()?
        } else {
            inner.to_owned()
        };
        let mut units = value.encode_utf16();
        let unit = units.next()?;
        if units.next().is_some() {
            return None;
        }
        let mut text = String::from("'");
        quote(&mut text, unit, Some(true).filter(|_| contextual_quotes));
        text.push('\'');
        return Some((text, false));
    }
    let closed = if raw.starts_with("\"\"\"") {
        raw.len() >= 6 && raw.ends_with("\"\"\"")
    } else {
        raw.len() >= 2 && raw.ends_with('"')
    };
    closed.then_some(())?;
    let value = strings::decode(raw).ok()?;
    let mut text = String::from("\"");
    for unit in value.encode_utf16() {
        quote(&mut text, unit, Some(false).filter(|_| contextual_quotes));
    }
    text.push('"');
    Some((text, true))
}

/// javac's `Convert.quote`, which escapes both quotes without a character context.
fn quote(out: &mut String, unit: u16, char_context: Option<bool>) {
    match unit {
        8 => out.push_str("\\b"),
        9 => out.push_str("\\t"),
        10 => out.push_str("\\n"),
        12 => out.push_str("\\f"),
        13 => out.push_str("\\r"),
        39 if char_context != Some(false) => out.push_str("\\'"),
        34 if char_context != Some(true) => out.push_str("\\\""),
        92 => out.push_str("\\\\"),
        32..=126 => out.push(char::from(unit as u8)),
        _ => write!(out, "\\u{unit:04x}").unwrap(),
    }
}

/// A numeric literal as Pretty prints its value.
fn number(raw: &str) -> String {
    let mut failed = false;
    match numbers::literal(raw, false, 25, |_, _| failed = true) {
        _ if failed => raw.to_owned(),
        Expr::Int(n) => n.to_string(),
        Expr::Long(n) => format!("{n}L"),
        Expr::Float(f) => format!("{}F", java_decimal(format!("{f:e}"))),
        Expr::Double(d) => java_decimal(format!("{d:e}")),
        _ => raw.to_owned(),
    }
}

/// `Double.toString` of a finite value whose shortest digits Rust prints as `d.ddde-n`.
fn java_decimal(exp: String) -> String {
    let Some((mantissa, exponent)) = exp.split_once('e') else {
        return exp;
    };
    let Ok(exponent) = exponent.parse::<i32>() else {
        return exp;
    };
    let (sign, mantissa) = match mantissa.strip_prefix('-') {
        Some(m) => ("-", m),
        None => ("", mantissa),
    };
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    if digits.bytes().all(|b| b == b'0') {
        return format!("{sign}0.0");
    }
    if (-3..7).contains(&exponent) {
        let point = exponent + 1;
        let (int, frac) = if point <= 0 {
            ("0".to_owned(), format!("{}{digits}", "0".repeat(-point as usize)))
        } else {
            let point = point as usize;
            let padded = format!("{digits:0<point$}");
            (padded[..point].to_owned(), padded[point..].to_owned())
        };
        let frac = frac.trim_end_matches('0');
        let frac = if frac.is_empty() { "0" } else { frac };
        format!("{sign}{int}.{frac}")
    } else {
        let frac = digits[1..].trim_end_matches('0');
        let frac = if frac.is_empty() { "0" } else { frac };
        format!("{sign}{}.{frac}E{exponent}", &digits[..1])
    }
}

/// Which `<` and `>` enclose type arguments.
fn generic_brackets(tokens: &[Token]) -> Vec<bool> {
    let mut generic = vec![false; tokens.len()];
    let typeish = |t: &Token| match t.kind {
        Kind::Word => type_word(&t.text),
        Kind::Op => matches!(t.text.as_str(), "." | "," | "?" | "[" | "]" | "&" | "@"),
        _ => false,
    };
    for i in 0..tokens.len() {
        if !tokens[i].is("<") || generic[i] {
            continue;
        }
        let prev = i.checked_sub(1).map(|p| &tokens[p]);
        let forced = prev.is_some_and(|p| p.is(".") || p.is("::") || p.word("new"));
        let after_type = prev.is_some_and(|p| p.kind == Kind::Word && !keyword(&p.text));
        if !forced && !after_type {
            continue;
        }
        let mut depth = 0;
        let mut brackets = vec![];
        let mut close = None;
        for (j, t) in tokens.iter().enumerate().skip(i) {
            if t.is("<") || t.is(">") {
                depth += if t.is("<") { 1 } else { -1 };
                brackets.push(j);
                if depth == 0 {
                    close = Some(j);
                    break;
                }
            } else if !typeish(t) {
                break;
            }
        }
        let Some(close) = close else {
            continue;
        };
        let follows = tokens.get(close + 1).is_none_or(|n| match n.kind {
            Kind::Word => !keyword(&n.text) || n.text == "this" || n.text == "super",
            Kind::Op => matches!(
                n.text.as_str(),
                "(" | ")" | "::" | "." | "[" | "," | "{" | "..." | "&" | ";" | "@"
            ),
            _ => false,
        });
        if forced || follows {
            for j in brackets {
                generic[j] = true;
            }
        }
    }
    generic
}

fn keyword(word: &str) -> bool {
    KEYWORDS.contains(&word)
}

/// A word that can be part of a type.
fn type_word(word: &str) -> bool {
    !keyword(word) || PRIMITIVES.contains(&word) || word == "extends" || word == "super"
}

/// Joins adjacent `>` outside type arguments into a shift operator.
fn merge_shifts(tokens: &mut Vec<(Token, bool)>) {
    let mut i = 0;
    while i + 1 < tokens.len() {
        let joins = {
            let ((t, g), (n, ng)) = (&tokens[i], &tokens[i + 1]);
            (t.is(">") || t.is(">>")) && !g && n.is(">") && !ng && !n.space
        };
        if joins {
            tokens.remove(i + 1);
            tokens[i].0.text.push('>');
            continue;
        }
        i += 1;
    }
}

struct Tokens<'t> {
    tokens: &'t [Token],
    generic: &'t [bool],
    /// The other parenthesis of each parenthesis.
    pairs: Vec<Option<usize>>,
    depth: Vec<i32>,
}

#[derive(PartialEq)]
enum Paren {
    Call,
    Control,
    Cast,
    Lambda { implicit: bool },
    Group,
}

impl<'t> Tokens<'t> {
    fn new(tokens: &'t [Token], generic: &'t [bool]) -> Self {
        let mut pairs = vec![None; tokens.len()];
        let mut depth = vec![0; tokens.len()];
        let mut open = vec![];
        let mut d = 0;
        for (i, t) in tokens.iter().enumerate() {
            if t.kind == Kind::Op && matches!(t.text.as_str(), ")" | "]" | "}") {
                d -= 1;
            }
            depth[i] = d;
            if t.kind == Kind::Op && matches!(t.text.as_str(), "(" | "[" | "{") {
                d += 1;
            }
            if t.is("(") {
                open.push(i);
            } else if t.is(")")
                && let Some(o) = open.pop()
            {
                pairs[o] = Some(i);
                pairs[i] = Some(o);
            }
        }
        Self { tokens, generic, pairs, depth }
    }

    fn generic(&self, i: usize) -> bool {
        self.generic[i]
    }

    /// Whether the token at `i` ends an operand, so that a `+` or `-` after it is binary.
    fn operand_end(&self, i: usize) -> bool {
        let t = &self.tokens[i];
        match t.kind {
            Kind::Literal | Kind::Text => true,
            Kind::Word => {
                !keyword(&t.text)
                    || matches!(t.text.as_str(), "this" | "super" | "true" | "false" | "null" | "class")
            }
            Kind::Op => match t.text.as_str() {
                "]" => true,
                ")" => !matches!(self.paren(i), Paren::Cast | Paren::Control),
                "++" | "--" => i > 0 && self.operand_end(i - 1),
                _ => false,
            },
        }
    }

    /// What the parentheses closed at `close` are.
    fn paren(&self, close: usize) -> Paren {
        let tokens = self.tokens;
        let Some(open) = self.pairs[close] else {
            return Paren::Group;
        };
        let inner = &tokens[open + 1..close];
        let next = tokens.get(close + 1);
        if next.is_some_and(|n| n.is("->")) {
            let implicit = inner
                .iter()
                .enumerate()
                .all(|(k, t)| if k % 2 == 0 { t.kind == Kind::Word } else { t.is(",") });
            return Paren::Lambda { implicit };
        }
        if let Some(before) = open.checked_sub(1).map(|b| &tokens[b]) {
            if before.kind == Kind::Word && CONTROL.contains(&before.text.as_str()) {
                return Paren::Control;
            }
            let call = match before.kind {
                Kind::Word => !keyword(&before.text) || matches!(before.text.as_str(), "this" | "super"),
                Kind::Op => before.is(")") || before.is("]") || before.is(">") && self.generic(open - 1),
                _ => false,
            };
            if call {
                return Paren::Call;
            }
        }
        let typeish = !inner.is_empty()
            && inner.iter().enumerate().all(|(k, t)| match t.kind {
                Kind::Word => type_word(&t.text),
                Kind::Op => {
                    matches!(t.text.as_str(), "." | "," | "?" | "[" | "]" | "&" | "@")
                        || (t.is("<") || t.is(">")) && self.generic(open + 1 + k)
                }
                _ => false,
            });
        let primitive = inner.len() == 1 && PRIMITIVES.contains(&inner[0].text.as_str());
        let operand = next.is_some_and(|n| match n.kind {
            Kind::Literal | Kind::Text => true,
            Kind::Word => {
                !keyword(&n.text)
                    || matches!(n.text.as_str(), "this" | "super" | "new" | "true" | "false" | "null" | "switch")
            }
            Kind::Op => {
                matches!(n.text.as_str(), "(" | "!" | "~")
                    || primitive && matches!(n.text.as_str(), "+" | "-" | "++" | "--")
            }
        });
        if typeish && operand { Paren::Cast } else { Paren::Group }
    }

    /// Whether `t` at `i` is a binary operator, which Pretty spaces on both sides. Tracks the
    /// open conditionals, by depth, whose `:` is one.
    fn binary(&self, i: usize, conditionals: &mut Vec<i32>) -> bool {
        let t = &self.tokens[i];
        if t.kind != Kind::Op {
            return t.word("instanceof");
        }
        match t.text.as_str() {
            "+" | "-" => i > 0 && self.operand_end(i - 1),
            "<" | ">" => !self.generic(i),
            "?" => {
                let wildcard = i > 0
                    && (self.tokens[i - 1].is("<") || self.tokens[i - 1].is(","))
                    && self.tokens.get(i + 1).is_none_or(|n| {
                        n.is(">") || n.is(",") || n.word("extends") || n.word("super")
                    });
                if !wildcard {
                    conditionals.push(self.depth[i]);
                }
                !wildcard
            }
            ":" => {
                if conditionals.last() == Some(&self.depth[i]) {
                    conditionals.pop();
                    return true;
                }
                !self.label_colon(i)
            }
            "*" | "/" | "%" | "==" | "!=" | "<=" | ">=" | "&&" | "||" | "&" | "|" | "^" | "=" | "+="
            | "-=" | "*=" | "/=" | "%=" | "&=" | "|=" | "^=" | "<<=" | ">>=" | ">>>=" | "<<" | ">>"
            | ">>>" => true,
            _ => false,
        }
    }

    /// Whether the parentheses closed at `close` hold the condition of a `do` loop.
    fn do_while(&self, close: usize) -> bool {
        let Some(open) = self.pairs[close] else {
            return false;
        };
        if open < 2 || !self.tokens[open - 1].word("while") {
            return false;
        }
        let end = open - 2;
        let depth = self.depth[end];
        if self.tokens[end].is("}") {
            return (0..end)
                .rev()
                .find(|&j| self.depth[j] == depth && self.tokens[j].is("{"))
                .is_some_and(|b| b > 0 && self.tokens[b - 1].word("do"));
        }
        let start = (0..end)
            .rev()
            .find(|&j| {
                self.depth[j] < depth
                    || self.depth[j] == depth && ["{", ";", "}"].iter().any(|s| self.tokens[j].is(s))
            })
            .map_or(0, |j| j + 1);
        self.tokens[start].word("do")
    }

    /// Whether the `:` at `colon` ends a statement label or a switch label, which Pretty
    /// prints with no space before.
    fn label_colon(&self, colon: usize) -> bool {
        let statement = colon == 1
            || colon > 1
                && self.tokens[colon - 1].kind == Kind::Word
                && ["{", ";", "}", ":"].iter().any(|s| self.tokens[colon - 2].is(s));
        statement || self.case_arrow(colon)
    }

    /// Whether the `->` at `arrow` is a switch rule's, after `case` or `default`.
    fn case_arrow(&self, arrow: usize) -> bool {
        for j in (0..arrow).rev() {
            let t = &self.tokens[j];
            if self.depth[j] < self.depth[arrow] {
                return false;
            }
            if self.depth[j] > self.depth[arrow] {
                continue;
            }
            if t.is(";") || t.is("->") || t.is("{") || t.is("}") {
                return false;
            }
            if t.word("case") || t.word("default") {
                return true;
            }
        }
        false
    }

    /// Whether the generic `>` at `close` ends the type arguments of a method, as in `x.<T>m()`.
    fn method_type_arguments(&self, close: usize) -> bool {
        let mut depth = 0;
        for j in (0..=close).rev() {
            if self.tokens[j].is(">") {
                depth += 1;
            } else if self.tokens[j].is("<") {
                depth -= 1;
                if depth == 0 {
                    return j > 0 && (self.tokens[j - 1].is(".") || self.tokens[j - 1].is("::"));
                }
            }
        }
        false
    }
}

/// Separates the binary expressions that javac's parser reads at once (`term2`).
fn delimits(t: &Token) -> bool {
    match t.kind {
        Kind::Op => matches!(
            t.text.as_str(),
            "," | ";" | "?" | ":" | "->" | "=" | "+=" | "-=" | "*=" | "/=" | "%=" | "&=" | "|="
                | "^=" | "<<=" | ">>=" | ">>>=" | "}"
        ),
        Kind::Word => matches!(
            t.text.as_str(),
            "return" | "throw" | "case" | "assert" | "else" | "do" | "yield" | "default"
        ),
        _ => false,
    }
}

/// Folds the adjacent string literals of a concatenation as javac's parser does: in an
/// expression whose last lowest operator is `+`, along the `+` chain of its left operands.
fn fold_strings(tokens: Vec<Token>, generic: &[bool]) -> (Vec<Token>, Vec<bool>) {
    let mut keep = vec![true; tokens.len()];
    let mut merged: Vec<Option<String>> = vec![None; tokens.len()];
    {
        let view = Tokens::new(&tokens, generic);
        for start in 0..tokens.len() {
            let opens = |t: &Token| delimits(t) || t.is("(") || t.is("[") || t.is("{");
            if delimits(&tokens[start]) || start > 0 && !opens(&tokens[start - 1]) {
                continue;
            }
            let depth = view.depth[start];
            let end = (start..tokens.len())
                .find(|&e| view.depth[e] < depth || view.depth[e] == depth && delimits(&tokens[e]))
                .unwrap_or(tokens.len());
            fold_segment(&view, start..end, &mut keep, &mut merged);
        }
    }
    let mut kept = vec![];
    let mut kept_generic = vec![];
    for (((mut t, keep), merged), g) in tokens.into_iter().zip(keep).zip(merged).zip(generic) {
        if keep {
            if let Some(text) = merged {
                t.text = text;
            }
            kept.push(t);
            kept_generic.push(*g);
        }
    }
    (kept, kept_generic)
}

fn fold_segment(
    view: &Tokens<'_>,
    range: std::ops::Range<usize>,
    keep: &mut [bool],
    merged: &mut [Option<String>],
) {
    let tokens = view.tokens;
    let depth = view.depth[range.start];
    let top: Vec<usize> = range.clone().filter(|&i| view.depth[i] == depth).collect();
    let lower = |i: usize| {
        let t = &tokens[i];
        t.word("instanceof")
            || t.kind == Kind::Op
                && (matches!(
                    t.text.as_str(),
                    "<<" | ">>" | ">>>" | "<=" | ">=" | "==" | "!=" | "&" | "^" | "|" | "&&" | "||"
                ) || (t.is("<") || t.is(">")) && !view.generic(i))
    };
    if top.iter().any(|&i| lower(i)) {
        return;
    }
    let additive: Vec<usize> = top
        .into_iter()
        .filter(|&i| (tokens[i].is("+") || tokens[i].is("-")) && i > range.start && view.operand_end(i - 1))
        .collect();
    if !additive.last().is_some_and(|&i| tokens[i].is("+")) {
        return;
    }
    // A `-` before the chain makes the difference before it one operand.
    let chain = additive.iter().rposition(|&i| tokens[i].is("-")).map_or(0, |p| p + 1);
    let mut start = if chain == 0 { range.start } else { additive[chain - 1] + 1 };
    let mut operands = vec![];
    for &op in &additive[chain..] {
        operands.push(start..op);
        start = op + 1;
    }
    operands.push(start..range.end);
    let literal = |k: usize| {
        let r = &operands[k];
        r.len() == 1 && tokens[r.start].kind == Kind::Text && !(k == 0 && chain > 0)
    };
    let mut k = 0;
    while k < operands.len() {
        let mut j = k;
        while j < operands.len() && literal(j) {
            j += 1;
        }
        if j - k > 1 {
            let mut text = String::from("\"");
            for op in &operands[k..j] {
                let t = &tokens[op.start].text;
                text.push_str(&t[1..t.len() - 1]);
            }
            text.push('"');
            merged[operands[k].start] = Some(text);
            for op in &operands[k + 1..j] {
                keep[op.start] = false;
                keep[op.start - 1] = false;
            }
        }
        k = j.max(k + 1);
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Brace {
    Block,
    Array,
}

fn print(tokens: &[Token], generic: &[bool]) -> String {
    let view = Tokens::new(tokens, generic);
    let mut out = String::new();
    let mut conditionals = vec![];
    let mut braces = vec![];
    let mut tight_until = None;
    let mut binary = vec![false; tokens.len()];
    for (i, t) in tokens.iter().enumerate() {
        binary[i] = view.binary(i, &mut conditionals);
        let case_arrow = |j: usize| tokens[j].is("->") && view.case_arrow(j);
        let word_like = |t: &Token| t.kind != Kind::Op;
        let space = i > 0 && {
            let (pi, p) = (i - 1, &tokens[i - 1]);
            let op = |text: &str| t.kind == Kind::Op && t.text == text;
            if binary[i] || binary[pi] || case_arrow(i) || case_arrow(pi) {
                true
            } else if t.is("->") || p.is("->") {
                false
            } else if p.is(";") || p.is(":") {
                true
            } else if t.is(";") && (p.is("{") || p.is(";")
                || p.is(")") && view.paren(pi) == Paren::Control && !view.do_while(pi)
                || p.word("else") || p.word("do"))
            {
                // An empty statement.
                true
            } else if [",", ";", ")", "]", ".", "::", "..."].iter().any(|s| op(s))
                || (t.is("++") || t.is("--")) && view.operand_end(pi)
            {
                false
            } else if p.kind == Kind::Op && matches!(p.text.as_str(), "(" | "[" | "." | "::" | "@" | "!" | "~")
                || matches!(p.text.as_str(), "+" | "-" | "++" | "--") && p.kind == Kind::Op
                    && !(pi > 0 && view.operand_end(pi - 1))
            {
                false
            } else if p.is(",") {
                tight_until.is_none_or(|end| pi > end)
            } else if (t.is("<") || t.is(">")) && view.generic(i) || p.is("<") && view.generic(pi) {
                false
            } else if p.is(">") && view.generic(pi) {
                t.kind == Kind::Word && !view.method_type_arguments(pi)
            } else if t.is("(") {
                match p.kind {
                    Kind::Word => keyword(&p.text) && p.text != "this" && p.text != "super",
                    _ => !p.is(")") && !p.is("]") && t.space,
                }
            } else if t.is("[") {
                false
            } else if p.is(")") && view.paren(pi) == Paren::Cast {
                false
            } else if t.is("{") {
                // An anonymous class body follows the arguments directly.
                !p.is("]") && !(p.is(")") && view.paren(pi) == Paren::Call)
            } else if p.is("{") || t.is("}") {
                braces.last() == Some(&Brace::Block)
            } else {
                t.space || (word_like(p) || p.is("}")) && word_like(t)
            }
        };
        if space {
            out.push(' ');
        }
        // A local variable declared with `var` has no type in the tree.
        let inferred = t.word("var")
            && tokens.get(i + 1).is_some_and(|n| n.kind == Kind::Word)
            && tokens.get(i + 2).is_some_and(|n| ["=", ":", ";", ",", ")"].iter().any(|s| n.is(s)));
        let bare_parameter = t.kind == Kind::Word
            && tokens.get(i + 1).is_some_and(|n| n.is("->"))
            && !view.case_arrow(i + 1);
        if bare_parameter {
            write!(out, "({})", t.text).unwrap();
        } else if inferred {
            out.push_str(MISSING);
        } else {
            out.push_str(&t.text);
        }
        if t.is("(")
            && let Some(close) = view.pairs[i]
            && view.paren(close) == (Paren::Lambda { implicit: true })
        {
            tight_until = Some(close);
        }
        if t.is("{") {
            let p = i.checked_sub(1).map(|p| &tokens[p]);
            let array = p.is_some_and(|p| p.is("]") || p.is("="))
                || p.is_some_and(|p| p.is(",") || p.is("{")) && braces.last() == Some(&Brace::Array);
            braces.push(if array { Brace::Array } else { Brace::Block });
        } else if t.is("}") {
            braces.pop();
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{simple_text, token_length};

    #[test]
    fn survives_partial_and_odd_tokens() {
        for source in [
            "", "'", "''", "'\\", "\"", "\"\"\"", "\"\"\"\"", "\"\"\"x\"\"\"", "\"\\", "/*", "//", "1e", "0x",
            "0b", "1_", "09", "1.", "1..2", ".e1", "0x.p1", "1e+", "æ", "😀", "'😀'", "'\\uD83D'", "\"\\q\"",
            "x -> ", "->", ")", "(", "}", "{", "<", ">", "a<b<c", "? :", "case", "do", "while () ;", "١٢",
        ] {
            simple_text(source, true);
            simple_text(source, false);
            token_length(source);
        }
    }

    #[test]
    fn quotes_as_javac_21() {
        assert_eq!(simple_text(r#"'"' + "'\"""#, false), r#"'\"' + "\'\"""#);
    }

    #[test]
    fn prints_as_pretty() {
        for (source, pretty) in [
            (r#""\101""#, r#""A""#),
            ("\"\"\"\n    \"\"\"", r#""""#),
            ("\"\"\"\n    a\\tb\n      c\"\"\"", r#""a\tb\n c""#),
            (r#""a  b""#, r#""a b""#),
            (r#"/* c */ "x" // d"#, r#""x""#),
            (r#""a" + "b""#, r#""ab""#),
            (r#""x" + 1 + "y" + "z""#, r#""x" + 1 + "yz""#),
            (r#""a" + "b".length()"#, r#""a" + "b".length()"#),
            (r#"(Object) "a" + "b""#, r#"(Object)"a" + "b""#),
            (r#""a" + "b" == s"#, r#""a" + "b" == s"#),
            (r#"1 - 2 + "a" + "b""#, r#"1 - 2 + "ab""#),
            ("1/*x*/+/*y*/2", "1 + 2"),
            ("-x.length()+\"\"", "-x.length() + \"\""),
            ("'\"'", "'\"'"),
            ("'\\''", "'\\''"),
            ("'é'", "'\\u00e9'"),
            ("\"æ😀\"", "\"\\u00e6\\ud83d\\ude00\""),
            ("0xFFFFFFFF", "-1"),
            ("1e3", "1000.0"),
            ("1e10", "1.0E10"),
            (".5f", "0.5F"),
            ("0x1p3", "8.0"),
            ("017", "15"),
            ("0b101L", "5L"),
            ("1.0e-4", "1.0E-4"),
            ("123456789.0", "1.23456789E8"),
            ("1_0.0_1d", "10.01"),
            ("3.4028235e38f", "3.4028235E38F"),
            ("a ? b : c", "a ? b : c"),
            ("a?b:c", "a ? b : c"),
            ("new ArrayList<String>()", "new ArrayList<String>()"),
            ("Map<String,Integer> m", "Map<String, Integer> m"),
            ("i < n && j > m", "i < n && j > m"),
            ("x.<String>m(a,b)", "x.<String>m(a, b)"),
            ("(a, b) -> a", "(a,b)->a"),
            ("x -> y -> x", "(x)->(y)->x"),
            ("(String a, String b) -> a", "(String a, String b)->a"),
            ("(int) -1", "(int)-1"),
            ("a >> 2 >>> b", "a >> 2 >>> b"),
            ("List<List<String>> l", "List<List<String>> l"),
            ("new int[] {1, 2}", "new int[]{1, 2}"),
            ("String::valueOf", "String::valueOf"),
            ("new Object() { }", "new Object(){ }"),
            ("if (x) { }", "if (x) { }"),
            ("{;}", "{ ; }"),
            ("{while(true);}", "{ while (true) ; }"),
            ("{for(;;);}", "{ for (; ; ) ; }"),
            ("{for(Object o:f());}", "{ for (Object o : f()) ; }"),
            ("{assert true:1;}", "{ assert true : 1; }"),
            ("{L:;}", "{ L: ; }"),
            ("{var y=x;}", "{  y = x; }"),
            ("{Runnable r=()->{};}", "{ Runnable r = ()->{ }; }"),
            ("{do;while(true);}", "{ do ; while (true); }"),
            ("{do{}while(true);while(x);}", "{ do { } while (true); while (x) ; }"),
            ("switch (x) { case 1: f(); default: g(); }", "switch (x) { case 1: f(); default: g(); }"),
            ("x++ + ++y", "x++ + ++y"),
            ("switch (x) { case 1 -> 2; default -> 3; }", "switch (x) { case 1 -> 2; default -> 3; }"),
        ] {
            assert_eq!(simple_text(source, true), pretty, "{source}");
        }
    }
}
