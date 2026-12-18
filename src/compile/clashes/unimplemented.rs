//! javac's `Types.firstUnimplementedAbstract` for `checkAllDefined`.
use super::*;
use std::cell::RefCell;
use std::rc::Rc;

type Symbol<'a> = (&'a Class, &'a Method);

struct Finder<'a, 'l> {
    classes: &'a Classes<'l>,
    origin: &'a Class,
    site: Type,
    /// Adapted signatures by method, with the sites they were adapted to.
    adapted: RefCell<HashMap<*const Method, Vec<(Type, Option<Rc<Signature>>)>>>,
}

fn package(name: &str) -> &str {
    name.rsplit_once('/').map_or("", |p| p.0)
}

fn interface(c: &Class) -> bool {
    c.flags & INTERFACE != 0
}

fn same(a: Symbol<'_>, b: Symbol<'_>) -> bool {
    std::ptr::eq(a.1, b.1)
}

/// The first abstract method of `origin` without an implementation, as javac's `checkAllDefined`
/// reports it.
pub(in crate::compile) fn first_unimplemented_abstract(
    classes: &Classes<'_>,
    origin: &Class,
    raw: bool,
) -> Option<String> {
    let finder = Finder {
        classes,
        origin,
        site: types::instance_type(classes, origin).ok()?,
        adapted: Default::default(),
    };
    let (owner, method) = finder.first(origin, 0)?;
    Some(missing_method(classes, origin, owner, method, raw))
}

/// The negation of javac's `Resolve.notOverriddenIn`: `method` has an implementation in `origin`
/// that hides it from lookup.
pub(in crate::compile) fn overridden_in(
    classes: &Classes<'_>,
    receiver: Option<&Type>,
    origin: &Class,
    owner: &Class,
    method: &Method,
) -> bool {
    if method.flags & STATIC != 0 || method.name.starts_with('<') {
        return false;
    }
    let Ok(site) = types::instance_type(classes, origin) else {
        return false;
    };
    let finder = Finder {
        classes,
        origin,
        site,
        adapted: Default::default(),
    };
    let sym = (owner, method);
    let Some(implementation) = finder.implementation(sym) else {
        return false;
    };
    !same(implementation, sym)
        && implementation.0.name != owner.name
        && !(interface(owner) && implementation.0.name == "java/lang/Object")
        && finder
            .signatures(receiver.unwrap_or(&finder.site), implementation, sym)
            .is_some_and(|(a, b)| a.subsignature(&b))
}

/// javac's `checkOverrideClashes` for the instance method `sym` declared in `origin`. `clashed`
/// holds the methods of `origin` that already reported a clash.
pub(in crate::compile) fn override_clash(
    classes: &Classes<'_>,
    origin: &Class,
    receiver: &Type,
    sym: &Method,
    clashed: &[*const Method],
    raw: bool,
) -> Option<String> {
    OverrideClashes::new(classes, origin, receiver).check(sym, clashed, raw)
}

/// `override_clash` for several methods of one class, sharing members and signatures.
pub(in crate::compile) struct OverrideClashes<'a, 'l> {
    finder: Finder<'a, 'l>,
    by_name: HashMap<&'a str, Vec<Symbol<'a>>>,
}

impl<'a, 'l> OverrideClashes<'a, 'l> {
    pub(in crate::compile) fn new(
        classes: &'a Classes<'l>,
        origin: &'a Class,
        receiver: &Type,
    ) -> Self {
        let finder = Finder {
            classes,
            origin,
            site: receiver.clone(),
            adapted: Default::default(),
        };
        let mut by_name: HashMap<&'a str, Vec<Symbol<'a>>> = HashMap::default();
        for (owner, m) in finder.members() {
            if m.flags & SYNTHETIC == 0 && finder.inherited_in((owner, m), origin) {
                by_name.entry(m.name.as_str()).or_default().push((owner, m));
            }
        }
        Self { finder, by_name }
    }

