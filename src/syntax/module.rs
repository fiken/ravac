//! Parser for module declarations (`module-info.java`, JLS 7.7).

use super::{Source, identifier};

/// A name with the position javac reports for it: the last dot of a qualified
/// name, or the start of a simple one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Named {
    pub offset: usize,
    pub name: String,
    positions: Vec<usize>,
}

impl Named {
    pub fn package_position(&self, package: &str) -> usize {
        if self
            .name
            .starts_with(&format!("{}.", package.replace('/', ".")))
        {
            self.positions[package.split('/').count() - 1]
        } else {
            self.offset
        }
    }
}

pub struct Requires {
    pub module: Named,
    pub transitive: bool,
    pub static_phase: bool,
}

/// An `exports` or `opens` directive.
pub struct PackageDirective {
    /// The start of the directive.
    pub offset: usize,
    pub package: Named,
    pub targets: Vec<Named>,
}

pub struct Provides {
    /// The start of the directive.
    pub offset: usize,
    pub service: Named,
    pub implementations: Vec<Named>,
}

#[derive(Default)]
pub struct ModuleDeclaration {
    pub name: String,
    pub open: bool,
    /// Single-type imports as dotted names, and the packages imported on demand.
    pub imports: Vec<String>,
    pub imported_packages: Vec<String>,
    pub requires: Vec<Requires>,
    pub exports: Vec<PackageDirective>,
    pub opens: Vec<PackageDirective>,
    /// Each with the start of its directive.
    pub uses: Vec<(usize, Named)>,
    pub provides: Vec<Provides>,
}

pub enum ModuleSyntaxError {
    Expected(&'static str),
    ExpectedIdentifier,
    EndOfInput,
    Annotation,
    Import,
    RepeatedModifier,
    InvalidDirective,
    PrematureEnd,
    PackageDeclaration,
    BaseModifier(bool),
    TransitiveBaseFeature(u8),
}

impl ModuleSyntaxError {
    pub fn message(&self, raw: bool) -> String {
        match (self, raw) {
            (Self::Expected(token), true) => format!("compiler.err.expected: {token}"),
            (Self::Expected(token), false) => format!("{token} expected"),
            (Self::ExpectedIdentifier, true) => "compiler.err.expected: token.identifier".into(),
            (Self::ExpectedIdentifier, false) => "<identifier> expected".into(),
            (Self::EndOfInput, true) => "compiler.err.expected: token.end-of-input".into(),
            (Self::EndOfInput, false) => "reached end of file while parsing".into(),
            (Self::PrematureEnd, true) => "compiler.err.premature.eof".into(),
            (Self::PrematureEnd, false) => "reached end of file while parsing".into(),
            (Self::PackageDeclaration, true) => "compiler.err.no.pkg.in.module-info.java".into(),
            (Self::PackageDeclaration, false) => {
                "package declarations not allowed in file module-info.java".into()
            }
            (Self::TransitiveBaseFeature(release), true) => format!(
                "compiler.err.feature.not.supported.in.source.plural: (compiler.misc.feature.java.base.transitive), {release}, 25"
            ),
            (Self::TransitiveBaseFeature(release), false) => {
                format!("transitive requires for java.base is not supported in -source {release}")
            }
            (Self::BaseModifier(true), true) => {
                "compiler.err.modifier.not.allowed.here: transitive".into()
            }
            (Self::BaseModifier(false), true) => "compiler.err.mod.not.allowed.here: static".into(),
            (Self::BaseModifier(transitive), false) => format!(
                "modifier {} not allowed here",
                if *transitive { "transitive" } else { "static" }
            ),
            (Self::InvalidDirective, true) => "compiler.err.invalid.module.directive".into(),
            (Self::InvalidDirective, false) => "module directive keyword or '}' expected".into(),
            (Self::RepeatedModifier, true) => "compiler.err.repeated.modifier".into(),
            (Self::RepeatedModifier, false) => "repeated modifier".into(),
            (Self::Annotation, _) => {
                "ravac: annotations on module declarations are not supported".into()
            }
            (Self::Import, _) => {
                "ravac: only type imports are supported in module declarations".into()
            }
        }
    }
}

type Parsed<T> = Result<T, (usize, ModuleSyntaxError)>;

struct Cursor<'s, 'a> {
    words: &'s [(usize, &'a str)],
    pos: usize,
    end: usize,
}

impl Cursor<'_, '_> {
    fn word(&self) -> &str {
        self.words.get(self.pos).map_or("", |w| w.1)
    }

    fn offset(&self) -> usize {
        self.words.get(self.pos).map_or(self.end, |w| w.0)
    }

    /// The end of the previous token, where javac reports a missing token.
    fn previous_end(&self) -> usize {
        self.pos
            .checked_sub(1)
            .and_then(|i| self.words.get(i))
            .map_or(0, |w| w.0 + w.1.len())
    }

    fn accept(&mut self, word: &str) -> bool {
        let found = self.word() == word;
        self.pos += usize::from(found);
        found
    }

    fn expect(&mut self, word: &'static str, quoted: &'static str) -> Parsed<()> {
        if self.accept(word) {
            Ok(())
        } else if self.word().is_empty() {
            Err((self.previous_end(), ModuleSyntaxError::PrematureEnd))
        } else {
            Err((self.previous_end(), ModuleSyntaxError::Expected(quoted)))
        }
    }

    fn identifier(&mut self) -> Parsed<(usize, String)> {
        if self.word().is_empty() {
            return Err((self.previous_end(), ModuleSyntaxError::PrematureEnd));
        }
        if !identifier(self.word()) {
            return Err((self.previous_end(), ModuleSyntaxError::ExpectedIdentifier));
        }
        let found = (self.offset(), self.word().to_owned());
        self.pos += 1;
        Ok(found)
    }

