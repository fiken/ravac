pub(crate) mod overloads;
mod overrides;
pub(super) use overrides::incompatible_throws;
mod returns;
mod unimplemented;
use super::*;
use crate::classpath::DuplicateMethod;
use crate::diagnostics::print_types;
use crate::signature::{formals, ty};
use overrides::declared_problem;
use returns::Inheritance;
pub(super) use returns::{class_label, missing_method};
use std::cell::OnceCell;
pub(super) use unimplemented::{first_unimplemented_abstract, overridden_in, override_clash};

struct Signature {
    throws: Vec<Type>,
    result: Type,
    params: Vec<Type>,
    /// `params` with wildcards bounded by their formal's bound made unbounded.
    keys: Vec<Type>,
    bounds: Vec<Vec<Type>>,
    names: Vec<String>,
}

impl Signature {
    fn same(&self, other: &Self) -> bool {
        same_types(&self.keys, &other.keys) && self.same_bounds(other)
    }
    fn same_bounds(&self, other: &Self) -> bool {
        self.bounds.len() == other.bounds.len()
            && self
                .bounds
                .iter()
                .zip(&other.bounds)
                .all(|(a, b)| same_bounds(a, b))
    }
    fn subsignature(&self, other: &Self) -> bool {
        self.same(other)
            || self.bounds.is_empty()
                && self.params.len() == other.params.len()
                && self
                    .params
                    .iter()
                    .zip(&other.params)
                    .all(|(a, b)| same_type(a, &b.erased()))
    }
    fn params_text(&self, classes: &Classes<'_>) -> String {
        self.types_text(classes, &self.params)
    }
    fn types_text(&self, classes: &Classes<'_>, types: &[Type]) -> String {
        self.restore_names(print_types(classes, types))
    }
    fn restore_names(&self, mut text: String) -> String {
        for (i, name) in self.names.iter().enumerate() {
            text = text.replace(&format!("#M{i}#"), name);
        }
        text
    }
    fn display(&self, member: &Member<'_>, classes: &Classes<'_>) -> String {
        self.display_params(member, classes, self.params_text(classes))
    }
    fn display_params(
        &self,
        member: &Member<'_>,
        classes: &Classes<'_>,
        mut params: String,
    ) -> String {
        let prefix = if self.names.is_empty() {
            String::new()
        } else {
            format!("<{}>", self.names.join(","))
        };
        if member.method.flags & VARARGS != 0 && params.ends_with("[]") {
            params.truncate(params.len() - 2);
            params.push_str("...");
        }
        format!("{prefix}{}({params})", member.name(classes))
    }
}

/// javac's `containsTypeEquivalent`: `? extends B` and `?` are the same argument when the
/// formal's bound is a subtype of B.
fn unbounded_wildcards(classes: &Classes<'_>, t: &Type) -> Type {
    match t {
        Type::Parameterized(name, args) => {
            let formals = classes
                .get(name)
                .ok()
                .and_then(|class| class.signature.as_deref())
                .and_then(formals)
                .map(|(parameters, _)| parameters)
                .unwrap_or_default();
            // The formals in a bound stand for any type, so a wildcard covers them.
            let wildcards: crate::signature::Bindings<'_> = formals
                .iter()
                .map(|(name, _)| (*name, Type::Wildcard))
                .collect();
            let args = args
                .iter()
                .enumerate()
                .map(|(i, arg)| match arg {
                    Type::Extends(bound)
                        if formals.get(i).is_some_and(|(_, bounds)| {
                            bounds.iter().any(|sig| {
                                ty(&mut &**sig, &wildcards).is_some_and(|declared| {
                                    cast_assignable(classes, &declared, bound).unwrap_or(false)
                                })
                            })
                        }) =>
                    {
                        Type::Wildcard
                    }
                    other => unbounded_wildcards(classes, other),
                })
                .collect();
            Type::Parameterized(name.clone(), args)
        }
        Type::Array(item) => Type::Array(unbounded_wildcards(classes, item).into()),
        Type::Extends(bound) => Type::Extends(unbounded_wildcards(classes, bound).into()),
        Type::Super(bound) => Type::Super(unbounded_wildcards(classes, bound).into()),
        Type::Member(outer, inner) => Type::Member(
            unbounded_wildcards(classes, outer).into(),
            unbounded_wildcards(classes, inner).into(),
        ),
        other => other.clone(),
    }
}

pub(super) fn same_types(a: &[Type], b: &[Type]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same_type(a, b))
}

fn same_bounds(a: &[Type], b: &[Type]) -> bool {
    fn interface_bounds(bounds: &[Type]) -> &[Type] {
        match bounds {
            [Type::Object(name), rest @ ..] if name == "java/lang/Object" => rest,
            _ => bounds,
        }
    }
    let (a, b) = if a.len() > 1 && b.len() > 1 {
        (interface_bounds(a), interface_bounds(b))
    } else {
        (a, b)
    };
    a.len() == b.len() && a.iter().all(|t| b.iter().any(|u| same_type(t, u)))
}

