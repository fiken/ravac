use super::*;

use crate::signature::{Bindings, formals, ty};

fn bind_formals<'a>(vars: &mut Bindings<'a>, parameters: &[(&'a str, Vec<&str>)], args: &[Type]) {
    vars.extend(
        parameters
            .iter()
            .map(|(name, _)| *name)
            .zip(args.iter().cloned())
            .rev(),
    );
}

pub(super) fn hierarchy_rank<'a>(
    classes: &'a Classes<'_>,
    name: &'a str,
    ranks: &mut HashMap<&'a str, usize>,
) -> usize {
    if let Some(&rank) = ranks.get(name) {
        return rank;
    }
    ranks.insert(name, 0);
    let rank = classes
        .get(name)
        .ok()
        .filter(|c| c.name != "java/lang/Object")
        .map_or(0, |c| {
            c.parent
                .iter()
                .chain(&c.interfaces)
                .map(|n| hierarchy_rank(classes, n, ranks))
                .max()
                .unwrap_or(0)
                + 1
        });
    ranks.insert(name, rank);
    rank
}

pub(super) fn order_intersection(classes: &Classes<'_>, bounds: &mut [Type]) {
    let mut ranks = HashMap::default();
    bounds.sort_by_cached_key(|ty| {
        let class = ty.declared_name().and_then(|n| classes.get(n).ok());
        class.map(|c| {
            (
                c.flags & INTERFACE != 0,
                std::cmp::Reverse(hierarchy_rank(classes, &c.name, &mut ranks)),
                classes.qualified_name(&c.name),
            )
        })
    });
}

pub(super) fn glb(classes: &Classes, mut types: Vec<Type>) -> Option<Type> {
    let subtype = |a: &Type, b: &Type| assignable(classes, a, b).unwrap_or(false);
    types.dedup();
    let mut minimal: Vec<Type> = vec![];
    for t in &types {
        if types.iter().any(|o| {
            o != t
                && (subtype(o, t)
                    || conversions::unchecked_conversion(classes, o, t).unwrap_or(false))
                && (!subtype(t, o) || matches!(o, Type::Capture(c) if c.upper == *t))
        }) {
            continue;
        }
        if minimal.iter().any(|m| m == t || subtype(m, t)) {
            continue;
        }
        minimal.push(t.clone());
    }
    match minimal.len() {
        0 => Some(Type::from_bounds(vec![])),
        1 => minimal.pop(),
        _ => {
            let interface = |t: &Type| {
                !matches!(t, Type::Variable(..) | Type::Capture(_))
                    && t.class_name()
                        .and_then(|n| classes.get(&n).ok())
                        .is_some_and(|c| c.flags & INTERFACE != 0)
            };
            if minimal.iter().any(|ty| matches!(ty, Type::Array(_)))
                || minimal.iter().filter(|t| !interface(t)).count() > 1
            {
                // As javac does, retry with lower-bounded capture variables
                // replaced by their lower bounds.
                let lowered: Vec<Type> = minimal
                    .iter()
                    .map(|t| match t {
                        Type::Capture(c) => match &c.wildcard {
                            Type::Super(lower) => (**lower).clone(),
                            _ => t.clone(),
                        },
                        _ => t.clone(),
                    })
                    .collect();
                return (lowered != minimal)
                    .then(|| glb(classes, lowered))
                    .flatten();
            }
            order_intersection(classes, &mut minimal);
            Some(Type::Intersection(minimal))
        }
    }
}

pub(super) fn capture_conversion(classes: &Classes<'_>, actual: Type, expr: &Expr) -> Type {
    capture_at(classes, actual, std::ptr::from_ref(expr) as usize)
}

pub(super) fn capture_receiver(classes: &Classes<'_>, mut receiver: Type, expr: &Expr) -> Type {
    let mut base = &mut receiver;
    loop {
        match base {
            Type::Variable(_, bound) => match &**bound {
                Type::Variable(..) | Type::Capture(_) | Type::Member(..) => base = bound,
                Type::Parameterized(_, args) if has_wildcard(args) => base = bound,
                _ => return receiver,
            },
            Type::Capture(c) => base = &mut c.upper,
            _ => break,
        }
    }
    capture_arguments(classes, base, std::ptr::from_ref(expr) as usize, None);
    receiver
}

pub(super) fn capture_at(classes: &Classes<'_>, mut actual: Type, site: usize) -> Type {
    capture_arguments(classes, &mut actual, site, None);
    actual
}

pub(super) fn has_wildcard(args: &[Type]) -> bool {
    args.iter()
        .any(|t| matches!(t, Type::Wildcard | Type::Extends(_) | Type::Super(_)))
}

fn capture_arguments(
    classes: &Classes<'_>,
    actual: &mut Type,
    site: usize,
    enclosing: Option<&Type>,
) {
    if let Type::Capture(c) = actual
        && let Type::Parameterized(_, args) = &c.upper
        && has_wildcard(args)
    {
        capture_arguments(classes, &mut c.upper, site, None);
        return;
    }
    if let Type::Member(outer, inner) = actual {
        capture_arguments(classes, outer, site, None);
        capture_arguments(classes, inner, site, Some(outer));
        return;
    }
    let Type::Parameterized(name, args) = actual else {
        return;
    };
    if !has_wildcard(args) {
        return;
    }
    let parameters = classes
        .get(name)
        .ok()
        .and_then(|class| class.signature.as_deref())
        .and_then(formals)
        .map(|(parameters, _)| parameters)
        .unwrap_or_default();
    let mut vars = enclosing
        .and_then(|outer| {
            let class = classes.get(&outer.class_name()?).ok()?;
            bindings(classes, class, outer).ok()
        })
        .unwrap_or_default();
    bind_formals(&mut vars, &parameters, args);
    let mut dependent = Vec::new();
    for (index, arg) in args.iter_mut().enumerate() {
        if !matches!(arg, Type::Wildcard | Type::Extends(_) | Type::Super(_)) {
            continue;
        }
        let bounds = parameters.get(index).map_or(&[][..], |p| p.1.as_slice());
        let upper = capture_upper(classes, arg, bounds, &vars);
        if bounds.iter().any(|sig| sig.contains('T')) {
            dependent.push((index, bounds));
        }
        *arg = Type::Capture(Box::new(CapturedType {
            pass: crate::syntax::CapturePass::Checked,
            site,
            owner: name.clone(),
            index,
            wildcard: arg.clone(),
            upper,
        }));
    }
    if !dependent.is_empty() {
        bind_formals(&mut vars, &parameters, args);
        for (index, bounds) in dependent {
            if let Type::Capture(c) = &mut args[index] {
                c.upper = capture_upper(classes, &c.wildcard, bounds, &vars);
            }
        }
    }
    // javac's `Types.capture` keeps the bound itself when both bounds are the same type.
    for arg in args.iter_mut() {
        if let Type::Capture(c) = arg
            && let Type::Super(lower) = &c.wildcard
            && **lower == c.upper
        {
            *arg = c.upper.clone();
        }
    }
}

fn capture_upper(
    classes: &Classes<'_>,
    wildcard: &Type,
    bounds: &[&str],
    vars: &Bindings<'_>,
) -> Type {
    let mut upper = Type::from_bounds(
        bounds
            .iter()
            .filter_map(|sig| ty(&mut &**sig, vars))
            .collect(),
    );
    if let Type::Extends(explicit) = wildcard {
        if assignable(classes, explicit, &upper).unwrap_or(false) {
            upper = (**explicit).clone();
        } else if !assignable(classes, &upper, explicit).unwrap_or(false) {
            upper = Type::Intersection(vec![upper, (**explicit).clone()]);
        }
    }
    upper
}

fn interface_bound(classes: &Classes<'_>, ty: &Type) -> Result<bool> {
    match ty.declared_name() {
        Some(name) => Ok(classes.get(name)?.flags & INTERFACE != 0),
        None => Ok(false),
    }
}

fn compatible_upper_bounds(classes: &Classes<'_>, a: &Type, b: &Type) -> Result<bool> {
    if assignable(classes, a, b)? || assignable(classes, b, a)? {
        return Ok(true);
    }
    if let Type::Intersection(bounds) = a {
        for bound in bounds {
            if !compatible_upper_bounds(classes, bound, b)? {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    if let Type::Intersection(_) = b {
        return compatible_upper_bounds(classes, b, a);
    }
    if interface_bound(classes, a)? || interface_bound(classes, b)? {
        return Ok(true);
    }
    if let Type::Capture(c) = a
        && let Type::Super(lower) = &c.wildcard
    {
        return compatible_upper_bounds(classes, lower, b);
    }
    Ok(false)
}

fn relax_type_arguments(ty: &Type) -> Type {
    match ty {
        Type::Variable(_, upper) => {
            relax_type_arguments(&Type::Extends(Box::new((**upper).clone())))
        }
        Type::Extends(upper) => match relax_type_arguments(upper).read_type() {
            Type::Object(name) if name == "java/lang/Object" => Type::Wildcard,
            bound => Type::Extends(Box::new(bound)),
        },
        Type::Super(lower) if relax_type_arguments(lower) != **lower => Type::Wildcard,
        Type::Parameterized(name, args) => Type::Parameterized(
            name.clone(),
            args.iter().map(relax_type_arguments).collect(),
        ),
        Type::Member(owner, inner) => Type::Member(
            Box::new(relax_type_arguments(owner)),
            Box::new(relax_type_arguments(inner)),
        ),
        Type::Intersection(bounds) => {
            Type::Intersection(bounds.iter().map(relax_type_arguments).collect())
        }
        _ => ty.clone(),
    }
}

pub(super) fn argument_within_bound(
    classes: &Classes<'_>,
    arg: &Type,
    limit: &Type,
    member_variable: bool,
    captured_limit: impl FnOnce() -> Result<Type>,
) -> Result<bool> {
    match arg {
        Type::Extends(upper) => {
            let wild = matches!(limit, Type::Wildcard | Type::Extends(_) | Type::Super(_));
            let from = if wild {
                &limit.clone().read_type()
            } else {
                limit
            };
            if !reference_cast(classes, from, upper)? {
                return Ok(false);
            }
            if wild || member_variable {
                return compatible_upper_bounds(classes, &captured_limit()?, upper);
            }
            compatible_upper_bounds(classes, limit, upper)
        }
        Type::Super(lower) => {
            let mut relaxed = limit;
            while let Type::Variable(_, upper) = relaxed {
                relaxed = upper;
            }
            let relaxed = if matches!(limit, Type::Variable(..)) {
                &relax_type_arguments(relaxed)
            } else {
                relaxed
            };
            if let Type::Variable(_, bound) = lower.as_ref() {
                if matches!(limit, Type::Wildcard | Type::Extends(_) | Type::Super(_)) {
                    return Ok(false);
                }
                reference_cast(classes, bound, relaxed)
            } else {
                assignable(classes, lower, relaxed)
            }
        }
        _ => assignable(classes, arg, limit),
    }
}

pub(super) fn bindings<'a>(
    classes: &'a Classes<'_>,
    class: &'a Class,
    actual: &Type,
) -> Result<Bindings<'a>> {
    let (mut vars, actual) = if let Type::Member(outer, inner) = actual {
        let parent = classes.get(&outer.class_name().ok_or("expected enclosing class")?)?;
        (bindings(classes, parent, outer)?, inner.as_ref())
    } else {
        (Bindings::default(), actual)
    };
    if let Type::Parameterized(_, args) = actual
        && let Some((parameters, _)) = class.signature.as_deref().and_then(formals)
    {
        bind_formals(&mut vars, &parameters, args);
        for ((name, bounds), arg) in parameters.iter().zip(args) {
            if *arg == Type::Wildcard
                && let Some(bound) = bounds.first().filter(|b| **b != "Ljava/lang/Object;")
                && let Some(upper) = ty(&mut &**bound, &vars)
                && !matches!(upper, Type::Wildcard | Type::Super(_) | Type::Extends(_))
            {
                vars.insert(name, Type::Extends(Box::new(upper)));
            }
        }
    }
    Ok(vars)
}

// A classfile signature uses the same name for a hidden enclosing parameter and the visible one.
fn source_instantiation<'t>(
    classes: &Classes<'_>,
    receiver: impl FnOnce() -> Option<&'t Type>,
    declared: &Type,
    vars: &Bindings<'_>,
) -> Option<Type> {
    if !declared.has_hidden_owner() {
        return None;
    }
    let receiver = receiver()?;
    Some(crate::syntax::map_variable_bounds(
        declared,
        &mut |name, bound| {
            let Some(owner) = bound.hidden_owner() else {
                return vars.get(name).cloned();
            };
            hidden_binding(classes, receiver, owner, name)
        },
    ))
}

fn hidden_binding(classes: &Classes<'_>, mut site: &Type, owner: &str, name: &str) -> Option<Type> {
    while site.class_name().as_deref() != Some(owner) {
        let Type::Member(outer, _) = site else {
            return None;
        };
        site = outer;
    }
    bindings(classes, classes.get(owner).ok()?, site)
        .ok()?
        .get(name)
        .cloned()
}

#[derive(Default)]
pub(super) struct ScopedBounds<'a> {
    declarations: &'a [crate::syntax::ScopedTypeBound],
    receiver: Option<Type>,
}

impl<'a> ScopedBounds<'a> {
    pub(super) fn method(
        classes: &Classes<'_>,
        owner: &'a Class,
        method: &Method,
        receiver: Option<&Type>,
    ) -> Self {
        Self::from_site(owner, method, || {
            as_super(classes, receiver?, &owner.name).ok().flatten()
        })
    }

    pub(super) fn from_site(
        owner: &'a Class,
        method: &Method,
        site: impl FnOnce() -> Option<Type>,
    ) -> Self {
        let declarations = Self::source_bounds(owner, method);
        declarations.map_or_else(Self::default, |bounds| Self {
            declarations: bounds,
            receiver: site(),
        })
    }

