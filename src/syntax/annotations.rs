use super::*;

impl Parser<'_> {
    fn annotation(&mut self, preceding: &[Annotation]) -> Result<Annotation> {
        use crate::annotation::{ArgumentSite, UseSite};
        let offset = self.words[self.pos - 1].0;
        let mut name = self.name()?;
        while self.take(".") {
            name.push('/');
            name.push_str(&self.name()?);
        }
        let name = self.qualified(&name)?;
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
                let value = self.annotation_value_at(&mut value_offset)?;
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
            repeated: preceding.iter().any(|a| a.name == name),
            name: name.clone(),
            arguments,
        });
        Ok(Annotation {
            type_use: None,
            from_component: false,
            name,
            values,
        })
    }
    fn annotation_value(&mut self) -> Result<Value> {
        self.annotation_value_at(&mut 0)
    }
    fn annotation_value_at(&mut self, offset: &mut usize) -> Result<Value> {
        *offset = self.words[self.pos].0;
        if self.take("{") {
            let mut values = vec![];
            while !self.take("}") {
                values.push(self.annotation_value()?);
                if self.take("}") {
                    break;
                }
                self.need(",")?;
            }
            return Ok(Value::Array(values));
        }
        if self.take("@") {
            return Ok(Value::Annotation(Box::new(self.annotation(&[])?)));
        }
        let expr = self.expr_at(0, offset)?;
        if let Expr::Char(value) = expr {
            return Ok(Value::Int(i32::from(value)));
        }
        if let Expr::ClassLiteral(ty) = &expr {
            return Ok(Value::Class(ty.descriptor()));
        }
        if let Some((qualifier, member)) = crate::constant::member(&expr) {
            let qualifier = qualifier.map(|q| self.qualified(&q)).transpose()?;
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
        while self.peek() == "@" && !self.annotation_declaration() {
            self.pos += 1;
            annotations.push(self.annotation(annotations)?);
        }
        Ok(())
    }
    pub(super) fn annotation_declaration(&self) -> bool {
        self.peek() == "@" && self.words[self.pos + 1].1 == "interface"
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
