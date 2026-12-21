use super::overrides::{OverrideProblem, override_problem, record_warnings, symbol};
use super::*;

pub(super) fn can_return(
    classes: &Classes<'_>,
    implementation: &Signature,
    target: &Signature,
) -> bool {
    let substitutable = |required: &Type| {
        types::return_substitutable(classes, &implementation.result, required).unwrap_or(false)
    };
    substitutable(&target.result)
        || !implementation.same(target) && substitutable(&target.result.erased())
}

pub(super) fn trivial_result(a: &Member<'_>, b: &Member<'_>) -> bool {
    a.method.ret == b.method.ret
        && (matches!(a.method.ret, Type::Void)
            || a.method.binary_signature.is_none() && b.method.binary_signature.is_none())
}

fn scope_parameters(ty: &Type) -> Type {
    match ty {
        Type::Parameterized(owner, _) => crate::syntax::map_variables(ty, &|name, bound| {
            Some(Type::Variable(
                format!("{owner}#{name}").into(),
                bound.clone().into(),
            ))
        }),
        Type::Member(outer, inner) => Type::Member(
            scope_parameters(outer).into(),
            scope_parameters(inner).into(),
        ),
        _ => ty.clone(),
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct MemberOrder {
    branch: usize,
    prior: Option<usize>,
    methods: [std::cmp::Reverse<usize>; 2],
}

pub(super) struct InheritedProblem {
    pub(super) order: Option<MemberOrder>,
    pub(super) message: String,
    pub(super) recoverable: bool,
    /// The interface method and its index, for a problem javac's checkImplementations finds.
    pub(super) implemented: Option<(String, usize)>,
}

impl From<String> for InheritedProblem {
    fn from(message: String) -> Self {
        Self {
            order: None,
            message,
            recoverable: true,
            implemented: None,
        }
    }
}

impl InheritedProblem {
    pub(super) fn retain(self, best: &mut Option<Self>) {
        if best.as_ref().is_none_or(|old| {
            self.order
                .zip(old.order)
                .is_some_and(|(new, old)| new < old)
        }) {
            *best = Some(self);
        }
    }
}

pub(super) struct Inheritance<'a> {
    pub(super) classes: &'a Classes<'a>,
    pub(super) receiver: &'a Type,
    pub(super) roots: &'a [String],
    pub(super) site: Option<usize>,
    pub(super) class: Option<&'a Class>,
    /// javac attributes an intersection bound as an abstract class.
    pub(super) compound: bool,
    pub(super) raw: bool,
}

impl Inheritance<'_> {
    pub(super) fn shares_branch(&self, a: &Class, b: &Class) -> bool {
        self.roots.iter().any(|p| {
            self.classes.is_subtype(p, &a.name).unwrap_or(false)
                && self.classes.is_subtype(p, &b.name).unwrap_or(false)
        })
    }
    fn shadowed(&self, member: &Member<'_>, group: &[Member<'_>], interfaces_only: bool) -> bool {
        group.iter().any(|m| {
            if m.owner.name == member.owner.name || m.method.flags & (STATIC | PRIVATE) != 0 {
                return false;
            }
            let interface = m.owner.flags & INTERFACE != 0;
            let prior_interface = member.owner.flags & INTERFACE != 0;
            if interfaces_only && !interface || interface && !prior_interface {
                return false;
            }
            if interface == prior_interface
                && !self
                    .classes
                    .is_subtype(&m.owner.name, &member.owner.name)
                    .unwrap_or(false)
            {
                return false;
            }
            m.signature(self.classes, self.receiver)
                .zip(member.signature(self.classes, self.receiver))
                .is_some_and(|(a, b)| a.subsignature(b))
        })
    }
    fn implementation<'g, 'm>(
        &self,
        group: &'g [Member<'m>],
        target: &'g Member<'m>,
        check_return: bool,
    ) -> &'g Member<'m> {
        for methods in group.chunk_by(|a, b| a.owner.name == b.owner.name) {
            if methods[0].owner.flags & INTERFACE != 0 {
                continue;
            }
            let mut abstract_method = None;
            for m in methods
                .iter()
                .rev()
                .filter(|m| m.method.flags & (STATIC | PRIVATE) == 0)
            {
                let concrete = m.method.flags & ABSTRACT == 0;
                let matches = |a: &Signature, b: &Signature| {
                    a.subsignature(b) && (!check_return || can_return(self.classes, a, b))
                };
                let overrides = || {
                    let owner = types::instance_type(self.classes, m.owner).ok()?;
                    let a = m.adapt(self.classes, &owner, "M")?;
                    let b = target.adapt(self.classes, &owner, "M")?;
                    Some(matches(&a, &b))
                };
                if std::ptr::eq(m.method, target.method)
                    || overrides() == Some(true)
                    || concrete
                        && target.method.flags & ABSTRACT != 0
                        && m.signature(self.classes, self.receiver)
                            .zip(target.signature(self.classes, self.receiver))
                            .is_some_and(|(a, b)| matches(a, b))
                {
                    if concrete {
                        return m;
                    }
                    abstract_method = Some(m);
                }
            }
            if let Some(m) = abstract_method {
                return m;
            }
        }
        target
    }
    pub(super) fn concrete_conflict(
        &self,
        group: &[Member<'_>],
        n: usize,
        generic_supers: &[&Class],
    ) -> Option<String> {
        let parent = &generic_supers.first()?.name;
        let projected = |m: &Member<'_>| {
            types::as_super(self.classes, self.receiver, &m.owner.name)
                .ok()
                .flatten()
        };
        let instance_method =
            |m: &Member<'_>| m.owner.flags & INTERFACE == 0 && m.method.flags & STATIC == 0;
        let inherited = group[n..]
            .chunk_by(|a, b| a.owner.name == b.owner.name)
            .flat_map(|methods| methods.iter().rev())
            .filter(|m| instance_method(m));
        let scoped_receiver = OnceCell::new();
        for a in inherited
            .clone()
            .take_while(|m| generic_supers.iter().any(|s| s.name == m.owner.name))
        {
            let raw_owner = matches!(projected(a)?, Type::Object(_));
            if !raw_owner && a.method.binary_signature.is_none() {
                continue;
            }
            let site = a.signature(self.classes, self.receiver)?;
            if !raw_owner {
                let owner = types::instance_type(self.classes, a.owner).ok()?;
                let declared = crate::types::shared_signature(
                    self.classes,
                    a.owner,
                    a.method,
                    &scope_parameters(&owner),
                )?;
                let scoped = a.adapt(
                    self.classes,
                    scoped_receiver.get_or_init(|| scope_parameters(self.receiver)),
                    "M",
                )?;
                if scoped.same(&declared)
                    && types::same_type(&scoped.result, &declared.result)
                    && types::same_types(&scoped.throws, &declared.throws)
                {
                    continue;
                }
            }
            for b in inherited.clone() {
                if std::ptr::eq(a.method, b.method) {
                    continue;
                }
                let other = b.signature(self.classes, self.receiver)?;
                if !(site.subsignature(other) || other.subsignature(site))
                    || !std::ptr::eq(self.implementation(group, a, true).method, a.method)
                    || !std::ptr::eq(self.implementation(group, b, true).method, b.method)
                {
                    continue;
                }
                let owners = [
                    projected(a)?,
                    projected(b)?,
                    types::as_super(self.classes, self.receiver, parent).ok()??,
                ];
                if generic_supers[0].flags & ABSTRACT != 0
                    && matches!(owners[2], Type::Parameterized(..) | Type::Member(_, _))
                    && a.method.flags & b.method.flags & ABSTRACT != 0
                    && !types::return_substitutable(self.classes, &site.result, &other.result)
                        .unwrap_or(false)
                    && !types::return_substitutable(self.classes, &other.result, &site.result)
                        .unwrap_or(false)
                    && self.implementation(group, a, false).method.flags & ABSTRACT != 0
                    && self.implementation(group, b, false).method.flags & ABSTRACT != 0
                {
                    let [first, second, _] = owners;
                    return Some(self.incompatible_returns(
                        &[first, second],
                        &a.method.name,
                        &other.params_text(self.classes),
                    ));
                }
                let mut names = crate::diagnostics::TypePrinter::new(self.classes);
                let [left, right, owner] = owners.each_ref().map(|t| names.print(t));
                let (first, second) = (
                    symbol(self.classes, a.method),
                    symbol(self.classes, b.method),
                );
                return Some(if self.raw {
                    format!(
                        "compiler.err.concrete.inheritance.conflict: {first}, {left}, {second}, {right}, {owner}"
                    )
                } else {
                    format!(
                        "{owner} inherits {first} from {left} and {second} from {right} with the same signature"
                    )
                });
            }
        }
        None
    }
    fn incompatible_returns(&self, owners: &[Type; 2], name: &str, params: &str) -> String {
        let mut printer = crate::diagnostics::TypePrinter::new(self.classes);
        let left = printer.print(&owners[0]);
        let right = printer.print(&owners[1]);

        if !self.raw {
            return format!("{left} and {right} give {name}({params}) incompatible return types");
        }
        if owners[0] == owners[1] {
            return format!(
                "compiler.err.incompatible.diff.ret.same.type: {left}, {name}, {params}"
            );
        }
        format!(
            "compiler.err.types.incompatible: {left}, {right}, (compiler.misc.incompatible.diff.ret: {name}, {params})"
        )
    }
    fn member_order<'b, 'm>(
        &self,
        first: &'b Member<'m>,
        second: &'b Member<'m>,
    ) -> (MemberOrder, [&'b Member<'m>; 2]) {
        let branch = |m: &Member<'_>| {
            self.roots
                .iter()
                .position(|root| {
                    self.classes
                        .is_subtype(root, &m.owner.name)
                        .unwrap_or(false)
                })
                .unwrap_or(usize::MAX)
        };
        let (left, right, newer, older) = match (branch(first), branch(second)) {
            (i, j) if i > j => (first, second, i, j),
            (i, j) => (second, first, j, i),
        };
        let method_order = |m: &Member<'_>| {
            std::cmp::Reverse(
                m.owner
                    .methods
                    .iter()
                    .position(|method| std::ptr::eq(method, m.method))
                    .unwrap(),
            )
        };
        let order = MemberOrder {
            branch: newer,
            prior: (newer != older).then_some(older),
            methods: [method_order(left), method_order(right)],
        };
        (order, [left, right])
    }

    pub(super) fn inherited_problem(
        &self,
        group: &[Member<'_>],
        n: usize,
        check_erasure: bool,
    ) -> Option<InheritedProblem> {
        let mut best: Option<InheritedProblem> = None;
        let classes = self.classes;
        let receiver = self.receiver;
        for (i, second) in group[n..].iter().enumerate() {
            for first in &group[n..n + i] {
                let pair = if first.owner.flags & INTERFACE == 0
                    && second.owner.flags & INTERFACE != 0
                {
                    Some((first, second))
                } else if second.owner.flags & INTERFACE == 0 && first.owner.flags & INTERFACE != 0
                {
                    Some((second, first))
                } else {
                    None
                };
                let concrete = pair.filter(|(m, _)| m.method.flags & ABSTRACT == 0);
                if let Some((m, p)) = concrete {
                    let mut warnings = vec![];
                    let problem = override_problem(classes, receiver, m, p, &mut warnings);
                    // javac checks an intersection as an abstract class extending its bounds.
                    let class_receiver = self
                        .class
                        .map_or(matches!(receiver, Type::Intersection(_)), |c| {
                            c.flags & INTERFACE == 0
                        });
                    let inherited_warning = class_receiver && problem.is_none();
                    // javac's checkImplementations checks every inherited implementation.
                    let implementation = problem.is_some()
                        && (self.compound && m.owner.flags & INTERFACE == 0
                            || self
                                .class
                                .is_some_and(|c| (c.flags ^ m.owner.flags) & INTERFACE == 0));
                    if (problem.is_some() || !warnings.is_empty())
                        && (inherited_warning
                            || implementation
                            || !self.shares_branch(m.owner, p.owner)
                            || class_receiver && m.owner.name == "java/lang/Object")
                        && !self.shadowed(m, group, false)
                        && (inherited_warning || !self.shadowed(p, group, true))
                    {
                        if let Some(site) = self.site {
                            record_warnings(classes, receiver, m, p, site, site, warnings)
                        }
                        let Some(problem) = problem else { continue };
                        if matches!(problem, OverrideProblem::Return)
                            && let Some(class) = self.class
                            && class.flags & ABSTRACT == 0
                            && p.method.flags & ABSTRACT != 0
                        {
                            return Some(
                                missing_method(classes, class, p.owner, p.method, self.raw).into(),
                            );
                        }
                        let mut issue: InheritedProblem =
                            problem.message(classes, receiver, m, p, self.raw).into();
                        if implementation && p.owner.flags & INTERFACE != 0 {
                            issue.implemented = p
                                .owner
                                .methods
                                .iter()
                                .position(|method| std::ptr::eq(method, p.method))
                                .map(|index| (p.owner.name.clone(), index));
                        }
                        return Some(issue);
                    }
                }
                if (first.method.flags | second.method.flags) & STATIC != 0 {
                    continue;
                }
                // An inherited concrete method can still be an overload:
                // only the interface signature may be a subsignature.
                let check_return = !trivial_result(first, second)
                    && concrete.is_none_or(|(m, p)| {
                        m.signature(classes, receiver).zip(p.signature(classes, receiver))
                            .is_some_and(|(a, b)| !a.subsignature(b))
                    });
                let same_owner = first.owner.name == second.owner.name;
                let check_clash = check_erasure
                    && !same_owner
                    && (first.method.binary_signature.is_some()
                        || second.method.binary_signature.is_some())
                    && first.erased_matches(second);
                if !check_return && !check_clash {
                    continue;
                }
                let (Some(a), Some(b)) = (
                    first.signature(classes, receiver),
                    second.signature(classes, receiver),
                ) else {
                    continue;
                };
                let erased = !(a.subsignature(b) || b.subsignature(a));
                if erased && !check_clash || !erased && !check_return {
                    continue;
                }
                if same_owner {
                    if first.erased_matches(second)
                        || !first
                            .owner
                            .signature
                            .as_deref()
                            .is_some_and(|s| s.starts_with('<'))
                    {
                        continue;
                    }
                }
                if !erased
                    && (types::return_substitutable(classes, &a.result, &b.result).unwrap_or(false)
                        || types::return_substitutable(classes, &b.result, &a.result)
                            .unwrap_or(false))
                {
                    continue;
                }
                if !same_owner && self.shares_branch(first.owner, second.owner) {
                    // A specialized parent can make inherited parameter lists
                    // coincide. Preserve valid overrides in the declaring type.
                    let overrides = |m: &Member<'_>, n: &Member<'_>| {
                        classes.is_subtype(&m.owner.name, &n.owner.name).unwrap_or(false)
                            && types::instance_type(classes, m.owner).is_ok_and(|site| {
                                super::adapted_return(classes, &site, m.owner, m.method, n.owner, n.method)
                            })
                    };
                    if erased || self.compound || a.params.is_empty()
                        || overrides(first, second) || overrides(second, first)
                    {
                        continue;
                    }
                }
                if group
                    .iter()
                    .filter(|m| {
                        erased
                            || !std::ptr::eq(*m, first)
                                && !std::ptr::eq(*m, second)
                                && m.method.flags & (STATIC | PRIVATE) == 0
                    })
                    .filter_map(|m| m.signature(classes, receiver))
                    .any(|s| {
                        s.subsignature(a)
                            && s.subsignature(b)
                            && (erased || can_return(classes, s, a) && can_return(classes, s, b))
                    })
                {
                    continue;
                }
                let (order, [left, right]) = self.member_order(first, second);
                if best.as_ref().is_some_and(|best| best.order <= Some(order)) {
                    continue;
                }
                let projected = |m: &Member<'_>| {
                    types::as_super(classes, receiver, &m.owner.name)
                        .ok()
                        .flatten()
                        .unwrap_or_else(|| Type::Object(m.owner.name.clone().into()))
                };
                let message = if erased {
                    clash(classes, receiver, left, right, None, self.raw)
                } else {
                    self.incompatible_returns(
                        &[projected(left), projected(right)],
                        &right.method.name,
                        &right.signature(classes, receiver)?.params_text(classes),
                    )
                };
                best = Some(InheritedProblem {
                    order: Some(order),
                    message,
                    recoverable: true,
                    implemented: None,
                });
            }
        }
        best
    }
    pub(super) fn defaults(&self, group: &[Member<'_>]) -> Option<String> {
        let classes = self.classes;
        let receiver = self.receiver;
        for (i, a) in group.iter().enumerate() {
            if a.owner.flags & INTERFACE == 0 || a.method.flags & (STATIC | PRIVATE | ABSTRACT) != 0
                || self.shadowed(a, group, false)
            {
                continue;
            }
            // Substituting an interface's type arguments can give distinct
            // overloads the same signature, even within one source interface.
            let source = a.owner.hierarchy_sites.is_some();
            let generic = a.owner.signature.as_deref().is_some_and(|s| s.starts_with('<'));
            for (j, b) in group.iter().enumerate() {
                let same_source = source && a.owner.name == b.owner.name;
                if i == j
                    || same_source && !generic
                    || b.owner.flags & INTERFACE == 0
                    || b.method.flags & (PRIVATE | STATIC) != 0
                    || b.method.flags & ABSTRACT == 0 && j < i
                {
                    continue;
                }
                let (Some(l), Some(r)) = (
                    a.signature(classes, receiver),
                    b.signature(classes, receiver),
                ) else {
                    continue;
                };
                if !(l.subsignature(r) || r.subsignature(l))
                    || same_source && a.erased_matches(b)
                    // javac prunes override-equivalent methods by owner,
                    // even when only the inherited signature is a
                    // subsignature of the redeclaration.
                    || a.owner.name != b.owner.name
                        && (classes.is_subtype(&a.owner.name, &b.owner.name).unwrap_or(false)
                            || classes.is_subtype(&b.owner.name, &a.owner.name).unwrap_or(false))
                    || self.shadowed(b, group, false)
                {
                    continue;
                }
                let name = &a.method.name;
                let owners = [
                    classes.qualified_name(&a.owner.name),
                    classes.qualified_name(&b.owner.name),
                ];
                let [left, right] = owners;
                let site = print_types(classes, std::slice::from_ref(receiver));
                if !self.raw {
                    return Some(format!(
                        "{site} inherits conflicting implementations of {name} from {left} and {right}"
                    ));
                }
                let kind = if self.class.is_some_and(|c| c.flags & INTERFACE != 0) {
                    "interface"
                } else if self.class.is_some_and(Class::is_enum_declaration) {
                    "enum"
                } else if self.class.is_some_and(|c| c.components.is_some()) {
                    "record"
                } else {
                    "class"
                };
                let reason = if b.method.flags & ABSTRACT == 0 {
                    "unrelated.defaults"
                } else {
                    "abstract.default"
                };
                // javac prints the owners' declared types first, then their symbols.
                let declared = [a.owner.declaration_type(), b.owner.declaration_type()];
                let mut printer = crate::diagnostics::TypePrinter::new(classes);
                let left_type = printer.print(&declared[0]);
                let right_type = printer.print(&declared[1]);
                return Some(format!(
                    "compiler.err.types.incompatible: {left_type}, {right_type}, (compiler.misc.incompatible.{reason}: kindname.{kind}, {site}, {name}, {}, {left}, {right})",
                    l.params_text(classes)
                ));
            }
        }
        None
    }
}

