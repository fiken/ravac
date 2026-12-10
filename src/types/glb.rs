use super::*;

pub(crate) fn hierarchy_rank<'a>(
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

pub(crate) fn order_intersection(classes: &Classes<'_>, bounds: &mut [Type]) {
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

/// The minimal bounds of javac's `glbFlattened`, in javac's order. Intersections are flattened,
/// and as in javac's closure union one parameterization of a class is kept, the first one's.
pub(crate) fn glb_bounds(classes: &Classes<'_>, types: Vec<Type>) -> Vec<Type> {
    let subtype = |a: &Type, b: &Type| cast_assignable(classes, a, b).unwrap_or(false);
    let mut types: Vec<Type> = types
        .into_iter()
        .flat_map(|t| match t {
            Type::Intersection(bounds) => bounds,
            other => vec![other],
        })
        .collect();
    types.dedup();
    let class = |t: &Type| matches!(t, Type::Object(_) | Type::Parameterized(..));
    // `a` is a class strictly below `b`, or the same class with another parameterization.
    let below = |a: &Type, b: &Type| {
        class(a) && class(b) && cast_assignable(classes, &a.erased(), &b.erased()).unwrap_or(false)
    };
    let mut minimal: Vec<Type> = vec![];
    for (i, t) in types.iter().enumerate() {
        if types.iter().enumerate().any(|(j, o)| {
            o != t
                && ((subtype(o, t) || unchecked_conversion(classes, o, t).unwrap_or(false))
                    && (!subtype(t, o) || matches!(o, Type::Capture(c) if c.upper == *t))
                    || below(o, t) && (o.erased() != t.erased() || j < i) && !subtype(t, o))
        }) {
            continue;
        }
        if minimal.iter().any(|m| m == t || subtype(m, t)) {
            continue;
        }
        minimal.push(t.clone());
    }
    if minimal.len() > 1 {
        order_intersection(classes, &mut minimal);
    }
    minimal
}

/// javac's `glb`: `None` where javac gives an error type.
pub(crate) fn glb(classes: &Classes, types: Vec<Type>) -> Option<Type> {
    let mut minimal = glb_bounds(classes, types);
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
            Some(Type::Intersection(minimal))
        }
    }
}

/// javac's `glbFlattened` gives two unrelated classes an error type, whose members are
/// erroneous without further errors.
pub(crate) fn erroneous_glb(classes: &Classes<'_>, ty: &Type) -> Result<bool> {
    let Type::Intersection(bounds) = ty else {
        return Ok(false);
    };
    let mut found = 0;
    for bound in bounds {
        // javac's `glbFlattened` counts type variables, and captures without a lower bound, as
        // classes.
        let class = match bound {
            Type::Object(name) | Type::Parameterized(name, _) => {
                classes.get(name)?.flags & INTERFACE == 0
            }
            Type::Variable(..) => true,
            Type::Capture(c) => !matches!(c.wildcard, Type::Super(_)),
            _ => false,
        };
        found += usize::from(class);
    }
    Ok(found > 1)
}
