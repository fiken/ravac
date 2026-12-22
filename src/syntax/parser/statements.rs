//! Statements, blocks, local declarations and error recovery.

use super::*;

impl<'a> Parser<'a> {
    pub(in crate::syntax) fn block(&mut self) -> Result<Vec<Statement>> {
        crate::check_stack();
        self.block_depth += 1;
        let start = self.words[self.pos].0;
        let block = self.block_statements();
        self.block_depth -= 1;
        if let Some(sites) = &mut self.checks.coverage_sites {
            sites.blocks.insert(self.words[self.pos - 1].0, start);
        }
        block
    }
    fn block_statements(&mut self) -> Result<Vec<Statement>> {
        if !self.take("{") {
            // javac's `block` goes on with the statements after `accept(LBRACE)`.
            if self.peek().is_empty() {
                return Err(self.expected(&["{"]));
            }
            let here = self.words[self.pos].0;
            self.set_error_end(here);
            self.report_syntax_error_at(
                self.previous_end(),
                here,
                DeclarationError::Expected(vec!["{".into()]),
            );
        }
        self.discard_doc_comments();
        self.with_local_type_scope(|parser| {
            let mut statements = parser.statement_pool.pop().unwrap_or_default();
            let mut last_error = None;
            while !parser.take("}") {
                if parser.peek().is_empty() {
                    return Err(parser.expected(&["}"]));
                }
                if let Some(label) = ["case", "default"].into_iter().find(|l| *l == parser.peek()) {
                    let offset = parser.words[parser.pos].0;
                    parser.set_error_end(offset);
                    parser.report_syntax_error(offset, DeclarationError::OrphanedLabel(label));
                    parser.switch_groups(false)?;
                    break;
                }
                let more = parser.recovering_block_statement(&mut statements, &mut last_error)?;
                parser.discard_doc_comments();
                if !more {
                    break;
                }
            }
            let exact = exact(&mut statements);
            parser.statement_pool.push(statements);
            Ok(exact)
        })
    }

    pub(in crate::syntax) fn with_local_type_scope<T>(
        &mut self,
        parse: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        let start = self.imports.local_types.len();
        let outer = std::mem::replace(&mut self.imports.local_scope, start);
        let result = parse(self);
        self.imports.local_types.truncate(start);
        self.imports.local_scope = outer;
        result
    }