    pub(in crate::compile) fn check(
        &self,
        sym: &'a Method,
        clashed: &[*const Method],
        raw: bool,
    ) -> Option<String> {
        if sym.name.starts_with('<') {
            return None;
        }
        let finder = &self.finder;
        let (classes, origin, receiver) = (finder.classes, finder.origin, &finder.site);
        let mut members = self.by_name.get(sym.name.as_str())?.clone();
        members.retain(|&(owner, m)| {
            !(std::ptr::eq(owner, origin)
                && (clashed.contains(&std::ptr::from_ref(m))
                    || classes.duplicate_method(owner, m).is_some()))
        });
        let this = (origin, sym);
        let mut own = None;
        for &m1 in &members {
            if !finder.overrides_with(this, m1, false) {
                continue;
            }
            for &m2 in &members {
                if same(m1, m2) || !m2.1.same_erased_parameters(m1.1) {
                    continue;
                }
                let Some(own) = own.get_or_insert_with(|| finder.adapt(receiver, this)) else {
                    return None;
                };
                let Some(other) = finder.adapt(receiver, m2) else {
                    continue;
                };
                if !own.subsignature(&other) {
                    let direct = same(m1, this);
                    return Some(clash(
                        classes,
                        receiver,
                        &Member::new(m1.0, m1.1),
                        &Member::new(m2.0, m2.1),
                        (!direct).then_some(origin),
                        raw,
                    ));
                }
            }
        }
        None
    }
}

/// The name clash javac's `checkCompatibleSupertypes` reports for `origin`, if its first
/// incompatibility is one.
pub(super) fn supertype_clash(
    classes: &Classes<'_>,
    origin: &Class,
    receiver: &Type,
    raw: bool,
) -> Option<String> {
    match first_supertype_incompatibility(classes, origin, receiver)? {
        Incompatibility::Clash(s1, s2) => Some(clash(
            classes,
            receiver,
            &Member::new(s1.0, s1.1),
            &Member::new(s2.0, s2.1),
            None,
            raw,
        )),
        Incompatibility::Return => None,
    }
}

/// Whether javac's `checkCompatibleSupertypes` finds incompatible return types first.
pub(super) fn supertype_return_conflict(
    classes: &Classes<'_>,
    origin: &Class,
    receiver: &Type,
) -> bool {
    matches!(
        first_supertype_incompatibility(classes, origin, receiver),
        Some(Incompatibility::Return)
    )
}

fn first_supertype_incompatibility<'a>(
    classes: &'a Classes<'_>,
    origin: &'a Class,
    receiver: &Type,
) -> Option<Incompatibility<'a>> {
    let finder = Finder {
        classes,
        origin,
        site: receiver.clone(),
        adapted: Default::default(),
    };
    let mut supertypes: Vec<&Class> = origin
        .interfaces
        .iter()
        .filter_map(|i| finder.find(i))
        .collect();
    if let Some(parent) = origin.parent.as_deref().and_then(|p| finder.find(p))
        && parent.flags & ABSTRACT != 0
    {
        supertypes.insert(0, parent);
    }
    let generic = |c: &Class| c.signature.as_deref().is_some_and(|s| s.starts_with('<'));
    for (i, &l) in supertypes.iter().enumerate() {
        let pairs = generic(l)
            .then_some((l, l))
            .into_iter()
            .chain(supertypes[..i].iter().map(|&m| (l, m)));
        for (t1, t2) in pairs {
            if let Some(found) = finder.first_incompatibility(t1, t2) {
                return Some(found);
            }
        }
    }
    None
}

enum Incompatibility<'a> {
    Clash(Symbol<'a>, Symbol<'a>),
    Return,
}

