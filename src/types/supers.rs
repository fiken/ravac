use super::*;

pub(crate) fn bind_formals<'a>(
    vars: &mut Bindings<'a>,
    parameters: &[(&'a str, Vec<&str>)],
    args: &[Type],
) {
    vars.extend(
        parameters
            .iter()
            .map(|(name, _)| *name)
            .zip(args.iter().cloned())
            .rev(),
    );
}

pub(crate) fn bindings<'a>(
    classes: &'a Classes<'_>,
    class: &'a Class,
    actual: &Type,
) -> Result<Bindings<'a>> {
    let (mut vars, actual) = if let Type::Member(outer, inner) = actual {
        (enclosing_bindings(classes, class, outer)?, inner.as_ref())
    } else {
        (Bindings::default(), actual)
    };
    if let Type::Parameterized(_, args) = actual
        && let Some(parameters) = class_formals(classes, class)
    {
        bind_local_scope(class, &mut vars);
        vars.extend(
            parameters
                .iter()
                .map(|(name, _)| *name)
                .zip(args.iter().cloned())
                .rev(),
        );
        for ((name, bound), arg) in parameters.iter().zip(args) {
            if *arg == Type::Wildcard
                && let Some(bound) = bound.filter(|b| *b != "Ljava/lang/Object;")
                && let Some(upper) = ty(&mut &*bound, &vars)
                && !matches!(upper, Type::Wildcard | Type::Super(_) | Type::Extends(_))
            {
                vars.insert(name, Type::Extends(Box::new(upper)));
            }
        }
    }
    Ok(vars)
}

/// The bindings that the enclosing type `outer` gives `class`. javac's `memberType` finds no type
/// arguments in an enclosing type variable, so the enclosing class keeps its own variables.
pub(crate) fn enclosing_bindings<'a>(
    classes: &'a Classes<'_>,
    class: &Class,
    outer: &Type,
) -> Result<Bindings<'a>> {
    if outer.type_variable()
        && let Some(name) = class.outer_instance()
    {
        return own_bindings(classes, classes.get(name)?);
    }
    let parent = classes.get(&outer.class_name().ok_or("expected enclosing class")?)?;
    bindings(classes, parent, outer)
}

/// The variables of `class` bound to themselves.
pub(crate) fn own_bindings<'a>(classes: &'a Classes<'_>, class: &'a Class) -> Result<Bindings<'a>> {
    let scope = crate::diagnostics::where_clauses::Declaration(class, None);
    bindings(classes, class, &instance_type_in(classes, class, Some(scope))?)
}

/// The name and first bound of each formal in `class`'s signature, as `formals` reads them.
fn class_formals<'a>(
    classes: &Classes<'_>,
    class: &'a Class,
) -> Option<Vec<(&'a str, Option<&'a str>)>> {
    let signature = class.signature.as_deref()?;
    let read = |spans: &[[u32; 4]]| {
        spans
            .iter()
            .map(|&[start, end, bound_start, bound_end]| {
                let name = &signature[start as usize..end as usize];
                let bound = (bound_end > bound_start)
                    .then(|| &signature[bound_start as usize..bound_end as usize]);
                (name, bound)
            })
            .collect()
    };
    let cacheable = classes.classes_settled()
        && !class
            .name
            .split('$')
            .skip(1)
            .any(|part| part.starts_with(|c: char| c.is_ascii_digit()));
    let key = std::ptr::from_ref(class) as usize;
    if cacheable && let Some(spans) = classes.class_formals.borrow().get(&key) {
        return Some(read(spans));
    }
    let (parameters, _) = formals(signature)?;
    let offset = |part: &str| (part.as_ptr() as usize - signature.as_ptr() as usize) as u32;
    let spans: std::rc::Rc<[[u32; 4]]> = parameters
        .iter()
        .map(|(name, bounds)| {
            let start = offset(name);
            let (bound_start, bound_end) = bounds
                .first()
                .map_or((0, 0), |b| (offset(b), offset(b) + b.len() as u32));
            [start, start + name.len() as u32, bound_start, bound_end]
        })
        .collect();
    let result = read(&spans);
    if cacheable {
        classes.class_formals.borrow_mut().insert(key, spans);
    }
    Some(result)
}