    /// Parses a block statement with syntax recovery like javac's `blockStatements`. Returns
    /// `false` if parsing stalls where the previous error stopped. End the block there without
    /// reporting a missing `}`.
    pub(crate) fn recovering_block_statement(
        &mut self,
        statements: &mut Vec<Statement>,
        last_error: &mut Option<usize>,
    ) -> Result<bool> {
        let start = self.pos;
        let Err(err) = self.block_statement(statements) else {
            // javac's `blockStatements` skips ahead after a statement that recovered in place.
            if *last_error == Some(self.pos) {
                return Ok(false);
            }
            if self
                .error_end
                .is_some_and(|end| self.words[self.pos].0 <= end)
            {
                self.skip_to_statement();
                *last_error = Some(self.pos);
            }
            return Ok(true);
        };
        if !self.recover_syntax_error() {
            return Err(err);
        }
        if self.pos > start {
            // javac recovers inside the statement and finishes reading it.
            self.skip_statement();
            return Ok(true);
        }
        if *last_error == Some(self.pos) {
            return Ok(false);
        }
        self.skip_to_statement();
        *last_error = Some(self.pos);
        Ok(true)
    }
    /// Reports a recoverable syntax error only past the previous error, like javac's
    /// `reportSyntaxError`. Recovery cannot proceed at EOF.
    pub(in crate::syntax) fn recover_syntax_error(&mut self) -> bool {
        match self.syntax_error.take() {
            Some(error @ (_, _, DeclarationError::PrematureEof)) => {
                self.syntax_error = Some(error);
                false
            }
            Some((offset, lookahead, error)) => {
                self.set_error_end(lookahead);
                self.report_syntax_error_at(offset, lookahead, error);
                true
            }
            None => false,
        }
    }
    pub(crate) fn report_syntax_error(&mut self, offset: usize, error: DeclarationError) {
        self.report_syntax_error_at(offset, self.words[self.pos].0, error);
    }
    pub(in crate::syntax) fn report_syntax_error_at(&mut self, offset: usize, lookahead: usize, error: DeclarationError) {
        if self.syntax_error_end.is_none_or(|end| offset > end)
            && !self.source.lexer_suppresses(offset, lookahead)
        {
            // javac's `reportSyntaxError` names the end of the file instead of the error there.
            let error = if self.words.last().is_some_and(|eof| lookahead >= eof.0) {
                DeclarationError::PrematureEof
            } else {
                error
            };
            self.declaration_errors.push((offset, error));
        }
        self.syntax_error_end = Some(offset);
    }
    /// javac's `setErrorEndPos`.
    pub(in crate::syntax) fn set_error_end(&mut self, offset: usize) {
        if self.error_end.is_none_or(|end| offset > end) {
            self.error_end = Some(offset);
        }
    }
    pub(super) fn resuming(&self) -> bool {
        self.resume_expression == Some(self.pos)
    }
    /// javac's `accept`: reports a missing token at the previous token's end and continues.
    pub(in crate::syntax) fn accept(&mut self, token: &str) -> bool {
        if self.take(token) {
            return true;
        }
        self.missing(&[token]);
        false
    }
    /// Reports that none of `tokens` follows the previous token.
    pub(in crate::syntax) fn missing(&mut self, tokens: &[&str]) {
        let here = self.words[self.pos].0;
        self.set_error_end(here);
        let error = if self.peek().is_empty() {
            DeclarationError::PrematureEof
        } else {
            DeclarationError::Expected(tokens.iter().map(|t| t.to_string()).collect())
        };
        self.report_syntax_error_at(self.previous_end(), here, error);
    }
    /// javac's `illegal()` in an expression: reports the token and yields an erroneous tree
    /// without consuming it.
    pub(super) fn illegal_expression(&mut self) -> Expr {
        let start = self.words[self.pos].0;
        self.set_error_end(start);
        let error = if self.peek().is_empty() {
            DeclarationError::PrematureEof
        } else {
            DeclarationError::MissingExpression
        };
        self.report_syntax_error(start, error);
        Expr::erroneous(start)
    }
    fn skip_statement(&mut self) {
        let mut depth = 0usize;
        loop {
            match self.peek() {
                "" => return,
                "}" | "case" | "default" if depth == 0 => return,
                ";" if depth == 0 => {
                    self.pos += 1;
                    return;
                }
                "{" => depth += 1,
                "}" => depth -= 1,
                _ => {}
            }
            self.pos += 1;
        }
    }
    pub(in crate::syntax) fn skip_to_statement(&mut self) {
        self.skip_to(RecoveryTarget::Statement);
    }
    pub(in crate::syntax) fn skip_to(&mut self, target: RecoveryTarget) {
        loop {
            let token = self.peek();
            if token == ";" {
                self.pos += 1;
                return;
            }
            if token.is_empty()
                || target != RecoveryTarget::MethodBody && identifier(token)
                || primitive_keyword(token)
                || matches!(
                    token,
                    "public"
                        | "final"
                        | "abstract"
                        | "@"
                        | "class"
                        | "interface"
                        | "enum"
                        | "{"
                        | "}"
                        | "private"
                        | "protected"
                        | "static"
                        | "transient"
                        | "native"
                        | "volatile"
                        | "synchronized"
                        | "strictfp"
                        | "<"
                        | "void"
                        | "_"
                )
                || target == RecoveryTarget::Statement
                    && matches!(
                        token,
                        "case"
                            | "default"
                            | "if"
                            | "for"
                            | "while"
                            | "do"
                            | "try"
                            | "switch"
                            | "return"
                            | "throw"
                            | "break"
                            | "continue"
                            | "else"
                            | "finally"
                            | "catch"
                            | "this"
                            | "super"
                            | "new"
                            | "assert"
                    )
            {
                return;
            }
            self.pos += 1;
        }
    }
    fn statement_modifiers(
        &mut self,
        annotations: &mut annotations::ModifierAnnotations,
    ) -> Result<u16> {
        // These tokens start a declaration in javac's blockStatement.
        // Once started, read the complete modifier list before checking flags.
        if !matches!(self.peek(), "@" | "final" | "abstract" | "strictfp") {
            return Ok(0);
        }
        self.declaration_annotations(annotations)?;
        let mut flags = 0;
        while let Some(&(_, flag)) = patterns::MODIFIERS.iter().find(|(m, _)| *m == self.peek()) {
            if flags & flag != 0
                || flag & (ABSTRACT | FINAL) != 0 && flags & (ABSTRACT | FINAL) != 0
            {
                return Err("conflicting local modifiers".into());
            }
            flags |= flag;
            self.pos += 1;
            self.declaration_annotations(annotations)?;
        }
        Ok(flags)
    }
    pub(crate) fn block_statement(&mut self, statements: &mut Vec<Statement>) -> Result<()> {
        if self.release >= 17 {
            self.skip_local_sealing();
        }
        let offset = self.words[self.pos].0;
        let mut annotations = annotations::ModifierAnnotations::default();
        let anchor = self.annotation_anchor.map(|_| offset);
        let outer = std::mem::replace(&mut self.annotation_anchor, anchor);
        let modifiers = self.statement_modifiers(&mut annotations);
        self.annotation_anchor = outer;
        let mut flags = modifiers?;
        if matches!(self.peek(), "class" | "enum" | "interface")
            || self.record_declaration_start()
            || self.annotation_declaration()
        {
            let allowed = match self.peek() {
                "enum" => STATIC,
                "record" => STATIC | FINAL,
                _ => STATIC | FINAL | ABSTRACT,
            };
            if let Some(error) = modifiers::checked(&mut flags, allowed)
                && !self.annotation_declaration()
            {
                self.declaration_errors.push((self.words[self.pos].0, error));
            }
            if let Some(name) = self.local_class(offset, flags, annotations)? {
                statements.push(Stmt::LocalClass(name).at(offset));
            }
        } else if !annotations.parsed.is_empty() || flags != 0 {
            if flags & (ABSTRACT | STRICTFP) != 0 {
                return Err("invalid local variable modifier".into());
            }
            let error = modifiers::checked(&mut flags, FINAL);
            let local = self
                .local_after_modifiers(annotations.parsed, flags == FINAL, false)?
                .ok_or("expected local variable")?;
            let kind = self.local_declarations(local, false, offset)?;
            if let Some(DeclarationError::IllegalModifier(names)) = error
                && let Stmt::Locals(locals) = &kind
            {
                for stmt in locals {
                    if let Stmt::Local(local, _) = &stmt.kind {
                        self.declaration_errors.push((
                            local.name_offset,
                            DeclarationError::IllegalModifier(names.clone()),
                        ));
                    }
                }
            }
            if self.peek().is_empty() {
                return Err(self.expected(&[";"]));
            }
            self.end_statement();
            self.cover_statement(offset, &kind, 1);
            statements.push(kind.at(offset));
        } else {
            statements.push(self.statement()?);
        }
        Ok(())
    }
    fn local_class(
        &mut self,
        start: usize,
        mut flags: u16,
        annotations: annotations::ModifierAnnotations,
    ) -> Result<Option<String>> {
        if self.release < 16 {
            let error = match self.peek() {
                "interface" => Some(DeclarationError::LocalInterface),
                // javac's `blockStatement` checks only an `enum` without modifiers.
                "enum" if self.words[self.pos].0 == start => Some(DeclarationError::LocalEnum),
                _ => None,
            };
            if let Some(error) = error {
                self.declaration_errors
                    .push((self.words[self.pos].0, error));
            }
        }
        let annotation = self.annotation_declaration();
        if annotation {
            self.declaration_errors.push((
                self.words[self.pos + 1].0,
                DeclarationError::LocalAnnotation,
            ));
        }
        let simple = self.words[self.pos + 1 + usize::from(annotation)]
            .1
            .to_owned();
        let host = self
            .imports
            .lexical_owners
            .last()
            .ok_or("missing enclosing class")?
            .clone();
        let owner_depth = self.imports.lexical_owners.len();
        let previous = self
            .imports
            .local_types
            .iter()
            .enumerate()
            .rev()
            .take_while(|(_, t)| t.owner_depth == owner_depth)
            .find(|(_, t)| t.simple == simple);
        let duplicate = previous.filter(|(i, _)| *i >= self.imports.local_scope);
        let binary = if let Some((_, previous)) = duplicate {
            previous.binary.clone()
        } else {
            let ordinal = 1 + self
                .generated
                .iter()
                .filter(|c| {
                    c.enclosing.as_ref() == Some(&host)
                        && c.local
                            .as_ref()
                            .is_some_and(|l| !l.is_duplicate() && l.name == simple)
                })
                .count();
            format!("{host}${ordinal}{simple}")
        };
        let name_conflict = previous.map(|(_, t)| {
            if duplicate.is_some() {
                LocalNameConflict::Duplicate
            } else {
                LocalNameConflict::Shadowed(t.binary.clone())
            }
        });
        let static_local = flags & STATIC != 0
            || annotation
            || matches!(self.peek(), "record" | "enum" | "interface");
        let generic_outer = (!static_local
            && self.type_variables.values().any(|v| v.class_parameter))
        .then(|| self.words[self.pos + 2 + usize::from(annotation)].1 == "<");
        self.imports.local_types.push(LocalType {
            inner_in_lambda: !static_local && self.lambda_names.len() > self.class_lambdas,
            simple: simple.clone(),
            binary: binary.clone(),
            owner_depth,
            interface: annotation || self.peek() == "interface",
            generic_outer,
        });
        let imports = self.imports.clone();
        let variables = self.type_variables.clone();
        let hidden = self.static_type_variables.len();
        if static_local {
            flags |= STATIC;
            self.static_type_variables
                .extend(self.type_variables.drain().map(|(name, _)| name));
        } else {
            // javac 22 and earlier make lambdas declaring a local class instance lambdas.
            for scope in &mut self.lambda_names[self.class_lambdas..] {
                scope.names
                    .entry("<local class>".into())
                    .or_insert(self.words[self.pos.saturating_sub(1)].0);
            }
        }
        let enclosing_member = self.enclosing_member();
        let enclosing_method = self.enclosing_method.take();
        let initializer_lambda = self.initializer_lambda.take();
        let offset = self.words[self.pos + usize::from(annotation)].0;
        // javac looks in the innermost class before it leaves a static method.
        let innermost = self.generic_owners.len().saturating_sub(1);
        self.header_boundary = Some(self.static_boundary.min(innermost));
        let mut class = self.type_header(Some(&host), Some(binary), flags, annotations)?;
        // javac's class and interface declarations take a `permits` clause and report it.
        if self.release >= 17 && class.flags & ENUM == 0 && class.components.is_none() {
            self.permits_clause(&mut class, Sealing::Open)?;
        }
        self.header_boundary = None;
        let sites = class.hierarchy_sites.as_mut().unwrap();
        sites.start = start;
        sites.in_static_field = initializer_lambda.is_some_and(|init| init.written_static);
        class.member_name = None;
        class.local = Some(Box::new(LocalClass {
            in_guard: Default::default(),
            omitted: Default::default(),
            name_conflict,
            initializer: initializer_lambda.map(|init| {
                if init.field.is_some() && self.lambda_names.len() > init.outer_lambdas {
                    LocalInitializer::Lambda {
                        is_static: init.is_static,
                    }
                } else if let Some(field) = init.field {
                    LocalInitializer::Field(field)
                } else {
                    LocalInitializer::Block {
                        is_static: init.is_static,
                    }
                }
            }),
            bindings: Default::default(),
            constants: Default::default(),
            has_outer: Default::default(),
            name: simple.clone(),
            enclosing_method: enclosing_member,
            declaration: Default::default(),
            lambda: self.lambda_names[self.class_lambdas..].last().map(|l| l.offset),
        }));
        let docs = self.save_doc_comments(Some(start), self.words[self.pos].0);
        let mut class = self.members(class, &simple)?;
        self.attach_doc_comments(docs, class.hierarchy_sites.as_ref().unwrap().declaration);
        class.deprecated = self.deprecated(
            start,
            &class.annotations,
            offset,
            self.words[self.pos - 1].0,
        );
        let deferred = (class.flags & STATIC == 0).then(|| class.name.clone());
        self.generated.push(class);
        self.enclosing_method = enclosing_method;
        self.initializer_lambda = initializer_lambda;
        self.type_variables = variables;
        self.static_type_variables.truncate(hidden);
        self.imports = imports;
        Ok(deferred)
    }

    pub(crate) fn arm(&mut self) -> Result<Vec<Statement>> {
        if self.peek() == "{" {
            let offset = self.words[self.pos].0;
            let body = self.block()?;
            if body.is_empty() {
                return Ok(vec![]);
            }
            let block = Stmt::Block(body, Some(self.words[self.pos - 1].0));
            self.cover_statement(offset, &block, 3);
            return Ok(vec![block.at(offset)]);
        }
        if matches!(self.peek(), "}" | "case" | "default") {
            let here = self.words[self.pos].0;
            self.set_error_end(here);
            self.report_syntax_error(here, DeclarationError::IllegalStartOfStatement);
            return Ok(vec![]);
        }
        let start = self.pos;
        let mut class = start;
        loop {
            class = self.after_annotations(class);
            if !matches!(self.words[class].1, "final" | "abstract" | "strictfp") {
                break;
            }
            class += 1;
        }
        self.pos = class;
        let declares = matches!(self.peek(), "class" | "enum" | "interface")
            || self.record_declaration_start();
        self.pos = start;
        if declares {
            let mut body = vec![];
            self.block_statement(&mut body)?;
            self.declaration_errors
                .push((self.words[class].0, DeclarationError::ClassNotAllowed));
            return Ok(body);
        }
        let stmt = self.statement()?;
        let first = match &stmt.kind {
            Stmt::Locals(locals) => locals.first().map(|s| &s.kind),
            kind => Some(kind),
        };
        if let Some(Stmt::Local(local, _)) = first {
            self.declaration_errors
                .push((local.name_offset, DeclarationError::VariableNotAllowed));
        }
        Ok(vec![stmt])
    }

