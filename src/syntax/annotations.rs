use super::*;

impl Parser<'_> {
    pub(super) fn variable_annotations(
        &mut self,
        items: &[Annotation],
        name: &str,
        kind: &'static str,
        typed: bool,
    ) {
        self.warnings
            .check_deprecated_annotation(items, self.words[self.pos - 1].0, "variable");
        self.checks
            .variables
            .extend(
                items
                    .iter()
                    .filter(|a| a.type_use.is_none())
                    .filter_map(|a| {
                        Some(AnnotatedVariable {
                            offset: a.offset?,
                            name: name.into(),
                            kind,
                            typed,
                        })
                    }),
            );
    }
    fn annotation(
        &mut self,
        preceding: &[Annotation],
        target: Option<TypeTarget>,
    ) -> Result<Annotation> {
        use crate::annotation::{ArgumentSite, UseSite};
        let offset = self.words[self.pos - 1].0;
        let start = self.pos;
        let mut name = self.name()?;
        while self.take(".") {
            name.push('/');
            name.push_str(&self.name()?);
        }
        let name = self.named_type(start, &name, None)?;
        let mut values = vec![];
        let mut arguments = vec![];
        if self.take("(") && !self.take(")") {
            loop {
                let mut offset = self.words[self.pos].0;
                let named = identifier(self.peek()) && self.words[self.pos + 1].1 == "=";
                let key = if named {
                    let name = self.name()?;
                    self.need("=")?;
                    Some(name)
                } else {
                    None
                };
                let mut value_offset = self.words[self.pos].0;
                let target_list = name == "java/lang/annotation/Target"
                    && key.as_deref().is_none_or(|k| k == "value");
                let value = self.annotation_value_at(&mut value_offset, target_list)?;
                if !named {
                    offset = value_offset;
                }
                values.push((key.as_deref().unwrap_or("value").to_owned(), value));
                arguments.push(ArgumentSite { offset, name: key });
                if self.take(")") {
                    break;
                }
                self.need(",")?;
            }
        }
        if arguments.len() > 1 && arguments.iter().any(|arg| arg.name.is_none()) {
            values = values
                .into_iter()
                .zip(&arguments)
                .filter_map(|(value, arg)| arg.name.as_ref().map(|_| value))
                .collect();
        }
        self.checks.annotations.push(UseSite {
            offset,
            group: preceding.first().and_then(|a| a.offset).unwrap_or(offset),
            type_position: target.is_some(),
            repeated: preceding.iter().any(|a| a.name == name),
            name: name.clone(),
            arguments,
        });
        Ok(Annotation {
            offset: Some(offset),
            type_use: target.map(|target| TypeUse {
                target,
                path: vec![],
            }),
            from_component: false,
            name,
            values,
        })
    }
    fn annotation_value(&mut self) -> Result<Value> {
        self.annotation_value_at(&mut 0, false)
    }
    fn annotation_value_at(&mut self, offset: &mut usize, target_list: bool) -> Result<Value> {
        *offset = self.words[self.pos].0;
        if self.take("{") {
            self.skip_empty_list_comma(&["}"]);
            let mut values = vec![];
            while !self.take("}") {
                let mut site = 0;
                let value = self.annotation_value_at(&mut site, false)?;
                if target_list
                    && let Value::Member(_, name) = &value
                    && values
                        .iter()
                        .any(|other| matches!(other, Value::Member(_, n) if n == name))
                {
                    self.declaration_errors
                        .push((site, DeclarationError::RepeatedAnnotationTarget));
                }
                values.push(value);
                if self.take("}") {
                    break;
                }
                self.need(",")?;
            }
            return Ok(Value::Array(values));
        }
        if self.take("@") {
            return Ok(Value::Annotation(Box::new(self.annotation(&[], None)?)));
        }
        let expr = self.expr_at(0, offset)?;
        if let Expr::ClassLiteral(ty) = &expr {
            return Ok(Value::Class(ty.descriptor()));
        }
        if let Some((qualifier, member)) = crate::constant::member(&expr) {
            let qualifier = qualifier.map(|q| self.qualified(&q)).transpose()?;
            if let Some(name) = &qualifier
                && let Expr::Field(base, _, _) = &expr
                && let Some(pos) = base.member_offset()
            {
                self.warnings.use_type(name, pos);
            }
            return Ok(Value::Member(qualifier, member.into()));
        }
        match crate::constant::evaluate(&expr, &|_| Ok(None))? {
            Some(value) => Ok(value.into()),
            None => Ok(Value::Expression(std::rc::Rc::new(expr))),
        }
    }
    pub(super) fn annotations(&mut self) -> Result<Vec<Annotation>> {
        let mut annotations = vec![];
        self.extend_annotations(&mut annotations)?;
        Ok(annotations)
    }
    pub(super) fn extend_annotations(&mut self, annotations: &mut Vec<Annotation>) -> Result<()> {
        self.read_annotations(annotations, None)
    }
    pub(super) fn read_annotations(
        &mut self,
        annotations: &mut Vec<Annotation>,
        target: Option<TypeTarget>,
    ) -> Result<()> {
        while self.peek() == "@" && !self.annotation_declaration() {
            self.pos += 1;
            annotations.push(self.annotation(annotations, target)?);
        }
        Ok(())
    }
    pub(super) fn annotation_declaration(&self) -> bool {
        self.peek() == "@" && self.words[self.pos + 1].1 == "interface"
    }

    pub(super) fn annotation_element_modifiers(
        &mut self,
        offset: usize,
        flags: u16,
        default_method: bool,
    ) {
        let invalid = [
            (PRIVATE, "private"),
            (PROTECTED, "protected"),
            (STATIC, "static"),
            (FINAL, "final"),
            (0x20, "synchronized"),
            (VOLATILE, "volatile"),
            (TRANSIENT, "transient"),
            (NATIVE, "native"),
            (STRICTFP, "strictfp"),
        ];
        let names: Vec<_> = invalid
            .iter()
            .filter_map(|(bit, word)| (flags & bit != 0).then_some(*word))
            .chain(default_method.then_some("default"))
            .collect();
        self.declaration_errors
            .push((offset, DeclarationError::IllegalModifier(names.join(","))));
    }

    pub(super) fn annotation_element(
        &mut self,
        ty: &Type,
        type_offset: usize,
        offset: usize,
    ) -> Result<Element> {
        let scalar = match ty {
            Type::Array(component) => component.as_ref(),
            other => other,
        };
        let legal = match scalar {
            Type::Object(name) if name == "java/lang/String" || name == "java/lang/Class" => true,
            Type::Object(name) => {
                (self.lookup.flags)(name)?.is_some_and(|f| f & (ANNOTATION | ENUM) != 0)
            }
            Type::Parameterized(name, _) => name == "java/lang/Class",
            _ => scalar.numeric() || *scalar == Type::Boolean,
        };
        if !legal {
            self.declaration_errors
                .push((type_offset, DeclarationError::AnnotationMemberType));
        }
        let default = if self.take("default") {
            ElementDefault::Source(self.annotation_value()?)
        } else {
            ElementDefault::Required
        };
        Ok(Element {
            offset: Some(offset),
            descriptor: ty.descriptor(),
            default,
        })
    }
}