pub(super) fn same_type(a: &Type, b: &Type) -> bool {
    match (a, b) {
        (Type::Variable(a, _), Type::Variable(b, _)) => a == b,
        (Type::Wildcard, Type::Extends(t)) | (Type::Extends(t), Type::Wildcard) => {
            matches!(t.as_ref(),Type::Object(n) if n=="java/lang/Object")
        }
        (Type::Array(a), Type::Array(b))
        | (Type::Extends(a), Type::Extends(b))
        | (Type::Super(a), Type::Super(b)) => same_type(a, b),
        (Type::Parameterized(a, x), Type::Parameterized(b, y)) => a == b && same_types(x, y),
        (Type::Member(a, x), Type::Member(b, y)) => same_type(a, b) && same_type(x, y),
        (Type::Member(outer, inner), t) | (t, Type::Member(outer, inner))
            if **outer == outer.erased() =>
        {
            same_type(inner, t)
        }
        (Type::Intersection(a), Type::Intersection(b)) => same_bounds(a, b),
        _ => a == b,
    }
}

struct Member<'a> {
    owner: &'a Class,
    method: &'a Method,
    signature: OnceCell<Option<Signature>>,
}

impl<'a> Member<'a> {
    /// The method's name, or the enum declaration for javac's generated `values`/`valueOf` trees.
    fn site(&self) -> usize {
        self.method.source_span.as_deref().map_or_else(
            || {
                self.owner
                    .hierarchy_sites
                    .as_ref()
                    .map_or(0, |s| s.declaration)
            },
            |s| s.name,
        )
    }

    fn new(owner: &'a Class, method: &'a Method) -> Self {
        Self {
            owner,
            method,
            signature: OnceCell::new(),
        }
    }

    fn name(&self, classes: &Classes<'_>) -> String {
        if self.method.name == "<init>" {
            classes
                .qualified_name(&self.owner.name)
                .rsplit('.')
                .next()
                .unwrap()
                .into()
        } else {
            self.method.name.clone()
        }
    }
    fn erased_matches(&self, other: &Self) -> bool {
        self.method.same_erased_parameters(other.method)
    }
    fn signature(&self, classes: &Classes<'_>, receiver: &Type) -> Option<&Signature> {
        self.signature
            .get_or_init(|| self.adapt(classes, receiver, "M"))
            .as_ref()
    }
    fn adapt(
        &self,
        classes: &Classes<'_>,
        receiver: &Type,
        variable_prefix: &str,
    ) -> Option<Signature> {
        let declared_params = self
            .method
            .params
            .get(generics::hidden_parameters(self.owner, self.method)..)?;
        let exceptions = || {
            self.method
                .exceptions
                .iter()
                .cloned()
                .map(Type::Object)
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
        let projected = generics::as_super(classes, receiver, &self.owner.name).ok()??;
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
        let mut vars = generics::bindings(classes, self.owner, &projected).ok()?;
        if self.owner.enclosing.is_some() && self.owner.hierarchy_sites.is_some() {
            for (name, t) in generics::lexical_parameters(classes, self.owner)? {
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
                    format!("#{variable_prefix}{i}#"),
                    declared.get(name)?.erased().into(),
                ),
            );
        }
        let mut bounds = vec![];
        let scoped = generics::ScopedBounds::from_site(self.owner, self.method, || Some(projected));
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

pub(super) fn merged_descriptor<'a>(
    classes: &Classes<'_>,
    receiver: &Type,
    methods: Vec<(&'a Class, &'a Method)>,
) -> references::AbstractMethods<'a> {
    use references::AbstractMethods;
    let Some(signatures) = methods
        .iter()
        .map(|&(owner, method)| Member::new(owner, method).adapt(classes, receiver, "M"))
        .collect::<Option<Vec<_>>>()
    else {
        return AbstractMethods::Multiple;
    };
    let first = &signatures[0];
    if !signatures
        .iter()
        .all(|other| first.subsignature(other) || other.subsignature(first))
    {
        return AbstractMethods::Multiple;
    }
    if let Some(i) = signatures.iter().position(|candidate| {
        signatures.iter().all(|other| {
            candidate.subsignature(other) && returns::can_return(classes, candidate, other)
        })
    }) {
        return AbstractMethods::One(methods[i].0, methods[i].1);
    }
    AbstractMethods::Conflicting(methods)
}

pub(super) fn descriptor_conflict(
    classes: &Classes<'_>,
    interface: &Class,
    methods: &[(&Class, &Method)],
    raw: bool,
) -> Result<String> {
    let symbol = classes.display_name(&interface.name, raw);
    let symbol = if raw {
        &symbol
    } else {
        symbol.rsplit('.').next().unwrap()
    };
    let mut descriptors = Vec::new();
    for &(owner, method) in methods {
        let receiver = generics::instance_type(classes, owner)?;
        let sig = Member::new(owner, method)
            .adapt(classes, &receiver, "M")
            .ok_or("invalid descriptor signature")?;
        let mut printer = crate::diagnostics::TypePrinter::new(classes).qualified(raw);
        let params = printer.print_types(&sig.params);
        let result = printer.print(&sig.result);
        let thrown = printer.print_types(&sig.throws);
        let desc = if raw {
            let suffix = if thrown.is_empty() { "" } else { ".throws" };
            format!(
                "(compiler.misc.descriptor{suffix}: {}, {params}, {result}, {thrown})",
                method.name
            )
        } else {
            let throws = if thrown.is_empty() {
                String::new()
            } else {
                format!(" throws {thrown}")
            };
            format!(
                "      descriptor: {result} {}({params}){throws}",
                method.name
            )
        };
        descriptors.push(sig.restore_names(desc));
    }
    Ok(if raw {
        format!(
            "(compiler.misc.incompatible.descs.in.functional.intf: kindname.interface, {symbol},{{{}}})",
            descriptors.join(",")
        )
    } else {
        format!(
            "incompatible types: incompatible function descriptors found in interface {symbol}\n{}",
            descriptors.join("\n")
        )
    })
}