    pub(super) fn source_bounds(
        owner: &'a Class,
        method: &Method,
    ) -> Option<&'a [crate::syntax::ScopedTypeBound]> {
        let source = owner
            .source
            .as_ref()
            .filter(|s| !s.scoped_bounds.is_empty())?;
        let span = method.source_span.as_deref()?;
        source
            .scoped_bounds
            .range(span.start..span.name)
            .next()
            .map(|(_, bounds)| bounds.as_slice())
    }

    pub(super) fn read(
        &self,
        classes: &Classes<'_>,
        name: &str,
        index: usize,
        signature: &str,
        vars: &Bindings<'_>,
    ) -> Option<Type> {
        if let Some(declared) = self
            .declarations
            .iter()
            .find(|b| b.parameter == name && b.index == index)
            && let Some(bound) =
                source_instantiation(classes, || self.receiver.as_ref(), &declared.ty, vars)
        {
            return Some(bound);
        }
        ty(&mut &*signature, vars)
    }
    pub(super) fn resolve(
        &self,
        classes: &Classes<'_>,
        name: &str,
        bounds: &[&str],
        vars: &Bindings<'_>,
    ) -> Option<Vec<Type>> {
        bounds
            .iter()
            .enumerate()
            .map(|(i, s)| self.read(classes, name, i, s, vars))
            .collect()
    }
}

pub(super) fn specialize_method(
    classes: &Classes<'_>,
    owner: &Class,
    receiver: Option<&Type>,
    method: &Method,
    vars: &Bindings<'_>,
    params: &mut [Type],
    result: &mut Type,
) {
    if receiver.is_none() || owner.hierarchy_sites.is_none() {
        return;
    }
    let actual =
        std::cell::LazyCell::new(|| as_super(classes, receiver?, &owner.name).ok().flatten());
    let specialize = |declared: &Type, to: &mut Type| {
        if let Some(ty) = source_instantiation(classes, || actual.as_ref(), declared, vars) {
            *to = ty;
        }
    };
    specialize(&method.ret, result);
    for (value, (_, declared)) in params.iter_mut().rev().zip(method.params.iter().rev()) {
        specialize(declared, value);
    }
}

pub(super) fn wildcard_upper(
    classes: &Classes<'_>,
    owner: &str,
    args: &[Type],
    index: usize,
) -> Option<Type> {
    let class = classes.get(owner).ok()?;
    let (parameters, _) = formals(class.signature.as_deref()?)?;
    let bounds = &parameters.get(index)?.1;
    let mut vars = Bindings::default();
    bind_formals(&mut vars, &parameters, args);
    Some(Type::from_bounds(
        bounds
            .iter()
            .map(|sig| ty(&mut &**sig, &vars))
            .collect::<Option<_>>()?,
    ))
}

pub(super) fn instance_type(classes: &Classes<'_>, class: &Class) -> Result<Type> {
    instance_type_in(classes, class, None)
}

pub(super) fn instance_type_in(
    classes: &Classes<'_>,
    class: &Class,
    scope: Option<crate::diagnostics::where_clauses::Declaration<'_>>,
) -> Result<Type> {
    let outer = if class.member_name.is_some()
        && let Some(name) = class.outer_instance()
    {
        let owner = classes.get(name)?;
        Some((owner, instance_type_in(classes, owner, scope)?))
    } else {
        None
    };
    let member = if let Some(scope) = scope
        && let Some(signature) = class.signature.as_deref().filter(|s| s.starts_with('<'))
    {
        let shadowed = scope.shadowing_parameters(classes, class);
        let enclosing = std::cell::LazyCell::new(|| {
            let (owner, site) = outer.as_ref()?;
            bindings(classes, owner, site).ok()
        });
        let enclosing = |name: &str, _: Option<&str>| enclosing.as_ref()?.get(name).cloned();
        let owner: std::rc::Rc<str> = class.name.as_str().into();
        let declaration = |name: &str| {
            Some(VariableDeclaration::lexical(
                owner.clone(),
                shadowed.contains(name),
            ))
        };
        crate::signature::qualified_parameters(signature, &[], &enclosing, &declaration)
            .map_or_else(
                || Type::Object(class.name.clone()),
                |params| {
                    Type::Parameterized(
                        class.name.clone(),
                        params.into_iter().map(|(_, ty)| ty).collect(),
                    )
                },
            )
    } else {
        class.declaration_type()
    };
    if let Some((_, parent)) = outer
        && !matches!(parent, Type::Object(_))
    {
        return Ok(Type::Member(Box::new(parent), Box::new(member)));
    }
    Ok(member)
}

pub(super) fn upper_bound(bound: &Type, variable: &Type) -> Type {
    if let Type::Variable(name, _) = variable {
        return replace_variable(bound, name, variable);
    }
    bound.clone()
}

fn replace_variable(bound: &Type, name: &str, replacement: &Type) -> Type {
    map_variables(bound, &|n, _| (n == name).then(|| replacement.clone()))
}

pub(crate) fn as_super(classes: &Classes<'_>, actual: &Type, target: &str) -> Result<Option<Type>> {
    as_super_in_header(classes, actual, target, None)
}

pub(crate) fn as_super_in_header(
    classes: &Classes<'_>,
    actual: &Type,
    target: &str,
    entering: Option<(&str, crate::syntax::HeaderPart)>,
) -> Result<Option<Type>> {
    if matches!(
        actual,
        Type::Object(_) | Type::Parameterized(..) | Type::Member(..)
    ) && actual.class_name().as_deref() == Some(target)
    {
        return Ok(Some(actual.clone()));
    }
    // The result depends only on the type and a fixed hierarchy. Equality ignores some variable and
    // capture data, and local classes acquire parents during compilation.
    let cacheable = entering.is_none() && classes.hierarchy_bound() && fixed_type(actual);
    if cacheable
        && let Some(known) = classes
            .super_cache
            .find(target, |types| types.get(actual).cloned())
    {
        return Ok(known);
    }
    let mut stable = true;
    let result = as_super_uncached(classes, actual, target, entering, &mut stable)?;
    // Results containing type variables share their declarations with copies and cannot be cached.
    if cacheable && stable && result.as_ref().is_none_or(fixed_type) {
        classes.super_cache.update(target, |types| {
            types.insert(actual.clone(), result.clone());
        });
    }
    Ok(result)
}

fn fixed_type(ty: &Type) -> bool {
    match ty {
        Type::Variable(..) | Type::Capture(_) | Type::Intersection(_) => false,
        Type::Array(t) | Type::Extends(t) | Type::Super(t) => fixed_type(t),
        Type::Parameterized(_, args) => args.iter().all(fixed_type),
        Type::Member(outer, inner) => fixed_type(outer) && fixed_type(inner),
        _ => true,
    }
}

fn as_super_uncached(
    classes: &Classes<'_>,
    actual: &Type,
    target: &str,
    entering: Option<(&str, crate::syntax::HeaderPart)>,
    stable: &mut bool,
) -> Result<Option<Type>> {
    let mut pending = vec![(actual.clone(), false)];
    let mut seen = HashSet::default();
    while let Some((t, erased)) = pending.pop() {
        if let Type::Capture(c) = t {
            pending.push((c.upper, erased));
            continue;
        }
        if let Type::Variable(_, bound) = &t {
            pending.push((upper_bound(bound, &t), erased));
            continue;
        }
        if let Type::Intersection(bounds) = t {
            pending.extend(bounds.into_iter().rev().map(|b| (b, erased)));
            continue;
        }
        if !matches!(
            t,
            Type::Object(_) | Type::Parameterized(..) | Type::Member(..)
        ) {
            continue;
        }
        let Some(name) = t.class_name() else {
            continue;
        };
        if name == target {
            return Ok(Some(if erased { t.erased() } else { t }));
        }
        if !seen.insert(name.to_string()) {
            continue;
        }
        if let Some(local) = classes.local_parents.get(name.as_ref()) {
            *stable = false;
            let raw = erased
                || matches!(
                    (&local.declaration, &t),
                    (Type::Parameterized(..), Type::Object(_))
                );
            for parent in &local.types {
                if raw {
                    pending.push((parent.erased(), true));
                    continue;
                }
                let parent = match (&local.declaration, &t) {
                    (Type::Parameterized(_, vars), Type::Parameterized(_, args)) => {
                        map_variables(parent, &|n, _| {
                            vars.iter().zip(args).find_map(|(v, a)| {
                                matches!(v, Type::Variable(id, _) if id == n).then(|| a.clone())
                            })
                        })
                    }
                    _ => parent.clone(),
                };
                pending.push((parent, false));
            }
            continue;
        }
        if !classes.is_subtype(&name, target)? {
            continue;
        }
        let class = classes.get(&name)?;
        *stable &= class.source.is_none() || !classes.is_lexically_local(class)?;
        if erased
            || entering.is_some_and(|h| classes.header_pending(h, &name))
            || has_erased_supertypes(classes, class, &t)?
        {
            return Ok(Some(Type::Object(target.into())));
        }
        pending.extend(
            instantiated_parents(classes, class, &t)?
                .into_iter()
                .map(|p| (p, false)),
        );
    }
    Ok(None)
}

fn has_erased_supertypes(classes: &Classes<'_>, class: &Class, actual: &Type) -> Result<bool> {
    Ok(matches!(actual, Type::Object(_))
        && (class
            .signature
            .as_deref()
            .is_some_and(|s| s.starts_with('<'))
            || class.outer_instance().is_some()
                && matches!(instance_type(classes, class)?, Type::Member(..))))
}

pub(crate) fn direct_parents(
    classes: &Classes<'_>,
    class: &Class,
    actual: &Type,
) -> Result<Vec<Type>> {
    if has_erased_supertypes(classes, class, actual)? {
        return Ok(class
            .parent
            .iter()
            .chain(&class.interfaces)
            .cloned()
            .map(Type::Object)
            .collect());
    }
    instantiated_parents(classes, class, actual)
}

fn instantiated_parents(classes: &Classes<'_>, class: &Class, actual: &Type) -> Result<Vec<Type>> {
    if let Some(parent) = class.anonymous.as_ref().and_then(|a| a.attributed_parent()) {
        return Ok(vec![parent]);
    }
    let parents = class.parent.iter().chain(&class.interfaces);
    let mut signature = class.signature.as_deref().unwrap_or("");
    if signature.starts_with('<') {
        signature = formals(signature).map_or("", |(_, tail)| tail);
    }
    let vars = bindings(classes, class, actual)?;
    Ok(parents
        .enumerate()
        .map(|(i, name)| {
            let declared = class.hierarchy_sites.as_ref().and_then(|sites| {
                let site = if i == 0 && class.parent.is_some() {
                    sites.parent.as_ref()
                } else {
                    sites
                        .interfaces
                        .get(i - usize::from(class.parent.is_some()))
                };
                site?.declared_type.as_deref()
            });
            if let Some(parent) = crate::signature::bound(&mut signature)
                .and_then(|mut sig| ty(&mut sig, &vars))
                .filter(|t| t.class_name().as_deref() == Some(name))
            {
                return declared
                    .and_then(|d| source_instantiation(classes, || Some(actual), d, &vars))
                    .unwrap_or(parent);
            }
            if let Some(declared) = declared {
                return map_variables(declared, &|name, _| vars.get(name).cloned());
            }
            Type::Object(name.clone())
        })
        .collect())
}

