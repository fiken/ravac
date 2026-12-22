//! A source file: parse entry points, header scans and the checks they collect.

use super::*;

pub struct Declaration {
    pub name: String,
    pub flags: u16,
    pub(super) pos: usize,
    pub owner: Option<String>,
    pub generic: bool,
}

pub enum InvalidTypeBound {
    Type {
        ty: Type,
        annotations: Vec<Annotation>,
        scope: Option<String>,
    },
    Declaration(DeclarationError),
}

pub struct HeaderType {
    pub ty: Type,
    pub offset: usize,
    /// javac validates class type parameters and supertypes when it starts attributing their
    /// class.
    pub anchor: usize,
    pub applications: Vec<TypeApplication>,
}

#[derive(Default)]
pub struct HeaderReads {
    pub imports: Vec<String>,
    pub permits: HashMap<String, Vec<String>>,
    pub types: std::collections::BTreeMap<usize, Vec<String>>,
    pub bases: HashMap<String, Vec<(u16, Range<usize>)>>,
    pub members: HashMap<String, Vec<Range<usize>>>,
    pub components: HashMap<String, Vec<Range<usize>>>,
}

impl HeaderReads {
    pub fn record(&mut self, pos: usize, name: &str) {
        self.types.entry(pos).or_default().push(name.to_string());
    }
}

#[derive(Default)]
pub struct SourceChecks {
    /// Member types replaced by javac's error type.
    pub erroneous_declarations: bool,
    /// Whether a class in a body declares two member types with the same name.
    pub duplicate_members: bool,
    /// Classes in entering order with the start of their body.
    pub class_bodies: Vec<(usize, String, usize)>,
    /// Enclosing declaration for each nested class, by entering index.
    pub(crate) enclosing_classes: Vec<(usize, usize)>,
    /// Types named outside bodies, by entering index of the class, offset and binary name.
    pub signature_refs: Vec<(usize, usize, String)>,
    /// Indices of signature references completed after the direct bases.
    pub(crate) delayed_refs: Vec<(usize, missing::HeaderStage)>,
    /// The Annotate queue slot of a member signature's type reference, by its offset. See
    /// `queue_method_annotations`.
    pub ref_slots: HashMap<usize, (usize, u8)>,
    pub header_reads: Option<HeaderReads>,
    pub scoped_bounds: std::collections::BTreeMap<usize, Vec<ScopedTypeBound>>,
    pub erroneous_formals: std::collections::BTreeMap<usize, Vec<usize>>,
    pub coverage_sites: Option<Box<unicode::CoverageSites>>,
    pub header_types: Vec<HeaderType>,
    pub invalid_bounds: Vec<(usize, InvalidTypeBound)>,
    pub type_applications: TypeApplications,
    pub unnamed_variables: Vec<usize>,
    pub string_templates: Vec<usize>,
    pub imports: Vec<(usize, imports::Check)>,
    pub inner_statics: Vec<InnerStaticSite>,
    pub member_type_errors: Vec<(usize, DeclarationError, Option<String>)>,
    pub enter_issues: Vec<missing::EnterIssue>,
    /// Imports of classes that cannot be loaded, by position.
    pub bad_imports: Vec<(usize, String)>,
    /// Imported classes of hidden packages, which javac makes erroneous types.
    pub hidden_imports: Vec<String>,
    /// Hidden packages that an import on demand names.
    pub hidden_packages: Vec<String>,
    pub parse_warnings: Vec<(usize, crate::lint::ParseWarning)>,
    pub name_parens: std::collections::BTreeMap<usize, unicode::NameParens>,
    /// javac's position for each method call argument, keyed by the opening `(` position.
    pub call_arguments: crate::hash::HashMap<usize, std::rc::Rc<[usize]>>,
    pub grouped_arguments: std::collections::BTreeMap<usize, usize>,
    /// Parentheses around calls and field accesses on a later line, by the latter's position,
    /// and the outer of two parentheses.
    pub grouped_reads: std::collections::BTreeMap<usize, usize>,
    pub intersections: Vec<(std::ops::Range<usize>, Vec<Type>, String)>,
    /// The classes bounding type parameters, with the position of the parameter.
    pub type_bounds: Vec<(usize, String)>,
    pub annotations: Vec<crate::annotation::UseSite>,
    pub repeated_groups: Vec<crate::annotation::RepeatedGroup>,
    pub scoping_annotations: Vec<crate::annotation::ScopingAnnotations>,
    pub annotation_defaults: Vec<crate::annotation::DefaultSite>,
    pub variables: Vec<AnnotatedVariable>,
    /// Method bodies skipped by the parser (`Source::defer_bodies`).
    pub deferred_bodies: Vec<DeferredBody>,
}

