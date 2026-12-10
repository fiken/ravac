mod analyzers;
pub use analyzers::Analyzers;
mod anonymous;
mod local_classes;
use crate::diagnostics::{CaptureKind, CaptureSites};
mod calls;
mod clashes;
pub(crate) use clashes::{
    bound_conflict, check_duplicate_methods, declared_subsignature, overloads,
};
mod conversions;
mod erasure;
pub(crate) use conversions::{unboxed, wrapper};
mod enums;
mod exceptions;
pub(crate) use exceptions::Thrown;
mod generics;
mod infer;
mod inferred_locals;
pub(crate) use generics::{as_super_in_header, direct_parents, field_type};
mod hierarchy;
mod inner_statics;
mod jumps;
pub(crate) use hierarchy::{
    check_inheritance, check_interface_bounds, object_completion_site, resolve_enum_modifiers,
};
pub(crate) use inner_statics::check_inner_statics;
mod hoisting;
mod merged_cases;
mod operators;
mod patterns;
mod primitive_tests;
use patterns::PatternSite;
mod probes;
mod protected;
mod references;
pub(crate) mod resolution;
mod resources;
mod safe_varargs;
mod serialization;
mod specificity;
mod strings;
mod super_access;
use super_access::SuperReceiver;
mod switches;
use switches::YieldContext;
mod type_access;
use type_access::TypeAccess;
mod updates;
use crate::annotation::Annotation;
use crate::classpath::{Classes, FieldSearch};
use crate::diagnostics::{
    AssignmentError, BodyDiagnostic, BodyError, ConstructorPlacement, DeclarationError,
    InitializerReference, VoidTargetError,
};
use crate::hash::{HashMap, HashSet};
pub use strings::{ConcatMode, resolve_constants};

use crate::classfile::{self, AnnotationScope, Code, Held, Pool};
use crate::syntax::*;

fn late_argument(arg: &Expr) -> bool {
    match arg {
        Expr::Call(.., types, _) => types
            .as_deref()
            .and_then(InvocationTypes::explicit)
            .is_none_or(<[Type]>::is_empty),
        _ => arg.uses_diamond(),
    }
}

fn standalone_argument(arg: &Expr) -> bool {
    !late_argument(arg)
        && !matches!(
            arg,
            Expr::Lambda(_) | Expr::MethodReference(..) | Expr::Conditional(..) | Expr::Switch(_)
        )
}

fn check_type(ty: &Type, classes: &Classes<'_>) -> Result<()> {
    validate_type(ty, classes, &mut [].iter().peekable(), &mut None)
}

fn check_declared_type(
    ty: &Type,
    classes: &Classes<'_>,
    class: &Class,
    site: Option<TypeUseSite>,
    mut diagnostics: Option<&mut Vec<BodyDiagnostic>>,
) -> Result<()> {
    let Some(sites) = site.and_then(|k| class.source.as_ref()?.type_application(&k)) else {
        return check_type(ty, classes);
    };
    validate_type(ty, classes, &mut sites.iter().peekable(), &mut diagnostics)
}

pub(crate) fn check_header_types(
    headers: &[HeaderType],
    classes: &Classes<'_>,
    raw: bool,
    mut report: impl FnMut(usize, usize, String),
) {
    let mut errors = Vec::new();
    for header in headers {
        let mut report = |offset, message| report(header.anchor, offset, message);
        let checked = validate_type(
            &header.ty,
            classes,
            &mut header.applications.iter().peekable(),
            &mut raw.then_some(&mut errors),
        );
        for e in errors.drain(..) {
            report(e.offset, e.raw_message(classes));
        }
        if let Err(message) = checked {
            report(header.offset, message);
        }
    }
}

fn validate_type(
    ty: &Type,
    classes: &Classes<'_>,
    sites: &mut std::iter::Peekable<std::slice::Iter<'_, TypeApplication>>,
    diagnostics: &mut Option<&mut Vec<BodyDiagnostic>>,
) -> Result<()> {
    let first = diagnostics.as_ref().map_or(0, |d| d.len());
    let leaf = if let Type::Member(outer, inner) = ty {
        // A qualifier projected to the member's owner is checked as written, like javac's
        // `Validator` on the tree.
        let written = sites.peek().map(|site| &site.ty).filter(|written| {
            matches!(written, Type::Parameterized(..))
                && written.class_name().zip(outer.class_name()).is_some_and(|(w, o)| {
                    w != o && classes.is_subtype(&w, &o).unwrap_or(false)
                })
        });
        match written.cloned() {
            Some(written) => validate_type(&written, classes, sites, diagnostics)?,
            None => validate_type(outer, classes, sites, diagnostics)?,
        }
        let inner_name = inner.class_name().ok_or("expected member class")?;
        if classes.recover_missing && classes.find(&inner_name)?.is_none() {
            return Ok(());
        }
        let member = classes.get(&inner_name)?;
        if member.outer_instance() != outer.class_name().as_deref() {
            return Err(format!(
                "{} is not an inner class of {}",
                member.name,
                outer.signature()
            ));
        }
        inner
    } else {
        ty
    };
    if let Type::Array(element) | Type::Extends(element) | Type::Super(element) = leaf {
        return validate_type(element, classes, sites, diagnostics);
    }
    if let Type::Parameterized(name, args) = leaf {
        if classes.recover_missing && classes.find(name)?.is_none() {
            return Ok(());
        }
        let class = classes.get(name)?;
        let (formals, _) = class
            .signature
            .as_deref()
            .and_then(crate::signature::formals)
            .ok_or_else(|| format!("{name} has no supported type parameters"))?;
        if formals.len() != args.len() {
            return Err(format!("wrong type argument count for {name}"));
        }
        for arg in args {
            validate_type(arg, classes, sites, diagnostics)?;
        }
        let site = sites.next_if(|application| application.ty == *ty);
        if let Some((index, limit)) = invalid_type_bound(classes, ty, class, &formals, args)? {
            let arg = &args[index];
            let (Some(site), Some(errors)) = (site, diagnostics.as_deref_mut()) else {
                return Err(format!(
                    "expected {}, found {}",
                    limit.signature(),
                    arg.signature()
                ));
            };
            let before = errors.len();
            let printed = crate::diagnostics::TypePrinter::new(classes).print(arg);
            for (i, ((formal, _), value)) in formals.iter().zip(args).enumerate() {
                if i == index || matches!(arg, Type::Object(_) | Type::Variable(..)) && arg == value
                {
                    errors.push(BodyDiagnostic {
                        offset: site.arguments[i],
                        kind: BodyError::MethodDeclaration(format!(
                            "compiler.err.not.within.bounds: {printed}, {formal}"
                        )),
                    });
                }
            }
            let count = errors.len() - before;
            errors[first..].rotate_right(count);
        }
    }
    if let Type::Object(name) = ty
        && name != "java/lang/String"
        && !classes.recover_missing
    {
        classes.get(name)?;
    }
    Ok(())
}

/// Positions for the parameterized types `validate_type` visits in `ty`, all at `site`.
fn outer_applications(ty: &Type, site: usize, out: &mut Vec<TypeApplication>) {
    match ty {
        Type::Member(outer, inner) => {
            outer_applications(outer, site, out);
            if let Type::Parameterized(_, args) = &**inner {
                for arg in args {
                    outer_applications(arg, site, out);
                }
                out.push(TypeApplication {
                    ty: ty.clone(),
                    arguments: vec![site; args.len()],
                });
            }
        }
        Type::Array(element) | Type::Extends(element) | Type::Super(element) => {
            outer_applications(element, site, out);
        }
        Type::Parameterized(_, args) => {
            for arg in args {
                outer_applications(arg, site, out);
            }
            out.push(TypeApplication {
                ty: ty.clone(),
                arguments: vec![site; args.len()],
            });
        }
        _ => {}
    }
}

fn invalid_type_bound(
    classes: &Classes<'_>,
    ty: &Type,
    class: &Class,
    formals: &[(&str, Vec<&str>)],
    args: &[Type],
) -> Result<Option<(usize, Type)>> {
    let bindings = generics::bindings(classes, class, ty)?;
    let erroneous = class.erroneous_formals(None);
    for (index, ((name, bounds), arg)) in formals.iter().zip(args).enumerate() {
        if *arg == Type::Wildcard || erroneous.contains(&(index as u8)) {
            continue;
        }
        for (bound_index, sig) in bounds.iter().enumerate() {
            let declared = |site: &Type, bindings: &crate::signature::Bindings<'_>| {
                generics::declared_class_bound(classes, class, name, bound_index, site, bindings)
            };
            let limit = match declared(ty, &bindings) {
                Some(limit) => limit,
                None => crate::signature::ty(&mut &**sig, &bindings)
                    .ok_or("unsupported type parameter bound")?,
            };
            if classes.erroneous_type(&limit)? {
                continue;
            }
            let captured_bound = || {
                let mut captured =
                    generics::capture_at(classes, ty.clone(), std::ptr::from_ref(ty) as usize);
                // Capture checks the inner formal against the enclosing declaration (Types.capture).
                if let Type::Member(outer, _) = &mut captured {
                    let enclosing =
                        classes.get(&outer.class_name().ok_or("expected enclosing class")?)?;
                    **outer = generics::instance_type(classes, enclosing)?;
                }
                let bindings = generics::bindings(classes, class, &captured)?;
                if let Some(limit) = declared(&captured, &bindings) {
                    return Ok(limit);
                }
                crate::signature::ty(&mut &**sig, &bindings)
                    .ok_or_else(|| "unsupported captured parameter bound".into())
            };
            let valid = generics::argument_within_bound(
                classes,
                arg,
                &limit,
                matches!(ty, Type::Member(..)) && sig.starts_with('T'),
                captured_bound,
            )?;
            if !valid {
                return Ok(Some((index, limit)));
            }
        }
    }
    Ok(None)
}

pub(crate) fn assignable(classes: &Classes<'_>, actual: &Type, wanted: &Type) -> Result<bool> {
    subtype_check(classes, actual, wanted, None, true, true)
}

/// Subtyping as javac's cast check uses it: supertypes by substitution, without capture.
fn cast_assignable(classes: &Classes<'_>, actual: &Type, wanted: &Type) -> Result<bool> {
    subtype_check(classes, actual, wanted, None, true, false)
}

struct BoundCheck<'a> {
    variable: &'a Type,
    target: &'a Type,
    parent: Option<&'a BoundCheck<'a>>,
}

fn same_type_reference(a: &Type, b: &Type) -> bool {
    if let (Type::Variable(left, x), Type::Variable(right, y)) = (a, b) {
        if let Some(same_owner) = x.same_lexical_owner(y) {
            return left == right && same_owner;
        }
        if x.same_declaration(y) {
            return true;
        }
    }
    a == b
}

fn equal_with_missing(classes: &Classes<'_>, a: &Type, b: &Type) -> bool {
    if same_type_reference(a, b) || classes.missing_type(a) || classes.missing_type(b) {
        return true;
    }
    match (a, b) {
        (Type::Array(x), Type::Array(y))
        | (Type::Extends(x), Type::Extends(y))
        | (Type::Super(x), Type::Super(y)) => equal_with_missing(classes, x, y),
        (Type::Parameterized(x, xs), Type::Parameterized(y, ys)) => {
            x == y
                && xs.len() == ys.len()
                && xs
                    .iter()
                    .zip(ys)
                    .all(|(u, v)| equal_with_missing(classes, u, v))
        }
        (Type::Member(x, u), Type::Member(y, v)) => {
            equal_with_missing(classes, x, y) && equal_with_missing(classes, u, v)
        }
        _ => false,
    }
}

/// A class type parameter whose bound is missing has javac's error type as its bound.
fn erroneous_class_formal(
    classes: &Classes<'_>,
    name: &str,
    bound: &crate::syntax::VariableBound,
) -> bool {
    let Some(class) = bound
        .lexical_owner()
        .and_then(|owner| classes.find(owner).ok().flatten())
    else {
        return false;
    };
    let erroneous = class.erroneous_formals(None);
    !erroneous.is_empty()
        && class
            .signature
            .as_deref()
            .and_then(crate::signature::formals)
            .and_then(|(formals, _)| formals.iter().position(|(n, _)| *n == name))
            .is_some_and(|i| erroneous.contains(&(i as u8)))
}

fn subtype_check(
    classes: &Classes<'_>,
    actual: &Type,
    wanted: &Type,
    active: Option<&BoundCheck<'_>>,
    allow_raw: bool,
    capture: bool,
) -> Result<bool> {
    let subtype =
        |from: &Type, to: &Type| subtype_check(classes, from, to, active, allow_raw, capture);
    if same_type_reference(actual, wanted)
        || classes.missing_type(actual)
        || classes.missing_type(wanted)
    {
        return Ok(true);
    }
    match (actual, wanted) {
        (Type::Variable(name, bound), _)
            if wanted.reference()
                && (bound.incomplete() || erroneous_class_formal(classes, name, bound)) =>
        {
            Ok(true)
        }
        (Type::Null, target) => Ok(target.reference()),
        // javac's error type is a subtype of every reference type.
        (Type::Capture(c), target)
            if target.reference() && generics::erroneous_glb(classes, &c.upper)? =>
        {
            Ok(true)
        }
        (Type::Capture(from), Type::Capture(_)) if subtype(&from.upper, wanted)? => Ok(true),
        (_, Type::Capture(c)) => {
            if let Type::Intersection(bounds) = actual {
                for bound in bounds {
                    if subtype(bound, wanted)? {
                        return Ok(true);
                    }
                }
            }
            if let Type::Super(lower) = &c.wildcard
                && subtype(actual, lower)?
            {
                return Ok(true);
            }
            match actual {
                Type::Variable(_, bound) => {
                    subtype(&generics::upper_bound(&bound.resolved(), actual), wanted)
                }
                _ => Ok(false),
            }
        }
        (Type::Capture(c), target) => subtype(&c.upper, target),
        (source, Type::Intersection(bounds)) => {
            for bound in bounds {
                if !subtype(source, bound)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        (Type::Intersection(bounds), target) => {
            for bound in bounds {
                if subtype(bound, target)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        (a, b) if a.numeric() && b.numeric() && a.numeric_kind() < b.numeric_kind() => Ok(true),
        (Type::Byte, Type::Short) | (Type::Byte | Type::Char | Type::Short, Type::Int) => Ok(true),
        (source, Type::Super(lower)) => subtype(source, lower),
        (Type::Extends(upper), target) => subtype(upper, target),
        (Type::Variable(_, bound), wanted) => {
            let mut entry = active;
            while let Some(check) = entry {
                if check.variable == actual && check.target == wanted {
                    return Ok(false);
                }
                entry = check.parent;
            }
            let check = BoundCheck {
                variable: actual,
                target: wanted,
                parent: active,
            };
            subtype_check(
                classes,
                &generics::upper_bound(&bound.resolved(), actual),
                wanted,
                Some(&check),
                allow_raw,
                capture,
            )
        }
        (_, Type::Member(outer, inner)) => {
            let name = inner.class_name().ok_or("expected member class")?;
            Ok(match generics::as_super(classes, actual, &name)? {
                Some(Type::Member(owner, member)) => {
                    subtype(&owner, outer)? && subtype(&member, inner)?
                }
                Some(Type::Object(_)) => allow_raw && wanted.reifiable(),
                _ => false,
            })
        }
        (
            Type::Member(..) | Type::Parameterized(..) | Type::Object(_),
            Type::Parameterized(target, args),
        ) => Ok(match captured_as_super(classes, actual, target, capture)? {
            Some(Type::Parameterized(_, got)) => {
                if got.len() != args.len() {
                    return Ok(false);
                }
                // Type argument containment requires subtyping without unchecked conversion.
                let subtype = |from: &Type, to: &Type| {
                    subtype_check(classes, from, to, active, false, capture)
                };
                for (i, (arg, bound)) in got.iter().zip(args).enumerate() {
                    let compatible = match bound {
                        Type::Wildcard => true,
                        Type::Extends(t) => match arg {
                            Type::Extends(a) => subtype(a, t)?,
                            Type::Wildcard | Type::Super(_) => {
                                matches!(t.as_ref(), Type::Object(n) if n == "java/lang/Object")
                                    || match generics::wildcard_upper(classes, target, &got, i) {
                                        Some(upper) => subtype(&upper, t)?,
                                        None => false,
                                    }
                            }
                            _ => subtype(arg, t)?,
                        },
                        Type::Super(t) => match arg {
                            Type::Super(a) => subtype(t, a)?,
                            _ => subtype(t, arg)?,
                        },
                        Type::Parameterized(name, _) if matches!(arg, Type::Parameterized(n, _) if n == name) => {
                            subtype(arg, bound)? && subtype(bound, arg)?
                        }
                        t => {
                            same_type_reference(arg, t)
                                || classes.recover_missing && equal_with_missing(classes, arg, t)
                        }
                    };
                    if !compatible {
                        return Ok(false);
                    }
                }
                true
            }
            // javac compares the enclosing types separately; a raw one holds any outer type.
            Some(Type::Member(_, member)) => subtype(&member, wanted)?,
            Some(Type::Object(_)) => allow_raw && args.iter().all(|t| *t == Type::Wildcard),
            _ => false,
        }),
        (Type::Object(source) | Type::Parameterized(source, _), Type::Object(target)) => {
            classes.is_subtype(source, target)
        }
        (Type::Member(_, inner), Type::Object(_)) => subtype(inner, wanted),
        (Type::Array(a), Type::Array(b)) if a.reference() && b.reference() => subtype(a, b),
        (Type::Array(_), Type::Object(target)) => Ok(matches!(
            target.as_str(),
            "java/lang/Object" | "java/lang/Cloneable" | "java/io/Serializable"
        )),
        _ => Ok(false),
    }
}

/// JLS 4.10.2: the supertypes of a wildcard-parameterized type are those of its capture.
fn captured_as_super(
    classes: &Classes<'_>,
    actual: &Type,
    target: &str,
    capture: bool,
) -> Result<Option<Type>> {
    match actual {
        Type::Parameterized(name, args)
            if capture && name != target && generics::has_wildcard(args) =>
        {
            let site = std::ptr::from_ref(actual) as usize;
            let captured = generics::capture_at(classes, actual.clone(), site);
            generics::as_super(classes, &captured, target)
        }
        _ => generics::as_super(classes, actual, target),
    }
}

fn reference_cast(classes: &Classes<'_>, source: &Type, target: &Type) -> Result<bool> {
    reference_cast_in(classes, source, target, None)
}

fn reference_cast_in(
    classes: &Classes<'_>,
    source: &Type,
    target: &Type,
    active: Option<&BoundCheck>,
) -> Result<bool> {
    if !source.reference() {
        return Ok(false);
    }
    if let Type::Intersection(bounds) = target {
        for bound in bounds {
            if !reference_cast_in(classes, source, bound, active)? {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    if cast_assignable(classes, source, target)? || cast_assignable(classes, target, source)? {
        return Ok(true);
    }
    if let Type::Variable(_, upper) = source {
        return reference_cast_in(
            classes,
            &generics::upper_bound(upper, source),
            target,
            active,
        );
    }
    if let Type::Capture(capture) = source {
        return reference_cast_in(classes, &capture.upper, target, active);
    }
    if let Type::Variable(_, upper) = target {
        return reference_cast_in(
            classes,
            source,
            &generics::upper_bound(upper, target),
            active,
        );
    }
    if let Type::Intersection(bounds) = source {
        for bound in bounds {
            if !reference_cast_in(classes, bound, target, active)? {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    if let (Type::Array(a), Type::Array(b)) = (source, target) {
        return reference_cast_in(classes, a, b, active);
    }
    if matches!(
        source,
        Type::Object(_) | Type::Parameterized(..) | Type::Member(..)
    ) && matches!(
        target,
        Type::Object(_) | Type::Parameterized(..) | Type::Member(..)
    ) {
        let left = source.class_name().unwrap();
        let right = target.class_name().unwrap();
        if left == right {
            return generics::same_class_cast_arguments(classes, source, target, active);
        }
        if !hierarchy::may_share_subtype(classes, classes.get(&left)?, classes.get(&right)?)? {
            return Ok(false);
        }
        return generics::compatible_cast_arguments(classes, source, target, active);
    }
    Ok(false)
}

/// An unresolved name or call gets the `null` type in place of javac's error type.
/// javac's preferred diagnostic position of a value expression, where known.
fn value_site(expr: &Expr) -> Option<usize> {
    match expr {
        Expr::Call(_, _, _, _, Some(site)) => Some(site.arguments),
        Expr::Binary(.., site)
        | Expr::Compound(.., site)
        | Expr::Compare(.., site)
        | Expr::And(.., site)
        | Expr::Or(.., site)
        | Expr::Unary(_, _, site) => Some(site.operator),
        Expr::Increment(.., offset) | Expr::Erroneous(offset, _) => Some(*offset),
        Expr::InvalidWrite(.., site) => Some(site.operator),
        Expr::Assign(_, _, offset) => Some(*offset),
        Expr::Lambda(lambda) => Some(lambda.offset),
        Expr::Conditional(_, _, _, offsets) => Some(offsets.question),
        Expr::Switch(switch) => Some(switch.offset),
        Expr::Index(_, _, site) => Some(*site),
        Expr::ReferenceCast(.., site, _) => Some(site.cast),
        Expr::New(_, args, _, _) | Expr::Anonymous(_, args) => Some(args.offset),
        Expr::MemberNew(_, new) => Some(new.type_site),
        Expr::MethodReference(_, _, offset, _) | Expr::ArrayConstructor(_, offset, ..) => {
            Some(*offset)
        }
        _ => expr.member_offset(),
    }
}

fn erroneous_value(expr: &Expr, ty: &Type) -> bool {
    *ty == Type::Null
        && (matches!(
            expr,
            Expr::Call(..)
                | Expr::New(..)
                | Expr::Anonymous(..)
                | Expr::MemberNew(..)
                | Expr::Index(..)
                | Expr::Erroneous(..)
        ) || expr.member_offset().is_some())
}

fn expect(classes: &Classes<'_>, actual: &Type, wanted: &Type) -> Result<()> {
    if !assignable(classes, actual, wanted)? {
        return Err(format!(
            "expected {}, found {}",
            wanted.signature(),
            actual.signature()
        ));
    }
    Ok(())
}

fn lint_equals(class: &Class, supers: &[&Class], classes: &Classes<'_>) {
    let Some(site) = &class.hierarchy_sites else {
        return;
    };
    if class.flags & (ABSTRACT | INTERFACE | ENUM) != 0
        || class.components.is_some()
        || class.name == "java/lang/Object"
        || class.anonymous.is_some()
            && class
                .interfaces
                .first()
                .is_some_and(|i| i == "java/util/Comparator")
        || !class.methods.iter().any(|m| {
            m.name == "equals"
                && m.flags & (PUBLIC | STATIC) == PUBLIC
                && m.descriptor() == "(Ljava/lang/Object;)Z"
        })
        || std::iter::once(class)
            .chain(supers.iter().copied())
            .any(|c| {
                c.methods.iter().any(|m| {
                    m.name == "hashCode"
                        && m.flags & (PUBLIC | STATIC) == PUBLIC
                        && m.params.is_empty()
                        && m.ret == Type::Int
                })
            })
    {
        return;
    }
    let owner = if class.anonymous.is_some() {
        class.name.replace('/', ".")
    } else if let Some(local) = &class.local {
        local.name.clone()
    } else {
        classes.qualified_name(&class.name)
    };
    classes.warnings.borrow_mut().push(crate::lint::Warning {
        offset: site.declaration,
        kind: crate::lint::WarningKind::EqualsWithoutHash {
            owner,
            anonymous: class.anonymous.is_some(),
            end: site.end,
        },
    });
}

pub enum ClassOutput {
    Encoded(Vec<u8>),
    Deferred(Box<Pool>, Vec<Option<Code>>),
    /// Encoding failed. Report the error where the class would normally be encoded.
    Failed(String),
    /// The class file has already been sent to the writer.
    Written,
}

impl ClassOutput {
    pub fn finish(self, class: &Class, classes: &Classes<'_>) -> Result<Vec<u8>> {
        let mut bytes = match self {
            Self::Encoded(bytes) => bytes,
            Self::Failed(error) => return Err(error),
            Self::Written => return Err("class file already written".into()),
            Self::Deferred(mut pool, mut methods) => {
                if !classes.emits_outer_this(class)? {
                    for code in methods.iter_mut().flatten() {
                        code.remove_outer_this_store(classes.null_check_outer_this)?;
                    }
                }
                protected::renumber_accesses(class, classes, &mut pool);
                protected::emit(class, classes, &mut pool)?;
                encode(class, *pool, methods, classes, None)?.ok_or("class file limit exceeded")?
            }
        };
        classfile::mark_preview(class, classes, &mut bytes);
        Ok(bytes)
    }

    /// Encodes the class now to release the pool and code before the build ends.
    pub fn encode_early(&mut self, class: &Class, classes: &Classes<'_>) {
        if matches!(self, Self::Deferred(..)) {
            let output = std::mem::replace(self, Self::Encoded(Vec::new()));
            *self = match output.finish(class, classes) {
                Ok(bytes) => Self::Encoded(bytes),
                Err(error) => Self::Failed(error),
            };
        }
    }
}

fn declaration_error(
    diagnostics: &mut Option<&mut Vec<BodyDiagnostic>>,
    offset: usize,
    error: &DeclarationError,
) -> Result<()> {
    let Some(errors) = diagnostics else {
        return Err(error.message(false));
    };
    errors.push(BodyDiagnostic {
        offset,
        kind: BodyError::MethodDeclaration(error.message(true)),
    });
    Ok(())
}

/// javac attributes members in source order, visiting field initializers at their declarations.
/// Stable-sort method errors by the member containing their position.
fn sort_by_member(class: &Class, errors: &mut [BodyDiagnostic]) {
    if errors.len() < 2 {
        return;
    }
    let mut starts: Vec<usize> = class
        .fields
        .iter()
        .filter_map(|f| f.offset)
        .chain(
            class
                .methods
                .iter()
                .filter_map(|m| Some(m.source_span.as_deref()?.start)),
        )
        .collect();
    starts.extend(class.initializer_blocks.iter().map(|b| b.offset));
    if let Some(method) = class.methods.iter().find(|m| m.name == "<clinit>") {
        starts.extend(method.body.iter().filter_map(|s| match s.kind {
            Stmt::StaticBlock(start, ..) => Some(start),
            _ => None,
        }));
    }
    starts.sort_unstable();
    // javac's Flow visits the static initializers, checks the static finals, then visits the
    // instance initializers and finally the methods.
    let mut flow_groups: Vec<(usize, u8)> = class
        .fields
        .iter()
        .filter_map(|f| Some((f.offset?, u8::from(f.flags & STATIC == 0))))
        .chain(
            class
                .methods
                .iter()
                .filter_map(|m| Some((m.source_span.as_deref()?.start, 2))),
        )
        .chain(class.initializer_blocks.iter().map(|b| (b.offset, 1)))
        .collect();
    if let Some(method) = class.methods.iter().find(|m| m.name == "<clinit>") {
        flow_groups.extend(method.body.iter().filter_map(|s| match s.kind {
            Stmt::StaticBlock(start, ..) => Some((start, 0)),
            _ => None,
        }));
    }
    flow_groups.sort_unstable();
    let static_finals: HashSet<usize> = class
        .fields
        .iter()
        .filter(|f| f.flags & (STATIC | FINAL) == STATIC | FINAL)
        .filter_map(|f| f.offset)
        .collect();
    // Flow runs its analyzers one after another over the class.
    let flow_key = |error: &BodyDiagnostic, member: usize| -> (u8, u8, usize) {
        let analyzer = match error.kind {
            BodyError::MissingReturn
            | BodyError::InitializerCompletion
            | BodyError::SwitchFlow(_)
            | BodyError::UnreachableStatement => 1,
            BodyError::Assignment(..) => 2,
            BodyError::FlowException(_) => 3,
            _ => 4,
        };
        match error.kind {
            BodyError::Assignment(AssignmentError::DefaultConstructor, _) => (analyzer, 3, 0),
            BodyError::Assignment(AssignmentError::Uninitialized, _)
                if static_finals.contains(&error.offset) =>
            {
                (analyzer, 0, usize::MAX)
            }
            _ => {
                let group = member
                    .checked_sub(1)
                    .and_then(|i| flow_groups.get(i))
                    .map_or(2, |&(_, group)| if group == 0 { 0 } else { group + 1 });
                (analyzer, group, member)
            }
        }
    };
    // Flow checks the default constructor after the initializers.
    let initializers_end = class
        .fields
        .iter()
        .filter_map(|f| f.offset)
        .chain(class.initializer_blocks.iter().map(|b| b.offset))
        .max();
    errors.sort_by_key(|error| {
        let order = match error.kind {
            BodyError::ConstructorPlacement(_, end) => end,
            BodyError::Assignment(AssignmentError::DefaultConstructor, _) => {
                initializers_end.map_or(error.offset, |end| end.max(error.offset))
            }
            _ => error.offset,
        };
        let member = starts.partition_point(|&start| start <= order);
        let (analyzer, group, member) = if error.requires_flow_analysis() {
            flow_key(error, member)
        } else {
            (0, 0, member)
        };
        (
            analyzer,
            group,
            member,
            match error.kind {
                BodyError::ConstructorPlacement(ConstructorPlacement::First(_), _) => (0, 0),
                BodyError::ConstructorPlacement(ConstructorPlacement::Return(method_end), _) => {
                    (1, method_end)
                }
                BodyError::ConstructorPlacement(_, _) => (1, error.offset),
                BodyError::Assignment(AssignmentError::DefaultConstructor, _) => (2, 0),
                _ => (0, 0),
            },
        )
    });
}

/// `this(...)` calls in source order: caller, callee and call site.
type Delegations = Vec<(String, String, Option<usize>)>;

/// Sites of javac's `recursive.ctor.invocation` errors, as `Check.checkCyclicConstructors` finds
/// them.
fn cyclic_constructor_sites(delegates: &Delegations) -> Vec<Option<usize>> {
    fn check<'a>(
        ctor: Option<&'a str>,
        calls: &mut Vec<(&'a str, &'a str)>,
        acyclic: &mut HashSet<&'a str>,
        locked: &mut Vec<&'a str>,
        found: &mut Vec<&'a str>,
    ) {
        let Some(ctor) = ctor.filter(|c| !acyclic.contains(c)) else {
            return;
        };
        if locked.contains(&ctor) {
            found.push(ctor);
        } else {
            locked.push(ctor);
            let next = calls
                .iter()
                .position(|(caller, _)| *caller == ctor)
                .map(|i| calls.remove(i).1);
            check(next, calls, acyclic, locked, found);
            locked.pop();
        }
        acyclic.insert(ctor);
    }
    let mut calls: Vec<_> = delegates
        .iter()
        .map(|(caller, callee, _)| (caller.as_str(), callee.as_str()))
        .collect();
    let callers: Vec<_> = calls.iter().map(|(caller, _)| *caller).collect();
    let (mut acyclic, mut locked, mut found) = (HashSet::default(), vec![], vec![]);
    for caller in callers {
        check(
            Some(caller),
            &mut calls,
            &mut acyclic,
            &mut locked,
            &mut found,
        );
    }
    found
        .into_iter()
        .filter_map(|ctor| delegates.iter().find(|(_, callee, _)| callee == ctor))
        .map(|(_, _, site)| *site)
        .collect()
}

/// javac's record checks in `Attr.visitMethodDef`, one error per position as `Log` reports them.
fn record_member_errors(class: &Class, method: &Method) -> Vec<(usize, String)> {
    let (Some(components), Some(span)) = (&class.components, method.source_span.as_deref()) else {
        return vec![];
    };
    let record = match (&class.member_name, &class.local) {
        (Some(member), _) => member.as_str(),
        (None, Some(local)) => local.name.as_str(),
        _ => class.name.rsplit('/').next().unwrap(),
    };
    let mut errors = vec![];
    let at_name = |errors: &mut Vec<(usize, String)>, message: String| {
        if !errors.iter().any(|(offset, _)| *offset == span.name) {
            errors.push((span.name, message));
        }
    };
    let generic = method
        .binary_signature
        .as_ref()
        .is_some_and(|s| s.starts_with('<'));
    if let Some(component) = components
        .iter()
        .find(|c| method.params.is_empty() && c.name == method.name)
    {
        let reason = if method.flags & PUBLIC == 0 {
            Some("compiler.misc.method.must.be.public".to_string())
        } else if method.ret != component.ty {
            Some(format!(
                "compiler.misc.accessor.return.type.doesnt.match: {}(), {}",
                method.name, component.name
            ))
        } else if !method.exceptions.is_empty() {
            Some("compiler.misc.accessor.method.cant.throw.exception".into())
        } else if generic {
            Some("compiler.misc.accessor.method.must.not.be.generic".into())
        } else if method.flags & STATIC != 0 {
            Some("compiler.misc.accessor.method.must.not.be.static".into())
        } else {
            None
        };
        if let Some(reason) = reason {
            at_name(
                &mut errors,
                format!("compiler.err.invalid.accessor.method.in.record: {record}, ({reason})"),
            );
        }
        return errors;
    }
    if method.name != "<init>"
        || !method
            .params
            .iter()
            .map(|(_, t)| t.erased())
            .eq(components.iter().map(|c| c.ty.erased()))
    {
        return errors;
    }
    let canonical = |reason: &str| {
        format!(
            "compiler.err.invalid.canonical.constructor.in.record: (compiler.misc.canonical), {record}, ({reason})"
        )
    };
    let protection = |flags: u16| match flags & (PUBLIC | PROTECTED | PRIVATE) {
        PRIVATE => 3,
        PROTECTED => 1,
        0 => 2,
        _ => 0,
    };
    if protection(method.flags) > protection(class.flags) {
        let access = match class.flags & (PUBLIC | PROTECTED | PRIVATE) {
            PUBLIC => "public",
            PROTECTED => "protected",
            PRIVATE => "private",
            _ => "package",
        };
        at_name(
            &mut errors,
            canonical(&format!(
                "compiler.misc.canonical.must.not.have.stronger.access: {access}"
            )),
        );
    }
    if method
        .body
        .as_slice()
        .iter()
        .any(|s| matches!(s.kind, Stmt::This(_) | Stmt::Super(..)))
    {
        at_name(
            &mut errors,
            canonical("compiler.misc.canonical.must.not.contain.explicit.constructor.invocation"),
        );
    }
    if generic {
        at_name(
            &mut errors,
            canonical("compiler.misc.canonical.must.not.declare.type.variables"),
        );
    }
    let varargs = method.flags & VARARGS != 0;
    for (i, ((_, ty), component)) in method.params.iter().zip(components).enumerate() {
        let last = i + 1 == components.len();
        if *ty != component.ty || last && component.varargs != varargs {
            if let Some(&offset) = span.parameters.get(i) {
                errors.push((
                    offset,
                    canonical(
                        "compiler.misc.type.must.be.identical.to.corresponding.record.component.type",
                    ),
                ));
            }
        }
    }
    if !method
        .params
        .iter()
        .map(|(n, _)| n)
        .eq(components.iter().map(|c| &c.name))
    {
        at_name(
            &mut errors,
            canonical("compiler.misc.canonical.with.name.mismatch"),
        );
    }
    if !method.exceptions.is_empty() {
        at_name(
            &mut errors,
            canonical(
                "compiler.misc.throws.clause.not.allowed.for.canonical.constructor: (compiler.misc.canonical)",
            ),
        );
    }
    errors
}

/// javac's error types match any type, so a signature with a missing class may override anything.
fn erroneous_signature(classes: &Classes<'_>, method: &Method) -> Result<bool> {
    for (_, ty) in &method.params {
        if classes.erroneous_type(ty)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// javac's superclass iteration stops at an erroneous superclass, before `Object`.
pub(super) fn erroneous_superclass(class: &Class, supers: &[&Class]) -> bool {
    std::iter::once(class)
        .chain(supers.iter().copied())
        .any(|c| c.hierarchy_sites.as_ref().is_some_and(|s| s.invalid_parent))
}

fn invalid_override(method: &Method, name_site: usize) -> (usize, &'static str) {
    match method.override_site {
        Some(site) if method.flags & STATIC != 0 => (
            site.get() as usize - 1,
            "compiler.err.static.methods.cannot.be.annotated.with.override",
        ),
        Some(site) => (
            site.get() as usize - 1,
            "compiler.err.method.does.not.override.superclass",
        ),
        None => (
            name_site,
            "compiler.err.anonymous.diamond.method.does.not.override.superclass: (compiler.misc.diamond.anonymous.methods.implicitly.override)",
        ),
    }
}

pub use calls::MethodOwners as SharedLookups;

pub fn compile(
    class: &Class,
    classes: &Classes<'_>,
    diagnostics: Option<&mut Vec<BodyDiagnostic>>,
) -> Result<Option<ClassOutput>> {
    compile_shared(class, classes, diagnostics, &SharedLookups::default())
}

/// Like `compile`, with lookups shared across classes from the same `classes`.
pub fn compile_shared<'a>(
    class: &'a Class,
    classes: &'a Classes<'_>,
    mut diagnostics: Option<&mut Vec<BodyDiagnostic>>,
    lookups: &SharedLookups<'a>,
) -> Result<Option<ClassOutput>> {
    let mut missing_super = false;
    if classes.recover_missing {
        let mut missing = class
            .hierarchy_sites
            .as_ref()
            .is_some_and(|s| s.unresolved_supertype);
        for parent in class.parent.iter().chain(&class.interfaces) {
            missing |= classes.find(parent)?.is_none();
        }
        // javac attributes a class with an erroneous supertype like any other.
        if missing && diagnostics.is_none() {
            return Ok(None);
        }
        missing_super = missing;
        for parent in class.parent.iter() {
            if classes.find(parent)?.is_none() {
                classes.recover_supertype(parent, false);
            }
        }
        for parent in class.interfaces.iter() {
            if classes.find(parent)?.is_none() {
                classes.recover_supertype(parent, true);
            }
        }
    }
    for (offset, raw, plain) in hierarchy::check_sealing(class, classes)? {
        let Some(errors) = diagnostics.as_deref_mut() else {
            return Err(classes.plain_error(offset, plain, || raw));
        };
        errors.push(BodyDiagnostic {
            offset,
            kind: BodyError::MethodDeclaration(raw),
        });
    }
    // javac completes a local or anonymous class during Attr and reports its supertypes there.
    let mut local_header = false;
    if (class.local.is_some() || class.anonymous.is_some())
        && let Some(sites) = &class.hierarchy_sites
    {
        let mut found = vec![];
        hierarchy::check_supertype_kinds(class, sites, classes, true, |offset, message| {
            found.push((offset, message))
        })?;
        if let Some(&(offset, _)) = found.first() {
            let Some(errors) = diagnostics.as_deref_mut() else {
                let mut plain = vec![];
                hierarchy::check_supertype_kinds(class, sites, classes, false, |_, message| {
                    plain.push(message)
                })?;
                let raw = found.swap_remove(0).1;
                return Err(classes.plain_error(offset, plain.swap_remove(0), || raw));
            };
            for (offset, message) in found {
                errors.push(BodyDiagnostic {
                    offset,
                    kind: BodyError::MethodDeclaration(message),
                });
            }
            local_header = true;
            // javac drops a class from the interfaces; ravac stops at the reported header.
            for name in &class.interfaces {
                if classes
                    .find(name)?
                    .is_some_and(|c| c.flags & INTERFACE == 0)
                {
                    return Ok(None);
                }
            }
        }
    }
    if class.local.is_some() || class.anonymous.is_some() {
        let mut found = vec![];
        let checked = check_duplicate_methods(
            classes,
            class,
            diagnostics.is_some(),
            |offset, _, message| found.push((offset, message)),
        );
        if !classes.recover_missing {
            checked?;
        }
        if let Some(errors) = diagnostics.as_deref_mut() {
            for (offset, message) in found {
                errors.push(BodyDiagnostic {
                    offset,
                    kind: BodyError::MethodDeclaration(message),
                });
            }
        } else if let Some((offset, message)) = found.into_iter().next() {
            return Err(classes.plain_error(offset, message.clone(), || message));
        }
    }
    let supers = classes.superclasses(&class.name)?;
    if let Some(parent) = supers.first()
        && parent.flags & (FINAL | 0x0200) != 0
    {
        if local_header && parent.flags & 0x0200 != 0 {
            return Ok(None);
        }
        // javac reports a final superclass and attributes the class.
        if diagnostics.is_none() && classes.recover_missing {
            return Err(format!("invalid superclass {}", parent.name));
        }
        if diagnostics.is_none() || parent.flags & 0x0200 != 0 {
            return Ok(None);
        }
    }
    let interfaces = hierarchy::interfaces(class, &supers, classes)?;
    let mut inherited: Vec<_> = supers.iter().chain(&interfaces).copied().collect();
    if !erroneous_superclass(class, &supers)
        && let Some(object) = classes.find("java/lang/Object")?
    {
        inherited.push(object);
    }
    let raw = diagnostics.is_some();
    if let Some(definition) = &class.definition {
        let misuses = [
            definition
                .supertype
                .map(|offset| (offset, DeclarationError::AnnotationExtends)),
            definition.type_parameters.map(|offset| {
                let name = classes.qualified_name(&class.name);
                (offset, DeclarationError::GenericAnnotation(name))
            }),
        ];
        for (offset, error) in misuses.into_iter().flatten() {
            // javac's header reports a class after `extends` first, at the same position.
            if matches!(error, DeclarationError::AnnotationExtends)
                && let Some(name) = &definition.extended
                && classes
                    .find(name)?
                    .is_some_and(|c| c.flags & INTERFACE == 0)
            {
                let kind = crate::diagnostics::bounds::SupertypeKind::Interface;
                let Some(errors) = diagnostics.as_deref_mut() else {
                    return Err(kind.message(classes, false));
                };
                errors.push(BodyDiagnostic {
                    offset,
                    kind: BodyError::MethodDeclaration(kind.message(classes, true)),
                });
                continue;
            }
            declaration_error(&mut diagnostics, offset, &error)?;
        }
    }
    let header_start = diagnostics.as_deref().map_or(0, |errors| errors.len());
    let clashes::ClashDiagnostics {
        mut issues,
        mut recoverable,
        mut class_issue_count,
        mut invalid_overrides,
    } = clashes::check(class, &inherited, classes, raw)?;
    // javac's `checkAllDefined` runs first and hides later errors at the class position.
    if let Some(sites) = &class.hierarchy_sites
        && !issues.is_empty()
        && class.flags & (ABSTRACT | INTERFACE) == 0
        && let Some(message) = clashes::first_unimplemented_abstract(classes, class, raw)
    {
        let site = sites.declaration;
        if let Some(issue) = issues.iter_mut().find(|(pos, _)| *pos == site) {
            issue.1 = message;
        } else {
            let index = issues
                .iter()
                .position(|(pos, _)| *pos > site)
                .unwrap_or(issues.len());
            issues.insert(index, (site, message));
            class_issue_count += 1;
        }
    }
    // javac's `checkClassBounds` follows `checkAllDefined` at the class position while attributing.
    if let Some(sites) = &class.hierarchy_sites
        && !issues.iter().any(|(pos, _)| *pos == sites.declaration)
        && let Some(message) = hierarchy::class_bound_conflict(classes, class, raw)?
        && (class.flags & (ABSTRACT | INTERFACE) != 0
            || clashes::first_unimplemented_abstract(classes, class, raw).is_none())
    {
        let site = sites.declaration;
        let index = issues
            .iter()
            .position(|(pos, _)| *pos > site)
            .unwrap_or(issues.len());
        issues.insert(index, (site, message));
        class_issue_count += 1;
    }
    if class.parent.as_deref() == Some("java/lang/Enum")
        && !class.is_enum_declaration()
        && let Some(sites) = &class.hierarchy_sites
    {
        if !raw {
            let message = "only enum declarations can extend java.lang.Enum".to_owned();
            return Err(classes.plain_error(sites.declaration, message, || {
                "compiler.err.enum.no.subclassing".into()
            }));
        }
        recoverable = false;
        issues.insert(
            0,
            (sites.declaration, "compiler.err.enum.no.subclassing".into()),
        );
    }
    for method in &class.methods {
        if let Some(span) = method.source_span.as_deref()
            && span.body == span.end
            && !span.default_value
            && method.flags & (NATIVE | ABSTRACT) == 0
            && !issues.iter().any(|(pos, _)| *pos == span.name)
        {
            recoverable = false;
            issues.push((
                span.name,
                if raw {
                    "compiler.err.missing.meth.body.or.decl.abstract".into()
                } else {
                    format!("missing body for method {}", method.name)
                },
            ));
        }
    }
    if classes.lint_try
        && interfaces
            .iter()
            .any(|i| i.name == "java/lang/AutoCloseable")
        && let Some(sites) = &class.hierarchy_sites
    {
        resources::warn_interrupted_close(
            classes,
            &class.declaration_type(),
            sites.declaration,
            sites.declaration,
        )?;
    }
    if issues.is_empty() && classes.overrides {
        lint_equals(class, &supers, classes);
    }
    let invalid_declaration = !issues.is_empty();
    if invalid_declaration {
        let Some(errors) = diagnostics.as_deref_mut() else {
            return Err(format!(
                "{}: {}",
                classes.qualified_name(&class.name),
                issues[0].1
            ));
        };
        errors.extend(issues.into_iter().map(|(offset, message)| BodyDiagnostic {
            offset,
            kind: BodyError::MethodDeclaration(message),
        }));
    }
    // javac attributes the bodies after these errors; only the overrides and bridges are unusable.
    let invalid_members = invalid_declaration && !recoverable;
    if invalid_members {
        invalid_overrides.extend(
            class
                .methods
                .iter()
                .filter_map(|m| Some(m.source_span.as_deref()?.name)),
        );
    }
    let mut bridges = hierarchy::Bridges::default();
    let serial_access = crate::lint::serial::AccessScope::for_class(class, classes)?;
    let mut pool = Pool::emitting();
    let mut methods = vec![];
    let mut delegates = vec![];
    let method_owners = lookups.clone();
    for field in &class.fields {
        check_declared_type(
            &field.ty,
            classes,
            class,
            field.offset.map(TypeUseSite::At),
            diagnostics.as_deref_mut(),
        )?;
    }
    for field in &class.fields {
        if let (Some(Literal::String(text)), Some(init)) =
            (field.constant.get(), class.field_initializer(field))
        {
            let offset = match &init.expr {
                Expr::Binary(.., site) => Some(site.operator),
                _ => init.offset,
            };
            strings::check_string_constant(
                classes,
                &mut pool,
                diagnostics.as_deref_mut(),
                text,
                offset,
            )?;
        }
    }
    // javac's Attr.visitVarDef for the component fields.
    for component in class.components.iter().flatten() {
        if let Some(offset) = component.offset
            && crate::syntax::records::object_method_name(&component.name)
        {
            let Some(errors) = diagnostics.as_deref_mut() else {
                return Err(format!("illegal record component name {}", component.name));
            };
            errors.push(BodyDiagnostic {
                offset,
                kind: BodyError::MethodDeclaration(format!(
                    "compiler.err.illegal.record.component.name: {}",
                    component.name
                )),
            });
        }
    }
    let mut anonymous_init = None;
    let mut anonymous_method_uncaught = vec![];
    for method in &class.methods {
        if class.anonymous.is_some() && method.name == "<init>" {
            anonymous_init = Some(methods.len());
            methods.push(None);
            continue;
        }
        for (index, exception) in method.exceptions.iter().enumerate() {
            if classes.recover_missing && classes.find(exception)?.is_none() {
                continue;
            }
            classes.get(exception)?;
            if !classes.is_subtype(exception, "java/lang/Throwable")? {
                // javac's Attr.visitMethodDef checks each thrown type against Throwable.
                let site = method
                    .source_span
                    .as_ref()
                    .and_then(|s| s.throws.get(index).copied());
                let (Some(errors), Some(offset)) = (diagnostics.as_deref_mut(), site) else {
                    return Err(format!("{exception} is not throwable"));
                };
                let variable = method
                    .binary_signature
                    .as_deref()
                    .and_then(|s| s.split('^').nth(index + 1))
                    .and_then(|t| t.strip_prefix('T')?.strip_suffix(';'));
                let found = variable.map_or_else(|| classes.qualified_name(exception), Into::into);
                errors.push(BodyDiagnostic {
                    offset,
                    kind: BodyError::MethodDeclaration(format!(
                        "compiler.err.prob.found.req: (compiler.misc.inconvertible.types: {found}, java.lang.Throwable)"
                    )),
                });
            }
        }
        let object_string = method.name == "toString"
            && method.params.is_empty()
            && method.ret == Type::Object("java/lang/String".into())
            && method.flags & (PUBLIC | STATIC) == PUBLIC;
        let overrides = hierarchy::overrides(
            class,
            method,
            &inherited,
            classes,
            &mut pool,
            &mut bridges,
            &invalid_overrides,
        )?;
        let requires_override = method.override_site.is_some() && method.name != "<init>"
            || (class.anonymous.as_ref().is_some_and(|a| a.diamond)
                && method.flags & PRIVATE == 0
                && !method.name.starts_with('<'));
        let component = class.components.as_ref().and_then(|components| {
            components
                .iter()
                .find(|c| method.params.is_empty() && c.name == method.name)
        });
        let accessor_error = component.and_then(|_| safe_varargs::check_accessor(classes, method));
        for (offset, message) in record_member_errors(class, method)
            .into_iter()
            .chain(accessor_error)
        {
            let Some(errors) = diagnostics.as_deref_mut() else {
                return Err(format!("invalid record member {}", method.name));
            };
            errors.push(BodyDiagnostic {
                offset,
                kind: BodyError::MethodDeclaration(message),
            });
        }
        let static_override = method.override_site.is_some() && method.flags & STATIC != 0;
        if static_override
            || requires_override
                && !overrides
                && component.is_none()
                && (missing_super || !object_string && !erroneous_signature(classes, method)?)
        {
            if let (Some(errors), Some(span)) =
                (diagnostics.as_deref_mut(), method.source_span.as_deref())
            {
                let (offset, message) = invalid_override(method, span.name);
                errors.push(BodyDiagnostic {
                    offset,
                    kind: BodyError::MethodDeclaration(message.into()),
                });
            } else {
                return Err(format!(
                    "{} does not override a supported superclass method",
                    method.name
                ));
            }
        }
        if let Some(span) = method.source_span.as_deref() {
            if let Some(error) = safe_varargs::check_declaration(classes, class, method, span.name)
            {
                let Some(errors) = diagnostics.as_deref_mut() else {
                    return Err(error);
                };
                errors.push(BodyDiagnostic {
                    offset: span.name,
                    kind: BodyError::MethodDeclaration(error),
                });
            }
            if span.default_value {
                let error = DeclarationError::DefaultOutsideAnnotation;
                declaration_error(&mut diagnostics, span.name, &error)?;
            }
            if method.flags & ABSTRACT != 0 && class.flags & INTERFACE != 0 && span.body != span.end
            {
                let error = DeclarationError::InterfaceMethodBody;
                declaration_error(&mut diagnostics, span.body, &error)?;
            }
        }
        let mut uncaught = vec![];
        let offset = method.source_span.as_deref().map_or(0, |s| s.start);
        let lower = protected::enter_lower_member(classes, class, offset);
        let mut context = Context::new(class, classes, method, &mut pool);
        context.method_owners = method_owners.clone();
        context.serial_access = serial_access;
        context.uncaught = Some(&mut uncaught);
        context.diagnostics = diagnostics.as_deref_mut();
        let compiled = context.compile_method(&mut delegates);
        drop(lower);
        methods.push(compiled.map_err(|err| format!("{}: {err}", method.name))?);
        if class.anonymous.is_some() && method.source_span.as_deref().is_some() {
            anonymous_method_uncaught.append(&mut uncaught);
        } else if let Some(errors) = diagnostics.as_deref_mut() {
            errors.append(&mut uncaught);
        }
    }
    if let Some(errors) = diagnostics.as_deref_mut() {
        sort_by_member(class, &mut errors[header_start + class_issue_count..]);
    }
    if let Some(index) = anonymous_init {
        let anonymous = class.anonymous.as_ref().unwrap();
        let mut flags = class.methods[index].flags;
        if classes.target_level < 11 && class.flags & ENUM != 0 {
            flags &= !PRIVATE;
        }
        if class.has_instance_initializers() {
            let mut probe = Pool::default();
            let constructor = anonymous.make_constructor(flags);
            let mut context = Context::new(class, classes, &constructor, &mut probe);
            context.method_owners = method_owners.clone();
            context.diagnostics = diagnostics.as_deref_mut();
            context.compile_method(&mut vec![])?;
        }
        let _ = anonymous
            .exceptions
            .set(anonymous.thrown_by_constructor(classes)?);
        let ctor = anonymous
            .constructor
            .get_or_init(|| anonymous.make_constructor(flags));
        let mut context = Context::new(class, classes, ctor, &mut pool);
        context.method_owners = method_owners;
        context.serial_access = serial_access;
        context.diagnostics = diagnostics.as_deref_mut();
        methods[index] = context.compile_method(&mut delegates)?;
        if let Some(errors) = diagnostics.as_deref_mut() {
            // javac attributes the initializers of the body in member order.
            sort_by_member(class, &mut errors[header_start + class_issue_count..]);
            errors.append(&mut anonymous_method_uncaught);
        }
    }
    if let Some(annotation) = class
        .annotations
        .iter()
        .find(|a| a.type_use.is_none() && a.name == "java/lang/FunctionalInterface")
        && class.flags & (INTERFACE | ANNOTATION) == INTERFACE
        && let Some(problem) = references::functional_problem(classes, class, false)?
    {
        let Some(errors) = diagnostics.as_deref_mut() else {
            return Err(format!(
                "{}: Unexpected @FunctionalInterface annotation",
                classes.qualified_name(&class.name)
            ));
        };
        let offset = annotation
            .offset
            .or(class.hierarchy_sites.as_ref().map(|s| s.declaration));
        errors.push(BodyDiagnostic {
            offset: offset.unwrap_or_default(),
            kind: BodyError::MethodDeclaration(format!(
                "compiler.err.bad.functional.intf.anno.1: {problem}"
            )),
        });
    }
    if invalid_members {
        // javac's checkAllDefined comes first, and Log drops later errors at its position.
        if class.flags & (ABSTRACT | INTERFACE) == 0
            && let (Some(sites), Some(errors)) = (&class.hierarchy_sites, diagnostics)
            && let Ok(
                hierarchy::Implementations::Invalid(message)
                | hierarchy::Implementations::Missing(message),
            ) = hierarchy::check_implementations(
                class,
                &supers,
                &interfaces,
                // The erased overrides marked as implementations need not override.
                &mut hierarchy::Bridges::default(),
                classes,
                &mut Pool::default(),
                raw,
            )
            && message.starts_with("compiler.err.does.not.override.abstract")
        {
            let mut index = 0;
            errors.retain(|e| {
                index += 1;
                index <= header_start || e.offset != sites.declaration
            });
            errors.insert(
                header_start,
                BodyDiagnostic {
                    offset: sites.declaration,
                    kind: BodyError::MethodDeclaration(message),
                },
            );
        }
        return Ok(None);
    }
    if let hierarchy::Implementations::Invalid(message)
    | hierarchy::Implementations::Missing(message) = hierarchy::check_implementations(
        class,
        &supers,
        &interfaces,
        &mut bridges,
        classes,
        &mut pool,
        raw,
    )? {
        if let (Some(sites), Some(errors)) = (&class.hierarchy_sites, diagnostics) {
            // javac reports one error per position.
            if !errors[header_start..]
                .iter()
                .any(|e| e.offset == sites.declaration)
            {
                errors.insert(
                    header_start,
                    BodyDiagnostic {
                        offset: sites.declaration,
                        kind: BodyError::MethodDeclaration(message),
                    },
                );
            }
            return Ok(None);
        }
        return Err(message);
    }
    if !bridges.generated.is_empty()
        && let Some(output) = &classes.source_output
    {
        output.bridge_owners.borrow_mut().insert(class.name.clone());
    }
    if invalid_declaration {
        return Ok(None);
    }
    for offset in cyclic_constructor_sites(&delegates) {
        let Some(errors) = diagnostics.as_deref_mut() else {
            return Err("recursive constructor invocation".into());
        };
        errors.push(BodyDiagnostic {
            offset: offset.unwrap_or_default(),
            kind: BodyError::MethodDeclaration("compiler.err.recursive.ctor.invocation".into()),
        });
    }
    if pool.invalid_parameters
        || !classes
            .stop
            .allows(crate::phases::Phase::Generate, classes.recover_missing)
    {
        return Ok(None);
    }
    let owners = hierarchy::bridge_search_order(class, classes);
    pool.sort_bridges(|bridge| hierarchy::bridge_rank(&owners, bridge));
    if classes.compiler_level < 24 {
        let lower = protected::enter_lower_member(classes, class, usize::MAX);
        protected::number_lambda_accesses(class, classes, &mut pool);
        drop(lower);
        pool.order_lambdas();
    } else {
        // javac 23+ runs LambdaToMethod after Lower, over the members in source order.
        pool.sort_lambdas();
    }
    let deserialize = serialization::deserialize_method(&mut pool)?;
    pool.finish_lambda_methods(deserialize);
    let mut oversized = false;
    for (method, code) in class.methods.iter().zip(&mut methods) {
        if let Some(code) = code
            && code.exceeds_size_limit()?
        {
            let Some(errors) = diagnostics.as_deref_mut() else {
                return Err(format!("{}: code too large", method.name));
            };
            let offset = method
                .source_span
                .as_deref()
                .map(|s| s.name)
                .or_else(|| class.hierarchy_sites.as_ref().map(|s| s.declaration))
                .unwrap_or_default();
            errors.push(BodyDiagnostic {
                offset,
                kind: BodyError::MethodDeclaration("compiler.err.limit.code".into()),
            });
            classes.generate_failed.set(true);
            oversized = true;
        }
    }
    if oversized || pool.long_string_reported {
        return Ok(None);
    }
    pool.retain_helper_uses(&mut methods, class, classes)?;
    // Already over the limit. Report the error with its position before deferred writing.
    if pool.exceeded_limit().is_none()
        && (classes.policy.is_some()
            || !class.nested.is_empty() && class.enclosing.is_none()
            || (classes.target_level < 11
                && (class.enclosing.is_some() || !class.nested.is_empty()))
            || classes.may_omit_outer_this(class)?)
    {
        return Ok(Some(ClassOutput::Deferred(Box::new(pool), methods)));
    }
    protected::emit(class, classes, &mut pool)?;
    Ok(encode(class, pool, methods, classes, diagnostics)?.map(ClassOutput::Encoded))
}

fn encode(
    class: &Class,
    mut pool: Pool,
    methods: Vec<Option<Code>>,
    classes: &Classes<'_>,
    diagnostics: Option<&mut Vec<BodyDiagnostic>>,
) -> Result<Option<Vec<u8>>> {
    let err = match classfile::encode(class, &mut pool, methods, classes) {
        Ok(bytes) => return Ok(Some(bytes)),
        Err(err) => err,
    };
    let Some(limit) = pool.exceeded_limit() else {
        return Err(err);
    };
    match (diagnostics, &class.hierarchy_sites) {
        (Some(errors), Some(sites)) => {
            errors.push(BodyDiagnostic {
                offset: sites.declaration,
                kind: BodyError::MethodDeclaration(limit.message(true)),
            });
            Ok(None)
        }
        _ => Err(limit.message(false)),
    }
}

#[derive(Clone, Default, PartialEq, Eq)]
struct FinalAssignments {
    first_repeating_loop: usize,
    local_writes: HashSet<String>,
    definite: HashSet<String>,
    unassigned: HashSet<String>,
    possible: HashSet<String>,
}

struct LoopWrites {
    id: usize,
    first_site: usize,
    flow_errors: usize,
}

struct FinalWriteSite {
    field: bool,
    name: String,
    offset: Option<usize>,
    first_repeating_loop: usize,
}

struct ConditionBranch {
    jumps: Vec<usize>,
    taken: FinalAssignments,
    primitive_boolean: bool,
}

impl FinalAssignments {
    fn resume_after_cleanup(&mut self, path: &Self, entry: &Self) {
        self.definite.extend(path.definite.iter().cloned());
        self.unassigned
            .retain(|n| path.unassigned.contains(n) || !entry.unassigned.contains(n));
    }

    fn record(&mut self, name: &str) {
        self.definite.insert(name.into());
        self.possible.insert(name.into());
    }
    fn merge(&mut self, other: Self) {
        self.first_repeating_loop = self.first_repeating_loop.min(other.first_repeating_loop);
        self.definite.retain(|f| other.definite.contains(f));
        self.possible.extend(other.possible);
        self.local_writes.extend(other.local_writes);
        self.unassigned.extend(other.unassigned);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FunctionalUse {
    Assignment,
    DirectArgument,
    NestedArgument,
}

#[derive(Clone, Copy)]
enum ConditionalContext<'a> {
    BranchScopes(&'a infer::BranchScopes),
    Standalone,
    AnonymousQualifier,
    ReturnEvidence,
    Assignment(&'a Type),
    Argument(&'a Type),
    Applicability(&'a Type),
    /// A method argument typed before its target is known.
    PendingArgument,
    StringOperand,
    /// javac's `Gen.pt` for a standalone numeric conditional.
    Coerce(&'a Type),
}

#[derive(Clone, Copy)]
enum CallContext<'a> {
    Cast(&'a Type, &'a CastOperand),
    Discard,
    Standalone(Option<usize>),
    LocalInitializer,
    ResourceClose,
    ReferenceResult(&'a Type),
    Evidence,
    Infer,
    Target(&'a Type),
}

impl CallContext<'_> {
    fn standalone(expr: &Expr) -> Self {
        Self::Standalone(match expr {
            Expr::Call(_, _, _, _, site) => site.map(|s| s.arguments),
            _ => None,
        })
    }
}

/// How a call handled the enclosing cast.
#[derive(Default)]
struct CastOperand {
    polymorphic: std::cell::Cell<bool>,
    /// Erasure of the value on the stack when the enclosing cast handles conversion, as in javac's
    /// `TransTypes`.
    erased: std::cell::Cell<Option<Type>>,
}

#[derive(Clone, Copy)]
enum FieldRef<'a> {
    Direct(u16),
    /// Through an access method on the host, for the target class, via `C.super` if set, for
    /// the access at the source offset.
    Bridged(&'a Class, &'a str, bool, Option<usize>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum QualifierMode {
    Probe,
    Diagnose,
    Constructor,
}

enum Qualifier<'a, T = ()> {
    Class(&'a Class),
    Value(T),
    Missing(usize, BodyError),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FieldUse {
    Read,
    Write,
    Qualifier(usize),
}

enum Member<'a> {
    Type(&'a Class),
    Missing,
    Field(
        FieldRef<'a>,
        &'a Field,
        &'a Class,
        Type,
        Option<&'a Capture>,
    ),
    CapturedConstant(&'a Literal, &'a Field),
    ArrayLength,
}

impl<'a> Member<'a> {
    fn capture(&self) -> Option<&'a Capture> {
        match self {
            Self::Field(_, _, _, _, capture) => *capture,
            _ => None,
        }
    }

    fn writable(self) -> Result<(FieldRef<'a>, &'a Field, &'a Class, Type)> {
        match self {
            Self::Field(index, f, owner, ty, _) => Ok((index, f, owner, ty)),
            Self::CapturedConstant(_, f) => Err(format!("cannot assign final variable {}", f.name)),
            Self::Missing => Err("unresolved assignment target".into()),
            Self::Type(_) => Err("expected field, found member type".into()),
            Self::ArrayLength => Err("array length is read-only".into()),
        }
    }
}

#[derive(Clone, Copy)]
enum BranchTarget {
    Break(usize),
    Continue(usize),
    Label(usize),
    /// A `yield` crossing a cleanup, with its switch expression and value index in `crossing`.
    Yield(usize, usize),
}

struct HiddenBinding {
    alias: Option<usize>,
    erroneous: bool,
    name: String,
    ty: Type,
    readonly: Option<(usize, AssignmentError)>,
    captures: Option<CaptureSites>,
    reassigned: bool,
}

struct JumpTarget {
    exits: Vec<usize>,
    /// Whether a reachable `break` targets this point (JLS 6.3.2.3).
    reachable_break: bool,
    /// Whether the target is a `switch` statement rather than a loop.
    switch: bool,
    finals: Option<FinalAssignments>,
    resources: usize,
    yields: usize,
}

struct Label {
    name: String,
    exit: JumpTarget,
    loop_index: Option<usize>,
}

impl JumpTarget {
    fn add(&mut self, edge: usize, state: &FinalAssignments) {
        self.exits.push(edge);
        if let Some(joined) = &mut self.finals {
            joined.merge(state.clone());
        } else {
            self.finals = Some(state.clone());
        }
    }
}

struct ScopedLocal {
    depth: usize,
    start: usize,
    slot: usize,
    declaration: LocalDecl,
    blank_default: Option<usize>,
}

/// List shared with probes and snapshots until one of them modifies it.
#[derive(PartialEq, Eq)]
struct SharedVec<T>(std::rc::Rc<Vec<T>>);

impl<T> Default for SharedVec<T> {
    fn default() -> Self {
        Self(Default::default())
    }
}

impl<T> Clone for SharedVec<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T> std::ops::Deref for SharedVec<T> {
    type Target = Vec<T>;

    fn deref(&self) -> &Vec<T> {
        &self.0
    }
}

impl<T: Clone> std::ops::DerefMut for SharedVec<T> {
    fn deref_mut(&mut self) -> &mut Vec<T> {
        std::rc::Rc::make_mut(&mut self.0)
    }
}

struct Context<'a, 'p> {
    class: &'a Class,
    classes: &'a Classes<'a>,
    probes: probes::Shared,
    anonymous_parents: probes::AnonymousParents<'a>,
    diagnostics: Option<&'p mut Vec<BodyDiagnostic>>,
    method: &'p Method,
    lexical_method: &'p Method,
    locals: SharedVec<(String, Type)>,
    scoped_locals: Vec<ScopedLocal>,
    initializing: Option<String>,
    inferring: Option<inferred_locals::InferredLocal>,
    /// Local variable whose initializer is being compiled (javac's `assignedTo` for lambda names).
    declaring: Option<String>,
    initializing_field: Option<&'a Field>,
    attribution_site: Option<usize>,
    in_initializer_block: bool,
    before_super: bool,
    early_return: Option<usize>,
    lambda_receivers: references::ReceiverUses<'p>,
    failed_value_site: Option<usize>,
    /// javac resolves an inaccessible field to its symbol, so an assignment checks its value.
    inaccessible_write: Option<Type>,
    assignment_value_site: Option<usize>,
    /// The next call is cast to its own type rather than to its target, as javac
    /// does for yielded values and arguments.
    own_result: bool,
    /// javac's `defaultSuperCallSite` after a `T.super.f`: field selections report
    /// not.encl.class until a method is checked.
    super_leak: bool,
    captured_calls: Vec<infer::CapturedCall>,
    erased_read: Option<Box<erasure::ErasedRead>>,
    /// The variable type of a compound concatenation, javac's indy result type.
    concat_result: Option<Type>,
    /// The own type of an argument conditional whose arms were coerced to the parameter type.
    coerced_argument: Option<Type>,
    /// TransTypes' `pt` for an intersection cast: the erased type its consumer expects.
    cast_target: Option<Type>,
    /// A string switch's result, declared after Lower's selector temporaries, and then its stash
    /// and slot.
    string_switch_result: Option<(usize, Type)>,
    string_switch_declared: Option<(Vec<(usize, Type)>, usize)>,
    type_test_read: Option<usize>,
    /// The type test operand's read skipped a cast to its generic type.
    type_test_erased: bool,
    /// javac's binding of an erased operand, `expr instanceof T $temp && $temp instanceof p`: its
    /// slot and the jumps taken when the reference test fails.
    erased_test: Option<(usize, Vec<usize>)>,
    deferred_read: Option<usize>,
    resources: Vec<resources::Cleanup>,
    resource_uses: HashMap<String, std::rc::Rc<std::cell::Cell<bool>>>,
    loops: Vec<JumpTarget>,
    yields: Vec<switches::YieldTarget>,
    breaks: Vec<JumpTarget>,
    labels: Vec<Label>,
    catches: Vec<String>,
    lambda_throws: Option<&'p [Type]>,
    lambda_site: Option<usize>,
    /// Source offset of the outermost lambda being compiled.
    outermost_lambda: Option<usize>,
    /// Access methods of call receivers, numbered once the arguments are, as in `Lower`.
    access_frames: Vec<protected::AccessFrame>,
    lambda_argument: bool,
    unchecked_argument: bool,
    /// Selector offset of a call typed as an argument of an enclosing call.
    argument_call: Option<usize>,
    loose_applicability: bool,
    thrown: Option<Vec<Thrown>>,
    uncaught: Option<&'p mut Vec<BodyDiagnostic>>,
    inferred_returns: Option<probes::LambdaReturns>,
    /// Records the scope of each lambda result expression for the JLS 18.5.2.2 driver.
    return_scopes: Option<infer::BranchScopes>,
    rethrow_types: HashMap<String, Vec<Type>>,
    protected_writes: Vec<FinalAssignments>,
    final_locals: HashMap<String, (usize, AssignmentError)>,
    local_constants: HashMap<String, Literal>,
    /// Constant locals without a slot, by index in `locals`, as javac's `Gen.visitVarDef` emits
    /// no code for them without `-g`.
    virtual_locals: HashMap<String, usize>,
    probing_types: bool,
    /// The argument parenthesis of a call typed against the formal of an inapplicable
    /// generic method.
    nested_argument_reason: Option<usize>,
    trace_resolution: bool,
    /// The applicable candidates of a call resolved before its arguments are typed, with the
    /// call site and the selected one, for the verbose resolution note.
    preselected_overloads: Option<(Option<usize>, Vec<calls::Candidate<'a>>, usize)>,
    recover_ambiguous_calls: bool,
    /// javac argument positions for calls being resolved, stored consecutively. `argument_frames`
    /// holds each call's start, innermost last.
    argument_positions: Vec<usize>,
    argument_frames: Vec<usize>,
    /// Method lookup classes keyed by class address, shared across contexts for the same class and
    /// their probes.
    method_owners: calls::MethodOwners<'a>,
    /// Opening `(` of the call being resolved, where javac reports errors found during the
    /// post-selection check.
    call_parens: Vec<Option<usize>>,
    branch_call_errors: Option<Vec<(usize, String, &'static str)>>,
    /// Inference errors by invocation `(`, reported if the result does not fit the target.
    target_errors: HashMap<usize, (String, String)>,
    /// Invocations whose type cannot be inferred against the target even if the result fits it.
    forced_target_errors: HashSet<usize>,
    /// The function type parameters a reference search reports, when it searches with the
    /// inferred method's own type variables left free.
    reference_display: std::cell::RefCell<Option<Vec<Type>>>,
    /// Function type parameters with the inferred method's own type variables left free.
    reference_search_free: std::cell::RefCell<Option<Vec<Type>>>,
    missing_return_fields: Vec<(String, Option<usize>)>,
    next_loop: usize,
    final_write_sites: Vec<FinalWriteSite>,
    finals: FinalAssignments,
    serial_access: Option<crate::lint::serial::AccessScope>,
    capture_context: CaptureKind,
    lambda_inputs: HashMap<String, CaptureSites>,
    /// Write sites among `lambda_inputs`.
    lambda_input_writes: HashSet<usize>,
    capture_uses: HashMap<String, CaptureSites>,
    initializer_static: Option<bool>,
    reassigned: HashSet<String>,
    forbidden_locals: HashSet<String>,
    /// Indices in `locals` of pattern variables within the expression or statement that introduced
    /// them.
    match_bindings: HashSet<usize>,
    /// Type and slot of each pattern variable by name offset.
    declared_bindings: HashMap<usize, (Type, usize)>,
    /// Static type of the last type test's operand.
    type_test_source: Option<Type>,
    /// Indices in `locals` of bindings sharing a hoisted placeholder's slot.
    slot_aliases: HashMap<usize, usize>,
    /// Binding contexts by binding key, as `hoisting` registered them.
    hoist_roots: HashMap<usize, std::rc::Rc<[hoisting::HoistDecl]>>,
    /// The slot the next `push_local` aliases.
    pending_alias: Option<usize>,
    /// Keys javac's `processCases` replaces with another case's binding.
    hoist_aliases: HashMap<usize, usize>,
    /// Component tests of a merged record case its nested switches made.
    merged_prefix: Option<Vec<Vec<usize>>>,
    /// Ordinary switch dispatch places case bindings by position.
    hoist_disabled: bool,
    /// Start of javac's innermost scope in `locals` (block, binding environment, `for`, `case` or
    /// record pattern).
    binding_scope: usize,
    /// Indices in `locals` of `var` locals with javac's error type.
    erroneous_locals: HashSet<usize>,
    /// Errors of javac's AssignAnalyzer so far.
    flow_errors: usize,
    /// `var` bindings of an erroneous record pattern, which javac types as none.
    none_locals: HashSet<usize>,
    /// Name positions of bindings that triggered `match.binding.exists` (javac's `CLASH`).
    clashed_bindings: HashSet<usize>,
    conditional: bool,
    /// Whether the current statement is unreachable.
    dead_code: bool,
    /// The next condition is an `if` condition that javac's `Lower` drops.
    lower_condition: bool,
    /// The next condition is a `?:` condition, which javac's `Lower` folds like an `if` one.
    lower_conditional: bool,
    /// Checks the receiver of a constant field read by simple name without using it, as javac's
    /// `Gen.genExpr` loads only the value.
    constant_receiver: bool,
    /// Whether the last method reference became a lambda, as javac 25's `TransTypes` makes it.
    early_lambda: bool,
    discarded_catch: bool,
    /// Number of locals preceding the current `when` guard.
    guard_locals: Option<usize>,
    /// Constructor call (argument position) whose type an analyzer probe requested.
    observe: Option<usize>,
    observed: Option<Type>,
    pool: &'p mut Pool,
    code: Code,
}

impl<'a, 'p> Context<'a, 'p> {
    fn new(
        class: &'a Class,
        classes: &'a Classes<'a>,
        method: &'p Method,
        pool: &'p mut Pool,
    ) -> Self {
        Self {
            class,
            classes,
            probes: Default::default(),
            anonymous_parents: Default::default(),
            diagnostics: None,
            method,
            lexical_method: method,
            locals: Default::default(),
            scoped_locals: vec![],
            initializing: None,
            inferring: None,
            declaring: None,
            initializing_field: None,
            attribution_site: method.source_span.as_deref().map(|s| s.body),
            in_initializer_block: false,
            before_super: false,
            early_return: None,
            lambda_receivers: Default::default(),
            failed_value_site: None,
            inaccessible_write: None,
            assignment_value_site: None,
            own_result: false,
            super_leak: false,
            captured_calls: vec![],
            erased_read: None,
            concat_result: None,
            coerced_argument: None,
            cast_target: None,
            string_switch_result: None,
            string_switch_declared: None,
            type_test_read: None,
            type_test_erased: false,
            erased_test: None,
            deferred_read: None,
            resources: vec![],
            resource_uses: HashMap::default(),
            loops: vec![],
            yields: vec![],
            breaks: vec![],
            labels: vec![],
            catches: vec![],
            lambda_throws: None,
            lambda_site: None,
            outermost_lambda: None,
            access_frames: Vec::new(),
            lambda_argument: false,
            unchecked_argument: false,
            argument_call: None,
            loose_applicability: false,
            thrown: None,
            uncaught: None,
            inferred_returns: None,
            return_scopes: None,
            rethrow_types: HashMap::default(),
            protected_writes: vec![],
            final_locals: HashMap::default(),
            local_constants: HashMap::default(),
            virtual_locals: HashMap::default(),
            probing_types: false,
            nested_argument_reason: None,
            trace_resolution: pool.emitting && classes.resolution_notes.is_some(),
            preselected_overloads: None,
            recover_ambiguous_calls: false,
            argument_positions: vec![],
            argument_frames: vec![],
            method_owners: Default::default(),
            call_parens: vec![],
            branch_call_errors: None,
            target_errors: HashMap::default(),
            forced_target_errors: HashSet::default(),
            reference_display: Default::default(),
            reference_search_free: Default::default(),
            missing_return_fields: vec![],
            next_loop: 0,
            final_write_sites: vec![],
            finals: FinalAssignments::default(),
            serial_access: None,
            capture_context: CaptureKind::InnerClass,
            lambda_inputs: HashMap::default(),
            lambda_input_writes: HashSet::default(),
            capture_uses: HashMap::default(),
            initializer_static: match method.name.as_str() {
                "<init>" => Some(false),
                "<clinit>" => Some(true),
                _ => None,
            },
            reassigned: HashSet::default(),
            forbidden_locals: HashSet::default(),
            match_bindings: HashSet::default(),
            declared_bindings: HashMap::default(),
            type_test_source: None,
            slot_aliases: HashMap::default(),
            hoist_roots: HashMap::default(),
            pending_alias: None,
            hoist_aliases: HashMap::default(),
            merged_prefix: None,
            hoist_disabled: false,
            binding_scope: 0,
            erroneous_locals: HashSet::default(),
            flow_errors: 0,
            none_locals: HashSet::default(),
            clashed_bindings: HashSet::default(),
            dead_code: false,
            lower_condition: false,
            lower_conditional: false,
            constant_receiver: false,
            early_lambda: false,
            discarded_catch: false,
            guard_locals: None,
            conditional: false,
            observe: None,
            observed: None,
            pool,
            code: Code::default(),
        }
    }

    fn compile_method(mut self, delegates: &mut Delegations) -> Result<Option<Code>> {
        let method = self.method;
        if method.flags & STATIC == 0 {
            self.declare("this", &Type::Object(self.class.name.clone()))?;
        }
        if method.name == "<init>"
            && let Some(outer) = self.class.outer_instance()
        {
            self.declare("<outer>", &Type::Object(outer.into()))?;
        }
        let hidden = generics::hidden_parameters(self.class, method);
        // javac does not validate the parameters of an anonymous class's synthetic constructor.
        let synthetic = method.name == "<init>" && self.class.anonymous.is_some();
        for (index, (name, ty)) in method.params.iter().enumerate() {
            if !synthetic {
                self.check_declared_type(
                    ty,
                    method.source_span.as_deref().and_then(|s| {
                        Some(TypeUseSite::Parameter(s.name, index.checked_sub(hidden)?))
                    }),
                )?;
            }
            self.push_local(name, ty);
            // javac gives a declared type it reports inaccessible its error type.
            if !synthetic
                && index >= hidden
                && method.source_span.is_some()
                && !method.name.starts_with("lambda$")
                && self.inaccessible_receiver_class(ty)?.is_some()
            {
                self.erroneous_locals.insert(self.locals.len() - 1);
            }
        }
        // Like javac's `Gen.genMethod`, the limit leaves out captured variables.
        let declared_slots = self.local_slots();
        if method.name == "<init>" {
            for c in self.class.local_captures() {
                self.declare_validated(&format!("<capture:{}>", c.local), &c.field.ty)?;
            }
        }
        self.check_declared_type(
            &method.ret,
            method
                .source_span
                .as_deref()
                .map(|s| TypeUseSite::At(s.name)),
        )?;
        if declared_slots > 255 {
            return Err("too many method parameters".into());
        }
        if method.flags & (ABSTRACT | NATIVE) != 0 {
            return Ok(None);
        }
        let parameter_scope = self.locals.len();
        let mut initializer_annotations = None;
        let mut body = method.body.as_slice();
        if method.name == "<init>" {
            self.source_line(method.source_span.as_deref().map(|s| s.body).or_else(|| {
                self.class
                    .hierarchy_sites
                    .as_ref()
                    .map(|sites| sites.declaration)
            }));
        }
        if method.name == "<init>" {
            let parent = self.class.parent.as_deref().unwrap();
            let invocation = body
                .iter()
                .position(|s| matches!(s.kind, Stmt::This(_) | Stmt::Super(..)))
                .filter(|&index| index == 0 || self.classes.compiler_level >= 22);
            if let Some(components) = &self.class.components
                && let Some(span) = method.source_span.as_deref()
                && !method
                    .params
                    .iter()
                    .map(|(_, ty)| ty.erased())
                    .eq(components.iter().map(|c| c.ty.erased()))
                && !span.record_delegates
            {
                self.attribution_error(
                    span.name,
                    BodyError::NonCanonicalConstructor(self.class.name.clone()),
                );
            }
            if let Some(index) = invocation {
                let (prologue, invocation) = body.split_at(index);
                self.before_super = true;
                for stmt in prologue {
                    if !self.statement(stmt)? {
                        return Err("unreachable constructor invocation".into());
                    }
                }
                if !prologue.is_empty()
                    && self.classes.compiler_level >= 23
                    && self.classes.source_level < 25
                    && !self.classes.preview
                    && let Stmt::This(args) | Stmt::Super(_, args) = &invocation[0].kind
                {
                    self.attribution_error(args.offset, BodyError::FlexibleConstructorsDisabled);
                }
                self.source_line(invocation[0].offset);
                body = invocation;
            }
            let delegate_site = body.first().and_then(|s| match &s.kind {
                Stmt::This(args) => Some(args.offset),
                _ => None,
            });
            let delegating = delegate_site.is_some();
            if !delegating {
                if self.classes.compiler_level < 24 {
                    self.store_enclosing_instance();
                }
                for c in self.class.local_captures() {
                    let (slot, ty) = self
                        .slot(&format!("<capture:{}>", c.local))
                        .ok_or("missing local class capture parameter")?;
                    self.code.op(0x2a, 1);
                    self.code.load(slot, &ty)?;
                    let field = self
                        .pool
                        .field(&self.class.name, &c.field.name, &ty.descriptor());
                    self.code.indexed(0xb5, field, -ty.width() - 1);
                }
                if self.classes.compiler_level >= 24 {
                    self.store_enclosing_instance();
                }
            }
            if self.class.name == "java/lang/Object" && !delegating {
                // The root class has no superclass, so its constructor calls none.
                if let Some(Statement {
                    kind: Stmt::Super(..),
                    offset: Some(offset),
                }) = body.first()
                {
                    let message = if self.diagnostics.is_some() {
                        "compiler.err.no.superclass: java.lang.Object"
                    } else {
                        "java.lang.Object has no superclass."
                    };
                    self.case_error(*offset, BodyError::MethodDeclaration(message.into()))?;
                    body = &body[1..];
                }
            } else if self.class.is_enum_declaration() && !delegating {
                if let Some(Statement {
                    kind: Stmt::Super(..),
                    offset,
                }) = body.first()
                {
                    let offset = offset.ok_or("explicit super(...) in an enum constructor")?;
                    self.attribution_error(
                        offset,
                        BodyError::EnumSuperCall(self.class.name.clone()),
                    );
                    body = &body[1..];
                    self.before_super = false;
                }
                self.load_this()?;
                self.code.local(0x19, 1, 1)?;
                self.code.local(0x15, 2, 1)?;
                let init = self.pool.method(parent, "<init>", "(Ljava/lang/String;I)V");
                self.code.indexed(0xb7, init, -3);
            } else if parent == "java/lang/Enum"
                && !delegating
                && self.diagnostics.is_some()
                && !matches!(
                    body.first().map(|s| &s.kind),
                    Some(Stmt::Super(_, args)) if !args.values.is_empty()
                )
            {
                // javac prepends the name and ordinal to the arguments of a `java.lang.Enum`
                // constructor call; the class already has `enum.no.subclassing`.
                if matches!(body.first().map(|s| &s.kind), Some(Stmt::Super(..))) {
                    body = &body[1..];
                }
                self.before_super = false;
            } else if let Some(super_init) = self
                .class
                .anonymous
                .as_ref()
                .and_then(|a| a.super_constructor.get())
            {
                self.code.op(0x2a, 1);
                let mut width = 1;
                if super_init.outer.is_some() && super_init.qualifier.is_none() {
                    let parent = self.classes.superclasses(&self.class.name)?[0];
                    let before_super = std::mem::replace(&mut self.before_super, true);
                    let site = self.class.hierarchy_sites.as_ref().map(|s| s.declaration);
                    self.load_enclosing_instance_at(parent, site)?;
                    self.before_super = before_super;
                    width += 1;
                }
                let mut slot = 1 + usize::from(self.class.outer_instance().is_some());
                if super_init.qualifier.is_some() {
                    self.code.local(0x19, slot, 1)?;
                    self.check_not_null(None);
                    width += 1;
                    slot += 1;
                }
                for (_, ty) in &super_init.params {
                    self.code.load(slot, ty)?;
                    slot += ty.width() as usize;
                    width += ty.width();
                }
                for local in &super_init.captures {
                    let (slot, ty) = self
                        .slot(&format!("<capture:{local}>"))
                        .ok_or("missing superclass capture")?;
                    self.code.load(slot, &ty)?;
                    width += ty.width();
                }
                let descriptor = if let Some((bridge, index)) = &super_init.bridge {
                    self.code.constructor_access(parent, *index);
                    width += 1;
                    bridge
                } else {
                    &super_init.descriptor
                };
                let index = self.pool.method(parent, "<init>", descriptor);
                self.code.indexed(0xb7, index, -width);
            } else {
                let constructor_site = match body.first() {
                    Some(Statement {
                        kind: Stmt::Super(_, args),
                        ..
                    }) if args.explicit_selector.is_some() => args.explicit_selector,
                    first => first.and_then(|s| s.offset),
                };
                let explicit_super = matches!(body.first().map(|s| &s.kind), Some(Stmt::Super(..)));
                let this_call = matches!(body.first().map(|s| &s.kind), Some(Stmt::This(..)));
                let access_site = match body.first().map(|s| &s.kind) {
                    Some(Stmt::This(args) | Stmt::Super(_, args)) => Some(args.offset),
                    _ => self
                        .method
                        .source_span
                        .as_deref()
                        .map(|span| span.body)
                        .or_else(|| self.class.hierarchy_sites.as_ref().map(|s| s.declaration)),
                };
                let explicit = match body.first().map(|s| &s.kind) {
                    Some(Stmt::Super(_, args) | Stmt::This(args)) => {
                        args.constructor_types.as_deref()
                    }
                    _ => None,
                };
                let call_end = match body.first().map(|s| &s.kind) {
                    Some(Stmt::Super(_, args) | Stmt::This(args)) => Some(args.end),
                    _ => None,
                };
                let call_paren = match body.first().map(|s| &s.kind) {
                    Some(Stmt::Super(_, args) | Stmt::This(args)) => Some(args.offset),
                    _ => None,
                };
                let (owner_name, qualifier, args, last_arg, positions) = match body {
                    [
                        Statement {
                            kind: Stmt::Super(qualifier, args),
                            ..
                        },
                        rest @ ..,
                    ] => {
                        body = rest;
                        (
                            parent,
                            qualifier.as_ref(),
                            args.values.as_slice(),
                            Some(args.last.into()),
                            Some(&*args.positions),
                        )
                    }
                    [
                        Statement {
                            kind: Stmt::This(args),
                            ..
                        },
                        rest @ ..,
                    ] => {
                        body = rest;
                        (
                            self.class.name.as_str(),
                            None,
                            args.values.as_slice(),
                            Some(args.last.into()),
                            Some(&*args.positions),
                        )
                    }
                    _ => (parent, None, &[][..], None, None),
                };
                let scope = self.locals.len();
                self.before_super = true;
                if let Some(types) = explicit {
                    self.instruction_annotations(&types.annotations)?;
                }
                let invalid_parent = !delegating
                    && self
                        .class
                        .hierarchy_sites
                        .as_ref()
                        .is_some_and(|s| s.invalid_parent);
                let (args, qualifier) = if invalid_parent {
                    for arg in args.iter().filter(|arg| !calls::deferred_argument(arg)) {
                        self.diagnose_argument_expressions(std::slice::from_ref(arg), false);
                    }
                    if let Some(qualifier) = qualifier {
                        self.diagnose_argument_expressions(std::slice::from_ref(qualifier), false);
                    }
                    (&[][..], None)
                } else {
                    (args, qualifier)
                };
                let (desc, arity) = if owner_name == "java/lang/Object"
                    && args.is_empty()
                    && qualifier.is_none()
                {
                    self.code.op(0x2a, 1);
                    ("()V".into(), 0)
                } else {
                    'call: {
                        let owner = self.classes.get(owner_name)?;
                        // Enter reported an inaccessible superclass. javac treats it as erroneous and
                        // skips constructor lookup.
                        if !self.type_accessible(owner)? {
                            if self.diagnostics.is_none() && !self.classes.entered_with_errors {
                                return Err(format!("inaccessible superclass '{owner_name}'"));
                            }
                            return Ok(None);
                        }
                        if self.classes.compiler_level >= 24
                            && self.class.local_crosses_static(owner, false)
                        {
                            self.case_error(
                                if explicit_super {
                                    constructor_site
                                } else {
                                    access_site
                                }
                                .unwrap_or_default(),
                                BodyError::LocalInStatic(
                                    owner.local.as_ref().unwrap().name.clone(),
                                ),
                            )?;
                            return Ok(None);
                        }
                        let implicit_outer = if qualifier.is_none()
                            && let Some(required) = owner.outer_instance()
                        {
                            let site = if explicit_super {
                                constructor_site
                            } else {
                                access_site
                            }
                            .unwrap_or_default();
                            match self.enclosing_instance_from(owner, true)? {
                                None => {
                                    self.attribution_error(
                                        site,
                                        BodyError::EnclosingInstanceRequired(owner_name.to_owned()),
                                    );
                                    return Ok(None);
                                }
                                Some((_, true)) => {
                                    self.non_static_variable("this", Some(site))?;
                                    return Ok(None);
                                }
                                Some(_) if self.class.flags & STATIC != 0 => {
                                    self.classes.lower_errors.borrow_mut().push(BodyDiagnostic {
                                        offset: access_site.unwrap_or_default(),
                                        kind: BodyError::NoEnclosingInstance(required.to_owned()),
                                    });
                                    None
                                }
                                Some((scope, false)) => Some(scope),
                            }
                        } else {
                            None
                        };
                        let receiver = self.lexical_instance_type(self.class)?;
                        let qualified_outer = if let Some(base) = qualifier
                            && owner.outer_instance().is_none()
                            && self.diagnostics.is_some()
                        {
                            self.attribution_error(
                                constructor_site.unwrap_or_default(),
                                BodyError::IllegalQualifiedSuper(owner.name.clone()),
                            );
                            // javac attributes the qualifier against the superclass type.
                            let site = generics::as_super(self.classes, &receiver, &owner.name)?
                                .unwrap_or_else(|| Type::Object(owner.name.clone()));
                            if let Some(at) = erasure::read_site(base) {
                                let depth = self.code.stack_depth();
                                self.checked_assignment_at(base, &site, Some(at))?;
                                while self.code.stack_depth() > depth {
                                    self.code.op(0x57, -1);
                                }
                            } else {
                                self.diagnose_argument_expressions(
                                    std::slice::from_ref(base),
                                    false,
                                );
                            }
                            None
                        } else if let Some(base) = qualifier {
                            let outer = owner.outer_instance().ok_or_else(|| {
                                format!("{} does not take an enclosing instance", owner.name)
                            })?;
                            let required =
                                match generics::as_super(self.classes, &receiver, &owner.name)? {
                                    Some(Type::Member(enclosing, _)) => *enclosing,
                                    _ => Type::Object(outer.to_owned()),
                                };
                            let qualify = |this: &mut Self| -> Result<()> {
                                // javac attributes the qualifier against the enclosing type.
                                if this.diagnostics.is_some()
                                    && let Some(at) = erasure::read_site(base)
                                {
                                    let actual = this
                                        .deferring_read(base, |s| s.target_expr(base, &required))?;
                                    this.coerce_erased_read(base, &required)?;
                                    let actual =
                                        generics::capture_conversion(this.classes, actual, base);
                                    this.convert_assignment_at(&actual, &required, base, Some(at))?;
                                    this.check_not_null(None);
                                    return Ok(());
                                }
                                let context = CallContext::standalone(base);
                                let actual = this.invocation_expr(base, context)?;
                                if actual.class_name().is_none() {
                                    return Err("a superclass constructor qualifier requires an \
                                            enclosing object"
                                        .into());
                                }
                                this.convert(&actual, &required)?;
                                // Attr.makeNullCheck skips a `new` instance.
                                if !matches!(
                                    base,
                                    Expr::New(..) | Expr::Anonymous(..) | Expr::MemberNew(..)
                                ) {
                                    this.check_not_null(None);
                                }
                                Ok(())
                            };
                            // Lower passes the qualifier as the first argument, after `this`.
                            if base.contains_switch() || args.iter().any(Expr::contains_switch) {
                                qualify(&mut self)?;
                                let slot = self.declare("<super qualifier>", &required)?;
                                self.code.store(slot, &required)?;
                                Some((Err(slot), required))
                            } else {
                                let (result, code) = self.nested_code_ahead(1, qualify);
                                result?;
                                Some((Ok(code), required))
                            }
                        } else {
                            None
                        };
                        let Some(mut candidates) = self.constructor_candidates(
                            owner,
                            Some(&receiver),
                            args,
                            explicit,
                            if explicit.is_some() {
                                constructor_site
                            } else {
                                access_site
                            },
                            calls::ConstructorUse::Super,
                        )?
                        else {
                            return Ok(None);
                        };
                        let mut saved = SavedCallArguments::default();
                        let input_args = args;
                        let args = if args.iter().any(Expr::branches) {
                            let Some(params) =
                                self.with_argument_positions((positions, call_paren), |this| {
                                    this.branch_parameters(
                                        owner,
                                        calls::ReceiverType::Lexical(Some(&receiver)),
                                        &mut candidates,
                                        args,
                                        (constructor_site, last_arg),
                                        None,
                                        None,
                                    )
                                })?
                            else {
                                return Ok(None);
                            };
                            let storage = if args.iter().any(Expr::contains_switch) {
                                ArgumentStorage::Locals
                            } else {
                                ArgumentStorage::Buffers
                            };
                            saved = self.save_call_arguments(args, &params, storage)?;
                            saved.names.as_slice()
                        } else {
                            args
                        };
                        self.code.op(0x2a, 1);
                        let mut below = vec![Held::UninitializedThis];
                        if let Some((qualifier, ty)) = qualified_outer {
                            match qualifier {
                                Ok(code) => self.append_qualifier(code, &below)?,
                                Err(slot) => self.code.load(slot, &ty)?,
                            }
                            below.push(Held::Value(ty));
                        } else if let Some(scope) = implicit_outer {
                            self.load_lexical_this(scope)?;
                            below.push(Held::Value(Type::Object(scope.name.clone())));
                        } else if owner.outer_instance().is_some() {
                            self.code.op(0x01, 1);
                            below.push(Held::Value(Type::Null));
                        }
                        let Some(mut call) =
                            self.with_argument_positions((positions, call_paren), |this| {
                                this.select(
                                    owner,
                                    calls::ReceiverType::Lexical(Some(&receiver)),
                                    &mut candidates,
                                    args,
                                    CallContext::Infer,
                                    // javac reports an implicit `super()` at the constructor body.
                                    if explicit_super || this_call {
                                        constructor_site.or(access_site)
                                    } else {
                                        access_site
                                    },
                                    calls::ArgumentCheck::Invocation {
                                        originals: Some(input_args),
                                        unchecked: saved.unchecked,
                                        explicit: None,
                                    },
                                )
                            })?
                        else {
                            // javac attributes the rest of the body after a failed `super(...)`.
                            if self.diagnostics.is_none() || this_call {
                                return Ok(None);
                            }
                            break 'call (String::from("()V"), below.len() as i32 - 1);
                        };
                        if last_arg.is_some() {
                            self.source_call(access_site, &call, &Type::Void);
                        }
                        let method = call.method;
                        call.check_varargs_access(&mut self, access_site, None, &saved.types)?;
                        call.warn_identity(&self, explicit, positions.unwrap_or_default());
                        call.warn_unsafe_varargs(&self, args, positions.unwrap_or_default());
                        if self.pool.emitting
                            && let (Some(at), Some(end), Some(positions)) =
                                (access_site, call_end, positions)
                            && (!call.errors.invalid_value() && !saved.errors.invalid_value()
                                || call.recovered_names())
                        {
                            call.report_warnings(self.classes, at, end, positions);
                        }
                        // javac's Flow reports at the explicit call's parenthesis.
                        let offset = call_paren
                            .or(constructor_site)
                            .or_else(|| self.class.hierarchy_sites.as_ref().map(|s| s.declaration));
                        if self.pool.emitting {
                            crate::lint::api::method(
                                self.classes,
                                self.class,
                                owner,
                                method,
                                if last_arg.is_some() {
                                    constructor_site
                                } else {
                                    access_site
                                },
                                None,
                            );
                        }
                        call.stack_arguments(std::mem::take(&mut saved.code), below);
                        call.emit_arguments(&mut self, offset, last_arg)?;
                        self.constructor_call(owner, method)?
                    }
                };
                self.truncate_locals(scope);
                self.before_super = false;
                if owner_name == self.class.name {
                    delegates.push((
                        self.class.binary_descriptor(method),
                        desc.clone(),
                        constructor_site,
                    ));
                }
                let init = self.pool.method(owner_name, "<init>", &desc);
                self.code.indexed(0xb7, init, -1 - arity);
            }
            self.code.initialized_this_at = self.code.position();
            if delegating {
                for f in &self.class.fields {
                    if self.tracks_final(f) {
                        if self.finals.possible.contains(&f.name) {
                            self.assignment_error(
                                AssignmentError::AlreadyAssigned,
                                &f.name,
                                delegate_site,
                            )?;
                        }
                        self.finals.record(&f.name);
                    }
                }
            } else if self.class.has_instance_initializers() {
                self.code.record_accessors = Some(Vec::new());
                let start = self.code.annotation_counts();
                let names: Vec<_> = self.locals[1..]
                    .iter_mut()
                    .map(|(name, _)| std::mem::replace(name, "<constructor local>".into()))
                    .collect();
                let mut blocks = self.class.initializer_blocks.iter().peekable();
                for index in 0..=self.class.fields.len() {
                    while let Some(block) = blocks.next_if(|b| b.before_field == index) {
                        self.initializer(&block.body, block.offset)?;
                    }
                    let Some(field) = self.class.fields.get(index) else {
                        break;
                    };
                    if let Some(init) = &field.initializer {
                        let before = self.analyzing().then(|| self.snapshot());
                        // javac positions the assignment at the field name.
                        self.source_line(field.offset.or(init.offset));
                        self.attribution_at(field.offset, |ctx| {
                            ctx.initialize_field_value(field, init)
                        })?;
                        if let Some(before) = before {
                            let stmt = Statement {
                                offset: init.offset,
                                kind: Stmt::InitStatic(index, (**init).clone()),
                            };
                            self.analyze(&stmt, &before);
                        }
                        let index =
                            self.pool
                                .field(&self.class.name, &field.name, &field.ty.descriptor());
                        self.code.indexed(0xb5, index, -field.ty.width() - 1);
                    }
                }
                initializer_annotations = Some((start, self.code.annotation_counts()));
                for ((name, _), original) in self.locals[1..].iter_mut().zip(names) {
                    *name = original;
                }
            }
        }
        self.code.record_accessors.get_or_insert_with(Vec::new);
        let falls = self.statements(body)?;
        if let Some(offset) = self.early_return {
            self.constructor_placement(
                offset,
                ConstructorPlacement::Return(
                    method.source_span.as_deref().map_or(offset, |s| s.end),
                ),
            );
        }
        self.finish_record_region(parameter_scope, falls)?;
        if falls {
            if method.ret != Type::Void {
                self.flow_issue(
                    method.source_span.as_deref().map(|s| s.end),
                    BodyError::MissingReturn,
                    || "missing return statement".into(),
                )?;
                self.close_scoped_locals(parameter_scope)?;
                return Ok(None);
            }
            self.check_finals(method.source_span.as_deref().map(|s| s.end))?;
            let end = match method.source_span.as_deref() {
                Some(span) => Some(span.end),
                None => self.initializer_end(method),
            };
            self.source_line(end);
            self.code.op(0xb1, 0);
        }
        for (name, offset) in std::mem::take(&mut self.missing_return_fields) {
            self.assignment_error(AssignmentError::Uninitialized, &name, offset)?;
        }
        self.close_scoped_locals(parameter_scope)?;
        if let Some((start, end)) = initializer_annotations {
            self.code.move_initializer_annotations_last(start, end);
        }
        if let Some(coverage) = self.class.source.as_ref().and_then(|s| s.coverage.as_ref())
            && let Some(span) = method.source_span.as_deref()
        {
            self.code
                .cover(0, coverage.range(span.body, span.end + 1), 2);
        }
        Ok(Some(self.code))
    }
    /// javac's `TreeInfo.endPos` for the final statement in `<clinit>` and constructors without a
    /// source body. Use the end of an initializer block or the field position.
    fn initializer_end(&self, method: &Method) -> Option<usize> {
        if method.name == "<clinit>" {
            let last = method.body.last()?;
            return match &last.kind {
                Stmt::StaticBlock(_, end, _) => Some(*end),
                _ => last.offset,
            };
        }
        if method.name != "<init>" {
            return None;
        }
        if self.classes.compiler_level >= 24 {
            if self.class.anonymous.is_some() {
                return self.class.hierarchy_sites.as_ref().map(|s| s.declaration);
            }
            let fields = &self.class.fields;
            if self.class.initializer_blocks.is_empty()
                && !fields
                    .iter()
                    .any(|f| f.initializer.is_some() && f.flags & STATIC == 0)
            {
                return None;
            }
            return fields
                .iter()
                .rev()
                .find(|f| {
                    f.initializer.is_some() && (f.flags & STATIC == 0 || f.constant.get().is_none())
                })
                .and_then(|f| f.offset);
        }
        let field = self
            .class
            .fields
            .iter()
            .rposition(|f| f.initializer.is_some());
        match (self.class.initializer_blocks.last(), field) {
            (Some(block), Some(index)) if block.before_field > index => Some(block.end),
            (Some(block), None) => Some(block.end),
            (_, Some(index)) => self.class.fields[index].offset,
            (None, None) => None,
        }
    }
    fn flow_issue(
        &mut self,
        offset: Option<usize>,
        kind: BodyError,
        plain: impl FnOnce() -> String,
    ) -> Result<()> {
        if self.probing_types {
            return Ok(());
        }
        if let Some(offset) = offset {
            if let Some(errors) = &mut self.diagnostics {
                errors.push(BodyDiagnostic { offset, kind });
                return Ok(());
            }
            // Raw diagnostics without a collector (as in method reference adapters) still fail
            // directly.
            if !crate::console::raw()
                || self.classes.entered_with_errors
                || !self.erroneous_locals.is_empty()
                || self.classes.stop.defer_flow()
            {
                self.classes.plain_flow.borrow_mut().push((offset, plain()));
                return Ok(());
            }
        }
        Err(plain())
    }
    fn assignment_error(
        &mut self,
        error: AssignmentError,
        name: &str,
        offset: Option<usize>,
    ) -> Result<()> {
        if self.probing_types {
            return Ok(());
        }
        if error.requires_flow() {
            self.flow_errors += 1;
        }
        if error.requires_flow() && self.diagnostics.is_none() {
            return self.flow_issue(offset, BodyError::Assignment(error, name.into()), || {
                error.message(name, false)
            });
        }
        if let (Some(errors), Some(offset)) = (&mut self.diagnostics, offset) {
            errors.push(BodyDiagnostic {
                offset,
                kind: BodyError::Assignment(error, name.into()),
            });
            return Ok(());
        }
        Err(error.message(name, false))
    }

    fn check_finals(&mut self, offset: Option<usize>) -> Result<()> {
        for field in &self.class.fields {
            if self.tracks_final(field) && !self.finals.definite.contains(&field.name) {
                let error = if self.method.name == "<init>"
                    && self.method.source_span.as_deref().is_none()
                {
                    AssignmentError::DefaultConstructor
                } else {
                    AssignmentError::Uninitialized
                };
                self.assignment_error(error, &field.name, offset.or(field.offset))?;
            }
        }
        Ok(())
    }
    fn tracks_final(&self, f: &Field) -> bool {
        f.flags & FINAL != 0
            && f.constant.get().is_none()
            && f.initializer.is_none()
            && self.initializer_static == Some(f.flags & STATIC != 0)
    }
    fn blank_final_target(
        &self,
        field: &Field,
        receiver: Option<&Expr>,
        offset: Option<usize>,
    ) -> bool {
        self.tracks_final(field)
            && matches!(receiver, None | Some(Expr::This(_)))
            && self.class.fields.iter().any(|f| std::ptr::eq(f, field))
            && self.class.field_initializer(field).is_none()
            && !(offset.is_some()
                && self
                    .lexical_method
                    .source_span
                    .as_deref()
                    .is_some_and(|s| s.compact_constructor))
            && !(field.flags & STATIC != 0
                && self.initializing_field.is_some()
                && self.lambda_site.is_some())
    }
    fn slot(&self, name: &str) -> Option<(usize, Type)> {
        let index = self.locals.iter().rposition(|(n, _)| n == name)?;
        Some((self.slot_at(index), self.locals[index].1.clone()))
    }
    fn local_width(&self, index: usize) -> usize {
        let (name, ty) = &self.locals[index];
        if self.virtual_locals.get(name) == Some(&index) {
            0
        } else {
            ty.width() as usize
        }
    }
    /// javac's `Gen.visitVarDef` emits nothing for a constant variable without `-g:vars`.
    /// `LambdaToMethod` copies a lambda body's locals without their constant values.
    fn slotless_constant(
        &mut self,
        local: &LocalDecl,
        ty: &Type,
        init: &LocatedExpr,
    ) -> Result<bool> {
        if self.classes.debug.vars
            || self.lambda_site.is_some()
            || !local.readonly
            || !local.annotations.is_empty()
            || !(ty.numeric()
                || *ty == Type::Boolean
                || *ty == Type::Object("java/lang/String".into()))
        {
            return Ok(false);
        }
        Ok(self
            .constant(&init.expr)?
            .and_then(|v| v.into_field(ty))
            .is_some())
    }
    /// Declares a constant local without a slot.
    fn push_virtual_local(&mut self, local: &LocalDecl, ty: &Type) {
        let max_locals = self.code.max_locals;
        self.push_declared_local(local, ty, true);
        self.code.max_locals = max_locals;
        self.virtual_locals
            .insert(local.name.clone(), self.locals.len() - 1);
    }
    fn truncate_locals(&mut self, scope: usize) {
        self.code.close_locals(scope);
        self.locals.truncate(scope);
        self.forget_aliases_from(scope);
    }
    fn local_slots(&self) -> usize {
        self.positional_slots()
    }
    fn scratch_slot(&self) -> usize {
        self.local_slots().max(
            self.method.parameter_slots() as usize + usize::from(self.method.flags & STATIC == 0),
        )
    }
    fn declare(&mut self, name: &str, ty: &Type) -> Result<usize> {
        check_type(ty, self.classes)?;
        self.declare_validated(name, ty)
    }
    fn declare_validated(&mut self, name: &str, ty: &Type) -> Result<usize> {
        self.declare_validated_at(name, ty, None)
    }
    fn duplicate_local(&mut self, name: &str, offset: usize) -> Result<()> {
        let method = self.lexical_method;
        let init = self.in_initializer_block || method.name == "<clinit>";
        let raw = self.diagnostics.is_some();
        let (kind, symbol, initializer) = if init {
            let (kind, owner) = crate::diagnostics::variable_owner(self.classes, self.class, raw);
            (kind, owner, Some(self.initializer_static == Some(true)))
        } else {
            let constructor;
            let (kind, method_name) = if method.name == "<init>" {
                constructor = self.classes.display_name(&self.class.name, raw);
                ("constructor", constructor.as_str())
            } else {
                ("method", method.name.as_str())
            };
            (
                kind,
                crate::diagnostics::display_method_symbol(self.classes, method, method_name, raw),
                None,
            )
        };
        let message = crate::diagnostics::duplicate_variable(name, kind, &symbol, initializer, raw);
        if let Some(errors) = &mut self.diagnostics {
            errors.push(BodyDiagnostic {
                offset,
                kind: BodyError::MethodDeclaration(message),
            });
        } else if self.pool.emitting && !self.probing_types {
            self.classes.plain_attr_error(offset, message, || {
                crate::diagnostics::duplicate_variable(name, kind, &symbol, initializer, true)
            });
        }
        Ok(())
    }
    fn declare_validated_at(
        &mut self,
        name: &str,
        ty: &Type,
        offset: Option<usize>,
    ) -> Result<usize> {
        self.check_unique_local(name, offset, false)?;
        Ok(self.push_local(name, ty))
    }
    /// Like javac's `Check.checkUnique`, a pattern variable shadowing another produces
    /// `match.binding.exists`. Other duplicates produce `already.defined`.
    fn check_unique_local(
        &mut self,
        name: &str,
        offset: Option<usize>,
        binding: bool,
    ) -> Result<()> {
        let existing = self.locals.iter().rposition(|(n, _)| n == name);
        // Like javac's `duplicateError`, an existing variable with an error type suppresses the
        // duplicate error.
        let erroneous = match existing {
            Some(index) => {
                self.erroneous_locals.contains(&index)
                    || !self.classes.resolved_type(&self.locals[index].1)?
            }
            None => false,
        };
        if existing.is_none() && !self.forbidden_locals.contains(name) || erroneous {
            return Ok(());
        }
        let Some(offset) = offset else {
            return Err(format!("duplicate local '{name}'"));
        };
        if self.probing_types {
            return Ok(());
        }
        if binding
            && existing.is_some_and(|index| {
                index >= self.binding_scope && self.match_bindings.contains(&index)
            })
        {
            self.clashed_bindings.insert(offset);
            return self.match_binding_exists(offset);
        }
        self.duplicate_local(name, offset)
    }
    fn push_local(&mut self, name: &str, ty: &Type) -> usize {
        let mut element = ty;
        while let Type::Array(component) = element {
            element = component;
        }
        if *element == Type::Void {
            self.pool.invalid_parameters = true;
        }
        self.match_bindings.remove(&self.locals.len());
        self.erroneous_locals.remove(&self.locals.len());
        self.none_locals.remove(&self.locals.len());
        self.forget_aliases_from(self.locals.len());
        self.reassigned.remove(name);
        self.capture_uses.remove(name);
        self.final_locals.remove(name);
        self.local_constants.remove(name);
        self.virtual_locals.remove(name);
        self.finals.local_writes.remove(name);
        self.finals.unassigned.remove(name);
        let slot = self.local_slots();
        let slot = match self.pending_alias.take() {
            Some(alias) => {
                self.slot_aliases.insert(self.locals.len(), alias);
                alias
            }
            None => slot,
        };
        self.locals.push((name.into(), ty.clone()));
        self.code.max_locals = self.code.max_locals.max(slot + ty.width() as usize);
        slot
    }
    fn store_enclosing_instance(&mut self) {
        if self.class.outer_instance().is_some() {
            let start = self.code.position();
            let max_stack = self.code.max_stack;
            self.code.op(0x2a, 1);
            self.code.op(0x2b, 1);
            self.null_check_outer_instance();
            self.code.store_outer_this(self.pool, start, max_stack);
        }
    }

    /// javac null-checks the enclosing instance passed to an inner class
    /// constructor (JDK-8164714) before storing it.
    fn null_check_outer_instance(&mut self) {
        if self.classes.null_check_outer_this {
            self.code.op(0x59, 1);
            let check = self.pool.method(
                "java/util/Objects",
                "requireNonNull",
                "(Ljava/lang/Object;)Ljava/lang/Object;",
            );
            self.code.indexed(0xb8, check, 0);
            self.code.op(0x57, -1);
        }
    }

    pub(super) fn non_static_variable(&mut self, name: &str, offset: Option<usize>) -> Result<()> {
        if self.probing_types {
            return Ok(());
        }
        let kind = BodyError::NonStaticVariable(name.into());
        let Some(offset) = offset else {
            return Err(kind.plain_message(self.classes));
        };
        self.attribution_error(offset, kind);
        Ok(())
    }

    fn attribution_error(&mut self, offset: usize, kind: BodyError) {
        let order = match kind {
            BodyError::IncompatibleLambdaParameters(after_body) => after_body,
            _ => offset,
        };
        self.ordered_attribution_error(order, offset, kind);
    }

    fn ordered_attribution_error(&mut self, order: usize, offset: usize, kind: BodyError) {
        if let Some(errors) = &mut self.diagnostics {
            errors.push(BodyDiagnostic { offset, kind });
        } else if self.pool.emitting {
            let mut message =
                crate::diagnostics::keys::Message::from(kind.plain_message(self.classes));
            message.source_feature = kind.source_feature();
            if self.classes.track_keys {
                message = message.with_raw(&kind.raw_message(self.classes));
            }
            self.classes
                .plain_attr
                .borrow_mut()
                .push((order, kind.position(offset), message));
        }
    }

    fn lexical_instance_type(&self, class: &Class) -> Result<Type> {
        let scope =
            crate::diagnostics::where_clauses::Declaration(self.class, Some(self.lexical_method));
        generics::instance_type_in(self.classes, class, Some(scope))
    }

    fn constructor_placement(&mut self, offset: usize, error: ConstructorPlacement) {
        // From JDK 22, javac checks placement after attributing the whole class.
        let end = if matches!(error, ConstructorPlacement::First(_)) {
            offset
        } else {
            self.class
                .hierarchy_sites
                .as_ref()
                .map_or(offset, |s| s.end)
        };
        self.ordered_attribution_error(end, offset, BodyError::ConstructorPlacement(error, end));
    }

    fn misplaced_constructor(
        &mut self,
        args: &InvocationArgs,
        own: bool,
        qualifier: Option<&Expr>,
    ) -> Result<()> {
        let offset = args.offset;
        let selector = args.explicit_selector.unwrap_or(offset);
        let error = if self.classes.compiler_level < 22 {
            ConstructorPlacement::First(own)
        } else if self.method.name != "<init>"
            || self.lambda_site.is_some()
            || self.in_initializer_block
        {
            ConstructorPlacement::Outside
        } else if self.method.body.iter().any(|s| {
            matches!(&s.kind,
            Stmt::Super(_, a) | Stmt::This(a) if a.offset == offset)
        }) {
            ConstructorPlacement::Redundant
        } else {
            ConstructorPlacement::Nested
        };
        self.constructor_placement(offset, error);
        if let Some(base) = qualifier {
            self.diagnose_argument_expressions(std::slice::from_ref(base), false);
        }
        let owner = if own {
            self.class
        } else if let Some(parent) = self.class.parent.as_ref() {
            self.classes.get(parent)?
        } else {
            return Ok(());
        };
        let receiver = self.lexical_instance_type(self.class)?;
        if let Some(mut candidates) = self.constructor_candidates(
            owner,
            Some(&receiver),
            &args.values,
            args.constructor_types.as_deref(),
            Some(selector),
            calls::ConstructorUse::Super,
        )? {
            self.with_argument_positions((Some(&args.positions), None), |ctx| {
                ctx.select(
                    owner,
                    calls::ReceiverType::Lexical(Some(&receiver)),
                    &mut candidates,
                    &args.values,
                    CallContext::Infer,
                    Some(selector),
                    calls::ArgumentCheck::Invocation {
                        originals: None,
                        unchecked: false,
                        explicit: None,
                    },
                )
                .map(|_| ())
            })?;
        }
        Ok(())
    }

    fn load_this(&mut self) -> Result<Type> {
        if self.before_super {
            return Err("cannot use this before calling the superclass constructor".into());
        }
        if self.method.flags & STATIC != 0 {
            return Err("this requires an instance".into());
        }
        self.code.op(0x2a, 1);
        self.lexical_instance_type(self.class)
    }
    fn checked_expr(&mut self, expr: &Expr, ty: &Type) -> Result<()> {
        let actual = self.deferring_read(expr, |s| s.target_expr(expr, ty))?;
        self.coerce_erased_read(expr, ty)?;
        self.convert(&actual, ty)
    }
    fn checked_assignment(&mut self, expr: &Expr, ty: &Type) -> Result<()> {
        self.checked_assignment_at(expr, ty, None)
    }
    fn checked_assignment_at(&mut self, expr: &Expr, ty: &Type, at: Option<usize>) -> Result<()> {
        let actual = self.deferring_read(expr, |s| s.target_expr(expr, ty))?;
        self.coerce_erased_read(expr, ty)?;
        self.convert_assignment_at(&actual, ty, expr, at)
    }
    fn return_value(&mut self, value: &LocatedExpr, ty: &Type) -> Result<()> {
        if !self.lambda_argument {
            return self.located_assignment(value, ty);
        }
        let actual = self.deferring_read(&value.expr, |s| {
            s.conditional_arm(&value.expr, ConditionalContext::Argument(ty))
        })?;
        self.coerce_erased_read(&value.expr, ty)?;
        let actual = generics::capture_value(self.classes, actual, &value.expr);
        self.record_unchecked(&actual, ty, value.offset, None, true)?;
        self.convert_assignment(&actual, ty, &value.expr)
    }
    fn check_local_annotations(
        &mut self,
        local: &LocalDecl,
        init: Option<&LocatedExpr>,
    ) -> Result<()> {
        if local.annotations.is_empty() || self.probing_types {
            return Ok(());
        }
        let Some(source) = self.class.source.as_deref() else {
            return Ok(());
        };
        // Skip borrowing an empty table. Its borrow counter is on a page inherited by forked
        // children. SAFETY: nothing mutates the table while reading its length.
        if unsafe { (*source.local_annotation_values.as_ptr()).is_empty() } {
            return Ok(());
        }
        let deferred = source.local_annotation_values.borrow();
        let Some(values) = deferred.get(&local.name_offset) else {
            return Ok(());
        };
        let mut pool = Pool::default();
        let mut probe = self.type_probe(&mut pool);
        // The variable is in scope in its annotation before an inferred type is available.
        let mut ty = local.ty.clone().unwrap_or(Type::Null);
        probe.push_local(&local.name, &ty);
        if local.readonly
            && let Some(init) = init
            && let Ok(Some(value)) = probe.constant(&init.expr)
        {
            if local.ty.is_none() {
                ty = value.ty();
                probe.locals.last_mut().unwrap().1 = ty.clone();
            }
            if let Some(literal) = value.into_field(&ty) {
                probe.local_constants.insert(local.name.clone(), literal);
            }
        }
        let mut errors = vec![];
        for value in values {
            if !value.references_local(|name| probe.locals.iter().rev().any(|(n, _)| n == name)) {
                continue;
            }
            let constant = probe.constant(&value.expr).unwrap_or(None);
            let found = if let Some(c) = &constant {
                Some(c.ty())
            } else if ty == Type::Null
                && matches!(value.expr.as_ref(), Expr::Name(name, _) if name == &local.name)
            {
                None
            } else if let Ok(ty) = probe.expr(&value.expr) {
                Some(ty)
            } else {
                continue;
            };
            if let Some(error) = value.check(self.classes, found, constant)? {
                errors.push(BodyDiagnostic {
                    offset: value.offset,
                    kind: BodyError::AnnotationValue(error),
                });
            }
        }
        for error in errors {
            self.attribution_error(error.offset, error.kind);
        }
        Ok(())
    }

    fn check_erroneous_initializer(&mut self, expr: &Expr) -> Result<()> {
        match expr {
            Expr::Lambda(lambda) => self.recover_lambda_body(lambda, &[]),
            Expr::MethodReference(..) | Expr::ArrayConstructor(..) => (),
            Expr::Conditional(test, yes, no, _) => {
                self.checked_expr(test, &Type::Boolean)?;
                self.discard(&Type::Boolean);
                self.check_erroneous_initializer(yes)?;
                self.check_erroneous_initializer(no)?;
            }
            Expr::ArrayInit(_, items, _, _, false, _) => {
                for item in items {
                    self.check_erroneous_initializer(item)?;
                }
            }
            _ => {
                let ty = self.expr(expr)?;
                self.discard(&ty);
            }
        }
        Ok(())
    }

    /// javac's `visitNewArray` without an array target: nested initializers have no type.
    fn illegal_initializer(&mut self, ty: Option<&Type>, values: &[Expr], offset: usize) {
        self.attribution_error(offset, BodyError::IllegalInitializer(ty.cloned()));
        let mut elements = vec![];
        for value in values {
            if let Expr::ArrayInit(_, nested, _, offset, ..) = value {
                self.illegal_initializer(None, nested, *offset);
            } else {
                elements.push(value.clone());
            }
        }
        self.diagnose_argument_expressions(&elements, false);
    }

    fn located_assignment(&mut self, value: &LocatedExpr, ty: &Type) -> Result<()> {
        self.field_assignment_value(value, ty, ty)
    }
    fn initialize_field_value(&mut self, field: &'a Field, value: &LocatedExpr) -> Result<()> {
        let instance = field.flags & STATIC == 0;
        let branching = instance && value.expr.branches();
        if instance {
            self.load_this()?;
            if branching {
                self.code
                    .hold_field_receiver(self.pool.class(&self.class.name));
            }
        }
        self.initializing_field = Some(field);
        // javac's TransPatterns wraps no record accessors of field initializers in MatchException.
        let accessors = self.code.record_accessors.replace(Vec::new());
        let lower = field
            .offset
            .map(|offset| protected::enter_lower_member(self.classes, self.class, offset));
        let result = self.located_assignment(value, &field.ty);
        drop(lower);
        self.code.record_accessors = accessors;
        result?;
        self.initializing_field = None;
        if branching {
            self.code.release_field_receiver();
        }
        Ok(())
    }
    fn field_assignment_value(
        &mut self,
        value: &LocatedExpr,
        ty: &Type,
        erased_target: &Type,
    ) -> Result<()> {
        let saved = std::mem::replace(&mut self.assignment_value_site, value.expr.member_offset());
        let actual = self.deferring_read(&value.expr, |s| s.target_expr(&value.expr, ty));
        self.assignment_value_site = saved;
        let actual = actual?;
        self.coerce_erased_read(&value.expr, erased_target)?;
        let actual = generics::capture_value(self.classes, actual, &value.expr);
        self.convert_assignment_at(&actual, ty, &value.expr, value.offset)
    }

    fn target_expr(&mut self, expr: &Expr, ty: &Type) -> Result<Type> {
        self.warn_unsafe_varargs_use(expr, ty, false, None);
        // Speculative typing has no observable effect besides its result and the value
        // it leaves on the stack, so a nested generic call is typed once per target
        // instead of once per probe.
        if self.probing_types
            && self.thrown.is_none()
            && self.observe.is_none()
            && !matches!(self.lambda_receivers, references::ReceiverUses::Observe(_))
            && matches!(expr, Expr::Call(..) | Expr::New(_, _, true, _))
        {
            let key = self.probe_key(std::ptr::from_ref(expr) as usize, ty);
            let probes = self.probes.get_or_init(Default::default).clone();
            let cached = probes.borrow().typed.get(&key).cloned();
            if let Some(cached) = cached {
                self.own_result = false;
                if let Ok(ty) = &cached
                    && *ty != Type::Void
                {
                    self.code.default_value(ty);
                }
                return cached;
            }
            let result = self.target_expr_uncached(expr, ty, FunctionalUse::Assignment);
            probes.borrow_mut().typed.insert(key, result.clone());
            return result;
        }
        self.target_expr_uncached(expr, ty, FunctionalUse::Assignment)
    }

    fn probe_key(&self, site: usize, ty: &Type) -> (usize, u64) {
        use std::hash::{Hash, Hasher};
        let mut hasher = crate::hash::FxHasher::default();
        self.method.name.hash(&mut hasher);
        ty.hash(&mut hasher);
        // A call typed for its own result keeps its inferred type and cast.
        self.own_result.hash(&mut hasher);
        for (name, local) in self.locals.iter() {
            name.hash(&mut hasher);
            local.hash(&mut hasher);
        }
        (site, hasher.finish())
    }

    fn target_expr_uncached(
        &mut self,
        expr: &Expr,
        ty: &Type,
        usage: FunctionalUse,
    ) -> Result<Type> {
        match expr {
            Expr::Switch(s) => self.switch_value(s, YieldContext::Assignment(ty.clone())),
            Expr::Conditional(condition, yes, no, offsets) => self.conditional_value(
                condition,
                yes,
                no,
                Some(offsets),
                ConditionalContext::Assignment(ty),
            ),
            Expr::Lambda(lambda) => self
                .lambda(lambda, ty, usage != FunctionalUse::Assignment)
                .map(|_| ty.clone()),
            Expr::ArrayConstructor(array, offset, annotations) => {
                if !array.reifiable() {
                    self.case_error(*offset, BodyError::GenericArray)?;
                    self.code.default_value(ty);
                    return Ok(ty.clone());
                }
                if usage != FunctionalUse::DirectArgument
                    && self.diagnostics.is_some()
                    && !self.probing_types
                    && let Ok((_, params, result)) = self.functional_signature(ty)
                {
                    let reason = match self.array_constructor_mismatch(&params)? {
                        Some(reason) => Some(reason),
                        None if result != Type::Void
                            && !self.convertible(array, &result, true)? =>
                        {
                            self.conversion_reason(array, &result)?.map(|why| {
                                format!("(compiler.misc.incompatible.ret.type.in.mref: {why})")
                            })
                        }
                        None => None,
                    };
                    if let Some(reason) = reason {
                        self.case_error(*offset, BodyError::FunctionalTarget(reason))?;
                        self.code.op(0x01, 1);
                        return Ok(ty.clone());
                    }
                }
                self.array_constructor(
                    array,
                    ty,
                    *offset,
                    usage != FunctionalUse::Assignment,
                    annotations,
                )
                .map(|_| ty.clone())
            }
            Expr::MethodReference(base, name, offset, types) => self
                .method_reference(base, name, types.as_deref(), ty, *offset, usage)
                .map(|_| ty.clone()),
            Expr::Anonymous(name, args) => self.new_anonymous(name, args, Some(ty), None),
            Expr::Call(receiver, name, args, types, offset) => self.target_call(
                receiver.as_deref(),
                name,
                args,
                types.as_deref(),
                *offset,
                CallContext::Target(ty),
            ),
            Expr::MemberNew(base, new) => self.member_new(base, new, Some(ty)),
            Expr::New(owner, args, true, annotations) => {
                let actual = self.new_object(owner, args, Some(ty), annotations)?;
                // javac gives a failed diamond an erroneous type.
                if self.failed_value_site.is_some() && self.discard_failed_value(expr, &actual) {
                    self.code.default_value(ty);
                    Ok(ty.clone())
                } else {
                    Ok(actual)
                }
            }
            _ => {
                if let Expr::ReferenceCast(Type::Intersection(_), ..) = expr {
                    self.cast_target = Some(ty.erased());
                }
                let actual = self.expr(expr)?;
                if self.failed_value_site.is_some() && self.discard_failed_value(expr, &actual) {
                    self.code.default_value(ty);
                    Ok(ty.clone())
                } else {
                    Ok(actual)
                }
            }
        }
    }
    fn conditional_arm(&mut self, expr: &Expr, context: ConditionalContext<'_>) -> Result<Type> {
        if matches!(context, ConditionalContext::Argument(_))
            && matches!(expr, Expr::Call(..))
            && let Some(call) = self
                .captured_calls
                .iter()
                .rev()
                .find(|c| c.site == std::ptr::from_ref(expr) as usize)
        {
            let (target, actual) = (call.target.clone(), call.actual.clone());
            self.checked_expr(expr, &target)?;
            return Ok(actual);
        }
        match (context, expr) {
            (ConditionalContext::BranchScopes(scopes), Expr::Switch(switch)) => {
                self.switch_value(switch, YieldContext::BranchScopes(scopes.clone()))
            }
            (ConditionalContext::BranchScopes(_), Expr::Conditional(c, a, b, site)) => {
                self.conditional_value(c, a, b, Some(site), context)
            }
            (ConditionalContext::BranchScopes(scopes), _) => {
                scopes.record(self, expr);
                self.code.default_value(&Type::Null);
                Ok(Type::Null)
            }
            (ConditionalContext::Applicability(target), _) => {
                self.applicability_argument(expr, target)
            }
            (ConditionalContext::Argument(ty), Expr::Switch(switch)) => {
                self.switch_value(switch, YieldContext::Argument(ty.clone()))
            }
            (ConditionalContext::Argument(_), Expr::Conditional(condition, yes, no, offsets)) => {
                self.conditional_value(condition, yes, no, Some(offsets), context)
            }
            (
                ConditionalContext::Argument(target),
                Expr::Lambda(_) | Expr::MethodReference(..) | Expr::ArrayConstructor(..),
            ) => self.target_expr_uncached(expr, target, FunctionalUse::NestedArgument),
            (ConditionalContext::Argument(target), Expr::Call(.., Some(site))) => {
                let outer = self.argument_call.replace(site.selector);
                let actual = self.target_expr(expr, target);
                self.argument_call = outer;
                actual
            }
            (ConditionalContext::Argument(target) | ConditionalContext::Assignment(target), _) => {
                self.target_expr(expr, target)
            }
            (ConditionalContext::AnonymousQualifier, _) => self.anonymous_qualifier(expr),
            (ConditionalContext::ReturnEvidence, _) => self.probe_return(expr),
            _ => self.expr(expr),
        }
    }
    fn enter_condition_arm(&mut self, value: Option<bool>, reverse: bool) -> FinalAssignments {
        let mut other = self.finals.clone();
        if let Some(value) = value {
            let blank_fields = self
                .class
                .fields
                .iter()
                .filter(|f| self.tracks_final(f))
                .map(|f| f.name.clone())
                .collect::<Vec<_>>();
            let unreachable = if value == reverse {
                &mut self.finals
            } else {
                &mut other
            };
            // Only loops entered after this impossible edge can repeat a subsequent assignment.
            unreachable.first_repeating_loop = self.next_loop;
            unreachable.unassigned.clear();
            unreachable.possible.clear();
            unreachable.local_writes.clear();
            unreachable.definite.extend(blank_fields);
        }
        other
    }

    fn conditional_value(
        &mut self,
        condition: &Expr,
        yes: &Expr,
        no: &Expr,
        offsets: Option<&ConditionalSite>,
        context: ConditionalContext<'_>,
    ) -> Result<Type> {
        if !self.code.empty_stack() {
            return Err("conditional expression requires an empty operand stack".into());
        }
        // JLS 15.25: a numeric or boolean conditional is standalone; its arms ignore the target.
        let argument = matches!(context, ConditionalContext::Argument(_));
        // A reference conditional with a reference target is a poly expression.
        let targeted = match context {
            ConditionalContext::Assignment(target)
            | ConditionalContext::Argument(target)
            | ConditionalContext::Applicability(target) => target.reference(),
            ConditionalContext::PendingArgument => true,
            _ => false,
        };
        let mut pt = None;
        let context = match context {
            ConditionalContext::Assignment(target) | ConditionalContext::Argument(target)
                if infer::standalone_conditional(self, yes, no) =>
            {
                pt = Some(target);
                ConditionalContext::Standalone
            }
            ConditionalContext::Coerce(target) => {
                pt = Some(target);
                ConditionalContext::Standalone
            }
            _ => context,
        };
        let first_error = self.diagnostic_count();
        let scope = self.locals.len();
        let reverse = false;
        let false_bindings = condition.recovered_bindings(false);
        self.source_line(offsets.map(|o| o.start));
        self.lower_conditional = true;
        let otherwise = self.condition_jumps(condition, reverse)?;
        let before = otherwise.taken;
        // `Lower` keeps only the arm a constant condition takes, unless the other declares a class.
        let pruned = if self.classes.compiler_level >= 24 {
            self.lowered_condition(condition)?
                .filter(|&value| {
                    let arm = if value { no } else { yes };
                    analyzers::declares_no_class_with_lambdas(&[Statement {
                        offset: None,
                        kind: Stmt::Eval(arm.clone()),
                    }])
                })
                .map(|value| !value)
        } else {
            None
        };
        // The arms go to buffers until the conditional's type places the conversion of each.
        let lambdas = self.pool.lambda_mark();
        let (left, mut left_code) = self.nested_code(|s| {
            s.source_line(offsets.map(|o| o.arms[usize::from(reverse)].start));
            // TransTypes casts an erased arm to the conditional's erasure.
            let left = s.scoped(scope, |s| {
                s.deferring_read(yes, |s| s.conditional_arm(yes, context))
            });
            s.truncate_locals(scope);
            left
        });
        if pruned == Some(true) {
            self.drop_pruned_lambdas(lambdas);
        }
        let lambdas = self.pool.lambda_mark();
        let left = left?;
        let left_erased = self.take_erased_read(yes);
        let yes_state = std::mem::replace(&mut self.finals, before);
        // The right arm follows the left one and its `goto`.
        let ahead = left_code.position() + 3;
        let (right, mut right_code) = self.nested_code_ahead(ahead, |s| {
            s.source_line(offsets.map(|o| o.arms[usize::from(!reverse)].start));
            s.push_outcome_bindings(&false_bindings, true);
            let right = s.scoped(scope, |s| {
                s.deferring_read(no, |s| s.conditional_arm(no, context))
            });
            s.truncate_locals(scope);
            right
        });
        if pruned == Some(false) {
            self.drop_pruned_lambdas(lambdas);
        }
        let right = right?;
        let context = match context {
            ConditionalContext::Applicability(target) => ConditionalContext::Argument(target),
            _ => context,
        };
        let (first_arm, last_arm) = if reverse { (no, yes) } else { (yes, no) };
        if let Some(offsets) = offsets {
            self.conditional_binding_clashes(condition, first_arm, last_arm, offsets.question)?;
        }
        let wrap_errors = |s: &mut Self| {
            if let Some(site) = offsets
                && matches!(
                    context,
                    ConditionalContext::Argument(_) | ConditionalContext::Assignment(_)
                )
                && s.diagnostic_count() > first_error
                && !infer::standalone_conditional(s, yes, no)
            {
                for (expr, arm) in [first_arm, last_arm].into_iter().zip(site.arms) {
                    s.wrap_arm_mismatches(
                        first_error,
                        expr,
                        Some(arm.value),
                        site.question,
                        "conditional",
                    );
                }
                if let Some(errors) = s.diagnostics.as_deref_mut() {
                    errors[first_error..].sort_by_key(|e| e.offset >= site.arms[1].start);
                }
            }
        };
        if left == Type::Void || right == Type::Void {
            self.code.append_expression(left_code)?;
            self.discard(&left);
            let end = self.code.jump(0xa7, 0);
            self.land_with_bindings(otherwise.jumps, &false_bindings)?;
            self.code.append_expression(right_code)?;
            self.discard(&right);
            self.land(end)?;
            self.finals.merge(yes_state);
            let argument = matches!(
                context,
                ConditionalContext::Argument(_) | ConditionalContext::PendingArgument
            );
            let assignment = match context {
                ConditionalContext::Assignment(target) => Some(target),
                _ => None,
            };
            if left == right && !argument && assignment.is_none() {
                return Ok(Type::Void);
            }
            let offsets = offsets.ok_or("conditional arm has no value")?;
            let types = if reverse {
                [&right, &left]
            } else {
                [&left, &right]
            };
            for ((ty, expr), arm) in types
                .into_iter()
                .zip([first_arm, last_arm])
                .zip(offsets.arms)
            {
                let pos = if arm.grouped && !argument && assignment.is_none() {
                    arm.start
                } else {
                    arm.value
                };
                if let Some(target) = assignment {
                    if !self.convertible(ty, target, true)?
                        && !(ty == &Type::Int && self.int_constant_fits(expr, target)?)
                    {
                        let found = generics::capture_conversion(self.classes, ty.clone(), expr);
                        self.report_body_error(
                            pos,
                            BodyError::TypeMismatch(found, target.clone()),
                        )?;
                    }
                } else if *ty == Type::Void {
                    self.report_body_error(pos, BodyError::VoidNotAllowed)?;
                }
            }
            let result = match context {
                ConditionalContext::Assignment(t) | ConditionalContext::Argument(t) => t.clone(),
                ConditionalContext::PendingArgument if left != Type::Void => left,
                ConditionalContext::PendingArgument if right != Type::Void => right,
                _ => Type::Null,
            };
            self.failed_value_site = Some(offsets.question);
            self.code.default_value(&result);
            wrap_errors(self);
            return Ok(result);
        }
        let ty = self.conditional_type(&left, yes, &right, no, context)?;
        // Lower replaces a conditional on a constant by the arm it takes, cast to the type of a
        // standalone conditional.
        if ty.reference()
            && !targeted
            && let Some(crate::constant::Constant::Bool(value)) = self.constant(condition)?
        {
            let (code, arm) = if value {
                (&mut left_code, &left)
            } else {
                (&mut right_code, &right)
            };
            if *arm == Type::Null && ty.erased().class_name().is_some() {
                let erased = ty.erased();
                self.within_code(code, |s| s.checkcast(&erased))?;
            }
        }
        // javac's Gen generates each arm for the consumer's type, which may widen the conditional's.
        if let Some(pt) = pt.filter(|pt| !self.probing_types && *pt != &ty && widens(&ty, pt)) {
            self.within_code(&mut right_code, |s| {
                s.coerce_erased_read(no, &ty)?;
                s.coerce_arm(no, &right, pt)
            })?;
            self.finals.merge(yes_state);
            self.within_code(&mut left_code, |s| {
                if let Some(read) = left_erased {
                    s.coerce_read(&read, &ty)?;
                }
                s.coerce_arm(yes, &left, pt)
            })?;
            self.code.append_expression(left_code)?;
            let end = self.code.jump(0xa7, -pt.width());
            self.land_all(otherwise.jumps)?;
            self.code.append_expression(right_code)?;
            self.code.land_value(end, pt, self.frame_locals())?;
            wrap_errors(self);
            if argument {
                self.coerced_argument = Some(ty);
            }
            return Ok(pt.clone());
        }
        if matches!(context, ConditionalContext::Argument(_)) {
            self.record_unchecked(
                &left,
                &ty,
                offsets.map(|o| o.arms[usize::from(reverse)].value),
                Some(yes),
                true,
            )?;
            self.record_unchecked(
                &right,
                &ty,
                offsets.map(|o| o.arms[usize::from(!reverse)].value),
                Some(no),
                true,
            )?;
        }
        let arm_site = |index| {
            offsets
                .filter(|_| matches!(context, ConditionalContext::Assignment(_)))
                .map(|s| s.arms[usize::from(index)].value)
        };
        self.within_code(&mut right_code, |s| {
            s.coerce_erased_read(no, &ty)?;
            let right = generics::capture_conversion(s.classes, right.clone(), no);
            s.convert_assignment_at(&right, &ty, no, arm_site(!reverse))
        })?;
        self.finals.merge(yes_state);
        if left_erased.is_some()
            || left != ty
                && (left.reference() != ty.reference()
                    || left.numeric_kind() != ty.numeric_kind()
                    || !assignable(self.classes, &left, &ty)?)
        {
            self.within_code(&mut left_code, |s| {
                if let Some(read) = left_erased {
                    s.coerce_read(&read, &ty)?;
                }
                let left = generics::capture_conversion(s.classes, left.clone(), yes);
                s.convert_assignment_at(&left, &ty, yes, arm_site(reverse))
            })?;
        }
        self.code.append_expression(left_code)?;
        let end = self.code.jump(0xa7, -ty.width());
        self.land_with_bindings(otherwise.jumps, &false_bindings)?;
        self.code.append_expression(right_code)?;
        self.code.land_value(end, &ty, self.frame_locals())?;
        wrap_errors(self);
        Ok(ty)
    }
    /// javac's `genExpr(arm, pt)` for a conditional arm already on the stack.
    fn coerce_arm(&mut self, expr: &Expr, ty: &Type, pt: &Type) -> Result<()> {
        if self.constant(expr)?.is_some()
            && let Some(value) = self.code.take_constant_push()
        {
            self.code.numeric_constant(value, pt, self.pool);
            return Ok(());
        }
        let primitive = conversions::unboxed(ty).unwrap_or_else(|| ty.clone());
        if primitive != *ty {
            self.convert(ty, &primitive)?;
        }
        if primitive != *pt {
            self.convert_numeric(&primitive, pt);
            self.narrow_integer(pt);
        }
        Ok(())
    }
    fn object(&self, ty: Type) -> Result<&'a Class> {
        if !matches!(ty, Type::Array(_))
            && let Some(name) = ty.class_name()
        {
            return self.classes.get(&name);
        }
        Err(format!("expected object, found {}", ty.descriptor()))
    }
    fn type_name(&self, name: &str) -> Result<String> {
        let package = self.class.name.rsplit_once('/').map_or("", |p| p.0);
        self.classes
            .resolve_type(&self.class.imports, package, name)
    }
    fn named_class(&self, name: &str) -> Result<&'a Class> {
        let key = std::ptr::from_ref(self.class) as usize;
        if let Some(known) = self
            .method_owners
            .borrow_mut()
            .enter(key)
            .constructed
            .get(name)
        {
            return Ok(known);
        }
        let class = self.classes.get(&self.type_name(name)?)?;
        self.method_owners
            .borrow_mut()
            .enter(key)
            .constructed
            .insert(name.to_owned(), class);
        Ok(class)
    }
    fn class_qualifier(&self, base: &Expr) -> Result<Option<&'a Class>> {
        Ok(match self.qualifier(base, QualifierMode::Probe)? {
            Qualifier::Class(class) => Some(class),
            _ => None,
        })
    }

    fn declared_variable_type(&self, expr: &Expr) -> Option<&'a Type> {
        match expr {
            Expr::Field(base, name, offset) => {
                let member = self
                    .type_probe(&mut Pool::default())
                    .field_access(Some(base), name, offset.map(|s| s.selector), FieldUse::Read)
                    .ok()?;
                match member {
                    Member::Field(_, field, ..) => Some(&field.ty),
                    _ => None,
                }
            }
            Expr::Name(name, _) | Expr::ScopedName(name, ..) if self.slot(name).is_none() => self
                .lexical_field(name)
                .ok()?
                .map(|scoped| &scoped.field.ty),
            _ => None,
        }
    }

    fn missing_variable(
        &self,
        name: &str,
        owner: &Class,
        receiver: Option<&Expr>,
        actual: Option<&Type>,
        raw: bool,
    ) -> String {
        if receiver.is_none() && actual.is_none() {
            return crate::diagnostics::missing_lexical_variable(self.classes, owner, name, raw);
        }
        let key = format!("kindname.variable, {name}, , ");
        if matches!(
            receiver,
            Some(Expr::This(_) | Expr::Super(..) | Expr::EnclosingThis(..))
        ) || receiver.is_none() && owner.anonymous.is_some()
        {
            return if raw {
                format!("compiler.err.cant.resolve: {key}")
            } else {
                crate::diagnostics::missing_symbol("variable", name, None)
            };
        }
        let mut printer = crate::diagnostics::TypePrinter::new(self.classes).qualified(raw);
        if let (
            Some(expr @ (Expr::Name(var, _) | Expr::Field(_, var, _) | Expr::ScopedName(var, ..))),
            Some(ty),
        ) = (receiver, actual)
        {
            let printed = printer.print(self.declared_variable_type(expr).unwrap_or(ty));
            if !raw {
                return format!(
                    "cannot find symbol\n  symbol:   variable {name}\n  location: variable {var} of type {printed}"
                );
            }
            return format!(
                "compiler.err.cant.resolve.location: {key}, (compiler.misc.location.1: kindname.variable, {var}, {printed})"
            );
        }
        if actual.is_some_and(|ty| ty.intersection_bounds().is_some()) {
            return if raw {
                format!("compiler.err.cant.resolve: {key}")
            } else {
                crate::diagnostics::missing_symbol("variable", name, None)
            };
        }
        let ty = match actual {
            // javac's array creation carries the annotations of its element type.
            Some(ty @ Type::Array(_))
                if let Some(levels) = match receiver {
                    Some(Expr::NewArray(_, _, levels)) => Some(&levels[..]),
                    Some(Expr::ArrayInit(_, _, levels, ..)) => Some(&levels[..]),
                    _ => None,
                } =>
            {
                let mut dimensions = 0;
                let mut element = ty;
                while let Type::Array(inner) = element {
                    dimensions += 1;
                    element = inner;
                }
                let mut printed = vec![];
                if matches!(element, Type::Object(_)) {
                    for annotation in levels {
                        if annotation.type_use.as_ref().is_some_and(|t| {
                            t.path.len() == dimensions && t.path.iter().all(|s| *s == [0, 0])
                        }) {
                            printed.push(format!(
                                "@{}",
                                self.classes.qualified_name(&annotation.name)
                            ));
                        }
                    }
                }
                printed.push(printer.print(ty));
                let ty = printed.pop().unwrap_or_default();
                if printed.is_empty() {
                    ty
                } else {
                    format!("{} {ty}", printed.join(","))
                }
            }
            Some(ty) => printer.print(ty.member_lookup_bound()),
            None if raw => location_name(self.classes, owner, receiver.is_some()),
            None => crate::diagnostics::TypePrinter::new(self.classes)
                .qualified(false)
                .print(&owner.declaration_type()),
        };
        if !raw {
            return crate::diagnostics::missing_symbol(
                "variable",
                name,
                Some((owner.location_kind(), &ty)),
            );
        }
        format!(
            "compiler.err.cant.resolve.location: {key}, (compiler.misc.location: kindname.{}, {ty}, null)",
            owner.location_kind()
        )
    }

    fn qualifier(&self, base: &Expr, mode: QualifierMode) -> Result<Qualifier<'a>> {
        let mut components = vec![];
        let mut root = base;
        let mut restricted = false;
        while let Expr::Field(parent, name, _) = root {
            restricted |= matches!(name.as_str(), "var" | "yield");
            components.push(name.as_str());
            root = parent;
        }
        let (Expr::Name(first, _)
        | Expr::ScopedName(first, ..)
        | Expr::StaticTypeVariable(first, _)) = root
        else {
            return Ok(Qualifier::Value(()));
        };
        if mode != QualifierMode::Constructor && self.bound_name(first)? {
            return Ok(Qualifier::Value(()));
        }
        if let Expr::StaticTypeVariable(name, site) = root {
            return Ok(Qualifier::Missing(
                *site,
                BodyError::StaticTypeVariable(name.clone()),
            ));
        }
        // Report a self-reference in a `var` initializer when compiling the name as a value.
        if mode != QualifierMode::Constructor
            && components.is_empty()
            && self.slot(first).is_none()
            && self
                .inferring
                .as_ref()
                .is_some_and(|local| local.name() == first)
        {
            return Ok(Qualifier::Value(()));
        }
        let package = self.class.name.rsplit_once('/').map_or("", |p| p.0);
        let resolve = |path: &str| {
            let key = std::ptr::from_ref(self.class) as usize;
            if let Some(known) = self
                .method_owners
                .borrow_mut()
                .enter(key)
                .qualifiers
                .get(path)
            {
                return Ok(*known);
            }
            let class = self
                .classes
                .resolve_class(&self.class.imports, package, path)?;
            self.method_owners
                .borrow_mut()
                .enter(key)
                .qualifiers
                .insert(path.to_owned(), class);
            Ok(class)
        };
        let path = if components.is_empty() {
            std::borrow::Cow::Borrowed(first.as_str())
        } else {
            components.push(first);
            components.reverse();
            std::borrow::Cow::Owned(components.join("/"))
        };
        let class = if let Expr::ScopedName(_, ty, _) = root {
            let mut class = Some(self.object(ty.clone())?);
            for (index, part) in components.iter().enumerate().skip(1) {
                let Some(owner) = class else { break };
                class = match self.classes.member_type(&owner.name, part)? {
                    Some(member) => self.classes.find(&member)?,
                    None => None,
                };
                // Attr.selectSym reports a private member of a type variable's bound.
                if index == 1
                    && matches!(ty, Type::Variable(..))
                    && let Some(member) = class
                    && member.flags & PRIVATE != 0
                {
                    let mut node = base;
                    while let Expr::Field(parent, ..) = node
                        && !std::ptr::eq(parent.as_ref(), root)
                    {
                        node = parent;
                    }
                    if let Some(offset) = node.member_offset() {
                        return Ok(Qualifier::Missing(
                            offset,
                            BodyError::inaccessible_type(self.classes, member),
                        ));
                    }
                }
            }
            class
        } else {
            match resolve(&path) {
                Ok(class) => class,
                Err(crate::syntax::TypeLookupError::Ambiguous(name, candidates))
                    if let Some(site) = root.member_offset() =>
                {
                    return Ok(Qualifier::Missing(
                        site,
                        BodyError::AmbiguousTypes(name, candidates),
                    ));
                }
                Err(error) => return Err(error.into()),
            }
        };
        // javac's `findIdentInType` prefers an accessible field to a member type.
        if class.is_some() && !matches!(root, Expr::ScopedName(..)) {
            for k in 1..components.len() {
                if let Some(owner) = resolve(&components[..k].join("/"))?
                    && matches!(
                        self.classes
                            .search_field_from(owner, components[k], self.class)?,
                        FieldSearch::Found(..)
                    )
                {
                    return Ok(Qualifier::Value(()));
                }
            }
        }
        if let Some(class) = class {
            if mode == QualifierMode::Diagnose
                && self.classes.is_bad_class(&class.name)
                && let Some(offset) = base.member_offset()
            {
                return Ok(Qualifier::Missing(
                    offset,
                    BodyError::BadClass(class.name.clone()),
                ));
            }
            if mode != QualifierMode::Probe
                && (restricted || matches!(first.as_str(), "var" | "yield"))
            {
                let mut end = 0;
                for (index, name) in path.split('/').enumerate() {
                    end += name.len();
                    let prefix = &path[..end];
                    end += 1;
                    if !matches!(name, "yield" | "var")
                        || prefix != path && resolve(prefix)?.is_none()
                    {
                        continue;
                    }
                    let mut node = base;
                    for _ in index + 1..components.len() {
                        let Expr::Field(parent, ..) = node else { break };
                        node = parent;
                    }
                    let Some(offset) = node.member_offset() else {
                        continue;
                    };
                    if crate::syntax::restricted_reference(name, self.classes.source_level) {
                        return Ok(Qualifier::Missing(
                            offset,
                            BodyError::RestrictedTypeReference(name.into()),
                        ));
                    }
                    if name == "yield" && self.pool.emitting && !self.probing_types {
                        self.classes
                            .warnings
                            .borrow_mut()
                            .push(crate::lint::Warning {
                                offset,
                                kind: crate::lint::WarningKind::YieldReference,
                            });
                    }
                }
            }
            if self.pool.emitting && !self.probing_types {
                crate::lint::api::qualifier(self.classes, self.class, class, base.member_offset());
            }
            self.mark_qualifier(base);
            return Ok(Qualifier::Class(class));
        }
        // javac's `findIdentInternal` keeps an inaccessible variable over a missing type or package.
        if mode != QualifierMode::Constructor
            && !matches!(root, Expr::ScopedName(..))
            && (components.is_empty() || resolve(first)?.is_none())
        {
            let mut denied = None;
            if self.lookup_lexical_field(first, &mut denied)?.is_none() && denied.is_some() {
                return Ok(Qualifier::Value(()));
            }
        }
        if mode == QualifierMode::Diagnose
            && let Some(offset) = base.member_offset()
        {
            if matches!(root, Expr::ScopedName(..)) {
                return Ok(Qualifier::Value(()));
            }
            let mut prefix = path.as_ref();
            while let Some((parent, _)) = prefix.rsplit_once('/') {
                if resolve(parent)?.is_some() {
                    return Ok(Qualifier::Value(()));
                }
                prefix = parent;
            }
            let package = self.class.name.rsplit_once('/').map_or("", |p| p.0);
            if let Some((binary, segment, _)) =
                self.class
                    .imports
                    .bad_source(&self.classes.bad_sources, package, &path, false)
            {
                let mut site = base;
                for _ in segment..path.bytes().filter(|b| *b == b'/').count() {
                    if let Expr::Field(parent, ..) = site {
                        site = parent;
                    }
                }
                return Ok(Qualifier::Missing(
                    site.member_offset().unwrap_or(offset),
                    BodyError::BadSource(binary.into()),
                ));
            }
            use crate::diagnostics::MissingQualifier;
            let missing = match path.rsplit_once('/') {
                Some((package, name)) => MissingQualifier::Type {
                    package: package.into(),
                    name: name.into(),
                },
                None => MissingQualifier::Variable {
                    owner: self.class.name.clone(),
                    name: first.clone(),
                },
            };
            return Ok(Qualifier::Missing(
                offset,
                BodyError::MissingQualifier(missing),
            ));
        }
        Ok(Qualifier::Value(()))
    }

    fn materialized_qualifier(
        &mut self,
        expr: &Expr,
        context: CallContext,
    ) -> Result<Qualifier<'a, Type>> {
        match self.qualifier(expr, QualifierMode::Diagnose)? {
            Qualifier::Class(owner) => return Ok(Qualifier::Class(owner)),
            Qualifier::Missing(site, error) => return Ok(Qualifier::Missing(site, error)),
            Qualifier::Value(()) => {}
        }
        let ty = if let Expr::Field(receiver, name, Some(site)) = expr {
            let member = self.field_access(
                Some(receiver),
                name,
                Some(site.selector),
                FieldUse::Qualifier(site.receiver),
            )?;
            if let Some(error) = self.leaked_super_error(Some(receiver), &member) {
                return Ok(Qualifier::Missing(error.offset, error.kind));
            }
            if let Member::Type(owner) = member {
                self.mark_qualifier(expr);
                return Ok(Qualifier::Class(owner));
            }
            self.load_field(member, Some(receiver), name, Some(site.selector))?
        } else if matches!(context, CallContext::Infer) {
            self.expr(expr)?
        } else {
            self.invocation_expr(expr, context)?
        };
        self.coerce_erased_read(expr, &ty)?;
        Ok(Qualifier::Value(ty))
    }

    fn failed_value(&self, expr: &Expr) -> bool {
        let Some(failed) = self.failed_value_site else {
            return false;
        };
        if let Expr::Binary(left, BinaryOp::Add, right, op) = expr {
            return failed == op.operator || self.failed_value(left) || self.failed_value(right);
        }
        value_site(expr) == Some(failed)
    }

    fn discard_failed_value(&mut self, expr: &Expr, ty: &Type) -> bool {
        if self.failed_value(expr) {
            if ty.width() > 0 {
                self.code
                    .op(if ty.width() == 2 { 0x58 } else { 0x57 }, -ty.width());
            }
            return true;
        }
        false
    }

    /// Whether `ty` names a class that javac recovered as missing; members on it are erroneous.
    fn none_receiver(&self, expr: &Expr) -> bool {
        matches!(expr, Expr::Name(name, _) if self
            .locals
            .iter()
            .rposition(|(n, _)| n == name)
            .is_some_and(|index| self.none_locals.contains(&index)))
    }

    fn discard_missing_receiver(&mut self, expr: &Expr, ty: &Type) -> Result<bool> {
        if self.discard_failed_value(expr, ty) {
            return Ok(true);
        }
        if generics::erroneous_glb(self.classes, ty.member_lookup_bound())? {
            self.code.op(0x57, -1);
            return Ok(true);
        }
        if !self.classes.recover_missing || matches!(ty, Type::Array(_)) {
            return Ok(false);
        }
        let Some(name) = ty.member_lookup_bound().class_name() else {
            return Ok(false);
        };
        if self.classes.find(&name)?.is_some() {
            return Ok(false);
        }
        self.code.op(0x57, -1);
        Ok(true)
    }

    fn mark_qualifier(&self, mut base: &Expr) {
        if !self.probing_types
            && let Some(source) = &self.class.source
            && !source.name_parens.is_empty()
        {
            loop {
                if let Some(group) = base
                    .member_offset()
                    .and_then(|p| source.name_parens.get(&p))
                {
                    group.used_as_type.set(true);
                }
                let Expr::Field(parent, ..) = base else { break };
                base = parent;
            }
        }
    }
    fn field_access(
        &mut self,
        receiver: Option<&Expr>,
        name: &str,
        offset: Option<usize>,
        usage: FieldUse,
    ) -> Result<Member<'a>> {
        let member = self.selected_field(receiver, name, offset, usage)?;
        if let Some(error) = self.leaked_super_error(receiver, &member)
            && !matches!(usage, FieldUse::Qualifier(_))
        {
            if !self.probing_types {
                self.attribution_error(error.offset, error.kind);
            }
            return Ok(Member::Missing);
        }
        Ok(member)
    }
    /// javac's error for a field selected while `defaultSuperCallSite` is set.
    fn leaked_super_error(
        &self,
        receiver: Option<&Expr>,
        member: &Member<'a>,
    ) -> Option<BodyDiagnostic> {
        if !self.super_leak || matches!(receiver, None | Some(Expr::Super(..))) {
            return None;
        }
        let Member::Field(_, _, class, ..) = member else {
            return None;
        };
        Some(BodyDiagnostic {
            offset: receiver?.member_offset()?,
            kind: BodyError::NotEnclosingClass(class.name.clone()),
        })
    }
    fn selected_field(
        &mut self,
        receiver: Option<&Expr>,
        name: &str,
        offset: Option<usize>,
        usage: FieldUse,
    ) -> Result<Member<'a>> {
        if let Some(Expr::Super(qualifier, site)) = receiver {
            let target = self.super_receiver(qualifier.as_deref(), *site, &[])?;
            return self.super_field(target, name, offset, usage);
        }
        let mut denied = None;
        if receiver.is_none()
            && let Some(scoped) = self.lookup_lexical_field(name, &mut denied)?
        {
            let owner = scoped.owner;
            let field = scoped.field;
            if usage != FieldUse::Write
                && !self.probing_types
                && self.method.name == "<init>"
                && let Some((creator, unassigned)) = self
                    .class
                    .anonymous
                    .as_ref()
                    .and_then(|a| a.unassigned_fields.get())
                && *creator == scoped.receiver.name
            {
                let reported = unassigned.borrow_mut().remove(name);
                let anon = self.class.anonymous.as_ref().ok_or("missing anonymous class")?;
                let mut reads = anon.outer_reads.borrow_mut();
                if let Some(offset) = offset
                    && !reads.iter().any(|(n, ..)| n == name)
                {
                    reads.push((name.into(), offset, reported));
                }
                drop(reads);
                if reported {
                    self.assignment_error(AssignmentError::Uninitialized, name, offset)?;
                }
            }
            if let Some(other) = scoped.ambiguous_with {
                let search = FieldSearch::Ambiguous([(owner, field), (other, field)]);
                self.unique_field(search, name, offset)?;
                if self.method.flags & STATIC != 0 && field.flags & STATIC == 0 {
                    return Ok(Member::Missing);
                }
            }
            if usage != FieldUse::Write
                && let Some(value) = self.capture_constant(&scoped)?
            {
                return Ok(Member::CapturedConstant(value, field));
            }
            let checkpoint = self.pool.checkpoint();
            let (reference, address_type) =
                self.field_reference(owner, scoped.receiver, field, offset)?;
            self.drop_constant_reference(reference, field, usage, checkpoint, Some(owner));
            let mut capture = scoped.capture;
            if field.flags & STATIC == 0 {
                let constant = usage != FieldUse::Write && field.constant.get().is_some();
                let code = constant.then(|| std::mem::take(&mut self.code));
                let saved = std::mem::replace(&mut self.constant_receiver, constant);
                let loaded = self.try_load_lexical_this(scoped.receiver, offset);
                self.constant_receiver = saved;
                if let Some(code) = code {
                    self.code = code;
                }
                if loaded? {
                    if let Some(c) = capture
                        && !constant
                    {
                        c.used.set(true);
                    }
                } else {
                    if self.uninitialized_receiver(scoped.receiver)? {
                        let error = BodyError::BeforeConstructor(name.into());
                        self.attribution_error(
                            offset.ok_or_else(|| error.plain_message(self.classes))?,
                            error,
                        );
                    } else if !(constant
                        && self.classes.compiler_level >= 24
                        && self.lambda_site.is_some()
                        && self.lexical_method.flags & STATIC == 0)
                    {
                        // A javac 25 lambda reads a constant without its receiver.
                        self.non_static_variable(name, offset)?;
                    }
                    if !constant {
                        self.code.op(0x01, 1);
                    }
                    capture = None;
                }
            }
            let ty = self.accessed_field_type(
                owner,
                &self.lexical_instance_type(scoped.receiver)?,
                field,
                usage,
                offset,
            )?;
            return Ok(Member::Field(reference, field, address_type, ty, capture));
        }
        let mut receiver_type = None;
        let mut imported = None;
        let (owner, qualified, loaded) = match receiver {
            None => match self.classes.imported_field_with_site(self.class, name)? {
                (FieldSearch::Missing, _) => {
                    if let Some((declaring, field)) = denied {
                        let site = self.lexical_instance_type(self.class)?;
                        return self.inaccessible_field(
                            declaring,
                            field,
                            offset,
                            usage,
                            Some(&site),
                        );
                    }
                    (self.class, false, false)
                }
                (search, site) => {
                    let (declaring, field) = self.unique_field(search, name, offset)?.unwrap();
                    imported = Some(FieldSearch::Found(declaring, field));
                    (site.unwrap_or(declaring), true, false)
                }
            },
            Some(base) => match self.materialized_qualifier(base, CallContext::Infer)? {
                Qualifier::Missing(offset, error) => {
                    self.case_error(offset, error)?;
                    return Ok(Member::Missing);
                }
                Qualifier::Class(owner) => {
                    receiver_type = base.qualifier_variable().cloned();
                    (owner, true, false)
                }
                Qualifier::Value(ty) => {
                    if let Some(offset) = offset
                        && self.none_receiver(base)
                    {
                        self.case_error(offset, none_dereference())?;
                        self.code.op(0x57, -1);
                        return Ok(Member::Missing);
                    }
                    if self.discard_missing_receiver(base, &ty)? {
                        return Ok(Member::Missing);
                    }
                    if ty == Type::Null
                        && let Some(offset) = offset
                    {
                        self.case_error(offset, BodyError::Dereference(Type::Null))?;
                        self.code.op(0x57, -1);
                        return Ok(Member::Missing);
                    }
                    if let Some(offset) = offset
                        && let Some(location) = self.inaccessible_site(&ty, name)?
                    {
                        self.case_error(
                            offset,
                            BodyError::Invocation(format!(
                                "compiler.err.not.def.access.class.intf.cant.access: {name}, {location}"
                            )),
                        )?;
                        self.code.op(0x57, -1);
                        return Ok(Member::Missing);
                    }
                    let ty = generics::capture_receiver(self.classes, ty, base);
                    let owner = if matches!(ty.member_lookup_bound(), Type::Array(_)) {
                        if name == "length" {
                            return Ok(Member::ArrayLength);
                        }
                        self.classes.get("java/lang/Object")?
                    } else {
                        self.object(ty.clone())?
                    };
                    receiver_type = Some(ty);
                    (owner, false, true)
                }
            },
        };
        // javac's findIdentInType reports an inaccessible member type qualifier.
        if qualified
            && let Some(site) = receiver.and_then(Expr::member_offset)
            && owner.enclosing.is_some()
            && offset.is_some()
            && !self.type_accessible(owner)?
        {
            self.case_error(site, BodyError::inaccessible_type(self.classes, owner))?;
            return Ok(Member::Missing);
        }
        // A missing field of an inaccessible class is reported as missing.
        if receiver.is_some()
            && !self.type_accessible(owner)?
            && (offset.is_none()
                || matches!(
                    self.classes.search_field(owner, name)?,
                    FieldSearch::Found(..)
                ))
        {
            return Err(format!("inaccessible receiver type '{}'", owner.name));
        }
        let qualifier = owner;
        let search = match imported {
            Some(selected) => selected,
            None => self.qualified_field(owner, name, receiver_type.as_ref())?,
        };
        if let Some(site) = offset
            && let Some(name) = self.classes.bad_member_owner(owner)?
        {
            self.case_error(site, BodyError::BadClass(name))?;
            if loaded {
                self.code.op(0x57, -1);
            }
            return Ok(Member::Missing);
        }
        if let FieldSearch::Inaccessible(declaring, field) = search {
            if loaded {
                self.code.op(0x57, -1);
            }
            if matches!(receiver_type, Some(Type::Capture(_)))
                && matches!(receiver, Some(Expr::Call(..)))
                && let Some(offset) = offset
            {
                // javac's isAccessible(env, site) fails for a captured site. A qualifying field
                // is not captured.
                let owner = crate::diagnostics::TypePrinter::new(self.classes)
                    .qualified(true)
                    .class_name(&declaring.name);
                let kind = BodyError::InaccessibleEnclosingType(field.name.clone(), owner);
                self.recover_access_error(offset, kind)?;
                return Ok(Member::Missing);
            }
            return self.inaccessible_field(
                declaring,
                field,
                offset,
                usage,
                receiver_type.as_ref(),
            );
        }
        let Some((owner, field)) = self.unique_field(search, name, offset)? else {
            if let FieldUse::Qualifier(site) = usage
                && let Some(base) = receiver
            {
                let candidates = self.classes.member_types(&owner.name, name)?;
                if let [(first, _), others @ ..] = candidates.as_slice() {
                    if loaded {
                        self.code.op(0x57, -1);
                    }
                    let member = self.classes.get(first)?;
                    if let Some((other, _)) = others.first() {
                        self.attribution_error(
                            offset.unwrap_or(site),
                            BodyError::AmbiguousTypes(
                                name.into(),
                                [(*first).into(), (*other).into()],
                            ),
                        );
                        return Ok(Member::Missing);
                    }
                    if !self.type_accessible(member)? {
                        self.attribution_error(
                            offset.unwrap_or(site),
                            BodyError::InaccessibleMember(
                                self.classes.qualified_name(first),
                                self.classes.qualified_name(
                                    member.enclosing.as_deref().unwrap_or(&owner.name),
                                ),
                                member.flags,
                            ),
                        );
                        return Ok(Member::Missing);
                    }
                    if loaded {
                        let kind = base.constructor_value_kind().unwrap_or("variable");
                        self.attribution_error(site, BodyError::MemberTypeQualifier(kind));
                    }
                    return Ok(Member::Type(member));
                }
            }
            // javac finds nothing in an erroneous bound and reports nothing.
            if let Some(Type::Variable(var, bound)) = receiver_type.as_ref()
                && (bound.incomplete() || self.erroneous_class_bound(var, bound))
                && self.diagnostics.is_some()
            {
                if loaded {
                    self.code.op(0x57, -1);
                }
                return Ok(Member::Missing);
            }
            let Some(offset) = offset else {
                return Err(format!("unknown field '{}.{name}'", owner.name));
            };
            let raw = self.diagnostics.is_some() || !self.pool.emitting || self.probing_types;
            let message = self.missing_variable(name, owner, receiver, receiver_type.as_ref(), raw);
            if !raw {
                let key =
                    || self.missing_variable(name, owner, receiver, receiver_type.as_ref(), true);
                if usage == FieldUse::Write || self.assignment_value_site != Some(offset) {
                    return Err(self.classes.plain_error(offset, message, key));
                }
                self.classes.plain_attr_error(offset, message, key);
            } else {
                self.case_error(offset, BodyError::Invocation(message))?;
            }
            if loaded {
                self.code.op(0x57, -1);
            }
            return Ok(Member::Missing);
        };
        if owner.source.is_none()
            && let Some(site) = offset
            && let Some(name) = self.classes.bad_signature_type(&field.ty)?
        {
            self.case_error(site, BodyError::BadClass(name))?;
        }
        if loaded && field.flags & STATIC != 0 {
            self.warn_static_by_expression(owner, "variable", offset);
        }
        let qualifier = if receiver_type
            .as_ref()
            .and_then(Type::intersection_bounds)
            .is_some()
            && !self.classes.is_subtype(&qualifier.name, &owner.name)?
        {
            owner
        } else {
            qualifier
        };
        let ty = match receiver_type.as_ref() {
            Some(actual) => self.accessed_field_type(owner, actual, field, usage, offset)?,
            None => field.ty.clone(),
        };
        let checkpoint = self.pool.checkpoint();
        let (reference, address_type) = self.field_reference(owner, qualifier, field, offset)?;
        let class = (!loaded).then_some(qualifier);
        self.drop_constant_reference(reference, field, usage, checkpoint, class);
        if field.flags & STATIC != 0 {
            if loaded {
                // javac's TransTypes coerces an intersection-typed selector to the member's owner.
                if let Some(actual) = &receiver_type
                    && actual.intersection_bounds().is_some()
                    && !self.needless_checkcast(actual, &Type::Object(owner.name.clone()))?
                {
                    self.checkcast(&Type::Object(owner.name.clone()))?;
                }
                self.code.op(0x57, -1);
            }
        } else if qualified {
            if let Some(offset) = offset
                && self.diagnostics.is_some()
                && !self.probing_types
            {
                self.case_error(
                    offset,
                    BodyError::Invocation(format!(
                        "compiler.err.non-static.cant.be.ref: kindname.variable, {name}"
                    )),
                )?;
                if loaded {
                    self.code.op(0x57, -1);
                }
                return Ok(Member::Missing);
            }
            return Err(format!("field '{name}' needs an instance"));
        } else if !loaded {
            self.load_this()?;
        }
        Ok(Member::Field(reference, field, address_type, ty, None))
    }
    fn accessed_field_type(
        &self,
        owner: &Class,
        receiver: &Type,
        field: &Field,
        usage: FieldUse,
        offset: Option<usize>,
    ) -> Result<Type> {
        let (ty, erased) = generics::field_type(self.classes, owner, receiver, field)?;
        if erased
            && usage == FieldUse::Write
            && self.pool.emitting
            && let Some(offset) = offset
        {
            self.classes
                .warnings
                .borrow_mut()
                .push(crate::lint::Warning {
                    offset,
                    kind: crate::lint::WarningKind::RawField {
                        name: field.name.clone(),
                        owner: owner.name.clone(),
                    },
                });
        }
        Ok(ty)
    }

    fn qualified_field(
        &self,
        owner: &'a Class,
        name: &str,
        receiver_type: Option<&Type>,
    ) -> Result<FieldSearch<'a>> {
        match receiver_type {
            Some(ty @ (Type::Variable(..) | Type::Capture(_) | Type::Intersection(_)))
                if !matches!(ty.member_lookup_bound(), Type::Array(_)) =>
            {
                self.classes.search_bound_field(ty, name, self.class, owner)
            }
            _ => self.classes.search_field_from(owner, name, self.class),
        }
    }

    fn inaccessible_field(
        &mut self,
        owner: &Class,
        field: &Field,
        offset: Option<usize>,
        usage: FieldUse,
        site: Option<&Type>,
    ) -> Result<Member<'a>> {
        let name = &field.name;
        let offset = offset.ok_or_else(|| format!("'{}.{name}' is inaccessible", owner.name))?;
        let kind = self.member_access_diagnostic(name.clone(), &owner.name, field.flags);
        self.recover_access_error(offset, kind)?;
        if usage == FieldUse::Write && self.diagnostics.is_some() {
            self.inaccessible_write = match site {
                Some(site) => Some(generics::field_type(self.classes, owner, site, field)?.0),
                None => Some(field.ty.clone()),
            };
        }
        Ok(Member::Missing)
    }

    fn member_access_diagnostic(&self, name: String, owner: &str, flags: u16) -> BodyError {
        let qualified = self.diagnostics.is_some() || self.classes.simple_names.is_some();
        let owner = crate::diagnostics::TypePrinter::new(self.classes)
            .qualified(qualified)
            .class_name(owner);
        BodyError::InaccessibleMember(name, owner, flags)
    }

    fn method_access_diagnostic(&self, method: &calls::Candidate<'_>) -> BodyError {
        let qualified = self.diagnostics.is_some() || self.classes.simple_names.is_some();
        let symbol = crate::diagnostics::display_method_symbol(
            self.classes,
            method,
            &method.name,
            qualified,
        );
        self.member_access_diagnostic(symbol, &method.owner.name, method.flags)
    }

    fn recover_access_error(&mut self, offset: usize, kind: BodyError) -> Result<()> {
        if self.pool.emitting && !self.probing_types {
            self.attribution_error(offset, kind);
            Ok(())
        } else {
            self.case_error(offset, kind)
        }
    }

    /// javac's `static.not.qualified.by.type` at the dot preceding the member.
    fn warn_static_by_expression(&self, owner: &Class, kind: &'static str, offset: Option<usize>) {
        if self.pool.emitting
            && let Some(offset) = offset
        {
            let owner = owner.anonymous.is_none().then(|| owner.name.clone());
            self.classes
                .warnings
                .borrow_mut()
                .push(crate::lint::Warning {
                    offset,
                    kind: crate::lint::WarningKind::StaticByExpression(kind, owner),
                });
        }
    }
    fn initializer_reference(
        &self,
        field: &Field,
        offset: Option<usize>,
    ) -> Option<InitializerReference> {
        if self.initializing_field.is_none() && !self.in_initializer_block
            || self.initializer_static != Some(field.flags & STATIC != 0)
        {
            return None;
        }
        if self
            .initializing_field
            .is_some_and(|f| std::ptr::eq(f, field))
        {
            return Some(InitializerReference::SameField);
        }
        (field.offset? > offset? && self.class.fields.iter().any(|f| std::ptr::eq(f, field)))
            .then_some(InitializerReference::LaterField)
    }

    fn warn_initializer_read(
        &self,
        kind: InitializerReference,
        field: &Field,
        offset: Option<usize>,
    ) {
        if self.classes.warn_forward_reference
            && self.pool.emitting
            && let Some(offset) = offset
        {
            self.classes
                .warnings
                .borrow_mut()
                .push(crate::lint::Warning {
                    offset,
                    kind: crate::lint::WarningKind::InitializerReference(kind, field.name.clone()),
                });
        }
    }

    fn check_initializer_read(
        &mut self,
        field: &Field,
        offset: Option<usize>,
        qualified: bool,
    ) -> Result<bool> {
        let Some(kind) = self.initializer_reference(field, offset) else {
            return Ok(true);
        };
        if qualified
            && !(self.class.is_enum_declaration()
                && field.flags & STATIC != 0
                && field.constant.get().is_none())
        {
            self.warn_initializer_read(kind, field, offset);
            return Ok(true);
        } else if let Some((errors, offset)) = self.diagnostics.as_deref_mut().zip(offset) {
            errors.push(BodyDiagnostic {
                offset,
                kind: BodyError::InitializerReference(kind),
            });
        } else {
            return Err(kind.description(&field.name));
        }
        Ok(false)
    }
    /// javac's Gen loads a constant variable without a field reference, but its
    /// `ClassReferenceVisitor` adds the class of the qualifying type or of a simple name's owner,
    /// for a constant expression.
    fn drop_constant_reference(
        &mut self,
        reference: FieldRef<'_>,
        field: &Field,
        usage: FieldUse,
        checkpoint: crate::classfile::PoolCheckpoint,
        class: Option<&Class>,
    ) {
        if usage != FieldUse::Write
            && field.constant.get().is_some()
            && matches!(reference, FieldRef::Direct(_))
        {
            self.pool.discard_unused(checkpoint);
            if let Some(class) = class {
                self.pool.class(&class.name);
            }
        }
    }

    fn read_field(
        &mut self,
        receiver: Option<&Expr>,
        name: &str,
        offset: Option<usize>,
    ) -> Result<Type> {
        let field = self.field_access(receiver, name, offset, FieldUse::Read)?;
        let ty = self.load_field(field, receiver, name, offset)?;
        self.missing_value(ty, offset)
    }
    /// javac's error type for a value whose declared class is missing: later uses stay silent.
    fn missing_value(&mut self, ty: Type, site: Option<usize>) -> Result<Type> {
        if self.classes.recover_missing
            && !matches!(ty, Type::Array(_))
            && let Some(name) = ty.class_name()
            && self.classes.find(&name)?.is_none()
        {
            self.failed_value_site = site;
            return Ok(Type::Null);
        }
        Ok(ty)
    }
    fn load_field(
        &mut self,
        member: Member<'a>,
        receiver: Option<&Expr>,
        name: &str,
        offset: Option<usize>,
    ) -> Result<Type> {
        if matches!(member, Member::Missing) {
            self.failed_value_site = offset;
            self.code.default_value(&Type::Null);
            return Ok(Type::Null);
        }
        if let Member::CapturedConstant(value, field) = member {
            self.emit_literal(value);
            return Ok(field.ty.clone());
        }
        let Member::Field(index, field, _, ty, capture) = member else {
            self.code.op(0xbe, 0);
            return Ok(Type::Int);
        };
        if let Some(c) = capture {
            self.capture_access(c, offset, false, true);
            if c.erroneous {
                self.emit_field(index, field, false);
                self.failed_value_site = offset;
                return Ok(Type::Null);
            }
        }
        self.check_initializer_read(field, offset, receiver.is_some())?;
        if self.initializer_static == Some(field.flags & STATIC != 0)
            && field.flags & FINAL != 0
            && field.constant.get().is_none()
            && self.class.fields.iter().any(|f| std::ptr::eq(f, field))
            && field.initializer.is_none()
            && matches!(receiver, None | Some(Expr::This(_)))
            && !self.finals.definite.contains(name)
        {
            self.assignment_error(AssignmentError::Uninitialized, name, offset)?;
            self.finals.definite.insert(name.into());
        }
        if let Some(value) = field.constant.get() {
            if self.lambda_site.is_some()
                && self.pool.emitting
                && self.classes.deduplicate_lambdas
                && field.flags & STATIC != 0
                && let Some(pos) = offset
                && (receiver.is_none()
                    || receiver.is_some_and(|e| self.class_qualifier(e).ok().flatten().is_some()))
            {
                self.pool.lambda_constant(pos, &field.ty, value);
            }
            // javac's `Gen.visitSelect` null-checks a constant field's selector, even `this`.
            if field.flags & STATIC == 0 && receiver.is_some() {
                let check = self.pool.method(
                    "java/util/Objects",
                    "requireNonNull",
                    "(Ljava/lang/Object;)Ljava/lang/Object;",
                );
                self.code.indexed(0xb8, check, 0);
                self.code.op(0x57, -1);
            }
            if let Literal::String(text) = value {
                self.check_string_constant(text, offset)?;
            }
            self.emit_literal(value);
        } else {
            self.emit_field(index, field, false);
        }
        let result = ty.read_type();
        if result.descriptor() != field.ty.descriptor() {
            self.read_cast(&result, &field.ty, offset)?;
        }
        Ok(result)
    }
    fn inaccessible_receiver_class(&self, site: &Type) -> Result<Option<&'a Class>> {
        let mut leaf = site.member_lookup_bound();
        while let Type::Array(component) = leaf {
            leaf = component.member_lookup_bound();
        }
        let Some(name) = leaf.class_name() else {
            return Ok(None);
        };
        let Some(class) = self.classes.find(&name)? else {
            return Ok(None);
        };
        Ok((!self.type_accessible(class)?).then_some(class))
    }
    /// Class declaring the field selected through an inaccessible receiver type.
    fn inaccessible_site(&self, site: &Type, name: &str) -> Result<Option<String>> {
        let Some(class) = self.inaccessible_receiver_class(site)? else {
            return Ok(None);
        };
        if matches!(site.member_lookup_bound(), Type::Array(_)) {
            return Ok((name == "length").then(|| "Array".into()));
        }
        Ok(match self.classes.search_field(class, name)? {
            FieldSearch::Found(owner, _) => Some(self.classes.qualified_name(&owner.name)),
            _ => None,
        })
    }
    /// javac's `AccessError` for a method selected through a type inaccessible from here.
    fn inaccessible_method(
        &mut self,
        method: &Method,
        declaring: &Class,
        name: &str,
        site: CallSite,
    ) -> Result<()> {
        let symbol = crate::diagnostics::method_symbol(self.classes, method, name);
        let location = self.classes.qualified_name(&declaring.name);
        self.case_error(
            site.selector,
            BodyError::Invocation(format!(
                "compiler.err.not.def.access.class.intf.cant.access: {symbol}, {location}"
            )),
        )
    }
    fn cast_intersection_receiver(
        &mut self,
        receiver: &Type,
        owner: &Class,
        offset: Option<usize>,
    ) -> Result<Option<Type>> {
        if receiver.intersection_bounds().is_none()
            || receiver.class_name().as_deref() == Some(&owner.name)
            || owner.name == "java/lang/Object"
        {
            return Ok(None);
        }
        if !self.type_accessible(owner)? {
            let message = crate::syntax::imports::access_message(
                self.classes,
                &owner.name,
                self.diagnostics.is_some(),
            )?;
            let pos = offset.ok_or_else(|| message.clone())?;
            self.case_error(pos, BodyError::Invocation(message))?;
        }
        let ty = Type::Object(owner.name.clone());
        self.checkcast(&ty)?;
        Ok(Some(ty))
    }

    fn type_accessible(&self, receiver: &Class) -> Result<bool> {
        self.classes.type_accessible(receiver, self.class)
    }
    fn access(&self, owner: &Class, flags: u16, name: &str) -> Result<()> {
        self.classes.check_access(self.class, owner, flags, name)
    }
    fn find_field(&self, owner: &'a Class, name: &str) -> Result<Option<(&'a Class, &'a Field)>> {
        self.classes
            .search_field_from(owner, name, self.class)?
            .unique(name)
    }
    /// Selects the field from a lookup. Report ambiguity and continue with the first candidate.
    fn unique_field(
        &mut self,
        search: FieldSearch<'a>,
        name: &str,
        offset: Option<usize>,
    ) -> Result<Option<(&'a Class, &'a Field)>> {
        let FieldSearch::Ambiguous([(first, field), (second, _)]) = search else {
            return search.unique(name);
        };
        let Some(offset) = offset else {
            return search.unique(name);
        };
        self.report_body_error(
            offset,
            BodyError::AmbiguousField(name.into(), [first.name.clone(), second.name.clone()]),
        )?;
        Ok(Some((first, field)))
    }
    fn bound_name(&self, name: &str) -> Result<bool> {
        Ok(self.slot(name).is_some()
            || self.lexical_field(name)?.is_some()
            || !matches!(
                self.classes.search_imported_field(self.class, name)?,
                FieldSearch::Missing
            ))
    }
    fn call(&mut self, receiver: Option<&Expr>, name: &str, args: &[Expr]) -> Result<Type> {
        self.target_call(receiver, name, args, None, None, CallContext::Infer)
    }
    fn branch_parameters(
        &mut self,
        owner: &'a Class,
        receiver_type: calls::ReceiverType,
        candidates: &mut [calls::Candidate<'a>],
        args: &[Expr],
        (offset, last): (Option<usize>, Option<calls::VarargsSite>),
        explicit: Option<&[Type]>,
        target: Option<&Type>,
    ) -> Result<Option<BranchParameters>> {
        let check = calls::ArgumentCheck::Invocation {
            originals: None,
            unchecked: false,
            explicit,
        };
        let rejected = self.reject_cyclic_arguments(candidates, receiver_type.ty(), args);
        if rejected != 0 {
            if rejected == candidates.len() {
                if self.report_inapplicable(
                    owner,
                    receiver_type,
                    check.rejected(candidates),
                    args,
                    None,
                    offset,
                )? {
                    return Ok(None);
                }
                let failure = candidates[0].capture_mismatch.as_ref().unwrap();
                let mut printer = crate::diagnostics::TypePrinter::new(self.classes).plain();
                let detail = format!(
                    "{} cannot be converted to {}",
                    printer.print(&failure.actual),
                    printer.print(&failure.formal)
                );
                let text = format!("incompatible types: {detail}");
                if let Some(pos) = self.argument_position(failure.index).or(offset)
                    && !self.probing_types
                {
                    return Err(self
                        .classes
                        .plain_error(pos, text, || "compiler.err.prob.found.req".into()));
                }
                return Err(text);
            }
            candidates.sort_by_key(|m| m.capture_mismatch.is_some());
        }
        let applicable = candidates.len() - rejected;
        let result = match self.branch_parameter_types(
            owner,
            receiver_type,
            &mut candidates[..applicable],
            args,
            (offset, last),
            check,
            target,
        ) {
            Ok(Some(params)) => Ok(params),
            Ok(None) => return Ok(None),
            Err(error) => Err(error),
        };
        if !self.probing_types
            && (rejected != 0
                || self.diagnostics.is_some()
                || !self.erroneous_locals.is_empty()
                || self.class.local_captures().any(|capture| capture.erroneous))
        {
            let fails = result.as_ref().map_or(true, |params| {
                params.params.len() < args.len()
                    || args.iter().zip(&params.params).any(|(expr, ty)| {
                        let mut pool = Pool::default();
                        let mut ctx = self.type_probe(&mut pool);
                        ctx.captured_calls.extend(params.captured.iter().cloned());
                        ctx.checked_argument(expr, ty, None).is_err()
                    })
            });
            if fails
                && self.report_inapplicable(
                    owner,
                    receiver_type,
                    check.rejected(candidates),
                    args,
                    None,
                    offset,
                )?
            {
                return Ok(None);
            }
            if result.is_err() {
                let before = self.diagnostic_count();
                self.diagnose_argument_expressions(args, false);
                if self.diagnostic_count() > before {
                    return Ok(None);
                }
            }
        }
        result.map(Some)
    }

    fn branch_parameter_types(
        &mut self,
        owner: &'a Class,
        receiver_type: calls::ReceiverType,
        candidates: &mut [calls::Candidate<'a>],
        args: &[Expr],
        (offset, last): (Option<usize>, Option<calls::VarargsSite>),
        check: calls::ArgumentCheck,
        target: Option<&Type>,
    ) -> Result<Option<BranchParameters>> {
        if candidates.iter().all(|m| {
            m.params.len() == args.len()
                && m.flags & VARARGS == 0
                && m.params == candidates[0].params
                && (m.fixed_parameters
                    || !m
                        .binary_signature
                        .as_ref()
                        .is_some_and(|s| s.starts_with('<')))
        }) {
            return Ok(Some(BranchParameters {
                params: candidates[0].params.clone(),
                captured: vec![],
                selected: None,
                expand: false,
            }));
        }
        let mut pool = Pool::default();
        let mut diagnostics = vec![];
        let mut probe = self.type_probe(&mut pool);
        if self.diagnostics.is_some() {
            probe.diagnostics = Some(&mut diagnostics);
        }
        if self.diagnostics.is_none()
            && (self.branch_call_errors.is_some() || self.pool.emitting && !self.probing_types)
        {
            probe.branch_call_errors = Some(Vec::new());
        }
        probe
            .call_parens
            .push(self.call_parens.last().copied().flatten().or(offset));
        let base = candidates.as_ptr();
        let call = probe.select(
            owner,
            receiver_type,
            candidates,
            args,
            target.map_or(CallContext::Infer, CallContext::Target),
            offset,
            check,
        );
        if let Some(errors) = probe.branch_call_errors.take()
            && !errors.is_empty()
        {
            for (at, message, key) in errors {
                self.plain_call_error(at, message, key)?;
            }
            return Ok(None);
        }
        let diagnosed = !diagnostics.is_empty();
        if let Some(errors) = &mut self.diagnostics {
            errors.extend(diagnostics);
        }
        let call = match call {
            Ok(Some(call)) => call,
            _ if diagnosed => return Ok(None),
            other => other?.ok_or("inapplicable invocation")?,
        };
        if self.pool.emitting
            && let Some(last) = last
            && !matches!(args.last(), Some(Expr::Conditional(..) | Expr::Switch(_)))
        {
            call.warn_inexact(self.classes, last)?;
        }
        let mut params = call
            .method
            .parameters_for(args.len(), call.expand)?
            .ok_or("inconsistent invocation arity")?
            .into_owned();
        // A nested generic call is typed against the target its result is inferred for,
        // which keeps the captures of its result.
        if call.method.generic() && !call.method.fixed_parameters {
            for (index, arg) in args.iter().enumerate() {
                if matches!(arg, Expr::Call(..))
                    && call.method.inferred_parameter(index)
                    && let Some(prefix) = call.actual.get(..index)
                    && let Some(own) = infer::argument_target(
                        self,
                        call.method,
                        receiver_type.ty(),
                        prefix,
                        &args[index..],
                        target,
                    )
                {
                    params[index] = own;
                }
            }
        }
        let selected = Some(
            (std::ptr::from_ref(call.method).addr() - base.addr())
                / std::mem::size_of::<calls::Candidate>(),
        );
        Ok(Some(BranchParameters {
            params,
            captured: call.captured,
            selected,
            expand: call.expand,
        }))
    }

    fn checked_argument(&mut self, arg: &Expr, ty: &Type, offset: Option<usize>) -> Result<Type> {
        // The arms of a conditional are typed before its result is captured.
        let uncaptured = matches!(arg, Expr::Conditional(..) | Expr::Switch(_))
            .then(|| infer::uncapture(ty, arg))
            .filter(|t| t != ty);
        self.coerced_argument = None;
        let actual = self.conditional_arm(
            arg,
            ConditionalContext::Argument(uncaptured.as_ref().unwrap_or(ty)),
        )?;
        if let Some(own) = self.coerced_argument.take() {
            return Ok(own);
        }
        if actual == Type::Void
            && let Some(pos) = offset
        {
            self.report_body_error(pos, BodyError::VoidNotAllowed)?;
            self.code.default_value(ty);
            return Ok(ty.clone());
        }
        let actual = if ty.captures_from(arg) {
            generics::capture_conversion(self.classes, actual, arg)
        } else {
            actual
        };
        self.convert(&actual, ty)?;
        Ok(actual)
    }

    fn track_unchecked<T>(&mut self, check: impl FnOnce(&mut Self) -> T) -> (T, bool) {
        let outer = std::mem::take(&mut self.unchecked_argument);
        let checked = check(self);
        (
            checked,
            std::mem::replace(&mut self.unchecked_argument, outer),
        )
    }

    /// Compiles the arguments into `storage`. Held arguments stay held.
    fn save_call_arguments(
        &mut self,
        args: &[Expr],
        parameters: &BranchParameters,
        storage: ArgumentStorage,
    ) -> Result<SavedCallArguments> {
        let start = self.captured_calls.len();
        self.captured_calls
            .extend(parameters.captured.iter().cloned());
        let result = self.spill_call_arguments(args, &parameters.params, storage);
        self.captured_calls.truncate(start);
        result
    }
    fn spill_call_arguments(
        &mut self,
        args: &[Expr],
        parameter_types: &[Type],
        storage: ArgumentStorage,
    ) -> Result<SavedCallArguments> {
        let stacked = storage == ArgumentStorage::Buffers;
        if parameter_types.len() < args.len() {
            return Err("inconsistent invocation arity".into());
        }
        let mut saved = SavedCallArguments::default();
        for (index, (arg, ty)) in args.iter().zip(parameter_types).enumerate() {
            let first_error = self.diagnostic_count();
            let evaluate = |ctx: &mut Self| {
                let (actual, unchecked) =
                    ctx.track_unchecked(|ctx| ctx.checked_argument(arg, ty, None));
                let actual = actual.and_then(|actual| {
                    ctx.coerce_erased_read(arg, ty)?;
                    Ok(actual)
                });
                (actual, unchecked)
            };
            let ((actual, unchecked), code) = if stacked {
                let (result, code) = self.nested_code(evaluate);
                (result, Some(code))
            } else {
                (evaluate(self), None)
            };
            let actual = actual?;
            saved.unchecked |= unchecked;
            saved.errors.record(self, index, arg, &actual, first_error);
            if self.diagnostics.is_some() {
                saved.types.push(actual);
            }
            if let Some(code) = code {
                saved.code.push(code);
            } else if storage == ArgumentStorage::Held {
                self.code.hold_value(ty);
            } else {
                let name = format!("<call-arg:{}>", self.locals.len());
                let slot = self.declare(&name, ty)?;
                self.code.store(slot, ty)?;
                saved.names.push(Expr::Name(name, None));
            }
        }
        if storage != ArgumentStorage::Locals {
            // Names for operands on the stack, without slots.
            let max_locals = self.code.max_locals;
            for ty in &parameter_types[..args.len()] {
                let name = format!("{STACKED_ARGUMENT}{}>", self.locals.len());
                self.declare(&name, ty)?;
                self.virtual_locals
                    .insert(name.clone(), self.locals.len() - 1);
                saved.names.push(Expr::Name(name, None));
            }
            self.code.max_locals = max_locals;
        }
        Ok(saved)
    }

    fn invocation_expr(&mut self, expr: &Expr, context: CallContext) -> Result<Type> {
        match (expr, context) {
            (Expr::Call(receiver, name, args, types, offset), _) => self.target_call(
                receiver.as_deref(),
                name,
                args,
                types.as_deref(),
                *offset,
                context,
            ),
            (Expr::Switch(switch), CallContext::Infer) => {
                self.switch_value(switch, YieldContext::PendingArgument)
            }
            (Expr::Conditional(c, y, n, offsets), CallContext::Infer) => {
                self.conditional_value(c, y, n, Some(offsets), ConditionalContext::PendingArgument)
            }
            _ => self.expr(expr),
        }
    }

    fn unresolved_call_receiver(&mut self, error: BodyDiagnostic, args: &[Expr]) -> Result<()> {
        if args.is_empty() || self.diagnostics.is_none() {
            return self.case_error(error.offset, error.kind);
        }
        let mut eager = vec![];
        let mut deferred = vec![];
        for arg in args {
            let delay = match arg {
                Expr::Call(..) => !self.standalone_call(arg)?,
                Expr::Conditional(_, yes, no, _) => !infer::standalone_conditional(self, yes, no),
                Expr::Lambda(_)
                | Expr::MethodReference(..)
                | Expr::ArrayConstructor(..)
                | Expr::Switch(_) => true,
                _ => false,
            };
            let errors = if delay { &mut deferred } else { &mut eager };
            let mut pool = Pool::default();
            let mut probe = self.type_probe(&mut pool);
            probe.probing_types = false;
            probe.diagnostics = Some(errors);
            if !probe.report_reference_argument_errors(arg) {
                let _ = probe.check_erroneous_initializer(arg);
            }
        }
        let errors = self.diagnostics.as_deref_mut().unwrap();
        errors.append(&mut eager);
        errors.push(error);
        errors.append(&mut deferred);
        Ok(())
    }

    fn failed_call_value(
        &mut self,
        context: CallContext,
        fallback: &Type,
        site: Option<CallSite>,
        has_instance: Option<bool>,
    ) -> Type {
        self.failed_value_site = site.map(|s| s.arguments);
        if has_instance == Some(true) {
            self.code.op(0x57, -1);
        }
        let result = match context {
            CallContext::Target(ty)
            | CallContext::ReferenceResult(ty)
            | CallContext::Cast(ty, _) => ty.clone(),
            CallContext::Discard => Type::Void,
            _ => fallback.clone(),
        };
        if result != Type::Void {
            self.code.default_value(&result);
        }
        result
    }
    fn source_call(&self, site: Option<usize>, call: &calls::SelectedCall<'_, '_>, result: &Type) {
        if let Some(calls) = &self.classes.this_escape
            && self.pool.emitting
            && !self.probing_types
            && let Some(site) = site
        {
            calls
                .borrow_mut()
                .record(self.class, site, false, call.method.owner, call.method);
        }
        if let Some(output) = &self.classes.source_output
            && self.pool.emitting
            && !self.probing_types
            && let Some(site) = site
            && !call.expand
            && call.unchecked.is_none()
        {
            let method = call.method;
            output
                .calls
                .borrow_mut()
                .entry(self.class.name.clone())
                .or_default()
                .insert(
                    site,
                    crate::output::source::Invocation {
                        owner: method.qualifier.name.clone(),
                        params: method.params.iter().map(Type::erased).collect(),
                        result: result.clone(),
                        erased: method.ret.erased(),
                        static_member: method.flags & STATIC != 0,
                    },
                );
        }
    }

    fn target_call(
        &mut self,
        receiver: Option<&Expr>,
        name: &str,
        args: &[Expr],
        types: Option<&InvocationTypes>,
        site: Option<CallSite>,
        context: CallContext,
    ) -> Result<Type> {
        if let (
            Some(Expr::TemplateProcessor {
                receiver: processor,
                bare_name: true,
            }),
            [Expr::TemplateLiteral(fragments, values)],
        ) = (receiver, args)
            && self.is_implicit_str(processor)?
        {
            return self.str_template(fragments, values, site.map_or(0, |s| s.arguments));
        }
        let positions = site.and_then(|s| {
            let source = self.class.source.as_ref()?;
            source.call_argument_sites(s.arguments).map(|p| &**p)
        });
        let frames = self.access_frames.len();
        let leak = self.super_leak;
        let result = self.with_argument_positions((positions, site.map(|s| s.arguments)), |this| {
            this.attribution_at(site.map(|s| s.arguments), |ctx| {
                ctx.resolve_target_call(receiver, name, args, types, site, context)
            })
        });
        self.super_leak = leak;
        while self.access_frames.len() > frames {
            self.number_receiver_accesses();
        }
        result.and_then(|ty| self.missing_value(ty, site.map(|s| s.arguments)))
    }
    /// Makes argument positions available for diagnostics during call resolution.
    fn with_argument_positions<T>(
        &mut self,
        (positions, paren): (Option<&[usize]>, Option<usize>),
        resolve: impl FnOnce(&mut Self) -> T,
    ) -> T {
        let start = self.argument_positions.len();
        self.argument_frames.push(start);
        self.argument_positions
            .extend_from_slice(positions.unwrap_or_default());
        self.call_parens.push(paren);
        let result = resolve(self);
        self.argument_positions.truncate(start);
        self.argument_frames.pop();
        self.call_parens.pop();
        result
    }
    /// Argument positions for the call currently being resolved.
    fn call_positions(&self) -> &[usize] {
        let start = self.argument_frames.last().copied();
        &self.argument_positions[start.unwrap_or(self.argument_positions.len())..]
    }
    fn argument_position(&self, index: usize) -> Option<usize> {
        self.call_positions().get(index).copied()
    }
    fn resolve_target_call(
        &mut self,
        receiver: Option<&Expr>,
        name: &str,
        args: &[Expr],
        types: Option<&InvocationTypes>,
        site: Option<CallSite>,
        context: CallContext,
    ) -> Result<Type> {
        let access_frames = self.access_frames.len();
        let own_result = std::mem::take(&mut self.own_result);
        if types.is_none()
            && let Some(Expr::Field(base, field, _)) = receiver
            && matches!(base.as_ref(), Expr::Name(n, _) if n == "System" && !self.bound_name(n)?)
            && field == "out"
            && name == "println"
            && self.classes.find("java/lang/System")?.is_none()
            && self.type_name("System")? == "java/lang/System"
        {
            let [arg] = args else {
                return Err("println expects one argument".into());
            };
            let out = self
                .pool
                .field("java/lang/System", "out", "Ljava/io/PrintStream;");
            self.code.indexed(0xb2, out, 1);
            let ty = if arg.branches_on_stack() {
                self.code.hold_below(vec![Held::Value(Type::Object(
                    "java/io/PrintStream".into(),
                ))])?;
                let result = self.expr(arg);
                self.code.release(1);
                result?
            } else {
                self.expr(arg)?
            };
            let descriptor = match &ty {
                Type::Char => "(C)V",
                Type::Byte | Type::Short | Type::Int => "(I)V",
                Type::Float => "(F)V",
                Type::Double => "(D)V",
                Type::Long => "(J)V",
                Type::Boolean => "(Z)V",
                Type::Object(s) if s == "java/lang/String" => "(Ljava/lang/String;)V",
                _ => return Err("unsupported println argument type".into()),
            };
            let println = self
                .pool
                .method("java/io/PrintStream", "println", descriptor);
            self.code.indexed(0xb6, println, -1 - ty.width());
            return Ok(Type::Void);
        }
        let super_target = match receiver {
            Some(Expr::Super(qualifier, offset)) => {
                Some(self.super_receiver(qualifier.as_deref(), *offset, args)?)
            }
            _ => None,
        };
        if super_target.is_some_and(|target| target.state == super_access::SuperState::Unresolved) {
            return Ok(self.failed_call_value(context, &Type::Null, site, None));
        }
        let diagnose_lookup = self.diagnostics.is_some()
            || types.is_some() && self.pool.emitting && !self.probing_types;
        let super_call = super_target.is_some();
        let mut inaccessible_array = false;
        let mut receiver_type = None;
        let mut imported = None;
        let (owner, has_instance) = match receiver {
            Some(_) if let Some(target) = super_target => {
                receiver_type = Some(self.load_super_receiver(target)?);
                (target.owner, Some(true))
            }
            None => {
                if let Some(scope) = self.lexical_method_owner(name)? {
                    receiver_type = Some(self.lexical_instance_type(scope)?);
                    (scope, None)
                } else {
                    let mut methods = self.imported_methods(name, Some(args.len()))?;
                    if methods.is_empty() && diagnose_lookup {
                        methods = self.imported_methods(name, None)?;
                    }
                    let owner = methods.first().map_or(self.class, |m| m.qualifier);
                    imported = Some(methods);
                    (owner, Some(false))
                }
            }
            Some(expr) => match {
                // javac attributes the arguments first: a `T.super.f` among them reaches the
                // receiver.
                let outer = self.super_leak;
                self.super_leak = outer || args.iter().any(|arg| self.selects_default_super(arg));
                let qualifier = self.receiver_qualifier(expr);
                self.super_leak = outer;
                qualifier?
            } {
                Qualifier::Class(owner) => {
                    receiver_type = expr.qualifier_variable().cloned();
                    (owner, Some(false))
                }
                Qualifier::Missing(offset, kind) => {
                    self.unresolved_call_receiver(BodyDiagnostic { offset, kind }, args)?;
                    return Ok(self.failed_call_value(context, &Type::Null, site, None));
                }
                Qualifier::Value(ty) => {
                    if let Some(site) = site
                        && self.none_receiver(expr)
                    {
                        self.unresolved_call_receiver(
                            BodyDiagnostic {
                                offset: site.selector,
                                kind: none_dereference(),
                            },
                            args,
                        )?;
                        self.code.op(0x57, -1);
                        return Ok(self.failed_call_value(context, &Type::Null, Some(site), None));
                    }
                    if self.discard_missing_receiver(expr, &ty)? {
                        self.diagnose_argument_expressions(args, false);
                        return Ok(self.failed_call_value(context, &Type::Null, site, None));
                    }
                    if (ty == Type::Null || !ty.reference())
                        && let Some(site) = site
                    {
                        self.unresolved_call_receiver(
                            BodyDiagnostic {
                                offset: site.selector,
                                kind: BodyError::Dereference(ty.clone()),
                            },
                            args,
                        )?;
                        if ty.width() > 0 {
                            self.code
                                .op(if ty.width() == 2 { 0x58 } else { 0x57 }, -ty.width());
                        }
                        return Ok(self.failed_call_value(context, &Type::Null, Some(site), None));
                    }
                    let ty = generics::capture_receiver(self.classes, ty, expr);
                    let owner = if matches!(ty.member_lookup_bound(), Type::Array(_)) {
                        inaccessible_array = self.inaccessible_receiver_class(&ty)?.is_some();
                        if name == "clone" && args.is_empty() {
                            if inaccessible_array && let Some(site) = site {
                                self.case_error(site.selector, BodyError::Invocation(
                                    "compiler.err.not.def.access.class.intf.cant.access: clone(), Array".into()
                                ))?;
                                return Ok(self.failed_call_value(
                                    context,
                                    &Type::Null,
                                    Some(site),
                                    Some(true),
                                ));
                            }
                            if let Some(types) = types {
                                for arg in &types.args {
                                    check_type(arg, self.classes)?;
                                }
                                self.code.annotate_instruction(
                                    &types.annotations,
                                    self.pool,
                                    AnnotationScope::new(self.class, self.method.flags),
                                    self.classes,
                                )?;
                            }
                            // TransTypes casts the erased `Object` result to the array type
                            // only where the target needs it.
                            let result = self.code.clone_array(ty, self.pool);
                            if matches!(context, CallContext::Discard) {
                                return Ok(Type::Object("java/lang/Object".into()));
                            }
                            if matches!(result, Type::Array(_)) {
                                let object = Type::Object("java/lang/Object".into());
                                self.read_cast(&result, &object, site.map(|s| s.arguments))?;
                            }
                            return Ok(result);
                        }
                        self.classes.get("java/lang/Object")?
                    } else {
                        self.object(ty.clone())?
                    };
                    receiver_type = Some(ty);
                    (owner, Some(true))
                }
            },
        };
        let inaccessible = inaccessible_array
            || receiver.is_some() && !super_call && !self.type_accessible(owner)?;
        // javac gave a variable declared here with an inaccessible type its error type.
        if inaccessible
            && !inaccessible_array
            && let Some(Expr::Name(name, _)) = receiver
            && match self.locals.iter().rposition(|(n, _)| n == name) {
                Some(index) => self.erroneous_locals.contains(&index),
                None => self
                    .class
                    .fields
                    .iter()
                    .any(|f| f.name == *name && f.offset.is_some()),
            }
        {
            self.diagnose_argument_expressions(args, false);
            return Ok(self.failed_call_value(context, &Type::Null, site, has_instance));
        }
        if inaccessible && has_instance != Some(true) {
            return Err(format!("inaccessible receiver type '{}'", owner.name));
        }
        let mut candidates = match imported {
            Some(methods) => methods,
            None if let Some(target) = super_target => {
                let mut methods =
                    self.lookup_super_methods(target, receiver_type.as_ref(), name, args.len())?;
                if methods.is_empty() && diagnose_lookup {
                    methods = self.lookup_class_methods_from(
                        Some(target.host),
                        owner,
                        receiver_type.as_ref(),
                        name,
                        None,
                    )?;
                }

                methods
            }
            None => {
                let methods = match self.call_candidates(
                    owner,
                    receiver_type.as_ref(),
                    name,
                    Some(args.len()),
                    calls::MethodAccess::Invocation,
                ) {
                    Ok(methods) => methods,
                    Err(crate::classpath::HierarchyError::Missing(missing, interface))
                        if let Some(site) = site
                            && self.pool.emitting
                            && !self.probing_types =>
                    {
                        self.classes.recover_supertype(&missing, interface);
                        self.attribution_error(site.selector, BodyError::MissingClassFile(missing));
                        return Ok(self.failed_call_value(
                            context,
                            &Type::Null,
                            Some(site),
                            has_instance,
                        ));
                    }
                    Err(error) => return Err(error.into()),
                };
                if methods.is_empty() && diagnose_lookup {
                    self.lookup_candidates(owner, receiver_type.as_ref(), name, None)?
                } else {
                    methods
                }
            }
        };
        if inaccessible && candidates.is_empty() {
            // Private methods are ineligible, but javac reports the type before the method.
            let mut declared = owner.methods.iter().filter(|m| m.name == name);
            if let (Some(site), Some(method), None) = (site, declared.next(), declared.next())
                && method.params.len() == args.len()
            {
                self.inaccessible_method(method, owner, name, site)?;
                return Ok(self.failed_call_value(context, &Type::Null, Some(site), has_instance));
            }
        }
        let missing_access = candidates.is_empty()
            && !super_call
            && (self.diagnostics.is_some()
                || site.is_some() && self.pool.emitting && !self.probing_types);
        if missing_access {
            candidates = self.inaccessible_call_candidates(owner, receiver_type.as_ref(), name)?;
        }
        if candidates.is_empty() {
            if let Some(site) = site
                && (self.diagnostics.is_some() || self.pool.emitting && !self.probing_types)
                && self.missing_call(
                    (owner, receiver_type.as_ref()),
                    receiver,
                    name,
                    args,
                    types,
                    site,
                )?
            {
                return Ok(self.failed_call_value(context, &Type::Null, Some(site), has_instance));
            }
            return Err(format!(
                "no method '{}.{name}' with {} supported parameters",
                owner.name,
                args.len()
            ));
        }
        if has_instance == Some(true)
            && matches!(
                owner.name.as_str(),
                "java/lang/invoke/MethodHandle" | "java/lang/invoke/VarHandle"
            )
            && let [method] = candidates.as_slice()
            && method.flags & (NATIVE | VARARGS) == NATIVE | VARARGS
        {
            if let Some(types) = types {
                for arg in &types.args {
                    check_type(arg, self.classes)?;
                }
            }
            return self.polymorphic_call(method, args, site, types, context);
        }
        let selection_receiver = match receiver {
            None | Some(Expr::This(_) | Expr::Super(..) | Expr::EnclosingThis(..)) => {
                calls::ReceiverType::Lexical(receiver_type.as_ref())
            }
            _ => calls::ReceiverType::Explicit(receiver_type.as_ref()),
        };
        if missing_access
            && candidates.len() > 1
            && self.report_inapplicable(
                owner,
                selection_receiver,
                calls::RejectedCandidates::Inaccessible(&candidates),
                args,
                None,
                site.map(|s| s.selector),
            )?
        {
            return Ok(self.failed_call_value(context, &Type::Null, site, has_instance));
        }
        self.prune_overloads(&mut candidates, args);
        if let Some(types) = types {
            for arg in &types.args {
                check_type(arg, self.classes)?;
            }
            let rejected = candidates
                .extract_if(.., |m| {
                    !m.fixed_parameters
                        && generics::explicit_arguments(
                            self.classes,
                            receiver_type.as_ref(),
                            m,
                            &types.args,
                        )
                        .is_err()
                })
                .last();
            if let Some(rejected) = rejected.filter(|_| candidates.is_empty()) {
                if self.report_inapplicable(
                    owner,
                    selection_receiver,
                    calls::RejectedCandidates::Explicit(
                        std::slice::from_ref(&rejected),
                        &types.args,
                    ),
                    args,
                    None,
                    site.map(|s| s.selector),
                )? {
                    return Ok(self.failed_call_value(context, &Type::Null, site, has_instance));
                }
                return Err(format!(
                    "no overload of {name} accepts these explicit type arguments"
                ));
            }
        } else {
            if let CallContext::Target(target) = context {
                for candidate in candidates.iter_mut().filter(|m| !m.fixed_parameters) {
                    candidate.inference_target = Some(target.clone());
                }
            }
        }
        let scope = self.locals.len();
        let mut saved = SavedCallArguments::default();
        let mut branch_selected = None;
        let mut stacked_receiver = None;
        let mut preloaded_this = false;
        let input_args = args;
        let args = if !matches!(context, CallContext::Evidence) && args.iter().any(Expr::branches) {
            let Some(parameter_types) = self.branch_parameters(
                owner,
                selection_receiver,
                &mut candidates,
                args,
                (site.map(|s| s.selector), site.map(|s| s.last.into())),
                types.map(|t| t.args.as_slice()),
                match context {
                    CallContext::Target(target) => Some(target),
                    _ => None,
                },
            )?
            else {
                return Ok(self.failed_call_value(
                    context,
                    &candidates[0].result,
                    site,
                    has_instance,
                ));
            };
            let storage = if !args.iter().any(Expr::contains_switch) {
                ArgumentStorage::Buffers
            } else if parameter_types.expand {
                ArgumentStorage::Locals
            } else {
                ArgumentStorage::Held
            };
            let held = self.code.held_count();
            let receiver = if has_instance == Some(true) {
                let ty = super_target
                    .map(|target| Type::Object(target.host.name.clone()))
                    .or_else(|| receiver_type.clone())
                    .unwrap_or_else(|| Type::Object(self.class.name.clone()));
                match storage {
                    ArgumentStorage::Buffers => {
                        stacked_receiver = Some(ty);
                        None
                    }
                    ArgumentStorage::Held => {
                        self.code.hold_value(&ty);
                        None
                    }
                    ArgumentStorage::Locals => {
                        let slot = self.declare(&format!("<call-receiver:{scope}>"), &ty)?;
                        self.code.store(slot, &ty)?;
                        Some((slot, ty))
                    }
                }
            } else {
                // javac loads the implicit receiver before the arguments.
                let candidate = &candidates[parameter_types.selected.unwrap_or(0)];
                if storage == ArgumentStorage::Held
                    && has_instance.is_none()
                    && candidate.flags & STATIC == 0
                {
                    let qualifier = candidate.qualifier;
                    if self.try_load_lexical_this(qualifier, site.map(|s| s.selector))? {
                        self.code.hold_value(&Type::Object(qualifier.name.clone()));
                        preloaded_this = true;
                    }
                }
                None
            };
            saved = self.save_call_arguments(args, &parameter_types, storage)?;
            self.code.release(self.code.held_count() - held);
            branch_selected = parameter_types.selected.filter(|_| infer::jls());
            if let Some((slot, ty)) = receiver {
                self.code.load(slot, &ty)?;
            }
            saved.names.as_slice()
        } else {
            args
        };
        // The overload chosen for the branch arguments is the one their values were typed for.
        let selectable = match branch_selected {
            Some(index) => &mut candidates[index..=index],
            None => &mut candidates[..],
        };
        let Some(call) = self.select(
            owner,
            selection_receiver,
            selectable,
            args,
            context,
            site.map(|s| s.selector),
            calls::ArgumentCheck::Invocation {
                originals: Some(input_args),
                unchecked: saved.unchecked,
                explicit: types.map(|t| t.args.as_slice()),
            },
        )?
        else {
            self.truncate_locals(scope);
            return Ok(self.failed_call_value(context, &candidates[0].result, site, has_instance));
        };
        if self.classes.compiler_level >= 22
            && !call.method.fixed_parameters
            && call.method.generic()
            && input_args
                .iter()
                .any(|arg| matches!(arg, Expr::Call(_, _, _, None, _)))
            && let Some(site) = site
            && let Some(reason) = infer::nested_capture_error(
                self,
                call.method,
                receiver_type.as_ref(),
                input_args,
                match context {
                    CallContext::Target(ty) => Some(ty),
                    _ => None,
                },
            )
        {
            self.case_error(site.arguments, BodyError::Inference(reason, String::new()))?;
            self.truncate_locals(scope);
            return Ok(self.failed_call_value(
                context,
                &call.method.result,
                Some(site),
                has_instance,
            ));
        }
        let private_on_bound = call.method.flags & PRIVATE != 0
            && matches!(receiver_type, Some(Type::Variable(..) | Type::Capture(_)));
        if (missing_access || private_on_bound)
            && let Some(site) = site
        {
            let mut kind = self.method_access_diagnostic(&call.method);
            // javac's isAccessible(env, site) fails for a captured site. A qualifying field
            // is not captured.
            if let (
                Some(Type::Capture(_)),
                Some(Expr::Call(..)),
                BodyError::InaccessibleMember(name, owner, _),
            ) = (&receiver_type, receiver, &kind)
            {
                kind = BodyError::InaccessibleEnclosingType(name.clone(), owner.clone());
            }
            self.recover_access_error(site.selector, kind)?;
        }
        if inaccessible {
            // javac's `AccessError` when the method matches but the receiver type is inaccessible
            // here.
            let overloads =
                self.lookup_class_methods_from(None, owner, receiver_type.as_ref(), name, None)?;
            let Some(site) = site.filter(|_| overloads.len() == 1) else {
                return Err(format!("inaccessible receiver type '{}'", owner.name));
            };
            let method = &call.method;
            self.inaccessible_method(method, method.owner, name, site)?;
            self.truncate_locals(scope);
            let result = method.result.clone();
            return Ok(self.failed_call_value(context, &result, Some(site), has_instance));
        }
        let invalid_arguments = call.errors.invalid_value() || saved.errors.invalid_value();
        if call.check_varargs_access(self, site.map(|s| s.arguments), None, &saved.types)?
            && (!invalid_arguments || call.recovered_names())
            && self.pool.emitting
            && let Some(site) = site
        {
            let positions = self.call_positions();
            call.report_warnings(self.classes, site.arguments, site.end, positions);
            call.warn_identity(self, types, positions);
            call.warn_unsafe_varargs(self, args, positions);
        }
        let method = call.method;
        if method.owner.source.is_none()
            && let Some(site) = site
        {
            if let Some(name) = self.classes.bad_member_owner(owner)? {
                self.case_error(site.selector, BodyError::BadClass(name))?;
            } else if let Some(name) = method.bad_signature(self.classes)? {
                self.case_error(site.arguments, BodyError::BadClass(name))?;
            }
        }
        if self.classes.lint_try
            && self.pool.emitting
            && method.name == "close"
            && method.params.is_empty()
            && let Some(site) = site
            && let Some(Expr::Name(name, _) | Expr::ScopedName(name, ..)) = receiver
            && self.is_resource_variable(name)?
        {
            self.classes
                .warnings
                .borrow_mut()
                .push(crate::lint::Warning {
                    offset: site.selector,
                    kind: crate::lint::WarningKind::ExplicitClose,
                });
        }
        if has_instance == Some(true) && method.flags & STATIC != 0 {
            self.warn_static_by_expression(method.owner, "method", site.map(|s| s.selector));
        }
        if self.pool.emitting {
            if let Some(scope) = self.serial_access {
                scope.method(
                    self.classes,
                    method.owner,
                    method,
                    site.map(|s| s.selector),
                    self.diagnostics.is_some(),
                );
            }
            // javac's `visitApply` attributes the arguments before the qualifier.
            if let Some(site) = site
                && let Some(first) = receiver.and_then(Expr::leftmost_name)
            {
                for warning in self.classes.warnings.borrow_mut().iter_mut() {
                    if let crate::lint::WarningKind::Deprecated(usage) = &mut warning.kind
                        && usage.order.is_none()
                        && (first..site.selector).contains(&warning.offset)
                    {
                        usage.order = Some((site.end, 0, warning.offset));
                    }
                }
            }
            crate::lint::api::method(
                self.classes,
                self.class,
                method.owner,
                method,
                site.map(|s| s.selector),
                site.map(|s| s.end),
            );
        }
        let owner = method.qualifier;
        let result = if method.name == "getClass"
            && method.owner.name == "java/lang/Object"
            && let Some(actual) = &receiver_type
        {
            actual.runtime_class_type()
        } else if let Some((result, _)) = &call.unchecked {
            result.clone()
        } else {
            method.result.clone().read_type()
        };
        self.source_call(site.map(|s| s.selector), &call, &result);
        let is_static = method.flags & STATIC != 0;
        let argument_errors = if saved.names.is_empty() {
            &call.errors
        } else {
            &saved.errors
        };
        match (has_instance, is_static) {
            (Some(false) | None, false) => {
                if !preloaded_this
                    && (has_instance == Some(false)
                        || !self.try_load_lexical_this(owner, site.map(|s| s.selector))?)
                {
                    if has_instance.is_some() || !argument_errors.erroneous {
                        let early = has_instance.is_none() && self.uninitialized_receiver(owner)?;
                        let symbol =
                            || crate::diagnostics::method_symbol(self.classes, method, name);
                        let error = match (
                            early,
                            self.classes.compiler_level,
                            self.class.name == owner.name,
                        ) {
                            (false, _, _) => BodyError::NonStaticMethod(symbol()),
                            (true, ..=21, _) => BodyError::BeforeConstructor("this".into()),
                            (true, _, true) => BodyError::BeforeConstructor(symbol()),
                            (true, _, false) => {
                                BodyError::NoEnclosingInstance(method.owner.name.clone())
                            }
                        };
                        let site = site.ok_or_else(|| error.plain_message(self.classes))?;
                        if matches!(error, BodyError::NoEnclosingInstance(_)) {
                            if self.pool.emitting && !self.probing_types {
                                let mut errors = self.classes.lower_errors.borrow_mut();
                                if !errors.iter().any(|e| e.offset == site.selector) {
                                    errors.push(BodyDiagnostic {
                                        offset: site.selector,
                                        kind: error,
                                    });
                                }
                            }
                        } else {
                            argument_errors.report_receiver(self, site.selector, error)?;
                        }
                    }
                    self.code.op(0x01, 1);
                }
            }
            (Some(true), true) => {
                if owner.flags & INTERFACE != 0 {
                    let selected = receiver_type
                        .as_ref()
                        .map(|ty| generics::as_super(self.classes, ty, &owner.name))
                        .transpose()?
                        .flatten()
                        .unwrap_or_else(|| Type::Object(owner.name.clone()));
                    let message = format!(
                        "compiler.err.illegal.static.intf.meth.call: {}",
                        crate::diagnostics::TypePrinter::new(self.classes).print(&selected)
                    );
                    match site {
                        Some(site) => {
                            self.case_error(site.arguments, BodyError::Invocation(message))?
                        }
                        None => return Err(message),
                    }
                }
                // javac's Gen loads no `super` for a static method.
                let unloaded =
                    super_target.is_some_and(|t| t.site.is_none()) && self.code.retract_push(0x2a);
                if !unloaded {
                    self.code.op(0x57, -1);
                }
            }
            (Some(true), false) => {
                if let Some(ty) = &receiver_type {
                    let offset = receiver
                        .and_then(Expr::member_offset)
                        .or(site.map(|s| s.selector));
                    self.cast_intersection_receiver(ty, owner, offset)?;
                }
            }
            _ => {}
        }
        if let Some(target) = super_target
            && (self.classes.compiler_level >= 25
                || method.flags & ABSTRACT != 0
                || !invalid_arguments)
            && let Some(message) = self.check_super_method(target, method, args.len())?
        {
            let site = site.ok_or_else(|| message.clone())?;
            let error = BodyError::Invocation(message);
            if method.flags & ABSTRACT != 0 {
                argument_errors.report_receiver(self, site.selector, error)?;
            } else if invalid_arguments {
                argument_errors.report_receiver(self, site.arguments, error)?;
            } else {
                self.case_error(site.arguments, error)?;
            }
        }
        if invalid_arguments {
            self.truncate_locals(scope);
            return Ok(self.failed_call_value(context, &Type::Null, site, Some(!is_static)));
        }
        let below = match (has_instance, is_static) {
            (_, true) => vec![],
            (Some(true), false) => stacked_receiver.into_iter().map(Held::Value).collect(),
            _ => vec![Held::Value(Type::Object(owner.name.clone()))],
        };
        let mut call = call;
        call.stack_arguments(std::mem::take(&mut saved.code), below);
        call.emit_arguments(self, site.map(|s| s.arguments), site.map(|s| s.last.into()))?;
        self.truncate_locals(scope);
        let binary_owner = method.binary_owner();
        let interface = binary_owner.flags & INTERFACE != 0;
        let bridge = if let Some(target) = super_target
            && target.bridged(self.class)
            && !self.private_access_needed(method)
        {
            Some(self.super_call_index(target, method, site.map(|s| s.selector)))
        } else {
            (method.access_from.name != self.class.name).then(|| {
                while self.access_frames.len() > access_frames {
                    self.number_receiver_accesses();
                }
                self.protected_call_index(method, site.map(|s| s.selector))
            })
        };
        let index = if let Some(index) = bridge {
            index
        } else if interface {
            self.pool
                .interface_method(&binary_owner.name, name, &method.descriptor())
        } else {
            self.pool
                .method(&binary_owner.name, name, &method.descriptor())
        };
        if let Some(types) = types {
            self.code.annotate_instruction(
                &types.annotations,
                self.pool,
                AnnotationScope::new(self.class, self.method.flags),
                self.classes,
            )?;
        }
        // Like javac's `visitApply`, assign the line of the opening `(` immediately before invoke.
        self.source_line(site.map(|s| s.arguments));
        let delta = method.ret.width() - method.parameter_slots() - i32::from(!is_static);
        let special = super_call || self.classes.target_level < 11 && method.flags & PRIVATE != 0;
        if interface && !is_static && !special && bridge.is_none() {
            self.code
                .invoke_interface(index, method.parameter_slots() as usize, delta)?;
        } else {
            self.code.indexed(
                if is_static || bridge.is_some() {
                    0xb8
                } else if special {
                    0xb7
                } else {
                    0xb6
                },
                index,
                delta,
            );
        }
        if result.descriptor() != method.ret.descriptor() {
            if matches!(context, CallContext::Discard) && !own_result {
                return Ok(method.ret.erased());
            }
            if let CallContext::Cast(target, operand) = context
                && !own_result
                && result.reference()
                && target.reference()
            {
                operand.erased.set(Some(method.ret.erased()));
                return Ok(result);
            }
            // Like javac, a generic result is cast to what its context expects
            // rather than to the type inferred for it.
            if let CallContext::Target(target) = context
                && !own_result
                && target.reference()
                && result.reference()
                && !matches!(
                    target,
                    Type::Variable(..) | Type::Capture(_) | Type::Intersection(_)
                )
                && target.erased().descriptor() != result.erased().descriptor()
                && assignable(self.classes, &result, target)?
            {
                if !assignable(self.classes, &method.ret.erased(), &target.erased())? {
                    self.read_cast(target, &method.ret, site.map(|s| s.arguments))?;
                }
                return Ok(target.clone());
            }
            self.read_cast(&result, &method.ret, site.map(|s| s.arguments))?;
        }
        Ok(result)
    }
    /// Like javac's `TransTypes.coerce` between erased types, cast only if `from` is not a subtype.
    /// Otherwise use normal conversion.
    fn coerce(&mut self, from: &Type, to: &Type) -> Result<()> {
        if from.reference() && to.reference() {
            if !self.needless_checkcast(from, to)? {
                self.checkcast(&to.erased())?;
            }
            Ok(())
        } else {
            self.convert(from, to)
        }
    }
    /// Like javac, skip checkcast when the static type is already a subtype.
    fn needless_checkcast(&self, from: &Type, to: &Type) -> Result<bool> {
        let (from, to) = (from.erased(), to.erased());
        // javac's `Types.asSuper` answers any type for Object.
        Ok(from == to
            || match (&from, &to) {
                (_, Type::Object(to)) if to == "java/lang/Object" => true,
                (Type::Object(from), Type::Object(to)) => self.classes.is_subtype(from, to)?,
                (Type::Array(_), Type::Object(to)) => {
                    matches!(to.as_ref(), "java/io/Serializable" | "java/lang/Cloneable")
                }
                _ => false,
            })
    }

    /// Intersection cast as in javac's `TransTypes`. Cast to each component after the first that
    /// the consumer (`target`) does not expect as an inner cast, then to the first (the
    /// intersection's erasure).
    fn intersection_casts(
        &mut self,
        from: &Type,
        bounds: &[Type],
        target: Option<&Type>,
    ) -> Result<()> {
        let head = bounds[0].erased();
        let mut current = from.erased();
        for bound in bounds
            .iter()
            .map(Type::erased)
            .filter(|b| *b != head && Some(b) != target)
        {
            if current != Type::Null && !self.needless_checkcast(&current, &bound)? {
                self.checkcast(&bound)?;
                current = bound;
            }
        }
        if !self.needless_checkcast(&current, &head)? {
            self.checkcast(&head)?;
        }
        Ok(())
    }
    fn checkcast(&mut self, ty: &Type) -> Result<()> {
        let name = ty.class_name().ok_or("expected reference cast")?;
        self.code.indexed(0xc0, self.pool.class(&name), 0);
        Ok(())
    }
    fn allocation_arguments<'m>(
        &mut self,
        binary: &str,
        owner: &'a Class,
        receiver: Option<&Type>,
        candidates: &'m mut [calls::Candidate<'a>],
        allocation_args: &InvocationArgs,
        outer: AllocationOuter,
    ) -> Result<Option<(&'m calls::Candidate<'a>, Vec<Type>)>> {
        let positions = Some(&*allocation_args.positions);
        self.with_argument_positions((positions, None), |this| {
            this.resolve_allocation_arguments(
                binary,
                owner,
                receiver,
                candidates,
                allocation_args,
                outer,
            )
        })
    }
    fn resolve_allocation_arguments<'m>(
        &mut self,
        binary: &str,
        owner: &'a Class,
        receiver: Option<&Type>,
        candidates: &'m mut [calls::Candidate<'a>],
        allocation_args: &InvocationArgs,
        outer: AllocationOuter,
    ) -> Result<Option<(&'m calls::Candidate<'a>, Vec<Type>)>> {
        let args = allocation_args.values.as_slice();
        let call_receiver =
            calls::ReceiverType::allocation(receiver, allocation_args.diamond.is_some());
        let last = calls::VarargsSite {
            offset: allocation_args.last,
            order: match outer {
                AllocationOuter::Anonymous { body_end, .. } => body_end,
                _ => allocation_args.last,
            },
        };
        let scope = self.locals.len();
        let allocation = self.code.position();
        self.code.indexed(0xbb, self.pool.class(binary), 1);
        let mut saved = SavedCallArguments::default();
        let args = if args.iter().any(Expr::branches) {
            let Some(params) = self.branch_parameters(
                owner,
                call_receiver,
                candidates,
                args,
                (Some(allocation_args.offset), Some(last)),
                None,
                None,
            )?
            else {
                self.code.op(0x57, -1);
                self.code.op(0x01, 1);
                return Ok(None);
            };
            let stacked = !args.iter().any(Expr::contains_switch);
            if stacked {
                saved = self.save_call_arguments(args, &params, ArgumentStorage::Buffers)?;
            } else {
                let ty = Type::Object(binary.into());
                let slot = self.declare(&format!("<new:{scope}>"), &ty)?;
                self.code.store(slot, &ty)?;
                saved = self.save_call_arguments(args, &params, ArgumentStorage::Locals)?;
                self.code.load(slot, &ty)?;
                self.code
                    .mark_uninitialized_local(self.frame_index(scope), allocation);
            }
            saved.names.as_slice()
        } else {
            args
        };
        self.code.op(0x59, 1);
        let mut below = vec![Held::Uninitialized(allocation); 2];
        let pushed_outer = match outer {
            AllocationOuter::Qualified(code, ty) => {
                self.append_qualifier(code, &below)?;
                below.push(Held::value(&ty));
                1
            }
            AllocationOuter::Anonymous {
                enclosing,
                qualifier,
                ..
            } => {
                let anonymous = self.classes.get(binary)?;
                if enclosing {
                    self.load_anonymous_outer(anonymous, allocation_args.offset)?;
                    let scope = self
                        .enclosing_instance(anonymous)?
                        .ok_or("missing enclosing instance")?;
                    below.push(Held::Value(Type::Object(scope.name.clone())));
                }
                let qualified = qualifier.is_some();
                if let Some((code, ty)) = qualifier {
                    self.append_qualifier(code, &below)?;
                    below.push(Held::value(&ty));
                }
                u8::from(enclosing) + u8::from(qualified)
            }
            AllocationOuter::Enclosing if owner.outer_instance().is_some() => {
                self.load_enclosing_instance_at(owner, Some(allocation_args.offset))?;
                let scope = match self.enclosing_instance(owner)? {
                    Some(scope) => scope.name.clone(),
                    None => owner.outer_instance().unwrap_or_default().to_owned(),
                };
                below.push(Held::Value(Type::Object(scope)));
                1
            }
            AllocationOuter::Enclosing => 0,
        };
        let Some(mut call) = self.attribution_at(Some(allocation_args.offset), |ctx| {
            ctx.select(
                owner,
                call_receiver,
                candidates,
                args,
                CallContext::Infer,
                Some(allocation_args.offset),
                calls::ArgumentCheck::Invocation {
                    originals: Some(&allocation_args.values),
                    unchecked: saved.unchecked,
                    explicit: None,
                },
            )
        })?
        else {
            self.truncate_locals(scope);
            for _ in 0..pushed_outer {
                self.code.op(0x57, -1);
            }
            self.code.op(0x58, -2);
            self.code.op(0x01, 1);
            return Ok(None);
        };
        self.source_call(Some(allocation_args.offset), &call, &Type::Void);
        let method = call.method;
        if self.pool.emitting {
            crate::lint::api::constructor(
                self.classes,
                self.class,
                owner,
                method,
                Some(allocation_args.offset),
                allocation_args.diamond.is_some(),
            );
        }
        call.check_varargs_access(
            self,
            Some(allocation_args.offset),
            allocation_args.diamond,
            &saved.types,
        )?;
        // javac reports anonymous classes and raw enclosing instances differently.
        let raw_outer = matches!(receiver, Some(Type::Member(outer, _))
            if matches!(**outer, Type::Object(_)) && self.classes.get(&outer.class_name().unwrap_or_default()).is_ok_and(|c| c.signature.as_deref().is_some_and(|s| s.starts_with('<'))));
        if self.pool.emitting
            && binary == owner.name
            && !raw_outer
            && (call.recovered_names()
                || !call.errors.invalid_value() && !saved.errors.invalid_value())
        {
            method.report_raw_call_at(
                self.classes,
                allocation_args.offset,
                if call.recovered_names() {
                    allocation_args.end
                } else {
                    allocation_args.offset
                },
            );
            // A diamond checks its arguments against the uninstantiated formals.
            let positions = match allocation_args.diamond {
                Some(_) if !call.recovered_names() => &[][..],
                _ => &allocation_args.positions[..],
            };
            call.report_unchecked(
                self.classes,
                allocation_args.offset,
                allocation_args.end,
                positions,
            );
            call.warn_varargs_creation(self.classes, allocation_args.offset, allocation_args.end);
        } else if self.pool.emitting
            && binary != owner.name
            && !raw_outer
            && allocation_args.diamond.is_none()
            && (matches!(receiver, Some(Type::Parameterized(..) | Type::Member(..)))
                || !owner
                    .signature
                    .as_deref()
                    .is_some_and(|s| s.starts_with('<')))
            && !call.errors.invalid_value()
            && !saved.errors.invalid_value()
        {
            // javac checks the anonymous class's constructor, which takes the superclass
            // constructor's parameters.
            let start = self.classes.warnings.borrow().len();
            call.report_unchecked(
                self.classes,
                allocation_args.offset,
                allocation_args.end,
                &allocation_args.positions,
            );
            call.warn_varargs_creation(self.classes, allocation_args.offset, allocation_args.end);
            for warning in &mut self.classes.warnings.borrow_mut()[start..] {
                if let crate::lint::WarningKind::UncheckedCall { owner, kind, .. } =
                    &mut warning.kind
                {
                    binary.clone_into(owner);
                    *kind = "class";
                }
            }
        }
        call.warn_identity(
            self,
            allocation_args.constructor_types.as_deref(),
            &allocation_args.positions,
        );
        call.warn_unsafe_varargs(self, args, &allocation_args.positions);
        call.stack_arguments(std::mem::take(&mut saved.code), below);
        let actual = call.emit_arguments(self, Some(allocation_args.offset), Some(last))?;
        self.truncate_locals(scope);
        Ok(Some((method, actual)))
    }

    /// Appends a qualifier compiled in advance above `below`.
    fn append_qualifier(&mut self, code: Code, below: &[Held]) -> Result<()> {
        if !code.has_frames() {
            return self.code.append_expression(code);
        }
        let held = self.code.held_count();
        self.code.hold_below(below.to_vec())?;
        self.code.append_expression(code)?;
        self.code.release(self.code.held_count() - held);
        Ok(())
    }

    /// Emits a qualifier still waiting in `code`, for paths that evaluate it in place.
    fn flush_qualifier(&mut self, code: &mut Option<Code>) -> Result<()> {
        match code.take() {
            Some(code) => self.code.append_expression(code),
            None => Ok(()),
        }
    }

    /// Like javac's `genNullCheck`, `offset` gives the call's line.
    fn check_not_null(&mut self, offset: Option<usize>) {
        self.code.op(0x59, 1);
        self.source_line(offset);
        let check = self.pool.method(
            "java/util/Objects",
            "requireNonNull",
            "(Ljava/lang/Object;)Ljava/lang/Object;",
        );
        self.code.indexed(0xb8, check, 0);
        self.code.op(0x57, -1);
    }

    fn missing_member_class(&self, receiver: &Type, kind: &str, member: &str) -> String {
        // javac's intersection class symbol has no name to locate.
        if matches!(receiver, Type::Intersection(_)) {
            return format!("compiler.err.cant.resolve: kindname.class, {member}, , ");
        }
        format!(
            "compiler.err.cant.resolve.location: kindname.class, {member}, , , (compiler.misc.location: kindname.{kind}, {}, null)",
            crate::diagnostics::print_types(self.classes, std::slice::from_ref(receiver))
        )
    }

    fn anonymous_qualifier(&mut self, expr: &Expr) -> Result<Type> {
        match expr {
            Expr::Index(..) => self.expr(expr),
            Expr::Conditional(c, y, n, offsets) => self.conditional_value(
                c,
                y,
                n,
                Some(offsets),
                ConditionalContext::AnonymousQualifier,
            ),
            Expr::Switch(switch) => self.switch_value(switch, YieldContext::AnonymousQualifier),
            _ => {
                let ty = self.expr(expr)?;
                Ok(generics::capture_conversion(self.classes, ty, expr))
            }
        }
    }

    fn resolved_anonymous_parent(&self, class: &Class, binary: &str, ty: &Type) -> Result<bool> {
        if class.anonymous_parent() == binary {
            return Ok(true);
        }
        if !self.probing_types {
            let parents = self
                .classes
                .qualified_parents
                .as_ref()
                .ok_or_else(|| format!("cannot resolve anonymous superclass {binary}"))?;
            parents.borrow_mut().insert(class.name.clone(), ty.clone());
        }
        Ok(false)
    }

    fn member_new(
        &mut self,
        base: &Expr,
        new: &QualifiedNew,
        target: Option<&Type>,
    ) -> Result<Type> {
        let QualifiedNew {
            anonymous,
            base_site,
            grouped,
            member,
            name_site,
            type_site,
            types,
            type_positions,
            args,
            annotations,
        } = new;
        let (name_site, types) = (*name_site, types.as_deref());
        // javac evaluates the qualifier after `new` and `dup`, as the first constructor argument.
        let (receiver, base_code) = self.nested_code(|s| {
            if anonymous.is_some() {
                s.anonymous_qualifier(base)
            } else {
                s.expr(base)
            }
        });
        let receiver = receiver?;
        let mut base_code = Some(base_code);
        if base.contains_switch() || self.failed_value(base) {
            self.flush_qualifier(&mut base_code)?;
        }
        if self.discard_missing_receiver(base, &receiver)? {
            self.diagnose_argument_expressions(&args.values, false);
            self.failed_value_site = Some(*type_site);
            self.code.default_value(&Type::Null);
            return Ok(Type::Null);
        }
        let argument_error = if !self.probing_types
            && matches!(receiver, Type::Parameterized(..) | Type::Member(..))
        {
            let captured = generics::capture_conversion(self.classes, receiver.clone(), base);
            self.qualifier_argument_error(&captured)?
        } else {
            None
        };
        let invalid_arguments = argument_error.is_some();
        if let Some(error) = argument_error {
            self.recover_access_error(*type_site, error)?;
        }
        let error = match &receiver {
            Type::Null if matches!(base, Expr::Null) => Some((
                *base_site,
                "compiler.err.type.found.req: compiler.misc.type.null, (compiler.misc.type.req.ref)"
                    .to_owned(),
            )),
            Type::Array(_) => Some((name_site, self.missing_member_class(&receiver, "class", member))),
            ty if !ty.reference() => Some((
                *base_site,
                format!(
                    "compiler.err.type.found.req: {}, (compiler.misc.type.req.ref)",
                    crate::diagnostics::print_types(self.classes, std::slice::from_ref(ty))
                ),
            )),
            _ => None,
        };
        let mut found = None;
        let mut site_class = None;
        let error = match error {
            Some(error) => Some(error),
            None => {
                let owner = self.object(receiver.clone())?;
                site_class = Some(owner);
                found = self.classes.member_type(&owner.name, member)?;
                if let Type::Intersection(parts) = &receiver {
                    for part in parts {
                        if found.is_none()
                            && let Some(name) = part.class_name()
                        {
                            found = self.classes.member_type(&name, member)?;
                        }
                    }
                    // javac selects the class from the intersection's tree, which has no symbol.
                    if found.is_some() {
                        let error = BodyError::MemberTypeQualifier("value");
                        self.ordered_attribution_error(*base_site, name_site, error);
                    }
                }
                found.is_none().then(|| {
                    let kind = if owner.flags & INTERFACE != 0 {
                        "interface"
                    } else {
                        "class"
                    };
                    // javac's annotated type starts with its annotations.
                    (
                        name_site.min(*type_site),
                        self.missing_member_class(&receiver, kind, member),
                    )
                })
            }
        };
        let Some(binary) = found else {
            self.flush_qualifier(&mut base_code)?;
            let (offset, message) = error.ok_or("unresolved qualified new")?;
            if !invalid_arguments {
                self.case_error(offset, BodyError::Invocation(message))?;
            }
            self.failed_value_site = Some(*type_site);
            self.code.op(0x57, -1);
            self.code.op(0x01, 1);
            return Ok(Type::Null);
        };
        let inner = self.classes.get(&binary)?;
        if inner.outer_instance().is_none() {
            self.flush_qualifier(&mut base_code)?;
        }
        if !self.type_accessible(inner)? {
            self.flush_qualifier(&mut base_code)?;
            let msg = crate::syntax::imports::access_message(
                self.classes,
                &binary,
                self.diagnostics.is_some(),
            )?;
            self.case_error(name_site, BodyError::Invocation(msg))?;
            self.code.op(0x57, -1);
            self.code.op(0x01, 1);
            return Ok(Type::Object(binary));
        }
        // javac's `isAccessible(env, site, sym)` also needs the qualifier's class.
        if let Some(site) = site_class
            && !self.type_accessible(site)?
        {
            self.flush_qualifier(&mut base_code)?;
            let msg = format!(
                "compiler.err.not.def.access.class.intf.cant.access: {}, {}",
                self.classes.qualified_name(&binary),
                self.classes
                    .qualified_name(inner.enclosing.as_deref().unwrap_or(&site.name))
            );
            self.case_error(name_site, BodyError::Invocation(msg))?;
            self.code.op(0x57, -1);
            self.code.op(0x01, 1);
            return Ok(Type::Object(binary));
        }
        if self.pool.emitting && !self.probing_types {
            crate::lint::api::qualifier(self.classes, self.class, inner, Some(name_site));
        }
        if let Some(types) = types.filter(|types| !types.is_empty())
            && let Some(error) =
                crate::diagnostics::bounds::TypeArity::check(&binary, inner.arity(), types.len())
        {
            self.flush_qualifier(&mut base_code)?;
            self.recover_access_error(args.offset, BodyError::TypeArity(error))?;
            self.diagnose_argument_expressions(&args.values, false);
            self.code.op(0x57, -1);
            self.code.op(0x01, 1);
            return Ok(Type::Null);
        }
        if args.diamond.is_some()
            && self.reject_nongeneric_diamond(
                inner,
                args,
                Some(&receiver),
                anonymous
                    .as_ref()
                    .map(|name| self.classes.get(name))
                    .transpose()?,
            )?
        {
            self.flush_qualifier(&mut base_code)?;
            self.code.op(0x57, -1);
            self.code.op(0x01, 1);
            return Ok(Type::Null);
        }
        if self.reject_explicit_diamond(inner, args, Some(&receiver))? {
            self.flush_qualifier(&mut base_code)?;
            self.code.op(0x57, -1);
            self.code.op(0x01, 1);
            return Ok(target
                .filter(|t| t.reference())
                .cloned()
                .unwrap_or(Type::Object(binary)));
        }
        if inner.outer_instance().is_none() {
            self.code.op(0x57, -1);
            if matches!(receiver, Type::Parameterized(..) | Type::Member(..)) {
                self.attribution_error(*type_site, BodyError::StaticMemberOfParameterizedType);
            }
            let parent = if let Some(types) = types.filter(|types| !types.is_empty()) {
                Type::Parameterized(binary.clone(), types.to_vec())
            } else {
                Type::Object(binary.clone())
            };
            let interface = inner.flags & INTERFACE != 0;
            self.attribution_error(
                *base_site,
                if interface && anonymous.is_some() {
                    BodyError::AnonymousInterfaceQualifier
                } else {
                    BodyError::QualifiedNewOfStatic(binary.clone())
                },
            );
            if let Some(name) = anonymous {
                let class = self.classes.get(name)?;
                if !self.resolved_anonymous_parent(class, &binary, &parent)? {
                    self.code.op(0x01, 1);
                    return Ok(parent);
                }
                let result = self.new_anonymous(name, args, target, None)?;
                if !interface
                    && class
                        .anonymous
                        .as_ref()
                        .unwrap()
                        .super_constructor
                        .get()
                        .is_some()
                    && let Some(sites) = &class.hierarchy_sites
                {
                    self.attribution_error(
                        sites.declaration,
                        BodyError::IllegalQualifiedSuper(binary),
                    );
                }
                return Ok(result);
            }
            let target = args.diamond.and(target.or(Some(&Type::Wildcard)));
            return self.new_object(&parent, args, target, annotations);
        }
        let scope = self.locals.len();
        let mut base_code = match base_code {
            Some(code) => code,
            None => {
                // A switch qualifier runs first, like other operands that need an empty stack.
                self.check_not_null(None);
                let slot = self.declare(&format!("<qualifier:{scope}>"), &receiver)?;
                self.code.store(slot, &receiver)?;
                let (loaded, code) = self.nested_code(|s| s.code.load(slot, &receiver));
                loaded?;
                code
            }
        };
        let known_instance = base.contains_switch()
            || !grouped
                && match base {
                    Expr::New(..) | Expr::Anonymous(..) | Expr::MemberNew(..) | Expr::This(_) => {
                        true
                    }
                    Expr::EnclosingThis(name, _) => anonymous.is_some() || *name == self.class.name,
                    _ => false,
                };
        if !known_instance {
            self.within_code(&mut base_code, |s| s.check_not_null(None));
        }
        let parent = generics::as_super(self.classes, &receiver, inner.outer_instance().unwrap())?;
        let leaf = match types {
            Some(args) if !args.is_empty() => Type::Parameterized(binary.clone(), args.to_vec()),
            _ => Type::Object(binary.clone()),
        };
        let diamond = types == Some(&[]);
        let variable_qualifier = anonymous.is_some() && matches!(receiver, Type::Variable(..));
        // javac's erroneous qualifier gives the creation an erroneous type.
        let error = if self.failed_value(base) {
            None
        } else if types.is_some()
            && !variable_qualifier
            && let Some(Type::Object(owner)) = &parent
            && self.classes.class_parameters(owner)? != ClassParameters::None
        {
            Some((args.offset, DeclarationError::RawEnclosingType))
        } else if types.is_none()
            && matches!(receiver, Type::Parameterized(..) | Type::Member(..))
            && inner
                .signature
                .as_deref()
                .is_some_and(|s| s.starts_with('<'))
        {
            Some((name_site, DeclarationError::MissingMemberArguments))
        } else {
            None
        };
        // javac's Validator checks the qualifier's arguments before the missing ones.
        let (error, missing_arguments) = match error {
            Some((offset, DeclarationError::MissingMemberArguments)) => (None, Some(offset)),
            error => (error, None),
        };
        if let Some((offset, error)) = error
            && !self.probing_types
        {
            if let Some(errors) = &mut self.diagnostics {
                errors.push(BodyDiagnostic {
                    offset,
                    kind: BodyError::Invocation(error.message(true)),
                });
            } else {
                return Err(error.message(false));
            }
        }
        let anonymous_diamond = diamond && anonymous.is_some();
        let (leaf, constructor) = if diamond {
            let target = match target {
                Some(Type::Member(_, leaf)) => Some(leaf.as_ref()),
                other => other,
            };
            let inferred = match infer::diamond(
                self,
                inner,
                parent.as_ref(),
                target,
                args,
                anonymous_diamond,
            ) {
                Ok(inferred) => inferred,
                Err(message) => {
                    self.truncate_locals(scope);
                    return self.rejected_diamond(inner, target, args, message);
                }
            };
            let constructor = inferred.as_ref().and_then(|d| d.constructor.clone());
            let leaf = inferred
                .map(|d| d.ty)
                .or_else(|| {
                    target
                        .filter(|t| {
                            !anonymous_diamond && t.class_name().as_deref() == Some(&binary)
                        })
                        .cloned()
                })
                .or_else(|| generics::diamond_from_bounds(inner))
                .unwrap_or(leaf);
            (leaf, constructor)
        } else {
            (leaf, None)
        };
        let invalid_enclosing = parent
            .as_ref()
            .filter(|ty| anonymous.is_some() && !self.probing_types && !ty.denotable())
            .cloned();
        let qualified = match &parent {
            _ if variable_qualifier
                || constructor
                    .as_ref()
                    .is_some_and(|d| d.unchecked_params.is_some()) =>
            {
                leaf
            }
            _ if types.is_none()
                && inner
                    .signature
                    .as_deref()
                    .is_some_and(|s| s.starts_with('<')) =>
            {
                leaf
            }
            Some(t @ (Type::Parameterized(..) | Type::Member(..))) => {
                Type::Member(Box::new(t.clone()), Box::new(leaf))
            }
            _ if diamond && !anonymous_diamond && matches!(leaf, Type::Object(_)) => {
                target.cloned().unwrap_or(Type::Wildcard)
            }
            _ => leaf,
        };
        if self.pool.emitting
            && self.classes.rawtypes
            && types.is_none()
            && (matches!(qualified, Type::Object(_)) || matches!(receiver, Type::Variable(..)))
        {
            self.classes
                .warnings
                .borrow_mut()
                .push(crate::lint::Warning {
                    offset: if *type_site == name_site {
                        name_site
                    } else {
                        args.offset
                    },
                    kind: crate::lint::WarningKind::RawType(binary.clone(), Vec::new()),
                });
        }
        if invalid_arguments {
            self.diagnose_argument_expressions(&args.values, false);
            self.code.op(0x01, 1);
            self.truncate_locals(scope);
            return Ok(qualified);
        }
        // javac validates the qualified type at the created type, the qualifier's arguments too.
        let mut application = vec![];
        if let Type::Member(outer, _) = &qualified {
            outer_applications(outer, *type_site, &mut application);
        } else if let Some(outer @ (Type::Parameterized(..) | Type::Member(..))) = &parent
            && missing_arguments.is_some()
        {
            // A raw member keeps the qualifier's arguments, which javac validates.
            let mut outer_sites = vec![];
            outer_applications(outer, *type_site, &mut outer_sites);
            validate_type(
                outer,
                self.classes,
                &mut outer_sites.iter().peekable(),
                &mut self.diagnostics.as_deref_mut(),
            )?;
        }
        if !type_positions.is_empty() {
            application.push(TypeApplication {
                ty: qualified.clone(),
                arguments: type_positions.clone(),
            });
        }
        let sites = &application[..];
        validate_type(
            &qualified,
            self.classes,
            &mut sites.iter().peekable(),
            &mut self.diagnostics.as_deref_mut(),
        )?;
        if let Some(offset) = missing_arguments
            && !self.probing_types
        {
            let error = DeclarationError::MissingMemberArguments;
            if let Some(errors) = &mut self.diagnostics {
                errors.push(BodyDiagnostic {
                    offset,
                    kind: BodyError::Invocation(error.message(true)),
                });
            } else {
                return Err(error.message(false));
            }
        }
        let expected = (!matches!(qualified, Type::Object(_))).then_some(&qualified);
        if let Some(types) = &args.constructor_types {
            self.instruction_annotations(&types.annotations)?;
        }
        if !annotations.is_empty() {
            let mut depth = 0;
            let mut class = inner;
            while let Some(outer) = class.outer_instance() {
                depth += 1;
                class = self.classes.get(outer)?;
            }
            let mut annotations = annotations.to_vec();
            for type_use in annotations.iter_mut().filter_map(|a| a.type_use.as_mut()) {
                type_use
                    .path
                    .splice(0..0, std::iter::repeat_n([1, 0], depth));
            }
            self.code.annotate_instruction(
                &annotations,
                self.pool,
                AnnotationScope::new(self.class, self.method.flags),
                self.classes,
            )?;
        }
        let result = if let Some(name) = anonymous {
            let class = self.classes.get(name)?;
            if !self.resolved_anonymous_parent(class, &binary, &qualified)? {
                self.code.op(0x01, 1);
                self.truncate_locals(scope);
                return Ok(qualified);
            }
            let base_code = std::cell::Cell::new(Some(base_code));
            self.new_anonymous(
                name,
                args,
                target,
                Some(anonymous::Qualifier {
                    code: &base_code,
                    receiver: &receiver,
                    parent: &qualified,
                    constructor: constructor.as_ref(),
                    site: *base_site,
                    invalid_enclosing: invalid_enclosing.as_ref(),
                }),
            )?
        } else {
            let qualifier = Some((base_code, receiver.clone()));
            self.construct(&binary, args, false, expected, qualifier, constructor)?
        };
        self.truncate_locals(scope);
        Ok(result)
    }

    /// javac forbids diamond together with explicit constructor type arguments.
    fn reject_explicit_diamond(
        &mut self,
        class: &Class,
        args: &InvocationArgs,
        qualifier: Option<&Type>,
    ) -> Result<bool> {
        let (Some(offset), Some(_)) = (args.diamond, &args.constructor_types) else {
            return Ok(false);
        };
        if self.diagnostics.is_none() || self.probing_types {
            return Err("diamond cannot have explicit constructor type arguments".into());
        }
        // javac names the class as a member of the qualifier's type.
        let declared = class.declaration_type();
        let outer = qualifier
            .zip(class.outer_instance())
            .and_then(|(q, outer)| generics::as_super(self.classes, q, outer).ok().flatten());
        let ty = match outer {
            Some(outer @ (Type::Parameterized(..) | Type::Member(..))) => {
                let inner = match declared {
                    Type::Member(_, inner) => inner,
                    other => Box::new(other),
                };
                Type::Member(Box::new(outer), inner)
            }
            _ => declared,
        };
        let printed = crate::diagnostics::TypePrinter::new(self.classes).print(&ty);
        self.case_error(
            offset,
            BodyError::Invocation(format!(
                "compiler.err.cant.apply.diamond.1: {printed}, (compiler.misc.diamond.and.explicit.params: {printed})"
            )),
        )?;
        Ok(true)
    }

    fn reject_nongeneric_diamond(
        &mut self,
        class: &Class,
        args: &InvocationArgs,
        receiver: Option<&Type>,
        anonymous: Option<&Class>,
    ) -> Result<bool> {
        let Some(offset) = args.diamond else {
            return Ok(false);
        };
        if class
            .signature
            .as_deref()
            .is_some_and(|s| s.starts_with('<'))
        {
            return Ok(false);
        }
        let outer = if let Some(name) = class.enclosing_member_type() {
            let lexical;
            let receiver = if let Some(receiver) = receiver {
                Some(receiver)
            } else if let Some((scope, _)) = self.enclosing_instance_from(class, false)? {
                lexical = self.lexical_instance_type(scope)?;
                Some(&lexical)
            } else {
                None
            };
            receiver
                .map(|ty| generics::as_super(self.classes, ty, name))
                .transpose()?
                .flatten()
        } else {
            None
        };
        let raw_outer = if let Some(Type::Object(name)) = &outer {
            self.classes.class_parameters(name)? != ClassParameters::None
        } else {
            false
        };
        let leaf = Type::Object(class.name.clone());
        let owner = match outer {
            Some(outer @ (Type::Parameterized(..) | Type::Member(..))) => {
                Type::Member(outer.into(), leaf.into())
            }
            _ => leaf,
        };
        let error = if anonymous.is_some() && self.classes.source_level < 9 {
            BodyError::AnonymousDiamondSource(owner)
        } else {
            BodyError::NonGenericDiamond(owner)
        };
        self.attribution_error(offset, error);
        if raw_outer {
            self.attribution_error(
                args.offset,
                BodyError::Invocation(
                    DeclarationError::RawEnclosingType.message(self.diagnostics.is_some()),
                ),
            );
        }
        self.diagnose_argument_expressions(&args.values, false);
        if let Some(anon) = anonymous {
            if class.flags & INTERFACE != 0
                && receiver.is_none()
                && let Some(sites) = &anon.hierarchy_sites
            {
                self.attribution_error(
                    sites.start,
                    BodyError::Invocation("compiler.err.no.intf.expected.here".into()),
                );
            }
            for method in &anon.methods {
                if method.flags & PRIVATE == 0
                    && !method.name.starts_with('<')
                    && let Some(span) = method.source_span.as_deref()
                {
                    let (offset, key) = invalid_override(method, span.name);
                    self.attribution_error(offset, BodyError::MethodDeclaration(key.into()));
                }
            }
        }
        Ok(true)
    }

    fn rejected_diamond(
        &mut self,
        owner: &Class,
        target: Option<&Type>,
        args: &InvocationArgs,
        message: String,
    ) -> Result<Type> {
        // javac's diamondContext reports check-phase failures at the type application.
        let site = if message.starts_with("compiler.err.prob.found.req: (compiler.misc.cant.apply.diamond.1:") {
            args.diamond.unwrap_or(args.offset)
        } else {
            args.offset
        };
        self.case_error(site, BodyError::Invocation(message))?;
        self.diagnose_argument_expressions(&args.values, false);
        self.failed_value_site = Some(args.offset);
        self.code.op(0x01, 1);
        Ok(target
            .filter(|t| t.reference() && **t != Type::Wildcard)
            .cloned()
            .unwrap_or_else(|| Type::Object(owner.name.clone())))
    }

    /// javac's ArgumentAttr attributes method invocations and diamond allocations speculatively
    /// and reports their errors when it checks or recovers the call, after the other arguments.
    /// `starts` holds where each argument's diagnostics begin.
    fn defer_argument_diagnostics(&mut self, args: &[Expr], starts: &[usize]) {
        let Some(errors) = self.diagnostics.as_deref_mut() else {
            return;
        };
        let (Some(&first), true) = (starts.first(), starts.len() == args.len()) else {
            return;
        };
        let end = |i: usize| starts.get(i + 1).copied().unwrap_or(errors.len());
        if (0..args.len()).any(|i| starts[i] > end(i)) {
            return;
        }
        let moves = (0..args.len()).any(|i| {
            late_argument(&args[i])
                && starts[i] < end(i)
                && (i + 1..args.len()).any(|j| standalone_argument(&args[j]) && starts[j] < end(j))
        });
        if !moves {
            return;
        }
        let ends: Vec<_> = (0..args.len()).map(end).collect();
        let mut tail: Vec<_> = errors.drain(first..).map(Some).collect();
        for pass in [false, true] {
            for i in (0..args.len()).filter(|&i| late_argument(&args[i]) == pass) {
                errors.extend(
                    tail[starts[i] - first..ends[i] - first]
                        .iter_mut()
                        .filter_map(Option::take),
                );
            }
        }
    }

    fn diagnose_argument_expressions(&mut self, args: &[Expr], probing_types: bool) -> bool {
        let raw = self.diagnostics.is_some();
        if !raw && (self.probing_types || !self.pool.emitting) {
            return false;
        }
        let before = self
            .diagnostics
            .as_ref()
            .map_or_else(|| self.classes.plain_attr.borrow().len(), |d| d.len());
        let mut diagnostics = vec![];
        let mut starts = vec![];
        for arg in args {
            starts.push(diagnostics.len());
            let mut pool = Pool::default();
            pool.emitting = !raw;
            let mut probe = self.type_probe(&mut pool);
            probe.probing_types = probing_types;
            probe.diagnostics = raw.then_some(&mut diagnostics);
            if raw {
                if let Expr::Lambda(lambda) = arg {
                    probe.recover_lambda_body(lambda, &[]);
                } else {
                    let _ = probe.expr(arg);
                }
            } else {
                let saved = self.classes.plain_failure.take();
                let result = probe.expr(arg);
                if let Some((offset, error)) = self.classes.plain_failure.replace(saved)
                    && result.is_err()
                {
                    self.classes
                        .plain_attr
                        .borrow_mut()
                        .push((offset, Some(offset), error));
                }
            }
            self.finals = probe.finals;
        }
        if let Some(errors) = &mut self.diagnostics {
            let start = errors.len();
            let mut kept = vec![];
            for (i, error) in diagnostics.into_iter().enumerate() {
                let arg = starts.iter().rposition(|&s| s <= i).unwrap_or_default();
                if !matches!(error.kind, BodyError::UnexpectedFunctional(_)) {
                    kept.push(arg);
                    errors.push(error);
                }
            }
            let starts: Vec<_> = (0..args.len())
                .map(|a| start + kept.partition_point(|&k| k < a))
                .collect();
            self.defer_argument_diagnostics(args, &starts);
            let errors = self.diagnostics.as_deref().unwrap();
            errors.len() != before
        } else {
            self.classes.plain_attr.borrow().len() != before
        }
    }

    fn reject_wildcard_creation(
        &mut self,
        ty: &Type,
        args: &InvocationArgs,
        anonymous: Option<&Class>,
    ) -> Result<bool> {
        let Some((site, wildcard)) = args.type_arguments.zip(ty.direct_wildcard()) else {
            return Ok(false);
        };
        self.report_body_error(site, BodyError::ExactTypeRequired(wildcard.clone()))?;
        self.diagnose_argument_expressions(&args.values, true);
        if let Some(class) = anonymous
            && let Some(sites) = &class.hierarchy_sites
        {
            let error = if class.interfaces.is_empty() {
                BodyError::ExactTypeRequired(wildcard.clone())
            } else {
                BodyError::Invocation("compiler.err.no.intf.expected.here".into())
            };
            self.report_body_error(sites.start, error)?;
        }
        self.code.op(0x01, 1);
        Ok(true)
    }

    fn new_object(
        &mut self,
        owner: &Type,
        args: &InvocationArgs,
        target: Option<&Type>,
        annotations: &[Annotation],
    ) -> Result<Type> {
        let name = owner
            .class_name()
            .ok_or("expected a class to instantiate")?;
        if self.classes.recover_missing && self.classes.find(&name)?.is_none() {
            self.diagnose_argument_expressions(&args.values, false);
            self.failed_value_site = Some(args.offset);
            let ty = target
                .filter(|ty| **ty != Type::Wildcard)
                .unwrap_or(&Type::Null);
            self.code.default_value(ty);
            return Ok(ty.clone());
        }
        if self.reject_wildcard_creation(owner, args, None)? {
            return Ok(Type::Null);
        }
        if args.diamond.is_some()
            && let Some(class) = self.classes.find(&name)?
        {
            let enclosing = match owner {
                Type::Member(outer, _) => Some(outer.as_ref()),
                _ => None,
            };
            if self.reject_nongeneric_diamond(class, args, enclosing, None)? {
                self.code.op(0x01, 1);
                return Ok(Type::Null);
            }
            if self.reject_explicit_diamond(class, args, None)? {
                self.code.op(0x01, 1);
                return Ok(target.filter(|t| t.reference()).unwrap_or(owner).clone());
            }
        }
        let diamond = if args.diamond.is_some() {
            let class = self.classes.get(&name)?;
            let enclosing = match owner {
                Type::Member(outer, _) => Some(outer.as_ref()),
                _ => None,
            };
            let target = target.filter(|t| **t != Type::Wildcard && t.reference());
            let inference_target = match (enclosing, target) {
                (Some(outer), Some(Type::Member(expected, leaf)))
                    if !assignable(self.classes, outer, expected)? =>
                {
                    Some(leaf.as_ref())
                }
                _ => target,
            };
            match infer::diamond(self, class, enclosing, inference_target, args, false) {
                Ok(inferred) => inferred,
                Err(message) => return self.rejected_diamond(class, target, args, message),
            }
        } else {
            None
        };
        let constructor = diamond.as_ref().and_then(|d| d.constructor.clone());
        let unchecked = constructor.as_ref().is_some_and(|c| c.unchecked);
        // javac gives a diamond without an applicable constructor an erroneous type.
        let failed_diamond = args.diamond.is_some() && diamond.is_none();
        let inferred;
        let expected = match owner {
            Type::Object(_) => {
                let target = target.map(|t| match t {
                    Type::Member(..) => t,
                    Type::Parameterized(_, args) if args.iter().all(|arg| {
                        matches!(arg, Type::Extends(bound) | Type::Super(bound) if **bound == Type::Wildcard)
                    }) => &Type::Wildcard,
                    Type::Parameterized(..) => t,
                    _ => &Type::Wildcard,
                });
                inferred = diamond.map(|d| d.ty);
                inferred.as_ref().or(target)
            }
            Type::Member(outer, _) if args.diamond.is_some() => {
                inferred = diamond.map(|d| Type::Member(outer.clone(), Box::new(d.ty)));
                inferred
                    .as_ref()
                    .or_else(|| {
                        target.filter(|t| {
                            matches!(t, Type::Member(parent, _) if parent == outer)
                                && t.class_name() == owner.class_name()
                        })
                    })
                    .or(Some(owner))
            }
            Type::Parameterized(..) | Type::Member(..) => {
                self.check_declared_type(owner, args.type_arguments.map(TypeUseSite::At))?;
                Some(owner)
            }
            _ => return Err("expected a class to instantiate".into()),
        };
        if let Some(types) = &args.constructor_types {
            self.instruction_annotations(&types.annotations)?;
        }
        self.instruction_annotations(annotations)?;
        let before = self.diagnostic_count();
        let mut constructed = self.construct(&name, args, false, expected, None, constructor)?;
        if unchecked {
            // JLS 15.9.3: an unchecked constructor invocation has the erased class type.
            constructed = constructed.erased();
        }
        if failed_diamond && self.diagnostic_count() > before {
            self.failed_value_site = Some(args.offset);
        }
        if self.pool.emitting
            && let Some(site) = args.diamond
        {
            crate::lint::identity::target(self.classes, &constructed, site);
        }
        if self.observe == Some(args.offset) {
            self.observed = Some(constructed.clone());
        }
        Ok(constructed)
    }
    fn constructor_call(&mut self, owner: &Class, method: &Method) -> Result<(String, i32)> {
        for c in owner.local_captures() {
            self.load_capture_argument(owner, c)?;
        }
        self.constructor_target(owner, method)
    }
    fn constructor_target(&mut self, owner: &Class, method: &Method) -> Result<(String, i32)> {
        let slots = method.parameter_slots()
            + i32::from(owner.outer_instance().is_some())
            + owner
                .local_captures()
                .map(|c| c.field.ty.width())
                .sum::<i32>();
        if self.pool.emitting
            && let Some((bridge, index)) =
                protected::constructor_bridge(self.class, owner, method, self.classes)?
        {
            self.code.constructor_access(&owner.name, index);
            Ok((bridge, slots + 1))
        } else {
            Ok((owner.binary_descriptor(method), slots))
        }
    }

    fn construct(
        &mut self,
        name: &str,
        args: &InvocationArgs,
        enum_constant: bool,
        target: Option<&Type>,
        qualifier: Option<(Code, Type)>,
        constructor: Option<infer::DiamondConstructor>,
    ) -> Result<Type> {
        let owner = self.named_class(name)?;
        if self.classes.compiler_level >= 24
            && self
                .class
                .local_crosses_static(owner, self.lexical_method.flags & STATIC != 0)
        {
            self.case_error(
                args.offset,
                BodyError::LocalInStatic(owner.local.as_ref().unwrap().name.clone()),
            )?;
            self.diagnose_argument_expressions(&args.values, false);
            self.code.op(0x01, 1);
            return Ok(Type::Object(name.into()));
        }
        if owner.flags & 0x0600 != 0 || (owner.flags & ENUM != 0 && !enum_constant) {
            if owner.flags & 0x0600 != 0 && self.diagnostics.is_some() && !self.probing_types {
                let name = self.classes.qualified_name(&owner.name);
                self.case_error(
                    args.offset,
                    BodyError::Invocation(format!(
                        "compiler.err.abstract.cant.be.instantiated: {name}"
                    )),
                )?;
                self.code.op(0x01, 1);
                // Like javac's erroneous type, the failed allocation takes its expected type.
                return Ok(target
                    .filter(|t| matches!(t, Type::Parameterized(..) | Type::Member(..)))
                    .cloned()
                    .unwrap_or_else(|| Type::Object(owner.name.clone())));
            }
            if self.diagnostics.is_some() && !self.probing_types {
                self.diagnose_argument_expressions(&args.values, false);
                self.case_error(
                    args.offset,
                    BodyError::Invocation("compiler.err.enum.cant.be.instantiated".into()),
                )?;
                self.code.op(0x01, 1);
                return Ok(Type::Object(owner.name.clone()));
            }
            return Err(format!("cannot instantiate {}", owner.name));
        }
        // javac's `resolveImplicitThis` when the enclosing instance is the object still under
        // construction.
        if qualifier.is_none() && self.uninitialized_enclosing_instance(owner)? {
            self.case_error(args.offset, BodyError::BeforeConstructor("this".into()))?;
            self.code.op(0x01, 1);
            return Ok(Type::Object(owner.name.clone()));
        }
        let inferred = target
            .map(|t| generics::constructed_type(self.classes, owner, t))
            .transpose()?;
        let receiver = match &inferred {
            Some(t @ (Type::Parameterized(..) | Type::Member(..))) => Some(t),
            Some(_) => Some(&Type::Wildcard),
            None => None,
        };
        let Some(mut candidates) = self.constructor_candidates(
            owner,
            receiver,
            &args.values,
            args.constructor_types.as_deref(),
            Some(args.offset),
            calls::ConstructorUse::New {
                diamond: args.diamond.is_some(),
            },
        )?
        else {
            self.code.op(0x01, 1);
            return Ok(inferred.unwrap_or_else(|| Type::Object(name.into())));
        };
        if let Some(choice) = constructor {
            self.select_diamond_constructor(owner, &mut candidates, &choice, None, args.offset)?;
        }
        let Some((method, actual)) = self.allocation_arguments(
            &owner.name,
            owner,
            receiver,
            &mut candidates,
            args,
            match qualifier {
                Some((code, ty)) => AllocationOuter::Qualified(code, ty),
                None => AllocationOuter::Enclosing,
            },
        )?
        else {
            return Ok(inferred.unwrap_or_else(|| Type::Object(name.into())));
        };
        let (desc, slots) = self.constructor_call(owner, method)?;
        let index = self.pool.method(&owner.name, "<init>", &desc);
        self.code.indexed(0xb7, index, -slots - 1);
        if generics::needs_diamond(owner, receiver) {
            return generics::diamond_from_arguments(
                self.classes,
                owner,
                receiver,
                method,
                &actual,
            )
            .ok_or_else(|| format!("cannot infer type arguments for {}", owner.name));
        }
        Ok(inferred.unwrap_or_else(|| Type::Object(owner.name.clone())))
    }
    fn instruction_annotations(
        &mut self,
        annotations: &[crate::annotation::Annotation],
    ) -> Result<()> {
        self.code.annotate_instruction(
            annotations,
            self.pool,
            AnnotationScope::new(self.class, self.method.flags),
            self.classes,
        )
    }

    fn redundant_cast(&self, source: &Type, target: &Type, site: CastSite) {
        if source == target
            && generics::capture_at(self.classes, source.clone(), site.cast) == *target
        {
            self.classes
                .warnings
                .borrow_mut()
                .push(crate::lint::Warning {
                    offset: site.cast,
                    kind: crate::lint::WarningKind::RedundantCast(target.clone(), site.end),
                });
        }
    }

    fn cast_operand(
        &mut self,
        expr: &Expr,
        target: &Type,
        site: CastSite,
        annotations: &[Annotation],
    ) -> Result<(Type, Option<Type>)> {
        let operand = CastOperand::default();
        let source = self.invocation_expr(expr, CallContext::Cast(target, &operand))?;
        if self.pool.emitting
            && self.classes.lint_cast
            && annotations.is_empty()
            && !operand.polymorphic.get()
        {
            self.redundant_cast(&source, target, site);
        }
        Ok((
            source,
            operand
                .erased
                .take()
                .or_else(|| self.take_erased_read(expr).map(|r| r.descriptor)),
        ))
    }

    fn array_initializer(
        &mut self,
        ty: &Type,
        values: &[Expr],
        positions: &[usize],
        offset: Option<usize>,
    ) -> Result<()> {
        let Type::Array(element) = ty else {
            return Err("expected an array".into());
        };
        self.code.integer(values.len() as i32, self.pool);
        self.code.new_array(&ty.descriptor(), self.pool)?;
        for (index, v) in values.iter().enumerate() {
            if v.branches_on_stack() {
                self.code.op(0x59, 1);
                self.code.integer(index as i32, self.pool);
                let array = Held::Value(ty.clone());
                self.code
                    .hold_below(vec![array.clone(), array, Held::Value(Type::Int)])?;
                let value = self.attribution_at(offset, |ctx| {
                    ctx.checked_assignment_at(v, element, positions.get(index).copied())
                });
                self.code.release(3);
                value?;
            } else {
                self.code.op(0x59, 1);
                self.code.integer(index as i32, self.pool);
                self.attribution_at(offset, |ctx| {
                    ctx.checked_assignment_at(v, element, positions.get(index).copied())
                })?;
            }
            self.code.array_store(element);
        }
        Ok(())
    }

    fn expr(&mut self, expr: &Expr) -> Result<Type> {
        let operation = matches!(
            expr,
            Expr::Binary(..)
                | Expr::Unary(..)
                | Expr::ReferenceCast(..)
                | Expr::Conditional(..)
                | Expr::Compare(..)
                | Expr::And(..)
                | Expr::Or(..)
        );
        let value = if operation {
            self.constant_without_lint(expr)?
        } else {
            None
        };
        let Some(value) = value.filter(|v| !matches!(v, crate::constant::Constant::Text(_))) else {
            return self.unfolded_expr(expr);
        };
        // javac's `Gen.genExpr` loads a constant expression's value. Compile the operation only
        // for its diagnostics.
        let outer = std::mem::take(&mut self.code);
        let result = self.unfolded_expr(expr);
        let code = std::mem::replace(&mut self.code, outer);
        let ty = result?;
        if !(!ty.reference()
            && ty != Type::Void
            && self.code.numeric_constant(value, &ty, self.pool))
        {
            self.code.default_value(&ty);
        }
        self.code.max_locals = self.code.max_locals.max(code.max_locals);
        Ok(ty)
    }

    fn unfolded_expr(&mut self, expr: &Expr) -> Result<Type> {
        match expr {
            Expr::TemplateProcessor { receiver, .. } => {
                let actual = self.materialized_expr(receiver)?;
                match generics::as_super(
                    self.classes,
                    &actual,
                    "java/lang/StringTemplate$Processor",
                )? {
                    Some(ty @ Type::Parameterized(..)) => Ok(ty),
                    Some(_) => Err("template processor type cannot be raw".into()),
                    None => Err(
                        "template processor must implement java.lang.StringTemplate.Processor"
                            .into(),
                    ),
                }
            }
            Expr::TemplateLiteral(fragments, values) => self.template_literal(fragments, values),
            Expr::Anonymous(name, args) => self.new_anonymous(name, args, None, None),
            Expr::MemberNew(base, new) => self.member_new(base, new, None),
            Expr::Index(base, index, site) => {
                if let Some(element) = self.array_index(base, index, *site)? {
                    self.code.array_load(&element);
                    Ok(element)
                } else {
                    self.failed_value_site = Some(*site);
                    self.code.default_value(&Type::Null);
                    Ok(Type::Null)
                }
            }
            Expr::NewArray(ty, lengths, annotations) => {
                self.code.annotate_instruction(
                    annotations,
                    self.pool,
                    AnnotationScope::new(self.class, self.method.flags),
                    self.classes,
                )?;
                check_type(ty, self.classes)?;
                let spill = lengths.iter().skip(1).any(|n| n.expr.branches());
                let stacked = spill && !lengths.iter().any(|n| n.expr.contains_switch());
                let spill = spill && !stacked;
                let scope = self.locals.len();
                let first_slot = self.local_slots();
                for (i, length) in lengths.iter().enumerate() {
                    if stacked && i > 0 {
                        self.code.hold_below(vec![Held::Value(Type::Int); i])?;
                    }
                    let value = self.located_assignment(length, &Type::Int);
                    if stacked && i > 0 {
                        self.code.release(i);
                    }
                    value?;
                    if spill {
                        let slot = self
                            .declare(&format!("<dimension:{}>", self.locals.len()), &Type::Int)?;
                        self.code.store(slot, &Type::Int)?;
                    }
                }
                if spill {
                    for slot in first_slot..first_slot + lengths.len() {
                        self.code.load(slot, &Type::Int)?;
                    }
                    self.truncate_locals(scope);
                }
                self.code
                    .allocate_array(&ty.descriptor(), lengths.len(), self.pool)?;
                Ok(ty.clone())
            }
            Expr::Switch(s) => self.switch_value(s, YieldContext::Standalone),
            Expr::ArrayInit(ty, values, annotations, offset, _, starts) => {
                self.code.annotate_instruction(
                    annotations,
                    self.pool,
                    AnnotationScope::new(self.class, self.method.flags),
                    self.classes,
                )?;
                check_type(ty, self.classes)?;
                if !matches!(ty, Type::Array(_)) {
                    self.illegal_initializer(Some(ty), values, *offset);
                    self.failed_value_site = Some(*offset);
                    self.code.default_value(ty);
                    return Ok(ty.clone());
                }
                self.array_initializer(ty, values, starts, Some(*offset))?;
                Ok(ty.clone())
            }
            Expr::ClassLiteral(ty, _) => {
                check_type(ty, self.classes)?;
                let argument = if let Some(name) = ty.class_name() {
                    self.code.ldc(self.pool.class(&name));
                    ty.clone()
                } else {
                    let wrapper = if *ty == Type::Void {
                        "java/lang/Void"
                    } else {
                        conversions::wrapper(ty)
                            .ok_or("unsupported class literal")?
                            .0
                    };
                    let field = self.pool.field(wrapper, "TYPE", "Ljava/lang/Class;");
                    self.code.indexed(0xb2, field, 1);
                    Type::Object(wrapper.into())
                };
                Ok(Type::Parameterized(
                    "java/lang/Class".into(),
                    vec![argument],
                ))
            }
            Expr::ReferenceCast(ty, value, site, annotations) => {
                let target = self.cast_target.take();
                if ty.reference() {
                    self.check_declared_type(ty, Some(TypeUseSite::At(site.cast)))?;
                    self.check_intersection_implementation(ty, site.cast, site.operand)?;
                }
                if let Some(offset) = value.functional_site() {
                    if matches!(ty, Type::Intersection(_))
                        && self.report_functional_target(ty, offset, None)?
                    {
                        return Ok(ty.clone());
                    }
                    self.early_lambda = false;
                    self.checked_expr(value, ty)?;
                    // javac 25 types the lambda it makes of a method reference with the cast's
                    // intersection, which needs no casts.
                    let typed = self.classes.compiler_level >= 24
                        && matches!(**value, Expr::MethodReference(..))
                        && self.early_lambda;
                    if let Type::Intersection(bounds) = ty {
                        let class =
                            Type::Object(self.functional_descriptor(ty, None)?.owner.name.clone());
                        if !reference_cast(self.classes, &class, ty)? {
                            if self.report_mismatch(&class, ty, Some(site.operand)) {
                                return Ok(ty.clone());
                            }
                            return Err(format!("invalid cast from {class:?} to {ty:?}"));
                        }
                        if !typed {
                            self.intersection_casts(&class, bounds, target.as_ref())?;
                        }
                    }
                    self.instruction_annotations(annotations)?;
                    return Ok(ty.clone());
                }
                if ty.numeric()
                    && let Expr::Switch(switch) = value.as_ref()
                    && !site.grouped
                    && site.operand == switch.offset
                    && let Some(own) = self.coerced_switch_type(switch, ty)?
                {
                    self.switch_value(switch, YieldContext::Coerce(ty.clone(), own))?;
                    self.instruction_annotations(annotations)?;
                    return Ok(ty.clone());
                }
                let (actual, erased) = self.cast_operand(value, ty, *site, annotations)?;
                if ty.numeric() || *ty == Type::Boolean {
                    if self.discard_failed_value(value, &actual) {
                        self.code.default_value(ty);
                        return Ok(ty.clone());
                    }
                    if actual.numeric() && ty.numeric() {
                        self.convert_numeric(&actual, ty);
                        // Gen's `coerce` keeps a value of the same type code.
                        if actual != *ty {
                            self.narrow_integer(ty);
                        }
                    } else if actual == *ty
                        || conversions::unboxed(&actual)
                            .is_some_and(|p| assignable(self.classes, &p, ty).unwrap_or(false))
                    {
                        self.convert(&actual, ty)?;
                    } else {
                        let (name, _) = conversions::wrapper(ty).unwrap();
                        let boxed = Type::Object(name.into());
                        if actual == Type::Null || !reference_cast(self.classes, &actual, &boxed)? {
                            if self.report_mismatch(&actual, ty, Some(site.operand)) {
                                return Ok(ty.clone());
                            }
                            return Err(format!("invalid cast from {actual:?} to {ty:?}"));
                        }
                        self.checkcast(&boxed)?;
                        self.convert(&boxed, ty)?;
                    }
                    self.instruction_annotations(annotations)?;
                    return Ok(ty.clone());
                }
                let name = ty.class_name().ok_or("expected reference cast")?;
                if conversions::wrapper(&actual).is_some() && self.convertible(&actual, ty, true)? {
                    self.convert(&actual, ty)?;
                    self.instruction_annotations(annotations)?;
                    return Ok(ty.clone());
                }
                if !reference_cast(self.classes, &actual, ty)? {
                    let captured = generics::capture_value(self.classes, actual.clone(), value);
                    if self.report_mismatch(&captured, ty, Some(site.operand)) {
                        // javac's failed cast has an erroneous type.
                        self.failed_value_site = Some(site.cast);
                        return Ok(ty.clone());
                    }
                    return Err(format!("invalid cast from {actual:?} to {ty:?}"));
                }
                self.warn_unsafe_varargs_use(value, ty, false, Some(site.operand));
                if self.pool.emitting && conversions::unchecked_cast(self, &actual, ty)? {
                    let from = generics::capture_value(self.classes, actual.clone(), value);
                    self.classes
                        .warnings
                        .borrow_mut()
                        .push(crate::lint::Warning {
                            offset: site.operand,
                            kind: crate::lint::WarningKind::Cast(from, ty.clone(), site.end),
                        });
                }
                self.instruction_annotations(annotations)?;
                let stack = erased.unwrap_or_else(|| actual.clone());
                if let Type::Intersection(bounds) = ty {
                    self.intersection_casts(&stack, bounds, target.as_ref())?;
                } else if !self.needless_checkcast(&stack, ty)? {
                    self.code.indexed(0xc0, self.pool.class(&name), 0);
                }
                Ok(ty.clone())
            }
            Expr::EnumNew(args) => self.construct(&self.class.name, args, true, None, None, None),
            Expr::Boolean(v) => {
                self.code.integer(i32::from(*v), self.pool);
                Ok(Type::Boolean)
            }
            Expr::Float(v) => {
                self.code.float(*v, self.pool);
                Ok(Type::Float)
            }
            Expr::Double(v) => {
                self.code.double(*v, self.pool);
                Ok(Type::Double)
            }
            Expr::Long(value) => {
                self.code.long(*value, self.pool);
                Ok(Type::Long)
            }
            Expr::Char(value) => {
                self.code.integer(i32::from(*value), self.pool);
                Ok(Type::Char)
            }
            Expr::Int(value) => {
                self.code.integer(*value, self.pool);
                Ok(Type::Int)
            }
            Expr::String(value) => {
                self.emit_string(value);
                Ok(Type::Object("java/lang/String".into()))
            }
            Expr::Super(..) => Err("super requires member access".into()),
            Expr::ConstructorInvocation(receiver, args) => {
                let qualifier = match receiver {
                    ConstructorReceiver::Super(base) => base.as_deref(),
                    ConstructorReceiver::This => None,
                };
                self.misplaced_constructor(
                    args,
                    matches!(receiver, ConstructorReceiver::This),
                    qualifier,
                )?;
                Ok(Type::Void)
            }
            Expr::This(offset) => {
                if self.before_super {
                    self.case_error(*offset, BodyError::BeforeConstructor("this".into()))?;
                } else if self.lexical_method.flags & STATIC != 0 {
                    self.non_static_variable("this", Some(*offset))?;
                } else {
                    return self.load_this();
                }
                self.code.op(0x01, 1);
                self.lexical_instance_type(self.class)
            }
            Expr::EnclosingThis(name, offset) => {
                let class = self.classes.get(name)?;
                let error = if class.name != self.class.name && !self.class.lexically_within(class)
                {
                    Some(BodyError::NotEnclosingClass(name.clone()))
                } else if (class.name == self.class.name && self.before_super)
                    || (self.classes.compiler_level >= 24 && self.uninitialized_receiver(class)?)
                {
                    Some(BodyError::BeforeConstructor("this".into()))
                } else {
                    None
                };
                if let Some(error) = error {
                    self.case_error(*offset, error)?;
                    self.code.op(0x01, 1);
                } else if !self.try_load_lexical_this(class, Some(*offset))? {
                    self.non_static_variable("this", Some(*offset))?;
                    self.code.op(0x01, 1);
                }
                self.lexical_instance_type(class)
            }
            Expr::Name(name, _)
            | Expr::ScopedName(name, ..)
            | Expr::StaticTypeVariable(name, _) => {
                if self.slot(name).is_none() && self.inferring_reference(name)? {
                    self.failed_value_site = expr.member_offset();
                    self.code.op(0x01, 1);
                    return Ok(Type::Null);
                }
                if self.initializing.as_ref() == Some(name) {
                    return Err(format!("local '{name}' used in its initializer"));
                }
                if let Some((slot, ty)) = self.slot(name) {
                    if self.classes.lint_try
                        && expr.member_offset().is_some()
                        && let Some(used) = self.resource_uses.get(name)
                    {
                        used.set(true);
                    }
                    if self.finals.unassigned.remove(name) {
                        self.assignment_error(
                            AssignmentError::Uninitialized,
                            name,
                            expr.member_offset(),
                        )?;
                    } else if let Some(sites) = self.lambda_inputs.get_mut(name) {
                        sites.extend(expr.member_offset().map(|p| (p, CaptureKind::Lambda)));
                    }
                    self.guard_reference(name, expr.member_offset())?;
                    if name.starts_with(STACKED_ARGUMENT) {
                        return Ok(ty);
                    }
                    // javac's `Gen.genExpr` loads a constant variable's value.
                    if let Some(value) = self.local_constants.get(name) {
                        self.code.literal(value, self.pool);
                        return Ok(ty);
                    }
                    self.code.load(slot, &ty)?;
                    if self.erroneous_local(name) {
                        self.failed_value_site = expr.member_offset();
                        return Ok(Type::Null);
                    }
                    return Ok(ty);
                }
                if (self.before_super
                    || self.classes.compiler_level >= 24 && self.method.name == "<init>")
                    && let Some(c) = self.class.local_captures().find(|c| c.local == *name)
                    && let Some((slot, ty)) = self.slot(&format!("<capture:{name}>"))
                {
                    self.capture_access(c, expr.member_offset(), false, true);
                    self.code.load(slot, &ty)?;
                    return Ok(ty);
                }
                self.read_field(None, name, expr.member_offset())
            }
            Expr::TypeQualifier(..) => Err("type qualifier requires a method reference".into()),
            Expr::Field(base, name, _) => self.read_field(Some(base), name, expr.member_offset()),
            Expr::Null => {
                self.code.op(0x01, 1);
                Ok(Type::Null)
            }
            Expr::InvalidWrite(target, rhs, site) => {
                if !self.probing_types {
                    let ty = self.expr(target)?;
                    self.discard(&ty);
                    if !self.failed_value(target) {
                        self.case_error(site.left, BodyError::ExpectedVariable)?;
                    }
                    if let Some(r) = rhs {
                        self.check_erroneous_initializer(r)?;
                    }
                }
                self.failed_value_site = Some(site.operator);
                self.code.default_value(&Type::Null);
                Ok(Type::Null)
            }
            Expr::Erroneous(offset, operands) => {
                self.diagnose_argument_expressions(operands, false);
                self.failed_value_site = Some(*offset);
                self.code.op(0x01, 1);
                Ok(Type::Null)
            }
            Expr::New(owner, args, diamond, annotations) => {
                self.new_object(owner, args, diamond.then_some(&Type::Wildcard), annotations)
            }
            Expr::Call(receiver, name, args, types, offset) => self.target_call(
                receiver.as_deref(),
                name,
                args,
                types.as_deref(),
                *offset,
                CallContext::Infer,
            ),
            Expr::Lambda(_) | Expr::MethodReference(..) | Expr::ArrayConstructor(..) => {
                let (offset, kind) = match expr {
                    Expr::Lambda(lambda) => (lambda.offset, "lambda"),
                    Expr::MethodReference(_, _, offset, _)
                    | Expr::ArrayConstructor(_, offset, ..) => (*offset, "mref"),
                    _ => unreachable!(),
                };
                if self.diagnostics.is_none() || self.probing_types {
                    return Err("method reference requires a target interface".into());
                }
                self.case_error(offset, BodyError::UnexpectedFunctional(kind))?;
                self.failed_value_site = Some(offset);
                self.code.op(0x01, 1);
                Ok(Type::Object("java/lang/Object".into()))
            }
            Expr::Conditional(c, y, n, offsets) => {
                self.conditional_value(c, y, n, Some(offsets), ConditionalContext::Standalone)
            }
            Expr::Compound(place, op, rhs, site) => self.compound(place, *op, rhs, *site, false),
            Expr::Increment(place, up, prefix, offset) => {
                self.increment(place, *up, *prefix, *offset, false)
            }
            Expr::Assign(lhs, rhs, site) => self.assignment(lhs, rhs, Some(*site)),
            Expr::InstanceOf(value, ty, annotations, site) => {
                if let Some(source) = self.type_test_operand(value, ty, None, *site)? {
                    return self.erased_test_value(&source, ty);
                }
                if !ty.reference() {
                    self.code.op(0x57, -1);
                    self.code.op(0x03, 1);
                    return Ok(Type::Boolean);
                }
                let name = ty.class_name().ok_or("invalid instanceof type")?;
                self.instruction_annotations(annotations)?;
                self.code.indexed(0xc1, self.pool.class(&name), 0);
                Ok(Type::Boolean)
            }
            Expr::Matches(_, Pattern::Bind(local, _), _) if local.name != "_" => {
                self.boolean_value(expr)
            }
            Expr::Matches(value, Pattern::Bind(local, _), site) => {
                let ty = local.ty.as_ref().ok_or("expected a type pattern")?;
                if self.erroneous_type_pattern(value, PatternSite::Instanceof(*site), local)? {
                    self.code.op(0x03, 1);
                    return Ok(Type::Boolean);
                }
                if let Some(source) = self.type_test_operand(value, ty, Some(local), *site)? {
                    return self.erased_test_value(&source, ty);
                }
                let class = ty.class_name().ok_or("pattern requires a reference type")?;
                self.code.indexed(0xc1, self.pool.class(&class), 0);
                Ok(Type::Boolean)
            }
            // javac's Lower keeps only the right operand after a constant that does not decide.
            Expr::And(a, b, _) | Expr::Or(a, b, _)
                if self.lowered_condition(a)? == Some(matches!(expr, Expr::And(..)))
                    && self
                        .probe_value_type(b)
                        .is_some_and(|t| operators::boolean(&t)) =>
            {
                let ty = self.target_expr(b, &Type::Boolean)?;
                self.convert(&ty, &Type::Boolean)?;
                Ok(Type::Boolean)
            }
            Expr::Compare(..) | Expr::And(..) | Expr::Or(..) | Expr::Matches(..) => {
                self.boolean_value(expr)
            }
            Expr::Unary(UnaryOp::Not, operand, _)
                if matches!(
                    operand.without_negations(),
                    Expr::Compare(..)
                        | Expr::And(..)
                        | Expr::Or(..)
                        | Expr::Matches(..)
                        | Expr::Switch(..)
                        | Expr::Conditional(..)
                ) =>
            {
                self.boolean_value(expr)
            }
            Expr::Unary(op, value, site) => self.unary_value(*op, value, *site),
            Expr::Binary(lhs, BinaryOp::Add, rhs, site) => self.add(lhs, rhs, *site),
            Expr::Binary(lhs, op, rhs, site) => {
                let lhs = self.expr(lhs)?;
                self.binary_value(lhs, *op, rhs, *site, false)
            }
        }
    }

    fn binary_value(
        &mut self,
        lhs: Type,
        op: BinaryOp,
        rhs: &Expr,
        site: OperatorSite,
        compound: bool,
    ) -> Result<Type> {
        if op == BinaryOp::Add {
            return self.add_value(lhs, rhs, site, compound);
        }
        let promotes = !matches!(op, BinaryOp::Shift(_));
        let (left, declared_right) = self.binary_operands(
            lhs.clone(),
            rhs,
            promotes.then_some(site.right),
            |ctx, left, right| {
                let left = ctx.unbox_operand(left)?;
                Ok(if promotes {
                    ctx.promote_left(&left, right)
                } else {
                    left
                })
            },
        )?;
        let right = self.unbox_operand(&declared_right)?;
        if !operators::OperatorKind::of(op).accepts(&left, &right) {
            self.note_failed_operand(rhs, site.right);
            let recovery = self.reject_binary(
                op.symbol(),
                site.operator,
                [
                    operators::Operand {
                        declared: &lhs,
                        stacked: &left,
                        offset: site.left,
                    },
                    operators::Operand {
                        declared: &declared_right,
                        stacked: &right,
                        offset: site.right,
                    },
                ],
                compound,
            )?;
            self.code.default_value(&recovery);
            return Ok(recovery);
        }
        let offset = site.right;
        if self.classes.lint_divzero
            && self.pool.emitting
            && matches!(op, BinaryOp::Div | BinaryOp::Rem)
            && left.numeric()
            && left.numeric_kind() <= 1
            && right.numeric()
            && right.numeric_kind() <= 1
            && let Some(value) = self.constant(rhs)?
            && (value.as_int() == Some(0) || matches!(value, crate::constant::Constant::Long(0)))
        {
            self.classes
                .warnings
                .borrow_mut()
                .push(crate::lint::Warning {
                    offset,
                    kind: crate::lint::WarningKind::DivisionByZero,
                });
        }
        let opcode = match op {
            BinaryOp::BitAnd | BinaryOp::BitOr | BinaryOp::BitXor => {
                let opcode = match op {
                    BinaryOp::BitAnd => 0x7e,
                    BinaryOp::BitOr => 0x80,
                    _ => 0x82,
                };
                if left == Type::Boolean && right == Type::Boolean {
                    self.code.op(opcode, -1);
                    return Ok(Type::Boolean);
                }
                opcode
            }
            BinaryOp::Sub => 0x64,
            BinaryOp::Mul => 0x68,
            BinaryOp::Div => 0x6c,
            BinaryOp::Rem => 0x70,
            BinaryOp::Shift(shift) => return self.shift_value(left, shift, right),
            BinaryOp::Add => unreachable!(),
        };
        self.arithmetic(&left, &right, opcode)
    }

    fn shift_value(&mut self, left: Type, op: Shift, right: Type) -> Result<Type> {
        self.convert_numeric(&right, &Type::Int);
        let opcode = match op {
            Shift::Left => 0x78,
            Shift::Right => 0x7a,
            Shift::UnsignedRight => 0x7c,
        };
        self.code.op(opcode + left.numeric_kind(), -1);
        Ok(if left == Type::Long {
            Type::Long
        } else {
            Type::Int
        })
    }
    fn convert_numeric(&mut self, from: &Type, to: &Type) {
        if from.numeric_kind() != to.numeric_kind()
            && let Some(value) = self.code.take_constant_push()
        {
            let ty = value.ty();
            if self.code.numeric_constant(value.clone(), to, self.pool) {
                return;
            }
            self.code.numeric_constant(value, &ty, self.pool);
        }
        let opcode = match (from.numeric_kind(), to.numeric_kind()) {
            (0, 1) => 0x85,
            (0, 2) => 0x86,
            (0, 3) => 0x87,
            (1, 0) => 0x88,
            (1, 2) => 0x89,
            (1, 3) => 0x8a,
            (2, 0) => 0x8b,
            (2, 1) => 0x8c,
            (2, 3) => 0x8d,
            (3, 0) => 0x8e,
            (3, 1) => 0x8f,
            (3, 2) => 0x90,
            _ => return,
        };
        self.code.op(opcode, to.width() - from.width());
    }
    fn promote(&mut self, left: &Type, right: &Type) -> Result<Type> {
        if !left.numeric() || !right.numeric() {
            return Err("expected numeric operands".into());
        }
        let kind = left.numeric_kind().max(right.numeric_kind());
        let target = [Type::Int, Type::Long, Type::Float, Type::Double][kind as usize].clone();
        if left.numeric_kind() < kind {
            let slot = self.scratch_slot();
            self.code.store(slot, right)?;
            self.convert_numeric(left, &target);
            self.code.load(slot, right)?;
        }
        self.convert_numeric(right, &target);
        Ok(target)
    }
    /// Converts the stacked left operand to the promoted type before the right one is evaluated,
    /// as javac's `Gen.visitBinary` does.
    fn promote_left(&mut self, left: &Type, right: &Type) -> Type {
        let right = conversions::unboxed(right).unwrap_or_else(|| right.clone());
        if !left.numeric() || !right.numeric() || left.numeric_kind() >= right.numeric_kind() {
            return left.clone();
        }
        let target = [Type::Int, Type::Long, Type::Float, Type::Double]
            [right.numeric_kind() as usize]
            .clone();
        self.convert_numeric(left, &target);
        target
    }
    fn arithmetic(&mut self, left: &Type, right: &Type, opcode: u8) -> Result<Type> {
        let ty = self.promote(left, right)?;
        self.code.op(opcode + ty.numeric_kind(), -ty.width());
        Ok(ty)
    }
    fn declare_local(&mut self, local: &LocalDecl, ty: &Type, initialized: bool) -> Result<usize> {
        self.check_declared_type(ty, Some(TypeUseSite::At(local.name_offset)))?;
        self.declare_checked_local(local, ty, initialized)
    }
    fn declare_checked_local(
        &mut self,
        local: &LocalDecl,
        ty: &Type,
        initialized: bool,
    ) -> Result<usize> {
        self.check_unique_local(&local.name, Some(local.name_offset), false)?;
        Ok(self.push_declared_local(local, ty, initialized))
    }
    fn push_declared_local(&mut self, local: &LocalDecl, ty: &Type, initialized: bool) -> usize {
        let slot = self.push_local(&local.name, ty);
        if local.erroneous_type {
            self.erroneous_locals.insert(self.locals.len() - 1);
        }
        if !initialized {
            self.finals.unassigned.insert(local.name.clone());
        }
        if local.readonly {
            let error = if initialized {
                AssignmentError::FinalLocal
            } else {
                AssignmentError::AlreadyAssigned
            };
            self.final_locals
                .insert(local.name.clone(), (self.loops.len(), error));
            if initialized {
                self.finals.local_writes.insert(local.name.clone());
            }
        }
        slot
    }
    fn check_binding(&mut self, local: &LocalDecl) -> Result<()> {
        if local.name == "_" {
            return Ok(());
        }
        self.check_unique_local(&local.name, Some(local.name_offset), true)
    }
    /// Stores a pattern variable approved by `check_binding`.
    fn store_binding(&mut self, local: &LocalDecl, ty: &Type) -> Result<()> {
        self.pending_alias = self.hoisted_slot(local.name_offset);
        let slot = self.push_declared_local(local, ty, true);
        self.declared_bindings
            .insert(local.name_offset, (ty.clone(), slot));
        self.match_bindings.insert(self.locals.len() - 1);
        // A `var` component of a type that doesn't resolve has javac's type none.
        if local.ty.is_none()
            && self.classes.recover_missing
            && let Some(name) = ty.class_name()
            && self.classes.find(&name)?.is_none()
        {
            self.none_locals.insert(self.locals.len() - 1);
        }
        self.store_declared_local(local, ty, true, slot, self.locals.len())
    }
    fn warn_inferred_type(&self, ty: &Type, offset: usize) -> Result<()> {
        if !self.pool.emitting || self.probing_types || self.classes.compiler_level < 23 {
            return Ok(());
        }
        if let Some(name) = ty.declared_name()
            && let Some(class) = self.classes.find(name)?
        {
            crate::lint::api::qualifier(self.classes, self.class, class, Some(offset));
        }
        match ty {
            Type::Array(element) | Type::Extends(element) | Type::Super(element) => {
                self.warn_inferred_type(element, offset)?
            }
            Type::Parameterized(_, args) => {
                for arg in args {
                    self.warn_inferred_type(arg, offset)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn store_local(&mut self, local: &LocalDecl, ty: &Type, initialized: bool) -> Result<()> {
        if local.ty.is_none() {
            self.warn_inferred_type(ty, local.type_offset)?;
        }
        let slot = self.declare_local(local, ty, initialized)?;
        self.store_declared_local(local, ty, initialized, slot, self.locals.len())
    }

    fn store_declared_local(
        &mut self,
        local: &LocalDecl,
        ty: &Type,
        initialized: bool,
        slot: usize,
        depth: usize,
    ) -> Result<()> {
        let blank_default = (!initialized && local.ty.is_some()).then(|| {
            let at = self.code.position();
            self.code.default_value(ty);
            at
        });
        self.code.store(slot, ty)?;
        if initialized && self.classes.debug.vars {
            self.code.start_local(depth, slot, &local.name, ty);
        }
        if !local.annotations.is_empty() || !initialized {
            self.scoped_locals.push(ScopedLocal {
                depth,
                start: self.code.position(),
                slot,
                declaration: local.clone(),
                blank_default,
            });
        }
        Ok(())
    }
    fn close_scoped_locals(&mut self, scope: usize) -> Result<()> {
        let keep = self
            .scoped_locals
            .iter()
            .rposition(|local| local.depth <= scope);
        self.finish_scoped_locals(keep.map_or(0, |index| index + 1))
    }
    fn finish_scoped_locals(&mut self, keep: usize) -> Result<()> {
        while self.scoped_locals.len() > keep {
            let local = self.scoped_locals.pop().unwrap();
            if let Some(default) = local.blank_default {
                self.code.blank_scope(
                    default..local.start,
                    local.slot,
                    self.frame_index(local.depth - 1),
                    self.classes.debug.vars || !local.declaration.annotations.is_empty(),
                );
                if self.classes.debug.vars {
                    let ty = local
                        .declaration
                        .ty
                        .as_ref()
                        .expect("blank local requires a type");
                    self.code
                        .local_range(local.start, local.slot, &local.declaration.name, ty);
                }
            }
            if !local.declaration.annotations.is_empty() {
                self.code.annotate_local(
                    &local.declaration,
                    (local.start, local.slot),
                    classfile::LocalTarget::Variable,
                    self.pool,
                    AnnotationScope::new(self.class, self.method.flags),
                    self.classes,
                )?;
            }
        }
        Ok(())
    }
    fn check_local_write(&mut self, name: &str, offset: Option<usize>) -> Result<()> {
        if let Some(sites) = self.lambda_inputs.get_mut(name) {
            if let Some(&(_, error)) = self.final_locals.get(name) {
                return self.assignment_error(error, name, offset);
            }
            sites.extend(offset.map(|p| (p, CaptureKind::Lambda)));
            self.lambda_input_writes.extend(offset);
            self.reassigned.insert(name.into());
            return Ok(());
        }
        if self.method.final_params.contains(name) {
            self.assignment_error(AssignmentError::FinalParameter, name, offset)
        } else if self.resources.iter().any(|r| {
            r.resource_name.as_deref() == Some(name)
                && r.resource_slot() == self.slot(name).map(|(slot, _)| slot)
        }) {
            self.assignment_error(AssignmentError::Resource, name, offset)
        } else {
            self.record_write(name, offset)
        }
    }
    fn check_blank_field_write(
        &mut self,
        name: &str,
        offset: Option<usize>,
        conditional: bool,
    ) -> Result<()> {
        // A compact constructor's own field assignments were already rejected by attribution.
        if offset.is_none()
            && self
                .method
                .source_span
                .as_deref()
                .is_some_and(|s| s.compact_constructor)
        {
            return Ok(());
        }
        if self.finals.possible.contains(name) || (conditional && self.lambda_site.is_none()) {
            self.assignment_error(AssignmentError::AlreadyAssigned, name, offset)?;
        } else if self.lambda_site.is_some() {
            self.final_write_sites.push(FinalWriteSite {
                field: true,
                name: name.into(),
                offset,
                first_repeating_loop: self.finals.first_repeating_loop,
            });
        }
        Ok(())
    }
    fn record_write(&mut self, name: &str, offset: Option<usize>) -> Result<()> {
        let blank_final = matches!(
            self.final_locals.get(name),
            Some((_, AssignmentError::AlreadyAssigned))
        );
        let first = (self.finals.unassigned.contains(name) || blank_final)
            && self.finals.local_writes.insert(name.to_owned());
        if blank_final && first {
            self.final_write_sites.push(FinalWriteSite {
                field: false,
                name: name.into(),
                offset,
                first_repeating_loop: self.finals.first_repeating_loop,
            });
        }
        if first {
            for writes in &mut self.protected_writes {
                writes.local_writes.insert(name.to_owned());
            }
            return Ok(());
        }
        if let Some(&(_, error)) = self.final_locals.get(name) {
            return self.assignment_error(error, name, offset);
        }
        self.mark_reassigned(name)
    }

    fn capture_error(&mut self, name: &str, kind: CaptureKind, offset: usize) -> Result<()> {
        self.flow_issue(
            Some(offset),
            BodyError::InvalidCapture(kind, name.into()),
            || kind.message(name, false),
        )
    }

    fn mark_reassigned(&mut self, name: &str) -> Result<()> {
        self.reassigned.insert(name.into());
        if let Some(sites) = self.capture_uses.remove(name) {
            for (offset, kind) in sites {
                self.capture_error(name, kind, offset)?;
            }
        }
        Ok(())
    }

    fn remember_capture(
        &mut self,
        name: &str,
        sites: impl Iterator<Item = (usize, CaptureKind)>,
    ) -> Result<()> {
        if let Some(input) = self.lambda_inputs.get_mut(name) {
            input.extend(sites);
        } else if self.reassigned.contains(name) {
            for (offset, kind) in sites {
                self.capture_error(name, kind, offset)?;
            }
        } else {
            self.capture_uses
                .entry(name.into())
                .or_default()
                .extend(sites);
        }
        Ok(())
    }

    fn array_index(&mut self, base: &Expr, index: &Expr, site: usize) -> Result<Option<Type>> {
        self.array_address(base, index, site, None)
    }
    /// With `parts`, a boxed element's array and index become `LvalPart`s like javac's
    /// `Lower.abstractLval`.
    fn array_address(
        &mut self,
        base: &Expr,
        index: &Expr,
        site: usize,
        parts: Option<&mut Vec<updates::LvalPart>>,
    ) -> Result<Option<Type>> {
        let start = self.code.position();
        let array = self.expr(base)?;
        let element = match &array {
            Type::Array(element) => element.as_ref(),
            Type::Null if self.discard_failed_value(base, &array) => {
                self.checked_expr(index, &Type::Int)?;
                self.discard(&Type::Int);
                return Ok(None);
            }
            _ => {
                self.report_body_error(site, BodyError::ArrayRequired(array.clone()))?;
                self.discard(&array);
                self.checked_expr(index, &Type::Int)?;
                self.discard(&Type::Int);
                return Ok(None);
            }
        };
        if let Some(parts) = parts
            && conversions::unboxed(element).is_some()
            && let Some(array_part) = self.abstract_rval(base, start, &array)?
        {
            let start = self.code.position();
            self.checked_expr(index, &Type::Int)?;
            if let Some(index_part) = self.abstract_rval(index, start, &Type::Int)? {
                array_part.load(self)?;
                index_part.load(self)?;
                parts.extend([array_part, index_part]);
                return Ok(Some(element.clone()));
            }
            return Err("index expression left no value".into());
        }
        if index.branches_on_stack() {
            self.code.hold_below(vec![Held::Value(array.clone())])?;
            let value = self.checked_expr(index, &Type::Int);
            self.code.release(1);
            value?;
        } else {
            self.checked_expr(index, &Type::Int)?;
        }
        Ok(Some(element.clone()))
    }
    fn class_literal_target(&mut self, lhs: &Expr, offset: usize) -> Result<Type> {
        let ty = self.expr(lhs)?;
        self.attribution_error(
            offset,
            BodyError::Assignment(AssignmentError::FinalStatic, "class".into()),
        );
        Ok(ty)
    }

    fn early_assignment_site(
        &self,
        receiver: Option<&Expr>,
        name: &str,
        offset: Option<usize>,
    ) -> Option<usize> {
        if !self.before_super || self.classes.compiler_level < 23 || self.lambda_site.is_some() {
            return None;
        }
        match receiver {
            Some(Expr::This(pos) | Expr::Super(None, pos)) => Some(*pos),
            Some(Expr::EnclosingThis(owner, pos) | Expr::Super(Some(owner), pos))
                if *owner == self.class.name =>
            {
                Some(*pos)
            }
            None if self
                .class
                .fields
                .iter()
                .any(|f| f.name == name && f.flags & STATIC == 0) =>
            {
                offset
            }
            _ => None,
        }
    }

    fn assignment(&mut self, lhs: &Expr, rhs: &LocatedExpr, site: Option<usize>) -> Result<Type> {
        if let Expr::ClassLiteral(_, Some(offset)) = lhs {
            let ty = self.class_literal_target(lhs, *offset)?;
            self.code.op(0x57, -1);
            self.located_assignment(rhs, &ty)?;
            if site.is_none() {
                self.code.op(0x57, -1);
            }
            return Ok(ty);
        }
        let keep = site.is_some();
        if let Expr::Index(base, index, site) = lhs {
            let Some(element) = self.array_index(base, index, *site)? else {
                self.check_erroneous_initializer(&rhs.expr)?;
                if keep {
                    self.code.default_value(&Type::Null);
                }
                return Ok(Type::Null);
            };
            if rhs.expr.branches_on_stack() {
                let array = element.clone().array_of(1);
                self.code
                    .hold_below(vec![Held::Value(array), Held::Value(Type::Int)])?;
                let value = self.located_assignment(rhs, &element);
                self.code.release(2);
                value?;
            } else {
                self.located_assignment(rhs, &element)?;
            }
            if keep {
                self.code.op(
                    if element.width() == 2 { 0x5e } else { 0x5b },
                    element.width(),
                );
            }
            self.code.array_store(&element);
            return Ok(element);
        }
        if let Expr::Name(name, _) = lhs
            && self.slot(name).is_none()
            && self.inferring_reference(name)?
        {
            let ty = self.expr(&rhs.expr)?;
            if !keep && ty.width() > 0 {
                self.code
                    .op(if ty.width() == 2 { 0x58 } else { 0x57 }, -ty.width());
            }
            return Ok(ty);
        }
        // javac's CaptureAnalyzer scans the value before `letInit` checks a local target.
        let local = matches!(lhs, Expr::Name(name, _) if self.slot(name).is_some());
        if !local {
            self.guard_assignment(lhs)?;
        }
        let (receiver, name) = match lhs {
            Expr::Name(name, _) => {
                if let Some((slot, ty)) = self.slot(name) {
                    // AssignAnalyzer checks a blank final after the right side.
                    let blank_final = !self.lambda_inputs.contains_key(name.as_str())
                        && !self.erroneous_local(name)
                        && matches!(
                            self.final_locals.get(name.as_str()),
                            Some((_, AssignmentError::AlreadyAssigned))
                        );
                    if !blank_final {
                        self.check_local_write(name, lhs.member_offset())?;
                    }
                    if self.erroneous_local(name) {
                        self.check_erroneous_initializer(&rhs.expr)?;
                        self.guard_assignment(lhs)?;
                        if keep {
                            self.code.default_value(&Type::Null);
                        }
                        self.failed_value_site = site;
                        return Ok(Type::Null);
                    }
                    self.located_assignment(rhs, &ty)?;
                    self.guard_assignment(lhs)?;
                    if blank_final {
                        self.check_local_write(name, lhs.member_offset())?;
                    }
                    self.finals.unassigned.remove(name);
                    if keep {
                        self.code
                            .op(if ty.width() == 2 { 0x5c } else { 0x59 }, ty.width());
                    }
                    if self
                        .scoped_locals
                        .iter()
                        .any(|local| local.blank_default.is_some() && local.slot == slot)
                    {
                        self.code.blank_store(slot);
                    }
                    self.code.store(slot, &ty)?;
                    return Ok(ty);
                }
                (None, name)
            }
            Expr::Field(receiver, name, _) => (Some(receiver.as_ref()), name),
            _ => return Err("expected local or field on left side of assignment".into()),
        };
        let offset = lhs.member_offset();
        let early = self.early_assignment_site(receiver, name, offset);
        let feature_disabled = self.classes.source_level < 25 && !self.classes.preview;
        if let Some(pos) = early
            && feature_disabled
        {
            self.attribution_error(pos, BodyError::FlexibleConstructorsDisabled);
        }
        let before_super = self.before_super;
        if early.is_some() {
            self.before_super = false;
        }
        let target = self.field_access(receiver, name, offset, FieldUse::Write);
        self.before_super = before_super;
        let target = target?;
        let captured = target.capture();
        if let Some(c) = captured {
            self.capture_access(c, offset, true, false);
        }
        if matches!(target, Member::Missing) {
            if let Some(field) = self.inaccessible_write.take() {
                self.located_assignment(rhs, &field)?;
                if !keep && field.width() > 0 {
                    self.code
                        .op(if field.width() == 2 { 0x58 } else { 0x57 }, -field.width());
                }
                return Ok(field);
            }
            let ty = self.expr(&rhs.expr)?;
            self.failed_value_site = site;
            if !keep && ty.width() > 0 {
                self.code
                    .op(if ty.width() == 2 { 0x58 } else { 0x57 }, -ty.width());
            }
            return Ok(ty);
        }
        if matches!(target, Member::ArrayLength) {
            self.assignment_error(AssignmentError::FinalLocal, name, offset)?;
            self.code.op(0x57, -1);
            self.located_assignment(rhs, &Type::Int)?;
            if !keep {
                self.code.op(0x57, -1);
            }
            return Ok(Type::Int);
        }
        let (index, field, owner, value_type) = target.writable()?;
        let early_instance = early.is_some() && field.flags & STATIC == 0;
        let blank_final = captured.is_none() && self.blank_final_target(field, receiver, offset);
        if captured.is_none() && field.flags & FINAL != 0 && !blank_final {
            let error = if field.flags & STATIC != 0 {
                AssignmentError::FinalStatic
            } else {
                AssignmentError::FinalLocal
            };
            self.assignment_error(error, name, offset)?;
        } else if early_instance && let Some(site) = offset {
            if !self.class.fields.iter().any(|f| std::ptr::eq(f, field)) {
                self.attribution_error(site, BodyError::BeforeConstructor(name.clone()));
            } else if field.initializer.is_some() && (!feature_disabled || early != offset) {
                self.attribution_error(site, BodyError::InitializedBeforeConstructor(name.clone()));
            }
        }
        if matches!(index, FieldRef::Bridged(..)) {
            // Lower numbers the access method as it translates the left side.
            self.reserve_access(|ctx| {
                ctx.field_access_index(index, field, true);
            });
        }
        if early_instance && rhs.expr.branches() {
            self.code.op(0x57, -1);
            self.field_assignment_value(rhs, &value_type, &field.ty)?;
            self.code.op(0x2a, 1);
            self.code.move_receiver_below(&field.ty);
        } else if field.flags & STATIC == 0 && rhs.expr.branches_on_stack() {
            self.code
                .hold_below(vec![Held::Value(Type::Object(owner.name.clone()))])?;
            let value = self.field_assignment_value(rhs, &value_type, &field.ty);
            self.code.release(1);
            value?;
        } else {
            self.field_assignment_value(rhs, &value_type, &field.ty)?;
        }
        if field.flags & FINAL != 0 {
            if blank_final {
                self.check_blank_field_write(name, offset, self.conditional)?;
            }
            self.finals.record(name);
            for writes in &mut self.protected_writes {
                writes.possible.insert(name.clone());
            }
        }
        let bridged = matches!(index, FieldRef::Bridged(..));
        if keep && !bridged {
            let op = match (field.flags & STATIC != 0, field.ty.width()) {
                (true, 1) => 0x59,
                (true, _) => 0x5c,
                (false, 1) => 0x5a,
                (false, _) => 0x5d,
            };
            self.code.op(op, field.ty.width());
        }
        self.emit_field(index, field, true);
        if bridged && !keep {
            self.discard(&field.ty);
        }
        let result = value_type.read_type();
        if keep && result.descriptor() != field.ty.descriptor() {
            self.read_cast(&result, &field.ty, site)?;
        }
        Ok(result)
    }
    fn initializer(&mut self, body: &[Statement], offset: usize) -> Result<bool> {
        self.in_initializer_block = true;
        let lower = protected::enter_lower_member(self.classes, self.class, offset);
        let normal = self.handler_block(body)?;
        drop(lower);
        self.in_initializer_block = false;
        if !normal {
            self.flow_issue(Some(offset), BodyError::InitializerCompletion, || {
                "initializer must complete normally".into()
            })?;
        }
        Ok(normal)
    }

    fn invalid_exit(&mut self, offset: Option<usize>, key: &str, message: &str) -> Result<bool> {
        if self.probing_types {
            return Ok(false);
        }
        if let Some((errors, offset)) = self.diagnostics.as_deref_mut().zip(offset) {
            errors.push(BodyDiagnostic {
                offset,
                kind: BodyError::Invocation(format!("compiler.err.{key}")),
            });
            Ok(false)
        } else {
            Err(message.into())
        }
    }
    fn unreachable_statement(&mut self, offset: Option<usize>) -> Result<()> {
        self.flow_issue(offset, BodyError::UnreachableStatement, || {
            "unreachable statement".into()
        })
    }
    fn statements(&mut self, statements: &[Statement]) -> Result<bool> {
        let mut falls_through = true;
        let mut unreachable = false;
        let dead_code = self.dead_code;
        for statement in statements {
            // javac adds a compact constructor's field assignments after flow analysis.
            if !falls_through
                && statement.offset.is_none()
                && matches!(statement.kind, Stmt::Assign(..))
                && self
                    .method
                    .source_span
                    .as_ref()
                    .is_some_and(|s| s.compact_constructor)
            {
                break;
            }
            let reachability = if !falls_through {
                self.dead_code = true;
                let first = match &statement.kind {
                    Stmt::Locals(locals) => locals.first().unwrap_or(statement),
                    _ => statement,
                };
                let offset = match &first.kind {
                    Stmt::Local(local, _) => Some(local.name_offset),
                    _ => statement.offset,
                };
                if !unreachable {
                    // AssignAnalyzer's `markDead` makes every variable assigned in dead code.
                    let blank_fields = self
                        .class
                        .fields
                        .iter()
                        .filter(|f| self.tracks_final(f))
                        .map(|f| f.name.clone())
                        .collect::<Vec<_>>();
                    self.finals.first_repeating_loop = self.next_loop;
                    self.finals.unassigned.clear();
                    self.finals.possible.clear();
                    self.finals.local_writes.clear();
                    self.finals.definite.extend(blank_fields);
                }
                unreachable = true;
                self.unreachable_statement(offset)
            } else {
                Ok(())
            };
            let skipped = !falls_through && matches!(statement.kind, Stmt::Empty);
            // javac's genStat skips statements that start in dead code.
            let dead = !self.code.alive();
            self.code.skipped += u32::from(dead);
            let result = self.statement(statement);
            self.code.skipped -= u32::from(dead);
            falls_through = result? && !skipped;
            reachability?;
        }
        self.dead_code = dead_code;
        Ok(falls_through
            && (!unreachable
                || self.lambda_site.is_some()
                || self
                    .inferred_returns
                    .as_ref()
                    .is_some_and(|r| r.mode == probes::ReturnMode::Shape)))
    }
    /// Like `block`, but a statement without return expressions that fails to attribute is
    /// skipped, as javac attributes the rest of a lambda body after an error.
    fn tolerant_block(&mut self, statements: &[Statement]) -> Result<bool> {
        let scope = self.locals.len();
        let mut falls_through = true;
        for statement in statements {
            let one = std::slice::from_ref(statement);
            let mut returns = vec![];
            specificity::return_expressions(one, &mut returns);
            match self.statements(one) {
                Ok(flows) => falls_through = flows,
                Err(_) if returns.is_empty() => {}
                Err(error) => return Err(error),
            }
        }
        self.close_block(scope)?;
        Ok(falls_through)
    }
    fn block(&mut self, statements: &[Statement]) -> Result<bool> {
        let scope = self.locals.len();
        let falls_through = self.statements(statements)?;
        self.close_block(scope)?;
        Ok(falls_through)
    }
    /// A block that TransPatterns gives its own MatchException handler: a `try` body or an
    /// initializer block.
    fn handler_block(&mut self, statements: &[Statement]) -> Result<bool> {
        let scope = self.locals.len();
        let enclosing = self.code.record_accessors.replace(Vec::new());
        let falls_through = self.statements(statements)?;
        self.close_block(scope)?;
        self.finish_record_region(scope, falls_through)?;
        self.code.record_accessors = enclosing;
        Ok(falls_through)
    }
    /// Runs `f` in a new javac scope starting at `start` in `locals`.
    fn scoped<T>(&mut self, start: usize, f: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        let outer = std::mem::replace(&mut self.binding_scope, start);
        let result = f(self);
        self.binding_scope = outer;
        result
    }
    fn close_block(&mut self, scope: usize) -> Result<()> {
        // javac's `endScopes` reads the position for a local whose live range a store opened,
        // which keeps a preceding `goto`.
        let reads_position = (scope.min(self.locals.len())..self.locals.len()).any(|i| {
            let name = &self.locals[i].0;
            if name.starts_with('<') || self.virtual_locals.get(name) == Some(&i) {
                return false;
            }
            match self.scoped_locals.iter().rev().find(|l| l.depth == i + 1) {
                Some(local) if local.blank_default.is_some() => {
                    self.code.stores_since(local.start, local.slot)
                }
                _ => true,
            }
        });
        if reads_position {
            self.code.resolve_pending();
        }
        self.close_scoped_locals(scope)?;
        self.code.close_locals(scope);
        self.forget_aliases_from(scope);
        for (n, _) in self.locals.drain(scope..) {
            self.finals.unassigned.remove(&n);
        }
        Ok(())
    }
    /// Loop bindings remain visible after the loop, so hide the initializer variables instead.
    fn for_with_init(&mut self, statements: &[Statement]) -> Result<bool> {
        let (lp, init) = statements.split_last().expect("for has a loop");
        let scope = self.locals.len();
        self.statements(init)?;
        let inner = self.locals.len();
        let falls_through = self.statements(std::slice::from_ref(lp))?;
        if self.locals.len() == inner {
            self.close_block(scope)?;
            return Ok(falls_through);
        }
        self.code.close_local_range(scope, inner);
        for (name, _) in &mut self.locals[scope..inner] {
            self.finals.unassigned.remove(name);
            *name = "<for>".into();
        }
        Ok(falls_through)
    }
    fn land(&mut self, branch: usize) -> Result<()> {
        // javac's `Code.resolve` drops a `goto` to the next instruction.
        if self.code.elide_goto(branch) {
            return Ok(());
        }
        self.code.land(branch, self.frame_locals())
    }
    /// javac's `Code.entryPoint` reads the position at the loop start.
    fn loop_head(&mut self) -> usize {
        self.code.resolve_pending();
        self.code.enter();
        self.code.mark(self.frame_locals())
    }
    /// javac resolves the back edge to the loop start, which fixes the position after it.
    fn back_edge(&mut self, head: usize) -> Result<()> {
        let alive = self.code.alive();
        let back = self.code.jump(0xa7, 0);
        self.code.patch_jump(back, head)?;
        if alive {
            self.code.fix_position();
        }
        Ok(())
    }
    fn jump_target(&self) -> JumpTarget {
        JumpTarget {
            exits: vec![],
            reachable_break: false,
            switch: false,
            finals: None,
            resources: self.resources.len(),
            yields: self.yields.len(),
        }
    }
    fn finish_break_target(&mut self, falls: bool) -> Result<bool> {
        let target = self.breaks.pop().unwrap();
        self.finish_jumps(target, falls)
    }
    fn finish_jumps(&mut self, target: JumpTarget, falls: bool) -> Result<bool> {
        self.land_all(target.exits)?;
        if let Some(state) = target.finals {
            if falls {
                self.finals.merge(state);
            } else {
                self.finals = state;
            }
            Ok(true)
        } else {
            Ok(falls)
        }
    }
    fn impossible_loop_exit(&mut self) {
        if self.lambda_site.is_some() && self.initializer_static.is_some() {
            self.finals = self.enter_condition_arm(Some(true), false);
        }
    }
    fn begin_loop_writes(&mut self) -> LoopWrites {
        let id = self.next_loop;
        self.next_loop += 1;
        LoopWrites {
            id,
            first_site: self.final_write_sites.len(),
            flow_errors: self.flow_errors,
        }
    }
    fn check_loop_backedge(&mut self, before: &HashSet<String>, writes: &LoopWrites) -> Result<()> {
        let mut invalidated = Vec::new();
        for name in self.finals.local_writes.difference(before) {
            if self.slot(name).is_none() {
                continue;
            }
            if self.final_locals.contains_key(name) {
                continue;
            }
            invalidated.push(name.clone());
        }
        for name in invalidated {
            self.mark_reassigned(&name)?;
        }
        // AssignAnalyzer repeats a loop body only if the first pass reported nothing.
        let sites = if self.flow_errors == writes.flow_errors {
            writes.first_site..self.final_write_sites.len()
        } else {
            0..0
        };
        for i in sites {
            let site = &self.final_write_sites[i];
            let name = &site.name;
            if writes.id < site.first_repeating_loop {
                continue;
            }
            let repeats = if site.field {
                self.finals.possible.contains(name)
            } else {
                !before.contains(name)
                    && self.finals.local_writes.contains(name)
                    && self.slot(name).is_some()
                    && self
                        .final_locals
                        .get(name)
                        .is_some_and(|(depth, _)| *depth <= self.loops.len())
            };
            if repeats {
                let name = name.clone();
                self.assignment_error(AssignmentError::AssignedInLoop, &name, site.offset)?;
            }
        }
        Ok(())
    }
    /// Loop whose condition introduces bindings when false. They remain visible after the loop if
    /// no `break` exits it.
    fn exit_binding_loop(
        &mut self,
        test: &Expr,
        body: &[Statement],
        updates: &[Statement],
    ) -> Result<bool> {
        let scope = self.locals.len();
        let head = self.loop_head();
        let writes = self.begin_loop_writes();
        let writes_before = self.finals.local_writes.clone();
        let enter = self.condition_jumps(test, true)?;
        let exit = self.code.jump(0xa7, 0);
        self.code.close_locals(scope);
        let bindings = self.hide_bindings(scope);
        let exit_finals = std::mem::replace(&mut self.finals, enter.taken);
        self.land_all(enter.jumps)?;
        let before = std::mem::replace(&mut self.conditional, true);
        if self.scoped(scope, |s| s.loop_body_and_updates(body, updates))? {
            self.check_loop_backedge(&writes_before, &writes)?;
            self.back_edge(head)?;
        }
        self.conditional = before;
        self.truncate_locals(scope);
        self.finals = exit_finals;
        if !self.loop_breaks() {
            self.restore_bindings(scope, bindings);
        }
        self.land(exit)?;
        self.finish_break_target(true)
    }
    /// Whether a labeled or unlabeled `break` targets the loop now ending.
    fn loop_breaks(&self) -> bool {
        let loop_index = self.loops.len();
        self.breaks.last().unwrap().reachable_break
            || self
                .labels
                .last()
                .filter(|l| l.loop_index == Some(loop_index))
                .is_some_and(|l| l.exit.reachable_break)
    }
    /// Exposes condition bindings after the statement when the relevant path cannot complete
    /// normally.
    fn restore_bindings(&mut self, scope: usize, bindings: Vec<HiddenBinding>) {
        for (i, binding) in bindings.into_iter().enumerate() {
            self.pending_alias = binding.alias;
            let slot = self.push_local(&binding.name, &binding.ty);
            if binding.erroneous {
                self.erroneous_locals.insert(scope + i);
            }
            if self.classes.debug.vars {
                self.code
                    .start_local(scope + i + 1, slot, &binding.name, &binding.ty);
            }
            if let Some(readonly) = binding.readonly {
                self.final_locals.insert(binding.name.clone(), readonly);
                self.finals.local_writes.insert(binding.name.clone());
            }
            if let Some(captures) = binding.captures {
                self.capture_uses.insert(binding.name.clone(), captures);
            }
            if binding.reassigned {
                self.reassigned.insert(binding.name);
            }
        }
    }
    /// Removes condition bindings from scope while compiling branches where they are invisible.
    /// Declares pattern variables again where the condition introduces them, on javac's hoisted slots.
    fn push_outcome_bindings(&mut self, bindings: &[&LocalDecl], matched: bool) {
        for local in bindings {
            let Some((ty, slot)) = self.declared_bindings.get(&local.name_offset).cloned() else {
                continue;
            };
            self.pending_alias = (slot != self.local_slots()).then_some(slot);
            let slot = self.push_declared_local(local, &ty, true);
            if matched {
                self.match_bindings.insert(self.locals.len() - 1);
            }
            if self.classes.debug.vars {
                self.code
                    .start_local(self.locals.len(), slot, &local.name, &ty);
            }
        }
    }
    /// Lands `jumps` with the frame of the arm where the condition's `bindings` hold.
    fn land_with_bindings(&mut self, jumps: Vec<usize>, bindings: &[&LocalDecl]) -> Result<()> {
        let scope = self.locals.len();
        for local in bindings {
            if let Some((ty, slot)) = self.declared_bindings.get(&local.name_offset).cloned() {
                self.pending_alias = (slot != self.local_slots()).then_some(slot);
                self.push_local(&local.name, &ty);
            }
        }
        self.land_all(jumps)?;
        self.locals.truncate(scope);
        self.forget_aliases_from(scope);
        Ok(())
    }
    fn hide_bindings(&mut self, scope: usize) -> Vec<HiddenBinding> {
        self.match_bindings.retain(|&i| i < scope);
        let aliases: Vec<_> = (scope..self.locals.len())
            .map(|i| self.slot_aliases.get(&i).copied())
            .collect();
        self.forget_aliases_from(scope);
        self.locals
            .split_off(scope)
            .into_iter()
            .enumerate()
            .map(|(i, (name, ty))| HiddenBinding {
                alias: aliases[i],
                erroneous: self.erroneous_locals.remove(&(scope + i)),
                readonly: self.final_locals.remove(&name),
                captures: self.capture_uses.remove(&name),
                reassigned: self.reassigned.remove(&name),
                name,
                ty,
            })
            .collect()
    }
    /// javac attributes `for` loop updates before the body and analyzes their flow afterward.
    fn loop_body_and_updates(&mut self, body: &[Statement], updates: &[Statement]) -> Result<bool> {
        let start = self.diagnostics.as_ref().map_or(0, |d| d.len());
        if !self.loop_body(body)? {
            return Ok(false);
        }
        let middle = self.diagnostics.as_ref().map_or(0, |d| d.len());
        self.block(updates)?;
        if let Some(diagnostics) = self.diagnostics.as_deref_mut() {
            let (flow, attribution): (Vec<_>, Vec<_>) = diagnostics
                .drain(middle..)
                .partition(|d| d.requires_flow_analysis());
            diagnostics.splice(start..start, attribution);
            diagnostics.extend(flow);
        }
        Ok(true)
    }
    fn loop_body(&mut self, body: &[Statement]) -> Result<bool> {
        self.loop_body_in(body, false)
    }
    /// With `variable`, the body shares javac's block with the enhanced `for` variable, whose end
    /// resolves pending jumps.
    fn loop_body_in(&mut self, body: &[Statement], variable: bool) -> Result<bool> {
        self.breaks.push(self.jump_target());
        self.loops.push(self.jump_target());
        let falls = self.block(body)?;
        if variable {
            self.code.resolve_pending();
        }
        let target = self.loops.pop().unwrap();
        self.finish_jumps(target, falls)
    }
    /// javac's `visitForeachLoop` attributes a `var` element type as a synthetic type tree, so an
    /// inaccessible class in it is reported (without a position before JDK 22).
    fn check_foreach_var_access(&mut self, local: &LocalDecl, element: &Type) -> Result<()> {
        if local.ty.is_none()
            && self.pool.emitting
            && !self.probing_types
            && let Some(error) = self.type_access_error(element, TypeAccess::Inferred)?
        {
            let error = if self.classes.compiler_level <= 21 {
                BodyError::ImplicitParameterType(Box::new(error))
            } else {
                error
            };
            self.attribution_error(local.type_offset, error);
        }
        Ok(())
    }

    fn for_each(
        &mut self,
        local: &LocalDecl,
        iterable: &LocatedExpr,
        offset: Option<usize>,
        body: &[Statement],
    ) -> Result<()> {
        let scope = self.locals.len();
        let failed = self.failed_value_site;
        let mut array = self.materialized_expr(&iterable.expr)?;
        if let Type::Capture(c) = &array
            && matches!(c.upper, Type::Array(_))
        {
            array = c.upper.clone();
        }
        let mut erroneous = array == Type::Null && self.failed_value_site != failed;
        // javac's `visitForeachLoop`: `checkNonVoid` at the loop, then the type at the expression.
        if !erroneous
            && let Some(site) = iterable.offset
            && !matches!(array, Type::Array(_))
            && (array == Type::Void
                || !array.reference()
                || generics::as_super(self.classes, &array, "java/lang/Iterable")?.is_none())
        {
            if array == Type::Void
                && let Some(offset) = offset
            {
                self.report_body_error(offset, BodyError::VoidNotAllowed)?;
            }
            self.report_body_error(site, BodyError::ForeachNotApplicable(array.clone()))?;
            match array.width() {
                0 => {}
                2 => self.code.op(0x58, -2),
                _ => self.code.op(0x57, -1),
            }
            self.code.op(0x01, 1);
            erroneous = true;
        }
        // An expression that already produced an error has javac's error type and is accepted as a
        // collection.
        if erroneous {
            let element = match &local.ty {
                Some(ty) => match conversions::wrapper(ty) {
                    Some((class, _)) => Type::Object(class.into()),
                    None => ty.clone(),
                },
                None => Type::Object("java/lang/Object".into()),
            };
            array = Type::Parameterized("java/lang/Iterable".into(), vec![element]);
        }
        let Type::Array(element) = &array else {
            return self.for_each_iterable(&array, local, body, erroneous, iterable.offset);
        };
        if !erroneous {
            self.check_foreach_var_access(local, element)?;
        }
        let ty = local.ty.as_ref().unwrap_or(element);
        // Like javac's Lower: `arr$ = expr, len$ = arr$.length, i$ = 0; i$ < len$; ++i$`.
        let array_slot = self.declare(&format!("<array:{scope}>"), &array)?;
        self.code.local(0x3a, array_slot, -1)?;
        let length_slot = self.declare(&format!("<length:{scope}>"), &Type::Int)?;
        self.code.local(0x19, array_slot, 1)?;
        self.code.op(0xbe, 0);
        self.code.local(0x36, length_slot, -1)?;
        let index_slot = self.declare(&format!("<index:{scope}>"), &Type::Int)?;
        self.code.integer(0, self.pool);
        self.code.local(0x36, index_slot, -1)?;
        let head = self.loop_head();
        self.code.local(0x15, index_slot, 1)?;
        self.code.local(0x15, length_slot, 1)?;
        let end = self.code.jump(0xa2, -2);
        self.code.local(0x19, array_slot, 1)?;
        self.code.local(0x15, index_slot, 1)?;
        self.code.array_load(element);
        if let Some(site) = iterable.offset {
            self.warn_assignment(element, ty, site, None)?;
        }
        self.convert_at(element, ty, iterable.offset, None)?;
        self.store_local(local, ty, true)?;
        let initial = self.finals.clone();
        let writes = self.begin_loop_writes();
        if self.loop_body_in(body, true)? {
            self.check_loop_backedge(&initial.local_writes, &writes)?;
            self.code.iinc(index_slot, 1)?;
            self.back_edge(head)?;
        }
        self.close_scoped_locals(scope)?;
        self.truncate_locals(scope);
        self.land(end)?;
        // javac's `endScopes` for the loop's synthetic locals reads the position.
        self.code.resolve_pending();
        self.finals = initial;
        self.finish_break_target(true)?;
        Ok(())
    }
    fn for_each_iterable(
        &mut self,
        collection: &Type,
        local: &LocalDecl,
        body: &[Statement],
        erroneous: bool,
        site: Option<usize>,
    ) -> Result<()> {
        if self.classes.compiler_level >= 23
            && self.pool.emitting
            && !self.probing_types
            && let Some(calls) = &self.classes.this_escape
        {
            calls
                .borrow_mut()
                .record_iterable(self.class, local.name_offset);
        }
        let element = match generics::as_super(self.classes, collection, "java/lang/Iterable")? {
            Some(Type::Parameterized(_, args)) if args.len() == 1 => {
                args.into_iter().next().unwrap().read_type()
            }
            Some(Type::Object(_)) => Type::Object("java/lang/Object".into()),
            _ => return Err("for-each requires an array or Iterable".into()),
        };
        if !erroneous {
            self.check_foreach_var_access(local, &element)?;
        }
        let ty = local.ty.as_ref().unwrap_or(&element);
        let scope = self.locals.len();
        let iterator = Type::Object("java/util/Iterator".into());
        let slot = self.declare(&format!("<iterator:{scope}>"), &iterator)?;
        self.iterator_call(collection, erroneous)?;
        self.code.store(slot, &iterator)?;
        let head = self.loop_head();
        self.code.load(slot, &iterator)?;
        let has_next = self
            .pool
            .interface_method("java/util/Iterator", "hasNext", "()Z");
        self.code.invoke_interface(has_next, 0, 0)?;
        let end = self.code.jump(0x99, -1);
        self.code.load(slot, &iterator)?;
        let next = self
            .pool
            .interface_method("java/util/Iterator", "next", "()Ljava/lang/Object;");
        self.code.invoke_interface(next, 0, 0)?;
        if let Some(site) = site {
            self.warn_assignment(&element, ty, site, None)?;
        }
        if ty.reference() {
            if !assignable(self.classes, &element, ty)? {
                self.convert_at(&element, ty, site, None)?;
            } else if ty.erased() != Type::Object("java/lang/Object".into()) {
                self.checkcast(ty)?;
            }
        } else if !self.convertible(&element, ty, true)? {
            self.convert_at(&element, ty, site, None)?;
        } else {
            self.checkcast(&element)?;
            self.convert(&element, ty)?;
        }
        self.store_local(local, ty, true)?;
        if erroneous && local.ty.is_none() {
            self.erroneous_locals.insert(self.locals.len() - 1);
        }
        let initial = self.finals.clone();
        let writes = self.begin_loop_writes();
        if self.loop_body_in(body, true)? {
            self.check_loop_backedge(&initial.local_writes, &writes)?;
            self.back_edge(head)?;
        }
        self.close_scoped_locals(scope)?;
        self.truncate_locals(scope);
        self.land(end)?;
        // javac's `endScopes` for the loop's synthetic locals reads the position.
        self.code.resolve_pending();
        self.finals = initial;
        self.finish_break_target(true)?;
        Ok(())
    }
    /// Like javac's Lower, call `iterator()` as resolved in the erased collection type, which is
    /// also the call's binary qualifier.
    fn iterator_call(&mut self, collection: &Type, erroneous: bool) -> Result<()> {
        const ITERABLE: &str = "java/lang/Iterable";
        let mut site = match collection.erased() {
            Type::Object(name) if !erroneous => name,
            _ => ITERABLE.into(),
        };
        if !self.classes.is_subtype(&site, ITERABLE)? {
            self.checkcast(&Type::Object(ITERABLE.into()))?;
            site = ITERABLE.into();
        }
        let class = self.classes.get(&site)?;
        let candidates = self.lookup_candidates(class, Some(collection), "iterator", Some(0))?;
        let descriptor = candidates
            .iter()
            .find(|c| c.flags & STATIC == 0)
            .map_or_else(|| "()Ljava/util/Iterator;".into(), |c| c.descriptor());
        if class.flags & INTERFACE != 0 {
            let index = self.pool.interface_method(&site, "iterator", &descriptor);
            self.code.invoke_interface(index, 0, 0)
        } else {
            let index = self.pool.method(&site, "iterator", &descriptor);
            self.code.indexed(0xb6, index, 0);
            Ok(())
        }
    }
    fn check_declared_type(&mut self, ty: &Type, site: Option<TypeUseSite>) -> Result<()> {
        check_declared_type(
            ty,
            self.classes,
            self.class,
            site,
            self.diagnostics.as_deref_mut(),
        )
    }
    fn primitive_pattern_error(&mut self, site: usize, error: BodyError) -> Result<()> {
        let error = if self.classes.compiler_level < 23
            || matches!(error, BodyError::TypeTestOperand(Type::Void))
        {
            error
        } else if self.primitive_tests_enabled() {
            self.primitive_pattern_site(site, site);
            return Ok(());
        } else {
            BodyError::PrimitivePatternsDisabled
        };
        self.attribution_error(site, error);
        Ok(())
    }

    fn type_test_value(&mut self, value: &Expr, site: usize) -> Result<Option<Type>> {
        let read = match value {
            Expr::Call(_, _, _, _, call) => call.map(|s| s.arguments),
            _ => value.member_offset(),
        };
        let saved = std::mem::replace(&mut self.type_test_read, read);
        self.type_test_erased = false;
        let source = self.expr(value);
        self.type_test_read = saved;
        let source = source?;
        if source.reference() {
            return Ok(Some(source));
        }
        self.primitive_pattern_error(site, BodyError::TypeTestOperand(source.clone()))?;
        if self.primitive_tests_enabled() && source != Type::Void {
            return Ok(Some(source));
        }
        self.discard(&source);
        self.code.default_value(&Type::Null);
        Ok(None)
    }

    fn legacy_pattern_feature(
        &mut self,
        bit: u8,
        feature: &'static str,
        since: u8,
        site: usize,
    ) -> Result<bool> {
        let reported = &self.classes.reported_pattern_features;
        if reported.get() & bit != 0 {
            return Ok(false);
        }
        if self.pool.emitting {
            reported.set(reported.get() | bit);
            let message =
                DeclarationError::Feature(feature, self.classes.source_level, since).message(true);
            self.case_error(site, BodyError::MethodDeclaration(message))?;
        }
        Ok(true)
    }

    fn type_test_operand(
        &mut self,
        value: &Expr,
        ty: &Type,
        binding: Option<&LocalDecl>,
        site: TypeTestSite,
    ) -> Result<Option<Type>> {
        let source = self
            .type_test_value(value, site.value)?
            .map(|source| generics::capture_conversion(self.classes, source, value));
        self.type_test_source.clone_from(&source);
        if self.classes.erroneous_type(ty)? {
            return Ok(None);
        }
        let check = binding.map_or(site.operator, |local| local.name_offset);
        self.check_declared_type(ty, Some(TypeUseSite::At(check)))?;
        if let Some(local) = binding {
            self.check_binding(local)?;
        }
        if self.primitive_tests_enabled()
            && let Some(from) = &source
            && (!from.reference() || !ty.reference())
        {
            if !ty.reference() {
                self.primitive_pattern_site(site.target, site.value);
            }
            if let Some(error) = self.pattern_cast_error(from, ty, true)? {
                self.pattern_error(site.value, error)?;
                self.discard(from);
                self.code.default_value(ty);
                return Ok(Some(ty.clone()));
            }
            if std::mem::take(&mut self.type_test_erased) && from.reference() && !ty.reference() {
                self.erased_primitive_operand(from, site.operator)?;
            }
            return Ok(source);
        }
        if !ty.reference() {
            self.primitive_pattern_error(
                site.target,
                BodyError::PrimitivePatternTarget(ty.clone()),
            )?;
            return Ok(None);
        }
        let legacy = if self.classes.source_level < 16
            && !generics::local_cast_type(self.classes, ty)?
                .as_ref()
                .unwrap_or(ty)
                .reifiable()
        {
            Some((1, "reifiable.types.instanceof", 16))
        } else if binding.is_some()
            && self.classes.source_level < 21
            && let Some(source) = &source
            && assignable(self.classes, source, ty)?
        {
            Some((2, "unconditional.patterns.in.instanceof", 21))
        } else {
            None
        };
        if let Some((bit, feature, since)) = legacy
            && self.legacy_pattern_feature(bit, feature, since, site.operator)?
        {
            return Ok(None);
        }
        let Some(source) = source else {
            return Ok(None);
        };
        if !reference_cast(self.classes, &source, ty)? {
            self.case_error(site.value, BodyError::TypeMismatch(source, ty.clone()))?;
            return Ok(None);
        }
        if conversions::unchecked_cast(self, &source, ty)? {
            let mut printer = crate::diagnostics::TypePrinter::new(self.classes);
            let message = format!(
                "compiler.err.instanceof.reifiable.not.safe: {}, {}",
                printer.print(&source),
                printer.print(ty)
            );
            self.case_error(site.value, BodyError::MethodDeclaration(message))?;
        }
        Ok(None)
    }

    fn pattern_jump(
        &mut self,
        value: &Expr,
        local: &LocalDecl,
        site: PatternSite,
    ) -> Result<Vec<usize>> {
        let ty = local.ty.as_ref().ok_or("expected a type pattern")?;
        if self.erroneous_type_pattern(value, site, local)? {
            if local.name != "_" {
                let value_type = local.binding_type().ok_or("expected a type pattern")?;
                self.code.default_value(&value_type);
                self.store_binding(local, &value_type)?;
                self.erroneous_locals.insert(self.locals.len() - 1);
            }
            self.code.op(0x03, 1);
            return Ok(vec![self.code.jump(0x99, -1)]);
        }
        // TransPatterns declares the binding and a temporary before the tested expression.
        let reserved = (local.name != "_" && !matches!(value, Expr::Name(..)) && value.branches())
            .then(|| {
                let hoisted = self.hoisted_slot(local.name_offset).is_some();
                self.reserve_slots(1 + if hoisted { 0 } else { ty.width() as usize })
            });
        let operand = self.type_test_operand(value, ty, Some(local), site.positions());
        if let Some(scope) = reserved {
            self.locals.truncate(scope);
        }
        if let Some(source) = operand? {
            // javac's TransPatterns tests a local without a temporary; Lower then copies it.
            let erased = self.erased_test.take();
            let operand = match value {
                _ if erased.is_some() => erased.as_ref().map(|(slot, _)| (*slot, source.clone())),
                Expr::Name(name, _) => self.slot(name).filter(|(_, t)| *t == source),
                _ => None,
            };
            let hoisted = self.hoisted_slot(local.name_offset).is_some();
            let mut next = self.scratch_slot() + if hoisted { 0 } else { ty.width() as usize };
            let current = match operand {
                Some((slot, _)) => slot,
                None => {
                    let slot = next;
                    next += source.width() as usize;
                    self.code.store(slot, &source)?;
                    self.code.load(slot, &source)?;
                    slot
                }
            };
            self.code.store(next, &source)?;
            self.exactness_value(next, &source, ty, &[(current, &source), (next, &source)])?;
            let mut misses = erased.map(|(_, misses)| misses).unwrap_or_default();
            misses.push(self.code.jump(0x99, -1));
            if local.name != "_" {
                self.primitive_binding_value(current, &source, ty)?;
                self.store_binding(local, ty)?;
            }
            return Ok(misses);
        }
        let class = ty.class_name().ok_or("pattern requires a reference type")?;
        if local.name == "_" {
            self.code.indexed(0xc1, self.pool.class(&class), 0);
            return Ok(vec![self.code.jump(0x99, -1)]);
        }
        let source = match value {
            Expr::Name(name, _) => self.slot(name).filter(|(_, ty)| ty.reference()),
            _ => None,
        };
        // TransPatterns tests any local variable without a temporary, so Lower reads a captured
        // one twice.
        let captured = source.is_none()
            && matches!(value, Expr::Name(name, _)
                if self.class.local_captures().any(|c| c.local == *name));
        let hoisted = self.hoisted_slot(local.name_offset).is_some();
        let temp = self.local_slots() + usize::from(!hoisted);
        // Gen loads the temporary of a constant expression as the constant.
        let text = match self.constant(value)? {
            Some(crate::constant::Constant::Text(text)) if source.is_none() && !captured => {
                Some(self.pool.string(&text))
            }
            _ => None,
        };
        let reload = |this: &mut Self| -> Result<()> {
            match text {
                Some(index) => this.code.ldc(index),
                None => this.code.local(0x19, temp, 1)?,
            }
            Ok(())
        };
        if source.is_none() && !captured {
            self.code.local(0x3a, temp, -1)?;
            reload(self)?;
        }
        self.code.indexed(0xc1, self.pool.class(&class), 0);
        let no = self.code.jump(0x99, -1);
        let tested = match source {
            Some((slot, source)) => {
                self.code.load(slot, &source)?;
                Some(source)
            }
            None if captured => Some(self.expr(value)?),
            None => {
                reload(self)?;
                self.type_test_source.take()
            }
        };
        // Gen drops TransPatterns' cast where the tested type is already a subtype.
        if !tested.is_some_and(|from| {
            from.class_name().is_some() && self.needless_checkcast(&from, ty).unwrap_or(false)
        }) {
            self.checkcast(ty)?;
        }
        self.store_binding(local, ty)?;
        Ok(vec![no])
    }
    fn boolean_value(&mut self, expr: &Expr) -> Result<Type> {
        if !self.code.empty_stack() {
            return Err("conditional expression requires an empty operand stack".into());
        }
        let scope = self.locals.len();
        let scoped_start = self.scoped_locals.len();
        let taken = false;
        let branch = self.condition_jumps(expr, taken)?;
        self.finals.merge(branch.taken);
        self.code.op(if taken { 0x03 } else { 0x04 }, 1);
        let end = self.code.jump(0xa7, -1);
        self.finish_scoped_locals(scoped_start)?;
        self.truncate_locals(scope);
        self.code
            .finish_condition(branch.jumps, taken, end, self.frame_locals())?;
        Ok(Type::Boolean)
    }
    /// javac's `Lower.isTrue`/`isFalse`, which also folds `==` and `!=` of `null` and a literal.
    fn lowered_condition(&mut self, condition: &Expr) -> Result<Option<bool>> {
        if let Some(crate::constant::Constant::Bool(value)) = self.constant(condition)? {
            return Ok(Some(value));
        }
        if let Expr::And(a, b, _) | Expr::Or(a, b, _) = condition {
            let and = matches!(condition, Expr::And(..));
            return Ok(match self.lowered_condition(a)? {
                Some(value) if value == and => self.lowered_condition(b)?,
                decided => decided,
            });
        }
        let Expr::Compare(a, op @ (Compare::Eq | Compare::Ne), b, _) = condition else {
            return Ok(None);
        };
        let eq = matches!(op, Compare::Eq);
        // Lower's `expValue` looks for an operand of the null type, such as `c ? null : null`.
        fn null_typed(expr: &Expr) -> bool {
            match expr {
                Expr::Null => true,
                Expr::Conditional(_, yes, no, _) => null_typed(yes) && null_typed(no),
                _ => false,
            }
        }
        Ok(match (null_typed(a), null_typed(b)) {
            (true, true) => Some(eq),
            (true, false) if self.lowered_literal(b)? => Some(!eq),
            (false, true) if self.lowered_literal(a)? => Some(!eq),
            _ => None,
        })
    }
    /// Whether `expr` is a literal after javac's `Lower.access`, which replaces a constant variable
    /// with its value when a nested class reads it by simple name from an enclosing scope.
    fn lowered_literal(&self, expr: &Expr) -> Result<bool> {
        Ok(match expr {
            Expr::String(_) => true,
            Expr::Name(name, _) if self.slot(name).is_none() => match self.lexical_field(name)? {
                Some(found)
                    if found.capture.is_none() && std::ptr::eq(found.receiver, self.class) =>
                {
                    false
                }
                _ => self.constant(expr)?.is_some(),
            },
            _ => false,
        })
    }
    /// Compiles a branch that javac's Lower drops when `pruned`, then removes its code.
    fn pruned_branch(
        &mut self,
        pruned: bool,
        f: impl FnOnce(&mut Self) -> Result<bool>,
    ) -> Result<bool> {
        if !pruned {
            return f(self);
        }
        let lambdas = self.pool.lambda_mark();
        let alive = self.code.alive();
        let start = self.code.position();
        let (max_stack, max_locals) = (self.code.max_stack, self.code.max_locals);
        self.code.set_alive(false);
        self.code.skipped += 1;
        // Lower removes the branch, so its exits leave no finalizer gaps.
        let gaps: Vec<usize> = self.resources.iter().map(|r| r.gaps.len()).collect();
        let result = f(self);
        for (cleanup, len) in self.resources.iter_mut().zip(gaps) {
            cleanup.gaps.truncate(len);
        }
        self.code.skipped -= 1;
        if self.code.position() > start {
            self.code.discard_empty_try(start);
        }
        self.code.set_alive(alive);
        (self.code.max_stack, self.code.max_locals) = (max_stack, max_locals);
        self.drop_pruned_lambdas(lambdas);
        result
    }
    /// javac 24+ runs `LambdaToMethod` after `Lower`, so code `Lower` prunes has no lambdas.
    fn drop_pruned_lambdas(&mut self, mark: crate::classfile::LambdaMark) {
        if self.classes.compiler_level >= 24 {
            self.pool.drop_lambdas_since(mark);
        }
    }
    fn condition_jumps(&mut self, expr: &Expr, when_true: bool) -> Result<ConditionBranch> {
        self.condition_jumps_at(expr, when_true, None)
    }
    fn condition_jumps_at(
        &mut self,
        expr: &Expr,
        when_true: bool,
        arm: Option<(usize, &'static str)>,
    ) -> Result<ConditionBranch> {
        let statement = std::mem::take(&mut self.lower_condition);
        if (statement || std::mem::take(&mut self.lower_conditional))
            && let Some(value) = self.lowered_condition(expr)?
        {
            // javac's Lower drops the condition. In an `if`, it also drops the untaken branch.
            let start = self.code.position();
            let (alive, max_stack) = (self.code.alive(), self.code.max_stack);
            let mut branch = self.condition_jumps_lowered(expr, when_true, arm)?;
            if self.code.discard_since(start) {
                self.code.set_alive(alive);
                self.code.max_stack = max_stack;
                branch.jumps.clear();
                if !statement && value == when_true {
                    branch.jumps.push(self.code.jump(0xa7, 0));
                }
            }
            return Ok(branch);
        }
        self.condition_jumps_lowered(expr, when_true, arm)
    }
    fn condition_jumps_lowered(
        &mut self,
        expr: &Expr,
        when_true: bool,
        arm: Option<(usize, &'static str)>,
    ) -> Result<ConditionBranch> {
        let start = self.code.position();
        let mut value_jump = false;
        let (mut jumps, primitive_boolean) = match expr {
            Expr::Matches(value, Pattern::Record(record), site) => (
                self.record_jumps(value, record, site.value, when_true)?,
                true,
            ),
            Expr::Matches(value, Pattern::Bind(local, _), site) if !when_true => (
                self.pattern_jump(value, local, PatternSite::Instanceof(*site))?,
                true,
            ),
            Expr::Matches(value, Pattern::Bind(local, _), site) if local.name != "_" => {
                // javac jumps on a match past the store, which binds the variable only there.
                let scope = self.locals.len();
                let misses = self.pattern_jump(value, local, PatternSite::Instanceof(*site))?;
                let hit = self.code.jump(0xa7, 0);
                self.code.close_locals(scope);
                self.hide_bindings(scope);
                self.land_all(misses)?;
                (vec![hit], true)
            }
            // `expr instanceof T $temp && <exactness of $temp>`, whose operands jump on false.
            Expr::InstanceOf(value, ty, _, site)
                if !when_true && !ty.reference() && self.erased_operand(value).is_some() =>
            {
                let Some(source) = self.type_test_operand(value, ty, None, *site)? else {
                    return Err("expected an erased primitive test".into());
                };
                let erased = self.erased_test.take();
                self.primitive_test_value(&source, ty)?;
                let mut jumps = erased.map(|(_, misses)| misses).unwrap_or_default();
                jumps.push(self.code.jump(0x99, -1));
                (jumps, true)
            }
            Expr::Switch(switch) => return self.switch_condition(switch, when_true),
            Expr::Unary(UnaryOp::Not, value, site)
                if !self
                    .condition_operand(value)
                    .is_some_and(|t| !operators::boolean(&t)) =>
            {
                let mut branch = self.condition_jumps(value, !when_true)?;
                if self.failed_value(value) {
                    self.failed_value_site = Some(site.operator);
                }
                branch.primitive_boolean = true;
                return Ok(branch);
            }
            Expr::Unary(UnaryOp::Not, value, site) => {
                let ty = self.unary_value(UnaryOp::Not, value, *site)?;
                self.discard(&ty);
                (vec![self.rejected_condition_jump(when_true)], true)
            }
            Expr::And(a, b, site) | Expr::Or(a, b, site) => {
                let op = if matches!(expr, Expr::And(..)) {
                    "&&"
                } else {
                    "||"
                };
                let left = self.condition_operand(a);
                if left.as_ref().is_some_and(|t| !operators::boolean(t)) {
                    let left = self.expr(a)?;
                    let right = self.expr(b)?;
                    self.reject_logical(op, *site, (&left, &left), &right)?;
                    (vec![self.rejected_condition_jump(when_true)], true)
                } else {
                    let scope = self.locals.len();
                    let scoped_start = self.scoped_locals.len();
                    let short_value = matches!(expr, Expr::Or(..));
                    let first = self.condition_jumps(a, short_value)?;
                    let failed_left = self.failed_value(a);
                    let mut second = if let Some(left) = &left
                        && self
                            .condition_operand(b)
                            .is_some_and(|t| !operators::boolean(&t))
                    {
                        let right = self.expr(b)?;
                        self.reject_logical(op, *site, (left, &Type::Void), &right)?;
                        ConditionBranch {
                            jumps: vec![self.rejected_condition_jump(when_true)],
                            taken: self.enter_condition_arm(None, when_true),
                            primitive_boolean: true,
                        }
                    } else {
                        self.scoped(scope, |s| s.condition_jumps(b, when_true))?
                    };
                    if failed_left || self.failed_value(b) {
                        self.failed_value_site = Some(site.operator);
                    }
                    let clashed = self.binding_clashes(
                        site.operator,
                        &[a, b],
                        &[(0, true, 1, true), (0, false, 1, false)],
                    )?;
                    second.primitive_boolean = true;
                    if short_value == when_true {
                        second.jumps.extend(first.jumps);
                        second.taken.merge(first.taken);
                    } else {
                        self.finish_scoped_locals(scoped_start)?;
                        self.truncate_locals(scope);
                        self.land_all(first.jumps)?;
                        self.finals.merge(first.taken);
                    }
                    if clashed {
                        self.recover_bindings(expr, !when_true, scope, true);
                    }
                    return Ok(second);
                }
            }
            Expr::Conditional(condition, yes, no, offsets)
                if !matches!(**yes, Expr::Null) && !matches!(**no, Expr::Null) =>
            {
                let scope = self.locals.len();
                let reverse = false;
                let false_bindings = condition.recovered_bindings(false);
                self.source_line(Some(offsets.start));
                self.lower_conditional = true;
                let otherwise = self.condition_jumps(condition, reverse)?;
                self.source_line(Some(offsets.arms[usize::from(reverse)].start));
                let yes_branch = self.scoped(scope, |s| {
                    s.condition_jumps_at(
                        yes,
                        when_true,
                        Some((offsets.arms[usize::from(reverse)].value, "conditional")),
                    )
                })?;
                self.truncate_locals(scope);
                let yes_falls = std::mem::replace(&mut self.finals, otherwise.taken);
                let end = self.code.jump(0xa7, 0);
                self.push_outcome_bindings(&false_bindings, true);
                self.land_all(otherwise.jumps)?;
                self.source_line(Some(offsets.arms[usize::from(!reverse)].start));
                let mut result = self.scoped(scope, |s| {
                    s.condition_jumps_at(
                        no,
                        when_true,
                        Some((offsets.arms[usize::from(!reverse)].value, "conditional")),
                    )
                })?;
                self.truncate_locals(scope);
                let (yes, no) = if reverse { (no, yes) } else { (yes, no) };
                let clashed =
                    self.conditional_binding_clashes(condition, yes, no, offsets.question)?;
                self.land(end)?;
                if clashed {
                    self.recover_bindings(expr, !when_true, scope, true);
                }
                self.finals.merge(yes_falls);
                result.jumps.extend(yes_branch.jumps);
                result.taken.merge(yes_branch.taken);
                if !yes_branch.primitive_boolean || !result.primitive_boolean {
                    self.finals.merge(result.taken);
                    result.taken = self.finals.clone();
                    result.primitive_boolean |= yes_branch.primitive_boolean;
                }
                return Ok(result);
            }
            Expr::Compare(a, op, b, site) => {
                let test = if when_true {
                    match op {
                        Compare::Eq => Compare::Ne,
                        Compare::Ne => Compare::Eq,
                        Compare::Lt => Compare::Ge,
                        Compare::Le => Compare::Gt,
                        Compare::Gt => Compare::Le,
                        Compare::Ge => Compare::Lt,
                    }
                } else {
                    *op
                };
                (
                    vec![self.comparison_jump(
                        a,
                        &test,
                        b,
                        matches!(op, Compare::Lt | Compare::Le),
                        (*op, *site),
                    )?],
                    true,
                )
            }
            Expr::Erroneous(offset, operands) => {
                self.diagnose_argument_expressions(operands, false);
                self.failed_value_site = Some(*offset);
                (vec![self.rejected_condition_jump(when_true)], true)
            }
            value => {
                let ty = self.target_expr(value, &Type::Boolean)?;
                if ty == Type::Void
                    && let Some((pos, kind)) = arm
                {
                    self.report_body_error(
                        pos,
                        BodyError::ArmMismatch(kind, Type::Void, Type::Boolean),
                    )?;
                    self.code.default_value(&Type::Boolean);
                } else if ty == Type::Void
                    && let Expr::Call(.., Some(site)) = value
                {
                    if !self.report_mismatch(&Type::Void, &Type::Boolean, Some(site.arguments)) {
                        return Err(BodyError::TypeMismatch(Type::Void, Type::Boolean)
                            .plain_message(self.classes));
                    }
                    self.failed_value_site = Some(site.arguments);
                } else {
                    let site = erasure::read_site(value).or(value_site(value));
                    self.convert_at(&ty, &Type::Boolean, site, None)?;
                }
                value_jump = true;
                (
                    vec![self.code.jump(if when_true { 0x9a } else { 0x99 }, -1)],
                    ty == Type::Boolean,
                )
            }
        };
        use crate::constant::Constant;
        let constant = match self.constant(expr)? {
            Some(Constant::Bool(b)) => Some(b),
            _ => None,
        };
        if self.pool.emitting
            && let [jump] = jumps.as_slice()
        {
            let jump = *jump;
            let mut known = constant;
            let mut from = start;
            // javac evaluates a qualifier of a constant field, then branches on the constant.
            if known.is_none()
                && value_jump
                && let Some((at, value)) = self.code.constant_before(jump)
                && at > start
            {
                known = value.as_int().map(|v| v != 0);
                from = at;
            }
            if let Some(value) = known {
                let taken = value == when_true;
                match self.code.drop_condition(from, taken) {
                    Some(rest) => jumps = rest,
                    None => self.code.fold_condition(from, jump, taken),
                }
            }
        }
        Ok(ConditionBranch {
            jumps,
            taken: self.enter_condition_arm(constant, when_true),
            primitive_boolean,
        })
    }
    /// Compiles into a nested buffer that the caller appends.
    fn nested_code<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> (T, Code) {
        self.nested_code_ahead(0, f)
    }
    fn nested_code_ahead<T>(&mut self, ahead: usize, f: impl FnOnce(&mut Self) -> T) -> (T, Code) {
        let nested = self.code.nested_ahead(ahead);
        let outer = std::mem::replace(&mut self.code, nested);
        let result = f(self);
        (result, std::mem::replace(&mut self.code, outer))
    }
    fn within_code<T>(&mut self, code: &mut Code, f: impl FnOnce(&mut Self) -> T) -> T {
        std::mem::swap(&mut self.code, code);
        let result = f(self);
        std::mem::swap(&mut self.code, code);
        result
    }
    fn land_all(&mut self, mut jumps: Vec<usize>) -> Result<()> {
        let end = self.code.position();
        if let Some(last) = jumps.iter().position(|&jump| jump + 3 == end) {
            let jump = jumps.remove(last);
            self.land(jump)?;
        }
        for jump in jumps {
            self.land(jump)?;
        }
        Ok(())
    }
    fn finally_block(&mut self, cleanup: &[Statement], end: usize) -> Result<bool> {
        let falls = self.block(cleanup)?;
        if !falls && self.pool.emitting {
            self.classes
                .warnings
                .borrow_mut()
                .push(crate::lint::Warning {
                    offset: end,
                    kind: crate::lint::WarningKind::AbruptFinally,
                });
        }
        Ok(falls)
    }

    fn probe_value_type(&self, value: &Expr) -> Option<Type> {
        let mut pool = Pool::default();
        let mut probe = self.type_probe(&mut pool);
        let ty = probe.expr(value).ok()?;
        (ty != Type::Null || probe.failed_value_site.is_none()).then_some(ty)
    }

    fn type_probe<'b>(&'b self, pool: &'b mut Pool) -> Context<'a, 'b> {
        let mut probe = Context::new(self.class, self.classes, self.method, pool);
        probe.lexical_method = self.lexical_method;
        probe.method_owners = self.method_owners.clone();
        probe.probing_types = true;
        probe.recover_ambiguous_calls = self.recover_ambiguous_calls;
        // Initialized first, so that the probe shares the caches instead of its own.
        self.probes.get_or_init(Default::default);
        probe.probes = self.probes.clone();
        probe.before_super = self.before_super;
        probe.locals.clone_from(&self.locals);
        probe.match_bindings.clone_from(&self.match_bindings);
        probe.binding_scope = self.binding_scope;
        probe.erroneous_locals.clone_from(&self.erroneous_locals);
        probe.local_constants.clone_from(&self.local_constants);
        probe.catches.clone_from(&self.catches);
        probe.finals.clone_from(&self.finals);
        probe
    }

    /// The primitive type of a switch without `try` whose values javac's Gen generates for `pt`,
    /// if that changes them.
    fn coerced_switch_type(&self, switch: &Switch, pt: &Type) -> Result<Option<Type>> {
        if self.probing_types || switch.has_try() {
            return Ok(None);
        }
        // TransPatterns and Lower's string switch wrap the switch in a LetExpr, which generates
        // it for its own type.
        let lowered = switch
            .groups
            .iter()
            .flat_map(|g| &g.labels)
            .any(|l| match l {
                CaseLabel::Pattern(..) => true,
                CaseLabel::Value { expr, .. } => matches!(expr, Expr::Null),
                CaseLabel::Default(_) => false,
            });
        let selector = self
            .type_probe(&mut Pool::default())
            .expr(&switch.selector)
            .ok();
        let plain = selector.is_some_and(|ty| {
            !ty.reference()
                || conversions::wrapper_primitive(&ty).is_some()
                || ty.class_name().is_some_and(|name| {
                    self.classes
                        .get(&name)
                        .is_ok_and(|class| class.flags & ENUM != 0)
                })
        });
        if lowered || !plain {
            return Ok(None);
        }
        let own = self
            .type_probe(&mut Pool::default())
            .switch_value(switch, YieldContext::Standalone)
            .ok();
        Ok(own.filter(|own| own.numeric() && own != pt))
    }

    fn binary_operands(
        &mut self,
        left: Type,
        rhs: &Expr,
        coerce_at: Option<usize>,
        prepare_left: impl FnOnce(&mut Self, &Type, &Type) -> Result<Type>,
    ) -> Result<(Type, Type)> {
        // javac's `completeBinop` generates the operand for the operator's parameter type.
        if let (Some(at), Expr::Switch(switch)) = (coerce_at, rhs)
            && at == switch.offset
            && let Some(own) = self.coerced_switch_type(switch, &Type::Void)?
        {
            let left = prepare_left(self, &left, &own)?;
            let context = YieldContext::Coerce(left.clone(), own.clone());
            let right = if left.numeric() && left != own {
                self.with_saved_operand(&left, |ctx| ctx.switch_value(switch, context))?
            } else {
                self.with_saved_operand(&left, |ctx| ctx.expr(rhs))?
            };
            return Ok((left, right));
        }
        if let (Some(at), Expr::Conditional(condition, yes, no, offsets)) = (coerce_at, rhs)
            && at >= offsets.start
            && !self.probing_types
            && !rhs.contains_switch()
            && infer::standalone_conditional(self, yes, no)
        {
            let right = self.type_probe(&mut Pool::default()).expr(rhs)?;
            let left = prepare_left(self, &left, &right)?;
            let outer = std::mem::take(&mut self.code);
            let context = ConditionalContext::Coerce(&left);
            let right = self.conditional_value(condition, yes, no, Some(offsets), context);
            let code = std::mem::replace(&mut self.code, outer);
            let right = right?;
            self.code.append_above(&left, code)?;
            return Ok((left, right));
        }
        if !rhs.contains_switch() {
            let outer = std::mem::take(&mut self.code);
            // Record accessors in the operand join the enclosing handler.
            self.code.record_accessors = outer.record_accessors.as_ref().map(|_| Vec::new());
            let right = self.expr(rhs);
            let code = std::mem::replace(&mut self.code, outer);
            let right = right?;
            let left = prepare_left(self, &left, &right)?;
            self.code.append_above(&left, code)?;
            return Ok((left, right));
        }
        let right = match rhs {
            Expr::Compare(..)
            | Expr::And(..)
            | Expr::Or(..)
            | Expr::Matches(..)
            | Expr::Unary(UnaryOp::Not, ..) => Type::Boolean,
            _ => self.type_probe(&mut Pool::default()).expr(rhs)?,
        };
        let left = prepare_left(self, &left, &right)?;
        let right = self.with_saved_operand(&left, |ctx| ctx.expr(rhs))?;
        Ok((left, right))
    }
    /// Like javac, keeps `left` on the stack below `evaluate`, which may stash it.
    fn with_saved_operand(
        &mut self,
        left: &Type,
        evaluate: impl FnOnce(&mut Self) -> Result<Type>,
    ) -> Result<Type> {
        self.code.hold_value(left);
        let right = evaluate(self);
        self.code.release(1);
        right
    }

    fn unbox_operand(&mut self, operand: &Type) -> Result<Type> {
        if let Some(primitive) = conversions::unboxed(operand) {
            self.convert(operand, &primitive)?;
            Ok(primitive)
        } else {
            Ok(operand.clone())
        }
    }

    fn comparison_jump(
        &mut self,
        lhs: &Expr,
        op: &Compare,
        rhs: &Expr,
        nan_high: bool,
        (written, site): (Compare, OperatorSite),
    ) -> Result<usize> {
        let offset = site.operator;
        let equality = matches!(op, Compare::Eq | Compare::Ne);
        let declared_left = if equality {
            self.deferring_read(lhs, |s| s.expr(lhs))?
        } else {
            self.expr(lhs)?
        };
        let left_read = self.take_erased_read(lhs);
        let failed_left = self.failed_value(lhs) || erroneous_value(lhs, &declared_left);
        let stacked_left = if declared_left == Type::Void {
            self.report_body_error(site.left, BodyError::VoidNotAllowed)?;
            self.code.default_value(&Type::Int);
            Type::Int
        } else {
            declared_left.clone()
        };
        let (mut left, declared_right) =
            self.binary_operands(stacked_left, rhs, Some(site.right), |ctx, left, right| {
                if let Some(read) = left_read {
                    let object = Type::Object("java/lang/Object".into());
                    ctx.coerce_read(&read, if right.reference() { &object } else { left })?;
                }
                if failed_left {
                    return Ok(left.clone());
                }
                let left = if equality && right.reference() {
                    left.clone()
                } else {
                    ctx.unbox_operand(left)?
                };
                Ok(ctx.promote_left(&left, right))
            })?;
        if declared_right == Type::Void {
            self.report_body_error(site.right, BodyError::VoidNotAllowed)?;
        }
        if failed_left
            || self.failed_value(rhs)
            || erroneous_value(rhs, &declared_right)
            || declared_left == Type::Void
            || declared_right == Type::Void
        {
            self.failed_value_site = Some(offset);
            self.discard(&declared_right);
            self.discard(&left);
            self.code.integer(0, self.pool);
            return Ok(self.code.jump(0x99, -1));
        }
        let mut right = declared_right.clone();
        if !equality || !left.reference() {
            right = self.unbox_operand(&right)?;
        }
        let comparable = if equality {
            operators::equality_comparable(&declared_left, &declared_right)
        } else {
            Some(true)
        };
        if comparable == Some(false) {
            self.case_error(
                offset,
                BodyError::Incomparable(declared_left.clone(), declared_right.clone()),
            )?;
            self.failed_value_site = Some(offset);
            self.discard(&right);
            self.discard(&left);
            self.code.integer(0, self.pool);
            return Ok(self.code.jump(0x99, -1));
        }
        if !equality && !operators::OperatorKind::Relational.accepts(&left, &right)
            || comparable.is_none()
        {
            self.reject_binary(
                written.symbol(),
                offset,
                [
                    operators::Operand {
                        declared: &declared_left,
                        stacked: &left,
                        offset: site.left,
                    },
                    operators::Operand {
                        declared: &declared_right,
                        stacked: &right,
                        offset: site.right,
                    },
                ],
                false,
            )?;
            self.failed_value_site = Some(offset);
            self.code.default_value(&Type::Int);
            self.code.default_value(&Type::Int);
            (left, right) = (Type::Int, Type::Int);
        }
        if left.numeric_kind() != 0 || right.numeric_kind() != 0 {
            let t = self.promote(&left, &right)?;
            let opcode = match t {
                Type::Float => 0x95 + u8::from(nan_high),
                Type::Double => 0x97 + u8::from(nan_high),
                _ => 0x94,
            };
            self.code.op(opcode, 1 - 2 * t.width());
            let inverse = match op {
                Compare::Eq => 0x9a,
                Compare::Ne => 0x99,
                Compare::Lt => 0x9c,
                Compare::Le => 0x9d,
                Compare::Gt => 0x9e,
                Compare::Ge => 0x9b,
            };
            return Ok(self.code.jump(inverse, -1));
        }
        let inverse = if left.reference() && right.reference() {
            if equality {
                let left = generics::capture_conversion(self.classes, left, lhs);
                let right = generics::capture_conversion(self.classes, right, rhs);
                if !reference_cast(self.classes, &left, &right)?
                    && !reference_cast(self.classes, &right, &left)?
                {
                    self.case_error(offset, BodyError::Incomparable(left, right))?;
                }
            }
            // javac's `Gen.completeBinop` tests a null literal operand with ifnull/ifnonnull.
            if matches!(rhs, Expr::Null) && self.code.retract_push(0x01) {
                return Ok(self.code.jump(
                    match op {
                        Compare::Eq => 0xc7,
                        _ => 0xc6,
                    },
                    -1,
                ));
            }
            match op {
                Compare::Eq => 0xa6,
                Compare::Ne => 0xa5,
                _ => return Err("expected == or != between references".into()),
            }
        } else {
            if !(left == Type::Boolean
                && right == Type::Boolean
                && matches!(op, Compare::Eq | Compare::Ne))
            {
                expect(self.classes, &left, &Type::Int)?;
                expect(self.classes, &right, &Type::Int)?;
            }
            use crate::constant::Constant;
            let zero = match self.constant(rhs)? {
                Some(Constant::Int(v)) => v == 0,
                Some(Constant::Short(v)) => v == 0,
                Some(Constant::Byte(v)) => v == 0,
                Some(Constant::Char(v)) => v == 0,
                Some(Constant::Bool(v)) => !v,
                _ => false,
            };
            if zero && self.code.retract_push(0x03) {
                return Ok(self.code.jump(
                    match op {
                        Compare::Eq => 0x9a,
                        Compare::Ne => 0x99,
                        Compare::Lt => 0x9c,
                        Compare::Le => 0x9d,
                        Compare::Gt => 0x9e,
                        Compare::Ge => 0x9b,
                    },
                    -1,
                ));
            }
            match op {
                Compare::Eq => 0xa0,
                Compare::Ne => 0x9f,
                Compare::Lt => 0xa2,
                Compare::Le => 0xa3,
                Compare::Gt => 0xa4,
                Compare::Ge => 0xa1,
            }
        };
        Ok(self.code.jump(inverse, -2))
    }
    fn source_line(&mut self, offset: Option<usize>) {
        let line = offset.and_then(|pos| self.class.source.as_ref()?.line(pos));
        self.code.mark_line(line);
    }
    fn attribution_at<T>(
        &mut self,
        site: Option<usize>,
        f: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        let saved = std::mem::replace(&mut self.attribution_site, site);
        let result = f(self);
        self.attribution_site = saved;
        result
    }

    fn statement(&mut self, stmt: &Statement) -> Result<bool> {
        let site = match &stmt.kind {
            Stmt::Local(local, _) => Some(local.name_offset),
            Stmt::InitStatic(index, _) => self.class.fields[*index].offset,
            Stmt::Return { .. } => self.attribution_site,
            _ => stmt.offset,
        };
        let start = self.code.position();
        let result = self.attribution_at(site, |ctx| {
            if !ctx.analyzing() {
                return ctx.compile_statement(stmt);
            }
            let before = ctx.snapshot();
            let falls_through = ctx.compile_statement(stmt)?;
            ctx.analyze(stmt, &before);
            Ok(falls_through)
        });
        if let Some(coverage) = self.class.source.as_ref().and_then(|s| s.coverage.as_ref()) {
            let offset = stmt.offset.or_else(|| match &stmt.kind {
                Stmt::Local(local, _) => Some(local.name_offset),
                _ => None,
            });
            if let Some(site) = offset.and_then(|p| coverage.sites.get(&p)) {
                self.code
                    .cover(start, coverage.range(site.start, site.end), site.flags);
            }
        }
        result
    }

    fn compile_statement(&mut self, stmt: &Statement) -> Result<bool> {
        let hoisted = self.hoist_statement(stmt);
        let result = self.compile_statement_inner(stmt);
        if let Some(start) = hoisted {
            self.end_hoisted_statement(start);
        }
        result
    }

    /// The `$assertionsDisabled` field: in the class, or for an interface in javac's synthetic
    /// class, which the first `assert` at `site` sets up.
    fn assertion_flag(&mut self, site: Option<usize>) -> Result<u16> {
        if self.class.flags & INTERFACE == 0 {
            return Ok(self.pool.field(&self.class.name, ASSERTIONS_DISABLED, "Z"));
        }
        let host = self.classes.nest_host(self.class)?;
        let mut helpers = self.classes.synthetic_helpers.borrow_mut();
        let helper = helpers
            .entry(host.name.clone())
            .or_insert_with(|| crate::classfile::synthetic::Helper::new(host, self.classes));
        if self.pool.emitting
            && let Some(site) = site
        {
            helper.hold_assertion_status(site);
        }
        let name = helper.name.clone();
        drop(helpers);
        Ok(self.pool.field(&name, ASSERTIONS_DISABLED, "Z"))
    }

    fn compile_statement_inner(&mut self, stmt: &Statement) -> Result<bool> {
        self.source_line(stmt.offset);
        match &stmt.kind {
            Stmt::LocalClass(binary) => {
                self.prepare_local_class(binary)?;
            }
            Stmt::Assert(condition, detail) => {
                let scope = self.locals.len();
                let before = self.finals.clone();
                let flag = self.assertion_flag(stmt.offset)?;
                self.code.indexed(0xb2, flag, 1);
                let disabled = self.code.jump(0x9a, -1);
                let success = self.condition_jumps(condition, true)?;
                self.truncate_locals(scope);
                let error = "java/lang/AssertionError";
                // Lower's `new AssertionError(detail)`. A switch with `try` in the detail would
                // stash the uninitialized error, so evaluate it first.
                let stashed = detail.as_ref().is_some_and(Expr::contains_switch);
                let allocate = |ctx: &mut Self| {
                    let allocation = ctx.code.position();
                    ctx.code.indexed(0xbb, ctx.pool.class(error), 1);
                    ctx.code.op(0x59, 1);
                    allocation
                };
                let allocation = (!stashed).then(|| allocate(self));
                let arg = if let Some(detail) = detail {
                    if let Some(allocation) = allocation {
                        self.code
                            .hold_below(vec![Held::Uninitialized(allocation); 2])?;
                    }
                    let ty = self.expr(detail);
                    if allocation.is_some() {
                        self.code.release(2);
                    }
                    let mut ty = ty?;
                    if ty == Type::Void {
                        let Expr::Call(.., Some(site)) = detail else {
                            return Err("assertion detail must produce a value".into());
                        };
                        let offset = site.arguments;
                        self.case_error(offset, BodyError::VoidNotAllowed)?;
                        self.code.op(0x01, 1);
                        ty = Type::Null;
                    }
                    if stashed {
                        self.code.store(self.scratch_slot(), &ty)?;
                    }
                    Some(ty)
                } else {
                    None
                };
                if stashed {
                    allocate(self);
                }
                let parameter = match &arg {
                    Some(ty) => {
                        if stashed {
                            self.code.load(self.scratch_slot(), ty)?;
                        }
                        match ty {
                            t if t.reference() => "Ljava/lang/Object;".into(),
                            Type::Short | Type::Byte => "I".into(),
                            _ => ty.descriptor(),
                        }
                    }
                    None => String::new(),
                };
                self.code.indexed(
                    0xb7,
                    self.pool
                        .method(error, "<init>", &format!("({parameter})V")),
                    -1 - arg.as_ref().map_or(0, Type::width),
                );
                self.code.op(0xbf, -1);
                let mut exits = success.jumps;
                exits.push(disabled);
                self.land_all(exits)?;
                self.finals = success.taken;
                self.finals.merge(before);
            }
            Stmt::Resource(local, init, body, offset) => {
                let falls = self.resource(local.as_deref(), init, body, *offset)?;
                self.unchecked_try_escape(&[])?;
                return Ok(falls);
            }
            Stmt::Switch(s) => return self.switch_statement(s),
            Stmt::Yield {
                value: expr,
                parenthesized,
            } => {
                if self.yields.is_empty() {
                    self.invalid_exit(
                        stmt.offset,
                        if parenthesized.is_some() {
                            "no.switch.expression.qualify"
                        } else {
                            "no.switch.expression"
                        },
                        "yield outside switch expression",
                    )?;
                    let ty = self.expr(&expr.expr)?;
                    if ty.width() > 0 {
                        self.code
                            .op(if ty.width() == 2 { 0x58 } else { 0x57 }, -ty.width());
                    }
                    // Flow's `recordExit` still marks the code after it dead.
                    return Ok(false);
                }
                self.emit_yield(expr, *parenthesized)?;
                return Ok(false);
            }
            // `Lower.visitTry` drops an empty `finally` without catch clauses. With them, Gen
            // still covers the statement with a catch-all handler.
            Stmt::Finally(body, cleanup, _)
                if cleanup.is_empty()
                    && !matches!(body.as_slice(), [Statement {
                        kind: Stmt::Try(inner, _),
                        ..
                    }] if !inner.is_empty()) =>
            {
                let falls = self.block(body)?;
                self.unchecked_try_escape(&[])?;
                return Ok(falls);
            }
            Stmt::Finally(body, cleanup, end) if body.is_empty() => {
                return self.finally_block(cleanup, *end);
            }
            Stmt::Finally(body, cleanup, end) => {
                self.source_line(body.first().and_then(|stmt| stmt.offset));
                let falls = self.try_finally(body, cleanup, *end)?;
                let caught: Vec<_> = match body.as_slice() {
                    [
                        Statement {
                            kind: Stmt::Try(_, catches),
                            ..
                        },
                    ] => catches
                        .iter()
                        .flat_map(|c| &c.alternatives)
                        .map(|a| a.name.as_str())
                        .collect(),
                    _ => vec![],
                };
                self.unchecked_try_escape(&caught)?;
                return Ok(falls);
            }
            Stmt::Synchronized(monitor, body) => {
                return self.synchronized_block(monitor, body, stmt.offset);
            }
            Stmt::Try(body, catches) => return self.try_catch(body, catches),
            Stmt::This(args) | Stmt::Super(_, args) => {
                let qualifier = match &stmt.kind {
                    Stmt::Super(base, _) => base.as_ref(),
                    _ => None,
                };
                self.misplaced_constructor(args, matches!(stmt.kind, Stmt::This(_)), qualifier)?;
            }
            Stmt::EnumArray(names) => {
                self.return_enum_array(names);
                return Ok(false);
            }
            Stmt::EnumValues(backing) => {
                self.return_enum_values(backing);
                return Ok(false);
            }
            Stmt::RecordObjectMethod => {
                let target = self.pool.record_method(self.class, self.method)?;
                self.load_this()?;
                if self.method.name == "equals" {
                    self.code.local(0x19, 1, 1)?;
                }
                self.code
                    .invoke_dynamic(target, -self.method.parameter_slots());
                self.code.op(
                    if self.method.ret.reference() {
                        0xb0
                    } else {
                        0xac
                    },
                    -1,
                );
                return Ok(false);
            }
            Stmt::EnumValueOf => {
                self.return_enum_value_of();
                return Ok(false);
            }
            Stmt::AssertionStatus => {
                let flag = self.assertion_flag(None)?;
                self.code.indexed(0xb2, flag, 1);
                let next = self.code.jump(0x99, -1);
                self.code.land(next, self.frame_locals())?;
            }
            Stmt::ForEach(local, iterable, body) => {
                let before = std::mem::replace(&mut self.conditional, true);
                self.for_each(local, iterable, stmt.offset, body)?;
                self.conditional = before;
            }
            Stmt::Throw(expr) => {
                let ty = self.materialized_expr(expr)?;
                let throwable = Type::Object("java/lang/Throwable".into());
                if ty != Type::Null
                    && !self.failed_value(expr)
                    && !assignable(self.classes, &ty, &throwable)?
                {
                    let offset = stmt.offset.ok_or("throw requires a Throwable")?;
                    self.case_error(offset, BodyError::TypeMismatch(ty.clone(), throwable))?;
                    self.discard(&ty);
                    return Ok(false);
                }
                if ty.class_name().is_some() {
                    if let Expr::Name(param, _) = expr
                        && let Some(alternatives) = self.rethrow_types.get(param).cloned()
                    {
                        for exception in alternatives {
                            self.escape(Thrown::new(exception, stmt.offset))?;
                        }
                    } else {
                        self.escape(Thrown::new(ty, stmt.offset))?;
                    }
                } else if ty != Type::Null {
                    return Err("throw requires a Throwable".into());
                }
                self.code.op(0xbf, -1);
                return Ok(false);
            }
            Stmt::Locals(locals) => {
                for local in locals {
                    self.statement(local)?;
                }
            }
            Stmt::Labeled(name, loop_label, body) => {
                if self.labels.iter().any(|label| &label.name == name) {
                    self.invalid_exit(
                        stmt.offset,
                        &format!("label.already.in.use: {name}"),
                        &format!("duplicate statement label {name}"),
                    )?;
                }
                self.labels.push(Label {
                    name: name.clone(),
                    exit: self.jump_target(),
                    loop_index: loop_label.then_some(self.loops.len()),
                });
                let falls = if *loop_label {
                    self.statements(body)?
                } else {
                    self.block(body)?
                };
                let label = self.labels.pop().unwrap();
                return self.finish_jumps(label.exit, falls);
            }
            Stmt::Break(label) => {
                let target = match self.jump_destination(false, label.as_deref()) {
                    Ok(target) => target,
                    Err((key, message)) => return self.invalid_exit(stmt.offset, &key, &message),
                };
                if !self.dead_code {
                    match target {
                        BranchTarget::Break(i) => self.breaks[i].reachable_break = true,
                        BranchTarget::Label(i) => self.labels[i].exit.reachable_break = true,
                        BranchTarget::Continue(_) | BranchTarget::Yield(..) => {}
                    }
                }
                self.branch_to(target, self.finals.clone())?;
                return Ok(false);
            }
            Stmt::Local(local, init) => {
                let mut reserved = None;
                let mut slotless = false;
                let mut erroneous = local.erroneous_type;
                let declaring = self.declaring.replace(local.name.clone());
                // javac gives a declared type it reports inaccessible its error type.
                if let Some(ty) = &local.ty
                    && self.inaccessible_receiver_class(ty)?.is_some()
                {
                    erroneous = true;
                }
                // javac attributes the initializer in an environment of its own.
                let leak = self.super_leak;
                if let Some(ty) = &local.ty {
                    self.check_declared_type(ty, Some(TypeUseSite::At(local.name_offset)))?;
                    self.check_local_annotations(local, init.as_ref())?;
                }
                self.check_unique_local(&local.name, Some(local.name_offset), false)?;
                let ty = match (&local.ty, init) {
                    (Some(ty), Some(expr)) => {
                        if local.name_in_initializer {
                            let slot = self.push_declared_local(local, ty, true);
                            self.finals.unassigned.insert(local.name.clone());
                            self.finals.local_writes.insert(local.name.clone());
                            // Gen declares the variable before its initializer, like a blank one.
                            self.store_declared_local(local, ty, false, slot, self.locals.len())?;
                            if erroneous {
                                self.erroneous_locals.insert(self.locals.len() - 1);
                            }
                            reserved = Some(slot);
                        }
                        if erroneous {
                            self.check_erroneous_initializer(&expr.expr)?;
                            self.code.default_value(ty);
                        } else if reserved.is_none() && self.slotless_constant(local, ty, expr)? {
                            // Compile the initializer only for its diagnostics.
                            let scratch = self.code.nested();
                            let outer = std::mem::replace(&mut self.code, scratch);
                            let result = self.located_assignment(expr, ty);
                            self.code = outer;
                            result?;
                            slotless = true;
                        } else if reserved.is_none()
                            && (expr.expr.branches()
                                || expr.expr.has_update_temporaries()
                                || self.classes.compiler_level >= 24
                                    && expr
                                        .expr
                                        .any_operand(&|e| matches!(e, Expr::MethodReference(..))))
                        {
                            let depth = self.locals.len();
                            let frame_depth = self.frame_index(depth);
                            let start = self.code.position();
                            self.locals.push(("<initializer>".into(), ty.clone()));
                            let result = self.located_assignment(expr, ty);
                            self.truncate_locals(depth);
                            result?;
                            self.code.mark_reserved_local(frame_depth, start);
                        } else {
                            self.located_assignment(expr, ty)?;
                        }
                        ty.clone()
                    }
                    (None, init) => {
                        self.initializing = Some(local.name.clone());
                        // Gen gives the variable its slot before the initializer, like a typed one.
                        let probed = match init {
                            Some(expr)
                                if expr.expr.branches() || expr.expr.has_update_temporaries() =>
                            {
                                self.type_probe(&mut Pool::default())
                                    .inferred_local_type(local, Some(expr))
                                    .ok()
                                    .filter(|(ty, erroneous)| !erroneous && ty.width() > 0)
                                    .map(|(ty, _)| ty)
                            }
                            _ => None,
                        };
                        let depth = self.locals.len();
                        let frame_depth = self.frame_index(depth);
                        let start = self.code.position();
                        if let Some(ty) = &probed {
                            self.locals.push(("<initializer>".into(), ty.clone()));
                        }
                        let inferred = self.inferred_local_type(local, init.as_ref());
                        if probed.is_some() {
                            self.truncate_locals(depth);
                            self.code.mark_reserved_local(frame_depth, start);
                        }
                        self.initializing = None;
                        let ty;
                        (ty, erroneous) = inferred?;
                        self.check_declared_type(&ty, Some(TypeUseSite::At(local.name_offset)))?;
                        ty
                    }
                    (Some(ty), None) => ty.clone(),
                };
                self.declaring = declaring;
                self.super_leak = leak;
                if self.pool.emitting
                    && let Some(span) = &local.identity_span
                {
                    let scope = local
                        .annotations
                        .iter()
                        .filter_map(|a| a.offset)
                        .min()
                        .unwrap_or(span.start)
                        .saturating_sub(1);
                    crate::lint::identity::declaration(
                        self.classes,
                        &ty,
                        span.start,
                        span.end,
                        scope,
                    );
                }
                let constant = if local.readonly
                    && let Some(init) = init
                    && (ty.numeric()
                        || ty == Type::Boolean
                        || ty == Type::Object("java/lang/String".into()))
                {
                    self.constant(&init.expr)?.and_then(|v| v.into_field(&ty))
                } else {
                    None
                };
                if slotless {
                    self.push_virtual_local(local, &ty);
                } else {
                    if let Some(slot) = reserved {
                        self.finals.unassigned.remove(&local.name);
                        self.code.blank_store(slot);
                        self.code.store(slot, &ty)?;
                    } else {
                        let slot = self.push_declared_local(local, &ty, init.is_some());
                        self.store_declared_local(
                            local,
                            &ty,
                            init.is_some(),
                            slot,
                            self.locals.len(),
                        )?;
                    }
                }
                if erroneous {
                    self.erroneous_locals.insert(self.locals.len() - 1);
                }
                if let Some(value) = constant {
                    self.local_constants.insert(local.name.clone(), value);
                }
            }
            Stmt::InitStatic(index, expr) => {
                let field = &self.class.fields[*index];
                let name = &field.name;
                if field.constant.get().is_some() {
                    self.record_constant_classes(&expr.expr, true)?;
                    if self.classes.lint_cast || self.classes.warn_forward_reference {
                        self.initializing_field = Some(field);
                        self.constant(&expr.expr)?;
                        self.initializing_field = None;
                    }
                    return Ok(true);
                }
                if field.flags & FINAL != 0
                    && self.finals.possible.contains(name)
                    && !self.class.fields[..*index]
                        .iter()
                        .any(|prior| prior.name == *name)
                {
                    return Err(format!("cannot assign final field '{name}' twice"));
                }
                self.initialize_field_value(field, expr)?;
                if field.flags & FINAL != 0 {
                    self.finals.record(name);
                }
                let reference = self
                    .pool
                    .field(&self.class.name, name, &field.ty.descriptor());
                self.emit_field(FieldRef::Direct(reference), field, true);
            }
            Stmt::Assign(lhs, rhs) => {
                self.assignment(lhs, rhs, None)?;
            }
            Stmt::Continue(label) => {
                let target = match self.jump_destination(true, label.as_deref()) {
                    Ok(target) => target,
                    Err((key, message)) => return self.invalid_exit(stmt.offset, &key, &message),
                };
                self.branch_to(target, self.finals.clone())?;
                return Ok(false);
            }
            Stmt::Eval(expr) => match match expr {
                Expr::Increment(place, up, prefix, operator) => {
                    self.increment(place, *up, *prefix, *operator, true)?
                }
                Expr::Compound(place, op, rhs, offset) => {
                    self.compound(place, *op, rhs, *offset, true)?
                }
                _ => self.invocation_expr(expr, CallContext::Discard)?,
            }
            .width()
            {
                1 => self.code.op(0x57, -1),
                2 => self.code.op(0x58, -2),
                _ => {}
            },
            Stmt::Return {
                value,
                parenthesized,
            } => {
                if self.in_initializer_block && self.method.name == "<init>" {
                    return self.invalid_exit(
                        stmt.offset,
                        "ret.outside.meth",
                        "return in instance initializer",
                    );
                }
                if self.before_super && self.method.name == "<init>" {
                    if let Some(offset) = stmt.offset {
                        self.early_return.get_or_insert(offset);
                    }
                    return Ok(true);
                }
                if !self.yields.is_empty() {
                    return self.invalid_exit(
                        stmt.offset,
                        "return.outside.switch.expression",
                        "return cannot exit a switch expression",
                    );
                }
                if self.lambda_site.is_none()
                    && self.method.name == "<init>"
                    && let Some(span) = self.method.source_span.as_deref()
                    && span.compact_constructor
                {
                    self.attribution_error(
                        span.name,
                        BodyError::MethodDeclaration("compiler.err.invalid.canonical.constructor.in.record: (compiler.misc.compact), <init>, (compiler.misc.canonical.cant.have.return.statement)".into()),
                    );
                    return Ok(true);
                }
                if self.method.name == "<clinit>" {
                    return self.invalid_exit(
                        stmt.offset,
                        "ret.outside.meth",
                        "return in static initializer",
                    );
                }
                self.check_return_finals(stmt.offset);
                let ty = &self.method.ret;
                match (ty, value) {
                    (Type::Null, value) if self.lambda_site.is_some() => {
                        if let Some(expr) = value {
                            self.check_erroneous_initializer(&expr.expr)?;
                        }
                        return Ok(false);
                    }
                    (Type::Void, None) => {}
                    (Type::Void, Some(expr)) => {
                        let Some(offset) = parenthesized.or(expr.offset).or(stmt.offset) else {
                            return Err("void method cannot return an expression".into());
                        };
                        let lambda = self.lambda_site;
                        self.case_error(
                            offset,
                            BodyError::VoidTarget(VoidTargetError::Return, lambda),
                        )?;
                        if self.lambda_argument {
                            let actual = self.expr(&expr.expr)?;
                            self.discard(&actual);
                        } else if let Some(why) = self.poly_void_error(&expr.expr) {
                            if let Some(inner) = expr.offset.filter(|pos| *pos != offset) {
                                self.case_error(inner, BodyError::VoidTarget(why, lambda))?;
                            }
                        } else {
                            let first = self.diagnostic_count();
                            let outer = std::mem::take(&mut self.code);
                            let result = self.located_assignment(expr, ty);
                            self.code = outer;
                            result?;
                            self.wrap_lambda_returns(first, &expr.expr);
                        }
                        return Ok(false);
                    }
                    (_, None)
                        if let Some(returns) = &mut self.inferred_returns
                            && returns.mode == probes::ReturnMode::Shape =>
                    {
                        returns.block = probes::ValueBlock::BareReturn;
                        self.code.default_value(ty);
                    }
                    (_, None)
                        if matches!(self.capture_context, CaptureKind::Lambda)
                            && let Some(at) = stmt.offset =>
                    {
                        self.case_error(
                            at,
                            BodyError::MissingLambdaReturn(ty.clone(), self.lambda_site),
                        )?;
                        self.code.default_value(ty);
                    }
                    (_, None) => return Err("missing return value".into()),
                    (_, Some(expr)) if self.inferred_returns.is_some() => {
                        let actual = self.probe_return(&expr.expr)?;
                        // A void result bounds the return type like an expression body's.
                        if actual == Type::Void {
                            self.code.op(0x01, 1);
                        } else {
                            self.convert(&actual, ty)?;
                        }
                    }
                    (_, Some(expr)) => {
                        let first = self.diagnostic_count();
                        self.return_value(expr, ty)?;
                        self.wrap_lambda_returns(first, &expr.expr);
                    }
                }
                if self.resources.is_empty() {
                    self.emit_return()?;
                } else {
                    let line = stmt
                        .offset
                        .and_then(|pos| self.class.source.as_ref()?.line(pos));
                    self.emit_return_at(line)?;
                }
                return Ok(false);
            }
            Stmt::Empty => {}
            Stmt::Block(body) => return self.scoped(self.locals.len(), |s| s.block(body)),
            Stmt::For(body) => return self.scoped(self.locals.len(), |s| s.for_with_init(body)),
            Stmt::StaticBlock(offset, _, body) => return self.initializer(body, *offset),
            Stmt::DoWhile(body, condition) => {
                let scope = self.locals.len();
                let head = self.loop_head();
                let before = std::mem::replace(&mut self.conditional, true);
                let writes = self.begin_loop_writes();
                let writes_before = self.finals.local_writes.clone();
                let reaches_test = self.loop_body(body)?;
                let mut falls = reaches_test;
                let constant = if reaches_test
                    || (self.lambda_site.is_some() && self.initializer_static.is_some())
                {
                    self.loop_constant(condition)?
                } else {
                    None
                };
                if reaches_test {
                    match constant {
                        Some(crate::constant::Constant::Bool(true)) => {
                            self.check_loop_backedge(&writes_before, &writes)?;
                            self.back_edge(head)?;
                            falls = false;
                        }
                        Some(crate::constant::Constant::Bool(false)) => {}
                        _ => {
                            let alive = self.code.alive();
                            let edges = self.condition_jumps(condition, true)?;
                            let exit = std::mem::replace(&mut self.finals, edges.taken);
                            self.check_loop_backedge(&writes_before, &writes)?;
                            self.finals = exit;
                            if alive && !edges.jumps.is_empty() {
                                self.code.fix_position();
                            }
                            for edge in edges.jumps {
                                self.code.patch_jump(edge, head)?;
                            }
                        }
                    }
                } else {
                    let mut diagnostics = Vec::new();
                    let mut pool = Pool::default();
                    let mut probe = self.type_probe(&mut pool);
                    probe.diagnostics = Some(&mut diagnostics);
                    let result = probe.checked_expr(condition, &Type::Boolean);
                    for diagnostic in diagnostics {
                        self.attribution_error(diagnostic.offset, diagnostic.kind);
                    }
                    result?;

                    if !self.loop_breaks() {
                        self.recover_bindings(condition, false, scope, false);
                    }
                }
                if matches!(constant, Some(crate::constant::Constant::Bool(true))) {
                    self.impossible_loop_exit();
                }
                if self.loop_breaks() {
                    self.truncate_locals(scope);
                } else {
                    self.match_bindings.retain(|&i| i < scope);
                }
                self.conditional = before;
                return self.finish_break_target(falls);
            }
            Stmt::Loop(Some(test), body, updates, _) if test.any_binding(false, &|_| true) => {
                return self.exit_binding_loop(test, body, updates);
            }
            Stmt::Loop(condition, body, updates, body_offset) => {
                let scope = self.locals.len();
                let head = self.loop_head();
                let writes = self.begin_loop_writes();
                let writes_before = self.finals.local_writes.clone();
                let end = if let Some(test) = condition {
                    match self.loop_constant(test)? {
                        Some(crate::constant::Constant::Bool(true)) => None,
                        other => {
                            if matches!(other, Some(crate::constant::Constant::Bool(false))) {
                                self.unreachable_statement(Some(*body_offset))?;
                            }
                            Some(self.condition_jumps(test, false)?)
                        }
                    }
                } else {
                    None
                };
                let before = std::mem::replace(&mut self.conditional, true);
                if self.scoped(scope, |s| s.loop_body_and_updates(body, updates))? {
                    self.check_loop_backedge(&writes_before, &writes)?;
                    self.back_edge(head)?;
                }
                self.conditional = before;
                self.truncate_locals(scope);
                let falls = end.is_some();
                if let Some(exit) = end {
                    self.land_all(exit.jumps)?;
                    self.finals = exit.taken;
                } else {
                    self.impossible_loop_exit();
                }
                let falls = self.finish_break_target(falls)?;
                // TransPatterns declares the bindings in a block around the loop, whose
                // `endScopes` reads the position.
                if condition
                    .as_ref()
                    .is_some_and(|test| !test.bindings(true).is_empty() || test.tests_record(true))
                {
                    self.code.resolve_pending();
                }
                return Ok(falls);
            }
            Stmt::If(condition, yes, no, _) => {
                let scope = self.locals.len();
                let reverse = false;
                let false_bindings = condition.recovered_bindings(false);
                // javac's Lower keeps only the branch a constant condition takes, unless the other
                // declares a class.
                let lowered = if reverse {
                    None
                } else {
                    self.lowered_condition(condition)?
                }
                .filter(|&value| {
                    let other = if value { no } else { yes };
                    if self.classes.compiler_level >= 24 {
                        analyzers::declares_no_class_with_lambdas(other)
                    } else {
                        analyzers::declares_no_class(other)
                    }
                });
                let start = self.code.position();
                self.lower_condition = lowered.is_some();
                let otherwise = self.condition_jumps(condition, reverse)?;
                let lowered = lowered.filter(|_| self.code.position() == start);
                let before = otherwise.taken;
                let yes_continues = self.pruned_branch(lowered == Some(false), |s| {
                    s.scoped(scope, |s| s.block(yes))
                })?;
                self.code.close_locals(scope);
                let bindings = self.hide_bindings(scope);
                let mut yes_finals = std::mem::replace(&mut self.finals, before);
                let end = (yes_continues && !no.is_empty() && lowered.is_none())
                    .then(|| self.code.jump(0xa7, 0));
                // Where the `then` branch falls through, it joins without the bindings.
                if end.is_some() || !yes_continues {
                    self.push_outcome_bindings(&false_bindings, true);
                }
                self.land_all(otherwise.jumps)?;
                let no_continues = self
                    .pruned_branch(lowered == Some(true), |s| s.scoped(scope, |s| s.block(no)))?;
                self.code.close_locals(scope);
                self.hide_bindings(scope);
                if yes_continues && !no_continues {
                    self.restore_bindings(scope, bindings);
                } else if !yes_continues && no_continues {
                    self.push_outcome_bindings(&false_bindings, false);
                }
                // An abrupt exit from a lambda only marks its own locals dead.
                if self.lambda_site.is_some()
                    && self.initializer_static.is_some()
                    && yes_continues != no_continues
                {
                    let (live, abrupt) = if yes_continues {
                        (&mut yes_finals, &mut self.finals)
                    } else {
                        (&mut self.finals, &mut yes_finals)
                    };
                    live.definite.retain(|f| abrupt.definite.contains(f));
                    live.possible.extend(abrupt.possible.drain());
                }
                if yes_continues {
                    if no_continues {
                        self.finals.merge(yes_finals);
                    } else {
                        self.finals = yes_finals;
                    }
                }
                if let Some(end) = end {
                    self.land(end)?;
                }
                // TransPatterns declares the bindings in a block around the `if`. Its `endScopes`
                // reads the position while the last branch emitted still has them defined.
                if !condition.bindings(no.is_empty()).is_empty()
                    || condition.tests_record(no.is_empty())
                {
                    self.code.resolve_pending();
                }
                return Ok(yes_continues || no_continues);
            }
        }
        Ok(true)
    }
}

/// javac's `Lower.checkConflicts` for a user field matching the name and type of a synthetic field
/// in a source superclass, such as `this$0`. Returns position and message.
pub fn synthetic_conflict(
    class: &Class,
    classes: &Classes<'_>,
    raw: bool,
) -> Result<Option<(usize, String)>> {
    if class.fields.iter().all(|f| f.offset.is_none()) {
        return Ok(None);
    }
    // javac excludes synthetic class file members from the member table.
    let mut synthetic = vec![];
    let mut parent = class.parent.as_deref();
    while let Some(name) = parent {
        let Some(owner) = classes.find(name)? else {
            break;
        };
        if owner.source.is_none() {
            break;
        }
        if let Some(outer) = owner.outer_instance()
            && classes.emits_outer_this(owner)?
        {
            synthetic.push((classes.outer_field(owner)?, Type::Object(outer.to_owned())));
        }
        synthetic.extend(
            owner
                .fields
                .iter()
                .filter(|f| f.flags & SYNTHETIC != 0)
                .map(|f| (f.name.clone(), f.ty.erased())),
        );
        parent = owner.parent.as_deref();
    }
    for field in class.fields.iter().filter(|f| f.flags & SYNTHETIC == 0) {
        let Some(offset) = field.offset else {
            continue;
        };
        let erased = field.ty.erased();
        if synthetic
            .iter()
            .any(|(name, ty)| *name == field.name && *ty == erased)
        {
            let location = clashes::class_label(classes, class, raw);
            let name = &field.name;
            return Ok(Some((
                offset,
                if raw {
                    format!(
                        "compiler.err.cannot.generate.class: {location}, (compiler.misc.synthetic.name.conflict: {name}, {location})"
                    )
                } else {
                    format!(
                        "error while generating class {location}: the symbol {name} conflicts with a compiler-synthesized symbol in {location}"
                    )
                },
            )));
        }
    }
    Ok(None)
}

/// Class name as rendered in javac's `compiler.misc.location`.
pub(crate) fn location_name(classes: &Classes, owner: &Class, qualified: bool) -> String {
    if let Some(local) = &owner.local {
        local.name.clone()
    } else if qualified {
        classes.qualified_name(&owner.name)
    } else {
        crate::diagnostics::TypePrinter::new(classes).print(&owner.declaration_type())
    }
}

struct BranchParameters {
    params: Vec<Type>,
    captured: Vec<infer::CapturedCall>,
    selected: Option<usize>,
    /// The selected method packs trailing arguments into a varargs array.
    expand: bool,
}

/// Where `save_call_arguments` puts each argument.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ArgumentStorage {
    /// Buffers that `emit_arguments` places above the receiver.
    Buffers,
    /// Held on the operand stack, as javac leaves them below a switch expression with `try`.
    Held,
    /// Locals.
    Locals,
}

/// Names an argument already compiled into `SavedCallArguments::code`. Reading it emits nothing.
const STACKED_ARGUMENT: &str = "<stacked-arg:";

#[derive(Default)]
struct SavedCallArguments {
    unchecked: bool,
    code: Vec<Code>,
    names: Vec<Expr>,
    types: Vec<Type>,
    errors: calls::ArgumentErrors,
}

/// Enclosing instance passed to a constructor at `new`.
pub(crate) enum AllocationOuter {
    /// Enclosing instance required by the class, if any.
    Enclosing,
    /// The compiled qualifier of `e.new C()` and its type.
    Qualified(Code, Type),
    Anonymous {
        body_end: usize,
        enclosing: bool,
        qualifier: Option<(Code, Type)>,
    },
}

/// Primitive widening (JLS 5.1.2) between distinct numeric types.
fn widens(from: &Type, to: &Type) -> bool {
    if !from.numeric() || !to.numeric() {
        return false;
    }
    match (from, to) {
        (Type::Byte, Type::Short) => true,
        (Type::Byte | Type::Short | Type::Char, Type::Byte | Type::Short | Type::Char) => false,
        _ => {
            from.numeric_kind() < to.numeric_kind()
                || from.numeric_kind() == 0 && *to == Type::Int && *from != Type::Int
        }
    }
}

fn none_dereference() -> BodyError {
    BodyError::MethodDeclaration("compiler.err.cant.deref: compiler.misc.type.none".into())
}