pub(super) fn same_instantiation(classes: &Classes<'_>, left: &Type, right: &Type) -> Result<bool> {
    if let (Type::Variable(a, x), Type::Variable(b, y)) = (left, right) {
        return Ok(a == b && x.same_lexical_owner(y).unwrap_or_else(|| x.same_scope(y)));
    }
    if left == right {
        return Ok(true);
    }
    match (left, right) {
        (Type::Array(a), Type::Array(b))
        | (Type::Super(a), Type::Super(b))
        | (Type::Extends(a), Type::Extends(b)) => same_instantiation(classes, a, b),
        (Type::Member(a, inner), Type::Member(b, other)) => {
            Ok(same_instantiation(classes, a, b)? && same_instantiation(classes, inner, other)?)
        }
        (Type::Parameterized(name, a), Type::Parameterized(other, b))
            if name == other && a.len() == b.len() =>
        {
            for (index, (left, right)) in a.iter().zip(b).enumerate() {
                if same_instantiation(classes, left, right)? {
                    continue;
                }
                let (wildcard, args, other) = if matches!(left, Type::Wildcard | Type::Super(_)) {
                    (left, a, right)
                } else {
                    (right, b, left)
                };
                let upper = || wildcard_upper(classes, name, args, index);
                let equivalent = match (wildcard, other) {
                    (Type::Wildcard, Type::Extends(limit)) => {
                        matches!(limit.as_ref(), Type::Object(n) if n == "java/lang/Object")
                            || match upper() {
                                Some(bound) => assignable(classes, &bound, limit)?,
                                None => false,
                            }
                    }
                    (Type::Super(lower), concrete)
                        if !matches!(
                            concrete,
                            Type::Extends(_) | Type::Super(_) | Type::Wildcard
                        ) =>
                    {
                        same_instantiation(classes, lower, concrete)?
                            && match upper() {
                                Some(bound) => same_instantiation(classes, &bound, concrete)?,
                                None => false,
                            }
                    }
                    _ => false,
                };
                if !equivalent {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        _ => Ok(false),
    }
}

pub(crate) fn field_type(
    classes: &Classes<'_>,
    owner: &Class,
    receiver: &Type,
    field: &Field,
) -> Result<(Type, bool)> {
    if field.flags & STATIC == 0
        && (owner.outer_instance().is_some()
            || owner.signature.as_ref().is_some_and(|s| s.starts_with('<')))
    {
        let signature = field
            .binary_signature
            .clone()
            .map_or_else(|| field.ty.signature(), String::from);
        if signature != field.ty.descriptor() {
            match as_super(classes, receiver, &owner.name)? {
                Some(actual @ (Type::Parameterized(..) | Type::Member(..))) => {
                    let vars = bindings(classes, owner, &actual)?;
                    if let Some(ty) =
                        source_instantiation(classes, || Some(&actual), &field.ty, &vars)
                            .or_else(|| ty(&mut signature.as_str(), &vars))
                    {
                        return Ok((ty, false));
                    }
                }
                Some(actual @ Type::Object(_))
                    if has_erased_supertypes(classes, owner, &actual)? =>
                {
                    return Ok((field.ty.erased(), true));
                }
                _ => (),
            }
        }
    }
    Ok((field.ty.clone(), false))
}

/// Member signature with the receiver's type arguments and the method's own type variables.
pub(super) fn member_signature(
    classes: &Classes<'_>,
    owner: &Class,
    receiver: &Type,
    method: &Method,
) -> Result<Option<(Vec<Type>, Type)>> {
    let Some(signature) = method.binary_signature.as_deref() else {
        return Ok(None);
    };
    let mut vars = Bindings::default();
    let actual = as_super(classes, receiver, &owner.name)?;
    if let Some(actual) = &actual {
        vars = bindings(classes, owner, actual)?;
    }
    let mut rest = signature;
    if signature.starts_with('<') {
        let enclosing = |name: &str, hidden: Option<&str>| match hidden {
            Some(owner) => hidden_binding(classes, actual.as_ref()?, owner, name),
            None => vars.get(name).cloned(),
        };
        let Some((formals, tail)) = formals(signature) else {
            return Ok(None);
        };
        let erroneous = owner.erroneous_formals(Some(method));
        let declarations = ScopedBounds::source_bounds(owner, method).unwrap_or_default();
        let Some(own) =
            crate::signature::qualified_parameters(signature, declarations, &enclosing, &|name| {
                erroneous
                    .iter()
                    .any(|&i| formals.get(usize::from(i)).is_some_and(|p| p.0 == name))
                    .then(|| crate::syntax::VariableDeclaration::incomplete(None))
            })
        else {
            return Ok(None);
        };
        vars.extend(own);
        rest = tail;
    }
    Ok(read_member_types(
        classes,
        actual.as_ref(),
        method,
        rest,
        &vars,
        hidden_parameters(owner, method),
    ))
}

pub(super) fn method_types(
    classes: &Classes<'_>,
    owner: &Class,
    receiver: Option<&Type>,
    method: &Method,
) -> Result<Option<(Vec<Type>, Type)>> {
    let Some(signature) = method
        .binary_signature
        .as_deref()
        .filter(|s| s.starts_with('('))
    else {
        return Ok(None);
    };
    let actual = receiver
        .map(|r| as_super(classes, r, &owner.name))
        .transpose()?
        .flatten();
    let vars = match &actual {
        Some(actual) => bindings(classes, owner, actual)?,
        None => Bindings::default(),
    };
    Ok(read_member_types(
        classes,
        actual.as_ref(),
        method,
        signature,
        &vars,
        0,
    ))
}

fn read_member_types(
    classes: &Classes<'_>,
    receiver: Option<&Type>,
    method: &Method,
    signature: &str,
    vars: &Bindings<'_>,
    hidden: usize,
) -> Option<(Vec<Type>, Type)> {
    let mut rest = signature.strip_prefix('(')?;
    let specialize = |declared: &Type, parsed: Type| {
        source_instantiation(classes, || receiver, declared, vars).unwrap_or(parsed)
    };
    let mut params = Vec::with_capacity(method.params.len());
    for (_, declared) in &method.params {
        if params.len() < hidden {
            params.push(declared.clone());
        } else {
            params.push(specialize(declared, ty(&mut rest, vars)?));
        }
    }
    let result = ty(&mut rest.strip_prefix(')')?, vars)?;
    Some((params, specialize(&method.ret, result)))
}

fn bind_result<'a>(
    sig: &mut &'a str,
    target: &Type,
    vars: &mut Bindings<'a>,
    argument_classes: Option<&Classes<'_>>,
    mut lower_bounds: Option<&mut Vec<(&'a str, Type)>>,
) -> Option<()> {
    if let Some(bounds) = lower_bounds.as_mut()
        && let Some((name, tail)) = sig.strip_prefix("+T").and_then(|s| s.split_once(';'))
        && !vars.contains_key(name)
    {
        bounds.push((name, target.clone().read_type()));
        *sig = tail;
        return Some(());
    }
    if let Some(classes) = argument_classes
        && sig.starts_with(['+', '-'])
    {
        let mut rest = *sig;
        let compatible = match ty(&mut rest, vars) {
            Some(Type::Super(lower)) => match target {
                Type::Super(actual) => assignable(classes, &lower, actual),
                _ => assignable(classes, &lower, target),
            },
            Some(Type::Extends(upper)) => assignable(classes, target, &upper),
            Some(Type::Wildcard) => {
                // The wildcard supplied no equality bound. Infer the variable from this argument.
                let (name, _) = sig[1..].strip_prefix('T')?.split_once(';')?;
                vars.remove(name);
                Ok(false)
            }
            _ => Ok(false),
        };
        if compatible.ok()? {
            *sig = rest;
            return Some(());
        }
    }
    let lower = sig.starts_with('-');
    *sig = sig.strip_prefix(['+', '-']).unwrap_or(sig);
    if *target == Type::Wildcard {
        let mut rest = *sig;
        if ty(&mut rest, vars).is_some() {
            *sig = rest;
            return Some(());
        }
    }
    if let Some(rest) = sig.strip_prefix('*') {
        *sig = rest;
        return (*target == Type::Wildcard).then_some(());
    }
    let target = match target {
        Type::Super(bound) | Type::Extends(bound) => bound,
        other => other,
    };
    if let (Some(rest), Type::Array(element)) = (sig.strip_prefix('['), target) {
        *sig = rest;
        return bind_result(sig, element, vars, argument_classes, lower_bounds);
    }
    if let Some(rest) = sig.strip_prefix('T') {
        let (name, tail) = rest.split_once(';')?;
        if !target.reference() {
            return None;
        }
        if let Some(old) = vars.get(name) {
            if old != target
                && !(lower && matches!(old, Type::Extends(upper) if **upper == *target))
            {
                return None;
            }
        } else {
            vars.insert(name, target.clone());
        }
        *sig = tail;
    } else if let Type::Parameterized(name, args) = target {
        *sig = sig
            .strip_prefix('L')?
            .strip_prefix(name)?
            .strip_prefix('<')?;
        for arg in args {
            bind_result(
                sig,
                arg,
                vars,
                argument_classes,
                lower_bounds.as_deref_mut(),
            )?;
        }
        *sig = sig.strip_prefix(">;")?;
    } else {
        *sig = sig.strip_prefix(&target.descriptor())?;
    }
    Some(())
}

/// A local class in an instance of a generic type carries that instantiation even when unnamed in the source.
pub(super) fn local_cast_type(classes: &Classes<'_>, ty: &Type) -> Result<Option<Type>> {
    match ty {
        Type::Array(element) => {
            return Ok(local_cast_type(classes, element)?.map(|ty| ty.array_of(1)));
        }
        Type::Member(outer, inner) => {
            return Ok(local_cast_type(classes, outer)?
                .map(|outer| Type::Member(outer.into(), inner.clone())));
        }
        Type::Object(name) | Type::Parameterized(name, _) if name.contains('$') => {}
        _ => return Ok(None),
    }
    let name = ty.class_name().unwrap();
    let Some(class) = classes.find(&name)? else {
        return Ok(None);
    };
    let Some(parent) = class.outer_instance() else {
        return Ok(None);
    };
    if matches!(ty, Type::Object(_)) && classes.class_parameters(&name)? != ClassParameters::None {
        return Ok(None);
    }
    let parent = classes.get(parent)?;
    let declaration = instance_type_in(
        classes,
        parent,
        Some(crate::diagnostics::where_clauses::Declaration(class, None)),
    )?;
    let outer = match local_cast_type(classes, &declaration)? {
        Some(outer) => outer,
        None if class.local.is_some() && !declaration.reifiable() => declaration,
        None => return Ok(None),
    };
    Ok(Some(Type::Member(outer.into(), ty.clone().into())))
}

pub(super) fn cast_supertype(
    classes: &Classes<'_>,
    from: &Type,
    name: &str,
) -> Result<Option<Type>> {
    let Some(projected) = as_super(classes, from, name)? else {
        return Ok(None);
    };
    Ok(Some(
        local_cast_type(classes, &projected)?.unwrap_or(projected),
    ))
}

pub(super) fn narrowing_type(
    ctx: &Context<'_, '_>,
    target: &Type,
    source: &Type,
) -> Result<Option<Type>> {
    fn freshen(ty: &Type, parameters: &mut Vec<(String, Type)>) -> Type {
        match ty {
            Type::Member(outer, inner) => Type::Member(
                freshen(outer, parameters).into(),
                freshen(inner, parameters).into(),
            ),
            Type::Parameterized(owner, args) => Type::Parameterized(
                owner.clone(),
                args.iter()
                    .map(|arg| {
                        let Type::Variable(_, bound) = arg else {
                            return arg.clone();
                        };
                        let index = parameters.len();
                        parameters.push((owner.clone(), arg.clone()));
                        Type::Variable(format!("#cast.{index}"), bound.clone())
                    })
                    .collect(),
            ),
            other => other.clone(),
        }
    }
    fn constrain(pattern: &Type, actual: &Type, vars: &mut HashMap<String, Type>) {
        match (pattern, actual) {
            (Type::Variable(name, _), value) => {
                let entry = vars.entry(name.clone()).or_insert_with(|| value.clone());
                if entry != value {
                    *entry = Type::Wildcard;
                }
            }
            (Type::Parameterized(a, xs), Type::Parameterized(b, ys)) if a == b => {
                for (x, y) in xs.iter().zip(ys) {
                    constrain(x, y, vars);
                }
            }
            (Type::Array(x), Type::Array(y)) => constrain(x, y, vars),
            (Type::Member(a, b), Type::Member(x, y)) => {
                constrain(a, x, vars);
                constrain(b, y, vars);
            }
            _ => {}
        }
    }
    let Some(name) = source.class_name() else {
        return Ok(None);
    };
    let classes = ctx.classes;
    let owner = classes.get(&target.class_name().ok_or("missing narrowing type")?)?;
    let declared = instance_type(classes, owner)?;
    let declared = local_cast_type(classes, &declared)?.unwrap_or(declared);
    let mut parameters = vec![];
    let declared = freshen(&declared, &mut parameters);
    let Some(pattern) = cast_supertype(classes, &declared, &name)? else {
        return Ok(None);
    };
    let mut vars = HashMap::default();
    constrain(&pattern, source, &mut vars);
    let scope = crate::diagnostics::where_clauses::Declaration(ctx.class, Some(ctx.lexical_method));
    let instantiate = |n: &str, _: &Type| {
        let index: usize = n.strip_prefix("#cast.")?.parse().ok()?;
        let (owner, declaration) = parameters.get(index)?;
        if let Some(ty) = vars.get(n) {
            return Some(ty.clone());
        }
        let Type::Variable(name, _) = declaration else {
            return None;
        };
        let owner = classes.get(owner).ok()?;
        Some(
            if source.contains_variable(&|v| {
                matches!(v, Type::Variable(n, bound) if n == name && bound.lexical_owner().map_or_else(
                    || scope.class_parameter(classes, name, owner), |class| class == owner.name))
            }) {
                declaration.clone()
            } else {
                Type::Wildcard
            },
        )
    };
    Ok(
        assignable(classes, &map_variables(&pattern, &instantiate), source)?
            .then(|| map_variables(&declared, &instantiate)),
    )
}

pub(super) fn constructed_type(
    classes: &Classes<'_>,
    class: &Class,
    target: &Type,
) -> Result<Type> {
    if target.class_name().as_deref() == Some(&class.name)
        && (matches!(target, Type::Member(..))
            || matches!(target, Type::Parameterized(_, args) if args.iter().all(|t|
                !matches!(t, Type::Wildcard | Type::Extends(_) | Type::Super(_)))))
    {
        check_type(target, classes)?;
        return Ok(target.clone());
    }
    let raw = Type::Object(class.name.clone());
    let Type::Parameterized(supertype, _) = target else {
        return Ok(raw);
    };
    let declared = class.declaration_type();
    let Some(projected) = as_super(classes, &declared, supertype)? else {
        return Ok(raw);
    };
    let signature = projected.signature();
    let mut vars = Bindings::default();
    if bind_result(&mut signature.as_str(), target, &mut vars, None, None).is_some()
        && let Some(inferred) = ty(&mut declared.signature().as_str(), &vars)
    {
        check_type(&inferred, classes)?;
        return Ok(inferred);
    }
    Ok(raw)
}

pub(super) fn needs_diamond(owner: &Class, receiver: Option<&Type>) -> bool {
    match receiver {
        Some(Type::Wildcard) => true,
        Some(Type::Member(_, inner)) if matches!(inner.as_ref(), Type::Object(_)) => owner
            .signature
            .as_deref()
            .is_some_and(|s| s.starts_with('<')),
        _ => false,
    }
}

pub(super) fn diamond_context(
    ctx: &Context<'_, '_>,
    owner: &Class,
    target: &Type,
    args: &[Expr],
) -> Option<Type> {
    if args.is_empty()
        || !(*target == Type::Wildcard
            || matches!(target, Type::Parameterized(_, ts)
        if ts.iter().any(|t| matches!(t, Type::Wildcard | Type::Extends(_) | Type::Super(_)))))
    {
        return None;
    }
    let actual: Vec<_> = args
        .iter()
        .map(|arg| {
            let ty = ctx
                .type_probe(&mut Pool::default())
                .expr(arg)
                .unwrap_or(Type::Null);
            capture_conversion(ctx.classes, ty, arg)
        })
        .collect();
    let mut inferred = None;
    for ctor in owner.methods.iter().filter(|m| m.name == "<init>") {
        if ctor.flags & VARARGS != 0 && args.len() + 1 >= ctor.params.len() {
            return None;
        }
        if ctor.params.len() != args.len() {
            continue;
        }
        let mut applicable = true;
        for (arg, (_, param)) in actual.iter().zip(&ctor.params) {
            if !ctx.convertible(arg, &param.erased(), true).ok()? {
                applicable = false;
                break;
            }
        }
        if !applicable {
            continue;
        }
        let ty = infer_diamond(ctx.classes, owner, None, ctor, &actual, Some((ctx, args)))?;
        if inferred.as_ref().is_some_and(|t| t != &ty) {
            return None;
        }
        inferred = Some(ty);
    }
    inferred.filter(|t| {
        *target == Type::Wildcard || assignable(ctx.classes, t, target).unwrap_or(false)
    })
}

pub(super) fn diamond_from_arguments(
    classes: &Classes<'_>,
    owner: &Class,
    receiver: Option<&Type>,
    ctor: &Method,
    actual: &[Type],
) -> Option<Type> {
    infer_diamond(classes, owner, receiver, ctor, actual, None)
}

pub(super) fn uninferred_diamond(
    classes: &Classes<'_>,
    owner: &Class,
    enclosing: Option<&Type>,
    ctor: &Method,
    site: usize,
    known: &[Option<Type>],
) -> Option<Vec<Type>> {
    let (class_parameters, _) = formals(owner.signature.as_deref()?)?;
    let mut vars = match enclosing {
        Some(outer) => bindings(classes, classes.get(&outer.class_name()?).ok()?, outer).ok()?,
        None => Bindings::default(),
    };
    let mut values = Vec::new();
    let constructor = ctor.binary_signature.as_deref().and_then(formals);
    for (params, signature, method) in std::iter::once((class_parameters, "", None))
        .chain(constructor.map(|(params, signature)| (params, signature, Some(ctor))))
    {
        for ((name, _), value) in params.iter().zip(&known[values.len()..]) {
            vars.remove(name);
            if let Some(value) = value {
                vars.insert(name, value.clone());
            }
        }
        let pending = params
            .iter()
            .filter(|(name, _)| !vars.contains_key(name))
            .map(|(name, bounds)| (*name, bounds.as_slice()))
            .collect();
        let scoped = method.map_or_else(ScopedBounds::default, |method| {
            ScopedBounds::from_site(owner, method, || {
                let receiver = Type::Parameterized(owner.name.clone(), values.clone());
                Some(super::infer::qualify_diamond(enclosing, receiver))
            })
        });
        default_bounds(classes, &scoped, pending, signature, &mut vars);
        let scope = if method.is_some() { "ctor." } else { "" };
        let prefix = format!("{}{site}.{scope}", crate::syntax::FRESH_VARIABLE);
        vars = crate::signature::resolve_parameters(&params, vars, &prefix, &|_| None)?;
        values.extend(params.iter().map(|(name, _)| vars[name].clone()));
    }
    Some(values)
}

/// Ground the type arguments of a diamond when each has a single resolvable bound.
pub(super) fn diamond_from_bounds(owner: &Class) -> Option<Type> {
    let (formals, _) = formals(owner.signature.as_deref()?)?;
    let mut vars = Bindings::default();
    for (name, bounds) in &formals {
        let [mut bound] = bounds[..] else {
            return None;
        };
        let limit = ty(&mut bound, &vars)?;
        vars.insert(name, limit);
    }
    Some(Type::Parameterized(
        owner.name.clone(),
        formals.iter().map(|(n, _)| vars[n].clone()).collect(),
    ))
}

fn infer_diamond(
    classes: &Classes<'_>,
    owner: &Class,
    receiver: Option<&Type>,
    ctor: &Method,
    actual: &[Type],
    source: Option<(&Context<'_, '_>, &[Expr])>,
) -> Option<Type> {
    let (formals, _) = formals(owner.signature.as_deref()?)?;
    let mut vars = match receiver {
        Some(t @ Type::Member(..)) => bindings(classes, owner, t).ok()?,
        _ => Bindings::default(),
    };
    for (name, _) in &formals {
        vars.remove(name);
    }
    if let Some(inputs) = ctor
        .binary_signature
        .as_deref()
        .and_then(|s| s.strip_prefix('('))
    {
        let mut symbols = vars.clone();
        for (name, bounds) in &formals {
            symbols.insert(name, inference_variable(name, bounds, &symbols));
        }
        let mut rest = inputs;
        for arg in actual {
            let mut formal = rest;
            ty(&mut rest, &symbols)?;
            if *arg != Type::Null {
                bind_argument(classes, &mut formal, arg.capture_upper_bound(), &mut vars);
            }
        }
        if let Some((ctx, args)) = source {
            infer_constructor_callbacks(ctx, ctor, args, inputs, symbols, &mut vars)?;
        }
    }
    for (name, bounds) in &formals {
        if !vars.contains_key(name) {
            let mut bound = *bounds.first()?;
            let limit = ty(&mut bound, &vars)?;
            vars.insert(name, limit);
        }
    }
    check_bounds(
        classes,
        &formals,
        &vars,
        false,
        owner.erroneous_formals(None),
        &ScopedBounds::default(),
    )?;
    let inner = Type::Parameterized(
        owner.name.clone(),
        formals.iter().map(|(n, _)| vars[n].clone()).collect(),
    );
    Some(match receiver {
        Some(Type::Member(outer, _)) => Type::Member(outer.clone(), Box::new(inner)),
        _ => inner,
    })
}

fn infer_constructor_callbacks<'a>(
    ctx: &Context<'_, '_>,
    ctor: &Method,
    args: &[Expr],
    inputs: &str,
    mut symbols: Bindings<'a>,
    vars: &mut Bindings<'a>,
) -> Option<()> {
    let functional = |arg: &Expr| {
        matches!(
            arg,
            Expr::Lambda(_) | Expr::MethodReference(..) | Expr::ArrayConstructor(..)
        )
    };
    if !args.iter().any(functional) {
        return Some(());
    }
    while vars.len() < symbols.len() {
        symbols.extend(vars.clone());
        let before = vars.len();
        for (&name, marker) in &symbols {
            if vars.contains_key(name) {
                continue;
            }
            let mut rest = inputs;
            let mut outputs = vec![];
            for arg in args {
                let formal = ty(&mut rest, &symbols)?;
                if functional(arg)
                    && let Some(output) = ctx.callback_result(ctor, arg, &formal, marker)
                {
                    outputs.push(output);
                }
            }
            if let Some(output) = common_reference_type(ctx.classes, &outputs) {
                vars.insert(name, output);
            }
        }
        if vars.len() == before {
            break;
        }
    }
    Some(())
}

pub(super) fn lexical_parameters<'a>(
    classes: &'a Classes<'_>,
    owner: &'a Class,
) -> Option<Bindings<'a>> {
    let mut scopes = vec![];
    let mut current = owner;
    while current.hierarchy_sites.is_some() {
        let Some(name) = current.enclosing.as_deref() else {
            break;
        };
        let outer = classes.find(name).ok()??;
        if let Some((name, descriptor)) = current.enclosing_method()
            && let Some(method) = outer
                .methods
                .iter()
                .find(|m| m.name == *name && outer.binary_descriptor(m) == *descriptor)
        {
            scopes.extend(method.binary_signature.as_deref());
        }
        scopes.extend(outer.signature.as_deref());
        current = outer;
    }
    let mut vars = Bindings::default();
    for sig in scopes.into_iter().rev() {
        if let Some(parameters) =
            crate::signature::scoped_parameters(sig, &|name| vars.get(name).cloned())
        {
            vars.extend(parameters);
        }
    }
    Some(vars)
}