/// A class formal's bound as declared, when it names variables the class's own formals hide.
pub(crate) fn declared_class_bound(
    classes: &Classes<'_>,
    class: &Class,
    name: &str,
    index: usize,
    site: &Type,
    vars: &Bindings<'_>,
) -> Option<Type> {
    let source = class
        .source
        .as_ref()
        .filter(|s| !s.scoped_bounds.is_empty())?;
    let formals = class.hierarchy_sites.as_ref()?.formals.clone();
    let (_, bounds) = source.scoped_bounds.range(formals).next()?;
    let declared = bounds
        .iter()
        .find(|b| b.parameter == name && b.index == index)?;
    source_instantiation(classes, || Some(site), &declared.ty, vars)
}

pub(crate) fn source_instantiation<'t>(
    classes: &Classes<'_>,
    receiver: impl FnOnce() -> Option<&'t Type>,
    declared: &Type,
    vars: &Bindings<'_>,
) -> Option<Type> {
    if !declared.has_hidden_owner() {
        return None;
    }
    let receiver = receiver()?;
    Some(crate::syntax::map_variable_bounds(
        declared,
        &mut |name, bound| {
            let Some(owner) = bound.hidden_owner() else {
                return vars.get(name).cloned();
            };
            hidden_binding(classes, receiver, owner, name)
        },
    ))
}

pub(crate) fn hidden_binding(
    classes: &Classes<'_>,
    mut site: &Type,
    owner: &str,
    name: &str,
) -> Option<Type> {
    while site.class_name().as_deref() != Some(owner) {
        let Type::Member(outer, _) = site else {
            return None;
        };
        site = outer;
    }
    bindings(classes, classes.get(owner).ok()?, site)
        .ok()?
        .get(name)
        .cloned()
}

impl<'a> ScopedBounds<'a> {
    pub(crate) fn method(
        classes: &Classes<'_>,
        owner: &'a Class,
        method: &Method,
        receiver: Option<&Type>,
    ) -> Self {
        Self::from_site(owner, method, || {
            as_super(classes, receiver?, &owner.name).ok().flatten()
        })
    }

    pub(crate) fn from_site(
        owner: &'a Class,
        method: &Method,
        site: impl FnOnce() -> Option<Type>,
    ) -> Self {
        let declarations = Self::source_bounds(owner, method);
        declarations.map_or_else(Self::default, |bounds| Self {
            declarations: bounds,
            receiver: site(),
        })
    }

    pub(crate) fn source_bounds(
        owner: &'a Class,
        method: &Method,
    ) -> Option<&'a [crate::syntax::ScopedTypeBound]> {
        let source = owner
            .source
            .as_ref()
            .filter(|s| !s.scoped_bounds.is_empty())?;
        let span = method.source_span.as_deref()?;
        source
            .scoped_bounds
            .range(span.start..span.name)
            .next()
            .map(|(_, bounds)| bounds.as_slice())
    }

    pub(crate) fn read(
        &self,
        classes: &Classes<'_>,
        name: &str,
        index: usize,
        signature: &str,
        vars: &Bindings<'_>,
    ) -> Option<Type> {
        if let Some(declared) = self
            .declarations
            .iter()
            .find(|b| b.parameter == name && b.index == index)
            && let Some(bound) =
                source_instantiation(classes, || self.receiver.as_ref(), &declared.ty, vars)
        {
            return Some(bound);
        }
        ty(&mut &*signature, vars)
    }
    pub(crate) fn resolve(
        &self,
        classes: &Classes<'_>,
        name: &str,
        bounds: &[&str],
        vars: &Bindings<'_>,
    ) -> Option<Vec<Type>> {
        bounds
            .iter()
            .enumerate()
            .map(|(i, s)| self.read(classes, name, i, s, vars))
            .collect()
    }
}