pub(super) fn inherited_override_problem(
    classes: &Classes<'_>,
    receiver: &Type,
    site: Option<usize>,
    implementation: (&Class, &Method),
    target: (&Class, &Method),
    raw: bool,
) -> Option<String> {
    let m = Member::new(implementation.0, implementation.1);
    let p = Member::new(target.0, target.1);
    let mut warnings = vec![];
    let problem = overrides::override_problem(classes, receiver, &m, &p, &mut warnings);
    if let Some(site) = site {
        overrides::record_warnings(classes, receiver, &m, &p, site, site, warnings);
    }
    problem.map(|issue| issue.message(classes, receiver, &m, &p, raw))
}

/// javac's `checkImplementations` on the synthetic class of a functional expression, whose
/// descriptor method `implementation` implements `target`.
pub(super) fn synthetic_implementation_warnings(
    classes: &Classes<'_>,
    receiver: &Type,
    site: usize,
    implementation: (&Class, &Method),
    target: (&Class, &Method),
    labels: [&str; 2],
) {
    let m = Member::new(implementation.0, implementation.1);
    let p = Member::new(target.0, target.1);
    let mut warnings = vec![];
    if overrides::override_problem(classes, receiver, &m, &p, &mut warnings).is_some() {
        return;
    }
    for warning in warnings {
        classes.warnings.borrow_mut().push(crate::lint::Warning {
            offset: site,
            kind: crate::lint::WarningKind::Override {
                scope: site,
                varargs: false,
                diagnostic: warning.labeled_message(
                    classes,
                    receiver,
                    &m,
                    &p,
                    true,
                    Some(labels[0]),
                ),
                description: warning.labeled_message(
                    classes,
                    receiver,
                    &m,
                    &p,
                    false,
                    Some(labels[1]),
                ),
            },
        });
    }
}

fn inherited_signatures_match(
    classes: &Classes<'_>,
    receiver: Option<&Type>,
    a: &calls::Candidate<'_>,
    b: &calls::Candidate<'_>,
    matches: fn(&Signature, &Signature) -> bool,
) -> bool {
    if a.owner.name == b.owner.name || a.binary_signature.is_none() && b.binary_signature.is_none()
    {
        return true;
    }
    let left = Member::new(a.owner, a);
    let right = Member::new(b.owner, b);
    if !left.erased_matches(&right) {
        return true;
    }
    let fallback;
    let site = match receiver {
        Some(t) => t,
        None => {
            fallback = a.qualifier.declaration_type();
            &fallback
        }
    };
    left.signature(classes, site)
        .zip(right.signature(classes, site))
        .is_none_or(|(l, r)| matches(l, r))
}

pub(super) fn same_inherited_signature(
    classes: &Classes<'_>,
    receiver: Option<&Type>,
    a: &calls::Candidate<'_>,
    b: &calls::Candidate<'_>,
) -> bool {
    inherited_signatures_match(classes, receiver, a, b, Signature::same)
}

pub(super) fn inherited_subsignature(
    classes: &Classes<'_>,
    receiver: Option<&Type>,
    a: &calls::Candidate<'_>,
    b: &calls::Candidate<'_>,
) -> bool {
    inherited_signatures_match(classes, receiver, a, b, Signature::subsignature)
}

pub(crate) fn declared_subsignature(
    classes: &Classes<'_>,
    class: &Class,
    method: &Method,
    owner: &Class,
    inherited: &Method,
) -> bool {
    let Ok(site) = generics::instance_type(classes, class) else {
        return false;
    };
    Member::new(class, method)
        .signature(classes, &site)
        .zip(Member::new(owner, inherited).signature(classes, &site))
        .is_some_and(|(a, b)| a.subsignature(b))
}

pub(super) fn adapted_return(
    classes: &Classes<'_>,
    receiver: &Type,
    class: &Class,
    method: &Method,
    owner: &Class,
    prior: &Method,
) -> bool {
    let holds = |site: &Type| {
        let current = Member::new(class, method);
        let inherited = Member::new(owner, prior);
        match (
            current.signature(classes, site),
            inherited.signature(classes, site),
        ) {
            (Some(a), Some(b)) => a.subsignature(b) && returns::can_return(classes, a, b),
            _ => false,
        }
    };
    // JLS 8.4.8.1 determines overriding at the method declaration and subclasses inherit it. If
    // that test fails, an inherited method can still implement the requirement as seen from the
    // receiver.
    let declaration = classes
        .is_subtype(&class.name, &owner.name)
        .unwrap_or(false)
        .then(|| generics::instance_type(classes, class).ok())
        .flatten()
        .filter(|site| site != receiver);
    declaration.is_some_and(|site| holds(&site)) || holds(receiver)
}

