use super::{Pool, attribute, count, u2};
use crate::annotation::{Annotation, ElementDefault, Retention, TypeTarget, TypeUse, Value};
use crate::classpath::Classes;
use crate::syntax::Result;

use crate::syntax::{Class, ENUM, FINAL, Literal, Method, STATIC, Type};

#[derive(Clone, Copy)]
pub(crate) struct AnnotationScope<'a> {
    caller: &'a Class,
    has_instance: bool,
}

impl<'a> AnnotationScope<'a> {
    pub(crate) fn new(caller: &'a Class, flags: u16) -> Self {
        Self {
            caller,
            has_instance: flags & STATIC == 0,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Site<'a> {
    Class,
    Instruction(u16),
    Local(Option<&'a Type>, [u16; 3]),
    Component(&'a Type),
    Field(&'a Type),
    Method(&'a Method),
    Parameter(u8, &'a Type),
}

#[derive(Default)]
struct Group {
    declarations: Vec<Vec<u8>>,
    types: Vec<Vec<u8>>,
    parameters: Vec<Vec<Vec<u8>>>,
}

fn list(out: &mut Vec<u8>, entries: Vec<Vec<u8>>) -> Result<()> {
    count(out, entries.len())?;
    for entry in entries {
        out.extend(entry);
    }
    Ok(())
}

fn local_location(range: [u16; 3]) -> Vec<u8> {
    let mut bytes = vec![0x40, 0, 1];
    for n in range {
        u2(&mut bytes, n);
    }
    bytes
}

fn type_location(position: &TypeUse, site: Site<'_>) -> Result<Vec<u8>> {
    let mut out = match position.target {
        TypeTarget::Declared => match site {
            Site::Local(_, range) => local_location(range),
            Site::Field(_) | Site::Component(_) => vec![0x13],
            Site::Method(_) => vec![0x14],
            Site::Parameter(i, _) => vec![0x16, i],
            Site::Instruction(_) | Site::Class => {
                return Err("missing supertype annotation index".into());
            }
        },
        TypeTarget::Supertype(index) | TypeTarget::Throws(index) => {
            let tag = if matches!(position.target, TypeTarget::Throws(_)) {
                0x17
            } else {
                0x10
            };
            let [hi, lo] = index.to_be_bytes();
            vec![tag, hi, lo]
        }
        TypeTarget::New => {
            let Site::Instruction(offset) = site else {
                return Err("missing allocation offset".into());
            };
            let [hi, lo] = offset.to_be_bytes();
            vec![0x44, hi, lo]
        }
        TypeTarget::Invocation(index) => {
            let Site::Instruction(offset) = site else {
                return Err("missing invocation offset".into());
            };
            let [hi, lo] = offset.to_be_bytes();
            vec![0x49, hi, lo, index]
        }
        TypeTarget::Parameter { method, index } => vec![u8::from(method), index],
        TypeTarget::Bound {
            method,
            index,
            bound,
        } => vec![if method { 0x12 } else { 0x11 }, index, bound],
    };
    out.push(u8::try_from(position.path.len()).map_err(|_| "type annotation path too deep")?);
    out.extend(position.path.iter().flatten());
    Ok(out)
}

fn collect(
    annotations: &[Annotation],
    site: Site<'_>,
    groups: &mut [Group; 2],
    pool: &mut Pool,
    scope: AnnotationScope<'_>,
    classes: &Classes<'_>,
) -> Result<()> {
    for (index, item) in annotations.iter().enumerate() {
        let same = |a: &Annotation| a.name == item.name && a.type_use == item.type_use;
        if annotations[..index].iter().any(same) {
            continue;
        }
        let container;
        let a = if annotations[index + 1..].iter().any(same) {
            let name = classes
                .get(&item.name)?
                .definition
                .as_ref()
                .and_then(|d| d.container.as_ref())
                .ok_or_else(|| format!("@{} is not repeatable", item.name))?;
            if annotations
                .iter()
                .any(|a| &a.name == name && a.type_use == item.type_use)
            {
                return Err(format!(
                    "repeated @{} and explicit container @{name} at the same site",
                    item.name
                ));
            }
            let values = annotations[index..]
                .iter()
                .filter(|a| same(a))
                .map(|a| Value::Annotation(Box::new(a.clone())))
                .collect();
            container = Annotation {
                name: name.clone(),
                values: vec![("value".into(), Value::Array(values))],
                type_use: item.type_use.clone(),
                from_component: item.from_component,
            };
            &container
        } else {
            item
        };
        let mut bytes = vec![];
        let mut scratch = Pool::default();
        let def = classes
            .get(&a.name)?
            .definition
            .as_ref()
            .ok_or_else(|| format!("{} is not an annotation", a.name))?;
        let retention = def.retention;
        let value_pool = if retention == Retention::Source {
            &mut scratch
        } else {
            &mut *pool
        };
        encode_one(a, value_pool, scope, classes, &mut bytes)?;
        let targets = def.targets.as_ref();
        if let Some(position) = &a.type_use {
            let parameter = matches!(position.target, TypeTarget::Parameter { .. });
            if !targets.is_some_and(|set| {
                set.contains("TYPE_USE") || (parameter && set.contains("TYPE_PARAMETER"))
            }) {
                return Err(format!("@{} does not apply at this type position", a.name));
            }
            if retention != Retention::Source {
                let mut encoded = type_location(position, site)?;
                encoded.extend(bytes);
                groups[usize::from(retention == Retention::Runtime)]
                    .types
                    .push(encoded);
            }
            continue;
        }
        let group = match retention {
            Retention::Source => continue,
            Retention::Class => &mut groups[0],
            Retention::Runtime => &mut groups[1],
        };
        let (declaration, ty, mut path) = match site {
            Site::Instruction(_) => return Err("missing instruction type annotation target".into()),
            Site::Class => {
                group.declarations.push(bytes);
                continue;
            }
            Site::Component(t) => {
                if targets.is_some_and(|set| {
                    ![
                        "TYPE_USE",
                        "FIELD",
                        "METHOD",
                        "PARAMETER",
                        "RECORD_COMPONENT",
                    ]
                    .iter()
                    .any(|k| set.contains(*k))
                }) {
                    return Err(format!("@{} does not apply to a record component", a.name));
                }
                ("RECORD_COMPONENT", t, vec![0x13])
            }
            Site::Local(ty, range) => (
                "LOCAL_VARIABLE",
                ty.unwrap_or(&Type::Void),
                local_location(range),
            ),
            Site::Field(t) => ("FIELD", t, vec![0x13]),
            Site::Method(m) => (
                if m.name == "<init>" {
                    "CONSTRUCTOR"
                } else {
                    "METHOD"
                },
                &m.ret,
                vec![0x14],
            ),
            Site::Parameter(i, t) => ("PARAMETER", t, vec![0x16, i]),
        };
        let on_type = targets.is_some_and(|set| set.contains("TYPE_USE"))
            && (*ty != Type::Void || declaration == "CONSTRUCTOR");
        if on_type {
            let depth = match ty {
                Type::Array(_) => ty.descriptor().bytes().take_while(|b| *b == b'[').count(),
                _ => 0,
            };
            path.push(u8::try_from(depth).map_err(|_| "type path too deep")?);
            path.resize(path.len() + 2 * depth, 0);
            path.extend(&bytes);
            group.types.push(path);
        }
        if targets.is_none_or(|set| set.contains(declaration)) {
            if matches!(site, Site::Local(..)) {
                continue;
            }
            if let Site::Parameter(index, _) = site {
                group
                    .parameters
                    .resize_with(group.parameters.len().max(index as usize + 1), Vec::new);
                group.parameters[index as usize].push(bytes);
            } else {
                group.declarations.push(bytes);
            }
        } else if !on_type && !a.from_component {
            return Err(format!("@{} does not apply to {declaration}", a.name));
        }
    }
    Ok(())
}

impl super::Code {
    pub fn annotate_instruction(
        &mut self,
        annotations: &[Annotation],
        pool: &mut Pool,
        scope: AnnotationScope<'_>,
        classes: &Classes<'_>,
    ) -> Result<()> {
        if annotations.is_empty() {
            return Ok(());
        }
        let offset =
            u16::try_from(self.position()).map_err(|_| "instruction exceeds JVM code limit")?;
        let mut groups = [Group::default(), Group::default()];
        collect(
            annotations,
            Site::Instruction(offset),
            &mut groups,
            pool,
            scope,
            classes,
        )?;
        for (attrs, group) in self.type_annotations.iter_mut().zip(groups) {
            attrs.extend(group.types);
        }
        Ok(())
    }
    pub fn annotate_local(
        &mut self,
        local: &crate::syntax::LocalDecl,
        start: usize,
        slot: usize,
        pool: &mut Pool,
        scope: AnnotationScope<'_>,
        classes: &Classes<'_>,
    ) -> Result<()> {
        let length = self.position() - start;
        let range = [start, length, slot].map(u16::try_from);
        let [Ok(start), Ok(length), Ok(slot)] = range else {
            return Err("local variable range exceeds JVM limit".into());
        };
        let mut groups = [Group::default(), Group::default()];
        collect(
            &local.annotations,
            Site::Local(local.ty.as_ref(), [start, length, slot]),
            &mut groups,
            pool,
            scope,
            classes,
        )?;
        if length > 0 {
            for (attrs, group) in self.type_annotations.iter_mut().zip(groups) {
                attrs.extend(group.types);
            }
        }
        Ok(())
    }
}

pub(super) fn code_type_attributes(
    types: [Vec<Vec<u8>>; 2],
    pool: &mut Pool,
) -> Result<(usize, Vec<u8>)> {
    let mut data = vec![];
    let mut count = 0;
    for (name, entries) in [
        "RuntimeInvisibleTypeAnnotations",
        "RuntimeVisibleTypeAnnotations",
    ]
    .into_iter()
    .zip(types)
    {
        if !entries.is_empty() {
            let mut body = vec![];
            list(&mut body, entries)?;
            attribute(&mut data, pool.utf(name), body)?;
            count += 1;
        }
    }
    Ok((count, data))
}

pub(super) fn encode(
    annotations: &[Annotation],
    site: Site<'_>,
    pool: &mut Pool,
    scope: AnnotationScope<'_>,
    classes: &Classes<'_>,
) -> Result<(u16, Vec<u8>)> {
    let mut groups = [Group::default(), Group::default()];
    collect(annotations, site, &mut groups, pool, scope, classes)?;
    let mut parameter_count = 0;
    if let Site::Method(method) = site {
        parameter_count = method.parameter_annotations.len();
        // Java reflection numbers declared parameters independently of synthetic enum parameters.
        let offset = method.params.len() - parameter_count;
        for (index, items) in method.parameter_annotations.iter().enumerate() {
            let i = u8::try_from(index).map_err(|_| "too many method parameters")?;
            collect(
                items,
                Site::Parameter(i, &method.params[offset + index].1),
                &mut groups,
                pool,
                scope,
                classes,
            )?;
        }
    }
    let mut result = vec![];
    let mut n = 0;
    for (visibility, g) in ["RuntimeInvisible", "RuntimeVisible"]
        .into_iter()
        .zip(groups)
    {
        for (entries, suffix) in [
            (g.declarations, "Annotations"),
            (g.types, "TypeAnnotations"),
        ] {
            if !entries.is_empty() {
                let mut body = vec![];
                list(&mut body, entries)?;
                attribute(
                    &mut result,
                    pool.utf(&format!("{visibility}{suffix}")),
                    body,
                )?;
                n += 1;
            }
        }
        if !g.parameters.is_empty() {
            let mut items = g.parameters;
            items.resize_with(parameter_count, Vec::new);
            let mut body = vec![parameter_count as u8];
            for entries in items {
                list(&mut body, entries)?;
            }
            attribute(
                &mut result,
                pool.utf(&format!("{visibility}ParameterAnnotations")),
                body,
            )?;
            n += 1;
        }
    }
    Ok((n, result))
}

fn encode_one(
    annotation: &Annotation,
    pool: &mut Pool,
    scope: AnnotationScope<'_>,
    classes: &Classes<'_>,
    out: &mut Vec<u8>,
) -> Result<()> {
    let definition = classes
        .get(&annotation.name)?
        .definition
        .as_ref()
        .ok_or_else(|| format!("{} is not an annotation", annotation.name))?;
    for (key, element) in &definition.elements {
        if matches!(element.default, ElementDefault::Required)
            && !annotation.values.iter().any(|(name, _)| name == key)
        {
            return Err(format!("@{} requires '{key}'", annotation.name));
        }
    }
    u2(out, pool.utf(&format!("L{};", annotation.name)));
    count(out, annotation.values.len())?;
    for (name, value) in &annotation.values {
        let element = definition
            .elements
            .get(name)
            .ok_or_else(|| format!("unknown @{} element {name}", annotation.name))?;
        u2(out, pool.utf(name));
        encode_value(value, &element.descriptor, pool, scope, classes, out)?;
    }
    Ok(())
}

fn annotation_field<'a>(
    context: AnnotationScope<'a>,
    classes: &'a Classes<'_>,
    qualifier: Option<&str>,
    name: &str,
) -> Result<(&'a Class, &'a crate::syntax::Field)> {
    let caller = context.caller;
    let mut instance = context.has_instance && qualifier.is_none();
    let mut scope = match qualifier {
        Some(class) => classes.get(class)?,
        None => caller,
    };
    let (owner, field) = loop {
        if let Some(found) = classes.find_field(scope, name)? {
            break found;
        }
        if qualifier.is_none()
            && let Some(outer) = &scope.enclosing
        {
            instance &= scope.outer_instance().is_some()
                || scope.anonymous.as_ref().is_some_and(|a| {
                    a.bindings
                        .get()
                        .is_some_and(|bindings| bindings.iter().any(|c| c.local == "this"))
                });
            scope = classes.get(outer)?;
        } else if qualifier.is_none()
            && let Some(found) = classes.imported_field(caller, name)?
        {
            instance = false;
            break found;
        } else {
            return Err(format!("unknown annotation constant {}.{name}", scope.name));
        }
    };
    if field.flags & STATIC == 0 && !instance {
        return Err(format!("{}.{} requires an instance", owner.name, name));
    }
    classes.check_access(caller, owner, field.flags, name)?;
    Ok((owner, field))
}

pub(super) fn encode_value(
    value: &Value,
    ty: &str,
    pool: &mut Pool,
    scope: AnnotationScope<'_>,
    classes: &Classes<'_>,
    out: &mut Vec<u8>,
) -> Result<()> {
    if let Some(component) = ty.strip_prefix('[') {
        out.push(b'[');
        let elements = if let Value::Array(items) = value {
            items.as_slice()
        } else {
            std::slice::from_ref(value)
        };
        count(out, elements.len())?;
        for item in elements {
            encode_value(item, component, pool, scope, classes, out)?;
        }
        return Ok(());
    }
    match value {
        Value::Bool(v) if ty == "Z" => {
            out.push(b'Z');
            u2(out, pool.int(i32::from(*v)));
        }
        Value::Long(v) if ty == "J" => {
            out.push(b'J');
            u2(out, pool.add(super::Constant::Long(*v)));
        }
        Value::Int(v) if ty == "J" => {
            out.push(b'J');
            u2(out, pool.add(super::Constant::Long(i64::from(*v))));
        }
        Value::Int(v) if ty == "I" => {
            out.push(b'I');
            u2(out, pool.int(*v));
        }
        Value::String(v) if ty == "Ljava/lang/String;" => {
            out.push(b's');
            u2(out, pool.utf(v));
        }
        Value::Class(desc) if ty == "Ljava/lang/Class;" => {
            if let Some(binary) = desc
                .trim_start_matches('[')
                .strip_prefix('L')
                .and_then(|s| s.strip_suffix(';'))
            {
                classes.get(binary)?;
            }
            out.push(b'c');
            u2(out, pool.utf(desc));
        }
        Value::Expression(expr) => {
            use crate::constant::{Constant, evaluate, member};
            let value = evaluate(expr, &|e| {
                let (qualifier, name) = member(e).ok_or("expected annotation constant")?;
                let caller = scope.caller;
                let package = caller.name.rsplit_once('/').map_or("", |p| p.0);
                let owner = qualifier
                    .map(|q| classes.resolve_type(&caller.imports, package, &q))
                    .transpose()?;
                let (_, field) = annotation_field(scope, classes, owner.as_deref(), name)?;
                if field.flags & FINAL == 0 {
                    return Ok(None);
                }
                Ok(field.constant.get().map(|value| match value {
                    Literal::String(s) => Constant::Text(s.clone()),
                    Literal::Long(n) => Constant::Long(*n),
                    Literal::Int(n) if field.ty == Type::Boolean => Constant::Bool(*n != 0),
                    Literal::Int(n) => Constant::Int(*n),
                }))
            })?
            .ok_or("unsupported annotation constant expression")?;
            encode_value(&value.into(), ty, pool, scope, classes, out)?;
        }
        Value::Member(qualifier, name) => {
            let (owner, field) = annotation_field(scope, classes, qualifier.as_deref(), name)?;
            if field.flags & ENUM != 0 && ty == field.ty.descriptor() {
                out.push(b'e');
                u2(out, pool.utf(ty));
                u2(out, pool.utf(name));
            } else {
                if field.flags & FINAL == 0 {
                    return Err(format!("{}.{name} is not a constant", owner.name));
                }
                let index = match (field.constant.get(), &field.ty, ty) {
                    (Some(Literal::String(v)), _, "Ljava/lang/String;") => {
                        out.push(b's');
                        pool.utf(v)
                    }
                    (Some(Literal::Int(v)), t, desc) if desc == t.descriptor() => {
                        out.push(desc.as_bytes()[0]);
                        pool.int(*v)
                    }
                    (
                        Some(Literal::Int(v)),
                        Type::Byte | Type::Char | Type::Short | Type::Int,
                        "J",
                    ) => {
                        out.push(b'J');
                        pool.add(super::Constant::Long(i64::from(*v)))
                    }
                    (Some(Literal::Long(v)), Type::Long, "J") => {
                        out.push(b'J');
                        pool.add(super::Constant::Long(*v))
                    }
                    _ => {
                        return Err(format!(
                            "{}.{name} is not a constant of type {ty}",
                            owner.name
                        ));
                    }
                };
                u2(out, index);
            }
        }
        Value::Annotation(a) if ty == format!("L{};", a.name) => {
            out.push(b'@');
            encode_one(a, pool, scope, classes, out)?;
        }
        _ => return Err(format!("annotation value does not match {ty}")),
    }
    Ok(())
}