#[derive(Default)]
pub(crate) struct ScopedBounds<'a> {
    declarations: &'a [crate::syntax::ScopedTypeBound],
    receiver: Option<Type>,
}

pub(crate) fn wildcard_upper(
    classes: &Classes<'_>,
    owner: &str,
    args: &[Type],
    index: usize,
) -> Option<Type> {
    let class = classes.get(owner).ok()?;
    let (parameters, _) = formals(class.signature.as_deref()?)?;
    let mut vars = Bindings::default();
    bind_local_scope(class, &mut vars);
    let mut index = index;
    if let Some(sites) = &class.hierarchy_sites
        && let outer = &sites.outer_parameters
        && !outer.is_empty()
    {
        // javac's `firstIncompatibleTypeArg` gives the wildcards the formals of the whole type in
        // order, those of the enclosing types first. Their arguments are not known here, so a
        // bound naming one of them has no upper bound.
        let is_outer =
            |name: &str| outer.iter().any(|v| matches!(v, Type::Variable(n, _) if **n == *name));
        if let Some(variable) = outer.get(index) {
            let bound = variable.variable_bound()?.resolved();
            let dependent = bound
                .contains_variable(&|v| matches!(v, Type::Variable(name, _) if is_outer(name)));
            return (!dependent).then(|| bound.as_ref().clone());
        }
        index -= outer.len();
        vars.retain(|name, _| !is_outer(name));
    }
    let bounds = &parameters.get(index)?.1;
    bind_formals(&mut vars, &parameters, args);
    Some(Type::from_bounds(
        bounds
            .iter()
            .map(|sig| ty(&mut &**sig, &vars))
            .collect::<Option<_>>()?,
    ))
}

pub(crate) fn instance_type(classes: &Classes<'_>, class: &Class) -> Result<Type> {
    instance_type_in(classes, class, None)
}

/// A local class in an instance of a generic type carries that instantiation even when unnamed in the source.
pub(crate) fn local_cast_type(classes: &Classes<'_>, ty: &Type) -> Result<Option<Type>> {
    match ty {
        Type::Array(element, _) => {
            return Ok(local_cast_type(classes, element)?.map(|ty| ty.array_of(1)));
        }
        Type::Member(outer, inner) => {
            return Ok(local_cast_type(classes, outer)?
                .map(|outer| Type::Member(outer.into(), inner.clone())));
        }
        Type::Object(name) | Type::Parameterized(name, _) if name.contains('$') => {}
        _ => return Ok(None),
    }
    let name = ty.class_name().unwrap();
    let Some(class) = classes.find(&name)? else {
        return Ok(None);
    };
    let Some(parent) = class.outer_instance() else {
        return Ok(None);
    };
    if matches!(ty, Type::Object(_)) && classes.class_parameters(&name)? != crate::syntax::ClassParameters::None {
        return Ok(None);
    }
    let parent = classes.get(parent)?;
    let declaration = instance_type_in(
        classes,
        parent,
        Some(crate::diagnostics::where_clauses::Declaration(class, None)),
    )?;
    let outer = match local_cast_type(classes, &declaration)? {
        Some(outer) => outer,
        None if class.local.is_some() && !declaration.reifiable() => declaration,
        None => return Ok(None),
    };
    Ok(Some(Type::Member(outer.into(), ty.clone().into())))
}