pub(super) fn receiver_bindings<'a>(
    classes: &'a Classes<'_>,
    owner: &'a Class,
    receiver: Option<&Type>,
) -> Option<Bindings<'a>> {
    let mut vars = match receiver {
        Some(r) => bindings(classes, owner, &as_super(classes, r, &owner.name).ok()??).ok(),
        None => Some(Bindings::default()),
    }?;
    let mut scope = owner;
    while scope.hierarchy_sites.is_some() {
        if scope.local.is_some() || scope.anonymous.is_some() {
            for (name, ty) in lexical_parameters(classes, scope)? {
                vars.entry(name).or_insert(ty);
            }
            break;
        }
        let Some(outer) = scope.enclosing.as_deref() else {
            break;
        };
        scope = classes.find(outer).ok()??;
    }
    Some(vars)
}

fn throws_types(signature: &str, vars: &Bindings<'_>) -> Option<Vec<Type>> {
    let (_, throws) = signature.split_once('^')?;
    throws.split('^').map(|mut s| ty(&mut s, vars)).collect()
}

pub(super) fn receiver_throws(
    classes: &Classes<'_>,
    owner: &Class,
    receiver: Option<&Type>,
    method: &Method,
) -> Option<Vec<Type>> {
    let sig = method.binary_signature.as_deref()?;
    if !sig.starts_with('(') || !sig.contains('^') {
        return None;
    }
    throws_types(sig, &receiver_bindings(classes, owner, receiver)?)
}

pub(super) fn declared_throws(
    classes: &Classes<'_>,
    owner: &Class,
    receiver: Option<&Type>,
    method: &Method,
) -> Vec<Type> {
    let from_signature = || {
        let sig = method.binary_signature.as_deref()?;
        if !sig.contains('^') {
            return None;
        }
        let mut vars = receiver_bindings(classes, owner, receiver)?;
        if sig.starts_with('<') {
            let parameters =
                crate::signature::scoped_parameters(sig, &|name| vars.get(name).cloned())?;
            vars.extend(parameters);
        }
        throws_types(sig, &vars)
    };
    from_signature().unwrap_or_else(|| {
        method
            .exceptions
            .iter()
            .cloned()
            .map(Type::Object)
            .collect()
    })
}

pub(super) fn exception_names(types: &[Type]) -> Option<Vec<String>> {
    types
        .iter()
        .map(|t| t.clone().read_type().class_name().map(|n| n.into_owned()))
        .collect()
}

fn bind_argument<'a>(
    classes: &Classes<'_>,
    sig: &mut &'a str,
    arg: &Type,
    vars: &mut Bindings<'a>,
) -> Option<()> {
    infer_argument(classes, sig, arg, vars, None)
}

fn infer_argument<'a>(
    classes: &Classes<'_>,
    sig: &mut &'a str,
    arg: &Type,
    vars: &mut Bindings<'a>,
    lower: Option<&mut HashMap<&'a str, Vec<Type>>>,
) -> Option<()> {
    let mut next = *sig;
    let projection = if let Some(formal) = next.strip_prefix('L')
        && let Some((owner, _)) = formal.split_once('<')
        && !owner.contains(';')
        && (matches!(arg, Type::Capture(_)) || arg.class_name().is_some_and(|name| name != owner))
    {
        as_super(classes, arg, owner).ok()?
    } else {
        None
    };
    let boxed = if next.starts_with('T') {
        conversions::wrapper(arg).map(|(name, _)| Type::Object(name.into()))
    } else {
        None
    };
    if let Some((name, tail)) = next.strip_prefix('T').and_then(|s| s.split_once(';'))
        && !vars.contains_key(name)
        && let Some(lower) = lower
    {
        if *arg != Type::Null {
            lower
                .entry(name)
                .or_default()
                .push(boxed.unwrap_or_else(|| match arg {
                    Type::Capture(capture) => capture.upper.clone(),
                    other => other.clone(),
                }));
        }
        *sig = tail;
        return Some(());
    }
    let mut inferred = vars.clone();
    let mut bounds = Vec::new();
    bind_result(
        &mut next,
        projection.as_ref().or(boxed.as_ref()).unwrap_or(arg),
        &mut inferred,
        Some(classes),
        lower.as_ref().map(|_| &mut bounds),
    )?;
    if let Some(lower) = lower {
        for (name, bound) in bounds {
            lower.entry(name).or_default().push(bound);
        }
    }
    *sig = next;
    *vars = inferred;
    Some(())
}

pub(super) fn callback_binding(
    classes: &Classes<'_>,
    pattern: &Type,
    output: &Type,
    variable: &Type,
) -> Option<Type> {
    if *output == Type::Void {
        return None;
    }
    if pattern == variable {
        return Some(output.clone());
    }
    let Type::Variable(name, _) = variable else {
        return None;
    };
    let signature = pattern.signature();
    let mut vars = Bindings::default();
    bind_argument(classes, &mut signature.as_str(), output, &mut vars)?;
    vars.remove(name.as_str())
}

pub(super) fn callback_return_type(classes: &Classes<'_>, mut bounds: Vec<Type>) -> Option<Type> {
    if bounds.iter().any(|t| t.signature().contains("T#")) {
        let fixed: Vec<_> = bounds
            .iter()
            .filter(|t| !t.signature().contains("T#"))
            .cloned()
            .collect();
        let target = common_reference_type(classes, &fixed);
        for input in &mut bounds {
            if !input.signature().contains("T#") {
                continue;
            }
            let mut values = HashMap::default();
            if let Some(target) = &target
                && target_bindings(classes, input, target, &mut values).is_none()
            {
                values.clear();
            }
            *input = map_variables(input, &|name, upper| {
                let key = name.strip_prefix('#')?;
                Some(
                    values
                        .get(key)
                        .cloned()
                        .and_then(|b| b.resolve(classes))
                        .filter(|t| assignable(classes, t, upper).unwrap_or(false))
                        .unwrap_or_else(|| upper.clone()),
                )
            });
        }
    }
    common_reference_type(classes, &bounds)
}

pub(super) fn hidden_parameters(owner: &Class, method: &Method) -> usize {
    if owner.flags & ENUM != 0 && method.name == "<init>" {
        2
    } else {
        0
    }
}

fn inference_variable(name: &str, bounds: &[&str], vars: &Bindings<'_>) -> Type {
    let upper = bounds.iter().filter_map(|s| ty(&mut &**s, vars)).collect();
    Type::Variable(format!("#{name}"), Type::from_bounds(upper).into())
}

fn throws_variable(signature: &str, name: &str) -> bool {
    signature
        .split('^')
        .skip(1)
        .any(|s| s.strip_prefix('T').and_then(|s| s.strip_suffix(';')) == Some(name))
}

pub(super) fn runtime_exception_bound<'t>(
    classes: &Classes<'_>,
    upper: impl IntoIterator<Item = &'t Type>,
) -> Option<Type> {
    let runtime = Type::Object("java/lang/RuntimeException".into());
    upper
        .into_iter()
        .all(|t| assignable(classes, &runtime, t).unwrap_or(false))
        .then_some(runtime)
}

pub(super) fn callback_default(
    classes: &Classes<'_>,
    method: &Method,
    variable: &Type,
) -> Option<Type> {
    let Type::Variable(marker, upper) = variable else {
        return None;
    };
    let name = marker.strip_prefix('#')?;
    let (parameters, sig) = formals(method.binary_signature.as_deref()?)?;
    parameters.iter().find(|(n, _)| *n == name)?;
    if throws_variable(sig, name)
        && let Some(runtime) = runtime_exception_bound(classes, [&**upper])
    {
        return Some(runtime);
    }
    Some((**upper).clone())
}

