use super::*;

pub(crate) fn mentions_cast_variable(ty: &Type, variable: &Type) -> bool {
    ty.contains_variable(&|v| same_type_reference(v, variable))
}

impl CastVariables<'_> {
    fn expanding(&self, variable: &Type) -> bool {
        matches!(self, Self::Expanding(current, parent) if same_type_reference(current, variable) || parent.expanding(variable))
    }
}

#[derive(Clone, Copy)]
pub(crate) enum CastVariables<'a> {
    Preserve,
    Rewrite,
    Expanding(&'a Type, &'a CastVariables<'a>),
}

// javac checks disjointness with both the high and low forms of captured wildcards.
pub(crate) fn cast_projection(ty: &Type, high: bool, variables: CastVariables<'_>) -> Option<Type> {
    fn wildcard(ty: &Type, bound: Type, high: bool) -> Type {
        match (ty, high) {
            (Type::Variable(..) | Type::Inference(_) | Type::Extends(_), true) => {
                match bound.read_type() {
                    Type::Object(n) if n == "java/lang/Object" => Type::Wildcard,
                    t => Type::Extends(t.into()),
                }
            }
            (Type::Super(_), false) => match bound {
                Type::Super(t) => Type::Super(t),
                Type::Extends(_) | Type::Wildcard => Type::Wildcard,
                t => Type::Super(t.into()),
            },
            _ => Type::Wildcard,
        }
    }
    match ty {
        Type::Variable(..) | Type::Inference(_) => {
            let bound = ty.variable_bound().expect("variable");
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

pub(crate) fn cast_argument_forms(arg: &Type) -> impl Iterator<Item = std::borrow::Cow<'_, Type>> {
    use std::borrow::Cow;
    let high = cast_projection(arg, true, CastVariables::Preserve);
    let low = high
        .as_ref()
        .and_then(|h| cast_projection(arg, false, CastVariables::Preserve).filter(|l| l != h));
    std::iter::once(high.map_or(Cow::Borrowed(arg), Cow::Owned)).chain(low.map(Cow::Owned))
}

pub(crate) fn cast_argument_bounds(ty: &Type) -> (Option<&Type>, Option<&Type>) {
    match ty {
        Type::Extends(t) => (None, Some(t)),
        Type::Variable(..) | Type::Inference(_) => (None, ty.variable_bound().map(|t| &**t)),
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

pub(crate) fn within_cast_bound(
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
    if let Some(bound) = lower.variable_bound() {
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
        && matches!(upper, Type::Variable(..) | Type::Inference(_))
    {
        let mut bound = std::rc::Rc::new(upper.clone());
        while let Some(b) = bound.variable_bound() {
            bound = b.resolved();
        }
        let relaxed = cast_projection(&bound, true, CastVariables::Rewrite)
            .unwrap_or_else(|| (*bound).clone());
        return assignable(classes, lower, &relaxed);
    }
    if matches!(argument, Type::Variable(..) | Type::Inference(_)) {
        if assignable(classes, lower, &replace_variable(upper, argument, lower))? {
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

pub(crate) fn cast_arguments_overlap(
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
    let resolved = |t: &Type| t.variable_bound().map(|bound| bound.resolved());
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

pub(crate) fn same_class_cast_arguments(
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

pub(crate) fn projected_supertype_cast(
    classes: &Classes<'_>,
    source: &Type,
    target: &Type,
) -> Result<bool> {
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

/// javac's `Types.asSub` for a type without wildcards: `class` instantiated so that its supertype is
/// `ty`, with unconstrained parameters as `?`.
pub(crate) fn as_sub(classes: &Classes<'_>, ty: &Type, class: &Class) -> Result<Option<Type>> {
    fn unify(pattern: &Type, actual: &Type, vars: &mut Vec<Option<Type>>) -> bool {
        match (pattern, actual) {
            // A wildcard argument fails javac's `isSubtype(res, t)` check.
            (
                Type::Variable(..) | Type::Inference(_),
                Type::Wildcard | Type::Extends(_) | Type::Super(_),
            ) => false,
            (Type::Variable(name, _), value) if name.starts_with("#sub.") => {
                let index: usize = name["#sub.".len()..].parse().unwrap_or(usize::MAX);
                match vars.get_mut(index) {
                    Some(Some(prior)) => prior == value,
                    Some(slot) => {
                        *slot = Some(value.clone());
                        true
                    }
                    None => false,
                }
            }
            (Type::Parameterized(a, xs), Type::Parameterized(b, ys)) => {
                a == b && xs.len() == ys.len() && xs.iter().zip(ys).all(|(x, y)| unify(x, y, vars))
            }
            (Type::Array(x, _), Type::Array(y, _)) => unify(x, y, vars),
            (x, y) => x == y,
        }
    }
    let (Type::Parameterized(name, args), Type::Parameterized(_, target_args)) =
        (ty, instance_type(classes, class)?)
    else {
        return Ok(None);
    };
    if has_wildcard(args) {
        return Ok(None);
    }
    let fresh: Vec<Type> = target_args
        .iter()
        .enumerate()
        .map(|(i, arg)| match arg {
            Type::Variable(_, bound) => Type::Variable(format!("#sub.{i}").into(), bound.clone()),
            other => other.clone(),
        })
        .collect();
    let declared = Type::Parameterized(class.name.clone().into(), fresh.clone());
    let Some(base) = as_super(classes, &declared, name)? else {
        return Ok(None);
    };
    let mut vars = vec![None; fresh.len()];
    if !unify(&base, ty, &mut vars) {
        return Ok(None);
    }
    Ok(Some(Type::Parameterized(
        class.name.clone().into(),
        vars.into_iter()
            .map(|v| v.unwrap_or(Type::Wildcard))
            .collect(),
    )))
}

/// javac's `Types.asSub` after `rewriteQuantifiers`: captured variables and wildcards in `ty`, and
/// with `rewrite` its type variables too, become wildcards that `adapt` merges per parameter.
fn as_sub_quantified(
    classes: &Classes<'_>,
    ty: &Type,
    class: &Class,
    rewrite: bool,
) -> Result<Option<Vec<Type>>> {
    fn upper(t: &Type) -> Type {
        match t {
            Type::Extends(b) => (**b).clone(),
            Type::Wildcard | Type::Super(_) => Type::Object("java/lang/Object".into()),
            t => t.clone(),
        }
    }
    fn adapt(
        classes: &Classes<'_>,
        pattern: &Type,
        actual: &Type,
        vars: &mut [Option<Type>],
    ) -> Result<bool> {
        Ok(match (pattern, actual) {
            (Type::Variable(name, _), value) if name.starts_with("#sub.") => {
                let index: usize = name["#sub.".len()..].parse().unwrap_or(usize::MAX);
                let Some(slot) = vars.get_mut(index) else {
                    return Ok(false);
                };
                let Some(prior) = slot.clone() else {
                    *slot = Some(value.clone());
                    return Ok(true);
                };
                let super_bound = |t: &Type| matches!(t, Type::Wildcard | Type::Super(_));
                let extends_bound = |t: &Type| matches!(t, Type::Wildcard | Type::Extends(_));
                if super_bound(&prior) && super_bound(value) {
                    let lower = |t: &Type| match t {
                        Type::Super(b) => (**b).clone(),
                        _ => Type::Null,
                    };
                    if assignable(classes, &lower(&prior), &lower(value))? {
                        *slot = Some(value.clone());
                    }
                } else if extends_bound(&prior) && extends_bound(value) {
                    if !assignable(classes, &upper(&prior), &upper(value))? {
                        *slot = Some(value.clone());
                    }
                } else if !same_instantiation(classes, &prior, value)? {
                    return Ok(false);
                }
                true
            }
            (Type::Parameterized(_, xs), Type::Parameterized(_, ys)) => {
                if xs.len() == ys.len() {
                    for (x, y) in xs.iter().zip(ys) {
                        if !adapt(classes, x, y, vars)? {
                            return Ok(false);
                        }
                    }
                }
                true
            }
            (Type::Member(o, i), Type::Member(p, j)) => {
                adapt(classes, o, p, vars)? && adapt(classes, i, j, vars)?
            }
            (Type::Array(x, _), Type::Array(y, _)) => adapt(classes, x, y, vars)?,
            (Type::Extends(x), y) => adapt(classes, x, &upper(y), vars)?,
            (Type::Super(x), Type::Super(y)) => adapt(classes, x, y, vars)?,
            _ => true,
        })
    }
    let variables = if rewrite {
        CastVariables::Rewrite
    } else {
        CastVariables::Preserve
    };
    let ty = cast_projection(ty, true, variables).unwrap_or_else(|| ty.clone());
    let Some(name) = ty.class_name() else {
        return Ok(None);
    };
    let instance = instance_type(classes, class)?;
    let formals: Vec<std::rc::Rc<str>> = all_params(&instance)
        .iter()
        .filter_map(|t| match t {
            Type::Variable(n, _) => Some(n.clone()),
            _ => None,
        })
        .collect();
    let index = |n: &str| formals.iter().position(|f| &**f == n);
    let declared = crate::syntax::map_variable_bounds(&instance, &mut |n, bound| {
        index(n).map(|i| Type::Variable(format!("#sub.{i}").into(), bound.clone()))
    });
    let Some(base) = as_super(classes, &declared, &name)? else {
        return Ok(None);
    };
    let mut vars = vec![None; formals.len()];
    if !adapt(classes, &base, &ty, &mut vars)? {
        return Ok(None);
    }
    let res = crate::syntax::map_variables(&declared, &|n, _| {
        let i: usize = n.strip_prefix("#sub.")?.parse().ok()?;
        vars.get(i)?.clone()
    });
    if !assignable(classes, &res, &ty)? {
        return Ok(None);
    }
    Ok(Some(
        vars.into_iter()
            .map(|v| v.unwrap_or(Type::Wildcard))
            .collect(),
    ))
}

/// javac's `allparams`: the type arguments of the enclosing types, then the type's own.
fn all_params(ty: &Type) -> Vec<&Type> {
    match ty {
        Type::Member(outer, inner) => {
            let mut params = all_params(outer);
            params.extend(all_params(inner));
            params
        }
        Type::Parameterized(_, args) => args.iter().collect(),
        _ => vec![],
    }
}

pub(crate) fn compatible_cast_arguments(
    classes: &Classes<'_>,
    source: &Type,
    target: &Type,
    active: Option<&BoundCheck>,
) -> Result<bool> {
    // javac's `isCastable` compares a downcast's arguments with the source projected onto the
    // target class.
    if let Type::Parameterized(target_name, target_args) = target
        && let Some(source_name) = source.class_name()
        && classes.is_subtype(target_name, &source_name)?
        && let Some(Type::Parameterized(_, sub_args)) =
            as_sub(classes, source, classes.get(target_name)?)?
    {
        for (a, b) in target_args.iter().zip(&sub_args) {
            if !cast_arguments_overlap(classes, a, b, active)? {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    // javac projects the supertype side onto the class of the subtype side (`asSub`), from either
    // direction.
    if let (Some(source_name), Some(target_name)) = (source.class_name(), target.class_name()) {
        let pair = if classes.is_subtype(&target_name, &source_name)? {
            Some((target, source, target_name))
        } else if classes.is_subtype(&source_name, &target_name)? {
            Some((source, target, source_name))
        } else {
            None
        };
        if let Some((sub, sup, sub_name)) = pair {
            let class = classes.get(&sub_name)?;
            let mut projected = as_sub_quantified(classes, sup, class, false)?;
            if projected.is_none() {
                projected = as_sub_quantified(classes, sup, class, true)?;
            }
            let params = all_params(sub);
            if let Some(projected) = projected
                && projected.len() == params.len()
            {
                for (a, b) in params.into_iter().zip(&projected) {
                    if !cast_arguments_overlap(classes, a, b, active)? {
                        return Ok(false);
                    }
                }
                return Ok(true);
            }
        }
    }
    let owner = classes.get(&source.class_name().ok_or("expected a class type")?)?;
    let supers = classes.superclasses(&owner.name)?;
    let interfaces = interfaces(owner, &supers, classes)?;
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

/// The `DisjointChecker` of javac 24 and newer.
fn disjoint<'a>(classes: &'a Classes<'_>, left: &'a Class, right: &'a Class) -> Result<bool> {
    let mut pending = vec![(left, right)];
    let mut seen = HashSet::default();
    while let Some((a, b)) = pending.pop() {
        // javac takes a pair that it reaches twice as overlapping.
        if !seen.insert((&a.name, &b.name))
            || classes.is_subtype(&a.name, &b.name)?
            || classes.is_subtype(&b.name, &a.name)?
        {
            return Ok(false);
        }
        let interface = |class: &Class| class.flags & INTERFACE != 0;
        if !interface(a) && !interface(b) || (a.flags | b.flags) & FINAL != 0 {
            continue;
        }
        // Before Java 17 an enum with constant bodies is not sealed.
        let permitted = |class: &'a Class| match &class.sealing {
            Sealing::Sealed(children) if classes.source_level >= 17 => Some(children),
            _ => None,
        };
        // A class is expanded before an interface.
        let (first, second) = if interface(a) && !interface(b) { (b, a) } else { (a, b) };
        let (other, children) = match (permitted(first), permitted(second)) {
            (Some(children), _) => (second, children),
            (None, Some(children)) => (first, children),
            (None, None) => return Ok(false),
        };
        for child in children {
            pending.push((other, classes.get(child)?));
        }
    }
    Ok(true)
}

pub(crate) fn may_share_subtype<'a>(
    classes: &'a Classes<'_>,
    left: &'a Class,
    right: &'a Class,
) -> Result<bool> {
    if classes.is_subtype(&left.name, &right.name)? || classes.is_subtype(&right.name, &left.name)? {
        return Ok(true);
    }
    if (left.flags | right.flags) & FINAL != 0 || (left.flags | right.flags) & INTERFACE == 0 {
        return Ok(false);
    }
    // javac's `sideCast` visits the supertypes of the interface.
    let interface = if right.flags & INTERFACE != 0 { right } else { left };
    if classes.pass_supertypes(&interface.name)? {
        return Ok(true);
    }
    if classes.compiler_level >= 24 {
        return Ok(!disjoint(classes, left, right)?);
    }
    let mut pending = vec![(left, right)];
    let mut seen = HashSet::default();
    while let Some((a, b)) = pending.pop() {
        if !seen.insert((&a.name, &b.name)) {
            continue;
        }
        if classes.is_subtype(&a.name, &b.name)? || classes.is_subtype(&b.name, &a.name)? {
            return Ok(true);
        }
        // `areDisjoint` takes unrelated classes below a sealed type as overlapping.
        if (a.flags | b.flags) & FINAL != 0 {
            continue;
        }
        // Before Java 17 an enum with constant bodies is not sealed.
        let sealed = classes.source_level >= 17;
        if sealed && let Sealing::Sealed(children) = &a.sealing {
            for child in children {
                pending.push((classes.get(child)?, b));
            }
        } else if sealed && let Sealing::Sealed(children) = &b.sealing {
            for child in children {
                pending.push((a, classes.get(child)?));
            }
        } else {
            return Ok(true);
        }
    }
    Ok(false)
}