impl<'a> Finder<'a, '_> {
    fn type_closure(&self, c: &'a Class, skip: &[&'a Class], out: &mut Vec<&'a Class>) {
        if out.len() > 256 || skip.iter().chain(out.iter()).any(|o| o.name == c.name) {
            return;
        }
        out.push(c);
        if let Some(parent) = c.parent.as_deref().and_then(|p| self.find(p)) {
            self.type_closure(parent, skip, out);
        }
        for i in c.interfaces.iter().filter_map(|i| self.find(i)) {
            self.type_closure(i, skip, out);
        }
    }

    fn first_incompatibility(&self, t1: &'a Class, t2: &'a Class) -> Option<Incompatibility<'a>> {
        let mut first = vec![];
        self.type_closure(t1, &[], &mut first);
        let second = if std::ptr::eq(t1, t2) {
            first.clone()
        } else {
            let mut second = vec![];
            self.type_closure(t2, &first, &mut second);
            second
        };
        for &t3 in &first {
            for &t4 in &second {
                if let Some(found) = self.first_direct_incompatibility(t3, t4) {
                    return Some(found);
                }
            }
        }
        None
    }

    fn clash_member(&self, s: Symbol<'a>) -> bool {
        s.1.flags & SYNTHETIC == 0
            && !s.1.name.starts_with('<')
            && self.inherited_in(s, self.origin)
    }

    fn first_direct_incompatibility(
        &self,
        t1: &'a Class,
        t2: &'a Class,
    ) -> Option<Incompatibility<'a>> {
        let classes = self.classes;
        for m1 in t1.methods.iter().rev() {
            let s1 = (t1, m1);
            if !self.clash_member(s1) {
                continue;
            }
            if self
                .implementation_with(s1, false)
                .is_some_and(|(_, m)| m.flags & ABSTRACT == 0)
            {
                continue;
            }
            for m2 in t2.methods.iter().rev().filter(|m| m.name == m1.name) {
                let s2 = (t2, m2);
                if same(s1, s2) || !self.clash_member(s2) {
                    continue;
                }
                let Some((a, b)) = self.signatures(&self.site, s1, s2) else {
                    continue;
                };
                if a.subsignature(&b) || b.subsignature(&a) {
                    let compatible = types::same_type(&a.result, &b.result)
                        || a.result.reference()
                            && b.result.reference()
                            && (types::return_substitutable(classes, &a.result, &b.result).unwrap_or(false)
                                || types::return_substitutable(classes, &b.result, &a.result).unwrap_or(false))
                        || self.common_overrider(s1, s2, false);
                    if !compatible {
                        return Some(Incompatibility::Return);
                    }
                } else if m1.same_erased_parameters(m2) && !self.common_overrider(s1, s2, true) {
                    return Some(Incompatibility::Clash(s1, s2));
                }
            }
        }
        None
    }

    /// `checkCommonOverriderIn`.
    fn common_overrider(&self, s1: Symbol<'a>, s2: Symbol<'a>, _clash: bool) -> bool {
        let mut types = vec![];
        self.type_closure(self.origin, &[], &mut types);
        let Some((st1, st2)) = self.signatures(&self.site, s1, s2) else {
            return false;
        };
        let equivalent = |a: &Signature, b: &Signature| a.subsignature(b) || b.subsignature(a);
        types.iter().any(|&t| {
            t.methods.iter().any(|m3| {
                let s3 = (t, m3);
                if m3.name != s1.1.name
                    || same(s3, s1)
                    || same(s3, s2)
                    || m3.flags & (BRIDGE | SYNTHETIC) != 0
                {
                    return false;
                }
                let Some(st3) = Member::new(t, m3).adapt(self.classes, &self.site, "M") else {
                    return false;
                };
                equivalent(&st3, &st1)
                    && equivalent(&st3, &st2)
                    && returns::can_return(self.classes, &st3, &st1)
                    && returns::can_return(self.classes, &st3, &st2)
            })
        })
    }

    fn implementation_with(&self, abs: Symbol<'a>, check_result: bool) -> Option<Symbol<'a>> {
        for c in self.superclasses(self.origin) {
            let mut best = None;
            for m in c.methods.iter().rev() {
                if m.name != abs.1.name || m.flags & SYNTHETIC != 0 {
                    continue;
                }
                if self.overrides_with((c, m), abs, check_result) {
                    best = Some((c, m));
                    if m.flags & ABSTRACT == 0 {
                        break;
                    }
                }
            }
            if best.is_some() {
                return best;
            }
        }
        None
    }
}

