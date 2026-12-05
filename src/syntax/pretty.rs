use super::{Class, Expr, Field, Method, Source, Stmt, Type};
use crate::classpath::Classes;
use std::fmt::Write;
use std::ops::Range;

impl Source<'_> {
    pub(crate) fn print_erased(
        &self,
        class: &Class,
        classes: &Classes<'_>,
        package: &str,
        simple: &str,
    ) -> Option<String> {
        Printer {
            class,
            source: self,
            classes,
            imports: Vec::new(),
            spelling: 0..0,
        }
        .declaration(package, simple)
    }
}

struct Printer<'a, 'b> {
    class: &'a Class,
    source: &'a Source<'a>,
    classes: &'a Classes<'b>,
    imports: Vec<String>,
    spelling: Range<usize>,
}

impl Printer<'_, '_> {
    fn declaration(&mut self, package: &str, simple: &str) -> Option<String> {
        let c = self.class;
        let sites = c.hierarchy_sites.as_ref()?;
        let words = self.source.words.as_slice();
        let in_class = &words[words.partition_point(|w| w.0 < sites.start)
            ..words.partition_point(|w| w.0 <= sites.end)];
        if !c.nested.is_empty()
            || !c.initializer_blocks.is_empty()
            || c.components.is_some()
            || c.is_enum_declaration()
            || c.definition.is_some()
            || c.flags & super::SYNTHETIC != 0
            || !c.interfaces.is_empty()
            || sites.parent.is_some()
            || in_class
                .iter()
                .any(|w| matches!(w.1, "@" | "sealed" | "permits"))
        {
            return None;
        }
        let mut members = Vec::new();
        for f in &c.fields {
            members.push((f.offset?, self.field(f)?));
        }
        for m in &c.methods {
            let pos = m.source_span.map_or(0, |span| span.name);
            members.push((pos, self.method(simple, m)?));
        }
        members.sort_by_key(|m| m.0);
        let mut out = String::new();
        if !package.is_empty() {
            writeln!(out, "package {};", package.replace('/', ".")).unwrap();
        }
        let mut index = 0;
        let mut imports = Vec::new();
        while index < words.len() {
            match words[index].1 {
                "import" => {
                    let start = index + 1;
                    let end = start + words[start..].iter().position(|w| w.1 == ";")?;
                    let mut import = String::new();
                    for &(_, word) in &words[start..end] {
                        import.push_str(word);
                        if word == "static" {
                            import.push(' ');
                        }
                    }
                    if import.ends_with(".*")
                        || self
                            .imports
                            .iter()
                            .any(|p| p == import.trim_start_matches("static "))
                    {
                        imports.push(import);
                    }
                    index = end;
                }
                "class" | "interface" | "enum" | "record" => break,
                _ => (),
            }
            index += 1;
        }
        if !imports.is_empty() {
            out.push('\n');
            for import in imports {
                writeln!(out, "import {import};").unwrap();
            }
        }
        let modifiers = self.modifiers(sites.start, sites.declaration);
        let kind = if c.flags & super::INTERFACE != 0 {
            "interface"
        } else {
            "class"
        };
        out.push('\n');
        out.push_str(&self.doc(sites.start, ""));
        writeln!(out, "{modifiers}{kind} {simple} {{").unwrap();
        for (_, member) in members {
            out.push_str(&member);
        }
        out.push_str("}\n");
        Some(out)
    }

