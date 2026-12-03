use super::*;

impl Parser<'_> {
    fn annotation(&mut self) -> Result<Annotation> {
        let mut name = self.name()?;
        while self.take(".") {
            name.push('/');
            name.push_str(&self.name()?);
        }
        let mut values = vec![];
        if self.take("(") && !self.take(")") {
            loop {
                let key = if identifier(self.peek()) && self.words[self.pos + 1].1 == "=" {
                    let key = self.name()?;
                    self.need("=")?;
                    key
                } else {
                    "value".into()
                };
                if values.iter().any(|(k, _)| k == &key) {
                    return Err(format!("duplicate annotation element {key}"));
                }
                values.push((key, self.annotation_value()?));
                if self.take(")") {
                    break;
                }
                self.need(",")?;
            }
        }
        Ok(Annotation {
            type_use: None,
            from_component: false,
            name: self.qualified(&name)?,
            values,
        })
    }
    fn annotation_value(&mut self) -> Result<Value> {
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
            return Ok(Value::Annotation(Box::new(self.annotation()?)));
        }
        let expr = self.expr(0)?;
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
        while self.peek() == "@" && !self.annotation_declaration() {
            self.pos += 1;
            annotations.push(self.annotation()?);
        }
        Ok(annotations)
    }
    pub(super) fn annotation_declaration(&self) -> bool {
        self.peek() == "@" && self.words[self.pos + 1].1 == "interface"
    }

    pub(super) fn annotation_return_type(&mut self) -> Result<(Type, Option<String>)> {
        let leaf = self.type_prefix()?;
        match self.dimensions()? {
            0 => Ok((leaf, None)),
            1 => {
                let signature = (leaf.signature() != leaf.descriptor())
                    .then(|| format!("()[{}", leaf.signature()));
                Ok((leaf.array_of(1), signature))
            }
            _ => Err("multidimensional annotation array is unsupported".into()),
        }
    }

    pub(super) fn annotation_element(&mut self, ty: &Type, offset: usize) -> Result<Element> {
        let descriptor = ty.descriptor();
        let scalar = descriptor.strip_prefix('[').unwrap_or(&descriptor);
        if let Some(binary) = scalar.strip_prefix('L').and_then(|s| s.strip_suffix(';'))
            && !matches!(binary, "java/lang/Class" | "java/lang/String")
            && (self.lookup.flags)(binary)?.is_none_or(|f| f & (ANNOTATION | ENUM) == 0)
        {
            return Err(format!("invalid annotation element type {binary}"));
        }
        let default = if self.take("default") {
            ElementDefault::Source(self.annotation_value()?)
        } else {
            ElementDefault::Required
        };
        Ok(Element {
            offset: Some(offset),
            descriptor,
            default,
        })
    }
}
