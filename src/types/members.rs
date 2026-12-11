use super::*;
use std::cell::{OnceCell, RefCell};

thread_local! {
    /// Receivers projected to an owner while a cache is active, by owner address.
    static PROJECTED: RefCell<Option<crate::hash::HashMap<usize, Vec<(Type, Result<Option<Type>>)>>>> =
        const { RefCell::new(None) };
}

/// Caches the projection of receivers to owners until dropped. The owners must outlive
/// it.
pub(crate) struct ProjectionCache(bool);

impl ProjectionCache {
    pub(crate) fn new() -> Self {
        Self(PROJECTED.with_borrow_mut(|cache| {
            cache.is_none() && cache.replace(Default::default()).is_none()
        }))
    }
}

impl Drop for ProjectionCache {
    fn drop(&mut self) {
        if self.0 {
            PROJECTED.with_borrow_mut(|cache| *cache = None);
        }
    }
}

fn projected(classes: &Classes<'_>, receiver: &Type, owner: &Class) -> Option<Type> {
    projected_super(classes, receiver, owner).ok().flatten()
}

/// `as_super` of `receiver` to `owner`, cached while a `ProjectionCache` is active.
pub(crate) fn projected_super(
    classes: &Classes<'_>,
    receiver: &Type,
    owner: &Class,
) -> Result<Option<Type>> {
    let key = std::ptr::from_ref(owner) as usize;
    let known = PROJECTED.with_borrow(|cache| {
        let list = cache.as_ref()?.get(&key)?;
        let (_, projected) = list
            .iter()
            .find(|(r, _)| r == receiver && r.same_links(receiver))?;
        Some(projected.clone())
    });
    if let Some(known) = known {
        return known;
    }
    let projected = as_super(classes, receiver, &owner.name);
    if receiver.same_links(receiver) {
        PROJECTED.with_borrow_mut(|cache| {
            if let Some(cache) = cache {
                cache
                    .entry(key)
                    .or_default()
                    .push((receiver.clone(), projected.clone()));
            }
        });
    }
    projected
}

/// A field's declared type with its type annotations. javac prints those only for source fields.
pub(crate) fn declared_field_type<'f>(
    classes: &Classes<'_>,
    field: &'f Field,
) -> std::borrow::Cow<'f, Type> {
    if field.offset.is_none() || field.annotations.is_empty() {
        return std::borrow::Cow::Borrowed(&field.ty);
    }
    std::borrow::Cow::Owned(crate::annotation::annotate_type(
        classes,
        &field.ty,
        &field.annotations,
        true,
    ))
}

pub(crate) fn field_type(
    classes: &Classes<'_>,
    owner: &Class,
    receiver: &Type,
    field: &Field,
) -> Result<(Type, bool)> {
    let declared = declared_field_type(classes, field);
    if field.flags & STATIC == 0
        && (owner.outer_instance().is_some()
            || owner.signature.as_ref().is_some_and(|s| s.starts_with('<')))
    {
        let signature = field
            .binary_signature
            .clone()
            .map_or_else(|| field.ty.signature(), String::from);
        if signature != field.ty.descriptor() {
            match as_super(classes, receiver, &owner.name)? {
                Some(actual @ (Type::Parameterized(..) | Type::Member(..))) => {
                    let vars = bindings(classes, owner, &actual)?;
                    if let Some(ty) =
                        source_instantiation(classes, || Some(&actual), &declared, &vars)
                            .or_else(|| ty(&mut signature.as_str(), &vars))
                    {
                        return Ok((ty, false));
                    }
                }
                Some(actual @ Type::Object(_))
                    if has_erased_supertypes(classes, owner, &actual)? =>
                {
                    return Ok((field.ty.erased(), true));
                }
                _ => (),
            }
        }
    }
    Ok((declared.into_owned(), false))
}

pub(crate) struct Signature {
    pub(crate) throws: Vec<Type>,
    pub(crate) result: Type,
    pub(crate) params: Vec<Type>,
    /// `params` with wildcards bounded by their formal's bound made unbounded.
    pub(crate) keys: Vec<Type>,
    pub(crate) bounds: Vec<Vec<Type>>,
    pub(crate) names: Vec<String>,
}

impl Signature {
    pub(crate) fn same(&self, other: &Self) -> bool {
        same_types(&self.keys, &other.keys) && self.same_bounds(other)
    }
    pub(crate) fn same_bounds(&self, other: &Self) -> bool {
        self.bounds.len() == other.bounds.len()
            && self
                .bounds
                .iter()
                .zip(&other.bounds)
                .all(|(a, b)| same_bounds(a, b))
    }
    pub(crate) fn subsignature(&self, other: &Self) -> bool {
        self.same(other)
            || self.bounds.is_empty()
                && self.params.len() == other.params.len()
                && self
                    .params
                    .iter()
                    .zip(&other.params)
                    .all(|(a, b)| same_type(a, &b.erased()))
    }
}

pub(crate) struct Member<'a> {
    pub(crate) owner: &'a Class,
    pub(crate) method: &'a Method,
    pub(crate) signature: OnceCell<Option<Signature>>,
}

/// `Member::signature` of `method` in `owner` as seen from `site`, shared across checks when
/// the classes involved stay in place.
pub(crate) fn shared_signature(
    classes: &Classes<'_>,
    owner: &Class,
    method: &Method,
    site: &Type,
) -> Option<std::rc::Rc<Signature>> {
    let adapt = || {
        Member::new(owner, method)
            .adapt(classes, site, "M")
            .map(std::rc::Rc::new)
    };
    if !classes.classes_settled() || !lasting_name(&owner.name) || !lasting_site(site) {
        return adapt();
    }
    let key = (
        std::ptr::from_ref(owner) as usize,
        std::ptr::from_ref(method) as usize,
        site.clone(),
    );
    if let Some(signature) = classes.adapted_signatures.borrow().get(&key) {
        return signature.clone();
    }
    let signature = adapt();
    classes
        .adapted_signatures
        .borrow_mut()
        .insert(key, signature.clone());
    signature
}

