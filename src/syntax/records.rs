use super::*;

impl Parser<'_> {
    pub(super) fn record_components(&mut self, owner: &str) -> Result<Vec<RecordComponent>> {
        let mut components: Vec<RecordComponent> = vec![];
        let mut duplicates = vec![];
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
            let varargs = component.varargs;
            // javac enters the field, the canonical constructor's parameter and the accessor of
            // each component, and reports each duplicate in turn.
            if let Some(first) = components.iter().find(|c| c.name == component.name) {
                self.duplicate_record_member(site, &component.name, owner, false);
                duplicates.push((first.type_offset, component));
            } else {
                components.push(component);
            }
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
        if !duplicates.is_empty() {
            self.record_duplicates.insert(owner.into(), duplicates);
        }
        components.shrink_to_fit();
        Ok(components)
    }

    /// javac enters the compact constructor's parameters from all components.
    pub(super) fn duplicate_compact_parameters(&mut self, owner: &str) {
        let Some(duplicates) = self.record_duplicates.get(owner) else {
            return;
        };
        let duplicates: Vec<_> = duplicates
            .iter()
            .map(|(_, c)| (c.type_offset, c.name.clone(), c.ty.clone()))
            .collect();
        for (offset, name, ty) in duplicates {
            self.duplicate_variable(offset, &name, owner, Some(("<init>", &ty)));
        }
    }

    /// javac adds an accessor for each component without an explicit one.
    pub(super) fn duplicate_accessors(&mut self, class: &Class) {
        let Some(duplicates) = self.record_duplicates.remove(&class.name) else {
            return;
        };
        let mut reported = HashSet::default();
        for (first, duplicate) in &duplicates {
            if !class
                .methods
                .iter()
                .any(|m| m.name == duplicate.name && m.params.is_empty())
                && reported.insert(&duplicate.name)
            {
                self.duplicate_record_member(*first, &duplicate.name, &class.name, true);
            }
        }
    }

    fn record_component(&mut self) -> Result<(usize, RecordComponent)> {
        let modifiers_start = self.words[self.pos].0;
        let mut annotations = self.annotations()?;
        // javac's `formalParameter` takes any modifiers of a record component and rejects them.
        let mut modified = false;
        while matches!(
            self.peek(),
            "abstract"
                | "strictfp"
                | "public"
                | "final"
                | "private"
                | "protected"
                | "static"
                | "synchronized"
                | "volatile"
                | "transient"
                | "native"
                | "default"
        ) {
            modified = true;
            self.pos += 1;
            self.extend_annotations(&mut annotations)?;
        }
        if modified {
            self.declaration_errors
                .push((modifiers_start, DeclarationError::RecordComponentModifiers));
        }
        let mut positioned = vec![];
        let start = self.pos;
        let void_offset = self.words[self.pos].0;
        let leaf = if self.take_void_parameter(void_offset) {
            Type::Void
        } else {
            self.declared_prefix(&mut positioned)?
        };
        self.scoping_annotations(start, &leaf, &mut annotations, true)?;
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
                offset: Some(site),
                type_offset: self.words[start].0,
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

pub(super) fn assignments<'a>(names: impl IntoIterator<Item = &'a String>) -> Vec<Statement> {
    names
        .into_iter()
        .map(|name| {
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
    body: RecordMember,
) -> Option<&'a mut Method> {
    let mut method = Method {
        deprecated: false,
        binary_metadata: None,
        source_span: None,
        name: name.into(),
        flags,
        params,
        ret,
        body: Body::record(body),
        annotations: Default::default(),
        parameter_annotations: Default::default(),
        binary_signature: None,
        override_site: None,
        exceptions: Default::default(),
        final_params: Default::default(),
    };
    if !methods
        .iter()
        .any(|m| m.name == name && m.descriptor() == method.descriptor())
    {
        let sig = method.signature_from_types();
        method.binary_signature = (sig != method.descriptor()).then(|| sig.into());
        methods.push(method);
        methods.last_mut()
    } else {
        None
    }
}

/// Adds a record's implicit members in javac's member order: component fields and explicit
/// constructors first, then the remaining declarations, `toString`, `hashCode`, `equals` and the
/// accessors (`TypeEnter`'s `RecordPhase` and `MembersPhase`).
pub(super) fn lower(class: &mut Class, static_init: &mut [Statement]) -> Result<bool> {
    let components = class.components.as_ref().unwrap();
    if class
        .fields
        .iter()
        .any(|f| f.flags & STATIC == 0 || components.iter().any(|c| f.name == c.name))
    {
        return Err("record fields must be static and distinct from components".into());
    }
    let mut fields = Vec::with_capacity(components.len());
    for RecordComponent {
        name,
        annotations,
        ty,
        ..
    } in components
    {
        fields.push(Field {
            offset: None,
            binary_signature: None,
            initializer: None,
            annotations: annotations.clone().into(),
            deprecated: annotations.iter().any(Annotation::is_deprecated),
            constant: Default::default(),
            name: name.clone(),
            ty: ty.clone(),
            flags: PRIVATE | FINAL,
        });
    }
    for block in &mut class.initializer_blocks {
        block.before_field += fields.len();
    }
    for statement in static_init.iter_mut() {
        if let Stmt::InitStatic(index, _) = &mut statement.kind {
            *index += fields.len();
        }
    }
    fields.append(&mut class.fields);
    class.fields = fields;
    let params = parameters(components);
    let varargs = components.last().is_some_and(|c| c.varargs);
    let body = RecordMember::Constructor(components.iter().map(|c| c.name.clone()).collect());
    let mut implicit_constructor = false;
    if let Some(constructor) = add_method(
        &mut class.methods,
        "<init>",
        (class.flags & (PUBLIC | PROTECTED | PRIVATE)) | if varargs { VARARGS } else { 0 },
        params,
        Type::Void,
        body,
    ) {
        constructor.parameter_annotations = parameter_annotations(components).into();
        implicit_constructor = true;
    }
    let (mut methods, others): (Vec<_>, Vec<_>) = std::mem::take(&mut class.methods)
        .into_iter()
        .partition(|m| m.name == "<init>");
    methods.extend(others);
    class.methods = methods;
    for (name, params, ret) in [
        ("toString", vec![], Type::Object("java/lang/String".into())),
        ("hashCode", vec![], Type::Int),
        (
            "equals",
            vec![("o".into(), Type::Object("java/lang/Object".into()))],
            Type::Boolean,
        ),
    ] {
        add_method(
            &mut class.methods,
            name,
            PUBLIC | FINAL,
            params,
            ret,
            RecordMember::ObjectMethod,
        );
    }
    for RecordComponent {
        name,
        annotations,
        ty,
        ..
    } in components
    {
        // A `void` component has javac's erroneous type; javac's TypeEnter adds no accessor
        // named like a method of Object without parameters.
        if *ty == Type::Void || object_method_name(name) {
            continue;
        }
        if let Some(accessor) = add_method(
            &mut class.methods,
            name,
            PUBLIC,
            vec![],
            ty.clone(),
            RecordMember::Accessor(name.clone()),
        ) {
            accessor.deprecated = annotations.iter().any(Annotation::is_deprecated);
            accessor.annotations = annotations.clone().into();
        }
    }
    Ok(implicit_constructor)
}

/// javac's `Attr.isNonArgsMethodInObject`.
pub(crate) fn object_method_name(name: &str) -> bool {
    matches!(
        name,
        "clone"
            | "finalize"
            | "getClass"
            | "hashCode"
            | "notify"
            | "notifyAll"
            | "toString"
            | "wait"
    )
}
