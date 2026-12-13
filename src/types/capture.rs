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
            Type::Capture(c) => base = &mut Rc::make_mut(c).upper,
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
        capture_arguments(classes, &mut Rc::make_mut(c).upper, site, None);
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
        *arg = Type::Capture(Rc::new(CapturedType {
            pass: crate::syntax::CapturePass::Checked,
            site,
            owner: name.to_string(),
            index,
            wildcard: arg.clone(),
            upper,
        }));
    }
    // javac's captured variables refer to each other. Unfold them so the captures inside a bound
    // carry bounds of their own.
    for _ in 0..unfolding_rounds(&parameters, &dependent) {
        bind_formals(&mut vars, &parameters, args);
        for &(index, bounds) in &dependent {
            if let Type::Capture(c) = &mut args[index] {
                let upper = capture_upper(classes, &c.wildcard, bounds, &vars);
                Rc::make_mut(c).upper = upper;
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

/// The most captured variables that `unfolding_rounds` makes of one type, past two rounds.
const UNFOLDING_LIMIT: usize = 4096;

/// How often to unfold the bounds of the captured variables in `dependent`: all the way down an
/// acyclic chain, and in a cycle until every variable of it has occurred with its own bound.
/// Longer cycles would grow exponentially.
fn unfolding_rounds(parameters: &[(&str, Vec<&str>)], dependent: &[(usize, &[&str])]) -> usize {
    let n = dependent.len();
    if n <= 2 {
        return if n == 0 { 0 } else { 2 };
    }
    let links: Vec<Vec<usize>> = dependent
        .iter()
        .map(|(_, bounds)| {
            let mut links = vec![];
            for sig in *bounds {
                crate::signature::visit_variables(sig, &mut |name| {
                    links.extend(dependent.iter().position(|&(i, _)| parameters[i].0 == name));
                });
            }
            links
        })
        .collect();
    // The shortest way from each variable to the others.
    let distances: Vec<Vec<usize>> = (0..n)
        .map(|start| {
            let mut distance = vec![0; n];
            let mut level = vec![start];
            for d in 1.. {
                let mut next = vec![];
                for j in level.iter().flat_map(|&i| &links[i]) {
                    if distance[*j] == 0 {
                        distance[*j] = d;
                        next.push(*j);
                    }
                }
                if next.is_empty() {
                    break;
                }
                level = next;
            }
            distance
        })
        .collect();
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by_key(|&i| distances[i].iter().filter(|&&d| d > 0).count());
    let mut rounds = vec![0; n];
    for i in order {
        let mut cycle = 1;
        let mut below = 0;
        for j in (0..n).filter(|&j| distances[i][j] > 0) {
            if i == j {
                cycle = cycle.max(2);
            } else if distances[j][i] > 0 {
                cycle = cycle.max(distances[i][j] + 1);
            } else {
                below = below.max(rounds[j]);
            }
        }
        rounds[i] = cycle + below;
    }
    let wanted = rounds.into_iter().max().unwrap_or(0).clamp(2, n);
    let mut sizes = vec![1usize; n];
    for round in 1..=wanted {
        sizes = links
            .iter()
            .map(|links| links.iter().fold(1, |sum: usize, &j| sum.saturating_add(sizes[j])))
            .collect();
        let size = sizes.iter().fold(0, |sum: usize, &size| sum.saturating_add(size));
        if round > 2 && size > UNFOLDING_LIMIT {
            return round - 1;
        }
    }
    wanted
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
