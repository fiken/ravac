use super::{Class, Field, Method, Source, Stmt, Type};
mod expressions;
pub(crate) use expressions::quoted;
mod lambdas;
mod simple;
pub(crate) use simple::{simple_argument, simple_text, token_length};
mod statements;
use crate::classpath::Classes;
use crate::hash::HashMap;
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
        let mut members = HashMap::<_, Vec<_>>::default();
        for name in &class.nested {
            let nested = classes.source_class(name)?;
            if nested.local.is_none() && nested.anonymous.is_none() {
                members
                    .entry(nested.enclosing.as_deref()?)
                    .or_default()
                    .push(nested);
            }
        }
        let mut printer = Printer {
            members: &members,
            class,
            source: self,
            classes,
            imports: Vec::new(),
            locals: Default::default(),
            spelling: 0..0,
        };
        let declaration = printer.declaration(simple)?;
        let mut out = printer.preamble(package)?;
        out.push_str(&declaration);
        Some(out)
    }
}

struct Printer<'a, 'b> {
    members: &'a HashMap<&'a str, Vec<&'a Class>>,
    class: &'a Class,
    source: &'a Source<'a>,
    classes: &'a Classes<'b>,
    imports: Vec<String>,
    locals: HashMap<String, Type>,
    spelling: Range<usize>,
}

impl Printer<'_, '_> {
    fn declaration(&mut self, simple: &str) -> Option<String> {
        let c = self.class;
        let sites = c.hierarchy_sites.as_ref()?;
        let words = self.source.words.as_slice();
        let in_class = &words[words.partition_point(|w| w.0 < sites.start)
            ..words.partition_point(|w| w.0 <= sites.end)];
        if self
            .classes
            .source_output
            .as_ref()?
            .bridge_owners
            .borrow()
            .contains(&c.name)
            || c.components.is_some()
            || c.is_enum_declaration()
            || c.definition.is_some()
            || c.flags & super::SYNTHETIC != 0
            || !c.interfaces.is_empty()
            || in_class
                .iter()
                .any(|w| matches!(w.1, "@" | "sealed" | "permits"))
        {
            return None;
        }
        let members = self.body(simple, None)?;
        let mut out = String::new();
        let mut parent = String::new();
        if let Some(site) = &sites.parent {
            let extends = in_class
                .iter()
                .rposition(|w| w.0 < site.offset && w.1 == "extends")?;
            self.spelling = in_class[extends].0..in_class.iter().find(|w| w.1 == "{")?.0;
            write!(parent, " extends {}", self.object_name(c.parent.as_ref()?)?).unwrap();
        }
        let mut modifiers = self.modifiers(sites.start, sites.declaration);
        if c.enclosing
            .as_deref()
            .and_then(|name| self.classes.source_class(name))
            .is_some_and(|owner| owner.flags & super::INTERFACE != 0)
        {
            modifiers = format!(
                "public static {}",
                modifiers
                    .split_whitespace()
                    .filter(|m| !matches!(*m, "public" | "static"))
                    .map(|m| format!("{m} "))
                    .collect::<String>()
            );
        }
        let kind = if c.flags & super::INTERFACE != 0 {
            "interface"
        } else {
            "class"
        };
        out.push('\n');
        out.push_str(&self.doc(sites.start, ""));
        writeln!(out, "{modifiers}{kind} {simple}{parent} {{").unwrap();
        out.push_str(&members);
        out.push_str("}\n");
        Some(out)
    }

    fn block(&mut self, statements: &[super::Statement], modifier: &str) -> Option<String> {
        let body = self.statements(statements, None)?;
        Some(format!(
            "    {modifier}{{\n{}    }}\n",
            indent(&indent(&body))
        ))
    }