/// Parser state at a skipped method body, used to parse it later.
pub struct DeferredBody {
    pub(super) scope: Rc<BodyScope>,
    /// Position of the word before `{`.
    pub(super) before: usize,
    /// Position of `{`, as in `MethodSpan::body`.
    pub offset: usize,
    /// Position after `}`.
    pub(super) end: usize,
    pub(super) tokens: usize,
    pub(super) type_variables: HashMap<String, TypeVariable>,
    pub(super) static_boundary: usize,
    pub(super) strict_context: bool,
    pub(super) parameterized_context: bool,
    pub(super) classes_entered: usize,
}

/// State shared by methods of a class.
pub(super) struct BodyScope {
    pub(super) package: String,
    pub(super) imports: Imports,
    pub(super) generic_owners: Vec<Type>,
    pub(super) inner_depths: Vec<usize>,
    pub(super) class_order: Vec<usize>,
}

impl SourceChecks {
    /// Whether parsing deferred bodies produced only call and type argument positions. Anything
    /// else should have been available before body compilation.
    pub fn only_body_sites(&self) -> bool {
        self.header_reads.is_none()
            && self.coverage_sites.is_none()
            && self.deferred_bodies.is_empty()
            && [
                self.scoped_bounds.len(),
                self.erroneous_formals.len(),
                self.header_types.len(),
                self.invalid_bounds.len(),
                self.unnamed_variables.len(),
                self.string_templates.len(),
                self.imports.len(),
                self.inner_statics.len(),
                self.member_type_errors.len(),
                self.enter_issues.len(),
                self.parse_warnings.len(),
                self.name_parens.len(),
                self.intersections.len(),
                self.type_bounds.len(),
                self.annotations.len(),
                self.repeated_groups.len(),
                self.scoping_annotations.len(),
                self.annotation_defaults.len(),
                self.variables.len(),
            ]
            .iter()
            .all(|&len| len == 0)
    }
}

pub type InnerStaticSite = (String, usize, InnerStatic);

pub enum InnerStatic {
    Enum,
    ExplicitType,
    Annotation { explicit_static: bool },
    Member,
    Field(usize),
}

pub struct AnnotatedVariable {
    pub name_offset: usize,
    pub offset: usize,
    pub name: String,
    pub kind: &'static str,
    pub typed: bool,
}

pub struct Source<'a> {
    pub base_imports: Option<std::sync::Arc<[String]>>,
    /// What each `import module` declaration names, filled in by `module_import_names`' caller.
    pub module_imports: HashMap<String, crate::classpath::ModuleImport>,
    pub implicit_str: bool,
    pub compiler_release: u8,
    pub preview: bool,
    /// Skip method bodies without classes or annotations and fill them in by reparsing.
    pub defer_bodies: bool,
    /// Parse constructors with the declarations also when deferring other bodies.
    pub eager_constructors: bool,
    pub(super) doc_comments: Vec<doc_comments::Comment>,
    pub(super) deprecated_docs: Vec<usize>,
    pub lexical_errors: Vec<(usize, usize, LexicalError)>,
    pub(super) token_ends: std::collections::BTreeMap<usize, usize>,
    pub(super) surrogates: &'a std::collections::BTreeMap<usize, u16>,
    pub(super) release: u8,
    pub(super) text: &'a str,
    pub unnamed_sites: Vec<usize>,
    pub invalid_unnamed_items: Vec<usize>,
    pub(super) words: words::Words<'a>,
}

impl<'a> Source<'a> {
    pub fn new(
        translated: &'a unicode::Translated,
        release: u8,
        names: &'a elsa::sync::FrozenVec<Box<str>>,
    ) -> Result<Self> {
        Self::with_doc_comments(translated, release, release, names, None)
    }

