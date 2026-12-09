//! javac's `Types.firstUnimplementedAbstract` for `checkAllDefined`.
use super::*;

type Symbol<'a> = (&'a Class, &'a Method);

struct Finder<'a, 'l> {
    classes: &'a Classes<'l>,
    origin: &'a Class,
    site: Type,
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
        site: generics::instance_type(classes, origin).ok()?,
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
    let Ok(site) = generics::instance_type(classes, origin) else {
        return false;
    };
    let finder = Finder {
        classes,
        origin,
        site,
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

    fn signatures(&self, site: &Type, a: Symbol<'_>, b: Symbol<'_>) -> Option<(Signature, Signature)> {
        let a = Member::new(a.0, a.1).adapt(self.classes, site, "M")?;
        let b = Member::new(b.0, b.1).adapt(self.classes, site, "M")?;
        Some((a, b))
    }

    /// `MethodSymbol.overrides` with `checkResult` and `requireConcreteIfInherited`.
    fn overrides(&self, this: Symbol<'a>, other: Symbol<'a>) -> bool {
        if same(this, other) {
            return true;
        }
        if this.1.name.starts_with('<') {
            return false;
        }
        let classes = self.classes;
        if self.overridable_in(other, this.0)
            && classes.is_subtype(&this.0.name, &other.0.name).unwrap_or(false)
            && let Ok(site) = generics::instance_type(classes, this.0)
            && let Some((mt, ot)) = self.signatures(&site, this, other)
            && mt.subsignature(&ot)
            && returns::can_return(classes, &mt, &ot)
        {
            return true;
        }
        // javac flags default methods ABSTRACT too.
        let default = |(owner, m): Symbol<'_>| interface(owner) && m.flags & (STATIC | PRIVATE) == 0;
        if this.1.flags & ABSTRACT != 0
            || default(this)
            || other.1.flags & ABSTRACT == 0 && !default(other)
            || !self.overridable_in(other, self.origin)
            || !self.member_of(this, self.origin)
        {
            return false;
        }
        self.signatures(&self.site, this, other)
            .is_some_and(|(mt, ot)| mt.subsignature(&ot) && returns::can_return(classes, &mt, &ot))
    }

    /// `Types.membersClosure` order: own members, the superclass closure, then the interfaces'
    /// closures from last to first.
    fn closure(&self, c: &'a Class, active: &mut Vec<String>, out: &mut Vec<Symbol<'a>>) {
        if active.contains(&c.name) || active.len() > 64 {
            return;
        }
        active.push(c.name.clone());
        out.extend(c.methods.iter().rev().map(|m| (c, m)));
        if let Some(parent) = c.parent.as_deref().and_then(|p| self.find(p)) {
            self.closure(parent, active, out);
        } else if interface(c)
            && let Some(object) = self.find("java/lang/Object")
        {
            self.closure(object, active, out);
        }
        for i in c.interfaces.iter().rev().filter_map(|i| self.find(i)) {
            self.closure(i, active, out);
        }
        active.pop();
    }

    /// `Types.interfaceCandidates`.
    fn interface_candidates(&self, abs: Symbol<'a>) -> Vec<Symbol<'a>> {
        let mut members = vec![];
        self.closure(self.origin, &mut vec![], &mut members);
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
