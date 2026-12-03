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
        if self.take("true") {
            return Ok(Value::Bool(true));
        }
        if self.take("false") {
            return Ok(Value::Bool(false));
        }
        if self.peek().starts_with('"')
            || self
                .peek()
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_digit)
        {
            return match self.expr(0)? {
                Expr::String(s) => Ok(Value::String(s)),
                Expr::Int(i) => Ok(Value::Int(i)),
                _ => Err("unsupported annotation constant".into()),
            };
        }
        let mut name = self.name()?;
        while self.take(".") {
            if self.take("class") {
                return Ok(Value::Class(format!("L{};", self.qualified(&name)?)));
            }
            let member = self.name()?;
            if self.peek() != "." {
                return Ok(Value::Enum(self.qualified(&name)?, member));
            }
            name.push('/');
            name.push_str(&member);
        }
        if let Some(owner) = self.imports.static_members.get(&name) {
            return Ok(Value::Enum(owner.clone(), name));
        }
        Err(format!("unsupported annotation value {name}"))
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
        let (base, args) = self.type_prefix()?;
        let leaf = finish_type(base, args, 0, &self.type_variables)?;
        match self.dimensions()? {
            0 => Ok((leaf, None)),
            1 => {
                let signature = (leaf.signature() != leaf.descriptor())
                    .then(|| format!("()[{}", leaf.signature()));
                Ok((Type::Array(format!("[{}", leaf.descriptor())), signature))
            }
            _ => Err("multidimensional annotation array is unsupported".into()),
        }
    }

    pub(super) fn annotation_element(&mut self, ty: &Type) -> Result<Element> {
        let descriptor = ty.descriptor();
        let scalar = descriptor.strip_prefix('[').unwrap_or(&descriptor);
        if let Some(binary) = scalar.strip_prefix('L').and_then(|s| s.strip_suffix(';'))
            && !matches!(binary, "java/lang/Class" | "java/lang/String")
            && (self.lookup)(binary)?.is_none_or(|f| f & (ANNOTATION | ENUM) == 0)
        {
            return Err(format!("invalid annotation element type {binary}"));
        }
        let default = if self.take("default") {
            ElementDefault::Source(self.annotation_value()?)
        } else {
            ElementDefault::Required
        };
        Ok(Element {
            descriptor,
            default,
        })
    }
}