    /// Parses a `catch` block after consuming `catch`.
    /// The least class the valid alternatives of a union type all extend.
    fn alternatives_lub(&self, alternatives: &[CatchType]) -> Result<Option<String>> {
        let mut chains = vec![];
        for alternative in alternatives.iter().filter(|a| !a.erroneous) {
            let mut chain = vec![alternative.name.clone()];
            while let Some(parent) = (self.lookup.superclass)(chain.last().unwrap())? {
                chain.push(parent);
            }
            chains.push(chain);
        }
        let Some((first, rest)) = chains.split_first() else {
            return Ok(None);
        };
        Ok(first
            .iter()
            .find(|class| rest.iter().all(|chain| chain.contains(class)))
            .cloned())
    }

    fn catch_clause(&mut self) -> Result<Catch> {
        let catch_offset = self.words[self.pos - 1].0;
        self.need("(")?;
        let modifier_issues = self.checks.enter_issues.len();
        let mut annotations = self.annotations()?;
        let explicit_final = self.take("final");
        self.extend_annotations(&mut annotations)?;
        let first_issue = self.checks.enter_issues.len();
        let catch_type = self.words[self.pos].0;
        let mut alternatives = vec![];
        // The single alternative's type and its deferred `checkClassType` error, since brackets
        // after the name make javac check the array type instead.
        let mut single = None;
        loop {
            let mut site = SupertypeSite::default();
            let start = self.pos;
            let type_issues = self.checks.enter_issues.len();
            // javac's `term3` takes `void` as a type without dimensions; attribution rejects it.
            if self.take_void_parameter(self.words[start].0) {
                single = None;
                alternatives.push(CatchType {
                    name: "java/lang/Throwable".into(),
                    erroneous: true,
                    annotations: std::mem::take(&mut annotations),
                    offset: self.words[start].0,
                });
                if !self.take("|") {
                    break;
                }
                annotations = self.type_annotations(TypeTarget::Declared)?;
                continue;
            }
            let mut ty = match self.declared_prefix_at(&mut annotations, Some(&mut site), true) {
                Ok(ty) => ty,
                // javac's `parseType` leaves an illegal alternative to the parameter name.
                Err(_)
                    if !alternatives.is_empty()
                        && self.pos == start
                        && matches!(
                            self.syntax_error,
                            Some((_, _, DeclarationError::IllegalStartOfType))
                        )
                        && self.recover_syntax_error() =>
                {
                    break;
                }
                Err(error) => return Err(error),
            };
            if self.peek() == "[" {
                let (dimensions, _) = self.declared_dimensions(&mut vec![], DimensionMode::Type)?;
                ty = self.array_type(ty, dimensions, self.words[start].0);
            }
            self.scoping_annotations(start, &ty, &mut annotations, true)?;
            single = Some((ty.clone(), None));
            let mut erroneous = false;
            let ambiguous = self.checks.enter_issues[type_issues..].iter().any(|i| i.ambiguous_type());
            let name = match ty {
                Type::Object(_) if ambiguous => {
                    erroneous = true;
                    "java/lang/Throwable".into()
                }
                Type::Object(name) => name,
                Type::Variable(variable, _) => {
                    self.invalid_type_use(site.offset, DeclarationError::ClassRequired(variable.to_string()));
                    erroneous = self.peek() == "|" || !alternatives.is_empty();
                    "java/lang/Throwable".into()
                }
                Type::Parameterized(name, _) => name,
                ty => {
                    // javac's `checkClassType`, at `[` for an array type.
                    let tree = (start..self.pos)
                        .find(|&i| matches!(ty, Type::Array(..)) && self.words[i].1 == "[")
                        .unwrap_or(start);
                    let found = (self.lookup.print_type)(&ty);
                    let error = DeclarationError::InvalidSupertype(found);
                    if self.peek() == "|" || !alternatives.is_empty() {
                        self.invalid_type_use(self.words[tree].0, error);
                    } else if let Some((_, pending)) = &mut single {
                        *pending = Some((self.words[tree].0, error));
                    }
                    erroneous = true;
                    "java/lang/Throwable".into()
                }
            };
            alternatives.push(CatchType {
                name: name.into_string(),
                erroneous,
                annotations,
                offset: site.offset,
            });
            if !self.take("|") {
                break;
            }
            annotations = self.type_annotations(TypeTarget::Declared)?;
        }
        if alternatives.len() > 1 {
            for issue in &mut self.checks.enter_issues[first_issue..] {
                issue.recover_union_alternative();
            }
            // javac's union type is the lub of its valid alternatives, the null type for none.
            if alternatives.iter().all(|a| a.erroneous) {
                let found = (self.lookup.print_type)(&Type::Null);
                self.invalid_type_use(catch_type, DeclarationError::InvalidSupertype(found));
            }
        }
        let readonly = explicit_final || alternatives.len() > 1;
        let name_offset = self.words[self.pos].0;
        let name = if self.peek() == ")" {
            self.expected_after_token(DeclarationError::MissingBindingName);
            error_name(self.pos)
        } else if !identifier(self.peek()) && self.peek() != "_" && !self.peek().is_empty() {
            let here = self.words[self.pos].0;
            self.set_error_end(here);
            let error = DeclarationError::Expected(vec!["<identifier>".into()]);
            self.report_syntax_error_at(self.previous_end(), here, error);
            error_name(self.pos)
        } else {
            self.binding_name()?
        };
        if alternatives.len() > 1
            && self.peek() == "["
            && !is_unnamed_name(&name)
            && !is_error_name(&name)
            && let Some(lub) = self.alternatives_lub(&alternatives)?
        {
            // javac checks the array of the union's lub as the parameter type.
            let bracket = self.words[self.pos].0;
            let (dimensions, _) = self.declared_dimensions(&mut vec![], DimensionMode::Type)?;
            let ty = self.array_type(Type::Object(lub.into()), dimensions, bracket);
            let found = (self.lookup.print_type)(&ty);
            self.invalid_type_use(bracket, DeclarationError::InvalidSupertype(found));
            for alternative in &mut alternatives {
                alternative.erroneous = true;
                alternative.name = "java/lang/Throwable".into();
            }
        }
        if let Some((ty, mut pending)) = single.take().filter(|_| alternatives.len() == 1) {
            if self.peek() == "["
                && !is_unnamed_name(&name)
                && matches!(
                    ty,
                    Type::Object(_) | Type::Parameterized(..) | Type::Array(..)
                )
            {
                let bracket = self.words[self.pos].0;
                let (dimensions, _) = self.declared_dimensions(&mut vec![], DimensionMode::Type)?;
                let ty = self.array_type(ty, dimensions, bracket);
                let found = (self.lookup.print_type)(&ty);
                pending = Some((bracket, DeclarationError::InvalidSupertype(found)));
                alternatives[0].erroneous = true;
                alternatives[0].name = "java/lang/Throwable".into();
            }
            if let Some((offset, error)) = pending {
                self.invalid_type_use(offset, error);
            }
        }
        self.warnings
            .scope(&alternatives[0].annotations, catch_type..name_offset);
        self.variable_annotations(&alternatives[0].annotations, &name, "PARAMETER", true);
        let type_offset = catch_type;
        self.local_variable_issues(modifier_issues, first_issue, type_offset, name_offset);
        if (is_unnamed_name(&name) || is_error_name(&name)) && self.peek() == "[" {
            self.declared_dimensions(&mut vec![], DimensionMode::Type)?;
        }
        if !self.take(")") {
            self.missing_list_separator(&[")"])?;
        }
        self.catch_writes.push((name.clone(), false));
        let body = self.block()?;
        let body_end = self.words[self.pos - 1].0;
        let (_, reassigned) = self.catch_writes.pop().unwrap();
        Ok(Catch {
            body_end,
            name_offset,
            offset: catch_offset,
            alternatives,
            readonly,
            name,
            body,
            effectively_final: !reassigned,
        })
    }
    pub(in crate::syntax) fn statement(&mut self) -> Result<Statement> {
        crate::check_stack();
        let offset = self.words[self.pos].0;
        let block = self.peek() == "{";
        let kind = self.statement_kind()?;
        self.cover_statement(offset, &kind, if block { 3 } else { 1 });
        Ok(kind.at(offset))
    }

    /// Records parentheses from `start` that are on another line than `offset`, the position of
    /// what they belong to.
    pub(super) fn note_group(&mut self, start: usize, offset: usize) {
        let between = start.min(offset)..start.max(offset);
        if let Some(text) = self.source.text.as_bytes().get(between)
            && text.iter().any(|b| matches!(b, b'\n' | b'\r'))
        {
            self.checks.grouped_reads.insert(offset, start);
        }
    }

    /// Records the source range of an expression from `start`, or of the parentheses around it.
    pub(super) fn cover_expression(&mut self, expr: &Expr, start: usize, at: usize) {
        if self.checks.coverage_sites.is_none() {
            return;
        }
        let end = self.previous_end();
        let grouped = self.last_group == Some((start, self.pos));
        let sites = self.checks.coverage_sites.as_mut().unwrap();
        let ranges = if grouped { &mut sites.groups } else { &mut sites.expressions };
        ranges.insert(expr.coverage_key(at), (start, end));
    }

