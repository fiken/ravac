//! Expressions: operators, primaries, lambdas and invocation arguments.

use super::*;

/// javac's `LAX_IDENTIFIER`.
fn lax_identifier(word: &str) -> bool {
    identifier(word) || matches!(word, "assert" | "enum")
}

/// Whether javac's `analyzeParens` takes `(name)` before `next` as a cast.
fn cast_operand_start(next: &str) -> bool {
    lax_identifier(next)
        || primitive_keyword(next)
        || matches!(
            next,
            "(" | "new" | "switch" | "this" | "super" | "null" | "true" | "false" | "!" | "~"
        )
        || next.starts_with(['"', '\''])
        || numbers::is_literal(next)
}

impl<'a> Parser<'a> {
    pub(in crate::syntax) fn array_initializer(
        &mut self,
        ty: Type,
        annotations: Vec<Annotation>,
        offset: usize,
        explicit: bool,
    ) -> Result<Expr> {
        // javac reports a non-array type during attribution.
        let element = match &ty {
            Type::Array(element, _) => (**element).clone(),
            other => other.clone(),
        };
        self.need("{")?;
        self.skip_empty_list_comma(&["}"]);
        let mut values = vec![];
        let mut starts = vec![];
        while !self.take("}") {
            let mut at = self.words[self.pos].0;
            let value = if self.peek() == "{" {
                self.array_initializer(element.clone(), vec![], at, false)?
            } else {
                self.expr_at(0, &mut at)?
            };
            starts.push(at);
            values.push(value);
            if self.take("}") {
                break;
            }
            if !self.take(",") {
                self.missing_list_separator(&["}"])?;
                break;
            }
        }
        starts.push(self.words[self.pos - 1].0);
        if matches!(ty, Type::Array(..)) && self.imports.generic_array(&ty) {
            self.invalid_type_use(offset, DeclarationError::GenericArray);
        }
        Ok(Expr::ArrayInit(
            ty,
            values.into(),
            annotations.into(),
            offset,
            explicit,
            starts.into(),
        ))
    }
    pub(super) fn explicit_constructor_args(
        &mut self,
        own: bool,
        selector: usize,
    ) -> Result<InvocationArgs> {
        if let Some(record) = &mut self.record_constructor
            && record.class_depth == self.class_order.len()
            && record.lambda_depth == self.lambda_names.len()
        {
            record.first_is_this.get_or_insert(own);
        }
        let mut args = self.args(self.words[self.pos].0)?;
        args.explicit_selector = Some(selector);
        Ok(args)
    }

    pub(in crate::syntax) fn args(&mut self, offset: usize) -> Result<InvocationArgs> {
        Ok(self.arguments_with_site(offset, None)?.0)
    }
    pub(in crate::syntax) fn arguments_with_site(
        &mut self,
        offset: usize,
        receiver: Option<usize>,
    ) -> Result<(InvocationArgs, Option<usize>, usize)> {
        let mut eager = receiver.unwrap_or_else(|| self.anonymous_count());
        self.need("(")?;
        let mut first = None;
        let (mut args, mut positions) = self.argument_pool.pop().unwrap_or_default();
        let mut last = offset;
        if !self.take(")") {
            loop {
                let start = self.words[self.pos].0;
                let before = self.anonymous_count();
                let arg = self.expr_at(0, &mut last)?;
                if let AnonymousOrder::Collect(order) = &mut self.anonymous_order
                    && order.len() > before
                {
                    // ArgumentAttr enters standalone arguments first, then
                    // the receiver, then the deferred arguments in order.
                    let deferred = self.last_group == Some((start, self.pos))
                        || arg.uses_diamond()
                        || matches!(
                            arg,
                            Expr::Call(_, _, _, None, _)
                                | Expr::Lambda(_)
                                | Expr::MethodReference(..)
                                | Expr::Conditional(..)
                                | Expr::Switch(_)
                        );
                    if !deferred {
                        let count = order.len() - before;
                        order[eager..].rotate_right(count);
                        eager += count;
                    }
                }
                args.push(arg);
                positions.push(last);
                if self.last_group == Some((start, self.pos)) {
                    self.checks.grouped_arguments.insert(last, start);
                    last = start;
                }
                first.get_or_insert(last);
                if self.take(")") {
                    break;
                }
                if !self.take(",") {
                    self.missing_list_separator(&[")", ","])?;
                    break;
                }
            }
        }
        let values = exact(&mut args);
        let sites = if positions.is_empty() {
            self.no_sites.clone()
        } else {
            positions.as_slice().into()
        };
        positions.clear();
        self.argument_pool.push((args, positions));
        Ok((
            InvocationArgs {
                diamond: None,
                type_arguments: None,
                constructor_types: None,
                explicit_selector: None,
                values,
                offset,
                end: self.previous_end(),
                last,
                positions: sites,
            },
            first,
            eager,
        ))
    }

    fn anonymous_count(&self) -> usize {
        match &self.anonymous_order {
            AnonymousOrder::Collect(order) => order.len(),
            _ => 0,
        }
    }

    // Binary names must be final when entering each body. Discover nested
    // argument boundaries before entering the first of several anonymous classes.
    pub(super) fn anonymous_argument_order(&self) -> HashMap<usize, usize> {
        let words = &self.source.words;
        let mut ordinals = HashMap::default();
        // Count from the beginning: an outer creation can precede the
        // first body. Annotations can have argument lists of their own.
        if words
            .iter()
            .filter(|w| matches!(w.1, "new" | "enum"))
            .nth(1)
            .is_some()
            && words::anonymous_order_matters(words)
        {
            let mut probe = self.source.parser(self.lookup, &|_, _, _| Ok(()));
            probe.anonymous_order = AnonymousOrder::Collect(vec![]);
            probe.qualified_parents = self.qualified_parents;
            if probe.compilation_unit(None).is_ok()
                && let AnonymousOrder::Collect(order) = probe.anonymous_order
            {
                let mut counts = HashMap::<String, usize>::default();
                for (host, pos) in order {
                    let ordinal = counts.entry(host).or_default();
                    *ordinal += 1;
                    ordinals.insert(pos, *ordinal);
                }
            }
        }
        ordinals
    }

    pub(in crate::syntax) fn take_void_parameter(&mut self, declaration: usize) -> bool {
        let offset = self.words[self.pos].0;
        if self.take("void") {
            self.declaration_errors
                .push((offset, DeclarationError::VoidParameter(declaration)));
            return true;
        }
        false
    }

    fn lambda_head(&self, lambdas: bool) -> bool {
        if self.peek() == "(" {
            return matches!(
                self.analyze_parens(lambdas),
                Parens::ExplicitLambda | Parens::ImplicitLambda
            );
        }
        lambdas
            && (self.peek() == "_" || identifier(self.peek()))
            && self.words[self.pos + 1].1 == "->"
    }

    /// javac's `analyzeParens`: what the `(` at the current token starts.
    fn analyze_parens(&self, lambdas: bool) -> Parens {
        let word = |i: usize| self.words.get(i).map_or("", |w| w.1);
        let adjacent = |i: usize| {
            let (offset, token) = self.words[i];
            self.words.get(i + 1) == Some(&(offset + 1, token))
        };
        let mut depth = 0;
        let mut ty = false;
        let mut default = Parens::Parenthesized;
        let mut i = self.pos;
        loop {
            let token = word(i);
            let next = word(i + 1);
            match token {
                "," => ty = true,
                "extends" | "super" | "." | "&" => {}
                "?" => ty |= matches!(next, "extends" | "super"),
                "(" if i != self.pos => return Parens::Parenthesized,
                "(" if next == ")" => return Parens::ExplicitLambda,
                "(" => {}
                ")" if ty || cast_operand_start(next) => return Parens::Cast,
                ")" => return default,
                "final" | "..." => return Parens::ExplicitLambda,
                "@" => {
                    ty = true;
                    i += 1;
                    while word(i + 1) == "." {
                        i += 2;
                    }
                    if word(i + 1) == "(" {
                        let mut nesting = 0;
                        loop {
                            i += 1;
                            match word(i) {
                                "(" => nesting += 1,
                                ")" if nesting == 1 => break,
                                ")" => nesting -= 1,
                                "" => break,
                                _ => {}
                            }
                        }
                    }
                }
                "[" if next != "]" => return Parens::Parenthesized,
                "[" if lax_identifier(word(i + 2)) => return Parens::ExplicitLambda,
                "[" if matches!(word(i + 2), ")" | "&") => return Parens::Cast,
                "[" => {
                    ty = true;
                    i += 1;
                }
                "<" if !adjacent(i) => depth += 1,
                ">" => {
                    // javac's lexer joins up to three adjacent `>`.
                    depth -= 1;
                    for _ in 0..2 {
                        if adjacent(i) {
                            depth -= 1;
                            i += 1;
                        }
                    }
                    if depth < 0 {
                        return Parens::Parenthesized;
                    }
                    if depth == 0 {
                        let (after, third) = (word(i + 1), word(i + 2));
                        if matches!(after, ")" | "&") {
                            return Parens::Cast;
                        }
                        if after == "..."
                            || lax_identifier(after)
                                && (third == "," || third == ")" && word(i + 3) == "->")
                        {
                            return Parens::ExplicitLambda;
                        }
                        ty = true;
                    }
                }
                _ if primitive_keyword(token) => {
                    if next == ")" {
                        return Parens::Cast;
                    }
                    if lax_identifier(next) {
                        return Parens::ExplicitLambda;
                    }
                }
                _ if lax_identifier(token) => {
                    if lax_identifier(next) {
                        return Parens::ExplicitLambda;
                    }
                    if next == ")" && word(i + 2) == "->" {
                        return if lambdas {
                            Parens::ImplicitLambda
                        } else {
                            Parens::Parenthesized
                        };
                    }
                    if depth == 0 && next == "," {
                        default = Parens::ImplicitLambda;
                    }
                    ty = false;
                }
                _ => return default,
            }
            i += 1;
        }
    }

