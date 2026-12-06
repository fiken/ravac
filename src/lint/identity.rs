use super::{SourceWarnings, Warning, WarningKind};
use crate::annotation::{Annotation, TypeTarget};
use crate::classpath::Classes;
use crate::hash::HashSet;
use crate::syntax::{InvocationTypes, Method, Type};

pub(crate) const MARKER: &str = "jdk/internal/RequiresIdentity";

pub(crate) fn value_based(class: &crate::syntax::Class) -> bool {
    class
        .annotations
        .iter()
        .any(|a| a.type_use.is_none() && a.name == "jdk/internal/ValueBased")
}

fn value_based_type(ty: &Type, classes: &Classes<'_>) -> bool {
    ty.declared_name()
        .and_then(|name| classes.find(name).ok().flatten())
        .is_some_and(value_based)
}

pub(crate) struct TypeSite {
    offset: usize,
    order: usize,
    scope: usize,
    ty: Type,
}

impl TypeSite {
    pub(super) fn offset(&self) -> usize {
        self.offset
    }
}

pub(crate) fn may_require_identity(ty: &Type) -> bool {
    match ty {
        Type::Parameterized(..) | Type::Member(..) | Type::Variable(..) | Type::Capture(..) => true,
        Type::Array(t) | Type::Extends(t) | Type::Super(t) => may_require_identity(t),
        Type::Intersection(ts) => ts.iter().any(may_require_identity),
        _ => false,
    }
}

fn marked(annotations: &[Annotation], method: bool, index: usize) -> bool {
    annotations.iter().any(|a| {
        let Some(usage) = &a.type_use else { return false };
        a.name == MARKER
            && usage.path.is_empty()
            && matches!(usage.target, TypeTarget::Parameter {method: m, index: i} if m == method && usize::from(i) == index)
    })
}

fn requires(ty: &Type, classes: &Classes<'_>, seen: &mut HashSet<*const Type>) -> bool {
    match ty {
        Type::Parameterized(name, args) => {
            classes.find(name).ok().flatten().is_some_and(|class| {
                args.iter().enumerate().any(|(i, arg)| {
                    marked(&class.annotations, false, i) && value_based_type(arg, classes)
                })
            }) || args.iter().any(|t| requires(t, classes, seen))
        }
        Type::Member(outer, inner) => {
            requires(outer, classes, seen) || requires(inner, classes, seen)
        }
        Type::Array(t) | Type::Super(t) | Type::Extends(t) => requires(t, classes, seen),
        Type::Intersection(ts) => ts.iter().any(|t| requires(t, classes, seen)),
        Type::Variable(_, bound) => {
            let bound = bound.resolved();
            seen.insert(std::rc::Rc::as_ptr(&bound)) && requires(&bound, classes, seen)
        }
        Type::Capture(c) => {
            requires(&c.upper, classes, seen) || requires(&c.wildcard, classes, seen)
        }
        _ => false,
    }
}

impl SourceWarnings {
    pub(crate) fn identity_declaration(
        &mut self,
        ty: &Type,
        offset: usize,
        order: usize,
        declaration_start: usize,
    ) {
        self.identity_types.push(TypeSite {
            offset,
            order,
            scope: declaration_start.saturating_sub(1),
            ty: ty.clone(),
        });
    }

    pub(crate) fn identity_type(&mut self, ty: &Type, offset: usize, order: usize) {
        if self.check_identity && may_require_identity(ty) {
            self.identity_types.push(TypeSite {
                offset,
                order,
                scope: offset,
                ty: ty.clone(),
            });
        }
    }
}

pub(super) fn resolve(source: &mut SourceWarnings, classes: &Classes<'_>) {
    for site in &source.identity_types {
        if requires(&site.ty, classes, &mut HashSet::default()) {
            source.events.push(Warning {
                offset: site.offset,
                kind: WarningKind::IdentityExpected {
                    order: site.order,
                    scope: site.scope,
                },
            });
        }
    }
}

fn warn(classes: &Classes<'_>, offset: usize) {
    classes.warnings.borrow_mut().push(Warning {
        offset,
        kind: WarningKind::IdentityExpected {
            order: offset,
            scope: offset,
        },
    });
}

pub(crate) fn declaration(
    classes: &Classes<'_>,
    ty: &Type,
    offset: usize,
    order: usize,
    scope: usize,
) {
    if classes.lint_identity && requires(ty, classes, &mut HashSet::default()) {
        classes.warnings.borrow_mut().push(Warning {
            offset,
            kind: WarningKind::IdentityExpected { order, scope },
        });
    }
}

pub(crate) fn target(classes: &Classes<'_>, ty: &Type, offset: usize) {
    declaration(classes, ty, offset, offset, offset);
}

pub(crate) fn invocation(
    classes: &Classes<'_>,
    method: &Method,
    types: Option<&InvocationTypes>,
    actual: &[Type],
    positions: &[usize],
    varargs: bool,
) {
    if !classes.lint_identity {
        return;
    }
    for (i, (ty, &offset)) in actual.iter().zip(positions).enumerate() {
        let index = if varargs {
            i.min(method.parameter_annotations.len().saturating_sub(1))
        } else {
            i
        };
        if method
            .parameter_annotations
            .get(index)
            .is_some_and(|annotations| {
                annotations
                    .iter()
                    .any(|a| a.name == MARKER && a.type_use.is_none())
            })
            && value_based_type(ty, classes)
        {
            warn(classes, offset);
        }
    }
    if let Some(types) = types {
        for (i, (ty, &offset)) in types.args.iter().zip(&types.sites).enumerate() {
            if marked(&method.annotations, true, i) && value_based_type(ty, classes) {
                warn(classes, offset);
            }
        }
    }
}