    /// Records the end of the parentheses that a statement requires around `expr`.
    pub(in crate::syntax) fn cover_control(&mut self, expr: &Expr, at: usize, start: usize) {
        let end = self.words[self.pos].0 + 1;
        if let Some(sites) = &mut self.checks.coverage_sites {
            sites.controls.insert(expr.coverage_key(at), (start, end));
        }
    }

    /// Records where the names in a qualified type before `end` are.
    pub(in crate::syntax) fn cover_type(&mut self, start: usize, end: usize) {
        if self.checks.coverage_sites.is_none() {
            return;
        }
        let first = self.words.partition_point(|word| word.0 < start);
        let (mut depth, mut names, mut dot) = (0, 1, None);
        for &(at, token) in self.words[first..].iter().take_while(|word| word.0 < end) {
            match token {
                "<" => depth += 1,
                ">" | ">>" | ">>>" => depth -= token.len(),
                "." if depth == 0 => {
                    dot = Some(at);
                    names += 1;
                }
                _ => {}
            }
        }
        if let Some(dot) = dot {
            let sites = self.checks.coverage_sites.as_mut().unwrap();
            sites.qualified_types.insert(start, (dot, names));
        }
    }

    /// Records a source range from `start` to here for `key`.
    pub(in crate::syntax) fn cover_from(&mut self, key: usize, start: usize, flags: u16) {
        let end = self.previous_end();
        if let Some(sites) = &mut self.checks.coverage_sites {
            sites.statements.insert(key, unicode::CoverageSite { start, end, flags });
        }
    }

    pub(in crate::syntax) fn cover_statement(&mut self, start: usize, kind: &Stmt, flags: u16) {
        if self.checks.coverage_sites.is_none() {
            return;
        }
        let end = self.previous_end();
        let sites = &mut self.checks.coverage_sites.as_mut().unwrap().statements;
        if let Stmt::Locals(locals) = kind {
            for local in locals {
                if let Stmt::Local(local, _) = &local.kind
                    && let Some(site) = sites.get_mut(&local.name_offset)
                {
                    site.start = start;
                }
            }
        } else {
            sites.insert(start, unicode::CoverageSite { start, end, flags });
        }
    }

