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

/// javac erases an intersection that it made from the components of another to `Object` when
/// none of them is a class.
pub(crate) fn object_first(classes: &Classes<'_>, mut bounds: Vec<Type>) -> Vec<Type> {
    let interface = |t: &Type| {
        let class = t.declared_name().and_then(|name| classes.get(name).ok());
        class.is_some_and(|class| class.flags & INTERFACE != 0)
    };
    if bounds.first().is_some_and(interface) {
        bounds.insert(0, Type::Object("java/lang/Object".into()));
    }
    bounds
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
    // Whether the class of `b` is in the closure of `a`, perhaps with another parameterization.
    let below = |a: &Type, b: &Type| {
        matches!(b, Type::Object(_) | Type::Parameterized(..) | Type::Member(..))
            && b.declared_name()
                .is_some_and(|name| matches!(as_super(classes, a, name), Ok(Some(_))))
    };
    let mut minimal: Vec<Type> = vec![];
    for (i, t) in types.iter().enumerate() {
        if types.iter().enumerate().any(|(j, o)| {
            o != t
                && ((subtype(o, t) || unchecked_conversion(classes, o, t).unwrap_or(false))
                    && (!subtype(t, o) || matches!(o, Type::Capture(c) if c.upper == *t))
                    || j < i && below(o, t) && !subtype(t, o))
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

/// javac's `glb`, with javac's error type for two unrelated classes.
pub(crate) fn glb(classes: &Classes, types: Vec<Type>) -> Type {
    let mut minimal = glb_bounds(classes, types);
    match minimal.len() {
        0 => Type::from_bounds(vec![]),
        1 => minimal.pop().unwrap(),
        _ => {
            // javac's `glbFlattened` counts classes and type variables.
            let class = |t: &Type| match t {
                Type::Variable(..) | Type::Inference(_) | Type::Capture(_) => true,
                Type::Object(_) | Type::Parameterized(..) | Type::Member(..) => t
                    .class_name()
                    .and_then(|n| classes.get(&n).ok())
                    .is_none_or(|c| c.flags & INTERFACE == 0),
                _ => false,
            };
            if minimal.iter().any(|ty| matches!(ty, Type::Array(..)))
                || minimal.iter().filter(|t| class(t)).count() > 1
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
                return if lowered != minimal {
                    glb(classes, lowered)
                } else {
                    Type::Error(None)
                };
            }
            Type::Intersection(minimal)
        }
    }
}
