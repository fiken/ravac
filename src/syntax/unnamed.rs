use super::{Class, Declaration, Result, Source, identifier, identifiers};
use std::path::Path;

impl<'a> Source<'a> {
    pub fn declarations(&mut self, path: &'a Path) -> Result<Vec<Declaration>> {
        if self.release != 21 {
            return Ok(self.scan_declarations(|_| {}));
        }
        let mut first = None;
        let mut uses = Vec::new();
        let mut invalid = Vec::new();
        let declarations = self.scan_declarations(|start| {
            let pos = self.after_modifiers(start);
            let word = self.words[pos].1;
            if matches!(word, "" | "package" | "import" | "module" | "open") {
                return;
            }
            first.get_or_insert(start);
            if matches!(word, "class" | "interface" | "enum" | "record" | "@") {
                return;
            }
            let next = self.words[pos + 1].1;
            if (identifier(word)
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
        if !identifier(simple) || !simple.chars().skip(1).all(identifiers::part) {
            return Err(format!("invalid unnamed class file name: {simple}"));
        }
        let first = first.unwrap();
        let offset = self.words[first].0;
        self.words.splice(
            first..first,
            [
                (offset, "final"),
                (offset, "class"),
                (offset, simple),
                (offset, "{"),
            ],
        );
        let eof = self.words.len() - 1;
        self.words.insert(eof, (self.words[eof].0, "}"));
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
        let start = self.after_modifiers(pos + 4);
        if matches!(
            self.words[start].1,
            "class" | "interface" | "enum" | "record" | "@"
        ) {
            return self.words[start].0;
        }
        top.methods
            .iter()
            .filter_map(|m| m.source_span.map(|s| s.name))
            .chain(top.fields.iter().filter_map(|f| f.offset))
            .min()
            .unwrap_or(first)
    }

    pub fn package_offset(&self) -> Option<usize> {
        self.words.iter().find(|w| w.1 == "package").map(|w| w.0)
    }

    /// Pakkenavnet med javacs posisjon for det: siste punktum, ellers navnet.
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

    fn after_modifiers(&self, mut pos: usize) -> usize {
        loop {
            match self.words[pos].1 {
                "abstract" | "public" | "protected" | "private" | "final" | "strictfp"
                | "static" | "native" | "synchronized" | "volatile" | "transient" | "sealed" => {
                    pos += 1
                }
                "non"
                    if self
                        .words
                        .get(pos + 1..pos + 3)
                        .is_some_and(|s| s[0].1 == "-" && s[1].1 == "sealed") =>
                {
                    pos += 3
                }
                "@" if self.words.get(pos + 1).is_some_and(|w| identifier(w.1)) => {
                    pos += 2;
                    while self.words[pos].1 == "."
                        && self.words.get(pos + 1).is_some_and(|w| identifier(w.1))
                    {
                        pos += 2;
                    }
                    if self.words[pos].1 == "(" {
                        let mut depth = 1;
                        pos += 1;
                        while depth > 0 && !self.words[pos].1.is_empty() {
                            match self.words[pos].1 {
                                "(" => depth += 1,
                                ")" => depth -= 1,
                                _ => {}
                            }
                            pos += 1;
                        }
                    }
                }
                _ => return pos,
            }
        }
    }
}

impl super::Method {
    pub fn launchable_main(&self) -> bool {
        self.name == "main"
            && self.flags & super::PRIVATE == 0
            && self.ret == super::Type::Void
            && (self.params.is_empty()
                || matches!(self.params.as_slice(), [(_, super::Type::Array(t))] if matches!(t.as_ref(), super::Type::Object(n) if n == "java/lang/String")))
    }
}