    fn lambda_name_end(&self, mut name: usize) -> usize {
        while self.words[name + 1].1 == "."
            && self.words.get(name + 2).is_some_and(|t| identifier(t.1))
        {
            name += 2;
        }
        name + 1
    }

    fn lambda_binding_name(&mut self, explicit: bool) -> Result<Option<String>> {
        let start = self.pos;
        if !explicit && self.words[start + 1].1 == "." {
            self.report_syntax_error(self.words[start].0, DeclarationError::MissingBindingName);
            self.declared_prefix(&mut vec![])?;
            return Ok(Some(error_name(start)));
        }
        let name = self.binding_name()?;
        if self.peek() == "." {
            let end = self.lambda_name_end(start);
            if matches!(self.words.get(end..end + 2), Some([(_, "."), (_, "this")])) {
                self.declaration_errors
                    .push((self.words[end + 1].0, DeclarationError::ThisAsIdentifier));
                self.pos = end + 2;
                return Ok(None);
            }
        }
        Ok(Some(name))
    }

    fn lambda(&mut self) -> Result<Expr> {
        let outer = self.annotation_anchor;
        let lambda = self.lambda_expression();
        self.annotation_anchor = outer;
        lambda
    }

    fn lambda_expression(&mut self) -> Result<Expr> {
        let offset = self.words[self.pos].0;
        // javac attributes explicit parameter types with the lambda, after its `TypeAnnotate` scan.
        let outer_anchor = self.annotation_anchor;
        let parameter_issues = self.checks.enter_issues.len();
        self.annotation_anchor = outer_anchor.map(|_| offset);
        let mut params = vec![];
        let mut parameter_offsets = vec![];
        let mut parameter_type_offsets = vec![];
        let mut explicit_types = vec![];
        let mut erroneous_parameters = vec![];
        let mut parameter_annotations = vec![];
        let explicit = self.peek() == "(" && self.analyze_parens(true) != Parens::ImplicitLambda;
        if self.take("(") {
            if !self.take(")") {
                let mut kinds = LambdaParameterKinds::default();
                let first = self.pos;
                let enter = self.checks.enter_issues.len();
                loop {
                    let start = self.pos;
                    let parameter_enter = self.checks.enter_issues.len();
                    let mut kind = LambdaParameterKind::Implicit;
                    let mut varargs = false;
                    let mut missing_name = false;
                    let mut var_array = false;
                    if explicit {
                        let (mut annotations, is_final) = self.optional_final()?;
                        let plain = annotations.is_empty() && !is_final;
                        if plain
                            && lax_identifier(self.peek())
                            && matches!(self.words[self.pos + 1].1, "," | ")")
                        {
                        } else if self.release >= 10
                            && self.peek() == "var"
                            && !matches!(self.words[self.pos + 1].1, "." | "<")
                        {
                            kind = LambdaParameterKind::Var;
                            self.pos += 1;
                            // javac parses `var[] x` and `var... x` as an array of `var`.
                            if matches!(self.peek(), "[" | "...") {
                                var_array = true;
                                varargs = self
                                    .declared_dimensions(&mut vec![], DimensionMode::Varargs)?
                                    .1;
                            }
                        } else {
                            kind = LambdaParameterKind::Explicit;
                            let mut positioned = Vec::new();
                            let type_start = self.pos;
                            let void = self.take_void_parameter(offset);
                            let ty = if void {
                                Type::Void
                            } else {
                                self.locate_type_arguments(None, |p| {
                                    p.declared_prefix(&mut positioned)
                                })?
                            };
                            self.scoping_annotations(type_start, &ty, &mut annotations, true)?;
                            let type_end = self.words[self.pos].0;
                            let (dims, spread) = if void && self.peek() != "..." {
                                (0, false)
                            } else {
                                self.declared_dimensions(&mut positioned, DimensionMode::Varargs)?
                            };
                            annotations.extend(positioned);
                            varargs = spread;
                            // javac's `variableDeclaratorId` names a plain lambda parameter
                            // without an identifier erroneous and reports only a missing name
                            // after modifiers or `...`.
                            let plain = plain && !varargs;
                            missing_name =
                                !lax_identifier(self.peek()) && (plain || self.peek() != "this");
                            if missing_name && !plain {
                                self.missing(&["<identifier>"]);
                            }
                            if missing_name {
                                kind = LambdaParameterKind::Implicit;
                            } else {
                                // javac attributes the lambda with an erroneous parameter type.
                                let end = self.words[self.pos].0;
                                self.copy_type_arguments(type_end, end);
                                let mut erroneous = false;
                                for issue in &mut self.checks.enter_issues[parameter_enter..] {
                                    erroneous |= issue.recover_local_type(end);
                                }
                                if erroneous {
                                    erroneous_parameters.push(explicit_types.len());
                                }
                                explicit_types.push(self.array_type(ty, dims, end));
                            }
                        }
                        parameter_annotations.push(annotations);
                    } else if !lax_identifier(self.peek()) {
                        // javac's `implicitParameter` names anything but an identifier erroneous,
                        // and its `bracketsOpt` rejects annotations there.
                        missing_name = true;
                        if self.peek() == "@" {
                            let annotation = self.words[self.pos].0;
                            self.pos = self.after_annotations(self.pos);
                            if self.peek() != "[" {
                                self.set_error_end(annotation);
                                self.report_syntax_error(
                                    annotation,
                                    DeclarationError::MissingExpression,
                                );
                            }
                        }
                    }
                    let name = self.pos;
                    let parameter = if missing_name {
                        Some(error_name(name))
                    } else {
                        self.lambda_binding_name(explicit)?
                    };
                    if parameter.is_none() {
                        if kind == LambdaParameterKind::Explicit {
                            explicit_types.pop();
                        }
                        if start == first {
                            self.checks.enter_issues.truncate(enter);
                            parameter_annotations.pop();
                            if self.take(")") {
                                break;
                            }
                            self.need(",")?;
                            continue;
                        }
                        kind = LambdaParameterKind::Implicit;
                    }
                    let parameter = parameter.unwrap_or_else(|| error_name(name));
                    parameter_offsets.push(self.words[name].0);
                    parameter_type_offsets.push(
                        self.words[if kind == LambdaParameterKind::Var {
                            name - 1
                        } else {
                            name
                        }]
                        .0,
                    );
                    if explicit {
                        self.variable_annotations(
                            parameter_annotations.last().unwrap(),
                            &parameter,
                            "PARAMETER",
                            true,
                        );
                    }
                    params.push(parameter);
                    let dimensions = matches!(self.peek(), "[" | "@");
                    if kind == LambdaParameterKind::Explicit && dimensions {
                        let dims = self.parameter_dimensions(
                            parameter_annotations.last_mut().unwrap(),
                            varargs,
                            false,
                        )?;
                        let ty = explicit_types.pop().unwrap();
                        explicit_types.push(self.array_type(ty, dims, self.words[name].0));
                    }
                    if kind == LambdaParameterKind::Var && (dimensions || var_array) {
                        if dimensions {
                            self.declared_dimensions(&mut vec![], DimensionMode::Type)?;
                        }
                        if !kinds.mixed {
                            let usage = if self.release >= 11 {
                                RestrictedUse::Array
                            } else {
                                RestrictedUse::Here
                            };
                            self.var_type_error(name, usage);
                        }
                    }
                    if varargs && self.peek() == "," {
                        self.declaration_errors
                            .push((self.words[name].0, DeclarationError::VarargsNotLast));
                    }
                    kinds.add(kind, name, self.release);
                    if kind == LambdaParameterKind::Var && (dimensions || var_array) {
                        kinds.var_names.pop();
                    }
                    if self.take(")") {
                        break;
                    }
                    if self.take(",") {
                        continue;
                    }
                    // javac's `formalParameters` and `implicitParameters` go on to the body.
                    self.missing(if explicit { &[",", ")", "["] } else { &[")"] });
                    break;
                }
                if let Some(fragment) = kinds.fragment {
                    self.declaration_errors
                        .push((offset, DeclarationError::LambdaParameters(fragment)));
                }
                for name in kinds.var_names {
                    self.require_feature("var.syntax.in.implicit.lambda", name, 11);
                }
            }
        } else {
            parameter_type_offsets.push(self.words[self.pos].0);
            parameter_offsets.push(self.words[self.pos].0);
            params.push(self.binding_name()?);
        }
        self.anchor_issues(parameter_issues, self.annotation_anchor);
        self.annotation_anchor = outer_anchor;
        self.accept("->");
        self.lambda_names.push(LambdaNames { offset, ..Default::default() });
        let body_offset = self.words[self.pos].0;
        let mut statement_error = None;
        let mut grouped_body = false;
        let body = if self.peek() == "{" {
            LambdaBody::Block(self.block()?)
        } else {
            let mut offset = body_offset;
            let value = self.expr_at(0, &mut offset)?;
            grouped_body = self.last_group == Some((body_offset, self.pos));
            if !value.statement_expression() || grouped_body {
                statement_error = Some(offset);
            }
            LambdaBody::Value(Box::new(LocatedExpr {
                expr: value,
                offset: Some(offset),
            }))
        };
        // An erroneous type matches any descriptor parameter, so the lambda takes the
        // descriptor's types.
        if !erroneous_parameters.is_empty() {
            explicit_types.clear();
        }
        let LambdaNames { names, calls, .. } = self.lambda_names.pop().unwrap();
        Ok(Expr::Lambda(Box::new(Lambda {
            offset,
            statement_error,
            grouped_body,
            body_offset,
            body_end: self.words[self.pos - 1].0,
            parameter_annotations,
            parameter_offsets,
            parameter_type_offsets,
            explicit_types,
            erroneous_parameters,
            params,
            unqualified_calls: calls.into_iter().collect(),
            names,
            body,
        })))
    }