/// Class name used by javac diagnostics. Anonymous classes have their own fragments in raw format.
pub(in crate::compile) fn class_label(classes: &Classes<'_>, class: &Class, raw: bool) -> String {
    if raw && class.anonymous.is_some() {
        format!(
            "compiler.misc.anonymous.class: {}",
            class.name.replace('/', ".")
        )
    } else if raw && let Some(names) = classes.simple_names() {
        names.borrow().display(classes, &class.name)
    } else {
        classes.qualified_name(&class.name)
    }
}

/// `method` as a member of `class` (javac's `memberType`). A raw supertype erases the signature and
/// strips type parameters.
fn member_symbol(
    classes: &Classes<'_>,
    class: &Class,
    declaring: &Class,
    method: &Method,
) -> Result<Option<String>> {
    let site = types::instance_type(classes, class)?;
    let generic = declaring
        .signature
        .as_deref()
        .is_some_and(|s| s.starts_with('<'));
    if generic
        && matches!(
            types::as_super(classes, &site, &declaring.name)?,
            Some(Type::Object(_))
        )
    {
        let params: Vec<_> = method.params.iter().map(|(_, t)| t.erased()).collect();
        return Ok(Some(format!(
            "{}({})",
            method.name,
            crate::diagnostics::print_types(classes, &params)
        )));
    }
    Ok(
        generics::member_signature(classes, declaring, &site, method)?.map(|(params, _)| {
            crate::diagnostics::instantiated_method_symbol(classes, method, &method.name, &params)
        }),
    )
}

pub(in crate::compile) fn missing_method(
    classes: &Classes<'_>,
    class: &Class,
    declaring: &Class,
    method: &Method,
    raw: bool,
) -> String {
    let owner = class_label(classes, class, raw);
    let other = class_label(classes, declaring, raw);
    let name = match member_symbol(classes, class, declaring, method) {
        Ok(Some(name)) => name,
        _ => symbol(classes, method),
    };
    if raw {
        format!("compiler.err.does.not.override.abstract: {owner}, {name}, {other}")
    } else {
        format!("{owner} must implement {other}.{name}")
    }
}