    fn flow_arm(&mut self) -> Result<Vec<Statement>> {
        let start = self.words[self.pos].0;
        let body = self.arm()?;
        if let Some(site) = self
            .checks
            .coverage_sites
            .as_mut()
            .and_then(|s| s.statements.get_mut(&start))
        {
            site.flags |= 0x10;
        }
        Ok(body)
    }
    fn statement_kind(&mut self) -> Result<Stmt> {
        let orphan = match self.peek() {
            "else" => Some(DeclarationError::ElseWithoutIf),
            "finally" => Some(DeclarationError::FinallyWithoutTry),
            "catch" => Some(DeclarationError::CatchWithoutTry),
            _ => None,
        };
        if let Some(error) = orphan {
            // Like javac's `doRecover`, parse the rest and report this error after any nested
            // errors.
            let offset = self.words[self.pos].0;
            let error_end = self.syntax_error_end;
            let body = if self.take("catch") {
                self.catch_clause().map(|c| c.body)
            } else {
                self.pos += 1;
                self.arm()
            };
            let body = match body {
                Ok(body) => body,
                Err(err) if !self.recover_syntax_error() => return Err(err),
                Err(_) => {
                    self.skip_statement();
                    vec![]
                }
            };
            self.syntax_error_end = error_end;
            self.report_syntax_error(offset, error);
            return Ok(Stmt::Block(body, None));
        }
        if identifier(self.peek()) && self.words.get(self.pos + 1).is_some_and(|t| t.1 == ":") {
            let label = self.name()?;
            self.need(":")?;
            let loop_label = matches!(self.peek(), "for" | "while" | "do");
            return Ok(Stmt::Labeled(label, loop_label, self.arm()?));
        }
        if self.take("assert") {
            self.has_assertion = true;
            let start = self.words[self.pos - 1].0;
            let condition = self.condition()?;
            let detail = if self.take(":") {
                Some(self.expr(0)?)
            } else {
                None
            };
            let end = self.previous_end();
            if let Some(sites) = &mut self.checks.coverage_sites {
                sites.controls.insert(start, (start, end));
            }
            self.accept_semicolon()?;
            return Ok(Stmt::Assert(condition, detail));
        }
        if self.take(";") {
            return Ok(Stmt::Empty);
        }
        if self.take("synchronized") {
            self.need("(")?;
            let monitor = self.expr(0)?;
            self.need(")")?;
            let body = self.words[self.pos].0;
            let statements = self.block()?;
            let site = (body, self.words[self.pos - 1].0);
            return Ok(Stmt::Synchronized(monitor, statements, site));
        }
        if self.peek() == "{" {
            let body = self.block()?;
            return Ok(Stmt::Block(body, Some(self.words[self.pos - 1].0)));
        }
        let selector = self.words[self.pos].0;
        let constructor_types = if let Some(end) = self.type_arguments_end(self.pos)
            && matches!(self.words.get(end).map(|t| t.1), Some("super" | "this"))
            && self.words.get(end + 1).map(|t| t.1) == Some("(")
        {
            self.pos += 1;
            match self.invocation_types(TypeTarget::ConstructorInvocation) {
                Ok(types) => Some(Box::new(types)),
                // javac parses the rest as an expression statement.
                Err(_) if self.resuming() => None,
                Err(e) => return Err(e),
            }
        } else {
            None
        };
        if matches!(self.peek(), "super" | "this") && self.words[self.pos + 1].1 == "(" {
            let own = self.peek() == "this";
            self.pos += 1;
            let mut args = self.explicit_constructor_args(own, selector)?;
            args.constructor_types = constructor_types;
            self.accept_semicolon()?;
            return Ok(if own {
                Stmt::This(args)
            } else {
                Stmt::Super(None, args)
            });
        }
        if self.take("switch") {
            return Ok(Stmt::Switch(self.switch(false)?));
        }
        if self.peek() == "yield" && self.starts_yield_statement() {
            self.pos += 1;
            let start = self.words[self.pos].0;
            let value = if self.peek() == ";" {
                // Like javac, report the error and use an erroneous expression as the value.
                let offset = self.words[self.pos].0;
                self.declaration_errors
                    .push((offset, DeclarationError::ErroneousExpression));
                LocatedExpr {
                    expr: Expr::erroneous(offset),
                    offset: Some(offset),
                }
            } else {
                self.located_expr()?
            };
            let parenthesized = (self.last_group == Some((start, self.pos))).then_some(start);
            self.end_statement();
            return Ok(Stmt::Yield {
                value,
                parenthesized,
            });
        }
        if self.take("try") {
            let try_offset = self.words[self.pos - 1].0;
            let mut resources = vec![];
            let has_resource = self.take("(");
            if has_resource {
                loop {
                    let start = self.pos;
                    let resource_start = self.words[start].0;
                    let mut local = self.local_declaration(true)?;
                    if let Some(decl) = &mut local
                        && self.peek() == "["
                        && let Some(ty) = decl.ty.take()
                    {
                        let (dims, _) =
                            self.declared_dimensions(&mut decl.annotations, DimensionMode::Type)?;
                        decl.ty = Some(self.array_type(ty, dims, decl.name_offset));
                    }
                    if local.is_none() && matches!(self.peek(), ";" | ")") {
                        if self.pos == start {
                            self.declaration_errors
                                .push((self.words[start].0, DeclarationError::MissingExpression));
                        }
                    } else {
                        let docs = if local.is_some() {
                            let docs = self.save_doc_comments(None, self.words[self.pos].0);
                            if self.peek() != "=" && !self.peek().is_empty() {
                                // javac's `variableDeclaratorRest` reports the missing
                                // initializer at the token and leaves the resource without one.
                                let here = self.words[self.pos].0;
                                self.set_error_end(here);
                                self.report_syntax_error(
                                    here,
                                    DeclarationError::Expected(vec!["=".into()]),
                                );
                            }
                            docs
                        } else {
                            None
                        };
                        let init_start = self.words[self.pos].0;
                        let (init, offset) = match &local {
                            Some(_) if !self.take("=") && !self.peek().is_empty() => {
                                (Expr::erroneous(init_start), init_start)
                            }
                            Some(decl) if self.peek() == "{" => {
                                let any = Type::Object("java/lang/Object".into()).array_of(1);
                                let ty = decl.ty.clone().unwrap_or(any);
                                (self.initializer(&ty)?, init_start)
                            }
                            _ => self.operand(0, ExpressionMode::Assignment)?,
                        };
                        if let Some(decl) = local {
                            self.attach_doc_comments(docs, decl.name_offset);
                            let end = if self.peek() == ";" { self.pos + 1 } else { self.pos };
                            let pos = std::mem::replace(&mut self.pos, end);
                            self.cover_type(decl.type_offset, decl.name_offset);
                            self.cover_from(decl.name_offset, resource_start, 1);
                            self.pos = pos;
                            self.warnings
                                .scope(&decl.annotations, init_start..self.words[self.pos].0);
                            let offset = decl.name_offset;
                            resources.push((Some(decl), init, offset));
                        } else if matches!(init, Expr::Name(..) | Expr::Field(..))
                            && identifier(self.words[self.pos - 1].1)
                            || matches!(init, Expr::This(_) | Expr::EnclosingThis(..))
                        {
                            self.require_feature("var.in.try.with.resources", self.pos, 9);
                            resources.push((None, init, offset));
                        } else {
                            self.declaration_errors
                                .push((offset, DeclarationError::ResourceVariableExpected));
                        }
                    }
                    if !self.take(";") || self.peek() == ")" {
                        break;
                    }
                }
                if self.peek().is_empty() {
                    self.need(")")?;
                }
                self.accept(")");
            }
            let mut body_offset = self.words[self.pos].0;
            let body = self.block();
            if body.is_err()
                && !has_resource
                && let Some(&(offset, lookahead, DeclarationError::PrematureEof)) =
                    self.syntax_error.as_ref()
            {
                // javac goes on at the end of the file and finds no `catch` or `finally`.
                self.report_syntax_error_at(offset, lookahead, DeclarationError::PrematureEof);
                self.declaration_errors
                    .push((try_offset, DeclarationError::PlainTry));
            }
            let mut body = body?;
            let mut body_end = self.words[self.pos - 1].0;
            for (local, init, offset) in resources.into_iter().rev() {
                let site = ResourceSite {
                    variable: offset,
                    statement: try_offset,
                    body_end: self.words[self.pos - 1].0,
                };
                body = vec![Stmt::Resource(local.map(Box::new), init, body, site).into()];
                body_offset = try_offset;
                // javac positions the block it makes at the `try`.
                body_end = try_offset;
            }
            let mut catches = vec![];
            while self.take("catch") {
                catches.push(self.catch_clause()?);
            }
            if !catches.is_empty() {
                body = vec![Stmt::Try(body, catches, body_end).into()];
            } else if !has_resource && self.peek() != "finally" {
                self.declaration_errors
                    .push((try_offset, DeclarationError::PlainTry));
            }
            return if self.take("finally") {
                let start = self.words[self.pos].0;
                let cleanup = self.block()?;
                let site = FinallySite {
                    body: body_offset,
                    body_end,
                    start,
                    end: self.words[self.pos - 1].0,
                };
                Ok(Stmt::Finally(body, cleanup, site))
            } else {
                Ok(Stmt::Block(body, None))
            };
        }
        if self.take("throw") {
            let exception = self.expr(0)?;
            self.accept_semicolon()?;
            return Ok(Stmt::Throw(exception));
        }
        if self.take("for") {
            self.need("(")?;
            let mut scoped = vec![];
            let start = self.words[self.pos].0;
            if let Some(local) = self.local_declaration(false)? {
                let declaration = self.local_declarations(local, true, start)?;
                if matches!(declaration, Stmt::ForEach(..)) {
                    return Ok(declaration);
                }
                scoped.push(declaration.into());
            } else if self.peek() != ";" {
                scoped.extend(self.statement_expressions()?);
            }
            self.need(";")?;
            let (condition, condition_offset) = if self.peek() == ";" {
                (None, 0)
            } else {
                let start = self.words[self.pos].0;
                let mut offset = start;
                let condition = self.expr_at(0, &mut offset)?.as_condition(offset);
                if self.last_group == Some((start, self.pos)) {
                    offset = start;
                }
                (Some(condition), offset)
            };
            self.need(";")?;
            let updates = if self.peek() == ")" {
                vec![]
            } else {
                self.statement_expressions()?
            };
            self.need(")")?;
            let site = LoopSite {
                body: self.words[self.pos].0,
                condition: condition_offset,
            };
            let lp = Stmt::Loop(condition, self.flow_arm()?, updates, site);
            scoped.push(lp.into());
            return Ok(Stmt::For(scoped));
        }
        if self.take("do") {
            let body = self.flow_arm()?;
            self.need("while")?;
            let condition_offset = self.words[self.pos].0;
            let condition = if self.accept("(") {
                let condition = self.condition()?;
                self.need(")")?;
                condition
            } else {
                let condition = self.unopened_condition()?;
                self.accept(")");
                condition
            };
            self.accept_semicolon()?;
            return Ok(Stmt::DoWhile(body, condition, condition_offset));
        }
        if matches!(self.peek(), "if" | "while") {
            let is_loop = self.peek() == "while";
            let keyword = self.words[self.pos].0;
            self.pos += 1;
            let condition_offset = self.words[self.pos].0;
            let opened = self.accept("(");
            if opened && !is_loop {
                self.note_group(condition_offset, keyword);
            }
            let condition = match opened {
                true => self.condition()?,
                false => self.unopened_condition()?,
            };
            let closed = self.take(")");
            if !closed && !opened {
                self.missing(&[")"]);
            } else if !closed {
                self.report_syntax_error(self.previous_end(), DeclarationError::ConditionEnd);
            }
            let body_offset = self.words[self.pos].0;
            let empty = self.peek() == ";";
            let yes = match self.flow_arm() {
                Ok(body) => body,
                Err(_) if !closed && self.recover_syntax_error() => {
                    self.skip_to_statement();
                    vec![]
                }
                Err(error) => return Err(error),
            };
            if is_loop {
                let site = LoopSite {
                    body: body_offset,
                    condition: condition_offset,
                };
                return Ok(Stmt::Loop(Some(condition), yes, vec![], site));
            }
            if empty && self.peek() != "else" {
                self.warnings.events.push(crate::lint::Warning {
                    offset: body_offset,
                    kind: crate::lint::WarningKind::EmptyIf,
                });
            }
            let has_else = self.take("else");
            let no = if has_else { self.flow_arm()? } else { vec![] };
            return Ok(Stmt::If(condition, yes, no, has_else));
        }
        if matches!(self.peek(), "continue" | "break") {
            let is_break = self.peek() == "break";
            self.pos += 1;
            // javac takes a label only from an identifier, then `accept(SEMI)`.
            let label = if identifier(self.peek()) || matches!(self.peek(), "_" | "assert" | "enum")
            {
                Some(self.name()?)
            } else {
                None
            };
            if self.peek().is_empty() {
                self.need(";")?;
            }
            self.end_statement();
            return Ok(if is_break {
                Stmt::Break(label)
            } else {
                Stmt::Continue(label)
            });
        }
        if self.take("return") {
            let start = self.words[self.pos].0;
            let value = if self.peek() == ";" {
                None
            } else {
                Some(self.located_expr()?)
            };
            let parenthesized = (self.last_group == Some((start, self.pos))).then_some(start);
            self.end_statement();
            return Ok(Stmt::Return {
                value,
                parenthesized,
            });
        }
        if self.peek() == "void" && identifier(self.words[self.pos + 1].1) {
            // javac parses `void` as an erroneous expression, then as the type of a local
            // variable declaration.
            let at = self.words[self.pos].0;
            self.set_error_end(at);
            self.report_syntax_error(at, DeclarationError::MissingExpression);
            self.pos += 1;
            loop {
                self.pos += 1;
                while self.peek() == "[" && self.words[self.pos + 1].1 == "]" {
                    self.pos += 2;
                }
                if self.take("=") {
                    self.located_expr()?;
                }
                if !(self.peek() == "," && identifier(self.words[self.pos + 1].1)) {
                    break;
                }
                self.pos += 1;
            }
            self.end_statement();
            return Ok(Stmt::Eval(Expr::erroneous(at)));
        }
        if let Some((tree, end)) = self.generic_type_statement() {
            self.pos = end;
            self.declaration_errors
                .push((tree, DeclarationError::NotStatement(self.words[end].0)));
            self.end_statement();
            return Ok(Stmt::Eval(Expr::erroneous(tree)));
        }
        let start = self.pos;
        let stmt = match self.local_declaration(false) {
            Ok(Some(local)) => self.local_declarations(local, false, self.words[start].0)?,
            Ok(None) => self.parse_statement_expression()?,
            Err(_)
                if self.recover_primitive_type_statement(start)
                    || self.recover_reference_type_statement(start) =>
            {
                return Ok(Stmt::Eval(Expr::erroneous(self.words[start].0)));
            }
            Err(err) => return Err(err),
        };
        self.end_statement();
        Ok(stmt)
    }
    fn recover_primitive_type_statement(&mut self, start: usize) -> bool {
        if !primitive_keyword(self.words[start].1)
            || !matches!(&self.syntax_error, Some((_, _, DeclarationError::Expected(tokens))) if tokens == &["<identifier>"])
        {
            return false;
        }
        let Some(end) = self.skip_type(start) else {
            return false;
        };
        let bracket = self.after_annotations(end);
        let unclosed = self.words[bracket].1 == "[" && self.pos == bracket + 1;
        if self.pos != end && !unclosed {
            return false;
        }
        self.syntax_error = None;
        let first = self.after_annotations(start + 1);
        let site = if self.words[first].1 == "[" {
            first
        } else {
            start
        };
        self.declaration_errors.push((
            self.words[site].0,
            DeclarationError::NotStatement(self.words[self.pos].0),
        ));
        if unclosed {
            self.skip_to_statement();
        } else {
            self.end_statement();
        }
        true
    }
    /// javac's `blockStatement` takes a type without a declarator name after it as an
    /// expression statement, which is not a statement. javac's log drops that error at the
    /// position of an earlier one inside the type.
    fn recover_reference_type_statement(&mut self, start: usize) -> bool {
        let here = self.words[self.pos].0;
        if !identifier(self.words[start].1) || self.peek().is_empty() {
            return false;
        }
        let name_end = self.end_of_name_at(start);
        // javac's `typeArguments` leaves an illegal argument for `blockStatement` to skip.
        let type_arguments = self.words[name_end].1 == "<"
            && matches!(&self.syntax_error, Some((_, lookahead, error))
            if *lookahead == here && match error {
                DeclarationError::IllegalStartOfType => true,
                DeclarationError::Expected(tokens) => tokens == &[">", ","],
                _ => false,
            });
        if !type_arguments
            && !matches!(&self.syntax_error, Some((_, lookahead, DeclarationError::Expected(tokens)))
                if tokens == &["<identifier>"] && *lookahead == here)
        {
            return false;
        }
        if type_arguments {
            let error = self.syntax_error.as_ref().map_or(here, |e| e.0);
            self.recover_syntax_error();
            // `a<b[]` continues as an array type at `[`.
            let bracket = self.words.binary_search_by_key(&error, |w| w.0).ok();
            let tree =
                if bracket.is_some_and(|i| self.words[i].1 == "[" && self.words[i + 1].1 == "]") {
                    error
                } else {
                    self.words[name_end].0
                };
            if !self.declaration_errors.iter().any(|e| e.0 == tree) {
                self.declaration_errors
                    .push((tree, DeclarationError::NotStatement(here)));
            }
        } else {
            self.syntax_error = None;
            // An annotated array type starts at its first annotation.
            let annotated = (start..self.pos).find(|&i| {
                self.words[i].1 == "@" && self.words[self.after_annotations(i)].1 == "["
            });
            let tree = match annotated {
                Some(i) if self.type_tree_position(start, self.pos, true) > self.words[i].0 => {
                    self.words[i].0
                }
                _ => self.type_tree_position(start, self.pos, true),
            };
            // An array type after an error in its type arguments is at the `[`.
            let error_at = |offset: usize| self.declaration_errors.iter().any(|e| e.0 == offset);
            let array_error =
                (start..self.pos).any(|i| self.words[i].1 == "[" && error_at(self.words[i].0));
            if !error_at(tree) && !array_error {
                self.declaration_errors
                    .push((tree, DeclarationError::NotStatement(here)));
            }
        }
        self.end_statement();
        true
    }
    fn starts_yield_statement(&self) -> bool {
        if !self.allow_yield_statement {
            return false;
        }
        // javac 21.0.3 added the primitive types, 23 the type arguments and 24 `_`.
        let javac = self.source.compiler_release;
        let primitives = self.source.javac_21_0_3();
        let tail = &self.words[self.pos + 1..];
        let next = tail[0].1;
        match next {
            "(" => {
                // `<` and `>` that are tokens of their own in javac.
                let single = |i: usize| {
                    let (offset, token) = tail[i];
                    tail[i - 1] != (offset - 1, token)
                        && tail.get(i + 1) != Some(&(offset + 1, token))
                };
                let mut depth = 0;
                let mut comma = false;
                let mut type_arguments = false;
                for (i, (_, token)) in tail.iter().enumerate() {
                    match *token {
                        "" => break,
                        "(" => depth += 1,
                        ")" => {
                            depth -= 1;
                            if depth == 0 {
                                return (!comma && i != 1)
                                    || tail.get(i + 1).is_some_and(|t| t.1 == "->");
                            }
                        }
                        "," if depth == 1 && !type_arguments => comma = true,
                        "<" if javac >= 23 && single(i) => type_arguments = true,
                        ">" if single(i) => type_arguments = false,
                        _ => {}
                    }
                }
                !comma
            }
            "++" | "--" => tail.get(1).is_none_or(|t| t.1 != ";"),
            ";" | "+" | "-" | "!" | "~" | "new" | "switch" | "this" | "super" | "true"
            | "false" | "null" => true,
            "_" => javac >= 24,
            _ => {
                identifier(next)
                    || primitives && primitive_keyword(next)
                    || numbers::is_literal(next)
                    || next.starts_with(['"', char::from(39)])
            }
        }
    }

