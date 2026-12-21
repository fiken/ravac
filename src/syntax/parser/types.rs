//! Type syntax: names, type arguments, dimensions and type expressions.

use super::*;

impl<'a> Parser<'a> {
    pub(in crate::syntax) fn type_identifier(&mut self) -> Result<String> {
        self.restricted_type_warning(self.pos);
        if let Some(keyword) = ["enum", "assert"].into_iter().find(|k| *k == self.peek()) {
            let offset = self.words[self.pos].0;
            return Err(self.syntax_failure(offset, DeclarationError::KeywordAsIdentifier(keyword)));
        }
        if !identifier(self.peek()) {
            return Err(self.expected(&["<identifier>"]));
        }
        if !type_identifier(self.peek(), self.release) {
            return Err(format!("expected type identifier, found '{}'", self.peek()));
        }
        self.name()
    }
    pub(in crate::syntax) fn type_base(&mut self) -> Result<String> {
        let primitive = match self.peek() {
            "int" => "I",
            "byte" => "B",
            "char" => "C",
            "boolean" => "Z",
            "short" => "S",
            "long" => "J",
            "double" => "D",
            "float" => "F",
            _ => "",
        };
        if !primitive.is_empty() {
            self.pos += 1;
            return Ok(primitive.into());
        }
        Ok(["L", &self.type_name()?, ";"].concat())
    }
    fn type_prefix(&mut self) -> Result<Type> {
        let mut annotations = vec![];
        let ty = self.declared_prefix_at(&mut annotations, None, false)?;
        if !annotations.is_empty() {
            return Err("type annotations in this expression are unsupported".into());
        }
        Ok(ty)
    }
    fn dimensions(&mut self) -> Result<usize> {
        let mut n = 0;
        while self.take("[") {
            self.need("]")?;
            n += 1;
        }
        Ok(n)
    }
    fn ty(&mut self) -> Result<Type> {
        crate::check_stack();
        let ty = self.type_prefix()?;
        ty.with_dimensions(self.dimensions()?)
    }
    pub(in crate::syntax) fn end_of_name(&self) -> usize {
        self.end_of_name_at(self.pos)
    }
    pub(in crate::syntax) fn end_of_name_at(&self, start: usize) -> usize {
        let mut end = start + 1;
        while matches!(self.words.get(end..end+2), Some([(_, "."), (_, next)]) if identifier(next))
        {
            end += 2;
        }
        end
    }
    /// Parse `(A & B) x` as an intersection cast when `&` follows the type and an operand follows
    /// `)`.
    pub(super) fn array_cast_bound(&mut self, start: usize, ty: &Type) -> bool {
        if !matches!(ty, Type::Array(..)) {
            return false;
        }
        let Some(bracket) = (start..self.pos).find(|&i| self.words[i].1 == "[") else {
            return false;
        };
        let found = (self.lookup.print_type)(ty);
        self.invalid_type_use(
            self.words[bracket].0,
            DeclarationError::InvalidSupertype(found),
        );
        true
    }

    /// javac's `checkIntersection`: bounds after the first must be distinct interfaces.
    /// Returns whether the bound made the cast erroneous.
    /// Position of a type tree without its last type arguments, like javac's `checkBase`.
    pub(crate) fn type_clazz_position(&self, start: usize, end: usize) -> usize {
        let mut depth = 0usize;
        let mut position = self.words[start].0;
        for &(offset, token) in &self.words[start..end] {
            match token {
                "<" => depth += 1,
                ">" => depth = depth.saturating_sub(1),
                ">>" => depth = depth.saturating_sub(2),
                ">>>" => depth = depth.saturating_sub(3),
                "." if depth == 0 => position = offset,
                _ => {}
            }
        }
        position
    }

    pub(super) fn interface_cast_bound(&mut self, start: usize, bound: &Type, prior: &[Type]) -> Result<bool> {
        let (Type::Object(name) | Type::Parameterized(name, _)) = bound else {
            return Ok(false);
        };
        let Some(flags) = (self.lookup.flags)(name)? else {
            return Ok(false);
        };
        // The position of the outermost type tree: its last type arguments or member select.
        let mut depth = 0usize;
        let mut position = self.words[start].0;
        for &(offset, token) in &self.words[start..self.pos] {
            match token {
                "<" => {
                    if depth == 0 {
                        position = offset;
                    }
                    depth += 1;
                }
                ">" => depth = depth.saturating_sub(1),
                ">>" => depth = depth.saturating_sub(2),
                ">>>" => depth = depth.saturating_sub(3),
                "." if depth == 0 => position = offset,
                _ => {}
            }
        }
        if flags & INTERFACE == 0 {
            let position = self.type_clazz_position(start, self.pos);
            self.invalid_type_use(position, DeclarationError::InterfaceExpected);
            return Ok(true);
        }
        if prior
            .iter()
            .any(|t| t.class_name().as_deref() == Some(name.as_str()))
        {
            self.invalid_type_use(position, DeclarationError::RepeatedInterface);
        }
        Ok(false)
    }

