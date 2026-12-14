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
    let pattern = solver.open_type(class)?;
    let parameters = solver.vars.len();
    let mut expressions = vec![];
    components(source, &mut expressions);
    for expression in &expressions {
        let (outer, leaf) = match expression {
            Type::Member(outer, inner) => (Some(&**outer), &**inner),
            expression => (None, expression),
        };
        let (name, args): (_, &[Type]) = match leaf {
            Type::Parameterized(name, args) => (name, args),
            Type::Object(name) if outer.is_some() => (name, &[]),
            _ => continue,
        };
        let projected = types::as_super(classes, &pattern, name).ok()??;
        let projected = match (projected, outer) {
            // Wildcards of an enclosing type are captured, but are no inference variables.
            (Type::Member(from, inner), Some(to)) => {
                let to = types::capture_at(classes, to.clone(), CaptureSite::None);
                solver.same_outer(&from, &to).ok()?;
                *inner
            }
            (projected, None) => projected,
            _ => return None,
        };
        let projected = match projected {
            Type::Parameterized(_, args) => args,
            _ if args.is_empty() => vec![],
            _ => return None,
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
            let declared = match outer {
                Some(outer) => member_bound(classes, outer, name, &captured, i),
                None => types::wildcard_upper(classes, name, &captured, i),
            };
            if let Some(declared) = declared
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
    // A variable without a proper instantiation becomes a fresh type variable.
    if !fresh::FreshVariables::bounded(classes, &solver.vars, parameters, &instantiated) {
        return None;
    }
    // The type argument is the upward projection of the fresh type variable.
    let args: Vec<_> = (0..parameters)
        .map(|i| {
            if let Some(t) = &instantiated[i] {
                return Some(t.clone());
            }
            let var = &solver.vars[i];
            let bound = upper_bound(&solver, &instantiated, i, &mut vec![]);
            if !is_object(&bound) {
                if matches!(bound, Type::Error(_)) {
                    return Some(Type::Wildcard);
                }
                // The projection keeps no bound that the declared one implies.
                let declared = var.upper.iter().take(var.declared_upper_count);
                if !declared.clone().all(proper)
                    || !solver.assignable(&Type::from_bounds(declared.cloned().collect()), &bound)
                {
                    return Some(Type::Extends(bound.into()));
                }
            }
            let lowers: Vec<_> = var.lower.iter().filter(|t| proper(t)).cloned().collect();
            Some(match lowers.as_slice() {
                [] => Type::Wildcard,
                _ => Type::Super(types::common_reference_type(classes, &lowers)?.into()),
            })
        })
        .collect();
    Some(substitute(&pattern, &args))
}

/// The bound of formal `index` of the inner class `name`, selected from `outer`.
fn member_bound(
    classes: &Classes<'_>,
    outer: &Type,
    name: &crate::syntax::ClassRef,
    args: &[Type],
    index: usize,
) -> Option<Type> {
    let class = classes.get(name).ok()?;
    let inner = Type::Parameterized(name.clone(), args.to_vec());
    let site = Type::Member(outer.clone().into(), inner.into());
    let vars = types::bindings(classes, class, &site).ok()?;
    let (formals, _) = formals(class.signature.as_deref()?)?;
    let bounds = formals.get(index)?.1.iter();
    Some(Type::from_bounds(
        bounds.map(|bound| ty(&mut &**bound, &vars)).collect::<Option<_>>()?,
    ))
}

impl Solver<'_, '_, '_> {
    /// `class` with inference variables for its type parameters and, as in javac's `allparams`,
    /// for those of its enclosing types, which come first.
    fn open_type(&mut self, class: &Class) -> Option<Type> {
        let enclosing = match class.outer_instance() {
            Some(outer) => Some(self.open_type(self.classes.get(outer).ok()?)?),
            None => None,
        };
        let own = if class.arity() != 0 {
            self.constructor_type(class, None, enclosing.as_ref())?.result
        } else {
            class.declaration_type()
        };
        Some(qualify_diamond(enclosing.as_ref(), own))
    }

    fn same_outer(&mut self, from: &Type, to: &Type) -> Outcome {
        let args = |t: &Type| match t {
            Type::Parameterized(_, args) => args.clone(),
            _ => vec![],
        };
        let (from, to) = match (from, to) {
            (Type::Member(from, a), Type::Member(to, b)) => {
                self.same_outer(from, to)?;
                (args(a), args(b))
            }
            (from, to) => (args(from), args(to)),
        };
        from.iter().zip(&to).try_for_each(|(from, to)| self.equal(from, to))
    }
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
