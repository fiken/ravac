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
    let mut solver = Solver::new(classes);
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
    // javac's `replaceTypeVarsInBounds`: upper bounds that mention other variables need a glb
    // once those are instantiated, to fresh type variables where nothing fixes them.
    for i in (0..solver.vars.len()).filter(|i| instantiated[*i].is_none()) {
        let upper = &solver.vars[i].upper;
        if upper.iter().all(proper) {
            continue;
        }
        let mut bounds: Vec<Type> = vec![];
        for bound in upper.iter().map(|t| substitute(t, &instantiated)) {
            if !bounds.contains(&bound) {
                bounds.push(bound);
            }
        }
        let classes = bounds
            .iter()
            .filter(|b| class_bound(classes, b))
            .filter(|b| {
                !bounds
                    .iter()
                    .any(|o| o != *b && below(&solver, &instantiated, o, b, 0))
            })
            .count();
        if classes > 1 {
            return None;
        }
    }
    // A variable without a proper instantiation becomes a fresh type variable, whose upward
    // projection is a wildcard.
    let args = (0..parameters)
        .map(|i| {
            if let Some(t) = &instantiated[i] {
                return t.clone();
            }
            let var = &solver.vars[i];
            let upper: Vec<_> = var
                .upper
                .iter()
                .filter(|t| proper(t) && !is_object(t))
                .cloned()
                .collect();
            if !upper.is_empty() {
                let bound = types::glb(classes, upper);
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

/// javac's `glbFlattened` counts every bound that is not an interface type as a class.
fn class_bound(classes: &Classes<'_>, bound: &Type) -> bool {
    match bound.declared_name() {
        Some(name) if !matches!(bound, Type::Array(..)) => classes
            .get(name)
            .is_ok_and(|class| class.flags & INTERFACE == 0),
        _ => true,
    }
}

/// Whether bound `a` is a subtype of bound `b`, where an inference variable stands for its
/// fresh type variable.
fn below(
    solver: &Solver<'_, '_, '_>,
    instantiated: &[Option<Type>],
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
                    .any(|u| below(solver, instantiated, &substitute(u, instantiated), b, depth + 1))
        }
        None => proper(a) && proper(b) && solver.assignable(a, b),
    }
}