pub(crate) fn instance_type_in(
    classes: &Classes<'_>,
    class: &Class,
    scope: Option<crate::diagnostics::where_clauses::Declaration<'_>>,
) -> Result<Type> {
    let outer = if class.member_name.is_some()
        && let Some(name) = class.outer_instance()
    {
        let owner = classes.get(name)?;
        Some((owner, instance_type_in(classes, owner, scope)?))
    } else {
        None
    };
    let member = if let Some(scope) = scope
        && let Some(signature) = class.signature.as_deref().filter(|s| s.starts_with('<'))
    {
        let shadowed = scope.shadowing_parameters(classes, class);
        let enclosing = std::cell::LazyCell::new(|| {
            let mut vars = match outer.as_ref() {
                Some((owner, site)) => bindings(classes, owner, site).ok()?,
                None => Bindings::default(),
            };
            bind_local_scope(class, &mut vars);
            Some(vars)
        });
        let enclosing = |name: &str, _: Option<&str>| enclosing.as_ref()?.get(name).cloned();
        let owner: std::rc::Rc<str> = class.name.as_str().into();
        let declaration = |name: &str| {
            Some(VariableDeclaration::lexical(
                owner.clone(),
                shadowed.contains(name),
            ))
        };
        crate::signature::qualified_parameters(signature, &[], &enclosing, &declaration)
            .map_or_else(
                || Type::Object(class.name.clone().into()),
                |params| {
                    Type::Parameterized(
                        class.name.clone().into(),
                        params.into_iter().map(|(_, ty)| ty).collect(),
                    )
                },
            )
    } else {
        let declared = class.declaration_type();
        match (&declared, outer.as_ref(), class.signature.as_deref()) {
            // A bound that names a variable of the enclosing instance needs that instance.
            (Type::Object(_), Some((owner, site)), Some(signature)) if signature.starts_with('<') => {
                bindings(classes, owner, site)
                    .ok()
                    .and_then(|vars| {
                        crate::signature::scoped_parameters(signature, &|name| {
                            vars.get(name).cloned()
                        })
                    })
                    .map_or(declared, |params| {
                        Type::Parameterized(
                            class.name.clone().into(),
                            params.into_iter().map(|(_, ty)| ty).collect(),
                        )
                    })
            }
            _ => declared,
        }
    };
    if let Some((_, parent)) = outer
        && !matches!(parent, Type::Object(_))
    {
        return Ok(Type::Member(Box::new(parent), Box::new(member)));
    }
    Ok(member)
}

pub(crate) fn upper_bound(bound: &Type, variable: &Type) -> Type {
    replace_variable(bound, variable, variable)
}

/// `bound` with the type or inference variable `variable` replaced.
pub(crate) fn replace_variable(bound: &Type, variable: &Type, replacement: &Type) -> Type {
    match variable {
        Type::Variable(name, _) => {
            map_variables(bound, &|n, _| (*n == **name).then(|| replacement.clone()))
        }
        Type::Inference(index) => {
            crate::syntax::map_inference(bound, &mut |i| (i == *index).then(|| replacement.clone()))
        }
        _ => bound.clone(),
    }
}

/// The enclosing type of an inner class of `owner` created through `qualifier`. javac keeps a
/// type variable as it is.
pub(crate) fn enclosing_type(
    classes: &Classes<'_>,
    qualifier: &Type,
    owner: &str,
) -> Result<Option<Type>> {
    if qualifier.type_variable() {
        return Ok(Some(qualifier.clone()));
    }
    as_super(classes, qualifier, owner)
}

pub(crate) fn as_super(classes: &Classes<'_>, actual: &Type, target: &str) -> Result<Option<Type>> {
    as_super_in_header(classes, actual, target, None)
}

pub(crate) fn as_super_in_header(
    classes: &Classes<'_>,
    actual: &Type,
    target: &str,
    entering: Option<(&str, crate::syntax::HeaderPart)>,
) -> Result<Option<Type>> {
    if matches!(
        actual,
        Type::Object(_) | Type::Parameterized(..) | Type::Member(..)
    ) && actual.class_name().as_deref() == Some(target)
    {
        return Ok(Some(actual.clone()));
    }
    // The result depends only on the type and a fixed hierarchy. Equality ignores some variable and
    // capture data, and local classes acquire parents during compilation.
    let cacheable = entering.is_none() && classes.hierarchy_bound() && fixed_type(actual);
    if cacheable
        && let Some(known) = classes
            .super_cache
            .find(target, |types| types.get(actual).cloned())
    {
        return Ok(known);
    }
    let mut stable = true;
    let result = as_super_uncached(classes, actual, target, entering, &mut stable)?;
    // Results containing type variables share their declarations with copies and cannot be cached.
    if cacheable && stable && result.as_ref().is_none_or(fixed_type) {
        classes.super_cache.update(target, |types| {
            types.insert(actual.clone(), result.clone());
        });
    }
    Ok(result)
}