fn clash(
    classes: &Classes<'_>,
    receiver: &Type,
    a: &Member<'_>,
    b: &Member<'_>,
    indirect: Option<&Class>,
    raw: bool,
) -> String {
    let left = a.signature(classes, receiver).unwrap();
    let right = b.signature(classes, receiver).unwrap();
    let owner = classes.qualified_name(&a.owner.name);
    let other = classes.qualified_name(&b.owner.name);
    if !raw {
        return format!(
            "{owner}.{} and {other}.{} clash after type erasure",
            left.display(a, classes),
            right.display(b, classes)
        );
    }
    if a.method.flags & STATIC != 0 {
        return format!(
            "compiler.err.name.clash.same.erasure.no.hide: {}, {owner}, {}, {other}",
            left.display(a, classes),
            right.display(b, classes)
        );
    }
    let pair = format!(
        "{}, {}, {owner}, {}, {}, {other}",
        a.method.name,
        left.params_text(classes),
        b.method.name,
        right.params_text(classes)
    );
    if let Some(site) = indirect {
        let kind = if site.flags & INTERFACE != 0 {
            "interface"
        } else {
            "class"
        };
        let name = classes.qualified_name(&site.name);
        format!(
            "compiler.err.name.clash.same.erasure.no.override.1: {kind}, {}, {pair}",
            name.rsplit('.').next().unwrap()
        )
    } else {
        format!("compiler.err.name.clash.same.erasure.no.override: {pair}")
    }
}