    /// Only source-path restarts revisit the same input often enough to
    /// justify keeping token spans. They reuse the same source and compiler
    /// levels. Never cache tokens backed by rewritten identifiers or errors.
    pub fn for_round(
        translated: &'a unicode::Translated,
        release: u8,
        compiler_release: u8,
        names: &'a elsa::sync::FrozenVec<Box<str>>,
        doc_comments: Option<bool>,
        cache_tokens: bool,
    ) -> Result<Self> {
        if !cache_tokens || doc_comments.is_some() || translated.text.len() > u16::MAX as usize {
            return Self::with_doc_comments(translated, release, compiler_release, names, doc_comments);
        }
        if let Some(spans) = translated.token_spans.get() {
            let mut source = Self::untokenized(translated, release, compiler_release);
            source.words.list().extend(spans.iter().map(|&(lo, hi)| {
                (lo as usize, &translated.text[lo as usize..hi as usize])
            }));
            return Ok(source);
        }
        let source = Self::with_doc_comments(translated, release, compiler_release, names, None)?;
        if source.token_ends.is_empty()
            && source.lexical_errors.is_empty()
            && source.deprecated_docs.is_empty()
            && source.words.iter().all(|&(at, word)| source.text.get(at..at + word.len()) == Some(word))
        {
            let spans = source.words.iter()
                .map(|&(at, word)| (at as u16, (at + word.len()) as u16))
                .collect();
            let _ = translated.token_spans.set(spans);
        }
        Ok(source)
    }

    pub fn with_doc_comments(
        translated: &'a unicode::Translated,
        release: u8,
        compiler_release: u8,
        names: &'a elsa::sync::FrozenVec<Box<str>>,
        doc_comments: Option<bool>,
    ) -> Result<Self> {
        let mut source = Self::untokenized(translated, release, compiler_release);
        source.tokenize(names, doc_comments)?;
        if !translated.broken_escapes.is_empty() {
            source.lexical_errors.extend(
                translated
                    .broken_escapes
                    .iter()
                    .map(|&at| (at, at, LexicalError::IllegalUnicodeEscape)),
            );
            source.lexical_errors.sort_by_key(|e| e.0);
        }
        Ok(source)
    }

    /// Whether the emulated javac is 21.0.3 or later.
    pub(super) fn javac_21_0_3(&self) -> bool {
        self.compiler_release >= 22 || crate::versions::jdk21_update(self.compiler_release, 3)
    }

    /// Called when the token list becomes immutable.
    pub fn seal(&mut self) {
        self.words.seal();
        if self.defer_bodies && self.words.index_blocks() {
            self.defer_bodies = false;
        }
    }

    fn untokenized(translated: &'a unicode::Translated, release: u8, compiler_release: u8) -> Self {
        Self {
            release,
            base_imports: None,
            module_imports: HashMap::default(),
            implicit_str: false,
            compiler_release,
            preview: false,
            defer_bodies: false,
            eager_constructors: false,
            text: &translated.text,
            unnamed_sites: Vec::new(),
            invalid_unnamed_items: Vec::new(),
            doc_comments: Vec::new(),
            deprecated_docs: Vec::new(),
            words: words::Words::new(),
            lexical_errors: Vec::new(),
            token_ends: Default::default(),
            surrogates: &translated.surrogates,
        }
    }

    /// Only the words in deferred bodies plus the word before each, for `parse_bodies`.
    pub fn for_bodies(
        translated: &'a unicode::Translated,
        release: u8,
        compiler_release: u8,
        names: &'a elsa::sync::FrozenVec<Box<str>>,
        bodies: &[DeferredBody],
    ) -> Result<Self> {
        let mut source = Self::untokenized(translated, release, compiler_release);
        for body in bodies {
            let end = source.tokenize_range(names, None, body.before..body.end)?;
            if end != body.end {
                return Err("deferred body ends inside a token".into());
            }
        }
        source.words.push((source.text.len(), ""));
        Ok(source)
    }

    /// javac 21 before 21.0.2 leaves modifiers and error tokens at the end of the file alone.
    pub(super) fn eof_ends_modifiers(&self) -> bool {
        self.compiler_release == 21 && !crate::versions::jdk21_update(self.compiler_release, 2)
    }

