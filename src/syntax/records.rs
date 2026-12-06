use super::*;

impl Parser<'_> {
    pub(super) fn record_components(&mut self) -> Result<Vec<RecordComponent>> {
        let mut components = vec![];
        let mut names = HashSet::default();
        if !self.take("(") {
            let error = self.expected(&["("]);
            if !self.recover_syntax_error() {
                return Err(error);
            }
        }
        if self.take(")") {
            return Ok(components);
        }
        loop {
            let (site, component) = match self.record_component() {
                Ok(component) => component,
                Err(error) if !self.recover_syntax_error() => return Err(error),
                Err(_) if self.take(",") => continue,
                Err(_) => {
                    self.take(")");
                    break;
                }
            };
            if !names.insert(component.name.clone()) {
                return Err(format!("duplicate record component {}", component.name));
            }
            let varargs = component.varargs;
            components.push(component);
            if self.take(")") {
                break;
            }
            if !self.take(",") {
                let error = self.expected(&[",", ")", "["]);
                if !self.recover_syntax_error() {
                    return Err(error);
                }
                break;
            }
            if varargs {
                self.declaration_errors
                    .push((site, DeclarationError::VarargsNotLast));
            }
        }
        components.shrink_to_fit();
        Ok(components)
    }

    fn record_component(&mut self) -> Result<(usize, RecordComponent)> {
        let mut annotations = self.annotations()?;
        let mut positioned = vec![];
        let start = self.pos;
        let leaf = self.declared_prefix(&mut positioned)?;
        self.scoping_annotations(start, &leaf, &annotations, true)?;
        let (dims, varargs) = self.declared_dimensions(&mut positioned, DimensionMode::Varargs)?;
        self.record_identity_type(&leaf, start);
        let site = self.words[self.pos].0;
        let name = self.name()?;
        let after_name = self.parameter_dimensions(&mut positioned, varargs, true)?;
        let ty = leaf.with_dimensions(dims + after_name)?;
        annotations.extend(positioned);
        for annotation in &mut annotations {
            annotation.from_component = true;
        }
        Ok((
            site,
            RecordComponent {
                name,
                ty,
                annotations,
                varargs,
            },
        ))
    }
}

pub(super) fn parameters(components: &[RecordComponent]) -> Vec<(String, Type)> {
    components
        .iter()
        .map(|c| (c.name.clone(), c.ty.clone()))
        .collect()
}

pub(super) fn parameter_annotations(components: &[RecordComponent]) -> Vec<Vec<Annotation>> {
    components.iter().map(|c| c.annotations.clone()).collect()
}

pub(super) fn assignments(params: &[(String, Type)]) -> Vec<Statement> {
    params
        .iter()
        .map(|(name, _)| {
            Stmt::Assign(
                Expr::Field(Box::new(Expr::This(0)), name.clone(), None),
                LocatedExpr::synthetic(Expr::Name(name.clone(), None)),
            )
            .into()
        })
        .collect()
}

fn add_method<'a>(
    methods: &'a mut Vec<Method>,
    name: &str,
    flags: u16,
    params: Vec<(String, Type)>,
    ret: Type,
    body: Vec<Statement>,
) -> Option<&'a mut Method> {
    let mut method = Method {
        deprecated: false,
        binary_metadata: None,
        source_span: None,
        name: name.into(),
        flags,
        params,
        ret,
        body: body.into(),
        annotations: vec![],
        parameter_annotations: vec![],
        binary_signature: None,
        override_site: None,
        exceptions: vec![],
        final_params: Default::default(),
    };
    if !methods
        .iter()
        .any(|m| m.name == name && m.descriptor() == method.descriptor())
    {
        let sig = method.signature_from_types();
        method.binary_signature = (sig != method.descriptor()).then_some(sig);
        methods.push(method);
        methods.last_mut()
    } else {
        None
    }
}

pub(super) fn lower(class: &mut Class) -> Result<()> {
    let components = class.components.as_ref().unwrap();
    if class
        .fields
        .iter()
        .any(|f| f.flags & STATIC == 0 || components.iter().any(|c| f.name == c.name))
    {
        return Err("record fields must be static and distinct from components".into());
    }
    for RecordComponent {
        name,
        ty,
        annotations,
        ..
    } in components
    {
        let deprecated = annotations.iter().any(Annotation::is_deprecated);
        class.fields.push(Field {
            offset: None,
            binary_signature: None,
            initializer: None,
            annotations: annotations.clone(),
            deprecated,
            constant: Default::default(),
            name: name.clone(),
            ty: ty.clone(),
            flags: PRIVATE | FINAL,
        });
        if let Some(accessor) = add_method(
            &mut class.methods,
            name,
            PUBLIC,
            vec![],
            ty.clone(),
            vec![
                Stmt::Return {
                    value: Some(LocatedExpr::synthetic(Expr::Field(
                        Box::new(Expr::This(0)),
                        name.clone(),
                        None,
                    ))),
                    parenthesized: None,
                }
                .into(),
            ],
        ) {
            accessor.deprecated = deprecated;
            accessor.annotations = annotations.clone();
        }
    }
    let params = parameters(components);
    let varargs = components.last().is_some_and(|c| c.varargs);
    if class.methods.iter().any(|m| {
        m.name == "<init>"
            && m.params
                .iter()
                .map(|(_, t)| t)
                .eq(components.iter().map(|c| &c.ty))
            && (m.flags & VARARGS != 0) != varargs
    }) {
        return Err("canonical constructor must match record component varargs".into());
    }
    let body = assignments(&params);
    if let Some(constructor) = add_method(
        &mut class.methods,
        "<init>",
        (class.flags & (PUBLIC | PROTECTED | PRIVATE)) | if varargs { VARARGS } else { 0 },
        params,
        Type::Void,
        body,
    ) {
        constructor.parameter_annotations = parameter_annotations(components);
    }
    for (name, params, ret) in [
        (
            "equals",
            vec![("other".into(), Type::Object("java/lang/Object".into()))],
            Type::Boolean,
        ),
        ("hashCode", vec![], Type::Int),
        ("toString", vec![], Type::Object("java/lang/String".into())),
    ] {
        add_method(
            &mut class.methods,
            name,
            PUBLIC | FINAL,
            params,
            ret,
            vec![Stmt::RecordObjectMethod.into()],
        );
    }
    Ok(())
}