    pub(super) fn class_literal_suffix(&self, mut i: usize) -> bool {
        while matches!(self.words.get(i..), Some([(_, "["), (_, "]"), ..])) {
            i += 2;
        }
        matches!(self.words.get(i..), Some([(_, "."), (_, "class"), ..]))
    }

    fn local_declaration_start(&self) -> bool {
        let end = self.annotated_name_end(self.end_of_name());
        if self.class_literal_suffix(end) {
            return false;
        }
        let after = &self.words[end..];
        // javac's `term(EXPR | TYPE)` reads `int[]::new` as an expression.
        let mut brackets = after;
        while let [(_, "["), (_, "]"), rest @ ..] = brackets {
            brackets = rest;
        }
        if matches!(brackets, [(_, "::"), ..]) {
            return false;
        }
        if after[0].1 == "@" && self.annotated_index(end) {
            return false;
        }
        matches!(
            self.peek(),
            "int" | "byte" | "short" | "char" | "boolean" | "long" | "double" | "float"
        ) || identifier(self.peek())
            && (matches!(after, [(_, "["), (_, "]"), ..] | [(_, "@"), ..])
                || matches!(after, [(at, "<"), (next, second), ..] if !(*second == "<" && *next == at + 1))
                || after[0].1 == "_"
                || identifier(after[0].1))
    }
    /// A parameterized type that javac's `term(EXPR | TYPE)` parses as a statement without a
    /// declarator name after it: its tree position and end.
    fn generic_type_statement(&self) -> Option<(usize, usize)> {
        let word = |i: usize| self.words.get(i).map_or("", |w| w.1);
        if !identifier(self.peek()) {
            return None;
        }
        let name_end = self.end_of_name();
        let mut tree = None;
        let mut i = name_end;
        while let Some(after) = self.type_arguments_end(i) {
            tree = Some(self.words[i].0);
            i = after;
            while word(i) == "." && identifier(word(i + 1)) {
                tree = Some(self.words[i].0);
                i += 2;
            }
        }
        let tree = tree?;
        let (type_end, end) = self.type_expression_end(name_end);
        if type_end != i || identifier(word(end)) || matches!(word(end), "_" | "." | "@") {
            return None;
        }
        Some((
            if end > type_end {
                self.words[type_end].0
            } else {
                tree
            },
            end,
        ))
    }
    /// End of a qualified name with type annotations (`a.@A B.C`) starting at `i`.
    pub(super) fn annotated_name_end(&self, mut i: usize) -> usize {
        let word = |i: usize| self.words.get(i).map_or("", |w| w.1);
        while word(i) == "." && word(i + 1) == "@" {
            let mut j = self.after_annotations(i + 1);
            if !identifier(word(j)) {
                return i;
            }
            j += 1;
            while word(j) == "." && identifier(word(j + 1)) {
                j += 2;
            }
            i = j;
        }
        i
    }
    pub(super) fn annotated_index(&self, start: usize) -> bool {
        matches!(self.words.get(self.after_annotations(start)..), Some([(_, "["), (_, next), ..]) if *next != "]")
    }
    /// First word after the annotations starting at `i`.
    pub(in crate::syntax) fn after_annotations(&self, mut i: usize) -> usize {
        let word = |i: usize| self.words.get(i).map_or("", |w| w.1);
        while word(i) == "@" && word(i + 1) != "interface" {
            i += 2;
            while word(i) == "." && identifier(word(i + 1)) {
                i += 2;
            }
            if word(i) == "(" {
                let mut depth = 0usize;
                while !word(i).is_empty() {
                    match word(i) {
                        "(" => depth += 1,
                        ")" => depth -= 1,
                        _ => {}
                    }
                    i += 1;
                    if depth == 0 {
                        break;
                    }
                }
            }
        }
        i
    }
    fn local_declaration(&mut self, resource: bool) -> Result<Option<LocalDecl>> {
        let anchor = self.annotation_anchor.map(|_| self.words[self.pos].0);
        self.with_annotation_anchor(anchor, |p| {
            let mut annotations = p.annotations()?;
            let readonly = p.take("final");
            if readonly {
                p.extend_annotations(&mut annotations)?;
            }
            p.local_after_modifiers(annotations, readonly, resource)
        })
    }
    fn local_after_modifiers(
        &mut self,
        annotations: Vec<Annotation>,
        readonly: bool,
        resource: bool,
    ) -> Result<Option<LocalDecl>> {
        let issues = self.checks.enter_issues.len();
        let local = self.local_variable(annotations, readonly, resource)?;
        if let Some(decl) = &local
            && let Some(modifiers) = self.local_issues
        {
            self.local_variable_issues(modifiers, issues, decl.type_offset, decl.name_offset);
        }
        Ok(local)
    }
    /// javac attributes a variable declaration in a body when it reaches it, the type before the
    /// modifiers, after the `TypeAnnotate` scan of the member.
    pub(crate) fn local_variable_issues(
        &mut self,
        modifiers: usize,
        type_issues: usize,
        type_offset: usize,
        name_offset: usize,
    ) {
        if self.annotation_anchor.is_some() {
            for (i, issue) in self
                .checks
                .enter_issues
                .iter_mut()
                .enumerate()
                .skip(modifiers)
            {
                if issue.phase == missing::Phase::Body && issue.is_annotation() {
                    issue.anchor = Some(if i < type_issues {
                        name_offset - 1
                    } else {
                        type_offset
                    });
                }
            }
        }
        self.issues_first(modifiers, type_issues);
    }
    /// Anchors the body annotation issues from `start` on, see `EnterIssue::anchor`.
    pub(super) fn anchor_issues(&mut self, start: usize, anchor: Option<usize>) {
        if let Some(anchor) = anchor {
            for issue in self.checks.enter_issues.iter_mut().skip(start) {
                if issue.phase == missing::Phase::Body && issue.is_annotation() {
                    issue.anchor = Some(anchor);
                }
            }
        }
    }
    fn local_variable(
        &mut self,
        mut annotations: Vec<Annotation>,
        readonly: bool,
        resource: bool,
    ) -> Result<Option<LocalDecl>> {
        let type_start = self.words[self.pos].0;
        let type_token = self.pos;
        let issues = self.checks.enter_issues.len();
        let warnings = self.checks.parse_warnings.len();
        let var = self.release >= 10 && self.peek() == "var";
        let ty = if var
            && self
                .words
                .get(self.pos + 1)
                .is_some_and(|t| identifier(t.1) || t.1 == "_")
        {
            self.pos += 1;
            None
        } else if var
            && matches!(self.words[self.pos + 1].1, "[" | "@")
            && (!annotations.is_empty() || readonly || self.local_declaration_start())
        {
            let var = self.pos;
            self.pos += 1;
            self.var_dimensions(var, &mut annotations)?;
            None
        } else if (!annotations.is_empty() || readonly) && self.take_void_parameter(type_start) {
            // In type-only mode javac defers rejection of void to Check.
            Some(Type::Object("java/lang/Object".into()))
        } else if !annotations.is_empty() || readonly || self.local_declaration_start() {
            self.restricted_names = RestrictedNames::Name;
            let ty = self.locate_type_arguments(None, |p| {
                if annotations.is_empty() && !readonly {
                    p.declared_value_type(&mut annotations, true, None, DimensionMode::ExprOrType)
                } else {
                    p.declared_type(&mut annotations, TypeTarget::Declared)
                }
            });
            self.restricted_names = RestrictedNames::Tree;
            Some(ty?)
        } else {
            return Ok(None);
        };
        if let Some(ty) = &ty {
            self.scoping_annotations(type_token, ty, &mut annotations, true)?;
        }
        if resource && matches!(self.peek(), ";" | ")") {
            self.expected_after_token(DeclarationError::MissingIdentifier);
            return Ok(None);
        }
        // javac attributes a local variable's type before its modifiers.
        let modifier_issues = annotations
            .iter()
            .filter_map(|a| a.offset)
            .min()
            .filter(|&first| first < type_start)
            .map_or(issues, |first| {
                issues
                    - self.checks.enter_issues[..issues]
                        .iter()
                        .rev()
                        .take_while(|i| i.offset >= first)
                        .count()
            });
        self.local_issues = Some(modifier_issues);
        let modified = !resource && (readonly || !annotations.is_empty());
        if modified && ty.is_some() && self.peek() == "." && !identifier(self.words[self.pos + 1].1)
        {
            // javac's `term3` in type mode takes the `.` before looking for the name.
            self.pos += 1;
        }
        let name = match self.binding_name() {
            Ok(name) => name,
            // With modifiers javac declares a variable and continues after `ident()`.
            Err(_) if modified && !self.peek().is_empty() && self.recover_syntax_error() => {
                error_name(self.pos)
            }
            Err(err) => return Err(err),
        };
        let name_offset = self.words[self.pos - 1].0;
        if let Some(first) = annotations.iter().filter_map(|a| a.offset).min()
            && first < type_start
        {
            let mut ty = Deferral::new(type_start..name_offset, first, 0);
            ty.in_body = true;
            let mut modifiers = Deferral::new(first..type_start, first, 1);
            modifiers.in_body = true;
            self.warnings.deferred_type_uses.extend([ty, modifiers]);
        }
        // javac warns about these type names at the local variable's name.
        for (offset, warning) in &mut self.checks.parse_warnings[warnings..] {
            if *offset == type_start
                && matches!(warning, crate::lint::ParseWarning::RestrictedType(_))
            {
                *offset = name_offset;
            }
        }
        self.warnings
            .scope(&annotations, type_start..self.words[self.pos].0);
        // Attr gives a `var` for-each variable a synthetic type tree before its annotations.
        let typed = ty.is_some() || self.peek() == ":";
        self.variable_annotations(&annotations, &name, "LOCAL_VARIABLE", typed);
        let erroneous_type = !resource && self.recover_local_type(type_token, modifier_issues);
        let identity_span = (self.warnings.check_identity
            && ty
                .as_ref()
                .is_none_or(crate::lint::identity::may_require_identity))
        .then(|| {
            let offset = if ty.is_some() {
                self.type_tree_position(type_token, self.pos - 1, true)
            } else {
                type_start
            };
            offset..self.words[self.pos].0
        });
        Ok(Some(LocalDecl {
            type_offset: type_start,
            identity_span,
            erroneous_type,
            name_in_initializer: false,
            name_offset,
            annotations,
            name,
            ty: if erroneous_type {
                Some(Type::Object("java/lang/Object".into()))
            } else {
                ty
            },
            readonly,
        }))
    }
    pub(in crate::syntax) fn recover_local_type(&mut self, type_token: usize, first_issue: usize) -> bool {
        if self.checks.enter_issues.len() == first_issue {
            return false;
        }
        // Any missing type up to the variable's name, type arguments included.
        let end = self.words[self.end_of_name_at(type_token)]
            .0
            .max(self.words[self.pos - 1].0);
        let mut erroneous = false;
        for issue in &mut self.checks.enter_issues[first_issue..] {
            erroneous |= issue.recover_local_type(end);
        }
        erroneous
    }
    /// Dimensions on a `var` local. javac rejects them only when they lack type annotations.
    fn var_dimensions(&mut self, var: usize, annotations: &mut Vec<Annotation>) -> Result<()> {
        let before = annotations.len();
        self.declared_dimensions(annotations, DimensionMode::Type)?;
        if annotations.len() == before {
            self.var_type_error(var, RestrictedUse::Array);
        }
        Ok(())
    }
    fn local_declarations(
        &mut self,
        base: LocalDecl,
        for_loop: bool,
        start: usize,
    ) -> Result<Stmt> {
        let mut locals = Vec::with_capacity(1);
        self.cover_type(base.type_offset, base.name_offset);
        if !for_loop {
            self.local_type_doc_comments(start, base.name_offset);
        }
        let mut local = base.clone();
        let local_issues = self.local_issues.take();
        let var = base.ty.is_none().then(|| {
            self.words
                .partition_point(|&(offset, _)| offset < base.name_offset)
                - 1
        });
        loop {
            if matches!(self.peek(), "[" | "@") {
                if let Some(ty) = local.ty.take() {
                    let site = self.words[self.pos - 1].0;
                    let dimension_issues = self.checks.enter_issues.len();
                    let mode = if locals.is_empty() {
                        DimensionMode::Type
                    } else {
                        DimensionMode::LaterDeclarator
                    };
                    let anchor = self.annotation_anchor.map(|_| local.type_offset);
                    let (dims, _) = self.with_annotation_anchor(anchor, |p| {
                        p.declared_dimensions(&mut local.annotations, mode)
                    })?;
                    self.anchor_issues(dimension_issues, anchor);
                    if let Some(start) = local_issues.filter(|_| locals.is_empty()) {
                        self.issues_first(start, dimension_issues);
                    }
                    local.ty = Some(self.array_type(ty, dims, site));
                } else {
                    self.var_dimensions(var.unwrap(), &mut local.annotations)?;
                }
            }
            let docs = self.save_doc_comments(None, self.words[self.pos].0);
            self.anchor_variable_groups(&local.annotations, local.name_offset);
            if for_loop && locals.is_empty() && self.take(":") {
                self.attach_doc_comments(docs, local.name_offset);
                let declared = self.checks.enter_issues.len();
                let start = self.words[self.pos].0;
                let iterable = self.located_expr()?;
                self.need(")")?;
                // javac's `visitForeachLoop` attributes the expression before the variable.
                let anchor = self.words[self.pos - 1].0;
                for issue in &mut self.checks.enter_issues[..declared] {
                    if issue.phase == missing::Phase::Body
                        && issue.anchor.is_none()
                        && (local.type_offset..local.name_offset).contains(&issue.offset)
                    {
                        issue.anchor = Some(anchor);
                    }
                }
                let body = self.arm()?;
                let last = self.words[self.pos - 1].0;
                let body_end = match body.first() {
                    None => last,
                    Some(stmt) => match &stmt.kind {
                        Stmt::Block(..)
                        | Stmt::Synchronized(..)
                        | Stmt::Switch(_)
                        | Stmt::Finally(..) => last,
                        _ => stmt.offset.unwrap_or(last),
                    },
                };
                let site = ForEachSite {
                    iterable: start,
                    body_end,
                };
                return Ok(Stmt::ForEach(local.into(), iterable, body, site));
            }
            let begin = self.words[self.pos].0;
            if self.peek() != "="
                && is_unnamed_name(&local.name)
                && self.release >= self.source.compiler_release.min(22)
            {
                self.report_syntax_error(
                    self.words[self.pos].0,
                    DeclarationError::MissingUnnamedInitializer,
                );
            }
            let anchor = if locals.is_empty() {
                start
            } else {
                local.name_offset
            };
            let init_issues = self.checks.enter_issues.len();
            let init =
                self.with_annotation_scan(Some(anchor), |p| p.local_initializer(&mut local))?;
            // Attr skips a method reference whose target type is erroneous.
            if local.erroneous_type
                && init.as_ref().is_some_and(|i| {
                    matches!(
                        i.expr,
                        Expr::ArrayConstructor(..) | Expr::MethodReference(..)
                    )
                })
            {
                let mut index = 0;
                self.checks.enter_issues.retain(|issue| {
                    index += 1;
                    index <= init_issues || issue.phase != missing::Phase::Body
                });
            }
            self.attach_doc_comments(docs, local.name_offset);
            if let Some(span) = &mut local.identity_span {
                span.end = self.words[self.pos].0;
            }
            if local.ty.is_none() {
                if locals.is_empty() && self.peek() != "," {
                    if for_loop {
                        self.cover_from(local.name_offset, start, 1);
                    }
                    self.warnings
                        .scope(&local.annotations, begin..self.words[self.pos].0);
                    return Ok(Stmt::Local(local.into(), init));
                }
                if let Some(var) = var.filter(|_| locals.is_empty()) {
                    self.var_type_error(var, RestrictedUse::Compound);
                }
            }
            self.warnings
                .scope(&local.annotations, begin..self.words[self.pos].0);
            let end = self.previous_end();
            if let Some(sites) = self.checks.coverage_sites.as_mut() {
                let (pos, token) = self.words[self.pos];
                // The last declarator of a `for` ends without its semicolon.
                let end = if for_loop && token != "," { end } else { pos + token.len() };
                sites
                    .statements
                    .insert(local.name_offset, unicode::CoverageSite { start, end, flags: 1 });
            }
            locals.push(Stmt::Local(local.into(), init).into());
            if !self.take(",") {
                return Ok(Stmt::Locals(locals));
            }
            self.copy_type_arguments(base.name_offset, self.words[self.pos].0);
            let name_offset = self.words[self.pos].0;
            let name = match self.binding_name() {
                Ok(name) => name,
                // javac's `ident()` reports the name and the declarator goes on.
                Err(_) if self.recover_syntax_error() => error_name(self.pos),
                Err(error) => return Err(error),
            };
            local = LocalDecl {
                name_offset,
                name,
                ..base.clone()
            };
        }
    }
    fn local_initializer(&mut self, local: &mut LocalDecl) -> Result<Option<LocatedExpr>> {
        if !self.take("=") {
            return Ok(None);
        }
        if let Some(ty) = &local.ty {
            self.local_initializers
                .push((std::mem::take(&mut local.name), false));
            let value = if local.erroneous_type && self.peek() == "{" {
                self.located_initializer(&ty.clone().array_of(1))
            } else {
                self.located_initializer(ty)
            };
            (local.name, local.name_in_initializer) = self.local_initializers.pop().unwrap();
            value.map(Some)
        } else if self.peek() == "{" {
            let any = Type::Object("java/lang/Object".into()).array_of(1);
            self.located_initializer(&any).map(Some)
        } else {
            self.located_expr().map(Some)
        }
    }