/// Local and anonymous classes (`$` followed by a digit) can be recreated during attribution.
fn lasting_name(name: &str) -> bool {
    !name
        .split('$')
        .skip(1)
        .any(|part| part.starts_with(|c: char| c.is_ascii_digit()))
}

fn lasting_site(ty: &Type) -> bool {
    match ty {
        Type::Object(name) => lasting_name(name),
        Type::Parameterized(name, args) => lasting_name(name) && args.iter().all(lasting_site),
        Type::Member(outer, inner) => lasting_site(outer) && lasting_site(inner),
        Type::Array(t, _) | Type::Extends(t) | Type::Super(t) => lasting_site(t),
        Type::Variable(..) | Type::Wildcard => true,
        Type::Inference(_)
        | Type::Capture(_)
        | Type::Intersection(_)
        | Type::Error(_)
        | Type::None
        | Type::Null => false,
        _ => true,
    }
}

impl<'a> Member<'a> {
    pub(crate) fn new(owner: &'a Class, method: &'a Method) -> Self {
        Self {
            owner,
            method,
            signature: OnceCell::new(),
        }
    }

    pub(crate) fn signature(&self, classes: &Classes<'_>, receiver: &Type) -> Option<&Signature> {
        self.signature
            .get_or_init(|| self.adapt(classes, receiver, "M"))
            .as_ref()
    }

    pub(crate) fn adapt(
        &self,
        classes: &Classes<'_>,
        receiver: &Type,
        variable_prefix: &str,
    ) -> Option<Signature> {
        let declared_params = self
            .method
            .params
            .get(hidden_parameters(self.owner, self.method)..)?;
        let exceptions = || {
            self.method
                .exceptions
                .iter()
                .cloned()
                .map(|name| Type::Object(name.into()))
                .collect()
        };
        let plain = |erase: bool| {
            let params: Vec<Type> = declared_params
                .iter()
                .map(|(_, t)| if erase { t.erased() } else { t.clone() })
                .collect();
            Signature {
                throws: exceptions(),
                result: if erase {
                    self.method.ret.erased()
                } else {
                    self.method.ret.clone()
                },
                keys: params.clone(),
                params,
                bounds: vec![],
                names: vec![],
            }
        };
        let Some(sig) = self.method.binary_signature.as_deref() else {
            return Some(plain(false));
        };
        let projected = projected(classes, receiver, self.owner)?;
        if self.method.flags & STATIC == 0
            && self
                .owner
                .signature
                .as_deref()
                .is_some_and(|s| s.starts_with('<'))
            && matches!(projected, Type::Object(_))
        {
            return Some(plain(true));
        }
        let mut vars = bindings(classes, self.owner, &projected).ok()?;
        if self.owner.enclosing.is_some() && self.owner.hierarchy_sites.is_some() {
            for (name, t) in lexical_parameters(classes, self.owner)? {
                vars.entry(name).or_insert(t);
            }
        }
        let (parameters, rest) = formals(sig).unwrap_or_else(|| (vec![], sig));
        let mut names = vec![];
        for (name, _) in &parameters {
            vars.remove(name);
        }
        let declared =
            crate::signature::resolve_parameters(&parameters, vars.clone(), "", &|_| None)?;
        for (i, (name, _)) in parameters.iter().enumerate() {
            names.push((*name).into());
            vars.insert(
                name,
                Type::Variable(
                    format!("#{variable_prefix}{i}#").into(),
                    declared.get(name)?.erased().into(),
                ),
            );
        }
        let mut bounds = vec![];
        let scoped = ScopedBounds::from_site(self.owner, self.method, || Some(projected));
        for (name, list) in &parameters {
            bounds.push(scoped.resolve(classes, name, list, &vars)?);
        }
        for ((name, _), limits) in parameters.iter().zip(&bounds) {
            if let Some(Type::Variable(_, bound)) = vars.get_mut(*name) {
                **bound = Type::from_bounds(limits.clone());
            }
        }
        let mut rest = rest.strip_prefix('(')?;
        let mut params = vec![];
        while !rest.starts_with(')') {
            params.push(ty(&mut rest, &vars)?);
        }
        if params.len() != declared_params.len() {
            return None;
        }
        let mut rest = &rest[1..];
        let result = ty(&mut rest, &vars)?;
        let throws = if rest.starts_with('^') {
            let mut types = vec![];
            while let Some(next) = rest.strip_prefix('^') {
                rest = next;
                types.push(ty(&mut rest, &vars)?);
            }
            types
        } else {
            exceptions()
        };
        Some(Signature {
            throws,
            result,
            keys: params
                .iter()
                .map(|t| unbounded_wildcards(classes, t))
                .collect(),
            params,
            bounds,
            names,
        })
    }
}

pub(crate) fn declared_subsignature(
    classes: &Classes<'_>,
    class: &Class,
    method: &Method,
    owner: &Class,
    inherited: &Method,
) -> bool {
    let Ok(site) = instance_type(classes, class) else {
        return false;
    };
    Member::new(class, method)
        .signature(classes, &site)
        .zip(Member::new(owner, inherited).signature(classes, &site))
        .is_some_and(|(a, b)| a.subsignature(b))
}
