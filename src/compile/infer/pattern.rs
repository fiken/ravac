//! The type of a pattern, inferred from the matched expression (JLS 18.5.5).

use super::*;

/// javac's `Infer.instantiatePatternType`: the parameterization of generic `class` for a value of
/// type `source`, or `None` when no parameterization fits.
pub(in crate::compile) fn pattern_type(
    classes: &Classes<'_>,
    class: &Class,
    source: &Type,
) -> Option<Type> {
    fn components(t: &Type, out: &mut Vec<Type>) {
        match t {
            Type::Variable(_, bound) => components(&types::upper_bound(&bound.resolved(), t), out),
            Type::Capture(c) => components(&c.upper, out),
            Type::Intersection(bounds) => bounds.iter().for_each(|b| components(b, out)),
            other => out.push(other.clone()),
        }
    }
    if source.declared_name() == Some(&class.name) {
        return Some(source.clone());
    }
    let mut solver = Solver::new(classes);
    solver.variable_supertypes = true;
    let pattern = solver.constructor_type(class, None, None)?.result;
    let parameters = solver.vars.len();
    let mut expressions = vec![];
    components(source, &mut expressions);
    for expression in &expressions {
        let Type::Parameterized(name, args) = expression else {
            continue;
        };
        let Type::Parameterized(_, projected) = solver.supertype(&pattern, name)? else {
            return None;
        };
        // A wildcard's capture is an inference variable too.
        let first = solver.vars.len();
        let captured: Vec<_> = args
            .iter()
            .map(|arg| {
                if !wildcard(arg) && !matches!(arg, Type::Capture(_)) {
                    return arg.clone();
                }
                solver.vars.push(Var::default().into());
                inference(solver.vars.len() - 1)
            })
            .collect();
        for (i, arg) in args.iter().enumerate() {
            let Some(variable) = ivar(&captured[i]).filter(|v| *v >= first) else {
                continue;
            };
            let variable = inference(variable);
            let wildcard = match arg {
                Type::Capture(c) => &c.wildcard,
                arg => arg,
            };
            match wildcard {
                Type::Extends(upper) => solver.subtype(&variable, upper).ok()?,
                Type::Super(lower) => solver.subtype(lower, &variable).ok()?,
                _ => {}
            }
            if let Some(declared) = types::wildcard_upper(classes, name, &captured, i)
                && !is_object(&declared)
            {
                solver.subtype(&variable, &declared).ok()?;
            }
            // javac's `capture` intersects the two in this order.
            let v = &mut *solver.vars[ivar(&variable).expect("captured")];
            v.declared_upper_count = v.upper.len();
        }
        if projected.len() != captured.len() {
            return None;
        }
        for (p, c) in projected.iter().zip(&captured) {
            solver.equal(p, c).ok()?;
        }
    }
    let instantiated: Vec<_> = solver
        .vars
        .iter()
        .map(|var| var.eq.iter().find(|t| proper(t)).cloned())
        .collect();
    // A variable without a proper instantiation becomes a fresh type variable, opaque here.
    let fresh: Vec<_> = (0..solver.vars.len())
        .map(|i| {
            let variable = || Type::Variable(format!("#pattern.{i}").into(), object().into());
            Some(instantiated[i].clone().unwrap_or_else(variable))
        })
        .collect();
    // javac's `replaceTypeVarsInBounds`: upper bounds that mention other variables need a glb
    // once those are instantiated or fresh.
    for i in (0..solver.vars.len()).filter(|i| instantiated[*i].is_none()) {
        let upper = &solver.vars[i].upper;
        if upper.iter().all(proper) {
            continue;
        }
        let mut bounds: Vec<Type> = vec![];
        let upper = solver.vars[i].diagnostic_bounds(Bound::Upper, false);
        for bound in upper.map(|t| substitute(t, &instantiated)) {
            let flat = match bound {
                Type::Intersection(bounds) => bounds,
                bound => vec![bound],
            };
            for bound in flat {
                if !bounds.contains(&bound) {
                    bounds.push(bound);
                }
            }
        }
        // javac takes all fresh variables for one class, but counts `Object` next to it unless an
        // interface or type variable comes first.
        let (variables, others): (Vec<_>, Vec<_>) = bounds.iter().partition(|b| ivar(b).is_some());
        if !others.is_empty()
            && others.iter().all(|b| match b {
                Type::Variable(..) | Type::Capture(_) => {
                    variables.iter().all(|v| below(&solver, &fresh, v, b, 0))
                }
                _ => !class_bound(classes, b),
            })
        {
            continue;
        }
        let classes = bounds
            .iter()
            .enumerate()
            .filter(|(_, b)| class_bound(classes, b))
            .filter(|(j, b)| {
                !bounds.iter().enumerate().any(|(k, o)| {
                    k != *j
                        && (below(&solver, &fresh, o, b, 0)
                            || k < *j && has_superclass(&solver, &fresh, o, b, 0))
                })
            })
            .count();
        if classes > 1 {
            return None;
        }
    }
    // The type argument is the upward projection of the fresh type variable.
    let args = (0..parameters)
        .map(|i| {
            if let Some(t) = &instantiated[i] {
                return t.clone();
            }
            let var = &solver.vars[i];
            let bound = upper_bound(&solver, &instantiated, i, &mut vec![]);
            if !is_object(&bound) {
                if matches!(bound, Type::Error(_)) {
                    return Type::Wildcard;
                }
                // The projection keeps no bound that the declared one implies.
                let declared = var.upper.iter().take(var.declared_upper_count);
                if !declared.clone().all(proper)
                    || !solver.assignable(&Type::from_bounds(declared.cloned().collect()), &bound)
                {
                    return Type::Extends(bound.into());
                }
            }
            match var.lower.iter().find(|t| proper(t)) {
                Some(lower) => Type::Super(lower.clone().into()),
                None => Type::Wildcard,
            }
        })
        .collect();
    Some(Type::Parameterized(class.name.clone().into(), args))
}

