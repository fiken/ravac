use super::*;
use std::rc::Rc;

/// The type javac's `visitIndexed` gives a read array element: uncaptured. Method arguments
/// are still captured by `MethodResultInfo.check`.
pub(crate) fn capture_value(classes: &Classes<'_>, actual: Type, expr: &Expr) -> Type {
    if matches!(expr, Expr::Index(..)) {
        return actual;
    }
    capture_conversion(classes, actual, expr)
}

/// The enclosing type `owner` of an inner class creation, from its captured qualifier.
pub(crate) fn capture_qualifier(
    classes: &Classes<'_>,
    qualifier: &Type,
    owner: &str,
    base: &Expr,
    site: CaptureSite,
) -> Result<Option<Type>> {
    // javac keeps a type variable as the enclosing type, so its creations share that type.
    if let Type::Variable(name, _) = qualifier {
        let shared = CaptureSite::variable(name);
        return Ok(as_super(classes, qualifier, owner)?.map(|outer| capture_at(classes, outer, shared)));
    }
    if matches!(base, Expr::Index(..) | Expr::Conditional(..) | Expr::Switch(_)) {
        return as_super(classes, qualifier, owner);
    }
    as_super(classes, &capture_at(classes, qualifier.clone(), site), owner)
}

/// A parameterized inner class created from a type variable. javac names such a type without its
/// enclosing type.
pub(crate) fn variable_enclosed(ty: &Type) -> bool {
    match ty {
        Type::Member(outer, inner) => {
            !inner.direct_arguments().is_empty()
                && outer.direct_arguments().iter().any(|a| {
                    matches!(a, Type::Capture(c) if matches!(c.site, CaptureSite::Variable(_)))
                })
                || variable_enclosed(outer)
                || variable_enclosed(inner)
        }
        Type::Parameterized(_, args) => args.iter().any(variable_enclosed),
        Type::Array(t, _) | Type::Extends(t) | Type::Super(t) => variable_enclosed(t),
        _ => false,
    }
}

pub(crate) fn capture_conversion(classes: &Classes<'_>, actual: Type, expr: &Expr) -> Type {
    capture_at(classes, actual, CaptureSite::of(expr))
}

pub(crate) fn capture_receiver(classes: &Classes<'_>, mut receiver: Type, expr: &Expr) -> Type {
    let mut base = &mut receiver;
    loop {
        match base {
            Type::Inference(_) => return receiver,
            Type::Variable(_, bound) => match &**bound {
                Type::Variable(..)
                | Type::Capture(_)
                | Type::Member(..)
                | Type::Intersection(_) => base = bound,
                Type::Parameterized(_, args) if has_wildcard(args) => base = bound,
                _ => return receiver,
            },
            Type::Capture(c) => base = CapturedType::own_upper(c),
            _ => break,
        }
    }
    if let Type::Intersection(bounds) = base {
        let site = CaptureSite::Receiver(std::ptr::from_ref(expr) as usize);
        for bound in bounds {
            capture_arguments(classes, bound, site, None);
        }
    } else {
        capture_arguments(classes, base, CaptureSite::of(expr), None);
    }
    receiver
}

/// The receiver that `capture_receiver` captured, as javac prints it: an intersection uncaptured.
pub(crate) fn printed_receiver(receiver: &Type) -> std::borrow::Cow<'_, Type> {
    match receiver {
        Type::Intersection(bounds) if bounds.iter().any(|b| captured_bound(b).is_some()) => {
            let declared = bounds
                .iter()
                .map(|b| captured_bound(b).map_or_else(|| b.clone(), |(_, declared)| declared));
            std::borrow::Cow::Owned(Type::Intersection(declared.collect()))
        }
        _ => std::borrow::Cow::Borrowed(receiver),
    }
}

/// What `capture_receiver` captured `bound` of an intersection from, and where.
pub(crate) fn captured_bound(bound: &Type) -> Option<(CaptureSite, Type)> {
    match bound {
        Type::Parameterized(name, args) => {
            let mut site = None;
            let declared = args.iter().enumerate().map(|(i, arg)| match arg {
                Type::Capture(c)
                    if matches!(c.site, CaptureSite::Receiver(_))
                        && c.index == i
                        && **name == *c.owner =>
                {
                    site = Some(c.site);
                    c.wildcard.clone()
                }
                _ => arg.clone(),
            });
            let declared = declared.collect();
            Some((site?, Type::Parameterized(name.clone(), declared)))
        }
        Type::Member(outer, inner) => {
            let (owner, member) = (captured_bound(outer), captured_bound(inner));
            let site = owner.as_ref().or(member.as_ref())?.0;
            let declared = |bound: Option<(_, Type)>, kept: &Type| {
                Box::new(bound.map_or_else(|| kept.clone(), |(_, declared)| declared))
            };
            Some((
                site,
                Type::Member(declared(owner, outer), declared(member, inner)),
            ))
        }
        _ => None,
    }
}

