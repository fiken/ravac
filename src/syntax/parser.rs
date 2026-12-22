//! The recursive-descent parser.

use super::*;
mod declarations;
mod expressions;
mod members;
mod statements;
mod types;


pub(super) enum AnonymousOrder {
    /// A partial parse, e.g. an annotation on an array index. Never start
    /// another compilation-unit parse from one of these.
    Inactive,
    Pending,
    Collect(Vec<(String, usize)>),
    Ready(HashMap<usize, usize>),
}

#[derive(Clone, Copy, PartialEq, Default)]
pub(super) enum RestrictedNames {
    /// At the type tree, `[` for an array type.
    #[default]
    Tree,
    /// At the name, as javac's `variableDeclaratorRest` for a local.
    Name,
    /// Not checked (`new`, `throws`, class literals, method reference qualifiers).
    Unchecked,
}

#[derive(Clone, Copy, PartialEq)]
enum LambdaParameterKind {
    Implicit,
    Explicit,
    Var,
}

/// javac's `ParensResult`.
#[derive(Clone, Copy, PartialEq)]
enum Parens {
    Cast,
    ExplicitLambda,
    ImplicitLambda,
    Parenthesized,
}

/// javac's `LambdaClassifier` requires all lambda parameters to be implicit, explicit or `var`.
#[derive(Default)]
struct LambdaParameterKinds {
    first: Option<LambdaParameterKind>,
    mixed: bool,
    fragment: Option<&'static str>,
    var_names: Vec<usize>,
}

