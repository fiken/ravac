use super::{Class, Declaration, Result, Source, identifier, identifiers};
use std::path::Path;

impl<'a> Source<'a> {
    pub fn declarations(&mut self, path: &'a Path) -> Result<Vec<Declaration>> {
        if self.release != 21 && self.compiler_release < 25 {
            return Ok(self.scan_declarations(|_| {}));
        }
        let mut first = None;
        let mut uses = Vec::new();
        let mut invalid = Vec::new();
        let declarations = self.scan_declarations(|start| {
            let pos = super::annotations::after_modifiers(&self.words, start);
            let word = self.words[pos].1;
            if matches!(word, "" | "package" | "import" | "module" | "open") {
                return;
            }
            first.get_or_insert(start);
            if matches!(word, "class" | "interface" | "enum" | "record" | "@") {
                return;
            }
            let next = self.words[pos + 1].1;
            if self.compiler_release < 25 {
                if member_start(&self.words, pos) {
                    uses.push(self.words[pos].0);
                } else {
                    invalid.push(self.words[pos].0);
                }
            } else if (identifier(word)
                || matches!(
                    word,
                    "boolean"
                        | "byte"
                        | "char"
                        | "double"
                        | "float"
                        | "int"
                        | "long"
                        | "short"
                        | "void"
                ))
                && (identifier(next) || matches!(next, "[" | "<" | "."))
                || self.compiler_release >= 25 && identifier(word) && next == "("
                || word == "<"
            {
                uses.push(self.words[pos].0);
            } else {
                invalid.push(self.words[pos].0);
            }
        });
        if uses.is_empty() {
            return Ok(declarations);
        }
        let simple = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        if self.compiler_release < 25
            && (!identifier(simple) || !simple.chars().skip(1).all(identifiers::part))
        {
            return Err(format!("invalid unnamed class file name: {simple}"));
        }
        let first = first.unwrap();
        let offset = self.words[first].0;
        self.words.list().splice(
            first..first,
            [
                (offset, "final"),
                (offset, "class"),
                (offset, simple),
                (offset, "{"),
            ],
        );
        let eof = self.words.len() - 1;
        let end = self.words[eof].0;
        // The closing brace takes no space: what javac reports after the last token stays there.
        let (last, token) = self.words[eof - 1];
        let last_end = self.token_ends.get(&last).copied().unwrap_or(last + token.len()).min(end);
        self.token_ends.insert(end, last_end);
        self.words.list().insert(eof, (end, "}"));
        self.unnamed_sites = uses;
        self.invalid_unnamed_items = invalid;
        let mut declarations = self.scan_declarations(|_| {});
        if let Some(top) = declarations.first_mut() {
            top.flags |= super::SYNTHETIC;
        }
        Ok(declarations)
    }

    pub fn primary_pos(&self, top: &Class) -> usize {
        let first = top.hierarchy_sites.as_ref().unwrap().declaration;
        let Some(pos) = self.words.iter().position(|w| w.0 == first) else {
            return first;
        };
        let start = super::annotations::after_modifiers(&self.words, pos + 4);
        if matches!(
            self.words[start].1,
            "class" | "interface" | "enum" | "record" | "@"
        ) {
            return self.words[start].0;
        }
        top.methods
            .iter()
            .filter_map(|m| m.source_span.as_deref().map(|s| s.name))
            .chain(top.fields.iter().filter_map(|f| f.offset))
            .min()
            .unwrap_or(first)
    }

    pub fn package_offset(&self) -> Option<usize> {
        self.words.iter().find(|w| w.1 == "package").map(|w| w.0)
    }

    /// Package name with javac's position (the last dot or the name itself).
    pub fn package_name(&self) -> Option<(String, usize)> {
        let start = self.words.iter().position(|w| w.1 == "package")?;
        let mut offset = self.words.get(start + 1)?.0;
        let mut name = String::new();
        for &(pos, word) in &self.words[start + 1..] {
            match word {
                ";" => break,
                "." => offset = pos,
                _ => {}
            }
            name.push_str(word);
        }
        Some((name, offset))
    }
}

/// Whether javac 21's speculative `topLevelMethodOrFieldDeclaration` parses a method or field
/// at `pos`, after the modifiers.
fn member_start(words: &[(usize, &str)], mut pos: usize) -> bool {
    let word = |i: usize| words.get(i).map_or("", |w| w.1);
    let skip_angles = |mut i: usize| {
        let mut depth = 0usize;
        loop {
            match word(i) {
                "<" => depth += 1,
                ">" => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(i + 1);
                    }
                }
                "" | ";" | "{" | "}" | "(" | ")" | "=" => return None,
                _ => {}
            }
            i += 1;
        }
    };
    let generic = word(pos) == "<";
    if generic {
        let Some(end) = skip_angles(pos) else {
            return false;
        };
        pos = super::annotations::after_modifiers(words, end);
    }
    let void = word(pos) == "void";
    if void || super::primitive_keyword(word(pos)) {
        pos += 1;
    } else if identifier(word(pos)) {
        pos += 1;
        loop {
            if word(pos) == "<" {
                let Some(end) = skip_angles(pos) else {
                    return false;
                };
                pos = end;
            }
            if word(pos) == "." && identifier(word(pos + 1)) {
                pos += 2;
            } else {
                break;
            }
        }
    } else {
        return false;
    }
    if !void {
        while word(pos) == "[" && word(pos + 1) == "]" {
            pos += 2;
        }
    }
    identifier(word(pos))
        && (word(pos + 1) == "(" || !void && !generic && matches!(word(pos + 1), "=" | ";"))
}

impl super::Method {
    pub fn launchable_main(&self) -> bool {
        self.name == "main"
            && self.flags & super::PRIVATE == 0
            && self.ret == super::Type::Void
            && (self.params.is_empty()
                || matches!(self.params.as_slice(), [(_, super::Type::Array(t, _))] if matches!(t.as_ref(), super::Type::Object(n) if n == "java/lang/String")))
    }
}