pub(crate) fn fixed_type(ty: &Type) -> bool {
    match ty {
        Type::Variable(..) | Type::Inference(_) | Type::Capture(_) | Type::Intersection(_) => false,
        Type::Array(t, _) | Type::Extends(t) | Type::Super(t) => fixed_type(t),
        Type::Parameterized(_, args) => args.iter().all(fixed_type),
        Type::Member(outer, inner) => fixed_type(outer) && fixed_type(inner),
        _ => true,
    }
}

pub(crate) fn as_super_uncached(
    classes: &Classes<'_>,
    actual: &Type,
    target: &str,
    entering: Option<(&str, crate::syntax::HeaderPart)>,
    stable: &mut bool,
) -> Result<Option<Type>> {
    let mut pending = vec![(actual.clone(), false)];
    let mut seen = HashSet::default();
    while let Some((t, erased)) = pending.pop() {
        if let Type::Capture(c) = t {
            pending.push((c.unfolded().upper.clone(), erased));
            continue;
        }
        if let Some(bound) = t.variable_bound() {
            pending.push((upper_bound(bound, &t), erased));
            continue;
        }
        if let Type::Intersection(bounds) = &t
            && !erased
            && bounds.iter().any(|b| captured_bound(b).is_some())
        {
            // javac's `memberType` captures the supertype of an intersection, not its bounds.
            for bound in bounds {
                let found = match captured_bound(bound) {
                    Some((site, declared)) if bound.class_name().as_deref() != Some(target) => {
                        as_super_in_header(classes, &declared, target, entering)?
                            .map(|found| capture_at(classes, found, site))
                    }
                    _ => as_super_in_header(classes, bound, target, entering)?,
                };
                if found.is_some() {
                    return Ok(found);
                }
            }
            continue;
        }
        if let Type::Intersection(bounds) = t {
            pending.extend(bounds.into_iter().rev().map(|b| (b, erased)));
            continue;
        }
        if !matches!(
            t,
            Type::Object(_) | Type::Parameterized(..) | Type::Member(..)
        ) {
            continue;
        }
        let Some(name) = t.class_name() else {
            continue;
        };
        if name == target {
            return Ok(Some(if erased { t.erased() } else { t }));
        }
        if !seen.insert(name.to_string()) {
            continue;
        }
        if let Some(local) = classes.local_parents.get(name.as_ref()) {
            *stable = false;
            let raw = erased
                || matches!(t, Type::Object(_)) && !matches!(local.declaration, Type::Object(_));
            let mut bound = vec![];
            type_arguments(&local.declaration, &t, &mut bound);
            for parent in local.types.iter().rev() {
                if raw {
                    pending.push((parent.erased(), true));
                    continue;
                }
                let parent = map_variables(parent, &|name, _| {
                    bound.iter().find_map(|(variable, arg)| {
                        matches!(variable, Type::Variable(id, _) if **id == *name)
                            .then(|| (*arg).clone())
                    })
                });
                pending.push((parent, false));
            }
            continue;
        }
        if !classes.is_subtype(&name, target)? {
            continue;
        }
        let class = classes.get(&name)?;
        *stable &= class.source.is_none() || !classes.is_lexically_local(class)?;
        if erased
            || entering.is_some_and(|h| classes.header_pending(h, &name))
            || has_erased_supertypes(classes, class, &t)?
        {
            return Ok(Some(Type::Object(target.into())));
        }
        // javac's asSuper searches the superclass, then the interfaces in order, depth first.
        pending.extend(
            instantiated_parents(classes, class, &t)?
                .into_iter()
                .rev()
                .map(|p| (p, false)),
        );
    }
    Ok(None)
}