    fn doc(&self, pos: usize, indent: &str) -> String {
        let words = &self.source.words;
        let before = words.partition_point(|w| w.0 < pos);
        let last_end = before.checked_sub(1).map_or(0, |i| {
            self.source
                .token_ends
                .get(&words[i].0)
                .copied()
                .unwrap_or(words[i].0 + words[i].1.len())
        });
        let mut gap = &self.source.text[last_end..pos];
        let mut doc = None;
        while !gap.trim_start().is_empty() {
            let rest = gap.trim_start();
            if let Some(comment) = rest.strip_prefix("/*") {
                let Some((content, tail)) = comment.split_once("*/") else {
                    break;
                };
                if let Some(content) = content.strip_prefix('*') {
                    doc = Some(content);
                }
                gap = tail;
            } else if let Some(line) = rest.strip_prefix("//") {
                gap = line.find(['\n', '\r']).map_or("", |i| &line[i..]);
            } else {
                break;
            }
        }
        let Some(doc) = doc else { return String::new() };
        let normalized = doc.replace("\r\n", "\n").replace('\r', "\n");
        let mut lines: Vec<_> = normalized
            .split('\n')
            .enumerate()
            .map(|(i, line)| {
                let stripped = line.trim_start_matches([' ', '\t', '\x0c']);
                if stripped.starts_with('*') {
                    stripped.trim_start_matches('*')
                } else if i == 0 {
                    stripped
                } else {
                    line
                }
            })
            .collect();
        if lines.first() == Some(&"") {
            lines.remove(0);
        }
        while lines.last().is_some_and(|line| line.trim().is_empty()) {
            lines.pop();
        }
        let mut out = String::from("/**\n");
        for line in lines {
            write!(out, "{indent} *").unwrap();
            if line.chars().next().is_some_and(|ch| ch > ' ') {
                out.push(' ');
            }
            writeln!(out, "{line}").unwrap();
        }
        write!(out, "{indent} */\n{indent}").unwrap();
        out
    }
    fn modifiers(&self, start: usize, end: usize) -> String {
        let words = &self.source.words;
        let prefix =
            &words[words.partition_point(|w| w.0 < start)..words.partition_point(|w| w.0 < end)];
        let mut out = String::new();
        for modifier in [
            "public",
            "private",
            "protected",
            "static",
            "final",
            "synchronized",
            "volatile",
            "transient",
            "native",
            "abstract",
            "strictfp",
            "default",
        ] {
            if prefix.iter().any(|w| w.1 == modifier) {
                out.push_str(modifier);
                out.push(' ');
            }
        }
        out
    }

    fn field(&mut self, f: &Field) -> Option<String> {
        if self.class.field_initializer(f).is_some() {
            return None;
        }
        let pos = f.offset?;
        let words = &self.source.words;
        let before = &words[..words.partition_point(|w| w.0 < pos)];
        let first = before
            .iter()
            .rposition(|w| matches!(w.1, "{" | "}" | ";"))
            .map_or(0, |i| i + 1);
        let start = before.get(first)?.0;
        self.spelling = start..pos;
        let mods = self.modifiers(start, pos);
        let doc = self.doc(start, "    ");
        let blank = if doc.is_empty() { "" } else { "    \n" };
        Some(format!(
            "{blank}    {doc}{mods}{} {};\n",
            self.ty(&f.ty)?,
            f.name
        ))
    }

