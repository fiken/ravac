use super::{Pool, attribute, count, u2};
use crate::annotation::{Annotation, ElementDefault, Retention, Value};
use crate::classpath::Classes;
use crate::syntax::Result;

use crate::syntax::{Method, Type};

#[derive(Clone, Copy)]
pub(super) enum Site<'a> {
    Class,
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

fn collect(
    annotations: &[Annotation],
    site: Site<'_>,
    groups: &mut [Group; 2],
    pool: &mut Pool,
    classes: &Classes<'_>,
) -> Result<()> {
    for a in annotations {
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
        encode_one(a, value_pool, classes, &mut bytes)?;
        let group = match retention {
            Retention::Source => continue,
            Retention::Class => &mut groups[0],
            Retention::Runtime => &mut groups[1],
        };
        let targets = def.targets.as_ref();
        let (declaration, ty, mut path) = match site {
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
                Type::Array(desc) => desc.bytes().take_while(|b| *b == b'[').count(),
                _ => 0,
            };
            path.push(u8::try_from(depth).map_err(|_| "type path too deep")?);
            path.resize(path.len() + 2 * depth, 0);
            path.extend(&bytes);
            group.types.push(path);
        }
        if targets.is_none_or(|set| set.contains(declaration)) {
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

pub(super) fn encode(
    annotations: &[Annotation],
    site: Site<'_>,
    pool: &mut Pool,
    classes: &Classes<'_>,
) -> Result<(u16, Vec<u8>)> {
    let mut groups = [Group::default(), Group::default()];
    collect(annotations, site, &mut groups, pool, classes)?;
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
        encode_value(value, &element.descriptor, pool, classes, out)?;
    }
    Ok(())
}

pub(super) fn encode_value(
    value: &Value,
    ty: &str,
    pool: &mut Pool,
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
            encode_value(item, component, pool, classes, out)?;
        }
        return Ok(());
    }
    match value {
        Value::Bool(v) if ty == "Z" => {
            out.push(b'Z');
            u2(out, pool.int(i32::from(*v)));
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
        Value::Enum(class, name) if ty == format!("L{class};") => {
            if !classes
                .get(class)?
                .fields
                .iter()
                .any(|f| f.name == *name && f.flags & 0x4000 != 0)
            {
                return Err(format!("unknown enum constant {class}.{name}"));
            }
            out.push(b'e');
            u2(out, pool.utf(ty));
            u2(out, pool.utf(name));
        }
        Value::Annotation(a) if ty == format!("L{};", a.name) => {
            out.push(b'@');
            encode_one(a, pool, classes, out)?;
        }
        _ => return Err(format!("annotation value does not match {ty}")),
    }
    Ok(())
}