impl<'a> Finder<'a, '_> {
    fn find(&self, name: &str) -> Option<&'a Class> {
        self.classes.find(name).ok().flatten()
    }

    fn first(&self, c: &'a Class, depth: usize) -> Option<Symbol<'a>> {
        if depth > 64
            || !std::ptr::eq(c, self.origin)
                && c.flags & (ABSTRACT | INTERFACE) == 0
                && !c
                    .hierarchy_sites
                    .as_ref()
                    .is_some_and(|s| s.implicit_enum_abstract.get())
        {
            return None;
        }
        for m in c.methods.iter().rev() {
            if m.flags & (ABSTRACT | PRIVATE) != ABSTRACT || m.name.starts_with('<') {
                continue;
            }
            let abs = (c, m);
            let mut implementation = self.implementation(abs);
            if implementation.is_none_or(|i| same(i, abs))
                && let Some(provider) = self.interface_candidates(abs).first().copied()
                && self.overrides(provider, abs)
            {
                implementation = Some(provider);
            }
            if implementation.is_none_or(|i| same(i, abs)) {
                return Some(abs);
            }
        }
        if let Some(parent) = c.parent.as_deref().and_then(|p| self.find(p))
            && let Some(found) = self.first(parent, depth + 1)
        {
            return Some(found);
        }
        c.interfaces
            .iter()
            .filter_map(|i| self.find(i))
            .find_map(|i| self.first(i, depth + 1))
    }

    fn superclasses(&self, c: &'a Class) -> impl Iterator<Item = &'a Class> + '_ {
        std::iter::successors(Some(c), |c| c.parent.as_deref().and_then(|p| self.find(p))).take(64)
    }

    /// `Types.implementation`: the first overriding method along the superclass chain.
    fn implementation(&self, abs: Symbol<'a>) -> Option<Symbol<'a>> {
        for c in self.superclasses(self.origin) {
            let mut best = None;
            for m in c.methods.iter().rev() {
                if m.name != abs.1.name || m.flags & SYNTHETIC != 0 {
                    continue;
                }
                if self.overrides((c, m), abs) {
                    best = Some((c, m));
                    if m.flags & ABSTRACT == 0 {
                        break;
                    }
                }
            }
            if best.is_some() {
                return best;
            }
        }
        None
    }

    /// `MethodSymbol.isOverridableIn`.
    fn overridable_in(&self, (owner, m): Symbol<'_>, origin: &Class) -> bool {
        if m.flags & PRIVATE != 0 {
            false
        } else if m.flags & PUBLIC != 0 {
            !interface(owner) || m.flags & STATIC == 0
        } else if m.flags & PROTECTED != 0 {
            !interface(origin)
        } else {
            package(&owner.name) == package(&origin.name) && !interface(origin)
        }
    }

    /// `Symbol.isInheritedIn` for methods.
    fn inherited_in(&self, (owner, m): Symbol<'a>, clazz: &'a Class) -> bool {
        if m.flags & PUBLIC != 0 {
            return !interface(owner) || owner.name == clazz.name || m.flags & STATIC == 0;
        }
        if m.flags & PRIVATE != 0 {
            return owner.name == clazz.name;
        }
        if m.flags & PROTECTED != 0 {
            return !interface(clazz);
        }
        let pkg = package(&owner.name);
        for sup in self.superclasses(clazz) {
            if sup.name == owner.name {
                break;
            }
            if package(&sup.name) != pkg {
                return false;
            }
        }
        !interface(clazz)
    }

    fn member_of(&self, sym: Symbol<'a>, clazz: &'a Class) -> bool {
        sym.0.name == clazz.name
            || self
                .classes
                .is_subtype(&clazz.name, &sym.0.name)
                .unwrap_or(false)
                && self.inherited_in(sym, clazz)
    }

    fn signatures(
        &self,
        site: &Type,
        a: Symbol<'_>,
        b: Symbol<'_>,
    ) -> Option<(Rc<Signature>, Rc<Signature>)> {
        Some((self.adapt(site, a)?, self.adapt(site, b)?))
    }

    fn adapt(&self, site: &Type, (owner, m): Symbol<'_>) -> Option<Rc<Signature>> {
        let key = std::ptr::from_ref(m);
        if let Some(known) = self.adapted.borrow().get(&key)
            && let Some((_, known)) = known.iter().find(|(s, _)| s == site)
        {
            return known.clone();
        }
        let adapted = crate::types::shared_signature(self.classes, owner, m, site);
        self.adapted
            .borrow_mut()
            .entry(key)
            .or_default()
            .push((site.clone(), adapted.clone()));
        adapted
    }

    /// `MethodSymbol.overrides` with `requireConcreteIfInherited`.
    fn overrides(&self, this: Symbol<'a>, other: Symbol<'a>) -> bool {
        self.overrides_with(this, other, true)
    }

    fn overrides_with(&self, this: Symbol<'a>, other: Symbol<'a>, check_result: bool) -> bool {
        if same(this, other) {
            return true;
        }
        if this.1.name.starts_with('<') {
            return false;
        }
        // An adapted signature keeps the declared parameters, and a subsignature has as many.
        let arity = |(owner, m): Symbol<'_>| {
            m.params
                .get(types::hidden_parameters(owner, m)..)
                .map(<[_]>::len)
        };
        if arity(this).is_none() || arity(this) != arity(other) {
            return false;
        }
        let classes = self.classes;
        if self.overridable_in(other, this.0)
            && classes
                .is_subtype(&this.0.name, &other.0.name)
                .unwrap_or(false)
            && let Ok(site) = types::instance_type(classes, this.0)
            && let Some((mt, ot)) = self.signatures(&site, this, other)
            && mt.subsignature(&ot)
            && (!check_result || returns::can_return(classes, &mt, &ot))
        {
            return true;
        }
        // javac flags default methods ABSTRACT too.
        let default =
            |(owner, m): Symbol<'_>| interface(owner) && m.flags & (STATIC | PRIVATE) == 0;
        if this.1.flags & ABSTRACT != 0
            || default(this)
            || other.1.flags & ABSTRACT == 0 && !default(other)
            || !self.overridable_in(other, self.origin)
            || !self.member_of(this, self.origin)
        {
            return false;
        }
        self.signatures(&self.site, this, other)
            .is_some_and(|(mt, ot)| {
                mt.subsignature(&ot)
                    && (!check_result
                        || (returns::can_return(classes, &mt, &ot)
                            && !(other.1.generic()
                                && !this.1.generic()
                                && matches!(ot.result, Type::Variable(..)))))
            })
    }

    /// Members in `Types.membersClosure` order.
    fn members(&self) -> Vec<Symbol<'a>> {
        types::members_closure(self.classes, self.origin)
            .into_iter()
            .flat_map(|c| c.methods.iter().rev().map(move |m| (c, m)))
            .collect()
    }

    /// `Types.interfaceCandidates`.
    fn interface_candidates(&self, abs: Symbol<'a>) -> Vec<Symbol<'a>> {
        let members = self.members();
        let mut candidates: Vec<Symbol<'a>> = vec![];
        for s in members {
            if s.1.name != abs.1.name
                || s.1.flags & SYNTHETIC != 0
                || !self.inherited_in(s, self.origin)
                || !self
                    .signatures(&self.site, s, abs)
                    .is_some_and(|(a, b)| a.subsignature(&b) || b.subsignature(&a))
            {
                continue;
            }
            if !interface(self.origin) && !interface(s.0) {
                return vec![s];
            }
            if !candidates.iter().any(|c| same(*c, s)) {
                candidates.insert(0, s);
            }
        }
        let classes = self.classes;
        candidates
            .iter()
            .copied()
            .filter(|m1| {
                !candidates.iter().any(|m2| {
                    m2.0.name != m1.0.name
                        && classes.is_subtype(&m2.0.name, &m1.0.name).unwrap_or(false)
                })
            })
            .collect()
    }
}