    fn lexical_error_before(&self, lookahead: usize) -> Option<&(usize, usize, LexicalError)> {
        let end = self
            .lexical_errors
            .partition_point(|(token, _, _)| *token <= lookahead);
        self.lexical_errors[..end].last()
    }

    /// javac's lexer moves `errPos` to each lexical error it scans.
    pub(super) fn lexer_suppresses(&self, offset: usize, lookahead: usize) -> bool {
        let end = self
            .lexical_errors
            .partition_point(|(token, _, _)| *token <= lookahead);
        self.lexical_errors[..end].iter().any(|(_, pos, error)| {
            !matches!(
                error,
                LexicalError::NonasciiDigit | LexicalError::IllegalUnicodeEscape
            ) && offset <= *pos
        })
    }

    fn diagnostic_anchor(&self, offset: usize, issue: &DeclarationError) -> usize {
        // javac's lexer has reported every lexical error by the time the parser sees EOF.
        if let DeclarationError::PrematureEof = issue
            && let Some((anchor, _, _)) = self.lexical_errors.last()
        {
            return offset.max(*anchor);
        }
        if let DeclarationError::NotStatement(lookahead) = issue
            && let Some((anchor, _, _)) = self.lexical_error_before(*lookahead)
        {
            return offset.max(*anchor);
        }
        if let DeclarationError::Number(error) = issue
            && !matches!(error, crate::diagnostics::NumberError::Underscore)
        {
            // javac diagnoses the whole literal after scanning its digits and separators.
            let end = self.words.partition_point(|w| w.0 <= offset);
            if let Some(&(start, token)) = self.words[..end].last() {
                return start + token.len().saturating_sub(1);
            }
        }
        offset
    }