    fn method(&mut self, simple: &str, method: &Method) -> Option<String> {
        let ctor = method.name == "<init>";
        let mods = if let Some(span) = method.source_span {
            self.modifiers(span.start, span.name)
        } else if ctor {
            if self.class.flags & super::PUBLIC != 0 {
                "public ".into()
            } else {
                String::new()
            }
        } else {
            return None;
        };
        let doc = method
            .source_span
            .map_or_else(String::new, |span| self.doc(span.start, "    "));
        self.spelling = method
            .source_span
            .map_or(0..0, |span| span.start..span.name);
        let mut out = format!("    \n    {doc}{mods}");
        if ctor {
            out.push_str(simple);
        } else {
            write!(out, "{} {}", self.ty(&method.ret)?, method.name).unwrap();
        }
        out.push('(');
        let mut header = &self.source.words[0..0];
        if let Some(span) = method.source_span {
            let words = &self.source.words;
            let start = words.partition_point(|w| w.0 <= span.name);
            let end = words.partition_point(|w| w.0 < span.body);
            header = &words[start..end];
        }
        let mut start = 0;
        let receiver = header.iter().position(|w| w.1 == "this");
        if let Some(end) = receiver {
            self.spelling = header[0].0..header[end].0;
            let owner = self.object_name(&self.class.name)?;
            write!(out, "{owner} this").unwrap();
            start = end + 1;
        }
        for (i, (name, ty)) in method.params.iter().enumerate() {
            if i > 0 || receiver.is_some() {
                out.push_str(", ");
            }
            let end = (start..header.len()).find(|&k| {
                header[k].1 == name
                    && header
                        .get(k + 1)
                        .is_some_and(|w| matches!(w.1, "," | ")" | "["))
            })?;
            self.spelling = header[start].0..header[end].0;
            start = end + 1;
            if method.final_params.contains(name) {
                out.push_str("final ");
            }
            let mut printed = self.ty(ty)?;
            if method.flags & super::VARARGS != 0 && i + 1 == method.params.len() {
                printed = format!("{}...", printed.strip_suffix("[]")?);
            }
            write!(out, "{printed} {name}").unwrap();
        }
        out.push(')');
        if !method.exceptions.is_empty() {
            self.spelling = header.get(start)?.0..header.last()?.0 + 1;
            out.push_str(" throws ");
            for (i, name) in method.exceptions.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                out.push_str(&self.ty(&Type::Object(name.clone()))?);
            }
        }
        if method.flags & (super::ABSTRACT | super::NATIVE) != 0 {
            out.push_str(";\n");
            return Some(out);
        }
        out.push_str(" {\n");
        if ctor {
            out.push_str("        super();\n");
        }
        for statement in &method.body {
            match &statement.kind {
                Stmt::Super(None, args) if ctor && args.values.is_empty() => (),
                Stmt::Return { value: None, .. } => out.push_str("        return;\n"),
                Stmt::Return {
                    value: Some(value), ..
                } => {
                    let expr = match &value.expr {
                        Expr::Name(name, _)
                            if method
                                .params
                                .iter()
                                .any(|(n, t)| n == name && t.erased() == method.ret.erased()) =>
                        {
                            name.to_string()
                        }
                        Expr::Int(n) if method.ret == Type::Int => n.to_string(),
                        Expr::Boolean(b) if method.ret == Type::Boolean => b.to_string(),
                        Expr::Null => "null".into(),
                        _ => return None,
                    };
                    writeln!(out, "        return {expr};").unwrap();
                }
                _ => return None,
            }
        }
        out.push_str("    }\n");
        Some(out)
    }

    fn object_name(&mut self, name: &str) -> Option<String> {
        let full = self.classes.qualified_name(name);
        let own = self.class.name.rsplit_once('/').map_or("", |p| p.0);
        let leaf = full.rsplit('.').next()?;
        let words = &self.source.words;
        let words = &words[words.partition_point(|w| w.0 < self.spelling.start)
            ..words.partition_point(|w| w.0 < self.spelling.end)];
        let mut candidates = Vec::new();
        for (i, token) in words.iter().enumerate() {
            if token.1 != leaf {
                continue;
            }
            let mut start = i;
            while start >= 2 && words[start - 1].1 == "." && super::identifier(words[start - 2].1) {
                start -= 2;
            }
            candidates.push(words[start..=i].iter().map(|w| w.1).collect::<String>());
        }
        candidates.push(leaf.to_owned());
        candidates.push(full);
        for candidate in candidates {
            if self
                .classes
                .resolve_type(&self.class.imports, own, &candidate.replace('.', "/"))
                .ok()
                .as_deref()
                != Some(name)
            {
                continue;
            }
            let first = candidate.split('.').next()?;
            if let Some(import) = self.class.imports.file.singles.get(first) {
                self.imports
                    .push(self.classes.qualified_name(&import.binary));
            }
            return Some(candidate);
        }
        None
    }

    fn ty(&mut self, ty: &Type) -> Option<String> {
        Some(match ty.erased() {
            Type::Void => "void".into(),
            Type::Boolean => "boolean".into(),
            Type::Char => "char".into(),
            Type::Byte => "byte".into(),
            Type::Short => "short".into(),
            Type::Int => "int".into(),
            Type::Long => "long".into(),
            Type::Float => "float".into(),
            Type::Double => "double".into(),
            Type::Array(t) => format!("{}[]", self.ty(&t)?),
            Type::Object(name) => self.object_name(&name)?,
            _ => return None,
        })
    }
}