impl LambdaParameterKinds {
    fn add(&mut self, kind: LambdaParameterKind, name: usize, release: u8) {
        use LambdaParameterKind::*;
        if kind == Var {
            self.var_names.push(name);
        }
        let Some(first) = self.first else {
            self.first = Some(kind);
            return;
        };
        if first == kind || self.mixed {
            return;
        }
        self.mixed = true;
        self.fragment = match (first, kind) {
            (Var, _) | (_, Var) if release < 11 => None,
            (Var, Implicit) | (Implicit, Var) => Some("var.and.implicit.not.allowed"),
            (Var, Explicit) | (Explicit, Var) => Some("var.and.explicit.not.allowed"),
            _ => Some("implicit.and.explicit.not.allowed"),
        };
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum RecoveryTarget {
    Statement,
    Member,
    MethodBody,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ExpressionMode {
    Assignment,
    ArrayDimension,
    Conditional,
    /// Case labels and guards, where javac's `NOLAMBDA` holds outside arguments.
    SwitchLabel,
    /// The last operand of `?:` in a `SwitchLabel`.
    SwitchConditional,
}

impl ExpressionMode {
    fn allows_assignment(self) -> bool {
        matches!(self, Self::Assignment | Self::ArrayDimension | Self::SwitchLabel)
    }

    fn lambdas(self) -> bool {
        !matches!(self, Self::SwitchLabel | Self::SwitchConditional)
    }

    /// Mode of a whole expression nested in this one without a new `parseExpression`.
    fn nested(self) -> Self {
        if self.lambdas() { Self::Assignment } else { Self::SwitchLabel }
    }
}

/// Moves the contents to an exactly sized list, retaining `list`'s capacity for reuse.
pub(super) fn exact<T>(list: &mut Vec<T>) -> Vec<T> {
    let mut out = Vec::with_capacity(list.len());
    out.append(list);
    out
}

pub(super) fn fit<T>(list: &mut Vec<T>) {
    if list.capacity() > list.len() {
        *list = exact(list);
    }
}

#[derive(Default)]
pub(super) struct LambdaNames {
    offset: usize,
    names: indexmap::IndexMap<String, usize>,
    calls: indexmap::IndexSet<(String, usize)>,
}

/// Records a class in a method body, with its type if it is a member of one, and its members.
pub(super) type IndexLocal<'a> = dyn Fn(&Class, Option<Type>, &[Declaration]) -> Result<()> + 'a;

pub(super) struct Parser<'a> {
    pub(super) source: &'a Source<'a>,
    /// Resolved simple type names by phase, depth and innermost lexical owner, once headers are
    /// final. `None` while they may change.
    pub(super) type_memo: Option<TypeMemo>,
    pub(super) pending_docs: &'a [doc_comments::Comment],
    pub(super) unattached_docs: &'a [doc_comments::Comment],
    /// Counts switch expressions even in speculative parses. A false
    /// positive only makes the compiler inspect an arm as usual.
    pub(super) switch_expressions: usize,
    pub(super) last_group: Option<(usize, usize)>,
    /// Start of the current expression statement. javac reads it in `EXPR | TYPE` mode, allowing
    /// type annotations in qualified names (`a.@A B.m()`).
    pub(super) statement_start: Option<usize>,
    pub(super) warnings: crate::lint::SourceWarnings,
    pub(super) raw_argument_depth: usize,
    /// First issue of the leading type annotations of the type being parsed. javac attributes them
    /// after the annotations on the qualifiers and dimensions.
    pub(super) leading_issues: Option<usize>,
    /// First issue of the last element type and the word after it. javac attributes the array
    /// dimensions that follow before it.
    pub(super) prefix_end: Option<(usize, usize)>,
    /// First issue of the local variable declaration being parsed.
    pub(super) local_issues: Option<usize>,
    /// Where javac attributes the annotations being parsed in a body, see `EnterIssue::anchor`.
    pub(super) annotation_anchor: Option<usize>,
    pub(super) raw_validations: Vec<usize>,
    pub(super) locate_bounds: bool,
    pub(super) header_context: Option<(String, HeaderPart)>,
    /// Supertype with wildcard arguments that `supertype` rejected.
    pub(super) wildcard_supertype: Option<Type>,
    pub(super) supertype_anchor: usize,
    /// Validator errors of one type share its first error's position, so they keep their order.
    pub(super) validator_anchors: HashMap<usize, usize>,
    /// javac accepts `var` in a nested record pattern during parsing and rejects it during
    /// attribution.
    pub(super) allow_restricted_type: bool,
    /// Where javac's `unannotatedType` check reports `record`, `sealed` and `permits` as the
    /// next type's name.
    pub(super) restricted_names: RestrictedNames,
    pub(super) allow_yield_statement: bool,
    pub(super) type_applications: Option<Vec<TypeApplication>>,
    pub(super) release: u8,
    pub(super) strict_context: bool,
    pub(super) parameterized_context: bool,
    pub(super) checks: SourceChecks,
    pub(super) header_errors: Vec<(usize, DeclarationError)>,
    pub(super) declaration_errors: Vec<(usize, DeclarationError)>,
    /// Syntax error that stopped the parser, with its position.
    pub(super) syntax_error: Option<(usize, usize, DeclarationError)>,
    /// Position of the last syntax error reported (javac's `S.errPos()`).
    pub(super) syntax_error_end: Option<usize>,
    /// End of the furthest syntax error (javac's `errorEndPos`). Block statements skip ahead
    /// after a statement that ends before it.
    pub(super) error_end: Option<usize>,
    /// Token where an erroneous primary ends after javac's in-place recovery, like `?` in
    /// `m.<?>f()`. The expression continues there.
    pub(super) resume_expression: Option<usize>,
    /// javac's parser mode after modifier annotations with arguments, which leave it in
    /// expression mode. `illegal()` outside expressions reports by this mode.
    pub(super) expression_mode: bool,
    /// Parse one member of a class without braces: a top-level method or field.
    pub(super) single_member: bool,
    /// Whether a top-level method or field made javac 21 parse an unnamed class.
    pub(super) unnamed_member: bool,
    /// Errors javac discovers only during class attribution.
    pub(super) generic_owners: Vec<Type>,
    pub(super) static_boundary: usize,
    /// `static_boundary` around a class while its header is read. A static class is no static
    /// context for the member types its header names.
    pub(super) header_boundary: Option<usize>,
    /// Type variables hidden by an enclosing local record, enum or interface.
    pub(super) static_type_variables: Vec<String>,
    /// Number of enclosing classes with an instance for each class in `generic_owners`.
    pub(crate) inner_depths: Vec<usize>,
    /// Classes in preorder, matching javac's member completion order.
    pub(super) class_order: Vec<usize>,
    pub(super) classes_entered: usize,
    pub(super) has_assertion: bool,
    pub(super) generated: Vec<Class>,
    pub(super) anonymous_order: AnonymousOrder,
    pub(super) enclosing_method: Option<(String, String)>,
    pub(super) initializer_lambda: Option<InitializerContext>,
    pub(super) record_constructor: Option<RecordConstructor>,
    /// Both `sealed` and `non-sealed` on the type being declared.
    pub(super) sealing_conflict: bool,
    /// Lambdas outside the current class body.
    pub(super) class_lambdas: usize,
    /// Whether the current class is local, anonymous or nested inside either.
    pub(super) in_local_class: bool,
    /// Parameters and locals declared so far in the enclosing bodies, which may hide fields named
    /// in a body annotation's value.
    pub(super) body_names: Vec<String>,
    /// For members of a local or anonymous class: their attribution depth and the class body.
    pub(super) local_signatures: Option<(usize, usize)>,
    /// Index in `generic_owners` of the innermost local or anonymous class.
    pub(super) local_owner: usize,
    /// Duplicate record components by record, with the first component's type position.
    pub(super) record_duplicates: HashMap<String, Vec<(usize, RecordComponent)>>,
    /// Number of enclosing blocks where local variables may be visible.
    pub(super) block_depth: usize,
    /// Reusable working lists allow finished lists to have exact capacity.
    pub(super) statement_pool: Vec<Vec<Statement>>,
    pub(super) argument_pool: Vec<(Vec<Expr>, Vec<usize>)>,
    pub(super) no_sites: std::rc::Rc<[usize]>,
    pub(super) annotation_scan: Option<usize>,
    /// Enclosing field initializers. javac attributes them with the bodies.
    pub(super) initializer_depth: usize,
    pub(super) annotation_literal_errors: Option<Vec<usize>>,
    pub(super) type_variables: HashMap<String, TypeVariable>,
    pub(super) lambda_names: Vec<LambdaNames>,
    pub(super) local_initializers: Vec<(String, bool)>,
    pub(super) catch_writes: Vec<(String, bool)>,
    pub(super) lookup: &'a Lookup<'a>,
    pub(super) qualified_parents: Option<&'a HashMap<String, Option<Type>>>,
    pub(super) scope_name: Option<Rc<str>>,
    pub(super) index_local: &'a IndexLocal<'a>,
    pub(super) words: words::Tokens<'a>,
    pub(super) pos: usize,
    pub(super) package: String,
    pub(super) imports: Imports,
}

pub(super) fn finish_type(
    base: String,
    args: Vec<Type>,
    dimensions: usize,
    vars: &HashMap<String, TypeVariable>,
) -> Result<Type> {
    if dimensions > 255 {
        return Err("array exceeds JVM dimension limit".into());
    }
    let element = if let Some(name) = base.strip_prefix('T').and_then(|s| s.strip_suffix(';')) {
        Type::Variable(
            name.into(),
            vars.get(name).ok_or("unknown type variable")?.bound.clone(),
        )
    } else if !args.is_empty() {
        Type::Parameterized(base[1..base.len() - 1].into(), args)
    } else {
        crate::classpath::value_type(&mut base.as_str())
            .ok_or_else(|| format!("unsupported scalar type {base}"))?
    };
    Ok(element.array_of(dimensions))
}

impl<'a> Parser<'a> {
    /// The value of the string literal just taken, with its unpaired surrogates restored.
    fn string_with_surrogates(&self, token: &str, value: String) -> Result<String> {
        let start = self.words[self.pos - 1].0;
        let mut surrogates = self.source.surrogates.range(start..start + token.len()).peekable();
        if surrogates.peek().is_none() && !unicode::has_reserved(&value) {
            return Ok(value);
        }
        let mut text = String::with_capacity(token.len());
        for (offset, ch) in token.char_indices() {
            if let Some((_, &unit)) = surrogates.next_if(|&(&at, _)| at == start + offset) {
                text.push(unicode::surrogate_char(unit));
            } else {
                unicode::push_scalar(&mut text, ch);
            }
        }
        strings::decode(&text)
    }

    pub(super) fn require_feature(&mut self, feature: &'static str, pos: usize, since: u8) {
        if self.release < since
            && !self.declaration_errors.iter().any(
                |(_, e)| matches!(e, DeclarationError::Feature(name, _, _) if *name == feature),
            )
        {
            self.declaration_errors.push((
                self.words[pos].0,
                DeclarationError::Feature(feature, self.release, since),
            ));
        }
    }

    fn record_declaration_start(&mut self) -> bool {
        if self.peek() != "record" {
            return false;
        }
        let name = self.words[self.pos + 1].1;
        if name == "_" || !identifier_token(name) {
            return false;
        }
        self.require_feature("records", self.pos, 16);
        self.release >= 16
    }

    pub(super) fn peek(&self) -> &'a str {
        self.words[self.pos].1
    }
    pub(super) fn take(&mut self, s: &str) -> bool {
        if self.peek() != s {
            return false;
        }
        self.pos += 1;
        true
    }
    fn skip_empty_list_comma(&mut self, terminators: &[&str]) {
        if self.peek() == ","
            && self
                .words
                .get(self.pos + 1)
                .is_some_and(|t| terminators.contains(&t.1))
        {
            self.pos += 1;
        }
    }
    pub(super) fn need(&mut self, s: &str) -> Result<()> {
        if self.take(s) {
            Ok(())
        } else {
            Err(self.expected(&[s]))
        }
    }
    pub(super) fn name(&mut self) -> Result<String> {
        self.name_word().map(Into::into)
    }
    pub(super) fn name_word(&mut self) -> Result<std::borrow::Cow<'a, str>> {
        let name = self.peek();
        // javac recovers everywhere. Here recovery is limited to names ending a declarator.
        if let Some(keyword) = ["enum", "assert"].into_iter().find(|k| *k == name)
            && matches!(self.words[self.pos + 1].1, "=" | ";" | "," | ")" | "[")
        {
            self.declaration_errors.push((
                self.words[self.pos].0,
                DeclarationError::KeywordAsIdentifier(keyword),
            ));
            self.pos += 1;
            return Ok(error_name(self.pos).into());
        }
        if !identifier(name) {
            return Err(self.expected(&["<identifier>"]));
        }
        self.check_underscore_identifier();
        self.pos += 1;
        Ok(name.into())
    }
    pub(super) fn check_underscore_identifier(&mut self) -> bool {
        if self.peek() != "_" {
            return false;
        }
        let offset = self.words[self.pos].0;
        if self.release == 8 {
            self.checks
                .parse_warnings
                .push((offset, crate::lint::ParseWarning::Underscore));
            false
        } else {
            let error = if self.release >= 22 {
                DeclarationError::UnderscoreNotVariable
            } else {
                DeclarationError::UnderscoreAsIdentifier(self.source.preview && self.release == 21)
            };
            self.declaration_errors.push((offset, error));
            true
        }
    }
    /// Reports a missing token from `tokens` at the previous token's end, like javac. Returns the
    /// message used to abort parsing.
    pub(super) fn expected(&mut self, tokens: &[&str]) -> String {
        self.expected_at(self.previous_end(), tokens)
    }
    /// Like [`Self::expected`], at the upcoming token as in javac's `syntaxError(token.pos, ..)`.
    pub(super) fn expected_here(&mut self, tokens: &[&str]) -> String {
        self.expected_at(self.words[self.pos].0, tokens)
    }
    fn expected_at(&mut self, offset: usize, tokens: &[&str]) -> String {
        let error = if self.peek().is_empty() {
            DeclarationError::PrematureEof
        } else {
            DeclarationError::Expected(tokens.iter().map(|t| t.to_string()).collect())
        };
        self.syntax_failure(offset, error)
    }
    pub(super) fn syntax_failure(&mut self, offset: usize, error: DeclarationError) -> String {
        let message = format!("{}, found '{}'", error.message(false), self.peek());
        self.syntax_error = Some((offset, self.words[self.pos].0, error));
        message
    }
    /// javac's `illegal()` when a token cannot start an expression or type.
    pub(super) fn illegal_start(&mut self, expression: bool) -> String {
        let error = if self.peek().is_empty() {
            DeclarationError::PrematureEof
        } else if expression {
            DeclarationError::MissingExpression
        } else {
            DeclarationError::IllegalStartOfType
        };
        self.syntax_failure(self.words[self.pos].0, error)
    }
    pub(super) fn previous_end(&self) -> usize {
        let (start, token) = self.words[self.pos.saturating_sub(1)];
        self.source
            .token_ends
            .get(&start)
            .copied()
            .unwrap_or(start + token.len())
    }
    pub(super) fn take_unnamed(&mut self, feature_site: usize) -> bool {
        if self.release == 8 || self.source.compiler_release < 21 || !self.take("_") {
            return false;
        }
        let offset = self.words[feature_site].0;
        if self.source.compiler_release >= 22 {
            self.require_feature("unnamed.variables", feature_site, 22);
        } else if !self.source.preview && self.checks.unnamed_variables.is_empty() {
            self.declaration_errors
                .push((offset, DeclarationError::UnnamedPreviewDisabled));
        }
        self.checks.unnamed_variables.push(offset);
        true
    }