/// The type variables of `declaration` with their arguments in `actual`, the innermost first.
fn type_arguments<'t>(declaration: &'t Type, actual: &'t Type, out: &mut Vec<(&'t Type, &'t Type)>) {
    out.extend(declaration.direct_arguments().iter().zip(actual.direct_arguments()));
    if let (Type::Member(declared, _), Type::Member(outer, _)) = (declaration, actual) {
        type_arguments(declared, outer, out);
    }
}

pub(crate) fn has_erased_supertypes(
    classes: &Classes<'_>,
    class: &Class,
    actual: &Type,
) -> Result<bool> {
    Ok(matches!(actual, Type::Object(_))
        && (class
            .signature
            .as_deref()
            .is_some_and(|s| s.starts_with('<'))
            || class.outer_instance().is_some()
                && matches!(instance_type(classes, class)?, Type::Member(..))))
}

pub(crate) fn direct_parents(
    classes: &Classes<'_>,
    class: &Class,
    actual: &Type,
) -> Result<Vec<Type>> {
    if has_erased_supertypes(classes, class, actual)? {
        return Ok(class
            .parent
            .iter()
            .chain(&class.interfaces)
            .cloned()
            .map(|name| Type::Object(name.into()))
            .collect());
    }
    instantiated_parents(classes, class, actual)
}

pub(crate) fn instantiated_parents(
    classes: &Classes<'_>,
    class: &Class,
    actual: &Type,
) -> Result<Vec<Type>> {
    if let Some(parent) = class.anonymous.as_ref().and_then(|a| a.attributed_parent()) {
        return Ok(vec![parent]);
    }
    let parents = class.parent.iter().chain(&class.interfaces);
    let templates = parent_templates(classes, class);
    let mut signature = class.signature.as_deref().unwrap_or("");
    if templates.is_none() && signature.starts_with('<') {
        signature = formals(signature).map_or("", |(_, tail)| tail);
    }
    let vars = bindings(classes, class, actual)?;
    Ok(parents
        .enumerate()
        .map(|(i, name)| {
            let declared = class.hierarchy_sites.as_ref().and_then(|sites| {
                let site = if i == 0 && class.parent.is_some() {
                    sites.parent.as_ref()
                } else {
                    sites
                        .interfaces
                        .get(i - usize::from(class.parent.is_some()))
                };
                site?.declared_type.as_deref()
            });
            let parent = match &templates {
                Some(templates) => templates
                    .get(i)
                    .and_then(Option::as_ref)
                    .and_then(|template| instantiate(template, &vars)),
                None => crate::signature::bound(&mut signature)
                    .and_then(|mut sig| ty(&mut sig, &vars)),
            };
            if let Some(parent) = parent.filter(|t| t.class_name().as_deref() == Some(name))
            {
                return declared
                    .and_then(|d| source_instantiation(classes, || Some(actual), d, &vars))
                    .unwrap_or(parent);
            }
            if let Some(declared) = declared {
                return map_variables(declared, &|name, _| vars.get(name).cloned());
            }
            Type::Object(name.clone().into())
        })
        .collect())
}

/// The parent types in `class`'s signature with variables left as placeholders, kept once
/// classes stay in place. `instantiate` with bindings gives what parsing with them gives.
fn parent_templates(classes: &Classes<'_>, class: &Class) -> Option<std::rc::Rc<[Option<Type>]>> {
    if !classes.classes_settled()
        || class
            .name
            .split('$')
            .skip(1)
            .any(|part| part.starts_with(|c: char| c.is_ascii_digit()))
    {
        return None;
    }
    let key = std::ptr::from_ref(class) as usize;
    if let Some(templates) = classes.parent_templates.borrow().get(&key) {
        return Some(templates.clone());
    }
    let mut signature = class.signature.as_deref().unwrap_or("");
    if signature.starts_with('<') {
        signature = formals(signature).map_or("", |(_, tail)| tail);
    }
    let count = class.parent.iter().chain(&class.interfaces).count();
    let templates: std::rc::Rc<[Option<Type>]> = (0..count)
        .map(|_| {
            crate::signature::bound(&mut signature)
                .and_then(|mut sig| crate::signature::read_placeholders(&mut sig))
        })
        .collect();
    classes
        .parent_templates
        .borrow_mut()
        .insert(key, templates.clone());
    Some(templates)
}