    /// Follow simple member types only when imports, inheritance, type parameters
    /// and nested types cannot shadow a class in this package.
    pub fn direct_member_types(&self, declarations: &[Declaration], out: &mut Vec<String>) {
        let [class] = declarations else { return };
        let words = self.words.as_slice();
        if !self.lexical_errors.is_empty()
            || words[..class.pos].iter().any(|w| w.1 == "import")
            || !matches!(words[class.pos].1, "class" | "interface")
            || words.get(class.pos + 2).is_none_or(|w| w.1 != "{")
        {
            return;
        }
        let prefix = class.name.rsplit_once('/').map(|(p, _)| p);
        let mut depth = 1usize;
        let mut start = true;
        for (i, &(_, word)) in words.iter().enumerate().skip(class.pos + 3) {
            match word {
                "{" => depth += 1,
                "}" => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                    start = depth == 1;
                }
                _ if depth != 1 => {}
                ";" => start = true,
                "public" | "private" | "protected" | "static" | "final" | "volatile"
                | "abstract" | "synchronized" | "transient" | "native" if start => {}
                _ if start => {
                    start = false;
                    if type_identifier(word, self.release)
                        && words.get(i + 1).is_some_and(|w| identifier(w.1))
                    {
                        out.push(match prefix {
                            Some(p) => format!("{p}/{word}"),
                            None => word.to_owned(),
                        });
                    }
                }
                _ => {}
            }
        }
    }

    /// Names in import declarations and of qualified annotations before the first type, without
    /// `*` and with `/` separators.
    pub fn import_names(&self, names: &mut Vec<String>) {
        let mut i = 0;
        while let Some(&(_, word)) = self.words.get(i) {
            i += 1;
            match word {
                "import" => {
                    let mut name = String::new();
                    while let Some(&(_, word)) = self.words.get(i) {
                        match word {
                            ";" | "*" | "" => break,
                            "static" => {}
                            "." => name.push('/'),
                            _ => name.push_str(word),
                        }
                        i += 1;
                    }
                    name.truncate(name.trim_end_matches('/').len());
                    names.push(name);
                }
                // An annotation of a type with a qualified name.
                "@" if self.words.get(i + 1).is_some_and(|&(_, word)| word == ".") => {
                    let mut name = self.words[i].1.to_owned();
                    while self.words.get(i + 1).is_some_and(|&(_, word)| word == ".")
                        && let Some(&(_, word)) = self.words.get(i + 2)
                    {
                        name.push('/');
                        name.push_str(word);
                        i += 2;
                    }
                    names.push(name);
                }
                "class" | "interface" | "enum" | "record" | "{" => break,
                _ => {}
            }
        }
    }

    pub fn omit_types(&mut self, spans: &[&std::ops::RangeInclusive<usize>]) {
        self.words
            .list()
            .retain(|(offset, _)| !spans.iter().any(|r| r.contains(offset)));
    }

    pub(super) fn scan_declarations(&self, start_item: impl FnMut(usize)) -> Vec<Declaration> {
        Self::scan_types(&self.words, self.release, None, start_item)
    }

    pub(super) fn scan_types(
        words: &[(usize, &str)],
        release: u8,
        owner: Option<(String, bool)>,
        mut start_item: impl FnMut(usize),
    ) -> Vec<Declaration> {
        let mut declarations = Vec::new();
        let owner_body = owner.is_some();
        let mut scopes: Vec<Option<(String, bool)>> = owner.map(Some).into_iter().collect();
        let mut pending = None;
        let mut parens = 0usize;
        let mut flags = 0;
        let mut package = String::new();
        let mut start = true;
        for (i, &(_, word)) in words.iter().enumerate() {
            if start && !word.is_empty() && word != ";" {
                start_item(i);
                start = false;
            }
            match word {
                "(" => parens += 1,
                ")" => parens = parens.saturating_sub(1),
                _ if parens != 0 => continue,
                "package" if scopes.is_empty() => {
                    for &(_, part) in words[i + 1..].iter().take_while(|t| t.1 != ";") {
                        package.push_str(if part == "." { "/" } else { part });
                    }
                    package.push('/');
                }
                "public" => flags |= PUBLIC,
                "static" => flags |= STATIC,
                "private" => flags |= PRIVATE,
                "protected" => flags |= PROTECTED,
                "{" => {
                    scopes.push(pending.take());
                    flags = 0;
                }
                "}" => {
                    scopes.pop();
                    if owner_body && scopes.is_empty() {
                        break;
                    }
                    start = scopes.is_empty();
                    flags = 0;
                }
                ";" => {
                    flags = 0;
                    start = scopes.is_empty();
                }
                "class" | "record" | "enum" | "interface"
                    if scopes.last().is_none_or(Option::is_some) =>
                {
                    if let Some(&(pos, simple)) = words.get(i + 1)
                        && (type_identifier(simple, release)
                            || simple == "yield"
                            || word == "class" && pos == words[i].0)
                    {
                        let binary = match scopes.last() {
                            Some(Some((owner, interface))) => {
                                if word != "class" || *interface {
                                    flags |= STATIC;
                                }
                                if *interface {
                                    flags |= PUBLIC;
                                }
                                format!("{owner}${simple}")
                            }
                            _ => format!("{package}{simple}"),
                        };
                        declarations.push(Declaration {
                            name: binary.clone(),
                            flags: flags
                                | match word {
                                    "interface" if i > 0 && words[i - 1].1 == "@" => {
                                        INTERFACE | ANNOTATION
                                    }
                                    "interface" => INTERFACE,
                                    "enum" => ENUM,
                                    _ => 0,
                                },
                            pos: if i > 0 && words[i - 1].1 == "@" {
                                i - 1
                            } else {
                                i
                            },
                            owner: scopes
                                .last()
                                .and_then(|s| s.as_ref())
                                .map(|(n, _)| n.clone()),
                            generic: words.get(i + 2).is_some_and(|w| w.1 == "<"),
                        });
                        pending = Some((binary, word == "interface"));
                    }
                }
                _ => {}
            }
        }
        declarations
    }

    pub(super) fn parser<'b>(
        &'b self,
        lookup: &'b Lookup<'b>,
        index_local: &'b IndexLocal<'_>,
    ) -> Parser<'b> {
        Parser {
            source: self,
            pending_docs: &[],
            unattached_docs: &[],
            switch_expressions: 0,
            last_group: None,
            statement_start: None,
            warnings: Default::default(),
            raw_argument_depth: 0,
            leading_issues: None,
            prefix_end: None,
            local_issues: None,
            annotation_anchor: None,
            raw_validations: Vec::new(),
            locate_bounds: false,
            header_context: None,
            wildcard_supertype: None,
            supertype_anchor: 0,
            validator_anchors: HashMap::default(),
            allow_restricted_type: false,
            restricted_names: RestrictedNames::Tree,
            allow_yield_statement: self.release >= 14,
            type_applications: None,
            release: self.release,
            strict_context: false,
            parameterized_context: false,
            checks: SourceChecks::default(),
            header_errors: vec![],
            declaration_errors: vec![],
            syntax_error: None,
            syntax_error_end: None,
            error_end: None,
            resume_expression: None,
            expression_mode: false,
            single_member: false,
            unnamed_member: false,
            generic_owners: vec![],
            static_boundary: 0,
            header_boundary: None,
            static_type_variables: vec![],
            inner_depths: vec![],
            class_order: vec![],
            classes_entered: 0,
            has_assertion: false,
            type_memo: None,
            generated: vec![],
            anonymous_order: AnonymousOrder::Inactive,
            enclosing_method: None,
            scope_name: None,
            initializer_lambda: None,
            record_constructor: None,
            sealing_conflict: false,
            class_lambdas: 0,
            in_local_class: false,
            body_names: vec![],
            local_signatures: None,
            local_owner: 0,
            record_duplicates: HashMap::default(),
            block_depth: 0,
            statement_pool: vec![],
            argument_pool: vec![],
            no_sites: std::rc::Rc::new([]),
            annotation_scan: None,
            initializer_depth: 0,
            annotation_literal_errors: None,
            type_variables: HashMap::default(),
            lambda_names: vec![],
            local_initializers: vec![],
            catch_writes: vec![],
            qualified_parents: None,
            index_local,
            words: words::Tokens(&self.words),
            lookup,
            pos: 0,
            package: String::new(),
            imports: Imports::default(),
        }
    }

    pub fn hierarchy(
        &self,
        decls: &[Declaration],
        lookup: &Lookup<'_>,
        headers: &mut HashMap<String, Box<Class>>,
        prelude: &mut Option<ImportPrelude>,
    ) {
        let mut parser = self.parser(lookup, &|_, _, _| Ok(()));
        *prelude = None;
        match parser.import_declarations() {
            Ok(None) => *prelude = parser.take_import_prelude(),
            Ok(Some(_)) => {}
            Err(_) => return,
        }
        let mut scopes = Vec::new();
        let mut decls = decls.iter().peekable();
        while let Some(decl) = decls.next() {
            let owner = decl.owner.as_deref();
            while parser.imports.lexical_owners.last().map(String::as_str) != owner {
                if scopes.pop().is_none() {
                    break;
                }
                parser.imports.lexical_owners.pop();
                parser.generic_owners.pop();
            }
            parser.pos = decl.pos;
            parser.type_variables.clear();
            parser.static_boundary = 0;
            if decl.flags & STATIC != 0 {
                parser.static_boundary = scopes.len();
            } else if let Some((variables, boundary)) = scopes.last() {
                parser.type_variables.clone_from(variables);
                parser.static_boundary = *boundary;
            }
            let boundary = scopes.last().map_or(0, |(_, boundary)| *boundary);
            parser.header_boundary = Some(parser.member_header_boundary(boundary, decl.flags));
            parser.parameterized_context = decl.flags & STATIC == 0
                && parser
                    .generic_owners
                    .last()
                    .is_some_and(|t| !matches!(t, Type::Object(_)));
            let header = parser
                .type_header(owner, None, decl.flags & !ENUM, Default::default())
                .ok();
            parser.imports.lexical_owners.truncate(scopes.len());
            if decls
                .peek()
                .is_some_and(|d| d.owner.as_ref() == Some(&decl.name))
            {
                let ty = header.as_ref().map_or_else(
                    || Type::Object(decl.name.clone().into()),
                    |c| c.declaration_type_in(parser.generic_owners.last(), &parser.type_variables),
                );
                parser.generic_owners.push(ty);
                parser.imports.lexical_owners.push(decl.name.clone());
                scopes.push((
                    std::mem::take(&mut parser.type_variables),
                    parser.static_boundary,
                ));
            }
            if let Some(header) = header {
                headers.insert(decl.name.clone(), Box::new(header));
            }
        }
    }

    pub fn parse(
        &self,
        lookup: &Lookup<'_>,
        index_local: &IndexLocal<'_>,
        qualified_parents: &HashMap<String, Option<Type>>,
        checks: &mut SourceChecks,
        locate_bounds: bool,
        warnings: &mut crate::lint::SourceWarnings,
        prelude: Option<ImportPrelude>,
        mut report: impl FnMut(usize, usize, DeclarationError, bool),
    ) -> std::result::Result<Vec<Class>, ParseFailure> {
        let source = self.text;
        let mut parser = self.parser(lookup, index_local);
        parser.type_memo = Some(super::parser::TypeMemo::take());
        parser.qualified_parents = Some(qualified_parents);
        parser.anonymous_order = AnonymousOrder::Pending;
        parser.locate_bounds = locate_bounds;
        parser.checks.coverage_sites = checks.coverage_sites.take();
        parser.checks.header_reads = checks.header_reads.take();
        parser.pending_docs = &self.doc_comments;
        parser.warnings = std::mem::take(warnings);
        let mut result = parser.compilation_unit(prelude);
        if let Some(memo) = parser.type_memo.take() {
            memo.give_back();
        }
        for class in result.iter_mut().flatten() {
            if class.methods.capacity() > class.methods.len() {
                class.methods = exact(&mut class.methods);
            }
            if class.fields.capacity() > class.fields.len() {
                class.fields = exact(&mut class.fields);
            }
        }
        *checks = parser.checks;
        *warnings = parser.warnings;
        fit(&mut checks.annotations);
        fit(&mut checks.deferred_bodies);
        fit(&mut checks.variables);
        fit(&mut checks.header_types);
        fit(&mut checks.imports);
        fit(&mut checks.enter_issues);
        fit(&mut checks.scoping_annotations);
        fit(&mut checks.annotation_defaults);
        fit(&mut warnings.deferred_type_uses);
        fit(&mut warnings.events);
        fit(&mut warnings.identity_types);
        fit(&mut warnings.top_levels);
        let validator_anchors = std::mem::take(&mut parser.validator_anchors);
        for (offset, error) in parser
            .header_errors
            .into_iter()
            .chain(parser.declaration_errors)
        {
            let member_enter = matches!(
                error,
                DeclarationError::CyclicBound(_)
                    | DeclarationError::RepeatedInterface
                    | DeclarationError::ConflictingModifiers(..)
                    | DeclarationError::IllegalModifier(_)
                    | DeclarationError::StaticReceiver
            ) && result.as_ref().is_ok_and(|classes| {
                !classes.iter().any(|c| {
                    (c.local.is_some() || c.anonymous.is_some())
                        && c.hierarchy_sites
                            .as_ref()
                            .is_some_and(|s| (s.declaration..=s.end).contains(&offset))
                })
            });
            let anchor = match error {
                DeclarationError::RawEnclosingType
                | DeclarationError::MissingMemberArguments
                | DeclarationError::StaticMemberOfParameterizedType => {
                    // javac validates a class header before attributing its members.
                    let header = result.as_ref().ok().and_then(|classes| {
                        classes
                            .iter()
                            .filter_map(|c| c.hierarchy_sites.as_deref())
                            .filter(|s| {
                                s.declaration <= offset
                                    && source[s.declaration..]
                                        .find('{')
                                        .is_some_and(|open| offset < s.declaration + open)
                            })
                            .map(|s| s.start)
                            .max()
                    });
                    header.unwrap_or_else(|| {
                        // With raw type warnings, `raw_order` places both in the Validator's order.
                        validator_anchors
                            .get(&offset)
                            .filter(|_| !warnings.rawtypes)
                            .copied()
                            .unwrap_or_else(|| {
                                warnings.raw_order.get(&offset).copied().unwrap_or(offset)
                            })
                    })
                }
                _ => self.diagnostic_anchor(offset, &error),
            };
            report(offset, anchor, error, member_enter);
        }
        result.map_err(|msg| {
            if let Some((offset, lookahead, error)) = parser.syntax_error {
                if parser.syntax_error_end.is_none_or(|end| offset > end)
                    && !self.lexer_suppresses(offset, lookahead)
                {
                    report(offset, self.diagnostic_anchor(offset, &error), error, false);
                }
                return ParseFailure::Reported;
            }
            let offset = parser.words[parser.pos].0;
            let line = source[..offset].bytes().filter(|&b| b == b'\n').count() + 1;
            ParseFailure::Message(format!("line {line}: {msg}"))
        })
    }
}

