use super::{Pool, attribute, count, u2};
use crate::annotation::{Annotation, Retention, Value};
use crate::classpath::Classes;
use crate::syntax::Result;

pub(super) fn encode(
    annotations: &[Annotation],
    pool: &mut Pool,
    classes: &Classes<'_>,
) -> Result<(u16, Vec<u8>)> {
    let mut groups = [vec![], vec![]];
    let mut counts = [0usize; 2];
    for annotation in annotations {
        let mut encoded = vec![];
        let retention = encode_one(annotation, pool, classes, &mut encoded)?;
        let group = match retention {
            Retention::Source => continue,
            Retention::Class => 0,
            Retention::Runtime => 1,
        };
        counts[group] += 1;
        groups[group].extend(encoded);
    }
    let mut attributes = vec![];
    let mut total = 0;
    for ((body, n), name) in groups
        .into_iter()
        .zip(counts)
        .zip(["RuntimeInvisibleAnnotations", "RuntimeVisibleAnnotations"])
    {
        if n > 0 {
            let mut data = vec![];
            count(&mut data, n)?;
            data.extend(body);
            attribute(&mut attributes, pool.utf(name), data)?;
            total += 1;
        }
    }
    Ok((total, attributes))
}

fn encode_one(
    annotation: &Annotation,
    pool: &mut Pool,
    classes: &Classes<'_>,
    out: &mut Vec<u8>,
) -> Result<Retention> {
    let definition = classes
        .get(&annotation.name)?
        .definition
        .as_ref()
        .ok_or_else(|| format!("{} is not an annotation", annotation.name))?;
    for (key, element) in &definition.elements {
        if !element.has_default && !annotation.values.iter().any(|(name, _)| name == key) {
            return Err(format!("@{} requires '{key}'", annotation.name));
        }
    }
    let mut scratch = Pool::default();
    let pool = if definition.retention == Retention::Source {
        &mut scratch
    } else {
        pool
    };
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
    Ok(definition.retention)
}

fn encode_value(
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