    fn binding_name(&mut self) -> Result<String> {
        if self.take_unnamed(self.pos) {
            if (self.release >= 22 || self.source.preview) && self.peek() == "[" {
                self.declaration_errors.push((
                    self.words[self.pos - 1].0,
                    DeclarationError::UnderscoreBrackets,
                ));
            }
            Ok(unnamed_name(self.pos))
        } else {
            let name = self.name()?;
            self.note_initializer_name(&name);
            if self.block_depth > 0 || self.initializer_depth > 0 {
                self.body_names.push(name.clone());
            }
            Ok(name)
        }
    }
    pub(super) fn restricted_type_warning(&mut self, pos: usize) {
        let (offset, name) = self.words[pos];
        let name = match name {
            "var" if self.release < 10 => "var",
            "yield" if self.release < 14 => "yield",
            "record" if self.release < 16 => "record",
            "sealed" if self.release < 17 => "sealed",
            "permits" if self.release < 17 => "permits",
            _ => return,
        };
        self.checks.parse_warnings.push((offset, crate::lint::ParseWarning::RestrictedType(name)));
    }
    /// Name of a type or type parameter being declared. javac reports restricted type names and
    /// continues parsing.
    pub(super) fn declared_type_name(&mut self) -> Result<String> {
        let (offset, name) = self.words[self.pos];
        let Some(since) = restricted_type(name, self.release) else {
            return self.type_identifier();
        };
        self.declaration_errors.push((
            offset,
            DeclarationError::RestrictedType(name.into(), RestrictedUse::Declaration(since)),
        ));
        self.pos += 1;
        Ok(name.into())
    }
    /// javac's error for `var` where the type cannot be inferred, at the word at `pos`.
    pub(super) fn var_type_error(&mut self, pos: usize, usage: RestrictedUse) {
        self.declaration_errors.push((
            self.words[pos].0,
            DeclarationError::RestrictedType("var".into(), usage),
        ));
    }
}

