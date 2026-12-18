use super::*;

/// javac compares type variables by symbol. Variables with known lexical owners are the same
/// when names and owners match; others when they share a declaration or are equal.
pub(crate) fn same_type_variable(a: (&str, &VariableBound), b: (&str, &VariableBound)) -> bool {
    let ((left, x), (right, y)) = (a, b);
    if let Some(same_owner) = x.same_lexical_owner(y) {
        return left == right && same_owner;
    }
    x.same_declaration(y) || left == right && x == y
}

/// Sameness with type variables compared by symbol.
pub(crate) fn same_type_reference(a: &Type, b: &Type) -> bool {
    if let (Type::Variable(left, x), Type::Variable(right, y)) = (a, b) {
        return same_type_variable((left, x), (right, y));
    }
    a == b
}

pub(crate) fn same_instantiation(classes: &Classes<'_>, left: &Type, right: &Type) -> Result<bool> {
    same_instantiation_in(classes, false, left, right)
}

/// Compare invariant arguments, including arrays. A raw upper bound
/// cannot be converted to a parameterization for this comparison.
pub(crate) fn same_argument(classes: &Classes<'_>, left: &Type, right: &Type) -> Result<bool> {
    same_instantiation_in(classes, true, left, right)
}

/// javac's firstIncompatibleTypeArg pairs a member's wildcards with
/// formals of the entire type, starting at the outermost class. Retain
/// the enclosing arguments to substitute bounds like Y extends X.
fn member_upper(classes: &Classes<'_>, mut member: &Type, mut index: usize) -> Option<Type> {
    let mut owners = vec![member];
    while let Type::Member(parent, _) = member {
        // Capturing a qualifier rebuilds the member with its own
        // formals (javac Types.capture). Use the declaration's bound,
        // without substituting a wildcard for an enclosing variable.
        if parent.direct_wildcard().is_some() {
            let class = classes.get(owners[0].declared_name()?).ok()?;
            let scope = crate::diagnostics::where_clauses::Declaration(class, None);
            let declared = instance_type_in(classes, class, Some(scope)).ok()?;
            let formal = declared.direct_arguments().get(index)?;
            return Some((*formal.variable_bound()?.resolved()).clone());
        }
        member = parent;
        owners.push(member);
    }
    for owner in owners.into_iter().rev() {
        let arity = owner.direct_arguments().len();
        if index < arity {
            let class = classes.get(owner.declared_name()?).ok()?;
            let (parameters, _) = formals(class.signature.as_deref()?)?;
            let vars = bindings(classes, class, owner).ok()?;
            let bounds = &parameters.get(index)?.1;
            return Some(Type::from_bounds(
                bounds.iter().map(|sig| ty(&mut &**sig, &vars)).collect::<Option<_>>()?,
            ));
        }
        index -= arity;
    }
    None
}