    /// javac's position for the type starting at `start`. Use the last `.` of a qualified name or
    /// the `<` or `[` following the name.
    pub(super) fn first_type_argument_site(&self, mut start: usize) -> usize {
        let word = |i: usize| self.words.get(i).map_or("", |t| t.1);
        let mut site = self.words[start].0;
        start += 1;
        while word(start) == "." && identifier(word(start + 1)) {
            site = self.words[start].0;
            start += 2;
        }
        if matches!(word(start), "<" | "[") {
            site = self.words[start].0;
        }
        site
    }

    /// Whether `[` follows the type starting at `start`, as in array creation.
    pub(super) fn array_after_type(&self, mut start: usize) -> bool {
        loop {
            start = self.after_annotations(start);
            match self.words.get(start).map(|t| t.1) {
                Some(word) if identifier(word) => start += 1,
                _ => return false,
            }
            if let Some(end) = self.type_arguments_end(start) {
                start = end;
            }
            match self.words.get(start).map(|t| t.1) {
                Some(".") => start += 1,
                Some("[" | "@") => return true,
                _ => return false,
            }
        }
    }
    pub(in crate::syntax) fn type_arguments_end(&self, start: usize) -> Option<usize> {
        if self.words.get(start)?.1 != "<" {
            return None;
        }
        let mut depth = 1;
        let mut parens = 0;
        for (i, &(_, token)) in self.words.iter().enumerate().skip(start + 1) {
            match token {
                "(" => parens += 1,
                ")" if parens > 0 => parens -= 1,
                _ if parens > 0 => {}
                "?" if !matches!(
                    self.words.get(i + 1).map(|t| t.1),
                    Some("extends" | "super" | "," | ">")
                ) =>
                {
                    break;
                }
                "<" => depth += 1,
                ">" => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(i + 1);
                    }
                }
                ":" | "->" | ")" | ";" | "{" | "}" | "&&" | "||" => break,
                _ => {}
            }
        }
        None
    }
    /// javac's `isUnboundMemberRef`: whether the `<` at `pos` starts type arguments of a method
    /// reference's qualifier.
    fn unbound_member_reference(&self, pos: usize) -> bool {
        if self.words[pos].1 != "<" {
            return false;
        }
        let mut depth = 0;
        let mut i = pos;
        loop {
            match self.words[i].1 {
                "(" => match self.parens_end(i) {
                    Some(end) => i = end,
                    None => return false,
                },
                "<" => depth += 1,
                ">" => {
                    depth -= 1;
                    if depth == 0 {
                        return matches!(self.words[i + 1].1, "." | "[" | "::");
                    }
                }
                "_" | "?" | "extends" | "super" | "." | "]" | "[" | "," | "@" => {}
                "void" => return false,
                word if identifier(word) || primitive_keyword(word) => {}
                _ => return false,
            }
            i += 1;
        }
    }

    /// Index of the `)` closing the `(` at `open`.
    fn parens_end(&self, open: usize) -> Option<usize> {
        let mut depth = 0;
        for (i, &(_, token)) in self.words.iter().enumerate().skip(open) {
            match token {
                "(" => depth += 1,
                ")" if depth == 1 => return Some(i),
                ")" => depth -= 1,
                _ => {}
            }
        }
        None
    }

    pub(super) fn type_expression_end(&self, name_end: usize) -> (usize, usize) {
        let mut type_end = name_end;
        let mut array_annotations = true;
        while let Some(after) = self.type_arguments_end(type_end) {
            if type_end == name_end {
                // These suffixes distinguish the first type argument list from a comparison.
                array_annotations = matches!(self.words[after].1, "." | "[" | "::");
            }
            type_end = after;
            while matches!(self.words.get(type_end..type_end+2), Some([(_, "."), (_, member)]) if identifier(member))
            {
                type_end += 2;
            }
        }
        let mut end = type_end;
        loop {
            let dimension = if self.words[end].1 == "@" && array_annotations {
                self.after_annotations(end)
            } else {
                end
            };
            if !matches!(
                self.words.get(dimension..dimension + 2),
                Some([(_, "["), (_, "]")])
            ) {
                return (type_end, end);
            }
            end = dimension + 2;
        }
    }

    pub(super) fn type_expression(
        &mut self,
        reference_annotations: &mut Vec<Annotation>,
    ) -> Result<Option<Expr>> {
        if !identifier(self.peek()) && !primitive_keyword(self.peek()) {
            return Ok(None);
        }
        let start = self.words[self.pos].0;
        let name_end = self.end_of_name();
        if matches!(
            self.words.get(name_end..name_end + 2),
            Some([(_, "."), (_, "super")])
        ) && self.words.get(name_end + 2).is_none_or(|w| w.1 != "(")
        {
            let dot = self.words[name_end].0;
            let owner = self.type_name()?;
            self.pos += 2;
            self.variable_use("this");
            return Ok(Some(Expr::Super(Some(owner), dot)));
        }
        // `X.@A Y.super.m()`: javac's `term3` reads the annotated qualifier as a type.
        let mut qualifier_end = name_end;
        while matches!(
            self.words.get(qualifier_end..qualifier_end + 2),
            Some([(_, "."), (_, "@")])
        ) {
            let next = self.after_annotations(qualifier_end + 1);
            if !identifier(self.words[next].1) {
                break;
            }
            qualifier_end = self.end_of_name_at(next);
        }
        if qualifier_end != name_end
            && self.statement_start == Some(start)
            && matches!(
                self.words.get(qualifier_end..qualifier_end + 2),
                Some([(_, "."), (_, "super")])
            )
            && self.words.get(qualifier_end + 2).is_none_or(|w| w.1 != "(")
        {
            let dot = self.words[qualifier_end].0;
            let first = self.pos;
            let mut name = String::new();
            let mut dots = vec![];
            loop {
                name.push_str(&self.name()?);
                if self.pos >= qualifier_end {
                    break;
                }
                dots.push(self.pos);
                self.pos += 1;
                // javac resolves these annotations but never checks where they apply.
                self.annotations()?;
                name.push('/');
            }
            let owner = self.named_type(first, &name, &dots, None)?;
            self.pos += 2;
            self.variable_use("this");
            return Ok(Some(Expr::Super(Some(owner), dot)));
        }
        let (type_end, end) = self.type_expression_end(name_end);
        if self.peek() == "void" && end != name_end {
            // javac's `term3` takes only `void.class`.
            return Ok(None);
        }
        let reference = self.words.get(end).is_some_and(|t| t.1 == "::");
        if reference
            && end == name_end
            && self.words[self.pos..name_end]
                .iter()
                .any(|t| t.1 == "yield")
            && self
                .words
                .get(self.type_arguments_end(end + 1).unwrap_or(end + 1))
                .is_some_and(|t| t.1 == "new")
        {
            let pos = self.pos;
            let name = self.dotted_name()?;
            if name == "yield"
                && !self.type_variables.contains_key(&name)
                && !self
                    .imports
                    .resolve_qualified(
                        self.package.trim_end_matches('/'),
                        &name,
                        self.lookup,
                        None,
                        ImportPhase::Attr,
                    )?
                    .1
            {
                self.restricted_yield_reference(start, true);
                if self.release < 14 {
                    self.missing_type(pos, &name, false, &[])?;
                }
                return Ok(Some(Expr::erroneous(start)));
            }
            self.qualified_access(pos, &name, &[], None, false)?;
            self.pos = pos;
        }
        let primitive = self.peek() != "void" && primitive_keyword(self.peek());
        if reference && (end != name_end || primitive) {
            self.allow_restricted_type = self.peek() == "yield";
            self.restricted_names = RestrictedNames::Unchecked;
            let (ty, applications) = self.with_type_applications(self.locate_bounds, |p| {
                p.positioned_type(
                    reference_annotations,
                    TypeTarget::Reference { constructor: false },
                    false,
                )
            })?;
            let site = if matches!(ty, Type::Array(..)) && !ty.reifiable() {
                self.words[type_end].0
            } else {
                start
            };
            if !applications.is_empty() {
                self.checks
                    .type_applications
                    .insert(TypeUseSite::Qualifier(site), applications.into());
            }
            return Ok(Some(Expr::TypeQualifier(ty, site)));
        }
        if self.unbound_member_reference(name_end) {
            // javac's `term3` reads the qualifier of `A<T>::m`, where `::` is missing.
            self.pos = self.type_arguments_end(name_end).unwrap_or(end);
            let mut error = DeclarationError::MissingExpression;
            while self.take(".") {
                error = DeclarationError::IllegalStartOfType;
                if identifier(self.peek()) {
                    self.pos += 1;
                } else {
                    self.missing(&["<identifier>"]);
                }
                self.pos = self.type_arguments_end(self.pos).unwrap_or(self.pos);
            }
            while self.take("[") {
                self.accept("]");
            }
            let here = self.words[self.pos].0;
            self.set_error_end(here);
            self.report_syntax_error(here, error);
            return Ok(Some(Expr::erroneous(start)));
        }
        if primitive && type_end == name_end && self.words[end].1 != "." {
            // javac's `bracketsSuffix` keeps the type and goes on after it.
            self.pos = end;
            while self.take("[") {
                self.accept("]");
            }
            let here = self.words[self.pos].0;
            self.set_error_end(here);
            self.report_syntax_error(here, DeclarationError::DotClassExpected);
            return Ok(Some(Expr::erroneous(start)));
        }
        if type_end != name_end
            || !matches!(self.words.get(end..end + 2), Some([(_, "."), (_, "class")]))
        {
            return Ok(None);
        }
        let ty = if self.take("void") {
            Type::Void
        } else {
            self.allow_restricted_type = self.peek() == "yield";
            self.restricted_names = RestrictedNames::Unchecked;
            let ty = self.ty();
            self.restricted_names = RestrictedNames::Tree;
            ty?
        };
        let mut element = &ty;
        while let Type::Array(inner, _) = element {
            element = inner;
        }
        if matches!(element, Type::Variable(..)) {
            let dot = self.words[self.pos].0;
            if let Some(errors) = &mut self.annotation_literal_errors {
                errors.push(dot);
            } else {
                self.invalid_type_use(dot, DeclarationError::TypeVariableDereference);
                // javac gives the literal an erroneous type.
                self.pos += 2;
                return Ok(Some(Expr::erroneous(dot)));
            }
        }
        // Erase an implicitly parameterized enclosing type (`Inner.class` in a generic class).
        let ty = if ty.reifiable() { ty } else { ty.erased() };
        self.pos += 2;
        Ok(Some(Expr::ClassLiteral(
            ty,
            Some(self.words[self.pos - 2].0),
        )))
    }
    /// javac rejects the annotations in `@A int.class` and `String @A [].class` but reads the
    /// literal.
    pub(super) fn annotated_class_literal(&mut self) -> Result<Option<Expr>> {
        let words = self.words;
        let word = |i: usize| words.get(i).map_or("", |w| w.1);
        let mut annotated = false;
        let mut skip_annotations = |i: &mut usize| {
            let end = self.after_annotations(*i);
            annotated |= end != *i;
            *i = end;
        };
        let mut i = self.pos;
        skip_annotations(&mut i);
        let base = i;
        let primitive = primitive_keyword(word(i));
        if !identifier(word(i)) && !primitive {
            return Ok(None);
        }
        i += 1;
        while word(i) == "." && identifier(word(i + 1)) {
            i += 2;
        }
        let mut dimensions = 0;
        loop {
            skip_annotations(&mut i);
            if word(i) == "[" && word(i + 1) == "]" {
                dimensions += 1;
                i += 2;
            } else {
                break;
            }
        }
        if !annotated || word(i) != "." || word(i + 1) != "class" {
            return Ok(None);
        }
        // javac accepts only `.class` as the final selector after type annotations.
        let error = if word(i + 2) == "." {
            (words[self.pos].0, DeclarationError::MissingExpression)
        } else {
            (words[i + 2].0, DeclarationError::AnnotatedClassLiteral)
        };
        self.declaration_errors.push(error);
        self.pos = base;
        let ty = if self.take("void") {
            Type::Void
        } else {
            let base = self.type_base()?;
            finish_type(base, vec![], dimensions, &self.type_variables)?
        };
        self.pos = i + 2;
        Ok(Some(Expr::ClassLiteral(
            ty,
            Some(self.words[self.pos - 2].0),
        )))
    }
    pub(in crate::syntax) fn lexical_type_variable(&self, name: &str) -> Result<Option<&TypeVariable>> {
        let Some(variable) = self.type_variables.get(name) else {
            return Ok(None);
        };
        Ok(self
            .imports
            .lexical_type(name, self.lookup, Some(variable))?
            .is_none()
            .then_some(variable))
    }

    pub(in crate::syntax) fn type_name(&mut self) -> Result<String> {
        let start = self.pos;
        let name = self.dotted_name()?;
        self.named_type(start, &name, &[], None)
    }
    pub(in crate::syntax) fn dotted_name(&mut self) -> Result<String> {
        let end = self.end_of_name();
        let mut name = self.name()?;
        while self.pos < end {
            self.need(".")?;
            name.push('/');
            name.push_str(&self.name()?);
        }
        Ok(name)
    }
    pub(in crate::syntax) fn qualified(&self, name: &str) -> Result<String> {
        self.imports
            .resolve(self.package.trim_end_matches('/'), name, self.lookup)
    }
}