/// Results of `Imports::resolve_qualified` for simple names in one package, by a hash of phase,
/// depth, innermost lexical owner and name.
#[derive(Default)]
pub(super) struct TypeMemo {
    pub(super) package: String,
    /// Innermost lexical owners seen, and whether names inside them may be memoized.
    pub(super) owners: Vec<(String, bool)>,
    pub(super) owner: usize,
    pub(super) names: std::collections::HashMap<u64, MemoEntry, std::hash::BuildHasherDefault<IdentityHasher>>,
}

pub(super) struct MemoEntry {
    pub(super) attr: bool,
    pub(super) depth: usize,
    pub(super) owner: usize,
    pub(super) name: Box<str>,
    pub(super) resolved: (String, bool),
}

/// Passes on a precomputed hash.
#[derive(Default)]
pub(super) struct IdentityHasher(u64);

impl std::hash::Hasher for IdentityHasher {
    fn write(&mut self, _: &[u8]) {
        unreachable!()
    }
    fn write_u64(&mut self, value: u64) {
        self.0 = value;
    }
    fn finish(&self) -> u64 {
        self.0
    }
}

thread_local! {
    /// A memo table kept between files for its capacity.
    pub(super) static SPARE_MEMO: std::cell::Cell<Option<TypeMemo>> = const { std::cell::Cell::new(None) };
}

impl TypeMemo {
    pub(super) fn take() -> Self {
        SPARE_MEMO.take().unwrap_or_default()
    }

    pub(super) fn give_back(mut self) {
        self.package.clear();
        self.owners.clear();
        self.owner = 0;
        self.names.clear();
        SPARE_MEMO.set(Some(self));
    }
}
