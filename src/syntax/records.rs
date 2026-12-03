use super::*;

impl Parser<'_> {
    pub(super) fn record_components(&mut self) -> Result<Vec<RecordComponent>> {
        let mut components = vec![];
        let mut names = HashSet::new();
        self.need("(")?;
        if !self.take(")") {
            loop {
                let mut annotations = self.annotations()?;
                let ty = self.declared_type(&mut annotations, TypeTarget::Declared)?;
                for a in &mut annotations {
                    a.from_component = true;
                }
                let name = self.name()?;
                if !names.insert(name.clone()) {
                    return Err(format!("duplicate record component {name}"));
                }
                components.push(RecordComponent {
                    name,
                    ty,
                    annotations,
                });
                if self.take(")") {
                    break;
                }
                self.need(",")?;
            }
        }
        Ok(components)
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

pub(super) fn assignments(params: &[(String, Type)]) -> Vec<Stmt> {
    params
        .iter()
        .map(|(name, _)| {
            Stmt::Assign(
                Expr::Field(Box::new(Expr::This), name.clone()),
                Expr::Name(name.clone()),
            )
        })
        .collect()
}

fn add_method<'a>(
    methods: &'a mut Vec<Method>,
    name: &str,
    flags: u16,
    params: Vec<(String, Type)>,
    ret: Type,
    body: Vec<Stmt>,
) -> Option<&'a mut Method> {
    let method = Method {
        name: name.into(),
        flags,
        params,
        ret,
        body,
        annotations: vec![],
        parameter_annotations: vec![],
        binary_signature: None,
        overrides: false,
        exceptions: vec![],
        final_params: Default::default(),
    };
    if !methods
        .iter()
        .any(|m| m.name == name && m.descriptor() == method.descriptor())
    {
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
    } in components
    {
        class.fields.push(Field {
            initializer: None,
            annotations: annotations.clone(),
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
            vec![Stmt::Return(Some(Expr::Field(
                Box::new(Expr::This),
                name.clone(),
            )))],
        ) {
            accessor.annotations = annotations.clone();
        }
    }
    let params = parameters(components);
    let body = assignments(&params);
    if let Some(constructor) = add_method(
        &mut class.methods,
        "<init>",
        class.flags & (PUBLIC | PROTECTED | PRIVATE),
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
            vec![Stmt::RecordObjectMethod],
        );
    }
    Ok(())
}