impl Source<'_> {
    /// Parses the bodies skipped by `parse` in the same order, using `Source::for_bodies`. Fails
    /// if a body produces more than statements, such as a class or an `assert`, with whether it is
    /// an error.
    pub fn parse_bodies(
        &self,
        lookup: &Lookup<'_>,
        qualified_parents: &HashMap<String, Option<Type>>,
        bodies: &[DeferredBody],
        checks: &mut SourceChecks,
        locate_bounds: bool,
        warnings: &mut crate::lint::SourceWarnings,
    ) -> std::result::Result<Vec<Vec<Statement>>, bool> {
        let mut parser = self.parser(lookup, &|_, _, _| Err("class in deferred body".into()));
        parser.qualified_parents = Some(qualified_parents);
        parser.locate_bounds = locate_bounds;
        parser.warnings = std::mem::take(warnings);
        let mut parsed = Vec::with_capacity(bodies.len());
        let mut scope = None;
        let mut start = 0;
        for body in bodies {
            if !scope.is_some_and(|scope| Rc::ptr_eq(scope, &body.scope)) {
                parser.package.clone_from(&body.scope.package);
                parser.generic_owners.clone_from(&body.scope.generic_owners);
                parser.inner_depths.clone_from(&body.scope.inner_depths);
                parser.class_order.clone_from(&body.scope.class_order);
                scope = Some(&body.scope);
            }
            parser.imports = body.scope.imports.clone();
            parser.type_variables.clone_from(&body.type_variables);
            parser.static_boundary = body.static_boundary;
            parser.strict_context = body.strict_context;
            parser.parameterized_context = body.parameterized_context;
            parser.classes_entered = body.classes_entered;
            parser.pos = start + 1;
            let end = parser.pos + body.tokens;
            if self.words.get(parser.pos).map(|w| w.0) != Some(body.offset)
                || self.words.get(end - 1).map(|w| w.0 + 1) != Some(body.end)
            {
                return Err(false);
            }
            let statements = parser.member_block().map_err(|_| true)?;
            if parser.pos != end {
                return Err(true);
            }
            start = end;
            parsed.push(statements);
        }
        *checks = std::mem::take(&mut parser.checks);
        *warnings = std::mem::take(&mut parser.warnings);
        let failed = !parser.header_errors.is_empty()
            || !parser.declaration_errors.is_empty()
            || parser.syntax_error.is_some()
            || parser.syntax_error_end.is_some();
        let clean = !failed
            && parser.generated.is_empty()
            && (warnings.rawtypes || parser.raw_validations.is_empty())
            && !parser.has_assertion;
        if clean { Ok(parsed) } else { Err(failed) }
    }
}