/// A template from `parent_templates` with its variables replaced as `signature::ty` would.
fn instantiate(template: &Type, vars: &crate::signature::Bindings<'_>) -> Option<Type> {
    Some(match template {
        Type::Variable(name, _) => vars.get(&**name)?.clone(),
        Type::Extends(bound) => instantiate(bound, vars)?.upper_wildcard(),
        Type::Super(bound) => instantiate(bound, vars)?.lower_wildcard(),
        Type::Array(element, _) => instantiate(element, vars)?.array_of(1),
        Type::Parameterized(name, args) => Type::Parameterized(
            name.clone(),
            args.iter()
                .map(|arg| instantiate(arg, vars))
                .collect::<Option<_>>()?,
        ),
        Type::Member(outer, inner) => Type::Member(
            Box::new(instantiate(outer, vars)?),
            Box::new(instantiate(inner, vars)?),
        ),
        other => other.clone(),
    })
}

pub(crate) fn lexical_parameters<'a>(
    classes: &'a Classes<'_>,
    owner: &'a Class,
) -> Option<Bindings<'a>> {
    let mut scopes = vec![];
    let mut current = owner;
    while current.hierarchy_sites.is_some() {
        let Some(name) = current.enclosing.as_deref() else {
            break;
        };
        let outer = classes.find(name).ok()??;
        if let Some(method) = current.declaring_method_in(outer) {
            scopes.extend(method.binary_signature.as_deref());
        }
        scopes.extend(outer.signature.as_deref());
        current = outer;
    }
    let mut vars = Bindings::default();
    for sig in scopes.into_iter().rev() {
        if let Some(parameters) =
            crate::signature::scoped_parameters(sig, &|name| vars.get(name).cloned())
        {
            vars.extend(parameters);
        }
    }
    Some(vars)
}

/// Adds enclosing variables needed by signatures in a local scope,
/// preserving any bindings already supplied by the receiver.
pub(crate) fn bind_local_scope<'a>(class: &'a Class, vars: &mut Bindings<'a>) {
    let Some(sites) = &class.hierarchy_sites else {
        return;
    };
    for (name, ty) in &sites.enclosing_variables {
        vars.entry(name).or_insert_with(|| ty.clone());
    }
}

pub(crate) fn receiver_bindings<'a>(
    classes: &'a Classes<'_>,
    owner: &'a Class,
    receiver: Option<&Type>,
) -> Option<Bindings<'a>> {
    let mut vars = match receiver {
        Some(r) => bindings(classes, owner, &as_super(classes, r, &owner.name).ok()??).ok(),
        None => Some(Bindings::default()),
    }?;
    let mut scope = owner;
    while scope.hierarchy_sites.is_some() {
        if scope.local.is_some() || scope.anonymous.is_some() {
            for (name, ty) in lexical_parameters(classes, scope)? {
                vars.entry(name).or_insert(ty);
            }
            break;
        }
        let Some(outer) = scope.enclosing.as_deref() else {
            break;
        };
        scope = classes.find(outer).ok()??;
    }
    Some(vars)
}

pub(crate) fn hidden_parameters(owner: &Class, method: &Method) -> usize {
    if owner.flags & ENUM != 0 && method.name == "<init>" {
        2
    } else {
        0
    }
}

impl Anonymous {
    pub(crate) fn attributed_parent(&self) -> Option<Type> {
        self.probed_parent
            .borrow()
            .as_ref()
            .or_else(|| self.generic_parent.get())
            .cloned()
    }
}
