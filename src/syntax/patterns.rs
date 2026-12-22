use super::*;

/// Modifiers javac reads before a pattern or local declaration, in flag bit order.
pub(super) const MODIFIERS: [(&str, u16); 11] = [
    ("public", PUBLIC),
    ("private", PRIVATE),
    ("protected", PROTECTED),
    ("static", STATIC),
    ("final", FINAL),
    ("synchronized", 0x20),
    ("volatile", VOLATILE),
    ("transient", TRANSIENT),
    ("native", NATIVE),
    ("abstract", ABSTRACT),
    ("strictfp", STRICTFP),
];

pub(super) struct PatternModifiers {
    annotations: Vec<Annotation>,
    flags: u16,
    /// Start of the pattern including modifiers and annotations (javac's position).
    start: usize,
}

impl Parser<'_> {
    /// Whether a `case` label starts with a pattern: modifiers, or javac's `analyzePattern`.
    pub(super) fn pattern_start(&self) -> bool {
        if self.peek() == "@" && !self.annotation_declaration()
            || MODIFIERS.iter().any(|(m, _)| *m == self.peek())
        {
            return true;
        }
        let release = self.source.compiler_release;
        let names_end = release >= 22 || crate::versions::jdk21_update(release, 1);
        let word = |pos| self.words.get(pos).map_or("", |&(_, w)| w);
        let name = |w| identifier(w) || matches!(w, "_" | "assert" | "enum");
        let mut pos = self.pos;
        let mut parens = 0i32;
        let mut types = 0i32;
        let mut pattern = false;
        loop {
            let next = word(pos + 1);
            match word(pos) {
                "_" if types == 0 && matches!(next, "," | ")") => return true,
                w if name(w) || primitive_keyword(w) => {
                    if types == 0 && name(next) {
                        if parens == 0 {
                            return true;
                        }
                        pattern = true;
                    } else if names_end
                        && w != "_"
                        && types == 0
                        && parens == 0
                        && matches!(next, "->" | ",")
                    {
                        return false;
                    }
                }
                "final" if parens > 0 && self.source.javac_21_0_3() => return true,
                "." | "?" | "extends" | "super" | "," => {}
                // `<<` is one token in javac.
                "<" if self.words[pos + 1] == (self.words[pos].0 + 1, "<") => return pattern,
                "<" => types += 1,
                ">" => {
                    types -= 1;
                    if types < 0 || types == 0 && (next != "." || release <= 21) {
                        return types == 0 && (name(next) || next == "(");
                    }
                }
                "@" => {
                    let Some(end) = super::annotations::after_annotation(&self.words, pos) else {
                        return pattern;
                    };
                    pos = end;
                    continue;
                }
                "[" if next == "]" => {
                    if name(word(pos + 2)) {
                        return true;
                    }
                    pos += 1;
                }
                "(" if next == ")" => return !(parens != 0 && word(pos + 2) == "->"),
                "(" => parens += 1,
                ")" => {
                    parens -= 1;
                    if release >= 24 && parens == 0 && types == 0 && next == "when" {
                        return true;
                    }
                }
                "->" => return parens <= 0 && pattern,
                _ => return pattern,
            }
            pos += 1;
        }
    }

    pub(super) fn pattern_modifiers(&mut self) -> Result<PatternModifiers> {
        let start = self.words[self.pos].0;
        let mut annotations = self.annotations()?;
        let mut flags = 0;
        while let Some(&(_, flag)) = MODIFIERS.iter().find(|(m, _)| *m == self.peek()) {
            if flags & flag != 0 {
                self.declaration_errors
                    .push((self.words[self.pos].0, DeclarationError::RepeatedModifier));
            }
            flags |= flag;
            self.pos += 1;
            self.extend_annotations(&mut annotations)?;
        }
        self.reject_modifiers(flags & !FINAL);
        Ok(PatternModifiers {
            annotations,
            flags,
            start,
        })
    }

    /// javac's `optFinal`: modifiers and annotations, with `final` as the only legal flag.
    pub(super) fn optional_final(&mut self) -> Result<(Vec<Annotation>, bool)> {
        let modifiers = self.pattern_modifiers()?;
        Ok((modifiers.annotations, modifiers.flags & FINAL != 0))
    }

    /// Reports the lowest illegal flag at the next token, like javac.
    pub(super) fn reject_modifiers(&mut self, flags: u16) {
        if flags == 0 {
            return;
        }
        let lowest = flags & flags.wrapping_neg();
        let (name, _) = MODIFIERS.iter().find(|(_, f)| *f == lowest).unwrap();
        self.declaration_errors.push((
            self.words[self.pos].0,
            DeclarationError::ModifierNotAllowed((*name).into()),
        ));
    }

    pub(super) fn instanceof_operand(
        &mut self,
        value: Box<Expr>,
        mut site: TypeTestSite,
    ) -> Result<Expr> {
        if self.peek() == "(" {
            self.require_feature("pattern.switch", self.pos, 21);
            return Ok(Expr::Matches(value, self.pattern()?, site));
        }
        if self.instanceof_pattern_follows() {
            let modifiers = self.pattern_modifiers()?;
            let type_start = self.pos;
            if self.source.compiler_release < 23 {
                site.target = self.words[type_start].0;
            }
            if self.peek() == "(" {
                let pattern = self.pattern_after_modifiers(modifiers, false)?;
                return Ok(Expr::Matches(value, pattern, site));
            }
            if let Some(end) = self.pattern_type_end(type_start)
                && self.binding_start(end)
            {
                if identifier(self.words[end].1) {
                    self.require_feature("pattern.matching.instanceof", end, 16);
                }
                let pattern = self.pattern_after_modifiers(modifiers, false)?;
                return Ok(Expr::Matches(value, pattern, site));
            }
            if modifiers.flags & !FINAL == 0 {
                self.reject_modifiers(modifiers.flags);
            }
        }
        let first_issue = self.checks.enter_issues.len();
        let mut annotations = vec![];
        let ty = self.locate_type_arguments(Some(TypeUseSite::At(site.operator)), |p| {
            p.positioned_type(&mut annotations, TypeTarget::InstanceOf, false)
        })?;
        for issue in &mut self.checks.enter_issues[first_issue..] {
            issue.recover_missing_type();
        }
        self.expression_annotations(&annotations, site.operator, 0);
        Ok(Expr::InstanceOf(
            value,
            ty,
            annotations.into_boxed_slice(),
            site,
        ))
    }

    fn pattern_type_end(&self, pos: usize) -> Option<usize> {
        if self.words[pos].1 == "void" {
            return Some(pos + 1);
        }
        self.skip_type(pos)
    }

    fn binding_start(&self, pos: usize) -> bool {
        matches!(self.words[pos].1, "(" | "_") || identifier(self.words[pos].1)
    }

    /// Determines without advancing whether `instanceof` is followed by a pattern.
    fn instanceof_pattern_follows(&self) -> bool {
        let mut pos = self.pos;
        loop {
            match self.words[pos].1 {
                "@" if self.words[pos + 1].1 != "interface" => {
                    let Some(end) = super::annotations::after_annotation(&self.words, pos) else {
                        return false;
                    };
                    pos = end;
                }
                word if MODIFIERS.iter().any(|(m, _)| *m == word) => return true,
                _ => break,
            }
        }
        self.words[pos].1 == "("
            || self
                .pattern_type_end(pos)
                .is_some_and(|end| self.binding_start(end))
    }

    fn skip_type_annotations(&self, mut pos: usize) -> Option<usize> {
        while self.words[pos].1 == "@" {
            pos = super::annotations::after_annotation(&self.words, pos)?;
        }
        Some(pos)
    }

    pub(super) fn skip_type(&self, pos: usize) -> Option<usize> {
        let mut pos = self.skip_type_annotations(pos)?;
        let word = self.words[pos].1;
        if !identifier(word)
            && !matches!(
                word,
                "int" | "byte" | "short" | "char" | "boolean" | "long" | "double" | "float"
            )
        {
            return None;
        }
        pos += 1;
        loop {
            if self.words[pos].1 == "<" {
                pos = self.type_arguments_end(pos)?;
            }
            if self.words[pos].1 != "." {
                break;
            }
            pos = self.skip_type_annotations(pos + 1)?;
            if !identifier(self.words[pos].1) {
                return None;
            }
            pos += 1;
        }
        loop {
            let after = self.skip_type_annotations(pos)?;
            if self.words[after].1 != "[" || self.words[after + 1].1 != "]" {
                return Some(pos);
            }
            pos = after + 2;
        }
    }

    /// Pattern after `instanceof` or in a `case` label.
    pub(super) fn pattern(&mut self) -> Result<Pattern> {
        let modifiers = self.pattern_modifiers()?;
        // A `_` label is javac's `AnyPattern`, of the selector's type, at the next token.
        if self.peek() == "_" && self.take_unnamed(self.pos + 1) {
            let name_offset = self.words[self.pos].0;
            return Ok(Pattern::Bind(
                Box::new(LocalDecl {
                    type_offset: name_offset,
                    identity_span: None,
                    erroneous_type: false,
                    name_in_initializer: false,
                    name_offset,
                    annotations: vec![],
                    name: "_".into(),
                    ty: None,
                    readonly: false,
                }),
                modifiers.start,
            ));
        }
        self.pattern_after_modifiers(modifiers, false)
    }

    /// Offset of the `<` opening the type arguments of the type ending before the current `(`.
    fn type_arguments_offset(&self, type_start: usize) -> Option<usize> {
        let mut depth = 0usize;
        let mut found = None;
        for (offset, word) in &self.words[type_start..self.pos - 1] {
            match *word {
                "<" => {
                    if depth == 0 {
                        found = Some(*offset);
                    }
                    depth += 1;
                }
                w if !w.is_empty() && w.bytes().all(|b| b == b'>') => {
                    depth = depth.saturating_sub(w.len());
                }
                _ => {}
            }
        }
        found
    }

    pub(super) fn pattern_after_modifiers(
        &mut self,
        modifiers: PatternModifiers,
        nested: bool,
    ) -> Result<Pattern> {
        if let Some(sites) = &mut self.checks.coverage_sites {
            sites.patterns.push(self.words[self.pos].0);
        }
        let PatternModifiers {
            mut annotations,
            flags,
            start: offset,
        } = modifiers;
        let type_start = self.pos;
        let first_issue = self.checks.enter_issues.len();
        let var_record = self.peek() == "var" && self.words[self.pos + 1].1 == "(";
        let bare = nested && self.peek() == "_";
        let inferred = bare || nested && self.peek() == "var" && !var_record;
        if inferred && self.peek() == "var" {
            self.pos += 1;
            while self.peek() == "[" && self.words[self.pos + 1].1 == "]" {
                self.pos += 2;
            }
        }
        let void = self.peek() == "void";
        let missing_type =
            self.peek() == "(" || nested && !inferred && matches!(self.peek(), "," | ")");
        let ty = if missing_type {
            self.report_syntax_error(
                self.words[type_start].0,
                DeclarationError::MissingPatternType,
            );
            None
        } else if inferred {
            None
        } else if var_record {
            // A nested `var(..)` has no deconstructor (Attr reports the error). Elsewhere `var` is
            // invalid here.
            if !nested {
                self.var_type_error(self.pos, RestrictedUse::Here);
            }
            self.pos += 1;
            None
        } else if self.take_void_parameter(self.words[self.pos].0) {
            (!nested).then(|| Type::Object("java/lang/Object".into()))
        } else {
            self.allow_restricted_type = nested && self.peek() == "var";
            match self.locate_type_arguments(None, |p| {
                p.positioned_type(&mut annotations, TypeTarget::Declared, false)
            }) {
                Ok(ty) => Some(ty),
                // javac's `illegal()` takes no token, and the missing name is at the same one.
                Err(_)
                    if self.pos == type_start
                        && matches!(
                            self.syntax_error,
                            Some((_, _, DeclarationError::IllegalStartOfType))
                        )
                        && self.recover_syntax_error() =>
                {
                    None
                }
                Err(error) => return Err(error),
            }
        };
        if self.take("(") {
            let open = self.words[self.pos - 1].0;
            if !missing_type {
                self.require_feature("deconstruction.patterns", self.pos - 1, 21);
            }
            // Attr attributes the rest of the body with an erroneous deconstructor type.
            for issue in &mut self.checks.enter_issues[first_issue..] {
                issue.recover_missing_type();
            }
            // Wrong arity makes javac's deconstructor type erroneous.
            let wrong_arity = self.type_arguments_offset(type_start).is_some_and(|at| {
                self.checks.enter_issues[first_issue..]
                    .iter()
                    .any(|issue| issue.arity_at(at))
            });
            let components = self.component_patterns();
            if let Some(offset) = annotations
                .iter()
                .find(|a| a.type_use.is_none())
                .and_then(|a| a.offset)
            {
                self.declaration_errors
                    .push((offset, DeclarationError::RecordPatternAnnotation));
            }
            if self.source.javac_21_0_3() && flags & FINAL != 0 {
                self.declaration_errors
                    .push((offset, DeclarationError::ModifierNotAllowed("final".into())));
            }
            for offset in annotations
                .iter()
                .filter(|a| a.type_use.is_some())
                .filter_map(|a| a.offset)
            {
                self.declaration_errors
                    .push((offset, DeclarationError::RecordPatternAnnotation));
            }
            let qualified = match &ty {
                // javac names the erroneous type after the resolved owner.
                Some(Type::Object(name)) => self.checks.enter_issues[first_issue..]
                    .iter()
                    .filter_map(|issue| issue.missing_member())
                    .find_map(|(simple, owner)| {
                        let at = format!("/{simple}");
                        let index = name.match_indices(&at).map(|(i, _)| i).find(|&i| {
                            matches!(name[i + at.len()..].chars().next(), None | Some('/'))
                        })?;
                        Some(Type::Object(
                            format!("{}{}", owner.replace('$', "/"), &name[index..]).into(),
                        ))
                    }),
                _ => None,
            };
            let ty = match qualified.or(ty) {
                Some(_) if wrong_arity => RecordPatternType::Erroneous("<any>"),
                Some(ty) => RecordPatternType::Named(ty),
                None if missing_type => RecordPatternType::Erroneous("<any>"),
                None if var_record && !nested => RecordPatternType::Erroneous("var"),
                None if var_record => RecordPatternType::Var,
                None => return Err("expected record type".into()),
            };
            return Ok(Pattern::Record(Box::new(RecordPattern {
                ty,
                components: components?,
                span: offset..self.previous_end(),
                open,
            })));
        }
        if let Some(ty) = &ty {
            self.record_identity_type(ty, type_start);
            self.raw_type_use(type_start, ty, &[])?;
        }
        let name_offset = self.words[self.pos].0;
        let modifier_issues = first_issue
            - self.checks.enter_issues[..first_issue]
                .iter()
                .rev()
                .take_while(|i| i.offset >= offset)
                .count();
        let type_offset = self.words[type_start].0;
        self.local_variable_issues(modifier_issues, first_issue, type_offset, name_offset);
        let name = if self.take_unnamed(self.pos + usize::from(bare)) {
            "_".into()
        } else if nested && matches!(self.peek(), ")" | ",") {
            if !missing_type {
                self.expected_after_token(DeclarationError::MissingBindingName);
            }
            error_name(self.pos)
        } else if !identifier(self.peek()) && !matches!(self.peek(), "enum" | "assert" | "") {
            self.missing(&["<identifier>"]);
            error_name(self.pos)
        } else {
            let name = self.name()?;
            self.note_initializer_name(&name);
            name
        };
        self.variable_annotations(&annotations, &name, "LOCAL_VARIABLE", ty.is_some());
        let erroneous_type = self.recover_local_type(type_start, first_issue) || void;
        Ok(Pattern::Bind(
            Box::new(LocalDecl {
                type_offset: self.words[type_start].0,
                identity_span: None,
                erroneous_type,
                name_in_initializer: false,
                name_offset,
                annotations,
                name,
                ty,
                readonly: flags & FINAL != 0,
            }),
            offset,
        ))
    }

    pub(super) fn component_patterns(&mut self) -> Result<Vec<Pattern>> {
        let mut result = vec![];
        if self.take(")") {
            return Ok(result);
        }
        loop {
            let modifiers = self.pattern_modifiers()?;
            result.push(self.pattern_after_modifiers(modifiers, true)?);
            if !self.take(",") {
                // javac's `accept(RPAREN)` after the last component.
                self.accept(")");
                return Ok(result);
            }
        }
    }
}