fn same_instantiation_in(
    classes: &Classes<'_>,
    argument: bool,
    left: &Type,
    right: &Type,
) -> Result<bool> {
    if let (Type::Variable(a, x), Type::Variable(b, y)) = (left, right) {
        return Ok(same_type_variable((a, x), (b, y)));
    }
    if left == right {
        return Ok(true);
    }
    let same = |a: &Type, b: &Type| same_instantiation_in(classes, argument, a, b);
    let (left, right, member) = match (left, right) {
        (Type::Member(a, inner), Type::Member(b, other)) => {
            if !same(a, b)? {
                return Ok(false);
            }
            if !argument || inner == other {
                return same(inner, other);
            }
            (inner.as_ref(), other.as_ref(), Some((left, right)))
        }
        _ => (left, right, None),
    };
    match (left, right) {
        (Type::Array(a, _), Type::Array(b, _))
        | (Type::Super(a), Type::Super(b))
        | (Type::Extends(a), Type::Extends(b)) => same(a, b),
        (Type::Parameterized(name, a), Type::Parameterized(other, b))
            if name == other && a.len() == b.len() =>
        {
            for (index, (left, right)) in a.iter().zip(b).enumerate() {
                if same(left, right)? {
                    continue;
                }
                let (wildcard, args, other, owner) = if matches!(left, Type::Wildcard | Type::Super(_)) {
                    (left, a, right, member.map(|m| m.0))
                } else {
                    (right, b, left, member.map(|m| m.1))
                };
                let upper = || match owner {
                    Some(owner) => member_upper(classes, owner, index),
                    None => wildcard_upper(classes, name, args, index),
                };
                let equivalent = match (wildcard, other) {
                    (Type::Wildcard, Type::Extends(limit)) => {
                        matches!(limit.as_ref(), Type::Object(n) if n == "java/lang/Object")
                            || match upper() {
                                Some(bound) => {
                                    subtype_check(classes, &bound, limit, None, !argument, true)?
                                }
                                None => false,
                            }
                    }
                    (Type::Super(lower), concrete)
                        if !matches!(
                            concrete,
                            Type::Extends(_) | Type::Super(_) | Type::Wildcard
                        ) =>
                    {
                        same(lower, concrete)?
                            && match upper() {
                                Some(bound) => same(&bound, concrete)?,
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

/// javac's `containsTypeEquivalent`: `? extends B` and `?` are the same argument when the
/// formal's bound is a subtype of B.
pub(crate) fn unbounded_wildcards(classes: &Classes<'_>, t: &Type) -> Type {
    match t {
        Type::Parameterized(name, args) => {
            let formals = classes
                .get(name)
                .ok()
                .and_then(|class| class.signature.as_deref())
                // Only immediate bounded wildcards use this declaration's bounds.
                .filter(|_| args.iter().any(|arg| matches!(arg, Type::Extends(_) | Type::Super(_))))
                .and_then(formals)
                .map(|(parameters, _)| parameters)
                .unwrap_or_default();
            // The formals in a bound stand for any type, so a wildcard covers them.
            let wildcards: crate::signature::Bindings<'_> = formals
                .iter()
                .map(|(name, _)| (*name, Type::Wildcard))
                .collect();
            let args = args
                .iter()
                .enumerate()
                .map(|(i, arg)| match arg {
                    Type::Extends(bound)
                        if formals.get(i).is_some_and(|(_, bounds)| {
                            bounds.iter().any(|sig| {
                                ty(&mut &**sig, &wildcards).is_some_and(|declared| {
                                    cast_assignable(classes, &declared, bound).unwrap_or(false)
                                })
                            })
                        }) =>
                    {
                        Type::Wildcard
                    }
                    // For Box<T extends B>, the only argument admitted by
                    // Box<? super B> is B itself. Normalize the comparison
                    // key, keeping the declared signature for emission.
                    // Parse without bindings so a dependent bound such as
                    // List<U> cannot become List<?> during this check.
                    Type::Super(bound)
                        if formals.get(i).is_some_and(|(_, bounds)| {
                            bounds.len() == 1
                                && ty(&mut &*bounds[0], &crate::signature::Bindings::default())
                                    .is_some_and(|declared| same_type(&declared, bound))
                        }) =>
                    {
                        unbounded_wildcards(classes, bound)
                    }
                    other => unbounded_wildcards(classes, other),
                })
                .collect();
            Type::Parameterized(name.clone(), args)
        }
        Type::Array(item, _) => unbounded_wildcards(classes, item).array_of(1),
        Type::Extends(bound) => Type::Extends(unbounded_wildcards(classes, bound).into()),
        Type::Super(bound) => Type::Super(unbounded_wildcards(classes, bound).into()),
        Type::Member(outer, inner) => Type::Member(
            unbounded_wildcards(classes, outer).into(),
            unbounded_wildcards(classes, inner).into(),
        ),
        other => other.clone(),
    }
}

pub(crate) fn same_types(a: &[Type], b: &[Type]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same_type(a, b))
}

pub(crate) fn same_bounds(a: &[Type], b: &[Type]) -> bool {
    fn interface_bounds(bounds: &[Type]) -> &[Type] {
        match bounds {
            [Type::Object(name), rest @ ..] if name == "java/lang/Object" => rest,
            _ => bounds,
        }
    }
    let (a, b) = if a.len() > 1 && b.len() > 1 {
        (interface_bounds(a), interface_bounds(b))
    } else {
        (a, b)
    };
    a.len() == b.len() && a.iter().all(|t| b.iter().any(|u| same_type(t, u)))
}

/// Sameness of override signatures. Method type parameters are renamed by position there and
/// their bounds compared apart, so type variables compare by name.
pub(crate) fn same_type(a: &Type, b: &Type) -> bool {
    match (a, b) {
        (Type::Variable(a, _), Type::Variable(b, _)) => a == b,
        (Type::Inference(a), Type::Inference(b)) => a == b,
        (Type::Variable(..), Type::Inference(_)) | (Type::Inference(_), Type::Variable(..)) => {
            false
        }
        (Type::Wildcard, Type::Extends(t)) | (Type::Extends(t), Type::Wildcard) => {
            matches!(t.as_ref(),Type::Object(n) if n=="java/lang/Object")
        }
        (Type::Array(a, _), Type::Array(b, _))
        | (Type::Extends(a), Type::Extends(b))
        | (Type::Super(a), Type::Super(b)) => same_type(a, b),
        (Type::Parameterized(a, x), Type::Parameterized(b, y)) => a == b && same_types(x, y),
        (Type::Member(a, x), Type::Member(b, y)) => same_type(a, b) && same_type(x, y),
        (Type::Member(outer, inner), t) | (t, Type::Member(outer, inner))
            if **outer == outer.erased() =>
        {
            same_type(inner, t)
        }
        (Type::Intersection(a), Type::Intersection(b)) => same_bounds(a, b),
        _ => a == b,
    }
}