pub(crate) fn check_duplicate_methods(
    classes: &Classes<'_>,
    owner: &Class,
    raw: bool,
    mut report: impl FnMut(usize, DuplicateMethod, String),
) -> Result<()> {
    let mut erased = HashMap::default();
    let mut intersections: HashMap<_, Vec<(usize, Member<'_>)>> = HashMap::default();
    let cache = OnceCell::new();
    let receiver = || {
        cache
            .get_or_init(|| generics::instance_type(classes, owner))
            .as_ref()
            .map_err(Clone::clone)
    };
    // javac enters an enum's `values` and `valueOf` before its declared methods.
    let generated = |m: &Method| generated_enum_method(owner, m);
    // Only methods with the same name can clash. Most names are distinct.
    let mut names: Vec<_> = owner
        .methods
        .iter()
        .filter(|m| m.source_span.is_some() || generated(m))
        .map(|m| m.name.as_str())
        .collect();
    names.sort_unstable();
    if names.windows(2).all(|pair| pair[0] != pair[1]) {
        return Ok(());
    }
    let shared = |name: &str| {
        let first = names.partition_point(|n| *n < name);
        names.get(first + 1) == Some(&name)
    };
    for (index, method) in owner.methods.iter().enumerate() {
        let Some(span) = method.source_span.as_deref() else {
            if generated(method) {
                let parameters = method.params.iter().map(|(_, t)| t.descriptor()).collect();
                erased.insert((method.name.as_str(), parameters), index);
            }
            continue;
        };
        // javac's `checkUnique` accepts a member with an erroneous type.
        if !shared(&method.name)
            || method
                .params
                .iter()
                .map(|(_, t)| t)
                .chain([&method.ret])
                .any(|t| {
                    t.erroneous(&|name| Ok(classes.find(name)?.is_none()))
                        .unwrap_or(false)
                })
        {
            continue;
        }
        // javac's `Check.checkUnique` skips methods with erroneous types.
        let missing = |ty: &Type| ty.erroneous(&|name| Ok(classes.find(name)?.is_none()));
        let mut types = method.params.iter().map(|(_, t)| t).chain([&method.ret]);
        if types.try_fold(false, |found, ty| Ok::<_, String>(found || missing(ty)?))? {
            continue;
        }
        let member = Member::new(owner, method);
        let parameters = method
            .params
            .iter()
            .map(|(_, t)| t.descriptor())
            .collect::<String>();
        let erased_key = (method.name.as_str(), parameters);
        let mut prior = erased.get(&erased_key).copied();
        // Reordered interface bounds can yield the same Java signature with different JVM erasures.
        if method
            .binary_signature
            .as_deref()
            .is_some_and(|s| s.starts_with('<'))
            && method.params.iter().any(|(_, t)| {
                let mut base = t;
                while let Type::Array(element) = base {
                    base = element;
                }
                base.intersection_bounds().is_some()
            })
        {
            let candidates = intersections
                .entry((method.name.as_str(), method.params.len()))
                .or_default();
            for (i, other) in candidates.iter().rev() {
                if prior.is_some_and(|p| p >= *i) {
                    break;
                }
                let receiver = receiver()?;
                if let (Some(a), Some(b)) = (
                    member.signature(classes, receiver),
                    other.signature(classes, receiver),
                ) && a.same(b)
                {
                    prior = Some(*i);
                    break;
                }
            }
            if prior.is_none() {
                candidates.push((index, member));
                erased.insert(erased_key, index);
                continue;
            }
        }
        if let Some(i) = prior {
            let (kind, message) = duplicate(
                classes,
                receiver()?,
                &Member::new(owner, &owner.methods[i]),
                &member,
            )?;
            report(
                span.name,
                kind,
                if raw {
                    message
                } else {
                    format!("duplicate method '{}'", method.name)
                },
            );
        } else {
            erased.insert(erased_key, index);
        }
    }
    Ok(())
}

fn duplicate(
    classes: &Classes<'_>,
    receiver: &Type,
    prior: &Member<'_>,
    m: &Member<'_>,
) -> Result<(DuplicateMethod, String)> {
    let a = m.signature(classes, receiver);
    let b = prior.signature(classes, receiver);
    let (Some(a), Some(b)) = (a, b) else {
        return Err(format!("duplicate method '{}'", m.method.name));
    };
    let class = m.owner;
    let name = classes.qualified_name(&class.name);
    let varargs = (m.method.flags ^ prior.method.flags) & VARARGS != 0;
    // javac's non-strict `hasSameArgs` matches a later generic method with a plain one.
    let same =
        a.same(b) || !a.bounds.is_empty() && b.bounds.is_empty() && same_types(&a.keys, &b.keys);
    let kind = if !varargs && same {
        DuplicateMethod::Hidden
    } else {
        DuplicateMethod::Clash
    };
    let message = if varargs {
        format!(
            "compiler.err.array.and.varargs: {}, {}, {name}",
            a.display(m, classes),
            b.display(prior, classes)
        )
    } else if kind == DuplicateMethod::Hidden {
        let kind = if m.method.name == "<init>" {
            "constructor"
        } else {
            "method"
        };
        let owner_kind = if class.components.is_some() {
            "record"
        } else if class.is_enum_declaration() {
            "enum"
        } else if class.flags & INTERFACE != 0 && class.definition.is_none() {
            "interface"
        } else {
            "class"
        };
        format!(
            "compiler.err.already.defined: kindname.{kind}, {}, kindname.{owner_kind}, {name}",
            b.display(prior, classes)
        )
    } else {
        format!(
            "compiler.err.name.clash.same.erasure: {}, {}",
            a.display(m, classes),
            b.display(prior, classes)
        )
    };
    Ok((kind, message))
}

fn declared_clash(
    classes: &Classes<'_>,
    receiver: &Type,
    m: &Member<'_>,
    ancestors: &[Member<'_>],
    raw: bool,
) -> Option<String> {
    for overridden in std::iter::once(m).chain(ancestors) {
        let direct = std::ptr::eq(m, overridden);
        if !direct && (m.method.flags & STATIC != 0 || overridden.method.flags & STATIC != 0) {
            continue;
        }
        let conflict = ancestors.iter().find(|other| {
            // javac's `checkHideClashes` compares a static method with every superclass member.
            let hides =
                direct && m.method.flags & STATIC != 0 && other.owner.flags & INTERFACE == 0;
            if std::ptr::eq(*other, overridden)
                || (other.method.flags ^ m.method.flags) & STATIC != 0 && !hides
                || (m.method.binary_signature.is_none()
                    && overridden.method.binary_signature.is_none()
                    && other.method.binary_signature.is_none())
                || !overridden.erased_matches(other)
            {
                return false;
            }
            let (Some(own), Some(a), Some(b)) = (
                m.signature(classes, receiver),
                overridden.signature(classes, receiver),
                other.signature(classes, receiver),
            ) else {
                return false;
            };
            (direct || own.subsignature(a)) && !own.subsignature(b)
        });
        if let Some(other) = conflict {
            return Some(clash(
                classes,
                receiver,
                overridden,
                other,
                (!direct).then_some(m.owner),
                raw,
            ));
        }
    }
    None
}

#[derive(Default)]
struct Groups<'a> {
    members: Vec<Vec<Member<'a>>>,
    indices: HashMap<(&'a str, usize), usize>,
}

impl<'a> Groups<'a> {
    fn insert(&mut self, owner: &'a Class, method: &'a Method, allow_new: bool) {
        let key = (method.name.as_str(), method.params.len());
        let index = match self.indices.entry(key) {
            std::collections::hash_map::Entry::Occupied(e) => *e.get(),
            std::collections::hash_map::Entry::Vacant(e) if allow_new => {
                self.members.push(vec![]);
                *e.insert(self.members.len() - 1)
            }
            _ => return,
        };
        self.members[index].push(Member::new(owner, method));
    }
}

pub(crate) fn bound_conflict(
    offset: usize,
    classes: &Classes<'_>,
    bounds: &[Type],
    package: &str,
    raw: bool,
) -> Result<Option<String>> {
    let mut roots = vec![];
    let mut types = vec![];
    let mut pending = vec![];
    let mut has_class = false;
    for bound in bounds {
        let Some(name) = bound.class_name() else {
            return Ok(None);
        };
        let Some(owner) = classes.find(&name)? else {
            return Ok(None);
        };
        let actual =
            generics::capture_at(classes, bound.clone(), std::ptr::from_ref(bound) as usize);
        roots.push(owner.name.clone());
        // javac's members closure of the bound class sees a repeated interface last.
        pending.retain(|p: &&Class| p.name != owner.name);
        if owner.flags & INTERFACE == 0 {
            types.insert(0, actual);
            has_class = true;
        } else {
            types.push(actual);
        }
        pending.push(owner);
    }
    if !has_class {
        types.insert(0, Type::Object("java/lang/Object".into()));
        // javac's bound class extends Object, whose members it inherits.
        if let Some(object) = classes.find("java/lang/Object")? {
            pending.insert(0, object);
        }
    }
    pending.reverse();
    let mut seen = HashSet::default();
    let mut groups = Groups::default();
    while let Some(owner) = pending.pop() {
        if !seen.insert(&owner.name) {
            continue;
        }
        for method in &owner.methods {
            if method.flags & (STATIC | PRIVATE | 0x0040 | 0x1000) == 0
                && !method.name.starts_with('<')
                && (method.flags & (PUBLIC | PROTECTED) != 0
                    || owner.name.rsplit_once('/').map_or("", |(p, _)| p) == package)
            {
                groups.insert(owner, method, true);
            }
        }
        for parent in owner.interfaces.iter().rev().chain(&owner.parent) {
            if let Some(parent) = classes.find(parent)? {
                pending.push(parent)
            }
        }
    }
    let receiver = Type::Intersection(types);
    let inheritance = Inheritance {
        classes,
        receiver: &receiver,
        roots: &roots,
        site: Some(offset),
        class: None,
        compound: true,
        raw,
    };
    let mut best = None;
    for group in groups.members.iter().filter(|group| group.len() > 1) {
        if let Some(issue) = inheritance
            .inherited_problem(group, 0, true)
            .or_else(|| inheritance.defaults(group).map(Into::into))
        {
            issue.retain(&mut best);
            if best.as_ref().is_some_and(|issue| issue.order.is_none()) {
                break;
            }
        }
    }
    Ok(best.map(|issue| issue.message))
}

/// javac forbids `finalize()` in enums, including in enum constant bodies.
fn enum_finalize<'g>(class: &Class, group: &'g [Member<'g>], n: usize) -> Option<&'g Member<'g>> {
    let m = group[..n].first()?;
    let generic = m
        .method
        .binary_signature
        .as_deref()
        .is_some_and(|s| s.starts_with('<'));
    (class.flags & ENUM != 0
        && m.method.name == "finalize"
        && m.method.params.is_empty()
        && !generic)
        .then_some(m)
}

pub(super) struct ClashDiagnostics {
    pub issues: Vec<(usize, String)>,
    pub recoverable: bool,
    pub class_issue_count: usize,
    pub invalid_overrides: Vec<usize>,
}

pub(super) fn check(
    class: &Class,
    inherited: &[&Class],
    classes: &Classes<'_>,
    raw: bool,
) -> Result<ClashDiagnostics> {
    let mut groups = Groups::default();
    let receiver = generics::instance_type(classes, class)?;
    let mut errors = vec![];
    let mut implementations = vec![];
    let mut override_errors = vec![];
    let mut recoverable_errors = 0;
    let mut invalid_overrides = Vec::new();
    let branches: Vec<_> = class
        .parent
        .iter()
        .filter(|p| p.as_str() != "java/lang/Object")
        .chain(&class.interfaces)
        .cloned()
        .collect();
    let multiple_parents = branches.len() > 1;
    let generic_class = |c: &Class| {
        c.signature.as_deref().is_some_and(|s| s.starts_with('<'))
            || c.outer_instance().is_some()
                && matches!(generics::instance_type(classes, c), Ok(Type::Member(..)))
    };
    let generic_supers = &inherited[..inherited
        .iter()
        .take_while(|c| c.flags & INTERFACE == 0 && generic_class(c))
        .count()];
    let compare_inherited = multiple_parents
        || class.flags & INTERFACE == 0 && !class.interfaces.is_empty()
        || inherited.iter().any(|owner| generic_class(owner));
    let mut package_visible = true;
    // Problems with superclass methods behind another package; javac's checkOverride
    // reaches them after the nearer superclasses.
    let mut hidden_errors = vec![];
    let package = class.name.rsplit_once('/').map(|p| p.0);
    for owner in
        std::iter::once(class).chain(inherited.iter().copied().filter(|c| c.name != class.name))
    {
        let declared = std::ptr::eq(owner, class);
        if owner.flags & INTERFACE == 0 {
            package_visible &= owner.name.rsplit_once('/').map(|p| p.0) == package;
        }
        for method in &owner.methods {
            if method.flags & (0x0040 | 0x1000) != 0
                || classes.duplicate_method(owner, method) == Some(DuplicateMethod::Hidden)
                || if declared {
                    method.source_span.as_deref().is_none()
                        && !generated_enum_method(owner, method)
                        && !generated_accessor(owner, method)
                } else {
                    method.name.starts_with('<')
                        || class.flags & INTERFACE != 0
                            && owner.name == "java/lang/Object"
                            && method.flags & PUBLIC == 0
                        || !hierarchy::visible_method(method, owner, class, || {
                            owner.name.rsplit_once('/').map(|p| p.0) == package
                        })
                }
            {
                continue;
            }
            if !declared && !package_visible && method.flags & (PUBLIC | PROTECTED) == 0 {
                let ancestor = [Member::new(owner, method)];
                if let Some(index) = groups
                    .indices
                    .get(&(method.name.as_str(), method.params.len()))
                {
                    for m in groups.members[*index]
                        .iter()
                        .take_while(|m| m.owner.name == class.name)
                    {
                        if let Some((prior, problem)) =
                            declared_problem(classes, &receiver, m, &ancestor)
                        {
                            match problem {
                                overrides::OverrideProblem::Forbidden(_)
                                | overrides::OverrideProblem::Throws(_)
                                | overrides::OverrideProblem::Return => {
                                    invalid_overrides.push(m.site());
                                    recoverable_errors += 1;
                                }
                                overrides::OverrideProblem::Access(_) => recoverable_errors += 1,
                                _ => {}
                            }
                            hidden_errors.push((
                                m.site(),
                                problem.message(classes, &receiver, m, prior, raw),
                            ));
                        }
                    }
                }
                continue;
            }
            groups.insert(owner, method, declared || compare_inherited);
        }
    }
    // javac checks the overrides of implicit record accessors with the class's lint.
    if let (Some(components), Some(sites)) = (&class.components, &class.hierarchy_sites) {
        for method in class.methods.iter().filter(|m| {
            m.source_span.is_none()
                && m.params.is_empty()
                && matches!(m.body, crate::syntax::Body::Record(_))
                && components.iter().any(|c| c.name == m.name)
        }) {
            let Some(index) = groups.indices.get(&(method.name.as_str(), 0)) else {
                continue;
            };
            let m = Member::new(class, method);
            for p in groups.members[*index]
                .iter()
                .filter(|p| p.owner.name != class.name)
            {
                let mut warnings = vec![];
                if overrides::override_problem(classes, &receiver, &m, p, &mut warnings).is_none() {
                    overrides::record_warnings(
                        classes,
                        &receiver,
                        &m,
                        p,
                        sites.declaration,
                        sites.declaration,
                        warnings,
                    );
                }
                break;
            }
        }
    }
    let inheritance = Inheritance {
        classes,
        receiver: &receiver,
        roots: &branches,
        site: class.hierarchy_sites.as_ref().map(|s| s.declaration),
        class: Some(class),
        compound: false,
        raw,
    };
    let mut inherited_problem = None;
    let mut inherited_position = 0;
    let mut clashed = vec![];
    let mut supertypes_checked = false;
    for group in groups.members.iter().filter(|g| g.len() > 1) {
        let mut name_clash = false;
        let n = group
            .iter()
            .take_while(|m| m.owner.name == class.name)
            .count();
        if let Some(m) = enum_finalize(class, group, n) {
            errors.push((
                m.site(),
                if raw {
                    "compiler.err.enum.no.finalize".into()
                } else {
                    "enums cannot have finalize methods".into()
                },
            ));
            continue;
        }
        if group[n..].iter().any(|p| p.method.deprecated) {
            overrides::deprecated_methods(classes, class, &receiver, group, n);
        }
        for m in &group[..n] {
            let site = m.site();
            let clash = if m.method.flags & STATIC == 0 {
                unimplemented::override_clash(classes, class, &receiver, m.method, &clashed, raw)
            } else {
                declared_clash(classes, &receiver, m, &group[n..], raw)
            };
            if let Some(message) = clash {
                clashed.push(std::ptr::from_ref(m.method));
                // The clashing method does not implement an inherited abstract one.
                if class.flags & (ABSTRACT | INTERFACE) == 0
                    && n == 1
                    && group[n..].iter().all(|p| p.method.flags & ABSTRACT != 0)
                    && let Some(prior) = group[n..].first()
                    && let Some(sites) = &class.hierarchy_sites
                    && !errors.iter().any(|(pos, _)| *pos == sites.declaration)
                {
                    errors.push((
                        sites.declaration,
                        missing_method(classes, class, prior.owner, prior.method, raw),
                    ));
                }
                errors.push((site, message));
                // javac reports the clash while attributing the method and goes on.
                recoverable_errors += 1;
                invalid_overrides.push(site);
                name_clash = true;
            } else if let Some((prior, problem)) =
                declared_problem(classes, &receiver, m, &group[n..])
            {
                let incompatible_return = m
                    .signature(classes, &receiver)
                    .zip(prior.signature(classes, &receiver))
                    .is_some_and(|(a, b)| !returns::can_return(classes, a, b));
                if class.flags & (ABSTRACT | INTERFACE) == 0
                    && prior.method.flags & ABSTRACT != 0
                    && incompatible_return
                    && let Some(sites) = &class.hierarchy_sites
                    && !errors.iter().any(|(pos, _)| *pos == sites.declaration)
                {
                    errors.push((
                        sites.declaration,
                        missing_method(classes, class, prior.owner, prior.method, raw),
                    ));
                    // javac's checkAllDefined does not stop attribution.
                    recoverable_errors += 1;
                }
                match problem {
                    overrides::OverrideProblem::Forbidden(_)
                    | overrides::OverrideProblem::Throws(_)
                    | overrides::OverrideProblem::Return => {
                        invalid_overrides.push(site);
                        recoverable_errors += 1;
                    }
                    overrides::OverrideProblem::Access(_) if !incompatible_return => {
                        // javac's `Check.isOverrider` ignores access, even of private methods.
                        if m.method.flags & PRIVATE != 0 {
                            invalid_overrides.push(site);
                        }
                        recoverable_errors += 1;
                    }
                    _ => {}
                }
                let issue = (site, problem.message(classes, &receiver, m, prior, raw));
                if (prior.owner.flags & INTERFACE != 0 || prior.method.flags & ABSTRACT != 0)
                    && (m.method.flags | prior.method.flags) & STATIC == 0
                    && m.method.flags & ABSTRACT == 0
                {
                    let index = prior
                        .owner
                        .methods
                        .iter()
                        .position(|method| std::ptr::eq(method, prior.method))
                        .unwrap();
                    implementations.push((prior.owner, std::cmp::Reverse(index), issue));
                } else {
                    errors.push(issue);
                    // javac's `Check.isOverrider` requires a substitutable return type.
                    if matches!(problem, overrides::OverrideProblem::Return)
                        && m.method.flags & STATIC == 0
                        && let Some(at) = m.method.override_site
                        && !group[n..].iter().any(|p| {
                            m.signature(classes, &receiver)
                                .zip(p.signature(classes, &receiver))
                                .is_some_and(|(a, b)| returns::can_return(classes, a, b))
                        })
                    {
                        override_errors.push((
                            site,
                            at.get() as usize - 1,
                            if raw {
                                "compiler.err.method.does.not.override.superclass".into()
                            } else {
                                "method does not override or implement a method from a supertype"
                                    .into()
                            },
                        ));
                    }
                }
            }
        }
        if name_clash
            && let Some(sites) = &class.hierarchy_sites
            && compare_inherited
        {
            if !supertypes_checked {
                supertypes_checked = true;
                if let Some(message) =
                    unimplemented::supertype_clash(classes, class, &receiver, raw)
                {
                    errors.push((sites.declaration, message));
                    recoverable_errors += 1;
                }
            }
        } else if let Some(sites) = &class.hierarchy_sites
            && compare_inherited
        {
            if let Some(message) = inheritance.concrete_conflict(group, n, generic_supers) {
                errors.push((sites.declaration, message));
                recoverable_errors += 1;
            } else if let Some(issue) = inheritance.inherited_problem(group, n, multiple_parents) {
                if issue.order.is_some() {
                    if inherited_problem.is_none() {
                        inherited_position = errors.len();
                    }
                    issue.retain(&mut inherited_problem);
                } else {
                    recoverable_errors += usize::from(issue.recoverable);
                    match issue.implemented {
                        Some((owner, index)) => implementations.push((
                            classes.get(&owner)?,
                            std::cmp::Reverse(index),
                            (sites.declaration, issue.message),
                        )),
                        None => errors.push((sites.declaration, issue.message)),
                    }
                }
            } else if let Some(message) = inheritance.defaults(group) {
                errors.push((sites.declaration, message));
            }
        }
    }
    errors.append(&mut hidden_errors);
    // An erasure clash between inherited methods is reported as javac's
    // checkCompatibleSupertypes finds it.
    if let Some(issue) = &mut inherited_problem
        && (issue
            .message
            .starts_with("compiler.err.name.clash.same.erasure")
            || issue.message.ends_with("clash after type erasure"))
    {
        match unimplemented::supertype_clash(classes, class, &receiver, raw) {
            Some(message) if !supertypes_checked => issue.message = message,
            _ => inherited_problem = None,
        }
    } else if let Some(issue) = &inherited_problem
        && issue.message.starts_with("compiler.err.types.incompatible")
        && issue
            .message
            .contains("(compiler.misc.incompatible.diff.ret:")
        && !unimplemented::supertype_return_conflict(classes, class, &receiver)
    {
        inherited_problem = None;
    }
    if let Some(issue) = inherited_problem {
        let site = class.hierarchy_sites.as_ref().unwrap().declaration;
        errors.insert(inherited_position, (site, issue.message));
        recoverable_errors += usize::from(issue.recoverable);
    }
    errors.sort_by_key(|(site, _)| *site);
    for (method, at, message) in override_errors {
        let index = errors.partition_point(|(site, _)| *site <= method);
        errors.insert(index, (at, message));
    }
    let mut ranks = HashMap::default();
    implementations.sort_by_cached_key(|(owner, index, _)| {
        (
            std::cmp::Reverse(generics::hierarchy_rank(classes, &owner.name, &mut ranks)),
            classes.qualified_name(&owner.name),
            *index,
        )
    });
    let class_end = errors.partition_point(|(site, _)| {
        class
            .hierarchy_sites
            .as_ref()
            .is_some_and(|s| *site <= s.declaration)
    });
    // javac's `Check.checkClassBounds` comes before `checkImplementations`.
    let mut class_end = class_end;
    if let Some(sites) = &class.hierarchy_sites
        && (!class.interfaces.is_empty()
            || class
                .parent
                .as_deref()
                .is_some_and(|p| p != "java/lang/Object"))
    {
        let mut parents = generics::direct_parents(classes, class, &receiver)?;
        if class.parent.is_some() {
            parents.rotate_left(1);
        }
        let mut bounds = vec![];
        super::hierarchy::check_interface_bounds(classes, &parents, raw, |msg| {
            bounds.push((sites.declaration, msg));
        })?;
        recoverable_errors += bounds.len();
        let count = bounds.len();
        errors.splice(class_end..class_end, bounds);
        class_end += count;
    }
    let class_issue_count = class_end + implementations.len();
    errors.splice(
        class_end..class_end,
        implementations.into_iter().map(|(_, _, issue)| issue),
    );
    let recoverable = errors.len() == recoverable_errors;
    Ok(ClashDiagnostics {
        issues: errors,
        recoverable,
        class_issue_count,
        invalid_overrides,
    })
}

/// javac's `TypeEnter` adds trees for a record's implicit accessors.
fn generated_accessor(owner: &Class, m: &Method) -> bool {
    m.source_span.is_none()
        && m.params.is_empty()
        && m.flags & STATIC == 0
        && owner
            .components
            .as_ref()
            .is_some_and(|c| c.iter().any(|c| c.name == m.name))
}

/// javac's `TypeEnter` adds trees for an enum's `values` and `valueOf`.
fn generated_enum_method(owner: &Class, m: &Method) -> bool {
    m.source_span.is_none()
        && owner.is_enum_declaration()
        && matches!(
            m.body.as_slice().first().map(|s| &s.kind),
            Some(Stmt::EnumValues(_) | Stmt::EnumValueOf)
        )
}