    fn name(&mut self) -> Parsed<Named> {
        let (mut offset, mut name) = self.identifier()?;
        let mut positions = vec![offset];
        while self.word() == "." {
            offset = self.offset();
            positions.push(offset);
            self.pos += 1;
            name.push('.');
            name.push_str(&self.identifier()?.1);
        }
        Ok(Named {
            offset,
            name,
            positions,
        })
    }

    fn names(&mut self) -> Parsed<Vec<Named>> {
        let mut names = vec![self.name()?];
        while self.accept(",") {
            names.push(self.name()?);
        }
        Ok(names)
    }

    fn package_directive(&mut self) -> Parsed<PackageDirective> {
        let offset = self.words[self.pos - 1].0;
        let package = self.name()?;
        let targets = if self.accept("to") {
            self.names()?
        } else {
            vec![]
        };
        Ok(PackageDirective {
            offset,
            package,
            targets,
        })
    }

    fn requires(&mut self) -> Parsed<Requires> {
        let (mut transitive, mut static_phase) = (false, false);
        loop {
            // `requires transitive;` names a module called `transitive`.
            let modifier = matches!(self.word(), "transitive" | "static")
                && !matches!(self.words.get(self.pos + 1).map(|w| w.1), Some(";" | "."));
            if !modifier {
                break;
            }
            let flag = if self.word() == "static" {
                &mut static_phase
            } else {
                &mut transitive
            };
            if std::mem::replace(flag, true) {
                return Err((self.offset(), ModuleSyntaxError::RepeatedModifier));
            }
            self.pos += 1;
        }
        Ok(Requires {
            module: self.name()?,
            transitive,
            static_phase,
        })
    }
}

impl Source<'_> {
    pub fn ordinary_module_source(&self) -> bool {
        let mut words = self.words.iter().map(|word| word.1).peekable();
        while matches!(words.peek(), Some(&"package" | &"import")) {
            for word in words.by_ref() {
                if word == ";" {
                    break;
                }
            }
        }
        matches!(
            words.peek(),
            None | Some(
                &"class"
                    | &"interface"
                    | &"enum"
                    | &"record"
                    | &"public"
                    | &"abstract"
                    | &"final"
                    | &"sealed"
                    | &";"
            )
        )
    }
    /// The offset of the first token.
    pub fn start(&self) -> usize {
        self.words.first().map_or(0, |w| w.0)
    }

    pub fn module_declaration(&self, latest: u8) -> Parsed<ModuleDeclaration> {
        let mut cursor = Cursor {
            words: &self.words,
            pos: 0,
            end: self.text.len(),
        };
        let mut module = ModuleDeclaration::default();
        if cursor.word() == "package" {
            return Err((cursor.offset(), ModuleSyntaxError::PackageDeclaration));
        }
        while cursor.accept("import") {
            if matches!(cursor.word(), "static" | "module") {
                return Err((cursor.offset(), ModuleSyntaxError::Import));
            }
            let (_, mut name) = cursor.identifier()?;
            if cursor.word() != "." {
                return Err((cursor.previous_end(), ModuleSyntaxError::Expected("'.'")));
            }
            let mut on_demand = false;
            while cursor.accept(".") {
                if cursor.accept("*") {
                    on_demand = true;
                    break;
                }
                name.push('.');
                name.push_str(&cursor.identifier()?.1);
            }
            cursor.expect(";", "';'")?;
            if on_demand {
                module.imported_packages.push(name);
            } else {
                module.imports.push(name);
            }
        }
        if cursor.word() == "@" {
            return Err((cursor.offset(), ModuleSyntaxError::Annotation));
        }
        module.open = cursor.word() == "open"
            && cursor
                .words
                .get(cursor.pos + 1)
                .is_some_and(|w| w.1 == "module");
        cursor.pos += usize::from(module.open);
        cursor.expect("module", "module")?;
        module.name = cursor.name()?.name;
        cursor.expect("{", "'{'")?;
        while !cursor.accept("}") {
            let offset = cursor.offset();
            match cursor.word() {
                "requires" => {
                    cursor.pos += 1;
                    let required = cursor.requires()?;
                    if self.release > 9 && required.module.name == "java.base" {
                        if required.transitive && self.release < 25 {
                            let issue = if latest >= 25 {
                                ModuleSyntaxError::TransitiveBaseFeature(self.release)
                            } else {
                                ModuleSyntaxError::BaseModifier(true)
                            };
                            return Err((offset, issue));
                        }
                        if required.static_phase {
                            return Err((offset, ModuleSyntaxError::BaseModifier(false)));
                        }
                    }
                    module.requires.push(required);
                }
                "exports" => {
                    cursor.pos += 1;
                    module.exports.push(cursor.package_directive()?);
                }
                "opens" => {
                    cursor.pos += 1;
                    module.opens.push(cursor.package_directive()?);
                }
                "uses" => {
                    cursor.pos += 1;
                    module.uses.push((offset, cursor.name()?));
                }
                "provides" => {
                    cursor.pos += 1;
                    let service = cursor.name()?;
                    cursor.expect("with", "with")?;
                    module.provides.push(Provides {
                        offset,
                        service,
                        implementations: cursor.names()?,
                    });
                }
                "" => return Err((cursor.previous_end(), ModuleSyntaxError::PrematureEnd)),
                word if identifier(word) => {
                    return Err((offset, ModuleSyntaxError::InvalidDirective));
                }
                _ => return Err((cursor.previous_end(), ModuleSyntaxError::Expected("'}'"))),
            }
            cursor.expect(";", "';'")?;
        }
        if !cursor.word().is_empty() {
            return Err((cursor.previous_end(), ModuleSyntaxError::EndOfInput));
        }
        Ok(module)
    }
}
