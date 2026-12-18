use super::*;

/// JLS 4.10.4 compares supertypes, not assignment conversions. A raw
/// projection makes the merged type raw, even for an unbounded wildcard.
pub(crate) fn lub_subtype(classes: &Classes<'_>, actual: &Type, bound: &Type) -> bool {
    subtype_check(classes, actual, bound, None, false, true).unwrap_or(false)
}

pub(crate) fn common_reference_type(classes: &Classes<'_>, inputs: &[Type]) -> Option<Type> {
    // javac takes no `lub` of a single type.
    if let [first, rest @ ..] = inputs
        && rest.iter().all(|t| t == first)
    {
        return Some(first.clone());
    }
    classes.pass_first(inputs, || {
        common_type(classes, inputs, &mut HashSet::default())
    })
}

pub(crate) fn common_argument(
    classes: &Classes<'_>,
    args: &[Type],
    visiting: &mut HashSet<String>,
) -> Type {
    let first = &args[0];
    if args.iter().all(|arg| arg == first) {
        return first.clone();
    }
    let mut args = args.to_vec();
    // A capture bounded by another capture meets the others at its bound's bound.
    for _ in 0..8 {
        if !args.iter().any(|arg| matches!(arg, Type::Capture(_))) {
            break;
        }
        args = args
            .into_iter()
            .map(|arg| match arg {
                Type::Capture(c) => c.unfolded().upper.clone(),
                other => other,
            })
            .collect();
        if args.iter().all(|arg| *arg == args[0]) {
            break;
        }
    }
    if args.contains(&Type::Wildcard) {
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
                other => other,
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
    let bounds: Vec<_> = args.into_iter().map(Type::read_type).collect();
    // javac's `merge` keeps `? extends Object`.
    match common_type(classes, &bounds, visiting) {
        Some(upper) => Type::Extends(Box::new(upper)),
        None => Type::Wildcard,
    }
}

pub(crate) fn class_bound(t: &Type) -> Type {
    match t {
        Type::Variable(_, bound) => class_bound(&upper_bound(bound, t)),
        Type::Inference(_) => Type::Object("java/lang/Object".into()),
        Type::Capture(c) => class_bound(&c.unfolded().upper),
        t => t.clone(),
    }
}

/// `t` and the type variables it is bounded by, most specific first.
fn variable_chain(t: &Type) -> Vec<&Type> {
    let mut chain = Vec::new();
    let mut current = t;
    while chain.len() < 16 {
        current = match current {
            Type::Variable(_, bound) => {
                chain.push(current);
                &**bound
            }
            Type::Capture(c) => {
                chain.push(current);
                &c.upper
            }
            _ => break,
        };
    }
    chain
}

/// javac's `Subst.visitWildcardType`: `? extends` a wildcard is bounded by its upper bound.
pub(crate) fn collapse_wildcards(t: &Type) -> Type {
    match t {
        Type::Parameterized(name, args) => {
            Type::Parameterized(name.clone(), args.iter().map(collapse_wildcards).collect())
        }
        Type::Member(outer, inner) => Type::Member(
            collapse_wildcards(outer).into(),
            collapse_wildcards(inner).into(),
        ),
        Type::Array(element, _) => collapse_wildcards(element).array_of(1),
        Type::Super(bound) => Type::Super(collapse_wildcards(bound).into()),
        Type::Extends(bound) => match collapse_wildcards(bound) {
            nested @ (Type::Extends(_) | Type::Wildcard) => nested,
            bound => Type::Extends(bound.into()),
        },
        _ => t.clone(),
    }
}

/// The supertype of an enclosing type without captures: `Out<List<CAP>>` gives `Out<? extends List<?>>`.
fn uncaptured(t: &Type) -> Type {
    match t {
        Type::Parameterized(name, args) => Type::Parameterized(
            name.clone(),
            args.iter()
                .map(|arg| match arg {
                    Type::Capture(c) => c.wildcard.clone(),
                    _ if arg.contains_capture() => Type::Extends(uncaptured(arg).into()),
                    _ => arg.clone(),
                })
                .collect(),
        ),
        Type::Member(outer, inner) => Type::Member(uncaptured(outer).into(), uncaptured(inner).into()),
        Type::Array(element, _) => uncaptured(element).array_of(1),
        Type::Capture(c) => c.upper.clone(),
        _ => t.clone(),
    }
}

pub(crate) fn common_type(
    classes: &Classes<'_>,
    inputs: &[Type],
    visiting: &mut HashSet<String>,
) -> Option<Type> {
    let first = inputs.first()?;
    // javac's `lub` orders and reduces the bounds of an intersection.
    if !matches!(first, Type::Intersection(_)) && inputs.iter().all(|t| t == first) {
        return Some(first.clone());
    }
    // Type variables count as their upper bounds; javac's `lub` can also keep a shared bound variable.
    if inputs.iter().any(|t| {
        matches!(
            t,
            Type::Variable(..) | Type::Inference(_) | Type::Capture(_)
        )
    }) {
        // javac's `erasedSupertypes` keeps type variables, so a shared bound variable is the lub.
        let chains: Vec<Vec<&Type>> = inputs.iter().map(variable_chain).collect();
        if let Some(shared) = chains[0]
            .iter()
            .find(|v| chains[1..].iter().all(|c| c.contains(v)))
        {
            return Some((*shared).clone());
        }
        let bounds: Vec<Type> = inputs.iter().map(class_bound).collect();
        return common_type(classes, &bounds, visiting);
    }
    if let Type::Array(..) = first
        && let Some(components) = inputs
            .iter()
            .map(|t| match t {
                Type::Array(element, _) if element.reference() => Some((**element).clone()),
                _ => None,
            })
            .collect::<Option<Vec<_>>>()
    {
        return Some(common_type(classes, &components, visiting)?.array_of(1));
    }
    if inputs.iter().any(|t| matches!(t, Type::Array(..))) {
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
        let interfaces = interfaces(class, &supers, classes).ok()?;
        for owner in std::iter::once(class).chain(supers).chain(interfaces) {
            if owners.iter().any(|c: &&Class| c.name == owner.name) {
                continue;
            }
            let erased = Type::Object(owner.name.clone().into());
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
            .all(|t| lub_subtype(classes, t, &projections[0]))
        {
            minimal.push(projections[0].clone());
            continue;
        }
        // Member types of one enclosing parameterization merge their own arguments.
        let members = projections
            .iter()
            .map(|t| match t {
                Type::Member(outer, inner) => Some((&**outer, (**inner).clone())),
                _ => None,
            })
            .collect::<Option<Vec<_>>>();
        let outer = members.as_ref().and_then(|parts| {
            let (first, rest) = parts.split_first()?;
            if rest.iter().all(|(outer, _)| *outer == first.0) {
                return Some(first.0.clone());
            }
            // Each qualified diamond has its own capture of the enclosing type.
            let declared = uncaptured(first.0);
            rest.iter().all(|(outer, _)| uncaptured(outer) == declared).then_some(declared)
        });
        let members = members.filter(|_| outer.is_some());
        let projections = match members {
            Some(parts) => parts.into_iter().map(|(_, inner)| inner).collect(),
            None => projections,
        };
        let arg_lists = projections
            .iter()
            .map(|t| match t {
                Type::Parameterized(_, args) => Some(args),
                _ => None,
            })
            .collect::<Option<Vec<_>>>();
        let Some(arg_lists) = arg_lists else {
            minimal.push(Type::Object(owner.name.clone().into()));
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
        let merged = Type::Parameterized(owner.name.clone().into(), args);
        minimal.push(match outer {
            Some(outer) => Type::Member(Box::new(outer), Box::new(merged)),
            None => merged,
        });
    }
    // javac's closureMin: classes, then interfaces, each by descending rank, then name.
    order_intersection(classes, &mut minimal);
    Some(Type::from_bounds(minimal))
}
