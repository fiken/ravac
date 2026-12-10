use super::*;

/// The type javac's `visitIndexed` gives a read array element: uncaptured. Method arguments
/// are still captured by `MethodResultInfo.check`.
pub(crate) fn capture_value(classes: &Classes<'_>, actual: Type, expr: &Expr) -> Type {
    if matches!(expr, Expr::Index(..)) {
        return actual;
    }
    capture_conversion(classes, actual, expr)
}

pub(crate) fn capture_conversion(classes: &Classes<'_>, actual: Type, expr: &Expr) -> Type {
    capture_at(classes, actual, std::ptr::from_ref(expr) as usize)
}

pub(crate) fn capture_receiver(classes: &Classes<'_>, mut receiver: Type, expr: &Expr) -> Type {
    let mut base = &mut receiver;
    loop {
        match base {
            Type::Variable(_, bound) => match &**bound {
                Type::Variable(..) | Type::Capture(_) | Type::Member(..) => base = bound,
                Type::Parameterized(_, args) if has_wildcard(args) => base = bound,
                _ => return receiver,
            },
            Type::Capture(c) => base = &mut c.upper,
            _ => break,
        }
    }
    capture_arguments(classes, base, std::ptr::from_ref(expr) as usize, None);
    receiver
}

pub(crate) fn capture_at(classes: &Classes<'_>, mut actual: Type, site: usize) -> Type {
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
    site: usize,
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
        capture_arguments(classes, &mut c.upper, site, None);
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
    let parameters = classes
        .get(name)
        .ok()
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
        *arg = Type::Capture(Box::new(CapturedType {
            pass: crate::syntax::CapturePass::Checked,
            site,
            owner: name.clone(),
            index,
            wildcard: arg.clone(),
            upper,
        }));
    }
    // javac's captured variables refer to each other; unfold the cycle twice so the
    // captures inside a bound carry bounds of their own.
    for _ in 0..if dependent.is_empty() { 0 } else { 2 } {
        bind_formals(&mut vars, &parameters, args);
        for &(index, bounds) in &dependent {
            if let Type::Capture(c) = &mut args[index] {
                c.upper = capture_upper(classes, &c.wildcard, bounds, &vars);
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

pub(crate) fn capture_upper(
    classes: &Classes<'_>,
    wildcard: &Type,
    bounds: &[&str],
    vars: &Bindings<'_>,
) -> Type {
    let mut upper = Type::from_bounds(
        bounds
            .iter()
            .filter_map(|sig| ty(&mut &**sig, vars))
            .collect(),
    );
    if let Type::Extends(explicit) = wildcard {
        // javac's `glb(explicit, upper)`; two classes stay an intersection.
        let mut bounds = glb_bounds(classes, vec![(**explicit).clone(), upper]);
        upper = if bounds.len() == 1 {
            bounds.pop().unwrap()
        } else {
            Type::from_bounds(bounds)
        };
    }
    upper
}
