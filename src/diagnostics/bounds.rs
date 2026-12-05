use super::{Classes, DeclarationError, Type, TypePrinter};

pub(crate) fn arity_error(
    classes: &Classes<'_>,
    name: &str,
    actual: usize,
    raw: bool,
) -> Option<String> {
    let class = classes.find(name).ok()??;
    let expected = class
        .signature
        .as_deref()
        .and_then(crate::signature::formals)
        .map_or(0, |(params, _)| params.len());
    if expected == actual {
        return None;
    }
    let msg = if expected == 0 {
        let name = TypePrinter::new(classes).qualified(raw).class_name(name);
        if raw {
            format!("compiler.err.type.doesnt.take.params: {name}")
        } else {
            format!("type {name} does not take parameters")
        }
    } else if raw {
        format!("compiler.err.wrong.number.type.args: {expected}")
    } else {
        format!("wrong number of type arguments; required {expected}")
    };
    Some(msg)
}

impl crate::syntax::InvalidTypeBound {
    pub fn wrong_arity(&self, classes: &Classes<'_>) -> bool {
        let Self::Type { applications, .. } = self else {
            return false;
        };
        applications
            .iter()
            .filter_map(|site| site.parameters())
            .any(|(name, actual)| arity_error(classes, name, actual, true).is_some())
    }
    pub fn diagnostic(&self, classes: &Classes<'_>, raw: bool) -> String {
        let (ty, annotations, scope) = match self {
            Self::Declaration(error) => return error.message(raw),
            Self::Type {
                ty,
                annotations,
                scope,
                ..
            } => (ty, annotations, scope),
        };
        let mut printer = TypePrinter::new(classes).qualified(raw);
        let ty = if annotations.is_empty() {
            printer.print(ty)
        } else {
            let scope = scope
                .as_ref()
                .and_then(|name| classes.find(name).ok().flatten())
                .map(|c| crate::classfile::AnnotationScope::new(c, 0));
            let labels = annotations
                .iter()
                .filter_map(|annotation| {
                    Some((
                        annotation.type_use.as_ref()?.path.as_slice(),
                        annotation.display(classes, scope),
                    ))
                })
                .collect::<Vec<_>>();
            annotated_bound(ty, &mut printer, &labels, &mut Vec::new(), None)
        };
        DeclarationError::InvalidSupertype(ty).message(raw)
    }
}

fn annotated_bound<'a>(
    ty: &'a Type,
    printer: &mut TypePrinter<'a>,
    labels: &[(&[[u8; 2]], String)],
    path: &mut Vec<[u8; 2]>,
    member: Option<&str>,
) -> String {
    let names = |at: &[[u8; 2]]| {
        labels
            .iter()
            .filter(|(p, _)| *p == at)
            .map(|(_, name)| name.as_str())
            .collect::<Vec<_>>()
            .join(",")
    };
    let start = path.len();
    let mut leaf = ty;
    let mut dimensions = String::new();
    while let Type::Array(inner) = leaf {
        let prefix = names(path);
        if !prefix.is_empty() {
            dimensions.push(' ');
            dimensions.push_str(&prefix);
            dimensions.push(' ');
        }
        dimensions.push_str("[]");
        path.push([0, 0]);
        leaf = inner;
    }
    let mut prefix = names(path);
    let mut name = match leaf {
        Type::Parameterized(name, args) => {
            let mut name = member
                .map(str::to_owned)
                .unwrap_or_else(|| printer.class_name(name));
            name.push('<');
            for (i, arg) in args.iter().enumerate() {
                if i > 0 {
                    name.push(',');
                }
                path.push([3, i as u8]);
                name.push_str(&annotated_bound(arg, printer, labels, path, None));
                path.pop();
            }
            name.push('>');
            name
        }
        Type::Member(outer, inner) => {
            prefix.clear();
            let outer = annotated_bound(outer, printer, labels, path, None);
            path.push([1, 0]);
            let simple = inner.declared_name().and_then(|n| n.rsplit('$').next());
            let inner = annotated_bound(inner, printer, labels, path, simple);
            path.pop();
            format!("{outer}.{inner}")
        }
        Type::Extends(bound) | Type::Super(bound) => {
            path.push([2, 0]);
            let bound = annotated_bound(bound, printer, labels, path, None);
            path.pop();
            let kind = if matches!(leaf, Type::Extends(_)) {
                "extends"
            } else {
                "super"
            };
            let annotation = std::mem::take(&mut prefix);
            if annotation.is_empty() {
                format!("? {kind} {bound}")
            } else {
                format!("? {kind} {annotation} {bound}")
            }
        }
        Type::Object(_) => member
            .map(str::to_owned)
            .unwrap_or_else(|| printer.print(leaf)),
        _ => {
            if !leaf.reference() || matches!(leaf, Type::Wildcard) {
                prefix.clear();
            }
            printer.print(leaf)
        }
    };
    if !prefix.is_empty() {
        name.insert(0, ' ');
        name.insert_str(0, &prefix);
    }
    path.truncate(start);
    name.push_str(&dimensions);
    name
}