/// Why a source file could not be loaded.
pub enum ParseFailure {
    /// The syntax error was reported with its position. Like javac, stop after parsing.
    Reported,
    Message(String),
}

impl From<String> for ParseFailure {
    fn from(message: String) -> Self {
        Self::Message(message)
    }
}

#[test]
fn repeated_source_discovery_reuses_only_unmodified_token_spans() {
    let names = Default::default();
    let text = unicode::translate("/** Doc */ class Sør { double π = .25; }".into()).unwrap();
    let first = Source::for_round(&text, 25, 25, &names, None, false).unwrap();
    assert!(text.token_spans.get().is_none());
    for _ in 0..2 {
        let next = Source::for_round(&text, 25, 25, &names, None, true).unwrap();
        assert!(text.token_spans.get().is_some());
        assert_eq!(first.words.as_slice(), next.words.as_slice());
    }
    let docs = Source::for_round(&text, 25, 25, &names, Some(true), true).unwrap();
    assert_eq!(docs.doc_comments.len(), 1);

    for source in ["class A { /*", "class A { int a\\u0000b; }", "/** @deprecated */ class A {}"] {
        let text = unicode::translate(source.into()).unwrap();
        Source::for_round(&text, 21, 21, &names, None, true).unwrap();
        assert!(text.token_spans.get().is_none(), "{source}");
    }
}