/// The upward projection of variable `i`'s fresh type variable: the glb of its projected upper
/// bounds. `visiting` holds the variables whose bounds are being projected.
fn upper_bound(
    solver: &Solver<'_, '_, '_>,
    instantiated: &[Option<Type>],
    i: usize,
    visiting: &mut Vec<usize>,
) -> Type {
    visiting.push(i);
    let mut bounds: Vec<Type> = vec![];
    for bound in solver.vars[i].diagnostic_bounds(Bound::Upper, false) {
        let bound = projected(solver, instantiated, bound, visiting);
        if !is_object(&bound) && !bounds.contains(&bound) {
            bounds.push(bound);
        }
    }
    visiting.pop();
    if bounds.is_empty() {
        return object();
    }
    types::glb(solver.classes, bounds)
}

/// The upward projection of bound `t`. A variable met again inside its own bound is unbounded.
fn projected(
    solver: &Solver<'_, '_, '_>,
    instantiated: &[Option<Type>],
    t: &Type,
    visiting: &mut Vec<usize>,
) -> Type {
    let t = substitute(t, instantiated);
    if proper(&t) {
        return t;
    }
    match t {
        Type::Inference(i) if visiting.contains(&(i as usize)) => object(),
        Type::Inference(i) => upper_bound(solver, instantiated, i as usize, visiting),
        Type::Parameterized(name, args) => {
            let args = args
                .iter()
                .map(|arg| {
                    let bound = match arg {
                        arg if proper(arg) => return arg.clone(),
                        Type::Super(_) => return Type::Wildcard,
                        Type::Extends(bound) => projected(solver, instantiated, bound, visiting),
                        arg => projected(solver, instantiated, arg, visiting),
                    };
                    if is_object(&bound) || matches!(bound, Type::Error(_)) {
                        Type::Wildcard
                    } else {
                        Type::Extends(bound.into())
                    }
                })
                .collect();
            Type::Parameterized(name, args)
        }
        _ => object(),
    }
}

/// javac's `glbFlattened` counts every bound that is not an interface type as a class.
fn class_bound(classes: &Classes<'_>, bound: &Type) -> bool {
    match bound.declared_name() {
        Some(name) if !matches!(bound, Type::Array(..)) => classes
            .get(name)
            .is_ok_and(|class| class.flags & INTERFACE == 0),
        _ => true,
    }
}

/// Whether a supertype of bound `a` has the class of bound `b`. javac's `glb` keeps the first
/// parameterization of a class.
fn has_superclass(
    solver: &Solver<'_, '_, '_>,
    fresh: &[Option<Type>],
    a: &Type,
    b: &Type,
    depth: usize,
) -> bool {
    let Some(name) = b.declared_name() else {
        return false;
    };
    match ivar(a) {
        Some(i) => {
            depth < solver.vars.len()
                && solver.vars[i]
                    .upper
                    .iter()
                    .any(|u| has_superclass(solver, fresh, u, b, depth + 1))
        }
        None => matches!(
            types::as_super(solver.classes, &substitute(a, fresh), name),
            Ok(Some(_))
        ),
    }
}

/// Whether bound `a` is a subtype of bound `b`, where `fresh` holds the type each inference
/// variable stands for.
fn below(
    solver: &Solver<'_, '_, '_>,
    fresh: &[Option<Type>],
    a: &Type,
    b: &Type,
    depth: usize,
) -> bool {
    if a == b || is_object(b) {
        return true;
    }
    match ivar(a) {
        Some(i) => {
            depth < solver.vars.len()
                && solver.vars[i]
                    .upper
                    .iter()
                    .any(|u| below(solver, fresh, u, b, depth + 1))
        }
        None => solver.assignable(&substitute(a, fresh), &substitute(b, fresh)),
    }
}