fn callback_exception_bound(
    ctx: &Context<'_, '_>,
    mut inputs: &str,
    args: &[Expr],
    vars: &Bindings<'_>,
    variable: &Type,
) -> Option<Type> {
    let mut lower = Vec::new();
    let mut constrained = false;
    for arg in args {
        let formal = ty(&mut inputs, vars)?;
        if formal.signature().contains(&variable.signature())
            && let Some(exceptions) = ctx.callback_checked_exceptions(arg, &formal, variable)
        {
            constrained = true;
            lower.extend(exceptions);
        }
    }
    if !constrained {
        return None;
    }
    if !lower.is_empty() {
        return common_reference_type(ctx.classes, &lower);
    }
    let Type::Variable(_, upper) = variable else {
        return None;
    };
    let runtime = Type::Object("java/lang/RuntimeException".into());
    Some(if assignable(ctx.classes, &runtime, upper).ok()? {
        runtime
    } else {
        (**upper).clone()
    })
}

pub(super) fn argument_context(
    ctx: &Context<'_, '_>,
    method: &calls::Candidate<'_>,
    receiver: Option<&Type>,
    prefix: &[Type],
    args: &[Expr],
) -> Option<Type> {
    let arg = args.first()?;
    let (formals, signature) = formals(method.binary_signature.as_deref()?)?;
    let mut inputs = signature.strip_prefix('(')?;
    let mut vars = receiver_bindings(ctx.classes, method.owner, receiver)?;
    for (name, _) in &formals {
        vars.remove(name);
    }
    let fixed = method.params.len() - usize::from(method.flags & VARARGS != 0);
    let expanded = method.flags & VARARGS != 0
        && prefix.len() >= fixed
        && matches!(
            arg,
            Expr::Lambda(_) | Expr::MethodReference(..) | Expr::ArrayConstructor(..)
        );
    let fixed_prefix = if expanded { &prefix[..fixed] } else { prefix };
    for input in fixed_prefix.get(hidden_parameters(method.owner, method)..)? {
        if bind_argument(ctx.classes, &mut inputs, input, &mut vars).is_none() {
            ty(&mut inputs, &vars)?;
        }
    }
    if expanded {
        inputs = inputs.strip_prefix('[')?;
        for input in &prefix[fixed..] {
            bind_argument(ctx.classes, &mut &*inputs, input, &mut vars)?;
        }
        for argument in &args[1..] {
            if !matches!(
                argument,
                Expr::Lambda(_) | Expr::MethodReference(..) | Expr::ArrayConstructor(..)
            ) && let Ok(input) = ctx.type_probe(&mut Pool::default()).expr(argument)
            {
                bind_argument(ctx.classes, &mut &*inputs, &input, &mut vars);
            }
        }
    }
    let mut missing = vec![];
    for (name, bounds) in &formals {
        if !vars.contains_key(name) {
            let marker = inference_variable(name, bounds, &vars);
            vars.insert(name, marker.clone());
            missing.push((name, marker));
        }
    }
    if !missing.is_empty() && matches!(arg, Expr::Lambda(_) | Expr::MethodReference(..)) {
        let parameter = ty(&mut &*inputs, &vars)?;
        let (_, params, _) = ctx.functional_signature(&parameter).ok()?;
        let declared = match arg {
            Expr::Lambda(lambda) if !lambda.explicit_types.is_empty() => {
                Some(lambda.explicit_types.clone())
            }
            Expr::MethodReference(base, name, _, _)
                if params.iter().any(|t| t.signature().contains('#')) =>
            {
                ctx.reference_inputs(base, name, params.len())
            }
            _ => None,
        };
        if let Some(declared) = declared {
            if params.len() != declared.len() {
                return None;
            }
            let mut values = HashMap::default();
            for (formal, declared) in params.iter().zip(&declared) {
                if formal.signature().contains('#') {
                    let boxed = conversions::wrapper(declared).map(|(n, _)| Type::Object(n.into()));
                    target_bindings(
                        ctx.classes,
                        formal,
                        boxed.as_ref().unwrap_or(declared),
                        &mut values,
                    )?;
                }
            }
            for (name, _) in &missing {
                if let Some(inferred) = values.remove(**name) {
                    vars.insert(name, inferred.resolve(ctx.classes)?);
                }
            }
        } else if !expanded && args.len() > 1 {
            let shared: Vec<_> = missing
                .iter()
                .filter_map(|(name, marker)| {
                    params
                        .iter()
                        .any(|p| p.signature().contains(&marker.signature()))
                        .then_some(**name)
                })
                .collect();
            if !shared.is_empty() {
                bind_later_inputs(ctx, method, prefix.len(), args, inputs, &shared, &mut vars)?;
            }
        }
    }
    for (name, marker) in missing {
        let parameter = ty(&mut &*inputs, &vars)?;
        if parameter.signature().contains(&marker.signature()) {
            let inferred = if expanded {
                let outputs: Vec<_> = args
                    .iter()
                    .filter_map(|a| ctx.callback_result(method, a, &parameter, &marker))
                    .collect();
                common_reference_type(ctx.classes, &outputs)
            } else {
                ctx.callback_result(method, arg, &parameter, &marker)
            }
            .or_else(|| callback_exception_bound(ctx, inputs, args, &vars, &marker))
            .or_else(|| {
                let Expr::Lambda(_) = arg else {
                    return None;
                };
                let (_, inputs, result) = ctx.functional_signature(&parameter).ok()?;
                if inputs.iter().any(|input| input.signature().contains('#'))
                    || !result.signature().contains(&marker.signature())
                {
                    return None;
                }
                callback_default(ctx.classes, method, &marker)
            })?;
            vars.insert(name, inferred);
        }
    }
    check_bounds(
        ctx.classes,
        &formals,
        &vars,
        true,
        method.owner.erroneous_formals(Some(method)),
        &ScopedBounds::method(ctx.classes, method.owner, method, receiver),
    )?;
    let target = ty(&mut inputs, &vars)?;
    Some(if expanded { target.array_of(1) } else { target })
}

fn bind_later_inputs<'a>(
    ctx: &Context<'_, '_>,
    method: &Method,
    prefix: usize,
    args: &[Expr],
    mut tail: &'a str,
    shared: &[&'a str],
    vars: &mut Bindings<'a>,
) -> Option<()> {
    let mut inferred = vars.clone();
    for name in shared {
        inferred.remove(name);
    }
    let variables: Vec<_> = shared.iter().map(|name| format!("T{name};")).collect();
    let fixed = method.params.len() - usize::from(method.flags & VARARGS != 0);
    ty(&mut tail, vars)?;
    let mut lower = HashMap::default();
    for (i, argument) in args.iter().enumerate().skip(1) {
        let vararg = method.flags & VARARGS != 0 && prefix + i >= fixed;
        let formal = tail;
        let mut next = tail;
        ty(&mut next, vars)?;
        let parameter = &formal[..formal.len() - next.len()];
        if !vararg {
            tail = next;
        }
        if !variables.iter().any(|v| parameter.contains(v)) {
            continue;
        }
        let mut evidence = vec![];
        ctx.argument_evidence(argument, &mut evidence);
        for actual in evidence {
            if !vararg
                || prefix + args.len() == method.params.len() && matches!(actual, Type::Array(_))
            {
                let fixed = infer_argument(
                    ctx.classes,
                    &mut &*parameter,
                    &actual,
                    &mut inferred,
                    Some(&mut lower),
                );
                if !vararg || fixed.is_some() {
                    continue;
                }
            }
            let mut element = parameter.strip_prefix('[')?;
            infer_argument(
                ctx.classes,
                &mut element,
                &actual,
                &mut inferred,
                Some(&mut lower),
            );
        }
    }
    for name in shared {
        if let Some(value) = inferred
            .remove(name)
            .or_else(|| common_reference_type(ctx.classes, lower.get(name)?))
        {
            vars.insert(name, value);
        }
    }
    Some(())
}

fn nested_wildcard(ty: &Type) -> bool {
    fn contains(ty: &Type) -> bool {
        match ty {
            Type::Wildcard | Type::Super(_) | Type::Extends(_) => true,
            Type::Array(t) => contains(t),
            Type::Member(outer, inner) => contains(outer) || contains(inner),
            Type::Parameterized(_, args) => args.iter().any(contains),
            _ => false,
        }
    }
    ty.direct_arguments().iter().any(|arg| {
        let inner = match arg {
            Type::Super(t) | Type::Extends(t) => &**t,
            t => t,
        };
        match inner {
            Type::Array(t) => contains(t),
            _ => inner.direct_arguments().iter().any(contains),
        }
    })
}

pub(super) fn input_context(
    classes: &Classes<'_>,
    receiver: Option<&Type>,
    method: &calls::Candidate<'_>,
    prefix: &[Type],
    argument: &Expr,
    mut probe: impl FnMut(usize) -> Vec<Type>,
) -> Option<(Type, bool)> {
    let (parameters, sig) = formals(method.binary_signature.as_deref()?)?;
    let inputs = sig.strip_prefix('(')?.split_once(')')?.0;
    let mut sig = inputs;
    let mut vars = receiver_bindings(classes, method.owner, receiver)?;
    let mut unresolved = vars.clone();
    for (name, _) in &parameters {
        vars.remove(name);
        unresolved.insert(name, Type::Wildcard);
    }
    let mut lower = HashMap::default();
    for input in prefix.get(hidden_parameters(method.owner, method)..)? {
        if infer_argument(classes, &mut sig, input, &mut vars, Some(&mut lower)).is_none() {
            ty(&mut sig, &unresolved)?;
        }
    }
    let mut tail = sig;
    ty(&mut tail, &unresolved)?;
    let parameter = &sig[..sig.len() - tail.len()];
    let conditional = matches!(argument, Expr::Conditional(..) | Expr::Switch(_));
    let shared: Vec<_> = parameters
        .iter()
        .filter_map(|(name, _)| {
            let variable = format!("T{name};");
            (parameter.contains(&variable)
                && (conditional || lower.contains_key(name) || tail.contains(&variable)))
            .then_some(variable)
        })
        .collect();
    if !shared.is_empty() {
        let mut remaining = sig;
        let mut index = prefix.len();
        while !remaining.is_empty() {
            let formal = remaining;
            ty(&mut remaining, &unresolved)?;
            let head = &formal[..formal.len() - remaining.len()];
            if shared.iter().any(|v| head.contains(v)) {
                for actual in probe(index) {
                    let mut input = formal;
                    infer_argument(classes, &mut input, &actual, &mut vars, Some(&mut lower));
                }
            }
            index += 1;
        }
    }
    for &(name, _) in &parameters {
        if !vars.contains_key(name) {
            let provisional = lower
                .get(name)
                .and_then(|types| common_reference_type(classes, types));
            vars.insert(name, provisional.unwrap_or(Type::Wildcard));
        }
    }
    let target = ty(&mut sig, &vars)?;
    let nested_variance = matches!(argument, Expr::New(_, _, true, _))
        && !method.fixed_parameters
        && nested_wildcard(&target)
        && parameters.iter().any(|(name, _)| {
            if vars.get(name) != Some(&Type::Wildcard) {
                return false;
            }
            let variable = format!("T{name};");
            parameter.contains(&variable)
                && inputs
                    .match_indices(&variable)
                    .any(|(i, _)| i > 0 && matches!(inputs.as_bytes()[i - 1], b'+' | b'-'))
        });
    Some((target, nested_variance))
}
#[derive(Default, Clone)]
struct TargetBounds {
    exact: Option<Type>,
    lower: Vec<Type>,
    upper: Vec<Type>,
}

impl TargetBounds {
    fn constrain(&mut self, target: &Type) -> Option<()> {
        match target {
            Type::Extends(t) => self.upper.push((**t).clone()),
            Type::Super(t) => self.lower.push((**t).clone()),
            t if t.reference() && self.exact.as_ref().is_none_or(|prev| prev == t) => {
                self.exact = Some(t.clone());
            }
            _ => return None,
        }
        Some(())
    }

    fn resolve(self, classes: &Classes<'_>) -> Option<Type> {
        let fits = |t: &Type| {
            self.lower
                .iter()
                .all(|a| assignable(classes, a, t).unwrap_or(false))
                && self
                    .upper
                    .iter()
                    .all(|b| assignable(classes, t, b).unwrap_or(false))
        };
        if let Some(t) = self.exact {
            return fits(&t).then_some(t);
        }
        common_reference_type(classes, &self.lower)
            .filter(&fits)
            .or_else(|| self.upper.iter().find(|t| fits(t)).cloned())
    }
}

fn target_bindings(
    classes: &Classes<'_>,
    pattern: &Type,
    target: &Type,
    values: &mut HashMap<String, TargetBounds>,
) -> Option<()> {
    if target == &Type::Wildcard
        || matches!(target, Type::Extends(t) | Type::Super(t) if **t == Type::Wildcard)
        || pattern == &Type::Wildcard
    {
        return Some(());
    }
    if let Type::Super(bound) | Type::Extends(bound) = pattern {
        return target_bindings(classes, bound, target, values);
    }
    if let Type::Variable(name, _) = pattern
        && let Some(name) = name.strip_prefix('#')
    {
        return values.entry(name.into()).or_default().constrain(target);
    }
    if let Type::Super(bound) | Type::Extends(bound) = target {
        return target_bindings(classes, pattern, bound, values);
    }
    if let (Type::Array(a), Type::Array(b)) = (pattern, target) {
        return target_bindings(classes, a, b, values);
    }
    if let Type::Parameterized(owner, wanted) = target {
        let Type::Parameterized(_, projected) = as_super(classes, pattern, owner).ok()?? else {
            return None;
        };
        if projected.len() != wanted.len() {
            return None;
        }
        for (a, b) in projected.iter().zip(wanted) {
            target_bindings(classes, a, b, values)?;
        }
        return Some(());
    }
    assignable(classes, pattern, target).ok()?.then_some(())
}

pub(super) fn explicit_lambda_target(
    ctx: &Context<'_, '_>,
    target: &Type,
    declared: &[Type],
) -> Option<Type> {
    let ground = explicit_lambda_parameterization(ctx, target, declared)?;
    (assignable(ctx.classes, &ground, target).ok()? && check_type(&ground, ctx.classes).is_ok())
        .then_some(ground)
}

