use super::{Annotation, Value};
use crate::classfile::AnnotationScope;
use crate::classpath::{Classes, value_type};
use crate::constant::Constant;

impl Annotation {
    pub(crate) fn display(
        &self,
        classes: &Classes<'_>,
        scope: Option<AnnotationScope<'_>>,
    ) -> String {
        let mut text = format!("@{}", classes.display_name(&self.name, true));
        if self.values.is_empty() {
            return text;
        }
        let definition = classes
            .find(&self.name)
            .ok()
            .flatten()
            .and_then(|c| c.definition.as_ref());
        let mut arguments = Vec::new();
        for (key, value) in &self.values {
            let formatted = definition
                .and_then(|d| d.elements.get(key))
                .and_then(|e| display_value(value, &e.descriptor, classes, scope))
                .unwrap_or_else(|| "<error>".into());
            arguments.push(if self.values.len() == 1 && key == "value" {
                formatted
            } else {
                format!("{key}={formatted}")
            });
        }
        text.push('(');
        text.push_str(&arguments.join(", "));
        text.push(')');
        text
    }
}

fn display_value(
    value: &Value,
    descriptor: &str,
    classes: &Classes<'_>,
    scope: Option<AnnotationScope<'_>>,
) -> Option<String> {
    if let Some(component) = descriptor.strip_prefix('[') {
        let items = match value {
            Value::Array(items) => items.as_slice(),
            scalar => std::slice::from_ref(scalar),
        };
        let values = items
            .iter()
            .map(|v| display_value(v, component, classes, scope))
            .collect::<Option<Vec<_>>>()?;
        return Some(format!("{{{}}}", values.join(", ")));
    }
    let constant = match value {
        Value::Annotation(a) => return Some(a.display(classes, scope)),
        Value::Class(desc) if desc == "V" => return Some("void.class".into()),
        Value::Class(desc) => {
            let ty = value_type(&mut desc.as_str())?;
            return Some(format!(
                "{}.class",
                crate::diagnostics::print_types(classes, &[ty])
            ));
        }
        Value::Array(_) => return None,
        Value::Bool(v) => Constant::Bool(*v),
        Value::String(v) => Constant::Text(v.clone()),
        Value::Int(v) => Constant::Int(*v),
        Value::Long(v) => Constant::Long(*v),
        Value::Float(v) => Constant::Float(*v),
        Value::Double(v) => Constant::Double(*v),
        Value::Member(_, name)
            if descriptor
                .strip_prefix('L')
                .and_then(|d| d.strip_suffix(';'))
                .and_then(|n| classes.find(n).ok().flatten())
                .is_some_and(|c| c.flags & crate::syntax::ENUM != 0) =>
        {
            return Some(name.clone());
        }
        Value::Expression(_) | Value::Member(..) => scope?.constant(value, classes)?,
    };
    let ty = value_type(&mut { descriptor })?;
    let literal = constant.into_field(&ty)?;
    let constant = Constant::from_field(&literal, &ty);
    Some(match &constant {
        Constant::Text(s) => format!("\"{}\"", quote(crate::syntax::unicode::utf16_units(s))),
        Constant::Char(c) => format!("'{}'", quote([*c])),
        Constant::Byte(b) => format!("(byte)0x{:02x}", *b as u8),
        Constant::Long(l) => format!("{l}L"),
        Constant::Float(_) | Constant::Double(_) => {
            let suffix = if matches!(constant, Constant::Float(_)) {
                "f"
            } else {
                ""
            };
            match constant.java_text()?.as_str() {
                "NaN" => format!("0.0{suffix}/0.0{suffix}"),
                "Infinity" => format!("1.0{suffix}/0.0{suffix}"),
                "-Infinity" => format!("-1.0{suffix}/0.0{suffix}"),
                text => format!("{text}{suffix}"),
            }
        }
        _ => constant.java_text()?,
    })
}

fn quote(chars: impl IntoIterator<Item = u16>) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    for ch in chars {
        match ch {
            8 => out.push_str("\\b"),
            9 => out.push_str("\\t"),
            10 => out.push_str("\\n"),
            12 => out.push_str("\\f"),
            13 => out.push_str("\\r"),
            34 | 39 | 92 => {
                out.push('\\');
                out.push(ch as u8 as char);
            }
            32..=126 => out.push(ch as u8 as char),
            _ => write!(out, "\\u{ch:04x}").unwrap(),
        }
    }
    out
}