    pub(in crate::syntax) fn note_initializer_name(&mut self, name: &str) {
        for (declared, used) in &mut self.local_initializers {
            if declared == name {
                *used = true;
            }
        }
    }

    pub(crate) fn note_constructor(&mut self, name: &str) {
        // A class declared outside the lambda already has enclosing-instance
        // information when lambda_receiver checks the construction.
        if self
            .imports
            .local_types
            .iter()
            .any(|local| local.binary == name && local.inner_in_lambda)
        {
            self.variable_use("this");
        }
        self.note_creation("<new>", name);
    }
    fn note_creation(&mut self, kind: &str, name: &str) {
        for scope in &mut self.lambda_names {
            scope.names
                .entry(format!("{kind}{name}"))
                .or_insert(self.words[self.pos.saturating_sub(1)].0);
        }
    }
    pub(super) fn variable_use(&mut self, name: &str) {
        self.note_initializer_name(name);
        for scope in &mut self.lambda_names {
            scope.names
                .entry(name.into())
                .or_insert(self.words[self.pos.saturating_sub(1)].0);
        }
    }
    fn shift_operator(&self) -> Option<(&'static str, usize)> {
        let (offset, first) = self.words[self.pos];
        if !matches!(first, "<" | ">") || self.words.get(self.pos + 1) != Some(&(offset + 1, first))
        {
            return None;
        }
        Some(if first == "<" {
            ("<<", 2)
        } else if self.words.get(self.pos + 2) == Some(&(offset + 2, ">")) {
            (">>>", 3)
        } else {
            (">>", 2)
        })
    }

    /// Whether the `>` at `index` starts a longer javac token, such as the rest of `>>` after
    /// type arguments took its first character. javac lexes a run of `>` greedily in pieces of up
    /// to three and splits only in type arguments.
    pub(in crate::syntax) fn in_shift_token(&self, index: usize) -> bool {
        let adjacent = |i: usize| {
            i > 0 && self.words[i].1 == ">" && self.words[i - 1] == (self.words[i].0 - 1, ">")
        };
        let mut start = index;
        while adjacent(start) {
            start -= 1;
        }
        let piece_end = start + ((index - start) / 3 + 1) * 3;
        index + 1 < piece_end && adjacent(index + 1)
    }

    /// javac's member loop skips past an error token like any other error.
    pub(super) fn skip_illegal_member(&mut self) -> bool {
        if self.peek() != ILLEGAL_TOKEN {
            return false;
        }
        self.set_error_end(self.words[self.pos].0);
        self.skip_to(RecoveryTarget::Member);
        true
    }

    pub(in crate::syntax) fn expected_after_token(&mut self, error: DeclarationError) {
        let end = self.previous_end();
        let here = self.words[self.pos].0;
        self.set_error_end(here);
        if !self.source.lexer_suppresses(end, here) {
            self.declaration_errors.push((end, error));
        }
    }

    fn number(&mut self, negative: bool) -> Expr {
        let (start, text) = self.words[self.pos];
        self.pos += 1;
        numbers::literal(
            text,
            negative,
            self.source.compiler_release,
            |offset, err| {
                self.declaration_errors
                    .push((start + offset, DeclarationError::Number(err)));
            },
        )
    }

    pub(in crate::syntax) fn expr(&mut self, min: u8) -> Result<Expr> {
        self.expr_at(min, &mut 0)
    }

    pub(in crate::syntax) fn located_expr(&mut self) -> Result<LocatedExpr> {
        self.located_expr_in(ExpressionMode::Assignment)
    }

    pub(in crate::syntax) fn located_expr_in(
        &mut self,
        mode: ExpressionMode,
    ) -> Result<LocatedExpr> {
        let mut offset = 0;
        let expr = self.expression(0, &mut offset, mode)?;
        Ok(LocatedExpr {
            expr,
            offset: Some(offset),
        })
    }

    fn unary_operator(&mut self) -> Option<UnaryOp> {
        let op = match self.peek() {
            "!" => UnaryOp::Not,
            "~" => UnaryOp::Complement,
            "+" => UnaryOp::Plus,
            "-" if !numbers::decimal_integer(self.words[self.pos + 1].1) => UnaryOp::Neg,
            _ => return None,
        };
        self.pos += 1;
        Some(op)
    }

    pub(in crate::syntax) fn operand(
        &mut self,
        min: u8,
        mode: ExpressionMode,
    ) -> Result<(Expr, usize)> {
        let start = self.words[self.pos].0;
        let mut offset = start;
        let expr = self.expression(min, &mut offset, mode)?;
        if self.last_group == Some((start, self.pos)) {
            offset = start;
        }
        Ok((expr, offset))
    }
    pub(in crate::syntax) fn expr_at(&mut self, min: u8, offset: &mut usize) -> Result<Expr> {
        self.expression(min, offset, ExpressionMode::Assignment)
    }