pub(super) fn explicit_lambda_parameterization(
    ctx: &Context<'_, '_>,
    target: &Type,
    declared: &[Type],
) -> Option<Type> {
    let Type::Parameterized(owner, args) = target else {
        return None;
    };
    if declared.is_empty()
        || !args
            .iter()
            .any(|t| matches!(t, Type::Wildcard | Type::Super(_) | Type::Extends(_)))
    {
        return None;
    }
    let mut formals = args.clone();
    for (i, arg) in formals.iter_mut().enumerate() {
        if matches!(arg, Type::Wildcard | Type::Super(_) | Type::Extends(_)) {
            *arg = Type::Variable(
                format!("#lambda{i}"),
                Type::Object("java/lang/Object".into()).into(),
            );
        }
    }
    let (_, params, _) = ctx
        .functional_signature(&Type::Parameterized(owner.clone(), formals))
        .ok()?;
    if params.len() != declared.len() {
        return None;
    }
    let mut values = HashMap::default();
    for (formal, actual) in params.iter().zip(declared) {
        target_bindings(ctx.classes, formal, actual, &mut values)?;
    }
    let mut inferred = args.clone();
    for (i, t) in inferred.iter_mut().enumerate() {
        if let Some(bound) = values.remove(&format!("lambda{i}")) {
            *t = bound.resolve(ctx.classes)?;
        }
    }
    let ground = Type::Parameterized(owner.clone(), inferred);
    (ground != *target).then_some(ground)
}

fn infer_from_bounds<'a>(
    classes: &Classes<'_>,
    parameters: &[(&'a str, Vec<&'a str>)],
    vars: &mut Bindings<'a>,
) {
    while parameters.iter().any(|(name, _)| !vars.contains_key(name)) {
        let before = vars.len();
        for (name, bounds) in parameters {
            let Some(actual) = vars.get(name).cloned() else {
                continue;
            };
            for bound in bounds {
                if let Some((supertype, _)) =
                    bound.strip_prefix('L').and_then(|s| s.split_once('<'))
                    && let Some(projected) = as_super(classes, &actual, supertype).ok().flatten()
                {
                    let mut inferred = vars.clone();
                    if bind_result(&mut &**bound, &projected, &mut inferred, None, None).is_some() {
                        inferred.retain(|name, t| {
                            !matches!(t, Type::Wildcard | Type::Extends(_) | Type::Super(_))
                                || vars.contains_key(name)
                        });
                        *vars = inferred;
                    }
                }
            }
        }
        if before == vars.len() {
            break;
        }
    }
}

pub(super) fn from_target(
    ctx: &Context<'_, '_>,
    owner: &Class,
    receiver: Option<&Type>,
    method: &Method,
    target: &Type,
    args: &[Expr],
) -> Option<InferredCall> {
    let (parameters, signature) = formals(method.binary_signature.as_deref()?)?;
    let (mut inputs, result) = signature.strip_prefix('(')?.split_once(')')?;
    let classes = ctx.classes;
    let mut vars = receiver_bindings(classes, owner, receiver)?;
    for (name, _) in &parameters {
        vars.remove(name);
    }
    let mut symbols = vars.clone();
    for (name, _) in &parameters {
        symbols.insert(
            name,
            Type::Variable(
                format!("#{name}"),
                Type::Object("java/lang/Object".into()).into(),
            ),
        );
    }
    let mut pattern = ty(&mut &*result, &symbols)?;
    specialize_method(
        classes,
        owner,
        receiver,
        method,
        &symbols,
        &mut [],
        &mut pattern,
    );
    let mut values = HashMap::default();
    target_bindings(classes, &pattern, target, &mut values)?;
    if values.values().any(|b| b.exact.is_none()) {
        let mut rest = inputs;
        for arg in args {
            let Some(Type::Parameterized(owner, patterns)) = ty(&mut rest, &symbols) else {
                continue;
            };
            if !matches!(
                arg,
                Expr::Name(_, _) | Expr::Field(..) | Expr::ReferenceCast(..) | Expr::Index(..)
            ) {
                continue;
            }
            let Ok(actual) = ctx.type_probe(&mut Pool::default()).expr(arg) else {
                continue;
            };
            let actual = capture_conversion(classes, actual, arg);
            if let Some(Type::Parameterized(_, types)) = as_super(classes, &actual, &owner).ok()? {
                for (pattern, t) in patterns.iter().zip(types) {
                    if let Type::Variable(marker, _) = pattern
                        && let Some(bounds) =
                            marker.strip_prefix('#').and_then(|n| values.get_mut(n))
                    {
                        bounds.constrain(&t)?;
                    }
                }
            }
        }
    }
    for (name, _) in &parameters {
        if values.get(*name).is_some_and(|b| b.exact.is_some())
            && let Some(value) = values.remove(*name)
        {
            vars.insert(name, value.resolve(classes)?);
        }
    }
    if !values.is_empty() {
        infer_from_bounds(classes, &parameters, &mut vars);
        for (name, _) in &parameters {
            if let Some(mut value) = values.remove(*name) {
                value.exact = vars.remove(name);
                vars.insert(name, value.resolve(classes)?);
            }
        }
    }
    infer_from_bounds(classes, &parameters, &mut vars);
    if parameters.iter().any(|(name, _)| !vars.contains_key(name)) {
        let needs_target = |arg: &Expr| match arg {
            Expr::Lambda(_) | Expr::MethodReference(..) | Expr::ArrayConstructor(..) => true,
            Expr::Anonymous(name, _) => classes
                .get(name)
                .is_ok_and(|c| c.anonymous.as_ref().is_some_and(|a| a.diamond)),
            _ => false,
        };
        let needs_argument_context = args.iter().any(needs_target);
        let mut lower = HashMap::default();
        let mut rest = inputs;
        for arg in args {
            let mut sig = rest;
            ty(&mut rest, &symbols)?;
            let formal = &sig[..sig.len() - rest.len()];
            if needs_target(arg)
                || !parameters.iter().any(|(name, _)| {
                    !vars.contains_key(name) && formal.contains(&format!("T{name};"))
                })
            {
                continue;
            }
            let input_bound = formal
                .strip_prefix('T')
                .and_then(|s| s.strip_suffix(';'))
                .and_then(|n| parameters.iter().find(|(name, _)| *name == n))
                .and_then(|(_, bounds)| match bounds.as_slice() {
                    [bound] => ty(&mut &**bound, &vars),
                    _ => None,
                })
                .filter(|t| !matches!(t, Type::Object(n) if n == "java/lang/Object"));
            let mut pool = Pool::default();
            let mut probe = ctx.type_probe(&mut pool);
            let actual = match arg {
                _ if let Some(bound) = input_bound => probe.target_expr(arg, &bound),
                Expr::Call(..)
                    if vars
                        .keys()
                        .any(|name| formal.contains(&format!("T{name};"))) =>
                {
                    let mut partial = vars.clone();
                    for (name, _) in &parameters {
                        partial.entry(name).or_insert(Type::Wildcard);
                    }
                    match ty(&mut &*formal, &partial) {
                        Some(Type::Parameterized(..)) if ctx.method_variable_result(arg) => {
                            probe.invocation_expr(arg, CallContext::Evidence)
                        }
                        Some(t @ Type::Parameterized(..)) => probe.target_expr(arg, &t),
                        _ => probe.expr(arg),
                    }
                }
                Expr::Call(..) if formal.starts_with('T') => {
                    probe.invocation_expr(arg, CallContext::Evidence)
                }
                Expr::Call(..)
                | Expr::New(_, _, true, _)
                | Expr::Conditional(..)
                | Expr::Switch(_)
                    if !needs_argument_context =>
                {
                    continue;
                }
                _ => probe.expr(arg),
            };
            if let Ok(actual) = actual
                && !actual.signature().contains("T#")
            {
                let actual = capture_conversion(classes, actual, arg);
                infer_argument(classes, &mut sig, &actual, &mut vars, Some(&mut lower));
            }
        }
        for (name, types) in lower {
            if !vars.contains_key(name) {
                vars.insert(name, common_reference_type(classes, &types)?);
            }
        }
    }
    let unresolved: Vec<_> = parameters
        .iter()
        .filter(|(name, _)| vars.get(name).is_none_or(|t| *t == Type::Wildcard))
        .collect();
    for (name, bounds) in &unresolved {
        vars.insert(name, inference_variable(name, bounds, &vars));
    }
    let mut unconstrained = Vec::new();
    for (name, bounds) in unresolved {
        let marker = vars.get(name)?;
        let mut rest = inputs;
        let mut capture = false;
        let mut inferred = None;
        for arg in args {
            let formal = ty(&mut rest, &vars)?;
            if matches!(arg, Expr::Null) || !formal.signature().contains(&marker.signature()) {
                continue;
            }
            if let Some(output) = ctx
                .callback_result(method, arg, &formal, marker)
                .or_else(|| callback_exception_bound(ctx, inputs, args, &vars, marker))
            {
                let output = if let Expr::MethodReference(_, member, _, _) = arg
                    && member == "<init>"
                    && let Type::Object(class) = &output
                    && let Some(limit) = bounds.first().and_then(|s| ty(&mut &**s, &vars))
                {
                    constructed_type(classes, classes.get(class).ok()?, &limit).ok()?
                } else {
                    output
                };
                inferred = Some(output);
                break;
            }
            if capture
                || !matches!(&formal, Type::Parameterized(_, ts)
                if ts.iter().filter(|t| *t == marker).count() == 1
                    && formal.signature().matches(&marker.signature()).count() == 1)
            {
                return None;
            }
            capture = true;
        }
        if let Some(actual) = inferred {
            vars.insert(name, actual);
        } else if capture {
            if !matches!(bounds.as_slice(), ["Ljava/lang/Object;"]) {
                return None;
            }
            vars.insert(name, Type::Wildcard);
        } else {
            unconstrained.push((*name, bounds.as_slice()));
        }
    }
    for (name, _) in &unconstrained {
        vars.remove(*name);
    }
    let scoped = ScopedBounds::method(classes, owner, method, receiver);
    default_bounds(ctx.classes, &scoped, unconstrained, result, &mut vars);
    check_bounds(
        classes,
        &parameters,
        &vars,
        false,
        owner.erroneous_formals(Some(method)),
        &scoped,
    )?;
    let mut params = vec![];
    while !inputs.is_empty() {
        params.push(ty(&mut inputs, &vars)?);
    }
    let mut ret = ty(&mut &*result, &vars)?;
    specialize_method(
        classes,
        owner,
        receiver,
        method,
        &vars,
        &mut params,
        &mut ret,
    );
    Some(InferredCall {
        unchecked: false,
        expanded: false,
        params,
        result: ret,
        exceptions: throws_types(result, &vars),
        target_error: None,
    })
}

fn default_bounds<'a>(
    classes: &Classes<'_>,
    scoped: &ScopedBounds<'_>,
    mut pending: Vec<(&'a str, &[&str])>,
    result: &str,
    vars: &mut Bindings<'a>,
) {
    while !pending.is_empty() {
        let before = pending.len();
        pending.retain(|(name, bounds)| {
            let Some(upper) = scoped.resolve(classes, name, bounds, vars) else {
                return true;
            };
            let runtime = if throws_variable(result, name) {
                runtime_exception_bound(classes, &upper)
            } else {
                None
            };
            vars.insert(name, runtime.unwrap_or_else(|| Type::from_bounds(upper)));
            false
        });
        if before == pending.len() {
            break;
        }
    }
}

fn check_bounds(
    classes: &Classes<'_>,
    parameters: &[(&str, Vec<&str>)],
    vars: &Bindings<'_>,
    allow_pending: bool,
    erroneous: &[u8],
    scoped: &ScopedBounds<'_>,
) -> Option<()> {
    for (index, (name, bounds)) in parameters.iter().enumerate() {
        if erroneous.contains(&(index as u8)) {
            continue;
        }
        check_argument_bounds(
            classes,
            vars.get(name)?,
            bounds
                .iter()
                .enumerate()
                .map(|(i, b)| scoped.read(classes, name, i, b, vars)),
            allow_pending,
            None,
        )?;
    }
    Some(())
}

fn check_argument_bounds(
    classes: &Classes<'_>,
    actual: &Type,
    bounds: impl Iterator<Item = Option<Type>>,
    allow_pending: bool,
    mut unchecked: Option<&mut bool>,
) -> Option<()> {
    if *actual == Type::Wildcard || allow_pending && actual.signature().contains("T#") {
        return Some(());
    }
    for bound in bounds {
        let limit = bound?;
        if allow_pending && limit.signature().contains("T#") {
            continue;
        }
        if !assignable(classes, actual, &limit).ok()? {
            *unchecked.as_deref_mut()? |= conversions::unchecked_bound(classes, actual, &limit)?;
        }
    }
    Some(())
}

pub(super) enum ExplicitArgumentError {
    Count(usize),
    Bounds(usize),
    Signature,
}