pub(crate) fn capture_at(classes: &Classes<'_>, mut actual: Type, site: CaptureSite) -> Type {
    capture_arguments(classes, &mut actual, site, None);
    actual
}

pub(crate) fn has_wildcard(args: &[Type]) -> bool {
    args.iter()
        .any(|t| matches!(t, Type::Wildcard | Type::Extends(_) | Type::Super(_)))
}

pub(crate) fn capture_arguments(
    classes: &Classes<'_>,
    actual: &mut Type,
    site: CaptureSite,
    enclosing: Option<&Type>,
) {
    if let Type::Capture(c) = actual
        && match &c.upper {
            Type::Parameterized(_, args) => has_wildcard(args),
            // javac checks an argument by its cvarUpperBound.
            Type::Capture(_) => true,
            _ => false,
        }
    {
        capture_arguments(classes, CapturedType::own_upper(c), site, None);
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
    let class = classes.get(name).ok();
    let parameters = class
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
    if let Some(class) = class {
        bind_local_scope(class, &mut vars);
    }
    bind_formals(&mut vars, &parameters, args);
    let bounds = |index: usize| parameters.get(index).map_or(&[][..], |p| p.1.as_slice());
    let mut order: Vec<(usize, usize)> = (0..args.len())
        .filter(|&i| has_wildcard(&args[i..=i]))
        .map(|i| (variable_bounds(&parameters, i), i))
        .collect();
    // A variable takes its bound after the variable that is its bound.
    order.sort_unstable();
    let dependent = order
        .iter()
        .filter(|&&(_, i)| bounds(i).iter().any(|sig| sig.contains('T')))
        .count();
    let inferred = |t: &Type| t.contains_variable(&|v| matches!(v, Type::Inference(_)));
    let linked = dependent > 2 && !args.iter().any(inferred);
    for &(chained, index) in &order {
        if chained > 0 {
            bind_formals(&mut vars, &parameters, args);
        }
        let upper = capture_upper(classes, &args[index], bounds(index), &vars);
        let link = linked && bounds(index).iter().any(|sig| sig.contains('T'));
        args[index] = Type::Capture(Rc::new(CapturedType {
            pass: crate::syntax::CapturePass::Checked,
            site,
            owner: name.to_string(),
            index,
            wildcard: args[index].clone(),
            upper,
            link: link.then(CaptureLink::pending).unwrap_or_default(),
        }));
    }
    // javac's captured variables refer to each other; unfold the cycle twice so the
    // captures inside a bound carry bounds of their own.
    for _ in 0..if dependent == 0 { 0 } else { 2 } {
        bind_formals(&mut vars, &parameters, args);
        for &(chained, index) in &order {
            if !bounds(index).iter().any(|sig| sig.contains('T')) {
                continue;
            }
            if chained > 0 {
                bind_formals(&mut vars, &parameters, args);
            }
            if let Type::Capture(c) = &mut args[index] {
                let upper = capture_upper(classes, &c.wildcard, bounds(index), &vars);
                Rc::make_mut(c).upper = upper;
            }
        }
    }
    if linked {
        let mut kept = classes.linked_captures.borrow_mut();
        for &(_, index) in &order {
            if let Type::Capture(c) = &args[index]
                && c.linked()
            {
                c.link();
                kept.push(c.clone());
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

/// How many variables follow each other as bounds, from parameter `index` on.
fn variable_bounds(parameters: &[(&str, Vec<&str>)], mut index: usize) -> usize {
    let mut count = 0;
    while count < parameters.len()
        && let Some((_, bounds)) = parameters.get(index)
        && let [bound] = bounds[..]
        && let Some(name) = bound.strip_prefix('T').and_then(|b| b.strip_suffix(';'))
        && let Some(next) = parameters.iter().position(|(other, _)| *other == name)
    {
        count += 1;
        index = next;
    }
    count
}

pub(crate) fn capture_upper(
    classes: &Classes<'_>,
    wildcard: &Type,
    bounds: &[&str],
    vars: &Bindings<'_>,
) -> Type {
    let mut declared: Vec<_> = bounds
        .iter()
        .filter_map(|sig| ty(&mut &**sig, vars))
        .collect();
    if declared.len() > 1 && bounds.iter().any(|sig| crate::signature::names_variable(sig)) {
        declared = object_first(classes, declared);
    }
    let mut upper = Type::from_bounds(declared);
    if let Type::Extends(explicit) = wildcard {
        let explicit = explicit.without_wildcard_annotations();
        let implies = |a, b| {
            matches!(a, &Type::Intersection(_)) && cast_assignable(classes, a, b).unwrap_or(false)
        };
        // javac's `glb` keeps an intersection that implies the other bound as it is.
        upper = if implies(&explicit, &upper) {
            explicit
        } else if implies(&upper, &explicit)
            && !cast_assignable(classes, &explicit, &upper).unwrap_or(false)
        {
            upper
        } else {
            glb(classes, vec![explicit, upper])
        };
    }
    upper
}
