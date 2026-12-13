use super::*;

/// The upward projection of the captured and fresh type variables in `ty` (JLS 4.10.5).
pub(crate) fn upward(classes: &Classes<'_>, ty: Type) -> Type {
    if !mentions_projected(&ty) {
        return ty;
    }
    let mut projection = TypeProjection {
        classes,
        captures: unfolded_captures(&ty),
        bounds: HashMap::default(),
        visiting: vec![],
    };
    projection.map(&ty, true).unwrap_or(ty)
}

fn projected(ty: &Type) -> bool {
    match ty {
        Type::Capture(_) => true,
        Type::Variable(name, _) => name.starts_with(FRESH_VARIABLE),
        _ => false,
    }
}

/// Whether `ty` contains a projected variable outside the bounds of its variables.
fn mentions_projected(ty: &Type) -> bool {
    match ty {
        Type::Array(t, _) | Type::Extends(t) | Type::Super(t) => mentions_projected(t),
        Type::Parameterized(_, args) | Type::Intersection(args) => {
            args.iter().any(mentions_projected)
        }
        Type::Member(outer, inner) => mentions_projected(outer) || mentions_projected(inner),
        _ => projected(ty),
    }
}

/// The captured variables that `ty` leads to, each where its bound is unfolded the most.
fn unfolded_captures(ty: &Type) -> Vec<&CapturedType> {
    fn visit<'t>(ty: &'t Type, found: &mut Vec<&'t CapturedType>, next: &mut Vec<&'t Type>) {
        match ty {
            Type::Array(t, _) | Type::Extends(t) | Type::Super(t) => visit(t, found, next),
            Type::Parameterized(_, args) | Type::Intersection(args) => {
                args.iter().for_each(|t| visit(t, found, next));
            }
            Type::Member(outer, inner) => {
                visit(outer, found, next);
                visit(inner, found, next);
            }
            Type::Capture(c) if !found.contains(&&**c) => {
                found.push(c);
                next.extend([&c.wildcard, &c.upper]);
            }
            _ => {}
        }
    }
    let mut found = vec![];
    let mut level = vec![ty];
    while !level.is_empty() {
        let mut next = vec![];
        level.iter().for_each(|t| visit(t, &mut found, &mut next));
        level = next;
    }
    found
}

/// javac's `TypeProjection`.
struct TypeProjection<'a, 'c> {
    classes: &'a Classes<'c>,
    captures: Vec<&'a CapturedType>,
    /// The formals' bounds of each class, without those that mention the formals.
    bounds: HashMap<ClassRef, Vec<Option<Type>>>,
    /// The variables whose bounds are being projected.
    visiting: Vec<Type>,
}

impl TypeProjection<'_, '_> {
    /// `None` is an undefined downward projection.
    fn map(&mut self, ty: &Type, upwards: bool) -> Option<Type> {
        if !mentions_projected(ty) {
            return Some(ty.clone());
        }
        match ty {
            Type::Array(element, _) => Some(self.map(element, upwards)?.array_of(1)),
            Type::Intersection(bounds) => {
                let bounds = bounds.iter().map(|b| self.map(b, upwards));
                Some(Type::Intersection(bounds.collect::<Option<_>>()?))
            }
            Type::Member(outer, inner) => {
                let inner = self.map(inner, upwards)?;
                // javac keeps the class when the projection of its enclosing type is undefined.
                Some(match self.map(outer, upwards) {
                    Some(outer @ (Type::Parameterized(..) | Type::Member(..))) => {
                        Type::Member(outer.into(), inner.into())
                    }
                    _ => inner,
                })
            }
            Type::Parameterized(name, args) => {
                let args = args
                    .iter()
                    .enumerate()
                    .map(|(i, arg)| self.argument(name, i, arg, upwards));
                Some(Type::Parameterized(
                    name.clone(),
                    args.collect::<Option<_>>()?,
                ))
            }
            variable => self.variable(variable, upwards),
        }
    }

    fn variable(&mut self, variable: &Type, upwards: bool) -> Option<Type> {
        let same = |seen: &Type| match (seen, variable) {
            (Type::Variable(a, _), Type::Variable(b, _)) => a == b,
            _ => seen == variable,
        };
        if self.visiting.iter().any(same) {
            return upwards.then(object);
        }
        let resolved;
        let bound = match variable {
            Type::Capture(c) if upwards => {
                let unfolded = self.captures.iter().find(|known| ***known == **c);
                unfolded.map_or(&c.upper, |c| &c.upper)
            }
            Type::Capture(c) => match &c.wildcard {
                Type::Super(lower) => lower,
                _ => return None,
            },
            Type::Variable(_, bound) if upwards => {
                resolved = bound.resolved();
                &*resolved
            }
            _ => return None,
        };
        self.visiting.push(variable.clone());
        let result = self.map(bound, upwards);
        self.visiting.pop();
        result
    }

    /// Argument `i` of class `site`.
    fn argument(&mut self, site: &ClassRef, i: usize, arg: &Type, upwards: bool) -> Option<Type> {
        if !mentions_projected(arg) {
            return Some(arg.clone());
        }
        match arg {
            Type::Extends(bound) => Some(Type::Extends(self.map(bound, upwards)?.into())),
            Type::Super(bound) => Some(match self.map(bound, !upwards) {
                Some(bound) => Type::Super(bound.into()),
                None => Type::Wildcard,
            }),
            _ if !upwards => None,
            _ => {
                let upper = self.map(arg, true)?;
                if upper != object() && !self.implied(site, i, &upper) {
                    return Some(Type::Extends(upper.into()));
                }
                Some(match self.map(arg, false) {
                    Some(lower) => Type::Super(lower.into()),
                    None => Type::Wildcard,
                })
            }
        }
    }

    /// Whether the bound of parameter `i` of class `site` is a subtype of `upper`. One that
    /// mentions the parameters of `site` never counts.
    fn implied(&mut self, site: &ClassRef, i: usize, upper: &Type) -> bool {
        let classes = self.classes;
        let bounds = self
            .bounds
            .entry(site.clone())
            .or_insert_with(|| independent_bounds(classes, site));
        bounds.get(i).and_then(Option::as_ref).is_some_and(|bound| {
            subtype_check(classes, bound, upper, None, false, true).unwrap_or(false)
        })
    }
}

fn independent_bounds(classes: &Classes<'_>, site: &str) -> Vec<Option<Type>> {
    let Ok(class) = classes.get(site) else {
        return vec![];
    };
    let Type::Parameterized(_, formals) = class.declaration_type() else {
        return vec![];
    };
    let formal = |v: &Type| {
        let named = |f: &Type| matches!((f, v), (Type::Variable(a, _), Type::Variable(b, _)) if a == b);
        formals.iter().any(named)
    };
    let bound = |v: &Type| match v {
        Type::Variable(_, bound) => {
            let bound = bound.resolved();
            (!bound.contains_variable(&formal)).then(|| (*bound).clone())
        }
        _ => None,
    };
    formals.iter().map(bound).collect()
}

fn object() -> Type {
    Type::Object("java/lang/Object".into())
}