pub(super) fn explicit_arguments(
    classes: &Classes<'_>,
    receiver: Option<&Type>,
    method: &mut calls::Candidate<'_>,
    args: &[Type],
) -> std::result::Result<(), ExplicitArgumentError> {
    if method.raw_receiver {
        return Ok(());
    }
    let Some(sig) = method
        .binary_signature
        .as_deref()
        .filter(|s| s.starts_with('<'))
    else {
        return Ok(());
    };
    let (formals, signature) = formals(sig).ok_or(ExplicitArgumentError::Signature)?;
    if formals.len() != args.len() {
        return Err(ExplicitArgumentError::Count(formals.len()));
    }
    let mut vars = receiver_bindings(classes, method.owner, receiver)
        .ok_or(ExplicitArgumentError::Signature)?;
    bind_formals(&mut vars, &formals, args);
    let mut unchecked = false;
    let erroneous = method.owner.erroneous_formals(Some(method));
    let scoped = ScopedBounds::method(classes, method.owner, method, receiver);
    for (i, ((name, bounds), arg)) in formals.iter().zip(args).enumerate() {
        if erroneous.contains(&(i as u8)) {
            continue;
        }
        if check_argument_bounds(
            classes,
            arg,
            bounds
                .iter()
                .enumerate()
                .map(|(j, b)| scoped.read(classes, name, j, b, &vars)),
            false,
            Some(&mut unchecked),
        )
        .is_none()
        {
            return Err(ExplicitArgumentError::Bounds(i));
        }
    }
    let (mut inputs, mut result) = signature
        .strip_prefix('(')
        .and_then(|s| s.split_once(')'))
        .ok_or(ExplicitArgumentError::Signature)?;
    let mut params = vec![];
    while !inputs.is_empty() {
        params.push(ty(&mut inputs, &vars).ok_or(ExplicitArgumentError::Signature)?);
    }
    let mut ret = ty(&mut result, &vars).ok_or(ExplicitArgumentError::Signature)?;
    specialize_method(
        classes,
        method.owner,
        receiver,
        method,
        &vars,
        &mut params,
        &mut ret,
    );
    if !result.is_empty() {
        let mut exceptions = vec![];
        while !result.is_empty() {
            result = result
                .strip_prefix('^')
                .ok_or(ExplicitArgumentError::Signature)?;
            exceptions.push(ty(&mut result, &vars).ok_or(ExplicitArgumentError::Signature)?);
        }
        method.inferred_exceptions = Some(exceptions);
    }
    method.params = params;
    method.result = ret;
    method.unchecked_inference = unchecked;
    method.fixed_parameters = true;
    Ok(())
}

pub(super) fn explicit_bounds(
    classes: &Classes<'_>,
    receiver: Option<&Type>,
    method: &calls::Candidate<'_>,
    args: &[Type],
    i: usize,
) -> Option<Vec<Type>> {
    let (formals, _) = formals(method.binary_signature.as_deref()?)?;
    let mut vars = receiver_bindings(classes, method.owner, receiver)?;
    bind_formals(&mut vars, &formals, args);
    let scoped = ScopedBounds::method(classes, method.owner, method, receiver);
    scoped.resolve(classes, formals[i].0, &formals[i].1, &vars)
}

fn mentions_cast_variable(ty: &Type, variable: &Type) -> bool {
    ty.contains_variable(&|v| same_type_reference(v, variable))
}

#[derive(Clone, Copy)]
enum CastVariables<'a> {
    Preserve,
    Rewrite,
    Expanding(&'a Type, &'a CastVariables<'a>),
}

impl CastVariables<'_> {
    fn expanding(&self, variable: &Type) -> bool {
        matches!(self, Self::Expanding(current, parent) if same_type_reference(current, variable) || parent.expanding(variable))
    }
}

// javac checks disjointness with both the high and low forms of captured wildcards.
fn cast_projection(ty: &Type, high: bool, variables: CastVariables<'_>) -> Option<Type> {
    fn wildcard(ty: &Type, bound: Type, high: bool) -> Type {
        match (ty, high) {
            (Type::Variable(..) | Type::Extends(_), true) => match bound.read_type() {
                Type::Object(n) if n == "java/lang/Object" => Type::Wildcard,
                t => Type::Extends(t.into()),
            },
            (Type::Super(_), false) => match bound {
                Type::Super(t) => Type::Super(t),
                Type::Extends(_) | Type::Wildcard => Type::Wildcard,
                t => Type::Super(t.into()),
            },
            _ => Type::Wildcard,
        }
    }
    match ty {
        Type::Variable(_, bound) => {
            if matches!(variables, CastVariables::Preserve) {
                return None;
            }
            if !high {
                return Some(Type::Wildcard);
            }
            let bound = bound.resolved();
            let upper = if variables.expanding(ty) || mentions_cast_variable(&bound, ty) {
                bound.erased()
            } else {
                cast_projection(&bound, high, CastVariables::Expanding(ty, &variables))
                    .unwrap_or_else(|| (*bound).clone())
            };
            Some(wildcard(ty, upper, high))
        }
        Type::Capture(c) => Some(match &c.wildcard {
            Type::Extends(t) | Type::Super(t) => wildcard(
                &c.wildcard,
                cast_projection(t, high, variables).unwrap_or_else(|| (**t).clone()),
                high,
            ),
            _ => Type::Wildcard,
        }),
        Type::Extends(t) | Type::Super(t) => {
            cast_projection(t, high, variables).map(|b| wildcard(ty, b, high))
        }
        Type::Parameterized(name, args) => {
            let mut projected = None;
            for (i, arg) in args.iter().enumerate() {
                if let Some(t) = cast_projection(arg, high, variables) {
                    projected.get_or_insert_with(|| args.clone())[i] = t;
                }
            }
            projected.map(|args| Type::Parameterized(name.clone(), args))
        }
        Type::Member(owner, inner) => {
            match (
                cast_projection(owner, high, variables),
                cast_projection(inner, high, variables),
            ) {
                (None, None) => None,
                (outer, member) => Some(Type::Member(
                    outer.map(Box::new).unwrap_or_else(|| owner.clone()),
                    member.map(Box::new).unwrap_or_else(|| inner.clone()),
                )),
            }
        }
        _ => None,
    }
}

fn cast_argument_forms(arg: &Type) -> impl Iterator<Item = std::borrow::Cow<'_, Type>> {
    use std::borrow::Cow;
    let high = cast_projection(arg, true, CastVariables::Preserve);
    let low = high
        .as_ref()
        .and_then(|h| cast_projection(arg, false, CastVariables::Preserve).filter(|l| l != h));
    std::iter::once(high.map_or(Cow::Borrowed(arg), Cow::Owned)).chain(low.map(Cow::Owned))
}

fn cast_argument_bounds(ty: &Type) -> (Option<&Type>, Option<&Type>) {
    match ty {
        Type::Extends(t) => (None, Some(t)),
        Type::Variable(_, t) => (None, Some(t)),
        Type::Super(t) => (Some(t), None),
        Type::Wildcard => (None, None),
        Type::Capture(c) => (
            match &c.wildcard {
                Type::Super(t) => Some(t.as_ref()),
                _ => None,
            },
            Some(&c.upper),
        ),
        _ => (Some(ty), Some(ty)),
    }
}

fn within_cast_bound(
    classes: &Classes<'_>,
    lower: &Type,
    upper: &Type,
    argument: &Type,
    active: &BoundCheck,
) -> Result<bool> {
    if assignable(classes, lower, upper)? {
        return Ok(true);
    }
    // javac's notSoftSubtype casts from a type variable's upper bound; a
    // recursive bound revisiting the same pair is not disjoint.
    if let Type::Variable(_, bound) = lower {
        let mut enclosing = Some(active);
        while let Some(pair) = enclosing {
            if same_type_reference(pair.variable, lower) && same_type_reference(pair.target, upper)
            {
                return Ok(true);
            }
            enclosing = pair.parent;
        }
        let pair = BoundCheck {
            variable: lower,
            target: upper,
            parent: Some(active),
        };
        return reference_cast_in(
            classes,
            &upper_bound(&bound.resolved(), lower),
            upper,
            Some(&pair),
        );
    }
    // A wildcard's or captured variable's variable bound is relaxed (javac's `relaxBound`).
    if matches!(argument, Type::Extends(_) | Type::Capture(_))
        && matches!(upper, Type::Variable(..))
    {
        let mut bound = std::rc::Rc::new(upper.clone());
        while let Type::Variable(_, b) = &*bound {
            bound = b.resolved();
        }
        let relaxed = cast_projection(&bound, true, CastVariables::Rewrite)
            .unwrap_or_else(|| (*bound).clone());
        return assignable(classes, lower, &relaxed);
    }
    if let Type::Variable(name, _) = argument {
        if assignable(classes, lower, &replace_variable(upper, name, lower))? {
            return Ok(true);
        }
        // relaxBound rewrites the variables of the bound to wildcards.
        return match cast_projection(upper, true, CastVariables::Rewrite) {
            Some(relaxed) => assignable(classes, lower, &relaxed),
            None => Ok(false),
        };
    }
    Ok(false)
}

fn cast_arguments_overlap(
    classes: &Classes<'_>,
    a: &Type,
    b: &Type,
    active: Option<&BoundCheck>,
) -> Result<bool> {
    let mut enclosing = active;
    while let Some(pair) = enclosing {
        if same_type_reference(pair.variable, a) && same_type_reference(pair.target, b) {
            return Ok(true);
        }
        enclosing = pair.parent;
    }
    let pair = BoundCheck {
        variable: a,
        target: b,
        parent: active,
    };
    if a == b {
        return Ok(true);
    }
    let (a_min, a_max) = cast_argument_bounds(a);
    let (b_min, b_max) = cast_argument_bounds(b);
    let resolved = |t: &Type| match t {
        Type::Variable(_, bound) => Some(bound.resolved()),
        _ => None,
    };
    let a_bound = resolved(a);
    let b_bound = resolved(b);
    let a_max = a_bound.as_deref().or(a_max);
    let b_max = b_bound.as_deref().or(b_max);
    if a_min == Some(a) && b_min == Some(b) {
        return Ok(false);
    }
    if let (Some(lower), Some(upper)) = (a_min, b_max)
        && !within_cast_bound(classes, lower, upper, b, &pair)?
    {
        return Ok(false);
    }
    if let (Some(lower), Some(upper)) = (b_min, a_max)
        && !within_cast_bound(classes, lower, upper, a, &pair)?
    {
        return Ok(false);
    }
    if let (None, Some(a), None, Some(b)) = (a_min, a_max, b_min, b_max) {
        return reference_cast_in(classes, a, b, Some(&pair));
    }
    Ok(true)
}

pub(super) fn same_class_cast_arguments(
    classes: &Classes<'_>,
    source: &Type,
    target: &Type,
    active: Option<&BoundCheck>,
) -> Result<bool> {
    match (source, target) {
        (Type::Member(owner, inner), Type::Member(other, member)) => {
            Ok(same_class_cast_arguments(classes, owner, other, active)?
                && same_class_cast_arguments(classes, inner, member, active)?)
        }
        (Type::Member(_, inner), other) | (other, Type::Member(_, inner)) => {
            same_class_cast_arguments(classes, inner, other, active)
        }
        (Type::Parameterized(_, a), Type::Parameterized(_, b)) => {
            if a.len() != b.len() {
                return Ok(false);
            }
            for (a, b) in a.iter().zip(b) {
                for left in cast_argument_forms(a) {
                    for right in cast_argument_forms(b) {
                        if !cast_arguments_overlap(classes, &left, &right, active)? {
                            return Ok(false);
                        }
                    }
                }
            }
            Ok(true)
        }
        _ => Ok(true),
    }
}

