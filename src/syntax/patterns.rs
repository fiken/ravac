use super::*;

/// Modifikatorene javac leser foran et mønster, i rekkefølgen til flaggbitene.
const MODIFIERS: [(&str, u16); 11] = [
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
    /// Der mønsteret begynner, med modifikatorer og annotasjoner (javacs posisjon).
    start: usize,
}

impl Parser<'_> {
    /// Om en `case`-etikett begynner med et mønster og ikke et uttrykk.
    pub(super) fn pattern_start(&self) -> bool {
        self.peek() == "@" && !self.annotation_declaration()
            || MODIFIERS.iter().any(|(m, _)| *m == self.peek())
            || self
                .skip_type(self.pos)
                .is_some_and(|end| self.binding_start(end))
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

    /// Rapporterer det laveste ulovlige flagget ved neste token, slik javac gjør.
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
        site: TypeTestSite,
    ) -> Result<Expr> {
        if self.instanceof_pattern_follows() {
            let modifiers = self.pattern_modifiers()?;
            let type_start = self.pos;
            if let Some(end) = self.skip_type(type_start)
                && self.binding_start(end)
            {
                if identifier(self.words[end].1) {
                    self.require_feature("pattern.matching.instanceof", end, 16);
                }
                let pattern = self.pattern_after_modifiers(modifiers, false)?;
                if let Pattern::Bind(LocalDecl { ty: Some(ty), .. }, _) = &pattern {
                    self.require_reference_type(type_start, ty);
                }
                return Ok(Expr::Matches(value, pattern, site));
            }
            if modifiers.flags & !FINAL == 0 {
                self.reject_modifiers(modifiers.flags);
            }
        }
        let type_start = self.pos;
        let mut annotations = vec![];
        let ty = self.locate_type_arguments(Some(TypeUseSite::At(site.operator)), |p| {
            p.positioned_type(&mut annotations, TypeTarget::InstanceOf, false)
        })?;
        self.require_reference_type(type_start, &ty);
        Ok(Expr::InstanceOf(
            value,
            ty,
            annotations.into_boxed_slice(),
            site,
        ))
    }

    fn require_reference_type(&mut self, start: usize, ty: &Type) {
        if !ty.reference() {
            self.declaration_errors.push((
                self.words[start].0,
                DeclarationError::ReferenceTypeRequired(self.words[start].1.into()),
            ));
        }
    }

    fn binding_start(&self, pos: usize) -> bool {
        matches!(self.words[pos].1, "(" | "_") || identifier(self.words[pos].1)
    }

    /// Avgjør uten å lese videre om `instanceof` følges av et mønster og ikke bare en type.
    fn instanceof_pattern_follows(&self) -> bool {
        let mut pos = self.pos;
        loop {
            match self.words[pos].1 {
                "@" if self.words[pos + 1].1 != "interface" => {
                    let Some(end) = self.skip_annotation(pos) else {
                        return false;
                    };
                    pos = end;
                }
                word if MODIFIERS.iter().any(|(m, _)| *m == word) => return true,
                _ => break,
            }
        }
        self.skip_type(pos)
            .is_some_and(|end| self.binding_start(end))
    }

    fn skip_annotation(&self, mut pos: usize) -> Option<usize> {
        pos += 1;
        if !identifier(self.words[pos].1) {
            return None;
        }
        pos += 1;
        while self.words[pos].1 == "." && identifier(self.words[pos + 1].1) {
            pos += 2;
        }
        if self.words[pos].1 == "(" {
            let mut depth = 0usize;
            loop {
                match self.words.get(pos)?.1 {
                    "(" => depth += 1,
                    ")" => {
                        depth -= 1;
                        if depth == 0 {
                            return Some(pos + 1);
                        }
                    }
                    _ => {}
                }
                pos += 1;
            }
        }
        Some(pos)
    }

    fn skip_type_annotations(&self, mut pos: usize) -> Option<usize> {
        while self.words[pos].1 == "@" {
            pos = self.skip_annotation(pos)?;
        }
        Some(pos)
    }

    fn skip_type(&self, pos: usize) -> Option<usize> {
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

    /// Mønster etter `instanceof` eller i en `case`-etikett.
    pub(super) fn pattern(&mut self) -> Result<Pattern> {
        let modifiers = self.pattern_modifiers()?;
        self.pattern_after_modifiers(modifiers, false)
    }

    pub(super) fn pattern_after_modifiers(
        &mut self,
        modifiers: PatternModifiers,
        nested: bool,
    ) -> Result<Pattern> {
        let PatternModifiers {
            mut annotations,
            flags,
            start: offset,
        } = modifiers;
        let type_start = self.pos;
        let var_record = self.peek() == "var" && self.words[self.pos + 1].1 == "(";
        let inferred = nested && (self.peek() == "_" || self.peek() == "var" && !var_record);
        if inferred && self.peek() == "var" {
            self.pos += 1;
        }
        let ty = if inferred {
            None
        } else if var_record {
            // Nestet gir `var(..)` ingen dekonstruktør (Attr melder feilen); ellers er `var`
            // en ugyldig type her.
            if !nested {
                self.var_type_error(self.pos, RestrictedUse::Here);
            }
            self.pos += 1;
            (!nested).then_some(Type::Null)
        } else {
            self.var_type_allowed = nested && self.peek() == "var";
            Some(self.locate_type_arguments(None, |p| {
                p.positioned_type(&mut annotations, TypeTarget::Declared, false)
            })?)
        };
        if self.take("(") {
            self.require_feature("deconstruction.patterns", self.pos - 1, 21);
            if ty.is_none() && !var_record {
                return Err("expected record type".into());
            }
            let leading = annotations.iter().find(|a| a.type_use.is_none());
            let nested_types = annotations.iter().filter(|a| a.type_use.is_some());
            for offset in leading
                .into_iter()
                .chain(nested_types)
                .filter_map(|a| a.offset)
            {
                self.declaration_errors
                    .push((offset, DeclarationError::RecordPatternAnnotation));
            }
            return Ok(Pattern::Record(ty, self.component_patterns()?, offset));
        }
        if let Some(ty) = &ty {
            self.raw_type_use(type_start, ty);
        }
        let name_offset = self.words[self.pos].0;
        let name = if self.take_unnamed() {
            "_".into()
        } else {
            self.name()?
        };
        self.variable_annotations(&annotations, &name, "LOCAL_VARIABLE", ty.is_some());
        Ok(Pattern::Bind(
            LocalDecl {
                name_in_initializer: false,
                name_offset,
                annotations,
                name,
                ty,
                readonly: flags & FINAL != 0,
            },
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
            if self.take(")") {
                return Ok(result);
            }
            self.need(",")?;
        }
    }
}