    fn body(&mut self, simple: &str, anonymous_ctor: Option<String>) -> Option<String> {
        let c = self.class;
        let mut members = Vec::new();
        for f in &c.fields {
            members.push((f.offset?, self.field(f)?));
        }
        for m in &c.methods {
            if m.name == "<clinit>" {
                for s in &m.body {
                    if matches!(s.kind, Stmt::InitStatic(..)) {
                        continue;
                    }
                    let Stmt::StaticBlock(start, _, statements) = &s.kind else {
                        return None;
                    };
                    members.push((*start, self.block(statements, "static ")?));
                }
                continue;
            }
            if m.name == "<init>"
                && let Some(ctor) = &anonymous_ctor
            {
                members.push((0, ctor.clone()));
                continue;
            }
            let pos = m.source_span.as_deref().map_or(0, |span| span.name);
            members.push((pos, self.method(simple, m)?));
        }
        for &nested in self.members.get(c.name.as_str()).into_iter().flatten() {
            let mut child = Printer {
                class: nested,
                members: self.members,
                source: self.source,
                classes: self.classes,
                imports: vec![],
                locals: Default::default(),
                spelling: 0..0,
            };
            let decl = child.declaration(nested.member_name.as_deref()?)?;
            self.imports.extend(child.imports);
            members.push((nested.hierarchy_sites.as_ref()?.start, indent(&decl)));
        }
        for block in &c.initializer_blocks {
            members.push((block.offset, self.block(&block.body, "")?));
        }
        members.sort_by_key(|m| m.0);
        let mut body: String = members.into_iter().map(|(_, text)| text).collect();
        let owners = self.classes.source_output.as_ref()?.lambdas.borrow();
        if self.classes.compiler_level < 24
            && let Some(lambdas) = owners.get(&c.name)
        {
            // LambdaToMethod numbers bodies in source postorder; initializer copies can be emitted earlier.
            let order = |l: &crate::output::source::LoweredLambda| {
                (
                    l.expression.body_end,
                    std::cmp::Reverse(l.expression.offset),
                )
            };
            if !lambdas.values().is_sorted_by_key(order) {
                return None;
            }
            let mut methods = Vec::new();
            for (i, lambda) in lambdas.values().enumerate() {
                let number = lambda
                    .method
                    .name
                    .rsplit('$')
                    .next()?
                    .parse::<usize>()
                    .ok()?;
                if number == i {
                    methods.push(lambda);
                } else if number > i
                    || lambdas.get_index(number)?.1.method.name != lambda.method.name
                {
                    return None;
                }
            }
            for lambda in methods.into_iter().rev() {
                body.push_str(&self.lambda_method(lambda)?);
            }
        }
        Some(body)
    }

    fn preamble(&self, package: &str) -> Option<String> {
        let words = &self.source.words;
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
        let ty = self.ty(&f.ty)?;
        let initializer = if let Some(value) = self.class.field_initializer(f) {
            let tokens = &words[words.partition_point(|w| w.0 <= pos)..];
            let expr = self.initializer(value, &f.ty, tokens)?;
            format!(" = {expr}")
        } else {
            String::new()
        };
        Some(format!(
            "{blank}    {doc}{mods}{ty} {}{initializer};\n",
            f.name
        ))
    }