fn projected_supertype_cast(classes: &Classes<'_>, source: &Type, target: &Type) -> Result<bool> {
    let (sub, sup, name) = match (source, target) {
        (Type::Object(name), _) => (source, target, name),
        (_, Type::Object(name)) => (target, source, name),
        _ => return Ok(false),
    };
    // With no subtype arguments to infer, asSub only needs to check the projected supertype.
    if !matches!(instance_type(classes, classes.get(name)?)?, Type::Object(_)) {
        return Ok(false);
    }
    for high in [true, false] {
        let Some(bound) = cast_projection(sup, high, CastVariables::Rewrite) else {
            return Ok(false);
        };
        if !assignable(classes, sub, &bound)? {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(super) fn compatible_cast_arguments(
    classes: &Classes<'_>,
    source: &Type,
    target: &Type,
    active: Option<&BoundCheck>,
) -> Result<bool> {
    let owner = classes.get(&source.class_name().ok_or("expected a class type")?)?;
    let supers = classes.superclasses(&owner.name)?;
    let interfaces = hierarchy::interfaces(owner, &supers, classes)?;
    for class in std::iter::once(owner).chain(supers).chain(interfaces) {
        if !class.signature.as_ref().is_some_and(|s| s.starts_with('<')) {
            continue;
        }
        let args = |ty: Option<Type>| match ty {
            Some(Type::Parameterized(_, a)) => Some(a),
            Some(Type::Member(_, member)) => match *member {
                Type::Parameterized(_, a) => Some(a),
                _ => None,
            },
            _ => None,
        };
        if let Some(a) = args(as_super(classes, source, &class.name)?)
            && let Some(b) = args(as_super(classes, target, &class.name)?)
        {
            if a.len() != b.len() {
                return Ok(false);
            }
            for (a, b) in a.iter().zip(&b) {
                if !cast_arguments_overlap(classes, a, b, active)? {
                    return projected_supertype_cast(classes, source, target);
                }
            }
        }
    }
    Ok(true)
}

pub(super) fn common_reference_type(classes: &Classes<'_>, inputs: &[Type]) -> Option<Type> {
    common_type(classes, inputs, &mut HashSet::default())
}

fn common_argument(classes: &Classes<'_>, args: &[Type], visiting: &mut HashSet<String>) -> Type {
    let first = &args[0];
    if args.iter().all(|arg| arg == first) {
        return first.clone();
    }
    let args: Vec<_> = args
        .iter()
        .map(|arg| match arg {
            Type::Capture(c) => &c.upper,
            other => other,
        })
        .collect();
    if args.contains(&&Type::Wildcard) {
        return Type::Wildcard;
    }
    if args.iter().any(|arg| matches!(arg, Type::Super(_))) {
        if args.iter().any(|arg| matches!(arg, Type::Extends(_))) {
            return Type::Wildcard;
        }
        let bounds: Vec<_> = args
            .iter()
            .map(|arg| match arg {
                Type::Super(bound) => bound.as_ref(),
                other => *other,
            })
            .collect();
        return bounds
            .iter()
            .find(|t| {
                bounds
                    .iter()
                    .all(|b| assignable(classes, t, b).unwrap_or(false))
            })
            .map_or(Type::Wildcard, |t| Type::Super(Box::new((**t).clone())));
    }
    let bounds: Vec<_> = args.into_iter().map(|t| t.clone().read_type()).collect();
    match common_type(classes, &bounds, visiting) {
        Some(Type::Object(n)) if n == "java/lang/Object" => Type::Wildcard,
        Some(upper) => Type::Extends(Box::new(upper)),
        None => Type::Wildcard,
    }
}

fn class_bound(t: &Type) -> Type {
    match t {
        Type::Variable(_, bound) => class_bound(&upper_bound(bound, t)),
        Type::Capture(c) => class_bound(&c.upper),
        t => t.clone(),
    }
}

/// javac's `Subst.visitWildcardType`: `? extends` a wildcard is bounded by its upper bound.
fn collapse_wildcards(t: &Type) -> Type {
    match t {
        Type::Parameterized(name, args) => {
            Type::Parameterized(name.clone(), args.iter().map(collapse_wildcards).collect())
        }
        Type::Member(outer, inner) => Type::Member(
            collapse_wildcards(outer).into(),
            collapse_wildcards(inner).into(),
        ),
        Type::Array(element) => collapse_wildcards(element).array_of(1),
        Type::Super(bound) => Type::Super(collapse_wildcards(bound).into()),
        Type::Extends(bound) => match collapse_wildcards(bound) {
            nested @ (Type::Extends(_) | Type::Wildcard) => nested,
            bound => Type::Extends(bound.into()),
        },
        _ => t.clone(),
    }
}

fn common_type(
    classes: &Classes<'_>,
    inputs: &[Type],
    visiting: &mut HashSet<String>,
) -> Option<Type> {
    let first = inputs.first()?;
    if inputs.iter().all(|t| t == first) {
        return Some(first.clone());
    }
    // Type variables count as their upper bounds; javac's `lub` can also keep a shared bound variable.
    if inputs
        .iter()
        .any(|t| matches!(t, Type::Variable(..) | Type::Capture(_)))
    {
        let bounds: Vec<Type> = inputs.iter().map(class_bound).collect();
        return common_type(classes, &bounds, visiting);
    }
    if let Type::Array(_) = first
        && let Some(components) = inputs
            .iter()
            .map(|t| match t {
                Type::Array(element) if element.reference() => Some((**element).clone()),
                _ => None,
            })
            .collect::<Option<Vec<_>>>()
    {
        return Some(common_type(classes, &components, visiting)?.array_of(1));
    }
    if inputs.iter().any(|t| matches!(t, Type::Array(_))) {
        let mut bounds = Vec::new();
        for name in ["java/io/Serializable", "java/lang/Cloneable"] {
            let bound = Type::Object(name.into());
            if inputs
                .iter()
                .all(|t| assignable(classes, t, &bound).unwrap_or(false))
            {
                bounds.push(bound);
            }
        }
        return Some(Type::from_bounds(bounds));
    }
    let mut owners = Vec::new();
    for bound in first
        .intersection_bounds()
        .unwrap_or(std::slice::from_ref(first))
    {
        let class = classes.find(&bound.class_name()?).ok()??;
        let supers = classes.superclasses(&class.name).ok()?;
        let interfaces = hierarchy::interfaces(class, &supers, classes).ok()?;
        for owner in std::iter::once(class).chain(supers).chain(interfaces) {
            if owners.iter().any(|c: &&Class| c.name == owner.name) {
                continue;
            }
            let erased = Type::Object(owner.name.clone());
            if inputs
                .iter()
                .all(|t| assignable(classes, t, &erased).unwrap_or(false))
            {
                owners.push(owner);
            }
        }
    }
    let mut minimal = Vec::new();
    for owner in &owners {
        if owners.iter().any(|c| {
            c.name != owner.name && classes.is_subtype(&c.name, &owner.name).unwrap_or(false)
        }) {
            continue;
        }
        let projections = inputs
            .iter()
            .map(|t| as_super(classes, t, &owner.name).ok().flatten())
            .map(|t| t.map(|t| collapse_wildcards(&t)))
            .collect::<Option<Vec<_>>>()?;
        if inputs
            .iter()
            .all(|t| assignable(classes, t, &projections[0]).unwrap_or(false))
        {
            minimal.push(projections[0].clone());
            continue;
        }
        let arg_lists = projections
            .iter()
            .map(|t| match t {
                Type::Parameterized(_, args) => Some(args),
                _ => None,
            })
            .collect::<Option<Vec<_>>>();
        let Some(arg_lists) = arg_lists else {
            minimal.push(Type::Object(owner.name.clone()));
            continue;
        };
        let arity = arg_lists[0].len();
        if arg_lists.iter().any(|args| args.len() != arity) {
            return None;
        }
        // javac's mergeCache: a pair of parameterizations already being merged yields `?`.
        let pair = projections
            .iter()
            .map(Type::signature)
            .collect::<Vec<_>>()
            .join("|");
        let args = if !visiting.insert(pair.clone()) {
            vec![Type::Wildcard; arity]
        } else {
            let args = (0..arity)
                .map(|i| {
                    let column: Vec<_> = arg_lists.iter().map(|ts| ts[i].clone()).collect();
                    common_argument(classes, &column, visiting)
                })
                .collect();
            visiting.remove(&pair);
            args
        };
        minimal.push(Type::Parameterized(owner.name.clone(), args));
    }
    // javac's closureMin: classes, then interfaces, each by descending rank, then name.
    order_intersection(classes, &mut minimal);
    Some(Type::from_bounds(minimal))
}

#[derive(Clone)]
pub(super) struct InferredCall {
    pub unchecked: bool,
    pub expanded: bool,
    pub params: Vec<Type>,
    pub result: Type,
    pub exceptions: Option<Vec<Type>>,
    /// Why the return type is incompatible with the target type, when inference gave up on
    /// it (javac reports it at the invocation).
    pub target_error: Option<String>,
}

pub(super) fn from_arguments(
    classes: &Classes<'_>,
    owner: &Class,
    receiver: Option<&Type>,
    method: &Method,
    actual: &[Type],
    context: CallContext,
) -> Option<InferredCall> {
    let scoped = ScopedBounds::method(classes, owner, method, receiver);
    let (formals, signature) = formals(method.binary_signature.as_deref()?)?;
    let (parameters, result) = signature.strip_prefix('(')?.split_once(')')?;
    let mut vars = receiver_bindings(classes, owner, receiver)?;
    for (name, _) in &formals {
        vars.remove(name);
    }
    let mut rest = parameters;
    let varargs = method.flags & VARARGS != 0;
    let fixed = method.params.len() - usize::from(varargs);
    let mut lower = HashMap::<&str, Vec<Type>>::default();
    let hidden = hidden_parameters(owner, method);
    for arg in actual.get(hidden..fixed)? {
        if infer_argument(classes, &mut rest, arg, &mut vars, Some(&mut lower)).is_none() {
            ty(&mut rest, &vars)?;
        }
    }
    let mut expanded = false;
    let null_array = varargs && matches!(actual.get(fixed..), Some([Type::Null]));
    if varargs {
        let tail = &actual[fixed..];
        let fixed_array = matches!(tail, [Type::Array(_)])
            && infer_argument(classes, &mut rest, &tail[0], &mut vars, Some(&mut lower)).is_some();
        if !fixed_array && !null_array {
            expanded = true;
            let component = rest.strip_prefix('[')?;
            for arg in tail {
                let mut param = component;
                if infer_argument(classes, &mut param, arg, &mut vars, Some(&mut lower)).is_none() {
                    ty(&mut param, &vars)?;
                }
            }
        }
    }
    for (name, types) in lower {
        if !vars.contains_key(name) {
            vars.insert(name, common_reference_type(classes, &types)?);
        }
    }
    for (name, bounds) in formals.iter().rev() {
        if !vars.contains_key(name)
            && throws_variable(result, name)
            && let Some(upper) = scoped.resolve(classes, name, bounds, &vars)
            && let Some(runtime) = runtime_exception_bound(classes, &upper)
        {
            vars.insert(name, runtime);
        }
        if let Some(actual) = vars.get(name).cloned() {
            for bound in bounds {
                if let Some(parent) = bound.strip_prefix('T').and_then(|s| s.strip_suffix(';')) {
                    vars.entry(parent).or_insert_with(|| actual.clone());
                }
            }
        }
    }
    infer_from_bounds(classes, &formals, &mut vars);
    if let CallContext::ReferenceResult(target) = context
        && *target != Type::Void
        && formals.iter().any(|(name, _)| !vars.contains_key(name))
    {
        let markers = crate::signature::resolve_parameters(&formals, vars.clone(), "#", &|_| None)?;
        let pattern = ty(&mut &*result, &markers)?;
        let boxed = conversions::wrapper(target).map(|(name, _)| Type::Object(name.into()));
        let mut values = HashMap::default();
        target_bindings(
            classes,
            &pattern,
            boxed.as_ref().unwrap_or(target),
            &mut values,
        )?;
        for (name, _) in &formals {
            if !vars.contains_key(name)
                && let Some(bounds) = values.remove(*name)
            {
                let inferred = bounds.resolve(classes)?;
                let value = match markers.get(name)? {
                    Type::Variable(_, upper) if assignable(classes, upper, &inferred).ok()? => {
                        (**upper).clone()
                    }
                    _ => inferred,
                };
                vars.insert(name, value);
            }
        }
        infer_from_bounds(classes, &formals, &mut vars);
    }
    if matches!(context, CallContext::Evidence)
        && formals.iter().any(|(n, _)| !vars.contains_key(n))
    {
        vars = crate::signature::resolve_parameters(&formals, vars, "#", &|_| None)?;
    }
    let standalone = matches!(
        context,
        CallContext::Standalone(_) | CallContext::LocalInitializer
    );
    let null_tail = null_array
        || expanded && actual.len() > fixed && actual[fixed..].iter().all(|t| *t == Type::Null);
    let unconstrained_tail = null_tail || expanded && actual.len() == fixed;
    if standalone || unconstrained_tail && !matches!(context, CallContext::Evidence) {
        let unconstrained = formals
            .iter()
            .filter(|(name, _)| {
                let variable = format!("T{name};");
                !vars.contains_key(name)
                    && (null_tail
                        || standalone && !parameters.contains(&variable)
                        || unconstrained_tail
                            && !result.split('^').next().unwrap().contains(&variable))
            })
            .map(|(name, bounds)| (*name, bounds.as_slice()))
            .collect();
        default_bounds(classes, &scoped, unconstrained, result, &mut vars);
    }
    // An unresolved U extends T bound needs incorporated bounds from both variables. Keep fresh
    // variables in the receiver type. A var local needs the upward projection.
    let mut pending = formals
        .iter()
        .filter(|(name, _)| !vars.contains_key(name))
        .peekable();
    let fresh_bounds = standalone
        && pending.peek().is_some()
        && pending.all(|(_, bounds)| {
            bounds.iter().all(|bound| {
                bound
                    .strip_prefix('T')
                    .and_then(|s| s.strip_suffix(';'))
                    .is_none_or(|n| vars.contains_key(n))
            })
        });
    if fresh_bounds {
        let prefix = match context {
            CallContext::Standalone(Some(site)) => {
                format!("{}{site}.", crate::syntax::FRESH_VARIABLE)
            }
            _ => crate::syntax::FRESH_VARIABLE.into(),
        };
        vars = crate::signature::resolve_parameters(&formals, vars, &prefix, &|_| None)?;
    }
    if expanded || null_array {
        ty(&mut rest, &vars)?;
    }
    if !rest.is_empty() {
        return None;
    }
    check_bounds(
        classes,
        &formals,
        &vars,
        false,
        owner.erroneous_formals(Some(method)),
        &scoped,
    )?;
    let mut rest = parameters;
    let mut params: Vec<_> = method
        .params
        .get(..hidden)?
        .iter()
        .map(|(_, t)| t.clone())
        .collect();
    while !rest.is_empty() {
        params.push(ty(&mut rest, &vars)?);
    }
    let exceptions = throws_types(result, &vars);
    let mut result = ty(&mut &*result, &vars)?;
    specialize_method(
        classes,
        owner,
        receiver,
        method,
        &vars,
        &mut params,
        &mut result,
    );
    if fresh_bounds && matches!(context, CallContext::LocalInitializer) {
        result = result.upward_projection().unwrap_or(result);
    }
    Some(InferredCall {
        unchecked: false,
        expanded,
        params,
        result,
        exceptions,
        target_error: None,
    })
}

pub(super) struct CallbackCall {
    pub variable: Type,
    pub parameter: Type,
    pub result: Type,
    pub exceptions: Vec<Type>,
}

// Specialize one method variable from a functional argument's return type.
pub(super) fn callback_call(
    classes: &Classes<'_>,
    owner: &Class,
    receiver: Option<&Type>,
    method: &Method,
    output: Option<&Type>,
) -> Result<Option<CallbackCall>> {
    let Some((formals, sig)) = method
        .binary_signature
        .as_deref()
        .and_then(|s| s.strip_prefix('<'))
        .and_then(|s| s.split_once('>'))
    else {
        return Ok(None);
    };
    let Some((variable, mut limit)) = formals.split_once(':') else {
        return Ok(None);
    };
    let Some(bound) = ty(&mut limit, &Bindings::default()) else {
        return Ok(None);
    };
    if !limit.is_empty() {
        return Ok(None);
    }
    let marker = Type::Variable(format!("#{variable}"), bound.clone().into());
    let actual = output.unwrap_or(&marker);
    if !assignable(classes, actual, &bound)? {
        return Ok(None);
    }
    let mut vars = Bindings::default();
    if let Some(receiver) = receiver
        && let Some(projected) = as_super(classes, receiver, &owner.name)?
    {
        vars = bindings(classes, owner, &projected)?;
    }
    vars.insert(variable, actual.clone());
    let Some(mut sig) = sig.strip_prefix('(') else {
        return Ok(None);
    };
    let Some(mut parameter) = ty(&mut sig, &vars) else {
        return Ok(None);
    };
    let Some(mut sig) = sig.strip_prefix(')') else {
        return Ok(None);
    };
    let Some(mut result) = ty(&mut sig, &vars) else {
        return Ok(None);
    };
    let mut exceptions = vec![];
    if sig.is_empty() {
        exceptions.extend(method.exceptions.iter().cloned().map(Type::Object));
    } else {
        while let Some(tail) = sig.strip_prefix('^') {
            sig = tail;
            let Some(name) = ty(&mut sig, &vars) else {
                return Ok(None);
            };
            exceptions.push(name);
        }
        if !sig.is_empty() {
            return Ok(None);
        }
    }
    specialize_method(
        classes,
        owner,
        receiver,
        method,
        &vars,
        std::slice::from_mut(&mut parameter),
        &mut result,
    );
    Ok(Some(CallbackCall {
        variable: marker,
        parameter,
        result,
        exceptions,
    }))
}
