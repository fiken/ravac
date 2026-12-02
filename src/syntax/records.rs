use super::*;

impl Parser<'_> {
    pub(super) fn record_components(&mut self) -> Result<Vec<(String, Type)>> {
        let mut components = vec![];
        let mut names = HashSet::new();
        self.need("(")?;
        if !self.take(")") {
            loop {
                let ty = self.ty()?;
                let name = self.name()?;
                if !names.insert(name.clone()) {
                    return Err(format!("duplicate record component {name}"));
                }
                components.push((name, ty));
                if self.take(")") {
                    break;
                }
                self.need(",")?;
            }
        }
        Ok(components)
    }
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

fn add_method(
    methods: &mut Vec<Method>,
    name: &str,
    flags: u16,
    params: Vec<(String, Type)>,
    ret: Type,
    body: Vec<Stmt>,
) {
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
    }
}

pub(super) fn lower(class: &mut Class) -> Result<()> {
    let components = class.components.as_ref().unwrap();
    if class
        .fields
        .iter()
        .any(|f| f.flags & STATIC == 0 || components.iter().any(|(name, _)| f.name == *name))
    {
        return Err("record fields must be static and distinct from components".into());
    }
    for (name, ty) in components {
        class.fields.push(Field {
            initializer: None,
            annotations: vec![],
            constant: Default::default(),
            name: name.clone(),
            ty: ty.clone(),
            flags: PRIVATE | FINAL,
        });
        add_method(
            &mut class.methods,
            name,
            PUBLIC,
            vec![],
            ty.clone(),
            vec![Stmt::Return(Some(Expr::Field(
                Box::new(Expr::This),
                name.clone(),
            )))],
        );
    }
    add_method(
        &mut class.methods,
        "<init>",
        class.flags & (PUBLIC | PROTECTED | PRIVATE),
        components.clone(),
        Type::Void,
        assignments(components),
    );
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