    pub(super) fn located_initializer(&mut self, ty: &Type) -> Result<LocatedExpr> {
        if self.peek() == "{" {
            let offset = Some(self.words[self.pos].0);
            Ok(LocatedExpr {
                expr: self.initializer(ty)?,
                offset,
            })
        } else {
            self.located_expr()
        }
    }
    fn initializer(&mut self, ty: &Type) -> Result<Expr> {
        if self.peek() == "{" {
            self.array_initializer(ty.clone(), vec![], self.words[self.pos].0, false)
        } else {
            self.expr(0)
        }
    }
    fn condition(&mut self) -> Result<Expr> {
        let mut at = 0;
        let start = self.words[self.pos - 1].0;
        let condition = self.expr_at(0, &mut at)?;
        self.cover_control(&condition, at, start);
        Ok(condition.as_condition(at))
    }
    /// A condition after a missing `(`. javac reads an operator after the expression it misses.
    fn unopened_condition(&mut self) -> Result<Expr> {
        let first = self.pos;
        match self.condition() {
            Err(_) if self.pos == first && self.recover_syntax_error() => {}
            condition => return condition,
        }
        let start = self.words[first].0;
        if matches!(self.peek(), "=" | "==" | "!=" | "<" | ">" | "<=" | ">=" | "&&" | "||" | "*" | "/" | "%" | "&" | "|" | "^") {
            self.pos += 1;
            self.expr(0)?;
        }
        Ok(Expr::erroneous(start))
    }
    fn statement_expressions(&mut self) -> Result<Vec<Statement>> {
        let mut exprs = vec![];
        loop {
            let pos = self.words[self.pos].0;
            let update = self.parse_statement_expression()?;
            self.cover_statement(pos, &update, 1);
            exprs.push(update.at(pos));
            if !self.take(",") {
                return Ok(exprs);
            }
        }
    }
    /// javac's `accept(SEMI)`, which cannot recover at the end of input.
    fn accept_semicolon(&mut self) -> Result<()> {
        if self.peek().is_empty() {
            return self.need(";");
        }
        self.end_statement();
        Ok(())
    }
    pub(in crate::syntax) fn end_statement(&mut self) {
        if !self.take(";") {
            let here = self.words[self.pos].0;
            self.set_error_end(here);
            let error = self.missing_semicolon();
            self.report_syntax_error_at(self.previous_end(), here, error);
        }
    }
    /// javac's `accept(SEMI)` reports a premature EOF instead of the missing token.
    fn missing_semicolon(&self) -> DeclarationError {
        if self.peek().is_empty() {
            DeclarationError::PrematureEof
        } else {
            DeclarationError::MissingSemicolon
        }
    }