    pub(in crate::syntax) fn expression(
        &mut self,
        min: u8,
        offset: &mut usize,
        mode: ExpressionMode,
    ) -> Result<Expr> {
        crate::check_stack();
        let first = self.pos;
        let start = self.words[first].0;
        *offset = start;
        if self.peek() == ";" {
            self.report_syntax_error(start, DeclarationError::ErroneousExpression);
            return Ok(Expr::erroneous(start));
        }
        // Like javac, a lambda is a primary that operators may follow; only a
        // block body leaves anything for them.
        let mut reference_annotations = vec![];
        let receiver_start = self.anonymous_count();
        let primary_issues = self.checks.enter_issues.len();
        // javac's `term3` returns `illegal()` without parsing selectors or suffixes.
        let mut illegal = false;
        let lambdas = mode.lambdas();
        let mut expr = if self.resume_expression.take() == Some(self.pos) {
            illegal = true;
            Expr::erroneous(start)
        } else if self.lambda_head(lambdas) {
            self.lambda()?
        } else if self.take("switch") {
            illegal = true;
            self.switch_expressions += 1;
            Expr::Switch(self.switch(true)?)
        } else if matches!(self.peek(), "++" | "--") {
            let up = self.take("++");
            if !up {
                self.need("--")?;
            }
            let mut operand_site = 0;
            let operand = self.expression(11, &mut operand_site, mode)?;
            Expr::Increment(Box::new(operand), up, true, start).check_write(operand_site)
        } else if let Some(op) = self.unary_operator() {
            let (operand, site) = self.operand(11, mode)?;
            Expr::Unary(
                op,
                Box::new(operand),
                OperatorSite {
                    operator: start,
                    left: site,
                    right: site,
                },
            )
        } else if self.take("-") {
            self.number(true)
        } else if self.peek() == "("
            && self.words[self.pos + 1].1 == "void"
            && matches!(
                self.words.get(self.pos + 2..self.pos + 5),
                Some([(_, "["), (_, "]"), (_, ")" | "&")])
            )
        {
            // javac's `analyzeParens` sees a cast, but its type is a bare `void`, so `[` is left
            // for `accept(RPAREN)` and the operand.
            self.pos += 2;
            self.accept(")");
            let here = self.words[self.pos].0;
            self.set_error_end(here);
            self.report_syntax_error(here, DeclarationError::MissingExpression);
            illegal = true;
            Expr::erroneous(start)
        } else if self.peek() == "(" {
            let cast = self.analyze_parens(lambdas) == Parens::Cast;
            self.pos += 1;
            if cast {
                let mut annotations = vec![];
                let cast_type_start = self.pos;
                let declaration_errors = self.declaration_errors.len();
                let mut ty = self.locate_type_arguments(Some(TypeUseSite::At(start)), |p| {
                    p.positioned_type(&mut annotations, TypeTarget::Cast(0), false)
                })?;
                // javac's `term3` reports the name missing after a dangling `.` and goes on with
                // the type.
                while self.peek() == "." {
                    self.pos += 1;
                    if identifier(self.peek()) {
                        self.pos += 1;
                    } else {
                        self.missing(&["<identifier>"]);
                    }
                    while self.peek() == "[" && self.words[self.pos + 1].1 == "]" {
                        self.pos += 2;
                    }
                }
                if self.peek() == "&" {
                    // javac's `Attr.checkIntersection` requires class bounds and stops after an
                    // invalid first bound.
                    // Attr attributes every bound before `checkIntersection`.
                    let first = self.checks.enter_issues.len();
                    let mut checks = vec![];
                    let mut invalid_head = self.array_cast_bound(cast_type_start, &ty);
                    if !ty.reference() && ty != Type::Void {
                        let found = (self.lookup.print_type)(&ty);
                        self.invalid_type_use(
                            self.words[cast_type_start].0,
                            DeclarationError::ReferenceBoundRequired(found),
                        );
                        invalid_head = true;
                    }
                    checks.extend(first..self.checks.enter_issues.len());
                    let mut bounds = vec![ty];
                    while self.take("&") {
                        let index = u16::try_from(bounds.len()).map_err(|_| "too many bounds")?;
                        let bound_start = self.pos;
                        let bound = self.locate_type_arguments(None, |p| {
                            p.positioned_type(&mut annotations, TypeTarget::Cast(index), false)
                        })?;
                        let before = self.checks.enter_issues.len();
                        if !invalid_head && !self.array_cast_bound(bound_start, &bound) {
                            invalid_head =
                                self.interface_cast_bound(bound_start, &bound, &bounds)?;
                        }
                        checks.extend(before..self.checks.enter_issues.len());
                        bounds.push(bound);
                    }
                    let issues = self.checks.enter_issues.split_off(first);
                    let (checked, attributed): (Vec<_>, Vec<_>) = issues
                        .into_iter()
                        .enumerate()
                        .partition(|(i, _)| checks.contains(&(first + i)));
                    self.checks.enter_issues.extend(
                        attributed
                            .into_iter()
                            .chain(checked)
                            .map(|(_, issue)| issue),
                    );
                    ty = Type::Intersection(bounds);
                    // javac's Check.Validator does not visit the bounds of an intersection.
                    let mut index = 0;
                    self.declaration_errors.retain(|(_, error)| {
                        index += 1;
                        index <= declaration_errors
                            || !matches!(error, DeclarationError::StaticMemberOfParameterizedType)
                    });
                }
                self.record_identity_type(&ty, cast_type_start);
                self.accept(")");
                self.expression_annotations(&annotations, start, 0);
                let mut invalid_target = false;
                for issue in &mut self.checks.enter_issues[primary_issues..] {
                    // javac attributes the operand of a cast to a missing type.
                    invalid_target |= issue.invalid_type_tree()
                        || issue.phase == missing::Phase::Body && issue.recover_missing_type();
                }
                let mut operand_offset = self.words[self.pos].0;
                let operand_start = operand_offset;
                let value = if ty.reference() && lambdas && self.lambda_head(true) {
                    self.lambda()?
                } else {
                    self.expression(11, &mut operand_offset, mode)?
                };
                if invalid_target {
                    Expr::Erroneous(start, Box::new([value]), false)
                } else {
                    // javac's position of a parenthesized operand is its `(`.
                    let grouped = self.last_group == Some((operand_start, self.pos));
                    Expr::ReferenceCast(
                        ty,
                        Box::new(value),
                        CastSite {
                            end: self.previous_end(),
                            cast: start,
                            operand: if grouped {
                                operand_start
                            } else {
                                operand_offset
                            },
                            grouped,
                        },
                        annotations.into_boxed_slice(),
                    )
                }
            } else {
                let inner = self.words[self.pos].0;
                let mut inside = self.expression(0, offset, mode.nested())?;
                if let Expr::Conditional(_, _, _, site) = &mut inside {
                    site.grouped = true;
                }
                if !self.take(")") {
                    let error = self.expected(&[")"]);
                    if !self.recover_syntax_error() {
                        return Err(error);
                    }
                }
                if self.last_group == Some((inner, self.pos - 1)) {
                    self.checks.grouped_reads.insert(start, start);
                }
                self.last_group = Some((start, self.pos));
                self.note_group(start, *offset);
                if matches!(
                    inside,
                    Expr::Name(..) | Expr::ScopedName(..) | Expr::Field(..)
                ) && self.words[self.pos..]
                    .iter()
                    .find(|(_, t)| *t != ")")
                    .is_some_and(|(_, t)| matches!(*t, "." | "::"))
                {
                    self.checks
                        .name_parens
                        .entry(*offset)
                        .or_default()
                        .openings
                        .push(start);
                }
                inside
            }
        } else if self.peek().starts_with(['"', char::from(39)]) {
            let token = self.peek();
            if token.starts_with("\"\"\"") {
                self.require_feature("text.blocks", self.pos, 15);
            }
            let value = strings::decode(token)?;
            self.pos += 1;
            if token.starts_with(char::from(39)) {
                let ch = value
                    .encode_utf16()
                    .next()
                    .ok_or_else(|| crate::messages::msg!("compiler.err.empty.char.lit"))?;
                let raw = self.words[self.pos - 1].0 + 1;
                Expr::Char(self.source.surrogates.get(&raw).copied().unwrap_or(ch))
            } else {
                Expr::String(self.string_with_surrogates(token, value)?)
            }
        } else if self.take("true") {
            Expr::Boolean(true)
        } else if self.take("false") {
            Expr::Boolean(false)
        } else if self.take("null") {
            Expr::Null
        } else if self.take("new") {
            'creator: {
                let validations = self.declaration_errors.len();
                let mut array_argument_site = None;
                let constructor_issues = self.checks.enter_issues.len();
                let constructor_types = match self.type_arguments_end(self.pos) {
                    // javac rejects type arguments to array creation while parsing,
                    // without resolving them.
                    Some(end) if self.array_after_type(end) => {
                        array_argument_site = Some(self.first_type_argument_site(self.pos + 1));
                        self.pos = end;
                        None
                    }
                    Some(_) => {
                        self.pos += 1;
                        match self.invocation_types(TypeTarget::ConstructorInvocation) {
                            Ok(types) => Some(Box::new(types)),
                            Err(_) if self.resuming() => {
                                illegal = true;
                                break 'creator Expr::erroneous(start);
                            }
                            Err(e) => return Err(e),
                        }
                    }
                    None => None,
                };
                let element_issues = self.checks.enter_issues.len();
                let mut annotations = self.type_annotations(TypeTarget::New)?;
                if constructor_types.is_some() && primitive_keyword(self.peek()) {
                    self.report_syntax_error(
                        self.previous_end(),
                        DeclarationError::Expected(vec!["<identifier>".into()]),
                    );
                    self.report_syntax_error(
                        self.words[self.pos].0,
                        DeclarationError::Expected(vec!["(".into(), "[".into()]),
                    );
                    return Ok(Expr::erroneous(start));
                }
                if (self.peek() == "void"
                    || !identifier(self.peek()) && !primitive_keyword(self.peek()))
                    && !matches!(self.peek(), "(" | "[" | "<" | "@" | "")
                {
                    // javac's `qualident` in `creator` fails without taking the token, and the
                    // creator ends without `(` or `[`.
                    let here = self.words[self.pos].0;
                    self.set_error_end(here);
                    self.report_syntax_error_at(
                        self.previous_end(),
                        here,
                        DeclarationError::Expected(vec!["<identifier>".into()]),
                    );
                    self.report_syntax_error(
                        here,
                        DeclarationError::Expected(vec!["(".into(), "[".into()]),
                    );
                    return Ok(Expr::erroneous(start));
                }
                let leading = annotations.len();
                let type_start = self.pos;
                let end = self.end_of_name();
                let simple = end == self.pos + 1;
                let class_offset = self.words[if simple { self.pos } else { end - 2 }].0;
                let mut checks = self.type_checks();
                checks.leading = element_issues;
                let mut annotated_names = vec![];
                // javac skips restricted type name checks in `new`.
                self.allow_restricted_type = true;
                self.restricted_names = RestrictedNames::Unchecked;
                let mut base = self.annotated_base_at(
                    &mut annotations,
                    None,
                    &mut annotated_names,
                    Some(element_issues),
                )?;
                let base_issues = &self.checks.enter_issues[checks.enter..];
                let ambiguous = base_issues.iter().any(|issue| issue.ambiguous_type());
                let unresolved = base_issues.iter().any(|i| i.erroneous_type());
                let variable_creation = !matches!(self.peek(), "[" | "@" | ".")
                    && self.invalid_variable_application(class_offset, &base);
                if variable_creation {
                    base = "Ljava/lang/Object;".into();
                }
                let angle_offset = self.words[self.pos].0;
                let angle = self.take("<");
                if angle && !base.starts_with('L') {
                    return Err("type arguments require a class or interface".into());
                }
                let diamond = angle && self.take(">");
                let arguments_start = annotations.len();
                let mut positions = vec![];
                let (arguments, mut applications) = if angle && !diamond {
                    let class_owner = base == "Ljava/lang/Class;";
                    self.with_type_applications(self.locate_bounds, |p| {
                        p.declared_arguments_at(&mut annotations, class_owner, true, &mut positions)
                    })?
                } else {
                    (vec![], vec![])
                };
                let depth = match base.strip_prefix('L').and_then(|b| b.strip_suffix(';')) {
                    Some(class) => self.inner_type_depth(class)?,
                    None => 0,
                };
                prepend(&mut annotations[arguments_start..], [1, 0], depth);
                if self.words[type_start + 1].1 == "." {
                    let first = self.qualified(self.words[type_start].1).ok();
                    let depth = first.map(|n| self.inner_type_depth(&n)).transpose()?;
                    prepend(&mut annotations[..leading], [1, 0], depth.unwrap_or(0));
                } else {
                    prepend(&mut annotations[..leading], [1, 0], depth);
                }
                let mut ty = finish_type(
                    base,
                    if ambiguous || variable_creation {
                        vec![]
                    } else {
                        arguments
                    },
                    0,
                    &self.type_variables,
                )?;
                let invalid = unresolved
                    || variable_creation
                    || self.check_arity(&mut ty, angle.then_some(angle_offset))?;
                if !ambiguous {
                    ty = self.named_member(
                        type_start,
                        end,
                        &annotated_names,
                        ty,
                        angle.then_some(angle_offset),
                    )?;
                }
                if self.locate_bounds && !positions.is_empty() && !invalid {
                    applications.push(TypeApplication {
                        ty: ty.clone(),
                        open: angle_offset,
                        arguments: positions,
                    });
                    self.checks
                        .type_applications
                        .insert(TypeUseSite::At(angle_offset), applications.into());
                }
                let mut creation = CreationSite {
                    name: class_offset,
                    arguments: angle.then_some(angle_offset),
                    diamond,
                };
                let ty = self.member_type_suffix(
                    ty,
                    &mut annotations,
                    None,
                    Some(&mut creation),
                    &checks,
                    invalid,
                )?;
                // javac validates the created type before reporting the creation's errors.
                for &(offset, ref error) in &self.declaration_errors[validations..] {
                    if error.validator() {
                        self.validator_anchors
                            .insert(offset, start.saturating_sub(1));
                    }
                }
                if !invalid || unresolved {
                    self.scoping_annotations(type_start, &ty, &mut annotations, false)?;
                }
                let diamond = creation.diamond;
                if !diamond && !ambiguous {
                    self.raw_type_use(type_start, &ty, &annotations)?;
                }
                self.order_raw_validations(checks.validations);
                if matches!(self.peek(), "[" | "@") {
                    let array = self.new_array(ty, annotations, start, element_issues)?;
                    if let Some(site) = creation.arguments.filter(|_| diamond) {
                        self.report_syntax_error(site, DeclarationError::ArrayDiamond);
                        Expr::erroneous(start)
                    } else if let Some(site) = array_argument_site {
                        self.report_syntax_error(site, DeclarationError::ArrayTypeArguments);
                        Expr::erroneous(start)
                    } else {
                        array
                    }
                } else {
                    if !matches!(
                        ty,
                        Type::Object(_) | Type::Parameterized(..) | Type::Member(..)
                    ) {
                        return Err("expected a class to instantiate".into());
                    }
                    self.record_identity_type(&ty, type_start);
                    let created = ty.declared_name().map(str::to_owned);
                    if created.is_none() {
                        self.variable_use("this");
                    }
                    let mut erroneous_type = false;
                    let mut invalid_type = false;
                    for issue in &mut self.checks.enter_issues[constructor_issues..] {
                        let missing = issue.recover_missing_type();
                        invalid_type |= !missing && issue.erroneous_type();
                        erroneous_type |= missing || issue.erroneous_type();
                    }
                    let class_issues = self.checks.enter_issues.len();
                    let (mut args, first_argument, eager) =
                        self.arguments_with_site(start, None)?;
                    args.diamond = creation.arguments.filter(|_| diamond);
                    args.type_arguments = creation.arguments.filter(|_| !diamond);
                    args.constructor_types = constructor_types;
                    if self.peek() != "{"
                        && let Some(name) = &created
                    {
                        self.note_constructor(name);
                    }
                    if self.peek() == "{" {
                        // javac attributes an anonymous class's supertype with the class, outside
                        // the `TypeAnnotate` scan.
                        for issue in &mut self.checks.enter_issues[element_issues..class_issues] {
                            issue.anchor = None;
                        }
                        self.variable_use("this");
                        if let Some(name) = &created {
                            self.note_creation("<super>", name);
                        }
                        let nested = self.anonymous_class(
                            Some(ty),
                            diamond,
                            false,
                            (!diamond).then_some(eager),
                            creation.name,
                            first_argument,
                            annotations,
                        )?;
                        if let Some(name) = &created {
                            self.note_constructor(name);
                        }
                        // javac attributes the body of an anonymous class of a missing type, and of
                        // a type variable after its arguments, as an erroneous expression.
                        if invalid_type && variable_creation {
                            let mut values = std::mem::take(&mut args.values);
                            args.positions = std::rc::Rc::from(Vec::new());
                            values.push(Expr::Anonymous(nested, args.into()));
                            Expr::Erroneous(start, values.into(), diamond)
                        } else if invalid_type {
                            Expr::Erroneous(start, args.values.into(), diamond)
                        } else {
                            Expr::Anonymous(nested, args.into())
                        }
                    } else if erroneous_type {
                        Expr::Erroneous(start, args.values.into(), diamond)
                    } else {
                        for annotation in &mut annotations {
                            annotation.type_use.as_mut().unwrap().target = TypeTarget::New;
                        }
                        self.expression_annotations(&annotations, start, 0);
                        Expr::New(ty, args.into(), diamond, annotations)
                    }
                }
            }
        } else if let Some(expr) = match self.annotated_class_literal()? {
            None => self.type_expression(&mut reference_annotations)?,
            literal => literal,
        } {
            if let Expr::ClassLiteral(_, Some(site)) = expr {
                *offset = site;
            }
            expr
        } else if self.annotation_declaration() {
            // javac's `typeAnnotationsOpt` reads `@interface` as an annotation without a name, and
            // `term3` rejects `interface`.
            self.pos += 1;
            self.accept("<identifier>");
            illegal = true;
            self.illegal_expression()
        } else if self.peek() == "@" {
            // Otherwise only a method reference can start with a type annotation.
            let target = TypeTarget::Reference { constructor: false };
            let mut leading = self.type_annotations(target)?;
            if (identifier(self.peek()) || primitive_keyword(self.peek()))
                && self.words[self.type_expression_end(self.end_of_name()).1].1 == "::"
            {
                let ty = self.positioned_type(&mut reference_annotations, target, false)?;
                // javac annotates the whole qualified name, corresponding to the innermost class.
                let depth = match ty.class_name() {
                    Some(binary) => self.inner_type_depth(&binary)?,
                    None => 0,
                };
                prepend(&mut leading, [1, 0], depth);
                reference_annotations.splice(0..0, leading);
                Expr::TypeQualifier(ty, start)
            } else {
                let expr = self.expression(11, offset, mode)?;
                if matches!(expr, Expr::MethodReference(..)) {
                    // javac annotates the qualifier, such as `X.super`, and reports nothing here.
                    return Ok(expr);
                }
                let site = if matches!(expr, Expr::Field(..)) {
                    self.words[self.pos].0
                } else {
                    start
                };
                self.report_syntax_error(site, DeclarationError::MissingExpression);
                Expr::erroneous(site)
            }
        } else if matches!(self.peek(), "this" | "super") && self.words[self.pos + 1].1 == "(" {
            let target = if self.peek() == "this" {
                ConstructorReceiver::This
            } else {
                ConstructorReceiver::Super(None)
            };
            self.pos += 1;
            *offset = self.words[self.pos].0;
            let args =
                self.explicit_constructor_args(matches!(target, ConstructorReceiver::This), start)?;
            Expr::ConstructorInvocation(target, args.into())
        } else if self.take("super") {
            self.variable_use("this");
            let site = self.words[self.pos - 1].0;
            if matches!(self.peek(), "." | "::") {
                Expr::Super(None, site)
            } else {
                self.missing(&["."]);
                Expr::erroneous(site)
            }
        } else if self.take("this") {
            self.variable_use("this");
            Expr::This(self.words[self.pos - 1].0)
        } else if numbers::is_literal(self.peek()) {
            self.number(false)
        } else if !identifier(self.peek()) {
            // A postfix suffix needs a primary to extend.
            if mode != ExpressionMode::ArrayDimension
                || matches!(self.peek(), "" | "[" | "." | "::")
            {
                illegal = true;
                let void = self.peek() == "void";
                let expr = self.illegal_expression();
                // javac's `term3` consumes `void` before rejecting it.
                self.pos += usize::from(void);
                expr
            } else {
                self.report_syntax_error(start, DeclarationError::MissingExpression);
                Expr::erroneous(start)
            }
        } else {
            let name = self.name()?;
            if self.peek() == "(" {
                *offset = self.words[self.pos].0;
                let selector = self.words[self.pos - 1].0;
                let args = self.args(*offset);
                // javac reports the restricted identifier after the arguments.
                if name == "yield" {
                    if self.allow_yield_statement {
                        self.declaration_errors
                            .push((selector, DeclarationError::InvalidYield));
                    } else {
                        self.checks
                            .parse_warnings
                            .push((selector, crate::lint::ParseWarning::YieldInvocation));
                    }
                }
                let args = args?;
                for scope in &mut self.lambda_names {
                    scope.calls.insert((name.clone(), args.values.len()));
                }
                let site = CallSite {
                    selector,
                    end: args.end,
                    last: args.last,
                    arguments: *offset,
                };
                self.checks.call_arguments.insert(*offset, args.positions);
                Expr::Call(None, name, args.values, None, Some(site))
            } else if name == "_" && self.release >= 22 {
                Expr::erroneous(start)
            } else {
                self.variable_use(&name);
                if matches!(self.peek(), "." | "::")
                    && let Some(variable) = self.lexical_type_variable(&name)?
                {
                    let site = self.words[self.pos - 1].0;
                    if variable.behind_static_boundary(self.static_boundary) {
                        Expr::StaticTypeVariable(name, site)
                    } else if self.peek() == "::" {
                        Expr::TypeQualifier(Type::Variable(name.into(), variable.bound.clone()), site)
                    } else {
                        let ty = Type::Variable(name.clone().into(), variable.bound.clone());
                        Expr::ScopedName(name, ty, site)
                    }
                } else if matches!(self.peek(), "." | "::")
                    && let Some(local) = self
                        .imports
                        .local_types
                        .iter()
                        .rev()
                        .find(|t| t.simple == name)
                    && self
                        .imports
                        .lexical_type(&name, self.lookup, self.type_variables.get(&name))?
                        .as_ref()
                        == Some(&local.binary)
                {
                    let binary = local.binary.clone();
                    Expr::ScopedName(
                        name,
                        Type::Object(binary.into()),
                        self.words[self.pos - 1].0,
                    )
                } else {
                    Expr::Name(name, Some(self.words[self.pos - 1].0))
                }
            }
        };
        // Issues of javac's annotated qualifier type: where they start and whether the type is
        // missing.
        let mut annotated_qualifier: Option<(usize, bool)> = None;
        let mut qualifier_dots = vec![];
        while !illegal {
            if self.peek() == "@" && self.annotated_index(self.pos) {
                let annotation = self.words[self.pos].0;
                self.discard_index_annotations()?;
                if identifier(self.words[first].1) && expr.qualified_name() {
                    self.report_syntax_error(annotation, DeclarationError::MissingExpression);
                }
            }
            if self.peek() == "@"
                && self.words[self.pos + 1].1 != "interface"
                && !matches!(self.words[self.after_annotations(self.pos)].1, "[" | "...")
            {
                // javac's `term3Rest` takes the annotations and rejects them.
                let annotation = self.words[self.pos].0;
                self.pos = self.after_annotations(self.pos);
                self.set_error_end(annotation);
                self.report_syntax_error(annotation, DeclarationError::MissingExpression);
                expr = Expr::erroneous(annotation);
                break;
            }
            if self.take("[") {
                *offset = self.words[self.pos - 1].0;
                let mut at = 0;
                let index = self.expr_at(0, &mut at)?.as_index(at);
                self.need("]")?;
                expr = Expr::Index(Box::new(expr), Box::new(index), *offset);
                continue;
            }
            if !self.take(".") {
                break;
            }
            qualifier_dots.push(self.pos - 1);
            let grouped = self.last_group == Some((start, self.pos - 1));
            let base_site = if grouped { start } else { *offset };
            *offset = self.words[self.pos - 1].0;
            if matches!(self.release, 21 | 22) && self.peek().starts_with('"') {
                let site = self.words[self.pos].0;
                self.checks.string_templates.push(site);
                let bare_name = matches!(expr, Expr::Name(..)) && self.words[self.pos - 2].1 != ")";
                let mut parts = vec![self.peek()];
                let mut values = Vec::new();
                self.pos += 1;
                while parts.last().unwrap().ends_with(r"\{") {
                    values.push(if self.peek().starts_with('}') {
                        Expr::Null
                    } else {
                        self.expr(0)?
                    });
                    let tail = self.peek();
                    if !tail.starts_with('}') || tail.len() < 2 {
                        return Err(self.illegal_start(true));
                    }
                    parts.push(tail);
                    self.pos += 1;
                }
                let fragments = strings::template(&parts)?;
                expr = Expr::Call(
                    Some(Box::new(Expr::TemplateProcessor {
                        receiver: Box::new(expr),
                        bare_name,
                    })),
                    "process".into(),
                    vec![Expr::TemplateLiteral(fragments, values)],
                    None,
                    Some(CallSite {
                        selector: site,
                        end: self.previous_end(),
                        arguments: site,
                        last: self.previous_end(),
                    }),
                );
                continue;
            }
            if self.take("super") {
                let args = self.explicit_constructor_args(false, *offset)?;
                expr = Expr::ConstructorInvocation(
                    ConstructorReceiver::Super(Some(Box::new(expr))),
                    args.into(),
                );
                continue;
            }
            if self.take("new") {
                *offset = self.words[self.pos - 1].0;
                let constructor_types = if self.take("<") {
                    match self.invocation_types(TypeTarget::ConstructorInvocation) {
                        Ok(types) => Some(Box::new(types)),
                        Err(_) if self.resuming() => {
                            illegal = true;
                            expr = Expr::erroneous(start);
                            break;
                        }
                        Err(e) => return Err(e),
                    }
                } else {
                    None
                };
                let type_start = self.words[self.pos].0;
                let uses = self.checks.annotations.len();
                let mut annotations = self.type_annotations(TypeTarget::New)?;
                let name_site = self.words[self.pos].0;
                let member = self.name()?;
                // javac's Attr validates no annotations on a missing member class.
                if !annotations.is_empty()
                    && let Expr::New(Type::Object(class), ..) = &expr
                    && matches!((self.lookup.member)(class, &member), Ok(None))
                {
                    for site in &mut self.checks.annotations[uses..] {
                        site.erroneous_qualifier = true;
                    }
                }
                let angle = self.words[self.pos].0;
                let mut type_positions = vec![];
                let types = if self.take("<") {
                    Some(if self.take(">") {
                        vec![]
                    } else {
                        self.with_type_applications(self.locate_bounds, |p| {
                            p.declared_arguments_at(
                                &mut annotations,
                                false,
                                false,
                                &mut type_positions,
                            )
                        })?
                        .0
                    })
                } else {
                    None
                };
                for annotation in &mut annotations {
                    if let Some(type_use) = &mut annotation.type_use {
                        type_use.target = TypeTarget::New;
                    }
                }
                for scope in &mut self.lambda_names {
                    scope.names
                        .entry(format!("<qnew>{member}"))
                        .or_insert(self.words[self.pos.saturating_sub(1)].0);
                }
                let (mut args, first_argument, eager) = self.arguments_with_site(*offset, None)?;
                args.diamond = (types.as_deref() == Some(&[])).then_some(angle);
                args.constructor_types = constructor_types;
                let anonymous = if self.peek() == "{" {
                    self.variable_use("this");
                    Some(self.anonymous_class(
                        None,
                        args.diamond.is_some(),
                        false,
                        args.diamond.is_none().then_some(eager),
                        name_site,
                        first_argument,
                        std::mem::take(&mut annotations),
                    )?)
                } else {
                    None
                };
                expr = Expr::MemberNew(
                    Box::new(expr),
                    Box::new(QualifiedNew {
                        anonymous,
                        base_site,
                        grouped,
                        member,
                        name_site,
                        type_site: if types.is_some() { angle } else { type_start },
                        types,
                        type_positions,
                        args,
                        annotations,
                    }),
                );
                continue;
            }
            // Only an unparenthesized type name can qualify an enclosing
            // instance. A component after a dot may carry type annotations.
            if self.peek() == "this" {
                let mut i = first;
                let mut name = String::new();
                while i < self.pos && identifier(self.words[i].1) && self.words[i + 1].1 == "." {
                    if !name.is_empty() {
                        name.push('/');
                    }
                    name.push_str(self.words[i].1);
                    i = self.after_annotations(i + 2);
                }
                if i == self.pos {
                    self.pos += 1;
                    self.variable_use("this");
                    let dots = &qualifier_dots[..qualifier_dots.len() - 1];
                    let ty = self.named_type(first, &name, dots, None)?;
                    expr = Expr::EnclosingThis(ty, *offset);
                    continue;
                }
            }
            let after = self.after_annotations(self.pos);
            if self.peek() == "@"
                && self.statement_start == Some(start)
                && (expr.qualified_name()
                    || annotated_qualifier.is_some_and(|(_, missing)| missing))
                && identifier(self.words.get(after).map_or("", |w| w.1))
                && self.words.get(after + 1).is_some_and(|w| w.1 == ".")
            {
                // Validate the type annotations. A type name used as a qualifier has no class file
                // location.
                let issues = self.checks.enter_issues.len();
                self.type_annotations(TypeTarget::Declared)?;
                // javac's Attr.visitAnnotatedType attributes the annotations of the outer type
                // before the annotated type it selects from, and then that type.
                let group: Vec<_> = self.checks.enter_issues.drain(issues..).collect();
                let chain = *annotated_qualifier.get_or_insert((issues, false));
                let at = chain.0.min(self.checks.enter_issues.len());
                self.checks.enter_issues.splice(
                    at..at,
                    group.into_iter().map(|mut issue| {
                        issue.anchor = Some(start);
                        issue
                    }),
                );
                fn path(expr: &Expr) -> Option<String> {
                    match expr {
                        Expr::Name(name, _) => Some(name.clone()),
                        Expr::Field(owner, name, _) => Some(format!("{}/{name}", path(owner)?)),
                        _ => None,
                    }
                }
                if !chain.1
                    && let Some(path) = path(&expr)
                {
                    let name = format!("{path}/{}", self.peek());
                    let before = self.checks.enter_issues.len();
                    self.named_type(first, &name, &qualifier_dots, None)?;
                    if self.checks.enter_issues.len() > before {
                        for issue in &mut self.checks.enter_issues[before..] {
                            issue.anchor = Some(start);
                        }
                        annotated_qualifier = Some((chain.0, true));
                    }
                }
            }
            let types = if self.take("<") {
                match self.invocation_types(TypeTarget::Invocation) {
                    Ok(types) => Some(Box::new(types)),
                    Err(_) if self.resuming() => {
                        illegal = true;
                        expr = Expr::erroneous(start);
                        break;
                    }
                    Err(e) => return Err(e),
                }
            } else {
                None
            };
            if types.is_some() && self.peek() == "super" && self.words[self.pos + 1].1 == "(" {
                self.pos += 1;
                let mut args = self.explicit_constructor_args(false, *offset)?;
                args.constructor_types = types;
                expr = Expr::ConstructorInvocation(
                    ConstructorReceiver::Super(Some(Box::new(expr))),
                    args.into(),
                );
                continue;
            }
            if self.peek() == "@" {
                // javac's `ident()` fails before a type annotation that only a type may have, and
                // `term3` returns the selection.
                let here = self.words[self.pos].0;
                self.set_error_end(here);
                self.report_syntax_error_at(
                    self.previous_end(),
                    here,
                    DeclarationError::MissingIdentifier,
                );
                if types.is_some() {
                    self.illegal_expression();
                }
                illegal = true;
                expr = Expr::erroneous(start);
                break;
            }
            if types.is_some() && matches!(self.peek(), "this" | "new") {
                // javac's `term3` rejects type arguments before `this` and `new` with `illegal()`.
                self.illegal_expression();
                illegal = true;
                expr = Expr::erroneous(start);
                break;
            }
            let name = if self.peek() == "this" {
                self.report_syntax_error(self.words[self.pos].0, DeclarationError::ThisAsIdentifier);
                self.pos += 1;
                error_name(self.pos - 1)
            } else {
                self.name()?
            };
            let types = match types {
                // javac moves type arguments to the next component, where new type arguments
                // replace them.
                Some(_) if self.peek() == "." && self.words[self.pos + 1].1 == "<" => None,
                Some(_) if self.peek() != "(" => {
                    self.take(".");
                    return Err(self.illegal_start(true));
                }
                types => types,
            };
            expr = if self.peek() == "(" || types.is_some() {
                let selector = *offset;
                if grouped {
                    // The selector dot identifies the grouped receiver. The
                    // call itself uses the opening parenthesis as its site.
                    self.checks.grouped_arguments.insert(selector, start);
                }
                *offset = self.words[self.pos].0;
                let args = self.arguments_with_site(*offset, Some(receiver_start))?.0;
                self.checks
                    .call_arguments
                    .insert(*offset, args.positions.clone());
                Expr::Call(
                    Some(Box::new(expr)),
                    name,
                    args.values,
                    types,
                    Some(CallSite {
                        last: args.last,
                        end: args.end,
                        selector,
                        arguments: *offset,
                    }),
                )
            } else {
                Expr::Field(
                    Box::new(expr),
                    name,
                    Some(FieldSite {
                        selector: *offset,
                        receiver: base_site,
                    }),
                )
            };
        }
        if !illegal && self.take("::") {
            'reference: {
                let invalid_qualifier = matches!(expr, Expr::TypeQualifier(..))
                    && self.checks.enter_issues[primary_issues..]
                        .iter()
                        .any(|i| i.invalid_type_tree());
                if invalid_qualifier {
                    expr = Expr::erroneous(start);
                }
                let qualifier_end = self.pos - 1;
                let qualifier_site = *offset;
                *offset = start;
                let mut types = if self.take("<") {
                    let before = self.checks.enter_issues.len();
                    let types = match self.invocation_types(|index| TypeTarget::ReferenceArgument {
                        constructor: false,
                        index,
                    }) {
                        Ok(types) => types,
                        Err(_) if self.resuming() => {
                            illegal = true;
                            expr = Expr::erroneous(start);
                            break 'reference;
                        }
                        Err(e) => return Err(e),
                    };
                    if invalid_qualifier {
                        self.checks.enter_issues.truncate(before);
                    }
                    types
                } else {
                    InvocationTypes::default()
                };
                let name = if self.take("new") {
                    if let Expr::TypeQualifier(ty, site) = &mut expr
                        && !ty.direct_arguments().is_empty()
                    {
                        let moved = self.type_position(first, qualifier_end);
                        let start = std::mem::replace(site, moved);
                        self.move_qualifier(start, moved);
                    }
                    let constructor = match &expr {
                        Expr::ScopedName(_, Type::Object(name), _) => Some(name.as_str()),
                        Expr::Name(name, _) => Some(name.as_str()),
                        _ => None,
                    };
                    if let Some(name) = constructor {
                        self.note_constructor(name);
                    } else if !matches!(expr, Expr::TypeQualifier(Type::Array(..), _)) {
                        self.variable_use("this");
                    }
                    "<init>".into()
                } else {
                    if let Expr::TypeQualifier(ty, site) = &mut expr
                        && self.words[first].1 != "@"
                        && !ty.direct_arguments().is_empty()
                    {
                        let moved = self.type_position(first, qualifier_end);
                        let start = std::mem::replace(site, moved);
                        self.move_qualifier(start, moved);
                    }
                    self.name()?
                };
                types.annotations.splice(0..0, reference_annotations);
                for annotation in &mut types.annotations {
                    if let Some(
                        TypeTarget::Reference { constructor }
                        | TypeTarget::ReferenceArgument { constructor, .. },
                    ) = annotation.type_use.as_mut().map(|t| &mut t.target)
                    {
                        *constructor = name == "<init>";
                    }
                }
                if name == "<init>"
                    && let Expr::TypeQualifier(array @ Type::Array(..), site) = expr
                {
                    // javac attributes the rest of the body with an erroneous array type.
                    for issue in &mut self.checks.enter_issues[primary_issues..] {
                        if issue.phase == missing::Phase::Body {
                            issue.recover_missing_type();
                        }
                    }
                    expr =
                        Expr::ArrayConstructor(array, site, types.annotations.into_boxed_slice());
                } else if !matches!(expr, Expr::Erroneous(..)) {
                    let types = (!types.args.is_empty() || !types.annotations.is_empty())
                        .then(|| Box::new(types));
                    let site = if name == "<init>" && expr.constructor_value_kind().is_some() {
                        qualifier_site
                    } else {
                        start
                    };
                    expr = Expr::MethodReference(Box::new(expr), name, site, types);
                }
            }
        }
        if !illegal && matches!(self.peek(), "++" | "--") {
            let target_site = *offset;
            *offset = self.words[self.pos].0;
            let operator = *offset;
            let up = self.take("++");
            if !up {
                self.need("--")?;
            }
            expr = Expr::Increment(Box::new(expr), up, false, operator).check_write(target_site);
        }
        self.cover_expression(&expr, start, *offset);
        loop {
            let (op, width) = self.shift_operator().unwrap_or((self.peek(), 1));
            let precedence = match op {
                "<<" | ">>" | ">>>" => 8,
                "||" => 1,
                "&&" => 2,
                "|" => 3,
                "^" => 4,
                "&" => 5,
                "==" | "!=" => 6,
                "<" | ">" | "<=" | ">=" | "instanceof" => 7,
                "+" | "-" => 9,
                "*" | "/" | "%" => 10,
                _ => break,
            };
            if precedence < min {
                break;
            }
            let left_offset = *offset;
            let left_grouped = self.last_group == Some((start, self.pos));
            *offset = self.words[self.pos].0;
            self.pos += width;
            if op == "instanceof" {
                let site = TypeTestSite {
                    value: if left_grouped { start } else { left_offset },
                    target: self.words[self.pos].0,
                    operator: *offset,
                };
                expr = self.instanceof_operand(Box::new(expr), site)?;
                self.cover_expression(&expr, start, *offset);
                continue;
            }
            let right_start = self.words[self.pos].0;
            let (right, right_offset) = self.operand(precedence + 1, mode)?;
            if op == "+"
                && !left_grouped
                && self.last_group != Some((right_start, self.pos))
                && let (Expr::String(prefix), Expr::String(suffix)) = (&mut expr, &right)
            {
                prefix.push_str(suffix);
                *offset = left_offset;
                continue;
            }
            let site = OperatorSite {
                operator: *offset,
                left: if left_grouped && matches!(op, "&&" | "||") {
                    start
                } else {
                    left_offset
                },
                right: right_offset,
            };
            let left = Box::new(expr);
            let right = Box::new(right);
            expr = match op {
                "||" => Expr::Or(left, right, site),
                "&&" => Expr::And(left, right, site),
                "==" => Expr::Compare(left, Compare::Eq, right, site),
                "!=" => Expr::Compare(left, Compare::Ne, right, site),
                "<" => Expr::Compare(left, Compare::Lt, right, site),
                "<=" => Expr::Compare(left, Compare::Le, right, site),
                ">" => Expr::Compare(left, Compare::Gt, right, site),
                ">=" => Expr::Compare(left, Compare::Ge, right, site),
                _ => Expr::Binary(left, BinaryOp::from_symbol(op).unwrap(), right, site),
            };
            self.cover_expression(&expr, start, *offset);
        }
        if min == 0 && self.take("?") {
            let question = self.words[self.pos - 1].0;
            let condition_grouped = self.last_group == Some((start, self.pos - 1));
            let condition = if condition_grouped { start } else { *offset };
            *offset = question;
            let before_yes = self.switch_expressions;
            let yes_start = self.words[self.pos].0;
            let mut yes_pos = yes_start;
            let yes = self.expression(0, &mut yes_pos, mode.nested())?;
            let yes_grouped = self.last_group == Some((yes_start, self.pos));
            self.accept(":");
            let before_no = self.switch_expressions;
            let no_start = self.words[self.pos].0;
            let arm_mode = match mode {
                ExpressionMode::SwitchLabel | ExpressionMode::SwitchConditional => {
                    ExpressionMode::SwitchConditional
                }
                _ => ExpressionMode::Conditional,
            };
            let mut no_pos = no_start;
            let no = self.expression(0, &mut no_pos, arm_mode)?;
            expr = Expr::Conditional(
                Box::new(expr),
                Box::new(yes),
                Box::new(no),
                ConditionalSite {
                    grouped: false,
                    start,
                    condition,
                    question,
                    arms: [
                        ConditionalArmSite {
                            start: yes_start,
                            value: yes_pos,
                            grouped: yes_grouped,
                            may_have_switch: before_yes != before_no,
                        },
                        ConditionalArmSite {
                            start: no_start,
                            value: no_pos,
                            may_have_switch: before_no != self.switch_expressions,
                            grouped: self.last_group == Some((no_start, self.pos)),
                        },
                    ],
                },
            );
            self.cover_expression(&expr, start, *offset);
        }
        if min == 0
            && mode.allows_assignment()
            && let Some(op) = self
                .peek()
                .strip_suffix('=')
                .and_then(BinaryOp::from_symbol)
        {
            let left = *offset;
            *offset = self.words[self.pos].0;
            self.pos += 1;
            let (rhs, right) = self.operand(0, mode)?;
            let site = OperatorSite {
                operator: *offset,
                left,
                right,
            };
            expr = Expr::Compound(Box::new(expr), op, Box::new(rhs), site).check_write(left);
            self.cover_expression(&expr, start, *offset);
            return Ok(expr);
        }
        if min == 0 && mode.allows_assignment() && self.take("=") {
            let target_site = *offset;
            *offset = self.words[self.pos - 1].0;
            if let Expr::Name(name, _) = &expr
                && let Some((_, written)) =
                    self.catch_writes.iter_mut().rev().find(|(n, _)| n == name)
            {
                *written = true;
            }
            expr = Expr::Assign(
                Box::new(expr),
                Box::new(self.located_expr_in(mode)?),
                *offset,
            )
            .check_write(target_site);
            self.cover_expression(&expr, start, *offset);
        }
        Ok(expr)
    }
}