    fn method(&mut self, simple: &str, method: &Method) -> Option<String> {
        let ctor = method.name == "<init>";
        let mods = if let Some(span) = method.source_span.as_deref() {
            self.modifiers(span.start, span.name)
        } else if ctor {
            if self.class.flags & super::PUBLIC != 0 {
                "public ".into()
            } else if self.class.flags & super::PRIVATE != 0 {
                "private ".into()
            } else if self.class.flags & super::PROTECTED != 0 {
                "protected ".into()
            } else {
                String::new()
            }
        } else {
            return None;
        };
        let doc = method
            .source_span
            .as_deref()
            .map_or_else(String::new, |span| self.doc(span.start, "    "));
        self.spelling = method
            .source_span
            .as_deref()
            .map_or(0..0, |span| span.start..span.name);
        if method.generic() && !ctor {
            let words = &self.source.words;
            let before_name = words.partition_point(|w| w.0 < self.spelling.end);
            let header = &words[words.partition_point(|w| w.0 < self.spelling.start)..before_name];
            let open = header.iter().position(|w| w.1 == "<")?;
            let mut depth = 1usize;
            for (i, &(_, word)) in header[open + 1..].iter().enumerate() {
                match word {
                    "<" => depth += 1,
                    ">" | ">>" | ">>>" => depth = depth.checked_sub(word.len())?,
                    _ => continue,
                }
                if depth == 0 {
                    self.spelling.start = header.get(open + i + 2)?.0;
                    break;
                }
            }
        }
        let mut out = format!("    \n    {doc}{mods}");
        if ctor {
            out.push_str(simple);
        } else {
            write!(out, "{} {}", self.ty(&method.ret)?, method.name).unwrap();
        }
        out.push('(');
        let mut header = &self.source.words[0..0];
        if let Some(span) = method.source_span.as_deref() {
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
                out.push_str(&self.ty(&Type::Object(name.clone().into()))?);
            }
        }
        if method.flags & (super::ABSTRACT | super::NATIVE) != 0 {
            out.push_str(";\n");
            return Some(out);
        }
        out.push_str(" {\n");
        if ctor
            && !method
                .body
                .first()
                .is_some_and(|s| matches!(s.kind, Stmt::This(_) | Stmt::Super(..)))
        {
            out.push_str("        super();\n");
        }
        let body = self.statements(&method.body, Some(method))?;
        out.push_str(&indent(&indent(&body)));
        out.push_str("    }\n");
        Some(out)
    }

    fn object_name(&mut self, name: &str) -> Option<String> {
        let full = self.classes.display_name(name, true);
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
            if let Ok(Some(import)) = self
                .class
                .imports
                .file
                .resolve_single(first, super::ImportPhase::Attr)
                && self
                    .classes
                    .resolve_type(&self.class.imports, own, first)
                    .ok()
                    .as_deref()
                    == Some(import.as_str())
            {
                self.imports.push(self.classes.display_name(&import, true));
            }
            return Some(candidate);
        }
        None
    }

    fn generated_type(&mut self, ty: &Type) -> Option<String> {
        match ty {
            Type::Array(element, _) => Some(format!("{}[]", self.generated_type(element)?)),
            Type::Object(name) => {
                let full = self.classes.display_name(name, true);
                let leaf = full.rsplit('.').next()?;
                let file = super::Imports {
                    file: self.class.imports.file.clone(),
                    ..Default::default()
                };
                let package = self.class.name.rsplit_once('/').map_or("", |p| p.0);
                if self
                    .classes
                    .resolve_type(&file, package, leaf)
                    .ok()
                    .as_deref()
                    == Some(name)
                {
                    if file
                        .file
                        .resolve_single(leaf, super::ImportPhase::Attr)
                        .ok()
                        .flatten()
                        .as_deref()
                        == Some(name)
                    {
                        self.imports.push(full.clone());
                    }
                    return Some(leaf.to_owned());
                }
                if let Some(owner) = self.classes.find(name).ok()??.enclosing.as_ref() {
                    return Some(format!(
                        "{}.{leaf}",
                        self.generated_type(&Type::Object(owner.clone().into()))?
                    ));
                }
                Some(full)
            }
            _ => self.ty(ty),
        }
    }

    fn ty(&mut self, ty: &Type) -> Option<String> {
        match ty {
            Type::Variable(..) => return self.generated_type(&ty.erased()),
            Type::Array(element, _) => return Some(format!("{}[]", self.ty(element)?)),
            _ => (),
        }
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
            Type::Object(name) => self.object_name(&name)?,
            _ => return None,
        })
    }
}

fn indent(s: &str) -> String {
    let mut out = String::new();
    for line in s.lines() {
        writeln!(out, "    {line}").unwrap();
    }
    out
}