    /// Whether the statement from `first` is `a.b.` with a missing name.
    fn unfinished_selection(&self, first: usize) -> bool {
        self.pos > first + 1
            && matches!(self.peek(), ";" | "}")
            && self.words[self.pos - 1].1 == "."
            && self.words[first..self.pos]
                .iter()
                .all(|w| w.1 == "." || w.1 == "this" || identifier(w.1))
            && matches!(&self.syntax_error, Some((_, _, DeclarationError::Expected(tokens))) if tokens == &["<identifier>"])
    }

    fn parse_statement_expression(&mut self) -> Result<Stmt> {
        let start = self.words[self.pos].0;
        let mut offset = start;
        let enclosing = self.statement_start.replace(start);
        let first = self.pos;
        let expr = self.expr_at(0, &mut offset);
        self.statement_start = enclosing;
        if expr.is_err() && self.unfinished_selection(first) {
            let dot = self.words[self.pos - 1].0;
            self.recover_syntax_error();
            self.declaration_errors.push((
                dot,
                DeclarationError::NotStatement(self.words[self.pos].0),
            ));
            return Ok(Stmt::Eval(Expr::erroneous(dot)));
        }
        let expr = expr?;
        let grouped = self.last_group == Some((start, self.pos));
        if grouped || !expr.statement_expression() {
            self.declaration_errors.push((
                if grouped { start } else { offset },
                DeclarationError::NotStatement(self.words[self.pos].0),
            ));
            return Ok(Stmt::Eval(Expr::erroneous(offset)));
        }
        Ok(match expr {
            Expr::Assign(lhs, rhs, _) => Stmt::Assign(*lhs, *rhs),
            Expr::ConstructorInvocation(ConstructorReceiver::Super(base), args) => {
                Stmt::Super(base.map(|e| *e), *args)
            }
            Expr::ConstructorInvocation(ConstructorReceiver::This, args) => Stmt::This(*args),
            other => Stmt::Eval(other),
        })
    }
    /// javac's `accept` for a list's closing token.
    pub(super) fn missing_list_separator(&mut self, expected: &[&str]) -> Result<()> {
        if self.peek().is_empty() {
            return Err(self.expected(expected));
        }
        let here = self.words[self.pos].0;
        self.set_error_end(here);
        let error = DeclarationError::Expected(expected.iter().map(|t| t.to_string()).collect());
        self.report_syntax_error_at(self.previous_end(), here, error);
        Ok(())
    }
}
