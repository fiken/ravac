mod throws;
use super::serialization::LambdaOrigin;
use super::*;
use crate::classfile::LambdaMember;
use std::borrow::Cow;

/// Receivers where one class supplies all members. Type variables and intersections can have
/// multiple bounds.
fn single_class_receiver(ty: &Type) -> bool {
    matches!(
        ty,
        Type::Object(_) | Type::Parameterized(..) | Type::Array(..)
    )
}

enum SyntheticBody {
    Existing(LambdaMember),
    New {
        key: usize,
        signature: String,
        name: String,
        /// Source position ordering javac's lambda methods.
        end: usize,
    },
}

struct AdapterShape<'a> {
    /// Variables in lambda parameter order, including those read through this.
    constructor_captures: Vec<&'a Capture>,
    expand: bool,
    bridge: Option<u16>,
    serial: Option<String>,
    /// The instance adapter gets the constructor's enclosing instance or the `super` receiver from
    /// `this`.
    from_this: bool,
    super_target: Option<SuperReceiver<'a>>,
    offset: usize,
    /// Source positions that order its number and its method among the class's lambdas.
    order: (usize, usize),
    /// The descriptor of a signature-polymorphic call, which takes the arguments as they are.
    polymorphic: Option<String>,
}

fn package(class: &str) -> &str {
    class.rsplit_once('/').map_or("", |p| p.0)
}

fn descriptor(params: &[Type], result: &Type) -> String {
    crate::syntax::method_descriptor(params.iter(), result)
}

#[derive(Default, Clone, Copy)]
pub(super) enum ReceiverUses<'p> {
    #[default]
    None,
    Observe(&'p std::cell::RefCell<Vec<(usize, String)>>),
    Lower(&'p [(usize, String)]),
    /// Implicit receivers in branches removed before capture on JDK 24+.
    Pruned(&'p [(usize, String)]),
}

enum LambdaReceiver {
    Required,
    None,
    Pruned(Vec<(usize, String)>),
}

enum CallReceiver {
    Static,
    Instance,
    Overloaded,
}

fn lambda_method(name: String, is_static: bool, ret: Type, sam: &Method) -> Method {
    Method {
        deprecated: false,
        binary_metadata: None,
        source_span: None,
        name,
        flags: PRIVATE | 0x1000 | if is_static { STATIC } else { 0 },
        ret,
        exceptions: sam.exceptions.clone(),
        params: vec![],
        final_params: Default::default(),
        parameter_annotations: Default::default(),
        body: vec![].into(),
        override_site: None,
        binary_signature: None,
        annotations: Default::default(),
    }
}

pub(super) enum ReceiverError {
    Qualifier(BodyDiagnostic),
    Other(String),
}

impl From<String> for ReceiverError {
    fn from(message: String) -> Self {
        Self::Other(message)
    }
}

pub(super) enum ReferenceError {
    Invalid(String),
    /// A complete javac error at the reference.
    Diagnostic(String),
    Plain(String),
    PrivateMethod(Box<BodyError>),
    Other(String),
}

impl From<String> for ReferenceError {
    fn from(message: String) -> Self {
        Self::Other(message)
    }
}

/// Static or instance status of all applicable methods in a lookup, like javac's `StaticKind`.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum StaticKind {
    Static,
    Instance,
    Both,
}

pub(super) enum ReferenceSearch<'a> {
    Found(calls::Candidate<'a>, bool, StaticKind),
    /// Two equally specific methods in declaration order.
    Ambiguous((calls::Candidate<'a>, calls::Candidate<'a>), StaticKind),
    /// An applicable method inaccessible from here, with javac's reason.
    Inaccessible(String),
    Failed(Vec<calls::Candidate<'a>>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ReferenceShape {
    Compatible,
    WrongArity,
    Incompatible,
}

struct ReferenceCandidates<'a> {
    methods: Vec<calls::Candidate<'a>>,
    receiver: Type,
    qualified: bool,
    accessible: bool,
}

impl ReferenceSearch<'_> {
    /// Whether the selected method is static and the static status of all matches for a successful
    /// or ambiguous lookup.
    fn outcome(&self) -> Option<(bool, StaticKind)> {
        match self {
            Self::Found(m, _, kind) => Some((m.flags & STATIC != 0, *kind)),
            Self::Ambiguous(_, kind) => Some((false, *kind)),
            _ => None,
        }
    }

    /// javac's `canIgnore` covers an unknown name or candidates that all have the wrong arity.
    fn ignorable(&self) -> bool {
        matches!(self, Self::Failed(candidates) if candidates.is_empty())
    }
}

pub(super) enum AbstractMethods<'a> {
    None,
    One(&'a Class, &'a Method),
    Multiple,
    Conflicting(Vec<(&'a Class, &'a Method)>),
}

/// Parameters and return type as seen from the target.
type Signature = (Vec<Type>, Type);
/// Abstract functional method candidate with owner, method and signature.
type SamCandidate<'a> = (&'a Class, &'a Method, Signature);

/// Shared abstract method of the interfaces (intersections behave like javac's notional interface).
pub(super) fn joint_abstract_methods<'a>(
    classes: &'a Classes<'a>,
    interfaces: &[&'a Class],
) -> Result<AbstractMethods<'a>> {
    let Some(candidates) =
        functional_candidates(classes, &functional_closure(classes, interfaces)?, false)?
    else {
        return Ok(AbstractMethods::Multiple);
    };
    // javac's `findDescriptorInternal` skips a method when a previously found one comes from a
    // subinterface. `mergeAbstracts` then selects the first return type compatible with all
    // candidates.
    let mut open: Vec<(&'a Class, &'a Method, &Signature)> = vec![];
    for (owner, method, ret) in &candidates {
        let mut hidden = false;
        for (prior, _, _) in &open {
            if classes.is_subtype(&prior.name, &owner.name)? {
                hidden = true;
                break;
            }
        }
        if !hidden {
            open.push((owner, method, ret));
        }
    }
    // A subsignature has identical parameters, or raw parameters where the other signature is
    // parameterized (JLS 9.9).
    let subsignature =
        |a: &[Type], b: &[Type]| a.iter().zip(b).all(|(x, y)| x == y || *x == y.erased());
    for &(owner, method, (params, ret)) in &open {
        let mut fits = true;
        for (_, other_method, (other_params, other)) in &open {
            if (method.generic() && !other_method.generic())
                || !subsignature(params, other_params)
                || !(ret == other
                    || ret.reference()
                        && other.reference()
                        && types::assignable(classes, ret, other)?)
            {
                fits = false;
                break;
            }
        }
        if fits {
            return Ok(AbstractMethods::One(owner, method));
        }
    }
    if open.is_empty() {
        return Ok(AbstractMethods::None);
    }
    if let [interface] = interfaces {
        let methods = open
            .into_iter()
            .map(|(owner, method, _)| (owner, method))
            .collect::<Vec<_>>();
        let receiver = types::instance_type(classes, interface)?;
        return Ok(clashes::merged_descriptor(classes, &receiver, methods));
    }
    Ok(AbstractMethods::Multiple)
}

/// javac's `findDescriptorInternal` over the notional interface's `membersClosure`, which
/// visits each component's closure from the last component and repeats shared supertypes.
/// `mergeAbstracts` then takes the first kept method whose return type suits all others. The
/// lambda creates that descriptor symbol's owner.
pub(super) fn descriptor_symbol<'a>(
    classes: &'a Classes<'a>,
    bounds: &[Type],
    interfaces: &[&'a Class],
    method: &Method,
) -> Result<Option<(&'a Class, &'a Method)>> {
    let visited = interfaces
        .iter()
        .rev()
        .flat_map(|interface| types::members_closure(classes, interface));
    let mut abstracts: Vec<(&'a Class, &'a Method, Type)> = vec![];
    for class in visited {
        let Some(found) = class.methods.iter().find(|m| {
            m.flags & (ABSTRACT | STATIC | PRIVATE) == ABSTRACT
                && m.name == method.name
                && m.params.len() == method.params.len()
        }) else {
            continue;
        };
        let mut hidden = false;
        for (prior, _, _) in &abstracts {
            hidden |= classes.is_subtype(&prior.name, &class.name)?;
        }
        if hidden {
            continue;
        }
        let mut receiver = None;
        for bound in bounds {
            receiver = types::as_super(classes, bound, &class.name)?;
            if receiver.is_some() {
                break;
            }
        }
        let ret = match &receiver {
            Some(receiver) => {
                generics::method_types(classes, class, Some(receiver), found)?.map(|(_, ret)| ret)
            }
            None => None,
        }
        .unwrap_or_else(|| found.ret.clone());
        abstracts.push((class, found, ret));
    }
    for (owner, found, ret) in &abstracts {
        let mut fits = true;
        for (_, _, other) in &abstracts {
            fits &= ret == other
                || ret.reference() && other.reference() && types::assignable(classes, ret, other)?;
        }
        if fits {
            return Ok(Some((owner, found)));
        }
    }
    Ok(None)
}

fn functional_closure<'a>(
    classes: &'a Classes<'a>,
    interfaces: &[&'a Class],
) -> Result<Vec<(&'a Class, Type)>> {
    let mut closure: Vec<(&'a Class, Type)> = vec![];
    for &interface in interfaces.iter().rev() {
        let mut receiver = types::instance_type(classes, interface)?;
        if interfaces.len() > 1 {
            receiver = map_variables(&receiver, &|name, bound| {
                Some(Type::Variable(
                    format!("{}:{name}", interface.name).into(),
                    bound.clone().into(),
                ))
            });
        }
        for class in types::members_closure(classes, interface) {
            if class.name != "java/lang/Object"
                && !closure.iter().any(|(c, _)| c.name == class.name)
            {
                closure.push((class, receiver.clone()));
            }
        }
    }
    Ok(closure)
}

fn is_object_method(method: &Method) -> bool {
    match method.name.as_str() {
        "equals" => method.descriptor() == "(Ljava/lang/Object;)Z",
        "toString" => method.descriptor() == "()Ljava/lang/String;",
        "hashCode" => method.descriptor() == "()I",
        _ => false,
    }
}

/// Abstract methods that together form the functional method, most derived first.
fn functional_candidates<'a>(
    classes: &'a Classes<'a>,
    closure: &[(&'a Class, Type)],
    raw: bool,
) -> Result<Option<Vec<SamCandidate<'a>>>> {
    let inherited = |method: &Method| method.flags & (STATIC | PRIVATE | 0x0040) == 0;
    // Parameters as seen from the interface. Methods with different erasures can still override
    // each other or share a functional method. javac generates bridges.
    let member_types = |owner: &Class, receiver: &Type, method: &Method| {
        let declared = || {
            (
                method.params.iter().map(|(_, t)| t.clone()).collect(),
                method.ret.clone(),
            )
        };
        if raw {
            let (params, ret): (Vec<Type>, Type) = declared();
            return Ok::<_, String>((params.iter().map(Type::erased).collect(), ret.erased()));
        }
        Ok(
            generics::method_types(classes, owner, Some(receiver), method)?
                .unwrap_or_else(declared),
        )
    };
    let erased = |types: &[Type]| -> Vec<String> { types.iter().map(Type::descriptor).collect() };
    let mut found: Vec<SamCandidate<'a>> = vec![];
    let mut first_params: Option<Vec<String>> = None;
    for (owner, receiver) in closure {
        for method in &owner.methods {
            if !inherited(method)
                || method.flags & ABSTRACT == 0
                || is_object_method(method)
            {
                continue;
            }
            let (types, ret) = member_types(owner, receiver, method)?;
            let signature = erased(&types);
            let mut overridden = false;
            'closure: for (other, other_receiver) in closure {
                if other.name == owner.name || !classes.is_subtype(&other.name, &owner.name)? {
                    continue;
                }
                for m in &other.methods {
                    if inherited(m)
                        && m.name == method.name
                        && m.params.len() == method.params.len()
                        && erased(&member_types(other, other_receiver, m)?.0) == signature
                    {
                        overridden = true;
                        break 'closure;
                    }
                }
            }
            if overridden {
                continue;
            }
            match (&first_params, found.first()) {
                (Some(first), Some((_, prior, _)))
                    if prior.name != method.name || *first != signature =>
                {
                    return Ok(None);
                }
                (None, _) => first_params = Some(signature),
                _ => {}
            }
            found.push((owner, method, (types, ret)));
        }
    }
    Ok(Some(found))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum RawConstructor {
    Infer,
    Erase,
}

impl RawConstructor {
    pub(super) fn instantiate(
        self,
        classes: &Classes<'_>,
        receiver: Option<&Type>,
        method: &mut calls::Candidate<'_>,
        actual: &[Type],
    ) -> bool {
        if self == Self::Erase {
            method.erase();
        } else {
            let Some(call) = infer::from_arguments(
                classes,
                method.owner,
                receiver,
                method,
                actual,
                CallContext::ReferenceResult(&Type::Void),
            ) else {
                // A self-referential class bound needs the target to resolve (JLS 18.4).
                // Look the constructor up by erasure; the target types it later.
                if self_bounded(method.owner) {
                    method.erase();
                    return true;
                }
                return false;
            };
            method.params = call.params;
            method.result = call.result;
            method.inferred_exceptions = call.exceptions;
        }
        true
    }
}

fn self_bounded(class: &Class) -> bool {
    let Some((formals, _)) = class
        .signature
        .as_deref()
        .and_then(crate::signature::formals)
    else {
        return false;
    };
    formals.iter().any(|(_, bounds)| {
        bounds.iter().any(|bound| {
            formals
                .iter()
                .any(|(name, _)| bound.contains(&format!("T{name};")))
        })
    })
}

/// Whether `target` is the raw form of the generic `interface`.
pub(super) fn raw_use(target: &Type, interface: &Class) -> bool {
    matches!(target, Type::Object(_))
        && interface
            .signature
            .as_deref()
            .is_some_and(|s| s.starts_with('<'))
}

fn has_raw_descriptor(classes: &Classes<'_>, interface: &Class) -> Result<bool> {
    let closure = functional_closure(classes, &[interface])?;
    Ok(functional_candidates(classes, &closure, true)?.is_some())
}

/// javac's `findDescriptorSymbol` error for `interface`, as `compiler.misc` text.
pub(super) fn functional_problem(
    classes: &Classes<'_>,
    interface: &Class,
    raw: bool,
) -> Result<Option<String>> {
    let symbol =
        crate::diagnostics::TypePrinter::new(classes).print(&Type::Object(interface.name.clone().into()));
    if interface.flags & (INTERFACE | ANNOTATION) != INTERFACE
        || matches!(interface.sealing, Sealing::Sealed(_))
    {
        return Ok(Some(format!(
            "(compiler.misc.not.a.functional.intf: {symbol})"
        )));
    }
    let reason = match joint_abstract_methods(classes, &[interface])? {
        AbstractMethods::One(..) if raw && !has_raw_descriptor(classes, interface)? => {
            return Ok(Some(format!(
                "(compiler.misc.no.suitable.functional.intf.inst: {symbol})"
            )));
        }
        AbstractMethods::One(..) => return Ok(None),
        AbstractMethods::Conflicting(methods) => {
            return clashes::descriptor_conflict(classes, interface, &methods, true).map(Some);
        }
        AbstractMethods::None => "no.abstracts",
        AbstractMethods::Multiple => "incompatible.abstracts",
    };
    Ok(Some(format!(
        "(compiler.misc.not.a.functional.intf.1: {symbol}, (compiler.misc.{reason}: kindname.interface, {symbol}))"
    )))
}

impl<'a> Context<'a, '_> {
    pub(super) fn functional_method(
        &self,
        interface: &'a Class,
        site: Option<usize>,
    ) -> Result<(&'a Class, &'a Method)> {
        if interface.flags & (INTERFACE | ANNOTATION) != INTERFACE
            || matches!(interface.sealing, Sealing::Sealed(_))
        {
            return Err(msg!("compiler.misc.not.a.functional.intf", interface.name));
        }
        self.classes.pass_supertypes(&interface.name)?;
        let key = std::ptr::from_ref(interface) as usize;
        let bound = self.classes.hierarchy_bound();
        if bound
            && let Some((owner, index)) = self
                .classes
                .functional_cache
                .find(&interface.name, |(at, owner, index)| {
                    (*at == key).then(|| (owner.clone(), *index))
                })
        {
            let owner = if owner == interface.name {
                interface
            } else {
                self.classes.get(&owner)?
            };
            return Ok((owner, &owner.methods[index]));
        }
        match joint_abstract_methods(self.classes, &[interface])? {
            AbstractMethods::One(owner, method) => {
                if bound
                    && let Some(index) = owner.methods.iter().position(|m| std::ptr::eq(m, method))
                {
                    self.classes
                        .functional_cache
                        .update(&interface.name, |entry| {
                            *entry = (key, owner.name.clone(), index);
                        });
                }
                Ok((owner, method))
            }
            AbstractMethods::None => Err(format!("{} has no abstract method", interface.name)),
            AbstractMethods::Conflicting(methods) => {
                let plain = clashes::descriptor_conflict(self.classes, interface, &methods, false)?;
                if let Some(site) = site
                    && self.pool.emitting
                    && !self.probing_types
                    && self.diagnostics.is_none()
                {
                    return Err(self.classes.plain_error(site, plain, || {
                        format!(
                            "compiler.err.prob.found.req: {}",
                            clashes::descriptor_conflict(self.classes, interface, &methods, true)
                                .unwrap_or_default()
                        )
                    }));
                }
                Err(plain)
            }
            AbstractMethods::Multiple => {
                Err(format!("{} has multiple abstract methods", interface.name))
            }
        }
    }

    /// Raw javac diagnostic when `target` is not a functional interface.
    pub(super) fn invalid_functional_component(&self, bounds: &[Type]) -> Result<Option<String>> {
        if self.classes.compiler_level >= 23 {
            for bound in bounds {
                let class = self.object(bound.clone())?;
                if class.flags & (INTERFACE | ANNOTATION) != INTERFACE {
                    let name = crate::diagnostics::TypePrinter::new(self.classes).print(bound);
                    return Ok(Some(format!(
                        "(compiler.misc.bad.intersection.target.for.functional.expr: (compiler.misc.not.an.intf.component: {name}))"
                    )));
                }
            }
        }
        Ok(None)
    }

    pub(super) fn functional_target_problem(&self, target: &Type) -> Result<Option<String>> {
        let not_functional = || {
            let name = match target {
                Type::Capture(_) => "<captured wildcard>".into(),
                // javac names the type's symbol, which is `Array` for every array type.
                Type::Array(..) => "Array".into(),
                _ => crate::diagnostics::TypePrinter::new(self.classes).print(target),
            };
            Ok(Some(format!(
                "(compiler.misc.not.a.functional.intf: {name})"
            )))
        };
        if matches!(target, Type::Variable(..) | Type::Capture(_)) {
            return not_functional();
        }
        if let Type::Intersection(bounds) = target {
            if let Some(reason) = self.invalid_functional_component(bounds)? {
                return Ok(Some(reason));
            }
            if self.functional_descriptor(target, None).is_ok() {
                return Ok(None);
            }
            // javac looks for the descriptor of a synthetic interface extending the bounds.
            let mut interfaces = vec![];
            for bound in bounds {
                if let Some(name) = bound.class_name()
                    && name != "java/lang/Object"
                {
                    interfaces.push(self.classes.get(&name)?);
                }
            }
            let reason = match joint_abstract_methods(self.classes, &interfaces)? {
                AbstractMethods::None => "no.abstracts",
                AbstractMethods::Multiple => "incompatible.abstracts",
                _ => return not_functional(),
            };
            let symbol = crate::diagnostics::TypePrinter::new(self.classes).print(target);
            return Ok(Some(format!(
                "(compiler.misc.not.a.functional.intf.1: {symbol}, (compiler.misc.{reason}: kindname.interface, {symbol}))"
            )));
        }
        let Some(name) = target
            .class_name()
            .filter(|_| !matches!(target, Type::Array(..)))
        else {
            return not_functional();
        };
        let interface = self.classes.get(&name)?;
        if interface.flags & INTERFACE == 0 {
            return not_functional();
        }
        functional_problem(self.classes, interface, raw_use(target, interface))
    }

    fn report_unknown_reference_qualifier(&mut self, base: &Expr, name: &str) -> Result<bool> {
        if self.probing_types {
            return Ok(false);
        }
        let mut pool = Pool::default();
        let mut probe = self.type_probe(&mut pool);
        // javac attributes the qualifier of `::new` as a type only.
        if name == "<init>" && !matches!(base, Expr::TypeQualifier(..) | Expr::Super(..)) {
            if let Err(ReceiverError::Qualifier(error)) = probe.reference_receiver(base, name) {
                self.attribution_error(error.offset, error.kind);
                return Ok(true);
            }
            return Ok(false);
        }
        match probe.qualifier(base, QualifierMode::Diagnose)? {
            Qualifier::Missing(offset, error) => {
                self.attribution_error(offset, error);
                Ok(true)
            }
            Qualifier::Value(()) if probe.expr(base).is_ok() && probe.failed_value(base) => {
                self.diagnose_argument_expressions(std::slice::from_ref(base), false);
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    /// Reports an invalid functional target at its source position and pushes the target type's
    /// default value.
    pub(super) fn report_functional_target(
        &mut self,
        target: &Type,
        offset: usize,
        receiver: Option<(&Expr, &str)>,
    ) -> Result<bool> {
        if self.diagnostics.is_none() || self.probing_types {
            return Ok(false);
        }
        if self.classes.erroneous_type(target)? {
            self.failed_value_site = Some(offset);
            self.code.op(0x01, 1);
            return Ok(true);
        }
        let Some(message) = self.functional_target_problem(target)? else {
            return Ok(false);
        };
        if let Some((base, name)) = receiver
            && self.report_unknown_reference_qualifier(base, name)?
        {
            self.code.default_value(target);
            return Ok(true);
        }
        self.case_error(offset, BodyError::FunctionalTarget(message))?;
        self.code.default_value(target);
        Ok(true)
    }

    /// Check the synthetic implementation class and find the bridges the lambda factory must
    /// generate.
    pub(super) fn implementation_bridges(
        &mut self,
        interfaces: &[&'a Class],
        sam: &Method,
        target: &Type,
        site: usize,
    ) -> Result<(Vec<String>, bool)> {
        let key = match interfaces {
            [interface] if self.classes.hierarchy_bound() => Some((
                &interface.name,
                [
                    std::ptr::from_ref(*interface) as usize,
                    std::ptr::from_ref(sam) as usize,
                ],
            )),
            _ => None,
        };
        let known = key.and_then(|(name, at)| {
            self.classes.bridge_cache.find(name, |(known, bridges)| {
                (*known == at).then(|| bridges.clone())
            })
        });
        let check = self.pool.emitting && !self.probing_types;
        if !check && let Some(bridges) = known {
            return Ok((bridges, false));
        }
        let closure = functional_closure(self.classes, interfaces)?;
        let invalid =
            check && self.check_object_implementation(&closure, target, Some(sam), site)?;
        if check && !invalid {
            self.synthetic_implementation_warnings(&closure, target, sam, site);
        }
        if let Some(bridges) = known {
            return Ok((bridges, invalid));
        }
        let candidates = functional_candidates(self.classes, &closure, false)?.unwrap_or_default();
        let mut kept: Vec<(&Class, &Method)> = vec![];
        'candidates: for (owner, method, _) in candidates {
            let descriptor = method.descriptor();
            for (prior_owner, prior) in &kept {
                if prior.descriptor() == descriptor
                    || prior_owner.name != owner.name
                        && self.classes.is_subtype(&prior_owner.name, &owner.name)?
                        && (prior_owner.source.is_some()
                            || prior_owner
                                .methods
                                .iter()
                                .any(|m| m.name == method.name && m.descriptor() == descriptor))
                {
                    continue 'candidates;
                }
            }
            kept.push((owner, method));
        }
        let own = sam.descriptor();
        let mut bridges: Vec<String> = vec![];
        for (_, method) in kept {
            let descriptor = method.descriptor();
            if descriptor != own && !bridges.contains(&descriptor) {
                bridges.push(descriptor);
            }
        }
        if let Some((name, at)) = key {
            self.classes.bridge_cache.update(name, |entry| {
                *entry = (at, bridges.clone());
            });
        }
        Ok((bridges, invalid))
    }

    pub(super) fn check_intersection_implementation(
        &mut self,
        target: &Type,
        site: usize,
        operand: usize,
    ) -> Result<()> {
        if self.pool.emitting
            && !self.probing_types
            && let Type::Intersection(bounds) = target
        {
            // javac's `checkIntersection` runs `checkClassBounds`.
            let mut conflict = None;
            let raw = self.diagnostics.is_some();
            hierarchy::check_interface_bounds(self.classes, bounds, raw, |m| conflict = Some(m))?;
            if let Some(message) = conflict {
                return self.case_error(site, BodyError::MethodDeclaration(message));
            }
            // javac attributes the intersection as a class: its inherited methods must agree.
            let package = self.class.name.rsplit_once('/').map_or("", |(p, _)| p);
            if let Some(message) =
                clashes::bound_conflict(site, self.classes, bounds, package, raw)?
            {
                // javac's `checkIntersection` checks the bounds before attributing the class.
                self.classes
                    .attribution_after
                    .borrow_mut()
                    .insert(site, operand);
                return self.case_error(site, BodyError::MethodDeclaration(message));
            }
        }
        if self.pool.emitting
            && !self.probing_types
            && let Type::Intersection(bounds) = target
            && let Ok(interfaces) = self.intersection_interfaces(bounds)
        {
            let closure = functional_closure(self.classes, &interfaces)?;
            self.check_object_implementation(&closure, target, None, site)?;
        }
        Ok(())
    }

    /// javac checks the descriptor, as the method of a synthetic class, against the abstract
    /// methods it implements.
    fn synthetic_implementation_warnings(
        &self,
        closure: &[(&Class, Type)],
        target: &Type,
        sam: &Method,
        site: usize,
    ) {
        let Some((owner, _)) = closure
            .iter()
            .find(|(c, _)| c.methods.iter().any(|m| std::ptr::eq(m, sam)))
        else {
            return;
        };
        // javac's descriptor throws the intersection of the thrown types, which every
        // abstract method allows.
        let sam = &Method {
            exceptions: Default::default(),
            ..sam.clone()
        };
        let outermost = self.class.name.split('$').next().unwrap_or_default();
        let outermost = outermost.replace('/', ".");
        let labels = [
            format!("compiler.misc.anonymous.class: {outermost}$"),
            format!("<anonymous {outermost}$>"),
        ];
        for (other, _) in closure {
            for method in &other.methods {
                if !(std::ptr::eq(*other, *owner) && method.descriptor() == sam.descriptor())
                    && method.name == sam.name
                    && method.flags & (STATIC | ABSTRACT) == ABSTRACT
                {
                    clashes::synthetic_implementation_warnings(
                        self.classes,
                        target,
                        site,
                        (owner, sam),
                        (other, method),
                        [&labels[0], &labels[1]],
                    );
                }
            }
        }
    }

    fn check_object_implementation(
        &mut self,
        closure: &[(&Class, Type)],
        target: &Type,
        sam: Option<&Method>,
        site: usize,
    ) -> Result<bool> {
        let mut conflicts = Vec::new();
        for (owner, _) in closure {
            for method in owner.methods.iter().rev() {
                if method.flags & (STATIC | PRIVATE | 0x0040) != 0
                    || !method.params.is_empty()
                    || !matches!(method.name.as_str(), "clone" | "finalize")
                    || sam.is_some_and(|sam| {
                        method.flags & ABSTRACT != 0
                            || sam.name == method.name && sam.params.is_empty()
                    })
                {
                    continue;
                }
                let object = self.classes.get("java/lang/Object")?;
                let Some(implementation) = object.methods.iter().find(|m| {
                    m.name == method.name && m.params.is_empty() && m.flags & PROTECTED != 0
                }) else {
                    continue;
                };
                if let Some(message) = clashes::inherited_override_problem(
                    self.classes,
                    target,
                    None,
                    (object, implementation),
                    (owner, method),
                    self.diagnostics.is_some(),
                ) {
                    conflicts.push((*owner, message));
                    break;
                }
            }
        }
        if conflicts.len() > 1 {
            let mut ranks = HashMap::default();
            conflicts.sort_by_cached_key(|(owner, _)| {
                (
                    std::cmp::Reverse(types::hierarchy_rank(self.classes, &owner.name, &mut ranks)),
                    self.classes.qualified_name(&owner.name),
                )
            });
        }
        if let Some((_, message)) = conflicts.into_iter().next() {
            if self.diagnostics.is_some() {
                self.case_error(site, BodyError::MethodDeclaration(message))?;
            } else {
                self.classes
                    .plain_attr
                    .borrow_mut()
                    .push((site, Some(site), message.into()));
            }
            return Ok(true);
        }
        Ok(false)
    }

    pub(super) fn non_wildcard_target<'t>(&self, target: &'t Type) -> Cow<'t, Type> {
        let Type::Parameterized(name, args) = target else {
            return Cow::Borrowed(target);
        };
        if target.direct_wildcard().is_none() {
            return Cow::Borrowed(target);
        }
        let formals = self
            .classes
            .get(name)
            .ok()
            .and_then(|class| class.signature.as_deref())
            .and_then(crate::signature::formals);
        let empty = crate::signature::Bindings::default();
        let args = args
            .iter()
            .enumerate()
            .map(|(i, arg)| {
                // A failed inference can leave `? super ?` or `? extends ?`, which ground like `?`.
                let arg = match arg {
                    Type::Super(bound) | Type::Extends(bound) if **bound == Type::Wildcard => {
                        &Type::Wildcard
                    }
                    _ => arg,
                };
                if !matches!(arg, Type::Wildcard | Type::Extends(_)) {
                    return match arg {
                        // A wildcard for a variable in `? super A` is used by its upper bound.
                        Type::Super(lower) => match &**lower {
                            Type::Extends(upper) => (**upper).clone(),
                            lower => lower.clone(),
                        },
                        other => other.clone(),
                    };
                }
                let bounds = formals
                    .as_ref()
                    .and_then(|(params, _)| params.get(i))
                    .and_then(|(_, bounds)| {
                        bounds
                            .iter()
                            .map(|s| crate::signature::ty(&mut &**s, &empty))
                            .collect::<Option<Vec<_>>>()
                    });
                match (arg, bounds) {
                    (Type::Extends(upper), Some(mut bounds)) => {
                        bounds.retain(|b| !matches!(b, Type::Object(n) if n == "java/lang/Object"));
                        bounds.push((**upper).clone());
                        types::glb(self.classes, bounds)
                            .non_error()
                            .unwrap_or_else(|| (**upper).clone())
                    }
                    (Type::Extends(upper), None) => (**upper).clone(),
                    (_, bounds) => Type::from_bounds(bounds.unwrap_or_default()),
                }
            })
            .collect();
        Cow::Owned(Type::Parameterized(name.clone(), args))
    }

    pub(super) fn invalid_raw_functional_target(&self, target: &Type) -> Result<bool> {
        let Type::Object(name) = target else {
            return Ok(false);
        };
        let interface = self.classes.get(name)?;
        Ok(raw_use(target, interface) && !has_raw_descriptor(self.classes, interface)?)
    }

    pub(super) fn ground_target<'t>(
        &self,
        target: &'t Type,
    ) -> std::result::Result<Cow<'t, Type>, Type> {
        if self.classes.erroneous_type(target).unwrap_or(false) {
            return Ok(Cow::Borrowed(target));
        }
        let ground = self.non_wildcard_target(target);
        if let Cow::Owned(ty) = &ground
            && !self.valid_descriptor_component(ty).unwrap_or(false)
        {
            return Err(ground.into_owned());
        }
        Ok(ground)
    }

    pub(super) fn invalid_ground(&self, ground: &Type) -> String {
        let ty = crate::diagnostics::TypePrinter::new(self.classes).print(ground);
        format!("(compiler.misc.no.suitable.functional.intf.inst: {ty})")
    }

    pub(super) fn functional_signature(
        &self,
        target: &Type,
    ) -> Result<(&'a Method, Vec<Type>, Type)> {
        let descriptor = self.functional_descriptor(target, None)?;
        let ground = self
            .ground_target(descriptor.component)
            .map_err(|ty| self.invalid_ground(&ty))?;
        self.descriptor_signature(&descriptor, &ground)
    }

    fn descriptor_signature(
        &self,
        descriptor: &serialization::FunctionalDescriptor<'a, '_>,
        target: &Type,
    ) -> Result<(&'a Method, Vec<Type>, Type)> {
        let sam = descriptor.method;
        if self.raw_descriptor(descriptor, target)? {
            return Ok((
                sam,
                sam.params.iter().map(|(_, ty)| ty.erased()).collect(),
                sam.ret.erased(),
            ));
        }
        let (params, result) =
            generics::member_signature(self.classes, descriptor.owner, target, sam)?
                .unwrap_or_else(|| {
                    (
                        sam.params.iter().map(|(_, t)| t.clone()).collect(),
                        sam.ret.clone(),
                    )
                });
        Ok((sam, params, result))
    }

    fn raw_descriptor(
        &self,
        descriptor: &serialization::FunctionalDescriptor<'_, '_>,
        target: &Type,
    ) -> Result<bool> {
        let owner = descriptor.owner;
        if target.declared_name() == Some(&owner.name) {
            return Ok(raw_use(target, owner));
        }
        if !owner
            .signature
            .as_deref()
            .is_some_and(|s| s.starts_with('<'))
        {
            return Ok(false);
        }
        Ok(types::as_super(self.classes, target, &owner.name)?
            .is_some_and(|ty| raw_use(&ty, owner)))
    }

    pub(super) fn generic_lambda_reason(
        &self,
        target: &Type,
        sam: &Method,
        params: &[Type],
        result: &Type,
    ) -> Result<Option<String>> {
        if !sam.generic() {
            return Ok(None);
        }
        let descriptor = self.functional_descriptor(target, None)?;
        if self.raw_descriptor(&descriptor, descriptor.component)? {
            return Ok(None);
        }
        self.generic_lambda_diagnostic(&descriptor, target, params, result, true)
            .map(Some)
    }

    fn generic_lambda_diagnostic(
        &self,
        descriptor: &serialization::FunctionalDescriptor<'_, '_>,
        target: &Type,
        params: &[Type],
        result: &Type,
        raw: bool,
    ) -> Result<String> {
        let sam = descriptor.method;
        let signature = sam
            .binary_signature
            .as_deref()
            .ok_or("missing generic descriptor")?;
        let (formals, _) =
            crate::signature::formals(signature).ok_or("invalid generic descriptor")?;
        let mut printer = crate::diagnostics::TypePrinter::new(self.classes).qualified(raw);
        let names = formals
            .iter()
            .map(|(n, _)| *n)
            .collect::<Vec<_>>()
            .join(",");
        let prefix = if self.classes.compiler_level >= 24 {
            String::new()
        } else {
            format!("<{names}>")
        };
        let function = format!(
            "{prefix}({}){}",
            printer.print_types(params),
            printer.print(result)
        );
        let symbol = if let Type::Intersection(_) = target {
            printer.print(target)
        } else {
            let name = printer.print(&target.erased());
            if raw {
                name
            } else {
                name.rsplit('.').next().unwrap_or(&name).into()
            }
        };
        Ok(if raw {
            format!(
                "(compiler.misc.invalid.generic.lambda.target: {function}, kindname.interface, {symbol})"
            )
        } else {
            let owner = descriptor.owner;
            let ground = self
                .ground_target(descriptor.component)
                .unwrap_or_else(Cow::Owned);
            let variables = types::bindings(
                self.classes,
                owner,
                &types::as_super(self.classes, &ground, &owner.name)?
                    .unwrap_or_else(|| ground.into_owned()),
            )?;
            let declared = crate::signature::scoped_parameters(signature, &|name| {
                variables.get(name).cloned()
            })
            .unwrap_or_default();
            let clauses = crate::diagnostics::where_clauses::WhereClauses::plain_descriptor(
                self.classes,
                owner,
                sam,
                &declared,
            );
            let interface = crate::messages::kind(false, "interface");
            let target = msg!("compiler.misc.invalid.generic.lambda.target", function, interface, symbol);
            format!("{}{clauses}", msg!("compiler.err.prob.found.req", target))
        })
    }

    fn valid_descriptor_component(&self, target: &Type) -> Result<bool> {
        let Type::Parameterized(name, args) = target else {
            return Ok(true);
        };
        let class = self.classes.get(name)?;
        let Some((formals, _)) = class
            .signature
            .as_deref()
            .and_then(crate::signature::formals)
        else {
            return Ok(false);
        };
        if formals.len() != args.len() {
            return Ok(false);
        }
        // Inference checks the bounds of its own variables (JLS 18.3).
        Ok(!infer::proper(target) || invalid_type_bound(self.classes, target, &formals).is_none())
    }

    fn descriptor_at(
        &mut self,
        descriptor: &serialization::FunctionalDescriptor<'a, '_>,
        target: &Type,
        component: &Type,
        offset: usize,
        argument: bool,
    ) -> Result<Option<(&'a Method, Vec<Type>, Type)>> {
        let bounds = match target {
            Type::Intersection(bounds) => bounds.as_slice(),
            ty => std::slice::from_ref(ty),
        };
        let mut parts = Cow::Borrowed(bounds);
        let mut index = 0;
        for (i, bound) in bounds.iter().enumerate() {
            let ty = if std::ptr::eq(bound, descriptor.component) {
                index = i;
                component
            } else {
                bound
            };
            let ground = self.non_wildcard_target(ty);
            if !std::ptr::eq(bound, ground.as_ref()) {
                parts.to_mut()[i] = ground.into_owned();
            }
        }
        let wildcard = component.direct_wildcard().is_some();
        if !self.probing_types || wildcard {
            for part in parts.iter() {
                if !self.valid_descriptor_component(part)? {
                    let invalid = if matches!(target, Type::Intersection(_)) {
                        Type::Intersection(parts.into_owned())
                    } else {
                        part.clone()
                    };
                    if wildcard && (argument || self.probing_types) {
                        return Err(self.invalid_ground(&invalid));
                    }
                    self.case_error(offset, BodyError::InvalidFunctionalGround(invalid))?;
                    self.code.op(0x01, 1);
                    return Ok(None);
                }
            }
        }
        self.descriptor_signature(descriptor, &parts[index])
            .map(Some)
    }

    fn check_functional_access(
        &mut self,
        target: &Type,
        params: &[Type],
        result: &Type,
        exceptions: &[Type],
        offset: usize,
        after: usize,
    ) -> Result<()> {
        if self.pool.emitting && !self.probing_types {
            for ty in params
                .iter()
                .chain([result])
                .chain(exceptions)
                .chain([target])
            {
                if let Some(error) = self.type_access_error(ty, TypeAccess::Inferred)? {
                    self.ordered_attribution_error(after, offset, error);
                    break;
                }
            }
        }
        Ok(())
    }

    /// Since javac 24, Lower rewrites enclosing instance references in a constructor body
    /// to its synthetic parameter before LambdaToMethod collects captures. Initializers are
    /// lowered separately and still read the enclosing instance through the field.
    fn constructor_outer_parameter(&self) -> Option<&'static str> {
        if self.classes.compiler_level < 24
            || self.before_super
            || self.lexical_method.name != "<init>"
            || self.initializing_field.is_some()
            || self.in_initializer_block
            || self.class.outer_instance().is_none()
        {
            return None;
        }
        let name = if self.method.name == "<init>" {
            "<outer>"
        } else {
            "<capture:<outer>>"
        };
        self.slot(name).map(|_| name)
    }

    fn observe_lambda_receivers(
        &self,
        lambda: &Lambda,
        target: &Type,
        argument: bool,
    ) -> Option<Vec<(usize, String)>> {
        let owners = std::cell::RefCell::new(Vec::new());
        let mut pool = Pool::default();
        let mut probe = self.type_probe(&mut pool);
        probe.lexical_method = self.lexical_method;
        probe.lambda_receivers = ReceiverUses::Observe(&owners);
        probe.lambda(lambda, target, argument).ok()?;
        let mut uses = owners.into_inner();
        uses.sort_by_key(|(site, _)| *site);
        Some(uses)
    }

    fn declare_virtual_capture(&mut self, name: &str, ty: &Type) -> Result<()> {
        let max_locals = self.code.max_locals;
        self.declare(name, ty)?;
        self.code.max_locals = max_locals;
        self.virtual_locals.insert(name.to_owned(), self.locals.len() - 1);
        Ok(())
    }

    pub(super) fn load_lambda_local(&mut self, name: &str, slot: usize, ty: &Type) -> Result<()> {
        if self.virtual_locals.contains_key(name) && self.lambda_inputs.contains_key(name) {
            // The discarded operand may still have to type-check or contribute a frame
            // on an unreachable edge. There is no parameter slot to read on this path.
            self.code.default_value(ty);
            Ok(())
        } else {
            self.code.load(slot, ty)
        }
    }

    fn lambda_receiver(
        &self,
        lambda: &Lambda,
        target: &Type,
        argument: bool,
    ) -> Result<LambdaReceiver> {
        if lambda.names.contains_key("this")
            || self.classes.compiler_level < 24 && lambda.names.contains_key("<local class>")
        {
            return Ok(LambdaReceiver::Required);
        }
        let mut instance = false;
        let mut overloaded = false;
        for (method, arity) in &lambda.unqualified_calls {
            match self.call_receiver(method, *arity)? {
                CallReceiver::Instance => {
                    instance = true;
                    break;
                }
                CallReceiver::Overloaded => overloaded = true,
                CallReceiver::Static => {}
            }
        }
        let mut fields = Vec::new();
        let mut lowered_fields = Vec::new();
        for name in lambda.names.keys() {
            if let Some(class) = name.strip_prefix("<new>") {
                let class = match self.classes.find(class)? {
                    Some(class) => Some(class),
                    None => self
                        .type_name(class)
                        .ok()
                        .and_then(|binary| self.classes.find(&binary).ok().flatten()),
                };
                if class.is_none_or(|c| c.outer_instance().is_some()) {
                    return Ok(LambdaReceiver::Required);
                }
                // javac's `visitNewClass` captures `this` for a local class created inside it.
                if let Some(class) = class
                    && self.captures_via_this(class)?
                {
                    return Ok(LambdaReceiver::Required);
                }
                continue;
            }
            if !lambda.params.contains(name)
                && self.slot(name).is_none()
                && let Some(f) = self.lexical_field(name)?
                && f.capture.is_none()
                && f.field.flags & STATIC == 0
            {
                if self.classes.compiler_level < 24 || f.field.constant.get().is_none() {
                    fields.push(name.as_str());
                } else if f.receiver.name == self.class.name {
                    // Lower substitutes simple constant names reached through an enclosing
                    // instance. A field on this receiver still counts, even when inherited.
                    lowered_fields.push(name.as_str());
                }
            }
        }
        if !fields.is_empty() {
            let reads =
                local_classes::lambda_reads(self.classes, self.class, lambda, fields.iter().copied())?;
            if !reads.names.is_empty() {
                if self.classes.compiler_level < 24 || !reads.has_condition || reads.has_class {
                    return Ok(LambdaReceiver::Required);
                }
                lowered_fields.extend(fields);
            }
        }
        if !lowered_fields.is_empty()
            && !local_classes::lambda_lowered_reads(self, lambda, lowered_fields)?.is_empty()
        {
            return Ok(LambdaReceiver::Required);
        }
        // A static overload may have the same arity as an instance method.
        // Observe the selected receivers only when nothing else captures this.
        if !instance && !overloaded {
            return Ok(LambdaReceiver::None);
        }
        if self.probing_types
            || self.before_super
            || !matches!(self.lambda_receivers, ReceiverUses::None)
        {
            return Ok(LambdaReceiver::Required);
        }
        let discarded =
            if self.classes.compiler_level >= 24 && !lambda.names.contains_key("<local class>") {
                local_classes::discarded_calls(self, lambda)?
            } else {
                HashSet::default()
            };
        if instance && discarded.is_empty() {
            return Ok(LambdaReceiver::Required);
        }
        let Some(uses) = self.observe_lambda_receivers(lambda, target, argument) else {
            return Ok(LambdaReceiver::Required);
        };
        if !uses.is_empty() && uses.iter().all(|(site, _)| discarded.contains(site)) {
            return Ok(LambdaReceiver::Pruned(uses));
        }
        Ok(if instance || !uses.is_empty() {
            LambdaReceiver::Required
        } else {
            LambdaReceiver::None
        })
    }

    /// javac's `currentlyInClass`: the lambda is inside `class`, whose captured variables Lower
    /// then reads through `this`.
    fn in_referenced_class(&self, class: &Class) -> bool {
        self.class.name == class.name || self.class.lexically_within(class)
    }

    /// A local class created inside itself, whose captured variables a lambda reads through `this`
    /// when LambdaToMethod runs before Lower (javac 22 and earlier).
    fn captures_via_this(&self, class: &Class) -> Result<bool> {
        Ok(self.classes.compiler_level < 24
            && self.in_referenced_class(class)
            && self.classes.is_lexically_local(class)?)
    }

    // Before Lower, javac 21 also captures free variables of the constructed
    // class that will ultimately be read via the enclosing instance.
    fn constructor_lambda_captures(&self, class: &'a Class) -> Result<Vec<&'a Capture>> {
        let mut captures: Vec<_> = class.local_captures().collect();
        let Some(local) = &class.local else {
            return Ok(captures);
        };
        if self.classes.compiler_level >= 24
            || class.outer_instance() != Some(&self.class.name)
            || self.class.local_captures().next().is_none()
        {
            return Ok(captures);
        }
        // Resolve shadowing where the class was declared. A constant from that
        // method hides the enclosing variable without needing a capture field.
        let mut visible = HashMap::default();
        for c in self.class.local_captures() {
            visible.insert(
                c.local.as_str(),
                local_classes::declaring_class(&c.variable),
            );
        }
        for constant in local.constants.get().into_iter().flatten() {
            visible.remove(constant.name.as_str());
        }
        for c in &captures {
            visible.insert(
                c.local.as_str(),
                local_classes::declaring_class(&c.variable),
            );
        }
        let (_, free) = local_classes::free_variables(self.classes, class, &visible, vec![])?;
        let mut enclosing = self
            .class
            .local_captures()
            .filter(|c| free.contains_key(&c.variable))
            .peekable();
        if enclosing.peek().is_some() {
            captures.extend(enclosing);
            captures.sort_by_key(|c| free.get_index_of(&c.variable).unwrap_or(usize::MAX));
        }
        Ok(captures)
    }

    fn call_receiver(&self, name: &str, arity: usize) -> Result<CallReceiver> {
        let Some(scope) = self.lexical_method_owner(name)? else {
            return Ok(CallReceiver::Static);
        };
        let parents = self.classes.superclasses(&scope.name)?;
        let interfaces = types::interfaces(scope, &parents, self.classes)?;
        let mut instance = false;
        let mut static_method = false;
        for owner in std::iter::once(scope)
            .chain(parents.iter().copied())
            .chain(interfaces)
            .chain(self.classes.find("java/lang/Object")?)
        {
            for m in &owner.methods {
                if m.name == name
                    && (m.params.len() == arity
                        || m.flags & VARARGS != 0 && m.params.len() <= arity + 1)
                    && hierarchy::method_in_scope(m, owner, scope, &parents)
                {
                    instance |= m.flags & STATIC == 0;
                    static_method |= m.flags & STATIC != 0;
                    if instance && static_method {
                        return Ok(CallReceiver::Overloaded);
                    }
                }
            }
        }
        Ok(if instance {
            CallReceiver::Instance
        } else {
            CallReceiver::Static
        })
    }

    pub(super) fn poly_void_error(&self, expr: &Expr) -> Option<VoidTargetError> {
        match expr {
            Expr::Conditional(_, yes, no, _) if !infer::standalone_conditional(self, yes, no) => {
                Some(VoidTargetError::Conditional)
            }
            Expr::Switch(_) => Some(VoidTargetError::Switch),
            Expr::Lambda(_) | Expr::MethodReference(..) | Expr::ArrayConstructor(..) => {
                Some(VoidTargetError::Functional)
            }
            _ => None,
        }
    }

    pub(super) fn recover_lambda_body(&mut self, lambda: &Lambda, inputs: &[Type]) {
        if self.probing_types || self.diagnostics.is_none() {
            return;
        }
        self.check_untyped_lambda_body(lambda, inputs);
    }

    pub(super) fn check_untyped_lambda_body(&mut self, lambda: &Lambda, inputs: &[Type]) -> bool {
        let mut errors = vec![];
        let plain = self.diagnostics.is_none();
        let mut pool = if plain { Pool::emitting() } else { Pool::default() };
        // A recovery descriptor has no return constraint and permits any thrown exception.
        let mut method = lambda_method(
            "<lambda>".into(),
            self.method.flags & STATIC != 0,
            Type::Null,
            self.method,
        );
        method.exceptions = vec!["java/lang/Throwable".into()].into();
        let mut probe = self.type_probe(&mut pool);
        probe.method = &method;
        probe.trace_resolution = self.trace_resolution;
        probe.lexical_method = self.lexical_method;
        probe.probing_types = false;
        if !plain {
            probe.diagnostics = Some(&mut errors);
        }
        probe.capture_context = CaptureKind::Lambda;
        probe.lambda_site = Some(lambda.offset);
        let inputs = if lambda.explicit_types.is_empty() {
            inputs
        } else {
            &lambda.explicit_types
        };
        for (i, name) in lambda.params.iter().enumerate() {
            let index = probe.locals.len();
            if probe
                .declare_validated_at(
                    name,
                    inputs.get(i).unwrap_or(&Type::Null),
                    Some(lambda.parameter_offsets[i]),
                )
                .is_err()
            {
                break;
            }
            if i >= inputs.len() || lambda.erroneous_parameters.contains(&i) {
                probe.mark_erroneous_local(index);
            }
        }
        let checked = match &lambda.body {
            LambdaBody::Value(body) => {
                let _ = probe.check_erroneous_initializer(&body.expr);
                true
            }
            LambdaBody::Block(stmts) => probe.block(stmts).is_ok(),
        };
        if let Some(out) = self.diagnostics.as_deref_mut() {
            out.append(&mut errors);
        }
        checked
    }

    pub(super) fn lambda(&mut self, lambda: &Lambda, target: &Type, argument: bool) -> Result<()> {
        self.lambda_with_array(lambda, target, argument, None)
    }

    pub(super) fn lambda_with_array(
        &mut self,
        lambda: &Lambda,
        target: &Type,
        argument: bool,
        site: Option<std::num::NonZeroUsize>,
    ) -> Result<()> {
        if self.report_functional_target(target, lambda.offset, None)? {
            if !self.classes.erroneous_type(target)? {
                self.recover_lambda_body(lambda, &[]);
            }
            return Ok(());
        }
        let functional = self.functional_target(target, lambda.offset)?;
        let component = functional.descriptor.component;
        let ground = generics::explicit_lambda_target(self, component, &lambda.explicit_types);
        // javac's instantiateFunctionalInterface for explicit parameters and a wildcard target.
        if ground.is_none()
            && self.diagnostics.is_some()
            && !self.probing_types
            && let Some((reason, _)) =
                generics::explicit_lambda_problem(self, component, &lambda.explicit_types)
        {
            if argument {
                return Err(reason);
            }
            self.attribution_error(lambda.offset, BodyError::FunctionalTarget(reason));
            self.code.op(0x01, 1);
            return Ok(());
        }
        let component = ground.as_ref().unwrap_or(component);
        let Some((sam, params, result)) = self.descriptor_at(
            &functional.descriptor,
            target,
            component,
            lambda.offset,
            argument,
        )?
        else {
            return Ok(());
        };
        // An implicit parameter may acquire an intersection when the
        // invocation target is incorporated. Check the inherited methods
        // only after selection, never while probing another overload.
        if self.pool.emitting && !self.probing_types && lambda.explicit_types.is_empty() {
            for param in &params {
                let Type::Intersection(bounds) = param else { continue; };
                // A generic parent can still constrain the returned parameter.
                // Its provisional intersection with another implicit input
                // is not a declared upper bound on that input.
                if self.generic_parent && param == &result
                    && params.iter().any(|other| matches!(other, Type::Variable(name, _)
                        if name.starts_with(crate::syntax::FRESH_VARIABLE)) && bounds.contains(other))
                {
                    continue;
                }
                let raw = self.diagnostics.is_some();
                let problem = if bounds.len() > 1 && matches!(bounds.first(), Some(Type::Variable(name, _))
                    if !name.starts_with(crate::syntax::FRESH_VARIABLE))
                {
                    Some(crate::diagnostics::DeclarationError::BoundAfterVariable.message(raw))
                } else {
                    let package = self.class.name.rsplit_once('/').map_or("", |(p, _)| p);
                    clashes::bound_conflict(lambda.offset, self.classes, bounds, package, raw)?
                };
                if let Some(message) = problem {
                    self.attribution_error(lambda.offset, BodyError::MethodDeclaration(message));
                    break;
                }
            }
        }
        if sam.generic() && !self.raw_descriptor(&functional.descriptor, component)? {
            let message = |raw| {
                self.generic_lambda_diagnostic(
                    &functional.descriptor,
                    target,
                    &params,
                    &result,
                    raw,
                )
            };
            let reason = message(true)?;
            if self.probing_types
                || argument && self.diagnostics.is_some()
                || !self.pool.emitting && self.diagnostics.is_none()
            {
                return Err(reason);
            }
            if self.diagnostics.is_some() {
                // javac's visitLambda attributes explicit parameters before getTargetInfo.
                if (!lambda.explicit_types.is_empty() || !lambda.erroneous_parameters.is_empty())
                    && let Some(&last) = lambda.parameter_offsets.last()
                {
                    let mut after = self.classes.attribution_after.borrow_mut();
                    after.insert(lambda.offset, last);
                }
                self.attribution_error(lambda.offset, BodyError::FunctionalTarget(reason));
            } else {
                let plain = message(false)?;
                self.classes.plain_attr_error(lambda.offset, plain, || {
                    format!("compiler.err.prob.found.req: {reason}")
                });
            }
            self.code.op(0x01, 1);
            return Ok(());
        }
        let wrong_arity = lambda.params.len() != params.len();
        // javac's isSameType takes `?` as `? extends Object`.
        let wrong_types = !lambda.explicit_types.is_empty()
            && !types::same_types(&lambda.explicit_types, &params);
        if functional.invalid_implementation && (wrong_arity || wrong_types) {
            self.code.op(0x01, 1);
            return Ok(());
        }
        let mut invalid_params = wrong_arity || wrong_types;
        if self.pool.emitting && !self.probing_types && lambda.explicit_types.is_empty() {
            for (ty, &site) in params.iter().zip(&lambda.parameter_type_offsets) {
                if ty.enclosed_by_variable(true) {
                    self.raw_enclosing_type(site);
                }
                // javac attributes the parameter's type as a tree, which loses an enclosing variable.
                invalid_params |= ty.enclosed_by_variable(false);
            }
        }
        if invalid_params {
            if self.probing_types || (!self.pool.emitting && self.diagnostics.is_none()) {
                return Err(msg!("compiler.misc.incompatible.arg.types.in.lambda"));
            }
            if wrong_arity && !lambda.params.is_empty() && lambda.explicit_types.is_empty() {
                // javac attributes erroneous explicit parameter types first.
                let order = if lambda.erroneous_parameters.is_empty() {
                    lambda.offset
                } else {
                    lambda
                        .parameter_offsets
                        .last()
                        .copied()
                        .unwrap_or(lambda.offset)
                };
                self.attribution_error(
                    lambda.offset,
                    BodyError::IncompatibleLambdaParameters(order),
                );
                self.code.op(0x01, 1);
                return Ok(());
            }
        }
        let mut descriptor_params = params.as_slice();
        if self.classes.compiler_level < 24
            && self.pool.emitting
            && !self.probing_types
            && lambda.explicit_types.is_empty()
        {
            if let Some(error) = self.argument_access_error(&params, TypeAccess::Inferred)? {
                self.attribution_error(
                    lambda.offset,
                    BodyError::ImplicitParameterType(Box::new(error)),
                );
            } else {
                descriptor_params = &[];
            }
        }
        if lambda.explicit_types.is_empty() {
            for (ty, &site) in params.iter().zip(&lambda.parameter_type_offsets) {
                self.warn_inferred_type(ty, site)?;
            }
        }
        for (name, offset) in lambda.params.iter().zip(&lambda.parameter_offsets) {
            if self.own_local(name).is_some() && !self.erroneous_local(name)
                || self.forbidden_locals.contains(name)
                || self
                    .inferring
                    .as_ref()
                    .is_some_and(|local| local.name() == name)
            {
                self.duplicate_local(name, *offset)?;
            }
        }
        let parameter = self.constructor_outer_parameter();
        let receiver =
            if self.method.flags & STATIC == 0 || self.before_super || parameter.is_some() {
                self.lambda_receiver(lambda, target, argument)?
            } else {
                LambdaReceiver::None
            };
        let needs_receiver = matches!(receiver, LambdaReceiver::Required);
        let needs_outer = self.before_super && needs_receiver;
        let observed = if needs_receiver
            && (needs_outer || parameter.is_some())
            && !self.probing_types
            && matches!(self.lambda_receivers, ReceiverUses::None)
        {
            self.observe_lambda_receivers(lambda, target, argument)
        } else {
            None
        };
        let receiver_uses = observed
            .as_deref()
            .filter(|_| needs_outer)
            .map(ReceiverUses::Lower)
            .unwrap_or(match &receiver {
                LambdaReceiver::Pruned(uses) => ReceiverUses::Pruned(uses),
                _ => self.lambda_receivers,
            });
        let ctor_outer = parameter.zip(observed.as_ref()).and_then(|(source, uses)| {
            let (site, _) = uses.iter().find(|(_, owner)| *owner != self.class.name)?;
            Some((*site, source))
        });
        let is_static = self.before_super
            || self.method.flags & STATIC != 0
            || !needs_receiver
            || ctor_outer.is_some()
                && observed
                    .as_ref()
                    .is_some_and(|uses| !uses.iter().any(|(_, owner)| *owner == self.class.name));
        let mut captures = vec![];
        let mut method_params = vec![];
        let mut constants = vec![];
        if !is_static {
            captures.push(self.load_this_slot()?);
        }
        // Captures in javac order, by first body occurrence and at `new` for local class captures.
        let mut used: Vec<String> = vec![];
        // Variables that classes created in the body capture.
        let mut created: HashSet<String> = HashSet::default();
        // Names that the body also declares, with the enclosing variable each means outside the
        // scope of its own. Only a variable from outside the class can share a name.
        let mut shared: HashMap<String, String> = HashMap::default();
        let mut declared = None;
        let mut variables: HashMap<String, String> = HashMap::default();
        let mut key = |this: &Self, name: &str, variable: &str| -> Result<String> {
            variables.insert(name.to_owned(), variable.to_owned());
            if !this.outside_variable(variable) {
                return Ok(name.to_owned());
            }
            if declared.is_none() {
                let names = local_classes::lambda_declares(this.classes, this.class, lambda)?;
                declared = Some(names);
            }
            if declared.as_ref().is_some_and(|names| !names.contains(name)) {
                return Ok(name.to_owned());
            }
            shared.insert(name.to_owned(), variable.to_owned());
            Ok(variable.to_owned())
        };
        // Merge the enclosing instance into ordinary captures at its first resolved
        // use. The first spelling of "this" can refer to a different receiver.
        let mut pending_outer = ctor_outer;
        for (name, offset) in &lambda.names {
            if let Some((site, source)) = pending_outer
                && site <= *offset
            {
                created.insert(source.to_owned());
                used.push(source.to_owned());
                pending_outer = None;
            }
            let mut captures: Vec<&Capture> = vec![];
            if let Some(binary) = name.strip_prefix("<new>") {
                if let Some(class) = self.classes.find(binary)?
                    && !self.captures_via_this(class)?
                {
                    captures.extend(self.constructor_lambda_captures(class)?);
                    // A class declared in the body has no captures yet. The names have its own.
                    let mut parent = class.parent.as_deref();
                    while captures.is_empty()
                        && class.local.is_some()
                        && let Some(name) = parent
                        && let Some(class) = self.classes.find(name)?
                    {
                        captures.extend(class.local_captures().collect::<Vec<_>>().into_iter().rev());
                        parent = class.parent.as_deref();
                    }
                }
            } else if let Some(binary) = name.strip_prefix("<super>") {
                // Lower runs first from 24 and creates the class with its superclass's captures,
                // reversed, before its own.
                if self.classes.compiler_level >= 24
                    && let Some(class) = self.classes.find(binary)?
                {
                    captures.extend(self.constructor_lambda_captures(class)?.into_iter().rev());
                }
            } else if let Some(member) = name.strip_prefix("<qnew>") {
                // A member class that copies its local class's captured variables.
                for class in self.classes.local_groups.values().flatten() {
                    if class.member_name.as_deref() == Some(member)
                        && let Some(copies) = class.copied_captures.get()
                    {
                        captures.extend(copies);
                    }
                }
            } else {
                used.push(match self.variable(name)? {
                    Some(variable) => key(self, name, &variable)?,
                    None => name.clone(),
                });
                continue;
            }
            for capture in captures {
                let name = local_classes::variable_name(&capture.variable);
                let name = match self.variable(name)? {
                    Some(variable) if variable == capture.variable => {
                        key(self, name, &capture.variable)?
                    }
                    _ => capture.variable.clone(),
                };
                created.insert(name.clone());
                used.push(name);
            }
        }
        if let Some((_, source)) = pending_outer {
            created.insert(source.to_owned());
            used.push(source.to_owned());
        }
        let mut seen = HashSet::default();
        let mut field_captures = HashMap::default();
        // Enclosing variables the body names, a local of this method with its slot.
        let mut outer = vec![];
        for name in used {
            if name == "this" || lambda.params.contains(&name) || !seen.insert(name.clone()) {
                continue;
            }
            let (ty, source, constant) = match self.slot(&name) {
                Some((slot, ty)) => {
                    let constant = self.local_constants.get(&*self.local_key(&name));
                    (ty, Ok(slot), constant)
                }
                // javac captures a local from an enclosing local class as a lambda parameter, read
                // here from `val$x`.
                None => {
                    let capture = match name.contains('@') {
                        true => self.enclosing_capture(&name)?.map(|(_, capture)| capture),
                        false => self.lexical_field(&name)?.and_then(|f| f.capture),
                    };
                    let Some(capture) =
                        capture.filter(|_| self.lexical_method.flags & STATIC == 0)
                    else {
                        continue;
                    };
                    // The body reports a variable it cannot reach.
                    if self.captured_in_static_class(capture)? {
                        continue;
                    }
                    (capture.field.ty.clone(), Err(capture), capture.field.constant.get())
                }
            };
            match constant {
                Some(value) => {
                    let unassigned = self.finals.unassigned.contains(&*self.local_key(&name));
                    constants.push((name, ty, value.clone(), unassigned));
                }
                None => outer.push((name, ty, source)),
            }
        }
        // A name in the body can be a variable the body declares, as in a class body.
        let reads = match outer.iter().all(|(name, ..)| created.contains(name)) {
            true => Default::default(),
            false => {
                let names = outer.iter().map(|(name, ..)| local_classes::variable_name(name));
                local_classes::lambda_reads(self.classes, self.class, lambda, names)?
            }
        };
        // Class captures enter at the creation site, independent of simple name reads.
        let lowered =
            if self.classes.compiler_level >= 24 && reads.has_condition && !reads.names.is_empty() {
                let names = reads.names.iter().map(String::as_str).collect();
                Some(local_classes::lambda_lowered_reads(self, lambda, names)?)
            } else {
                None
            };
        // An earlier use in a discarded branch no longer determines the capture
        // order. Leave implicit receivers and class captures at their creation sites.
        if let Some(names) = &lowered
            && !reads.has_class
            && names.len() > 1
            && outer.iter().all(|(name, _, source)| {
                source.is_ok() && !created.contains(name) && !name.contains('@')
            })
        {
            outer.sort_by_key(|(name, ..)| names.get_index_of(name));
        }
        let mut pruned = vec![];
        for (name, ty, source) in outer {
            if !created.contains(&name)
                && !reads.names.contains(local_classes::variable_name(&name))
            {
                continue;
            }
            if source.is_ok()
                && !created.contains(&name)
                && !name.contains('@')
                && lowered.as_ref().is_some_and(|names| !names.contains(&name))
            {
                pruned.push((name, ty));
                continue;
            }
            match source {
                Ok(slot) => self.load_lambda_local(&name, slot, &ty)?,
                Err(capture) => {
                    self.load_captured(capture)?;
                    field_captures.insert(name.clone(), capture);
                }
            }
            captures.push(ty.clone());
            let name = if name == "<outer>" {
                "<capture:<outer>>".into()
            } else {
                name
            };
            method_params.push((name, ty));
        }
        let captured_locals = method_params.len();
        if needs_outer {
            let uses = match receiver_uses {
                ReceiverUses::Lower(uses) => {
                    let start = uses.partition_point(|(site, _)| *site < lambda.offset);
                    let end = uses.partition_point(|(site, _)| *site <= lambda.body_end);
                    Some(&uses[start..end])
                }
                _ => None,
            };
            if self.classes.compiler_level < 24
                && let Some(uses) = uses
            {
                let mut seen = HashSet::default();
                for (_, owner) in uses {
                    if !seen.insert(owner.as_str()) {
                        continue;
                    }
                    self.load_lexical_this(self.classes.get(owner)?)?;
                    let name = format!("<enclosing:{owner}>");
                    let ty = Type::Object(owner.clone().into());
                    captures.push(ty.clone());
                    method_params.push((name, ty));
                }
            } else if uses.is_none_or(|uses| !uses.is_empty())
                && let Some((slot, ty)) = self
                    .slot("<outer>")
                    .filter(|_| self.method.name == "<init>")
                    .or_else(|| self.slot("<capture:<outer>>"))
            {
                self.code.load(slot, &ty)?;
                captures.push(ty.clone());
                method_params.push(("<capture:<outer>>".to_owned(), ty));
            }
        }
        let mut method = lambda_method("lambda$".into(), is_static, result.clone(), sam);
        method.flags |= self.method.flags & STRICTFP;
        let throws_target = if matches!(target, Type::Intersection(_)) {
            target
        } else {
            component
        };
        let lambda_throws = self.checked_functional_throws(throws_target, sam, lambda.offset)?;
        if let Some(types) = &lambda_throws
            && let Some(names) = generics::exception_names(types)
        {
            method.exceptions = names.into();
        }
        let capture_count = method_params.len();
        let parameter_types = if invalid_params && !lambda.explicit_types.is_empty() {
            &lambda.explicit_types
        } else {
            &params
        };
        method_params.extend(
            lambda
                .params
                .iter()
                .cloned()
                .zip(parameter_types.iter().cloned()),
        );
        method.params = method_params;
        method.parameter_annotations = lambda.parameter_annotations.to_vec().into();
        if method.parameter_slots() + i32::from(!is_static) > 255 {
            return Err("too many lambda parameters".into());
        }
        let erroneous_captures: Vec<String> = method.params[..capture_count]
            .iter()
            .map(|(name, _)| name)
            .filter(|name| self.erroneous_local(name))
            .cloned()
            .collect();
        let key = std::ptr::from_ref(lambda) as usize;
        let sam_owner = functional.descriptor.owner;
        let outer_name = ctor_outer
            .map(|_| self.classes.outer_field(self.class))
            .transpose()?;
        let mut serial = if functional.serializable() {
            let mut captured = Vec::with_capacity(captured_locals);
            for (name, ty) in &method.params[..captured_locals] {
                let variable = variables.get(name).unwrap_or(name);
                // Even when an outer lambda has already copied the field to a
                // parameter slot, javac 24+ names the capture after Lower.
                let field = if let Some(field) = field_captures.get(name) {
                    Some(*field)
                } else if self.classes.compiler_level >= 24
                    && matches!(self.capture_context, CaptureKind::Lambda)
                    && self.outside_variable(variable)
                {
                    self.enclosing_capture(variable)?.map(|(_, capture)| capture)
                } else {
                    None
                };
                captured.push(match field {
                    Some(capture) if self.classes.compiler_level >= 24 => {
                        (capture.field.name.clone(), ty.erased())
                    }
                    _ if name == "<capture:<outer>>" && let Some(field) = &outer_name => {
                        (field.clone(), ty.clone())
                    }
                    _ => (local_classes::variable_name(name).to_owned(), ty.clone()),
                });
            }
            Some(self.serial_lambda_prefix(LambdaOrigin::Expression, sam_owner, &captured))
        } else {
            None
        };
        // javac 24 assigns the name before translating the nested lambda body.
        let early_body = (self.classes.compiler_level >= 24).then(|| {
            self.prepare_synthetic(
                LambdaOrigin::Expression,
                key,
                (lambda.offset, lambda.body_end),
                &method,
                serial.take(),
            )
        });
        let mut own_locals = HashSet::with_capacity_and_hasher(
            self.locals.len() + self.forbidden_locals.len(),
            Default::default(),
        );
        for (i, (name, _)) in self.locals.iter().enumerate() {
            let captured = self.captured_variables.get(&i);
            if captured.is_some_and(|v| self.outside_variable(v)) {
                own_locals.remove(name);
            } else if !name.starts_with('<') {
                own_locals.insert(name.clone());
            }
        }
        let captured = method.params[..captured_locals].iter().map(|(name, _)| name).enumerate();
        let first_virtual = method.params.len();
        let virtual_names = pruned.iter().map(|(name, _)| name)
            .chain(constants.iter().map(|(name, ..)| name))
            .enumerate();
        let mut captured_variables = HashMap::default();
        let mut captured_names = HashMap::default();
        for (i, name) in captured.chain(virtual_names.map(|(i, name)| (first_virtual + i, name))) {
            let index = i + usize::from(!is_static);
            let plain = local_classes::variable_name(name);
            if shared.get(plain) == Some(name) {
                captured_names.insert(plain.to_owned(), index);
            }
            let variable = match name.contains('@') {
                true => Some(name.clone()),
                false => variables.remove(name),
            };
            captured_variables.extend(variable.map(|v| (index, v)));
        }
        let captured_keys: Vec<_> = method.params[..capture_count]
            .iter()
            .chain(&pruned)
            .map(|(name, _)| {
                let key = self.local_key(name).into_owned();
                (name, key, self.final_parameter(name))
            })
            .collect();
        if self.pool.emitting && !self.probing_types {
            // javac generates the lambda's method after the one that creates the lambda.
            let target = Type::Object(functional.class.clone().into());
            self.pool.descriptor(&descriptor(&captures, &target));
        }
        let mut uncaught = vec![];
        let mut inner = Context::new(self.class, self.classes, &method, self.pool);
        inner.code.lambda_site = Some(lambda.offset);
        inner
            .code
            .use_wide_jumps(wide::contains_lambda(self.class, lambda.offset));
        inner.method_owners = self.method_owners.clone();
        inner.uncaught = Some(&mut uncaught);
        inner.lambda_throws = lambda_throws.as_deref();
        inner.captured_variables = captured_variables;
        inner.captured_names = captured_names;
        inner.lambda_site = Some(lambda.offset);
        inner.fresh_array_site = site;
        inner.outermost_lambda = self.outermost_lambda.or(Some(lambda.offset));
        inner.defer_lambda_accesses();
        inner.lambda_argument = argument;
        inner.inferred_lambda = self.inferred_call;
        if self.classes.lint_try {
            for (name, key, _) in &captured_keys {
                if let Some(used) = self.resource_uses.get(key) {
                    inner.resource_uses.insert((*name).clone(), used.clone());
                }
            }
        }
        inner.lexical_method = self.lexical_method;
        inner.joint = self.joint.clone();
        inner.lambda_receivers = receiver_uses;
        inner.attribution_site = Some(lambda.offset);
        inner.probes = self.probes.clone();
        inner.diagnostics = self.diagnostics.as_deref_mut();
        if !is_static {
            inner.declare("this", &Type::Object(self.class.name.clone().into()))?;
        }
        for (i, (n, t)) in method.params.iter().enumerate() {
            let parameter = i.checked_sub(capture_count);
            let offset = parameter.and_then(|i| lambda.parameter_offsets.get(i).copied());
            // javac validates the inferred type of an implicit parameter at the parameter.
            if let Some(at) = offset.filter(|_| lambda.explicit_types.is_empty()) {
                let mut sites = vec![];
                if inner.diagnostics.is_some() {
                    super::outer_applications(t, at, &mut sites);
                }
                super::validate_type(t, self.classes, &mut sites.iter().peekable(), &mut inner.diagnostics)?;
            } else if parameter.is_some() {
                inner.check_declared_type(t, offset.map(TypeUseSite::At))?;
            }
            inner.declare_validated_at(n, t, offset)?;
            if parameter.is_some_and(|i| lambda.erroneous_parameters.contains(&i)) {
                inner.mark_erroneous_local(inner.locals.len() - 1);
            }
        }
        for name in &erroneous_captures {
            if let Some(index) = inner.locals.iter().rposition(|(n, _)| n == name) {
                inner.mark_erroneous_local(index);
            }
        }
        inner.probing_types = self.probing_types;
        if self.branch_call_errors.is_some() {
            inner.branch_call_errors = Some(Vec::new());
        }
        inner.recover_ambiguous_calls = self.recover_ambiguous_calls;
        inner.trace_resolution = self.trace_resolution;
        inner.before_super = self.before_super;
        inner.capture_context = CaptureKind::Lambda;
        inner.serial_access = if functional.serializable()
            && (self.classes.lint_serial || self.classes.warn_serial_access)
        {
            Some(crate::lint::serial::AccessScope::Lambda)
        } else {
            self.serial_access
        };
        inner.initializer_static = self.initializer_static;
        inner.initializing_field = self.initializing_field;
        if self.classes.compiler_level >= 24 {
            inner.declaring.clone_from(&self.declaring);
        }
        inner.inferring.clone_from(&self.inferring);
        inner.in_initializer_block = self.in_initializer_block;
        if inner.initializer_static.is_some() {
            inner.finals.definite.clone_from(&self.finals.definite);
            // A lambda may run repeatedly, even when created before a blank final is assigned.
            for field in &self.class.fields {
                if inner.tracks_final(field) {
                    inner.finals.possible.insert(field.name.clone());
                }
            }
        }
        for (name, ty) in &pruned {
            inner.declare_virtual_capture(name, ty)?;
        }
        for (name, key, final_parameter) in &captured_keys {
            let name = *name;
            inner.lambda_inputs.insert(name.clone(), Vec::new());
            if self.finals.unassigned.contains(key) || self.initializing.as_ref() == Some(name) {
                inner.finals.unassigned.insert(name.clone());
            }
            let final_kind = self.final_locals.get(key).map(|v| v.1).or_else(|| {
                final_parameter.then_some(AssignmentError::FinalParameter)
            });
            if let Some(kind) = final_kind {
                inner.final_locals.insert(name.clone(), (0, kind));
            }
        }
        inner.reused_addresses = self.reused_addresses.clone();
        inner.shared_addresses.clone_from(&self.shared_addresses);
        inner.taken_addresses.clone_from(&self.taken_addresses);
        inner.ignore_thrown = self.ignore_thrown;
        for offset in &lambda.parameter_offsets {
            for name in inner.reused_addresses.names(*offset) {
                inner.finals.unassigned.remove(name);
            }
        }
        for (name, ty, value, unassigned) in constants {
            inner.declare_virtual_capture(&name, &ty)?;
            // A case label can bypass a constant initializer. The lambda
            // still needs the same definite assignment check as a normal read.
            if unassigned {
                inner.finals.unassigned.insert(name.clone());
            }
            inner.local_constants.insert(name.clone(), value);
            inner
                .final_locals
                .insert(name.clone(), (0, AssignmentError::FinalLocal));
        }
        inner.forbidden_locals = own_locals;
        inner
            .forbidden_locals
            .extend(self.forbidden_locals.iter().cloned());
        let mut rejected_statement = false;
        // javac's TransPatterns wraps a lambda body with record accessors in one handler.
        let record_scope = inner.locals.len();
        inner.code.record_accessors = Some(Vec::new());
        let _lower = protected::enter_lambda(self.classes, self.class);
        match &lambda.body {
            LambdaBody::Value(value) => {
                let expr = &value.expr;
                let covered = inner.coverage_start();
                inner.hoist_expression(expr, value.offset);
                let start = inner.bound_value_site(expr).or(Some(lambda.body_offset));
                let mut line = inner.line_at(start);
                inner.code.mark_line(line);
                if result == Type::Void {
                    if let Some(offset) = lambda.statement_error {
                        let unknown_receiver = match expr {
                            Expr::MethodReference(base, name, ..) => {
                                inner.report_unknown_reference_qualifier(base, name)?
                            }
                            _ => false,
                        };
                        let why = inner.poly_void_error(expr);
                        let invalid_body = if why.is_none() {
                            let first = inner.diagnostic_count();
                            let ty = inner.expr(expr)?;
                            inner.discard(&ty);
                            inner.failed_value(expr) || inner.diagnostic_count() > first
                        } else {
                            unknown_receiver
                        };
                        if !invalid_body {
                            rejected_statement = argument;
                            let why = why.unwrap_or(VoidTargetError::Statement);
                            if invalid_params && !argument {
                                inner.attribution_error(
                                    offset,
                                    BodyError::VoidTarget(why, inner.lambda_site),
                                );
                            } else {
                                inner.case_error(
                                    offset,
                                    BodyError::VoidTarget(why, inner.lambda_site),
                                )?;
                            }
                        }
                    } else {
                        // LambdaToMethod makes a void lambda's expression an expression statement.
                        let ty = match expr {
                            Expr::Assign(lhs, rhs, _) => {
                                inner.assignment(lhs, rhs, None)?;
                                Type::Void
                            }
                            Expr::Increment(place, up, prefix, operator) => {
                                inner.increment(place, *up, *prefix, *operator, true)?
                            }
                            Expr::Compound(place, op, rhs, offset) => {
                                inner.compound(place, *op, rhs, *offset, true)?
                            }
                            _ => inner.invocation_expr(expr, CallContext::Discard)?,
                        };
                        match ty.width() {
                            1 => inner.code.op(0x57, -1),
                            2 => inner.code.op(0x58, -2),
                            _ => {}
                        }
                    }
                    if let Some(start) = inner.lambda_value_start(expr, start) {
                        line = inner.line_at(Some(start));
                        inner.code.set_first_line(line);
                    }
                } else {
                    let first = inner.diagnostic_count();
                    inner.converted_read = None;
                    inner.return_value(value, &result)?;
                    inner.wrap_lambda_returns(first, expr);
                    let read = inner.read_start(expr);
                    let converted = read.filter(|_| inner.converted_read == read);
                    if let Some(read) = inner
                        .erased_read_start(expr)
                        .or(converted)
                        .or_else(|| inner.lambda_value_start(expr, start))
                    {
                        line = inner.line_at(Some(read));
                        inner.code.set_first_line(line);
                    }
                }
                if result == Type::Void {
                    inner.cover_lambda_value(covered, value, None);
                }
                inner.emit_return_at(line)?;
                if result != Type::Void {
                    inner.cover_lambda_value(covered, value, Some(&result));
                }
            }
            LambdaBody::Block(stmts) => {
                let covered = inner.coverage_start();
                if inner.statements(stmts)? {
                    if result != Type::Void {
                        inner.case_error(
                            lambda.offset,
                            BodyError::MissingLambdaReturn(result.clone(), Some(lambda.offset)),
                        )?;
                        inner.code.default_value(&result);
                    } else {
                        // Gen ends the body block, with its handler, before the implicit return.
                        inner.finish_record_region(record_scope, true)?;
                    }
                    inner.source_line(Some(lambda.body_end));
                    inner.emit_return_at(None)?;
                }
                inner.cover_block(covered, Some(lambda.body_end), coverage::BLOCK);
                inner.finish_scoped_locals(0)?;
            }
        }
        inner.finish_record_region(record_scope, false)?;
        inner.finish_lambda_accesses(0);
        if let (Some(outer), Some(errors)) = (&mut self.branch_call_errors, inner.branch_call_errors.take()) {
            outer.extend(errors);
        }
        if let (Some(errors), Some(uncaught)) = (&mut inner.diagnostics, inner.uncaught.take()) {
            errors.append(uncaught);
        }
        self.unchecked_argument |= inner.unchecked_argument;
        self.flow_errors += inner.flow_errors;
        let code = inner.code;
        let writes = inner.reassigned;
        let write_sites = inner.lambda_input_writes;
        for (name, sites) in inner.lambda_inputs {
            // A capture from an enclosing local class is checked there and read as a field in the
            // lambda.
            if let Some(capture) = field_captures.get(&name) {
                let context = self.capture_context;
                for (offset, kind) in sites {
                    self.capture_context = kind;
                    let write = write_sites.contains(&offset);
                    self.capture_access(capture, Some(offset), write, !write);
                }
                self.capture_context = context;
                continue;
            }
            if writes.contains(&name) {
                self.mark_reassigned(&name)?;
            }
            if !sites.is_empty() {
                self.remember_capture(&name, sites.into_iter())?;
            }
        }
        self.lambda_input_writes.extend(write_sites);
        if invalid_params {
            if !rejected_statement {
                self.attribution_error(
                    lambda.offset,
                    BodyError::IncompatibleLambdaParameters(lambda.body_end),
                );
            }
            for ty in captures.iter().rev() {
                self.discard(ty);
            }
            self.code.op(0x01, 1);
            return Ok(());
        }
        self.check_functional_access(
            throws_target,
            descriptor_params,
            &result,
            lambda_throws.as_deref().unwrap_or_default(),
            lambda.offset,
            lambda.body_end,
        )?;
        for (name, _) in &mut method.params[..capture_count] {
            if let Some(end) = name.find('@') {
                name.truncate(end);
            }
        }
        let body = early_body.unwrap_or_else(|| {
            self.prepare_synthetic(
                LambdaOrigin::Expression,
                key,
                (lambda.body_end, lambda.body_end),
                &method,
                serial,
            )
        });
        let source = self.classes.source_output.as_ref().filter(|_| {
            self.pool.emitting && !self.probing_types && functional.alternate.is_none()
        });
        let signature = source.map(|_| method.clone());
        let member = self.shared_synthetic(
            body,
            method,
            code,
            (!functional.serializable()).then_some(lambda),
        )?;
        if let Some((output, mut method)) = source.zip(signature) {
            let mut owners = output.lambdas.borrow_mut();
            owners
                .entry(self.class.name.clone())
                .or_default()
                .entry(lambda.offset)
                .or_insert_with(|| {
                    method.name = member.parts().1;
                    crate::output::source::LoweredLambda {
                        expression: lambda.clone(),
                        method,
                        captures: capture_count,
                        target: target.clone(),
                        enclosing_span: self.lexical_method.source_span.as_deref().cloned(),
                    }
                });
        }
        self.coverage_captures += usize::from(!captures.is_empty());
        let kind = if is_static { 6 } else { self.instance_handle_kind(self.class, PRIVATE) };
        self.functional_factory(
            &functional,
            sam,
            &captures,
            (kind, member),
            &descriptor(&params, &result),
            false,
            lambda.offset,
        )
    }

    // javac uses REF_invokeSpecial for private instance handles through
    // target 14, including lambda bodies and reference adapters. This
    // affects SerializedLambda identity even on targets with nestmates.
    fn instance_handle_kind(&self, owner: &Class, flags: u16) -> u8 {
        if flags & PRIVATE != 0 && self.classes.target_level < 15 {
            7
        } else if owner.flags & INTERFACE != 0 {
            9
        } else {
            5
        }
    }

    /// `invokedynamic` for the (alt)metafactory and the corresponding case in
    /// `$deserializeLambda$`.
    fn functional_factory(
        &mut self,
        functional: &serialization::FunctionalTarget,
        sam: &Method,
        captures: &[Type],
        implementation: (u8, LambdaMember),
        instantiated: &str,
        object_method: bool,
        site: usize,
    ) -> Result<()> {
        let index = self.pool.lambda_factory(
            &sam.name,
            &descriptor(captures, &Type::Object(functional.class.clone().into())),
            &sam.descriptor(),
            implementation.clone(),
            instantiated,
            functional.alternate.as_ref(),
        )?;
        if functional.serializable() {
            self.deserialization_case(
                sam,
                functional.class.clone(),
                implementation,
                captures,
                index,
                object_method,
                site,
            )?;
        }
        self.code
            .invoke_dynamic(index, 1 - captures.iter().map(Type::width).sum::<i32>());
        Ok(())
    }
    fn reference_class(&self, ty: &Type) -> Result<&'a Class> {
        if matches!(ty, Type::Array(..)) {
            self.classes.get("java/lang/Object")
        } else {
            self.object(ty.clone())
        }
    }

    pub(super) fn reference_site_accessible(&self, owner: &Class, receiver: &Type) -> Result<bool> {
        if !matches!(receiver, Type::Array(..)) {
            return self.type_accessible(owner);
        }
        let mut leaf = receiver;
        while let Type::Array(component, _) = leaf {
            leaf = component;
        }
        match leaf.class_name() {
            Some(name) => self.type_accessible(self.classes.get(&name)?),
            None => Ok(true),
        }
    }

    fn array_reference_methods(
        &self,
        array: &Type,
        name: &str,
        arity: Option<usize>,
    ) -> Result<Vec<calls::Candidate<'a>>> {
        let object = self.classes.get("java/lang/Object")?;
        let mut methods =
            self.lookup_class_methods_from(Some(object), object, None, name, arity)?;
        methods.retain(|m| m.name == "clone" || (m.name != "<init>" && m.flags & PUBLIC != 0));
        for m in &mut methods {
            m.access_from = self.class;
            if name == "clone" {
                m.result = array.clone();
                m.inferred_exceptions = Some(Vec::new());
                m.fixed_parameters = true;
            }
        }
        Ok(methods)
    }

    // For a raw qualifier the first descriptor parameter supplies the
    // parameterization. An explicit qualifier retains its own wildcards.
    fn unbound_reference_receiver<'t>(
        &self,
        base: &Expr,
        owner: &'t Type,
        first: &'t Type,
    ) -> &'t Type {
        if self.raw_reference_qualifier(base, owner, true) { first } else { owner }
    }

    pub(super) fn referenced_method(
        &self,
        base: &Expr,
        owner_type: &Type,
        name: &str,
        explicit: Option<&[Type]>,
        params: &[Type],
        qualified: bool,
        super_target: Option<SuperReceiver<'a>>,
        check_access: bool,
    ) -> std::result::Result<(calls::Candidate<'a>, bool), ReferenceError> {
        let owner = self.reference_class(owner_type)?;
        let constructor = name == "<init>";
        if constructor
            && qualified
            && let Some(message) = self.instantiation_error(owner, owner_type).or_else(|| {
                (self.classes.compiler_level < 23)
                    .then(|| self.missing_enclosing_instance(owner, owner_type, params))
                    .flatten()
            })
        {
            return Err(ReferenceError::Diagnostic(message));
        }
        if constructor
            && (!qualified
                || matches!(owner_type, Type::Variable(..))
                || owner.flags & (ABSTRACT | ENUM | INTERFACE) != 0)
        {
            return Err(format!("invalid constructor reference to {}", owner.name).into());
        }
        let static_selector = qualified && !constructor;
        let bound = self.reference_search(
            base,
            (owner, owner_type),
            owner_type,
            (name, explicit),
            params,
            (!static_selector, qualified),
            super_target,
        )?;
        let unbound = if static_selector {
            match params.split_first() {
                // javac's unboundLookup tests isSubtypeUnchecked.
                Some((first, rest))
                    if types::assignable(self.classes, first, owner_type)?
                        || types::unchecked_conversion(self.classes, first, owner_type)? =>
                {
                    self.reference_search(
                        base,
                        (owner, owner_type),
                        self.unbound_reference_receiver(base, owner_type, first),
                        (name, explicit),
                        rest,
                        (true, qualified),
                        None,
                    )?
                }
                _ => ReferenceSearch::Failed(vec![]),
            }
        } else {
            ReferenceSearch::Failed(vec![])
        };
        if check_access
            && self.classes.compiler_level >= 22
            && matches!(owner_type, Type::Variable(..) | Type::Capture(_))
        {
            for search in [&bound, &unbound] {
                if let ReferenceSearch::Found(method, ..) = search
                    && method.flags & PRIVATE != 0
                {
                    return Err(ReferenceError::PrivateMethod(Box::new(
                        self.method_access_diagnostic(method),
                    )));
                }
            }
        }
        // javac's `ReferenceChooser` expects the bound search to yield a static method and the
        // unbound search an instance method.
        let (b, u) = (bound.outcome(), unbound.outcome());
        let chosen = if constructor {
            bound
        } else if !static_selector {
            match b {
                Some((true, _)) => return Err(self.bad_reference(&bound, name, false)),
                _ => bound,
            }
        } else if b.is_some_and(|(s, _)| s) && u.is_none_or(|(_, k)| k == StaticKind::Static) {
            bound
        } else if u.is_some_and(|(s, _)| !s) && b.is_none_or(|(_, k)| k == StaticKind::Instance) {
            unbound
        } else if b.is_some() && u.is_some() {
            let first = |search: &ReferenceSearch<'a>| match search {
                ReferenceSearch::Found(m, ..) | ReferenceSearch::Ambiguous((m, _), _) => m.clone(),
                _ => unreachable!(),
            };
            return Err(self.ambiguous_reference(name, &first(&bound), &first(&unbound)));
        } else if b.is_some() {
            return Err(self.bad_reference(&bound, name, true));
        } else if u.is_some() {
            return Err(self.bad_reference(&unbound, name, true));
        } else if bound.ignorable() && !unbound.ignorable() {
            return Err(self.reference_failure(
                unbound,
                (owner, owner_type),
                self.unbound_reference_receiver(base, owner_type, &params[0]),
                (name, explicit),
                (&params[1..], params),
            ));
        } else {
            bound
        };
        match chosen {
            ReferenceSearch::Found(mut method, expand, _) => {
                if constructor
                    && self.classes.compiler_level >= 23
                    && let Some(error) = self.missing_enclosing_instance(owner, owner_type, params)
                {
                    return Err(ReferenceError::Diagnostic(error));
                }
                if method.name == "getClass" && method.owner.name == "java/lang/Object" {
                    method.result = owner_type.runtime_class_type();
                    method.fixed_parameters = true;
                }
                // javac's checkNonAbstract is no applicability check.
                if let Some(target) = super_target
                    && !(self.probing_types && method.flags & ABSTRACT != 0)
                    && let Some(message) = self.check_super_method(target, &method, params.len())?
                {
                    return Err(ReferenceError::Diagnostic(message));
                }
                Ok((method, expand))
            }
            failed if constructor => Err(match failed {
                ReferenceSearch::Ambiguous(..) => format!("ambiguous method reference {name}"),
                _ => format!("no compatible method reference {name}"),
            }
            .into()),
            failed => Err(self.reference_failure(
                failed,
                (owner, owner_type),
                owner_type,
                (name, explicit),
                (params, params),
            )),
        }
    }

    /// One of javac's two method reference lookups (JLS 15.13.1), independent of static status.
    fn reference_search(
        &self,
        base: &Expr,
        (owner, owner_type): (&'a Class, &Type),
        receiver: &Type,
        (name, explicit): (&str, Option<&[Type]>),
        args: &[Type],
        (capture, qualified): (bool, bool),
        super_target: Option<SuperReceiver<'a>>,
    ) -> Result<ReferenceSearch<'a>> {
        let constructor = name == "<init>";
        // Descriptor parameters are captured as javac checks them. The receiver uses `base` itself.
        let args: &[Type] = &args
            .iter()
            .enumerate()
            .map(|(i, t)| {
                types::capture_at(self.classes, t.clone(), CaptureSite::part(base, 1 + i))
            })
            .collect::<Vec<_>>();
        let captured;
        let receiver = if !constructor && capture {
            captured = types::capture_receiver(self.classes, receiver.clone(), base);
            &captured
        } else {
            receiver
        };
        if !constructor
            && super_target.is_none()
            && !self.reference_site_accessible(owner, owner_type)?
        {
            let methods = if matches!(owner_type, Type::Array(..)) {
                self.array_reference_methods(owner_type, name, None)?
            } else {
                self.inaccessible_call_candidates(owner, Some(receiver), name)?
            };
            return Ok(ReferenceSearch::Failed(methods));
        }
        let methods = if matches!(owner_type, Type::Array(..)) {
            self.array_reference_methods(owner_type, name, Some(args.len()))?
        } else if let Some(target) = super_target {
            self.lookup_super_methods(target, Some(receiver), name, args.len())?
        } else if owner_type.intersection_bounds().is_some() {
            self.call_candidates(
                owner,
                Some(owner_type),
                name,
                Some(args.len()),
                calls::MethodAccess::Reference,
            )?
        } else if qualified {
            self.class_reference_methods(owner, Some(receiver), name, args.len())?
        } else {
            self.call_candidates(
                owner,
                Some(receiver),
                name,
                Some(args.len()),
                calls::MethodAccess::Reference,
            )?
        };
        let mut candidates = vec![];
        let raw_constructor = if constructor {
            self.raw_constructor(owner_type, owner)
        } else {
            None
        };
        for mut method in methods {
            if let Some(explicit) = explicit
                && generics::explicit_arguments(self.classes, Some(receiver), &mut method, explicit)
                    .is_err()
            {
                continue;
            }
            if let Some(raw) = raw_constructor.filter(|_| !method.fixed_parameters) {
                if !raw.instantiate(self.classes, Some(receiver), &mut method, args) {
                    continue;
                }
            } else if !method.fixed_parameters
                && let Some(call) = infer::from_arguments(
                    self.classes,
                    method.owner,
                    Some(receiver),
                    &method,
                    args,
                    CallContext::Infer,
                )
            {
                method.params = call.params;
                method.result = call.result;
                if call.exceptions.is_some() {
                    method.inferred_exceptions = call.exceptions;
                }
            } else if !method.fixed_parameters
                && method.generic()
                && method.owner.hierarchy_sites.is_none()
                && let Some((params, _)) =
                    generics::member_signature(self.classes, method.owner, receiver, &method)?
            {
                method.params = params;
            }
            // A zero-argument generic declaration may itself have an
            // unsolvable dependency between its recursive upper bounds.
            // Keep the failed candidate for the reference diagnostic.
            if args.is_empty() && method.params.is_empty() && !constructor
                && !method.fixed_parameters && method.generic()
            {
                method.driver_inapplicable =
                    infer::unsolvable_bounds(self, &method, Some(receiver), &[]);
            }
            if constructor && method.result == Type::Void {
                method.result = owner_type.clone();
            }
            candidates.push(method);
        }
        for (loose, expand) in [(false, false), (true, false), (true, true)] {
            let mut applicable = vec![];
            for method in &candidates {
                if method.driver_inapplicable.is_none()
                    && let Some(params) = method.parameters_for(args.len(), expand)?
                    && self.compatible(args, &params, loose)?
                    && (super_target.is_some()
                        || constructor
                        || matches!(owner_type, Type::Array(..))
                        || self.classes.protected_receiver_accessible(
                            method.access_from,
                            method.owner,
                            method.flags,
                            owner,
                        )?)
                {
                    applicable.push((method, params));
                }
            }
            if applicable.is_empty() {
                continue;
            }
            let statics = applicable
                .iter()
                .filter(|(m, _)| m.flags & STATIC != 0)
                .count();
            let kind = match statics {
                0 => StaticKind::Instance,
                n if n == applicable.len() => StaticKind::Static,
                _ => StaticKind::Both,
            };
            let maximal = calls::maximally_specific(&applicable, |a, b| {
                self.at_least_as_specific(a.0, &a.1, b.0, &b.1, Some(receiver), expand, None)
            })?;
            let maximal = self.override_equivalent_choice(&applicable, maximal, Some(receiver))?;
            let first = applicable[maximal[0]].0.clone();
            return Ok(match maximal.as_slice() {
                [_, second, ..] => {
                    ReferenceSearch::Ambiguous((first, applicable[*second].0.clone()), kind)
                }
                _ => ReferenceSearch::Found(first, expand, kind),
            });
        }
        if candidates.is_empty()
            && !constructor
            && let Some(reason) = self.inaccessible_reference(owner, name, args)?
        {
            return Ok(ReferenceSearch::Inaccessible(reason));
        }
        Ok(ReferenceSearch::Failed(candidates))
    }

    /// javac's access error for an applicable method that is inaccessible from here.
    fn inaccessible_reference(
        &self,
        owner: &'a Class,
        name: &str,
        args: &[Type],
    ) -> Result<Option<String>> {
        let parents = self.classes.superclasses(&owner.name)?;
        let interfaces = types::interfaces(owner, &parents, self.classes)?;
        for declaring in std::iter::once(owner).chain(parents).chain(interfaces) {
            for method in declaring.methods.iter().filter(|m| m.name == name) {
                if (method.flags & PRIVATE != 0 && !std::ptr::eq(declaring, owner))
                    || self
                        .classes
                        .member_accessible(self.class, declaring, method.flags)?
                {
                    continue;
                }
                let params: Vec<Type> = method.params.iter().map(|(_, t)| t.clone()).collect();
                if params.len() != args.len() || !self.compatible(args, &params, true)? {
                    continue;
                }
                let symbol = crate::diagnostics::method_symbol(self.classes, method, name);
                let class = self.classes.symbol_name(&declaring.name);
                let reason = match method.flags & (PRIVATE | PROTECTED) {
                    PRIVATE => format!("report.access: {symbol}, private, {class}"),
                    PROTECTED => format!("report.access: {symbol}, protected, {class}"),
                    _ => format!("not.def.public.cant.access: {symbol}, {class}"),
                };
                return Ok(Some(format!(
                    "(compiler.misc.invalid.mref: kindname.method, (compiler.misc.{reason}))"
                )));
            }
        }
        Ok(None)
    }

    fn ambiguous_reference(
        &self,
        name: &str,
        first: &calls::Candidate,
        second: &calls::Candidate,
    ) -> ReferenceError {
        let symbol = |m: &calls::Candidate| {
            format!(
                "kindname.method, {}, {}",
                crate::diagnostics::method_symbol(self.classes, m, name),
                self.classes.symbol_name(&m.owner.name)
            )
        };
        ReferenceError::Invalid(format!(
            "(compiler.misc.invalid.mref: kindname.method, (compiler.misc.ref.ambiguous: {name}, {}, {}))",
            symbol(first),
            symbol(second)
        ))
    }

    fn bad_reference(&self, search: &ReferenceSearch, name: &str, unbound: bool) -> ReferenceError {
        let method = match search {
            ReferenceSearch::Found(m, ..) => m,
            ReferenceSearch::Ambiguous((a, b), _) => return self.ambiguous_reference(name, a, b),
            _ => unreachable!(),
        };
        let key = match (unbound, method.flags & STATIC != 0) {
            (false, _) => "bad.static.method.in.bound.lookup",
            (true, true) => "bad.static.method.in.unbound.lookup",
            (true, false) => "bad.instance.method.in.unbound.lookup",
        };
        let symbol = crate::diagnostics::method_symbol(self.classes, method, name);
        ReferenceError::Invalid(format!(
            "(compiler.misc.invalid.mref: kindname.method, (compiler.misc.{key}: kindname.method, {symbol}))"
        ))
    }

    /// javac reports an unknown name separately. Other lookup errors concern the target.
    fn reference_failure(
        &self,
        search: ReferenceSearch<'a>,
        (owner, owner_type): (&'a Class, &Type),
        receiver: &Type,
        (name, explicit): (&str, Option<&[Type]>),
        (args, shown): (&[Type], &[Type]),
    ) -> ReferenceError {
        let candidates = match search {
            ReferenceSearch::Found(..) => unreachable!(),
            ReferenceSearch::Ambiguous((a, b), _) => return self.ambiguous_reference(name, &a, &b),
            ReferenceSearch::Inaccessible(reason) => return ReferenceError::Invalid(reason),
            ReferenceSearch::Failed(candidates) => candidates,
        };
        if self.diagnostics.is_none() && self.pool.emitting && !self.probing_types
            && args.is_empty() && let [method] = candidates.as_slice()
            && method.driver_inapplicable.is_some()
            && let Some(bounds) = infer::plain_reference_failure(self, method, Some(receiver), &[])
        {
            let kind = crate::messages::kind(false, "method");
            let empty = msg!("compiler.misc.no.args");
            let owner = crate::diagnostics::TypePrinter::new(self.classes).simple()
                .class_name(&method.owner.name);
            let detail = msg!("compiler.misc.cant.apply.symbol", kind, method.name, empty, empty,
                crate::messages::kind(false, method.owner.diagnostic_kind()), owner, bounds.reason);
            let reference = msg!("compiler.misc.invalid.mref", kind, detail);
            let mut text = msg!("compiler.err.prob.found.req", reference);
            text.push_str(&bounds.suffix);
            return ReferenceError::Plain(text);
        }
        let raw_qualifier = owner_type != receiver && matches!(owner_type, Type::Object(_));
        if self.diagnostics.is_none() && self.pool.emitting && !self.probing_types
            && !args.is_empty() && explicit.is_none()
            && let [method] = candidates.as_slice()
            && let Some(message) = infer::plain_descriptor_failure(
                self, method, receiver, raw_qualifier, args, shown, None,
            )
        {
            return ReferenceError::Plain(message);
        }
        // Build diagnostics only where they can be reported. Skip probes.
        if self.diagnostics.is_none()
            && (explicit.is_none() || self.probing_types || !self.pool.emitting)
        {
            return format!("no compatible method reference {name}").into();
        }
        let display = self.reference_display.borrow().clone();
        let shown = display
            .as_deref()
            .filter(|display| display.len() == shown.len())
            .unwrap_or(shown);
        let printed = crate::diagnostics::print_types(self.classes, shown);
        let fallback = || ReferenceError::from(format!("no compatible method reference {name}"));
        let named = if single_class_receiver(owner_type) {
            match self.reference_named(owner, owner_type, name) {
                Ok(named) => named,
                Err(_) => return fallback(),
            }
        } else {
            true
        };
        if !named {
            // An anonymous class has no name to display as its location.
            let reason = if owner.anonymous.is_some() && !matches!(owner_type, Type::Array(..)) {
                format!("cant.resolve.args: kindname.method, {name}, , {printed}")
            } else {
                let site = crate::diagnostics::TypePrinter::new(self.classes).print(owner_type);
                let kind = match owner_type {
                    Type::Object(_) | Type::Parameterized(..) => owner.diagnostic_kind(),
                    _ => "class",
                };
                format!(
                    "cant.resolve.location.args: kindname.method, {name}, , {printed}, (compiler.misc.location: kindname.{kind}, {site}, null)"
                )
            };
            return ReferenceError::Diagnostic(format!(
                "compiler.err.invalid.mref: kindname.method, (compiler.misc.{reason})"
            ));
        }
        let captured: Vec<_> = args
            .iter()
            .map(|arg| types::capture_at(self.classes, arg.clone(), CaptureSite::of(arg)))
            .collect();
        match self.reference_inapplicable(
            (owner, receiver),
            raw_qualifier,
            &candidates,
            (name, explicit),
            &captured,
            &printed,
        ) {
            Ok(Some(message)) => match message.plain {
                Some(plain) => {
                    let method = crate::messages::kind(false, "method");
                    let reference = msg!("compiler.misc.invalid.mref", method, plain);
                    ReferenceError::Plain(msg!("compiler.err.prob.found.req", reference))
                }
                None => ReferenceError::Invalid(format!(
                    "(compiler.misc.invalid.mref: kindname.method, (compiler.misc.{}))",
                    message.text
                )),
            },
            _ => fallback(),
        }
    }

    // An implicit lambda is checked after applicability. A failed
    // reference in its result is an argument error of that inference.
    pub(super) fn report_returned_reference(
        &mut self,
        outer: &calls::Candidate<'a>,
        lambda: &Lambda,
        target: &Type,
        first_error: usize,
        paren: usize,
    ) -> bool {
        let result = match &lambda.body {
            LambdaBody::Value(value) => value,
            LambdaBody::Block(body) => {
                let [stmt] = body.as_slice() else { return false };
                let Stmt::Return { value: Some(value), .. } = &stmt.kind else { return false };
                value
            }
        };
        let Expr::MethodReference(base, name, offset, None) = &result.expr else { return false };
        let Some((vars, _)) = outer.binary_signature.as_deref().and_then(crate::signature::formals)
            else { return false };
        let variables = vars.into_iter().map(|(n, _)| n).collect::<Vec<_>>().join(",");
        if let Some(errors) = self.diagnostics.as_deref_mut() {
            let [error] = &mut errors[first_error..] else { return false };
            let BodyError::TargetMismatch { site, reason, .. } = &error.kind else { return false };
            if *site != lambda.offset || error.offset != *offset
                || !reason.starts_with(concat!(
                    "(compiler.misc.incompatible.ret.type.in.lambda: ",
                    "(compiler.misc.invalid.mref: kindname.method,",
                ))
            {
                return false;
            }
            error.offset = paren;
            error.kind = BodyError::Inference(format!(
                "(compiler.misc.infer.no.conforming.assignment.exists: {variables}, {reason})"
            ), String::new());
            return true;
        }
        if !self.pool.emitting || self.classes.plain_failure.borrow().is_some() {
            return false;
        }
        let Ok((_, inputs, result)) = self.functional_signature(target) else { return false };
        let Ok((_, args, _)) = self.functional_signature(&result) else { return false };
        let mut pool = Pool::default();
        let mut probe = self.type_probe(&mut pool);
        for (n, ty) in lambda.params.iter().zip(&inputs) {
            if probe.declare(n, ty).is_err() {
                return false;
            }
        }
        let Some(found) = probe.reference_candidates(base, name) else { return false };
        let [method] = found.methods.as_slice() else { return false };
        if !found.accessible || method.generic() || method.flags & VARARGS != 0
            || found.qualified != (method.flags & STATIC != 0) || args.len() != method.params.len()
        {
            return false;
        }
        let caller = crate::diagnostics::where_clauses::Declaration(outer.owner, Some(outer.method));
        let Some(message) = infer::plain_descriptor_failure(
            self, method, &found.receiver, false, &args, &args, Some((caller, &variables)),
        ) else { return false };
        self.classes.plain_attr_error(paren, message, || "compiler.err.prob.found.req".into());
        true
    }

    /// Methods reachable by a reference regardless of arity, with the receiver type and whether the
    /// receiver is a type.
    fn reference_candidates(&self, base: &Expr, name: &str) -> Option<ReferenceCandidates<'a>> {
        let mut pool = Pool::default();
        let mut probe = self.type_probe(&mut pool);
        let (owner_type, qualified, super_target) = probe.reference_receiver(base, name).ok()?;
        if !single_class_receiver(&owner_type) {
            return None;
        }
        let owner = self.reference_class(&owner_type).ok()?;
        let accessible = self.reference_site_accessible(owner, &owner_type).ok()?;
        let methods = if matches!(owner_type, Type::Array(..)) {
            self.array_reference_methods(&owner_type, name, None)
        } else if let Some(target) = super_target {
            self.lookup_class_methods_from(
                Some(target.host),
                target.owner,
                Some(&owner_type),
                name,
                None,
            )
        } else if !accessible {
            self.inaccessible_call_candidates(owner, Some(&owner_type), name)
        } else {
            self.lookup_class_methods_from(None, owner, Some(&owner_type), name, None)
        }
        .ok()?;
        Some(ReferenceCandidates {
            methods,
            receiver: owner_type,
            qualified,
            accessible,
        })
    }

    /// javac's `PartiallyInferredMethodType` adds the variables of a generic referenced method
    /// that its return type reaches to the enclosing inference context.
    pub(super) fn propagated_reference_variables(&self, arg: &Expr) -> Vec<String> {
        let Expr::MethodReference(base, name, _, None) = arg else {
            return vec![];
        };
        let Some(found) = self.reference_candidates(base, name) else {
            return vec![];
        };
        let [method] = found.methods.as_slice() else {
            return vec![];
        };
        let Some((formals, rest)) = method
            .binary_signature
            .as_deref()
            .and_then(crate::signature::formals)
        else {
            return vec![];
        };
        let result = rest.split_once(')').map_or("", |(_, r)| r);
        let result = result.split_once('^').map_or(result, |(r, _)| r);
        let mentions = |text: &str, name: &str| text.contains(&format!("T{name};"));
        let mut reached = vec![false; formals.len()];
        let mut pending: Vec<usize> = (0..formals.len())
            .filter(|&i| mentions(result, formals[i].0))
            .collect();
        while let Some(i) = pending.pop() {
            if std::mem::replace(&mut reached[i], true) {
                continue;
            }
            for (j, (other, _)) in formals.iter().enumerate() {
                if formals[i].1.iter().any(|b| mentions(b, other)) {
                    pending.push(j);
                }
            }
        }
        formals
            .iter()
            .zip(reached)
            .filter(|(_, r)| *r)
            .map(|((name, _), _)| (*name).to_owned())
            .collect()
    }

    pub(super) fn reference_argument_errors(&self, expr: &Expr) -> Vec<BodyDiagnostic> {
        let mut errors = Vec::new();
        let single = match expr {
            Expr::ArrayConstructor(array, site, ..) if !array.reifiable() => {
                Some((*site, BodyError::GenericArray))
            }
            Expr::MethodReference(base, name, site, types) => {
                let offset = match base.as_ref() {
                    Expr::TypeQualifier(_, offset) if name == "<init>" => *offset,
                    _ => *site,
                };
                self.erroneous_reference(base, name, types.as_deref(), &mut errors)
                    .map(|kind| (offset, kind))
            }
            _ => None,
        };
        if let Some((offset, kind)) = single {
            errors.push(BodyDiagnostic { offset, kind });
        }
        errors
    }

    pub(super) fn report_reference_argument_errors(&mut self, expr: &Expr) -> bool {
        let errors = self.reference_argument_errors(expr);
        if errors.is_empty()
            || self.diagnostics.is_none()
                && errors.iter().any(|error| {
                    !matches!(
                        error.kind,
                        BodyError::MissingQualifier(_) | BodyError::InvalidReferenceReceiver(_)
                    )
                })
        {
            return false;
        }
        for error in errors {
            self.attribution_error(error.offset, error.kind);
        }
        true
    }

    fn instantiation_error(&self, owner: &Class, owner_type: &Type) -> Option<String> {
        if owner_type.declared_name().is_none() {
            return None;
        }
        if owner.flags & (ABSTRACT | INTERFACE) != 0 {
            let name = self.classes.symbol_name(&owner.name);
            Some(format!(
                "compiler.err.abstract.cant.be.instantiated: {name}"
            ))
        } else if owner.flags & ENUM != 0 {
            Some("compiler.err.enum.cant.be.instantiated".into())
        } else {
            owner_type
                .direct_wildcard()
                .map(|ty| BodyError::ExactTypeRequired(ty.clone()).raw_message(self.classes))
        }
    }

    /// Constructing an inner class requires an enclosing instance.
    fn missing_enclosing_instance(
        &self,
        owner: &Class,
        owner_type: &Type,
        params: &[Type],
    ) -> Option<String> {
        if !matches!(owner_type, Type::Object(_) | Type::Parameterized(..)) {
            return None;
        }
        // Like `new`, javac's resolveImplicitThis rejects a local class across a static context.
        if self
            .crosses_static_member(owner, self.lexical_method.flags & STATIC != 0)
            .ok()?
        {
            let name = &owner.local.as_ref()?.name;
            return Some(format!(
                "compiler.err.local.cant.be.inst.static: kindname.class, {name}"
            ));
        }
        let outer = owner.outer_instance()?;
        if self.classes.compiler_level >= 24 && owner.local.is_some()
            || self.uninitialized_enclosing_instance(owner).ok()?
            || self
                .type_probe(&mut Pool::default())
                .load_enclosing_instance(owner)
                .is_ok()
        {
            return None;
        }
        if self.classes.compiler_level >= 23 {
            return Some("compiler.err.non-static.cant.be.ref: kindname.variable, this".into());
        }
        let qualified = self.classes.symbol_name(&owner.name);
        let name = qualified.rsplit('.').next().unwrap_or(&qualified);
        let args = crate::diagnostics::print_types(self.classes, params);
        let outer = crate::diagnostics::print_types(self.classes, &[Type::Object(outer.into())]);
        Some(format!(
            "compiler.err.invalid.mref: kindname.constructor, (compiler.misc.cant.access.inner.cls.constr: {name}, {args}, {outer})"
        ))
    }

    fn invalid_reference_receiver(
        ty: &Type,
        name: &str,
        types: Option<&InvocationTypes>,
        params: &[Type],
    ) -> BodyError {
        BodyError::InvalidReferenceReceiver(Box::new(
            crate::diagnostics::InvalidReferenceReceiver {
                ty: ty.clone(),
                name: name.into(),
                explicit: types
                    .and_then(InvocationTypes::explicit)
                    .unwrap_or_default()
                    .to_vec(),
                params: params.to_vec(),
            },
        ))
    }

    /// Target-independent error at the reference itself. The type cannot be constructed or lacks
    /// the named member. Omit argument types as javac does when it cannot select a target.
    fn erroneous_reference(
        &self,
        base: &Expr,
        name: &str,
        types: Option<&InvocationTypes>,
        errors: &mut Vec<BodyDiagnostic>,
    ) -> Option<BodyError> {
        if let Expr::TypeQualifier(ty, _) = base
            && !ty.reference()
        {
            return Some(Self::invalid_reference_receiver(ty, name, types, &[]));
        }
        let mut pool = Pool::default();
        let mut probe = self.type_probe(&mut pool);
        probe.diagnostics = Some(errors);
        let receiver = probe.reference_receiver(base, name);
        if let Err(ReceiverError::Qualifier(error)) = receiver {
            errors.push(error);
            return None;
        }
        if !errors.is_empty() {
            return None;
        }
        let (owner_type, qualified, super_target) = receiver.ok()?;
        if name == "<init>"
            && let Some(kind) = base.constructor_value_kind()
        {
            return Some(BodyError::ConstructorQualifier(kind));
        }
        if owner_type == Type::Null || !owner_type.reference() {
            return Some(Self::invalid_reference_receiver(
                &owner_type,
                name,
                types,
                &[],
            ));
        }
        if !single_class_receiver(&owner_type) {
            return None;
        }
        let owner = self.reference_class(&owner_type).ok()?;
        if name == "<init>" {
            return qualified
                .then(|| {
                    self.instantiation_error(owner, &owner_type)
                        .or_else(|| self.missing_enclosing_instance(owner, &owner_type, &[]))
                })
                .flatten()
                .map(BodyError::Invocation);
        }
        if self.reference_named(owner, &owner_type, name).ok()? {
            return None;
        }
        match self.referenced_method(
            base,
            &owner_type,
            name,
            None,
            &[],
            qualified,
            super_target,
            false,
        ) {
            Err(ReferenceError::Diagnostic(message)) => Some(BodyError::Invocation(message)),
            _ => None,
        }
    }

    fn raw_reference_qualifier(&self, base: &Expr, ty: &Type, qualified: bool) -> bool {
        let Type::Object(name) = ty else { return false };
        if !qualified {
            return false;
        }
        let Ok(class) = self.classes.get(name) else {
            return false;
        };
        if raw_use(ty, class) {
            return true;
        }
        let mut member = class;
        while member.member_name.is_some() {
            let Some(outer) = member
                .outer_instance()
                .and_then(|n| self.classes.find(n).ok().flatten())
            else {
                break;
            };
            if outer
                .signature
                .as_deref()
                .is_some_and(|s| s.starts_with('<'))
            {
                return self.reference_class_site(base, class).is_none();
            }
            member = outer;
        }
        false
    }

    // Recover the enclosing instantiation of a member selected by a class name (JLS 4.8).
    fn reference_class_site(&self, base: &Expr, class: &Class) -> Option<Type> {
        let outer = class.outer_instance()?;
        if class.member_name.is_none()
            || class
                .signature
                .as_deref()
                .is_some_and(|s| s.starts_with('<'))
        {
            return None;
        }
        let project = |site: Type| {
            if site.class_name().as_deref() == Some(outer) {
                Some(site)
            } else {
                types::as_super(self.classes, &site, outer).ok().flatten()
            }
        };
        let enclosing = if let Expr::Field(parent, ..) = base
            && let Some(qualifier) = self.class_qualifier(parent).ok()?
        {
            let site = self
                .reference_class_site(parent, qualifier)
                .unwrap_or_else(|| Type::Object(qualifier.name.clone().into()));
            project(site)?
        } else {
            std::iter::successors(Some(self.class), |scope| {
                self.classes.get(scope.enclosing.as_deref()?).ok()
            })
            .find_map(|scope| project(types::instance_type(self.classes, scope).ok()?))?
        };
        if matches!(enclosing, Type::Object(_)) {
            return None;
        }
        Some(Type::Member(
            Box::new(enclosing),
            Box::new(Type::Object(class.name.clone().into())),
        ))
    }

    /// Whether the reference is inexact (JLS 15.13.1), so javac checks only its shape during method
    /// selection.
    pub(super) fn inexact_reference(&self, base: &Expr, name: &str) -> bool {
        let Some(ReferenceCandidates {
            methods,
            receiver: owner_type,
            qualified,
            accessible,
        }) = self.reference_candidates(base, name)
        else {
            return false;
        };
        if !accessible {
            return true;
        }
        let raw = self.raw_reference_qualifier(base, &owner_type, qualified);
        match methods.as_slice() {
            [method] => {
                method.generic()
                    || method.flags & VARARGS != 0
                    || raw
                    || !self.protected_reference_accessible(base, name, method, &owner_type)
            }
            _ => true,
        }
    }

    /// javac's getMemberReference gives an access error (HIDDEN) for a protected method through
    /// another class's receiver, so the reference is not exact.
    fn protected_reference_accessible(
        &self,
        base: &Expr,
        name: &str,
        method: &calls::Candidate<'_>,
        owner_type: &Type,
    ) -> bool {
        if name == "<init>"
            || matches!(base, Expr::Super(..))
            || matches!(owner_type, Type::Array(..))
        {
            return true;
        }
        let Ok(owner) = self.reference_class(owner_type) else {
            return true;
        };
        self.classes
            .protected_receiver_accessible(method.access_from, method.owner, method.flags, owner)
            .unwrap_or(true)
    }

    /// Whether arity and static status allow the reference to match the function type (JLS
    /// 15.12.2.1).
    pub(super) fn potentially_compatible(&self, base: &Expr, name: &str, target: &Type) -> bool {
        self.reference_shape(base, name, target) == ReferenceShape::Compatible
    }

    pub(super) fn reference_shape(&self, base: &Expr, name: &str, target: &Type) -> ReferenceShape {
        let Ok((_, params, _)) = self.functional_signature(target) else {
            return ReferenceShape::Incompatible;
        };
        let arity = params.len();
        let Some(ReferenceCandidates {
            methods,
            receiver,
            qualified,
            ..
        }) = self.reference_candidates(base, name)
        else {
            return ReferenceShape::Compatible;
        };
        if matches!(receiver, Type::Array(..)) && name == "<init>" {
            return if arity == 1 {
                ReferenceShape::Compatible
            } else {
                ReferenceShape::WrongArity
            };
        }
        let mut shape = ReferenceShape::WrongArity;
        for method in methods {
            let bound = method.accepts_arity(arity);
            let unbound = qualified
                && name != "<init>"
                && arity
                    .checked_sub(1)
                    .is_some_and(|n| method.accepts_arity(n));
            let is_static = method.flags & STATIC != 0;
            if bound && (name == "<init>" || qualified == is_static) || unbound && !is_static {
                return ReferenceShape::Compatible;
            }
            if bound || unbound {
                shape = ReferenceShape::Incompatible;
            }
        }
        shape
    }

    /// javac's structural check of an inexact reference against a function type considers arity and
    /// static status (JLS 15.12.2.1). Returns the reason for failure.
    /// JLS 15.12.2.1: a method reference is potentially compatible with a functional interface
    /// when some method has the descriptor's arity, or one less for `ReferenceType::name`.
    pub(super) fn potentially_compatible_reference(
        &self,
        base: &Expr,
        name: &str,
        target: &Type,
    ) -> bool {
        if name == "<init>" {
            return true;
        }
        let Ok((_, inputs, _)) = self.functional_signature(target) else {
            return true;
        };
        let arity = inputs.len();
        let Some(found) = self.reference_candidates(base, name) else {
            return true;
        };
        found.methods.iter().any(|m| {
            m.accepts_arity(arity) || found.qualified && arity > 0 && m.accepts_arity(arity - 1)
        })
    }

    pub(super) fn reference_shape_error(
        &self,
        base: &Expr,
        name: &str,
        target: &Type,
    ) -> Option<String> {
        if name == "<init>" {
            return None;
        }
        let arity = self.functional_signature(target).ok()?.1.len();
        let ReferenceCandidates {
            methods,
            qualified,
            accessible,
            ..
        } = self.reference_candidates(base, name)?;
        let with_arity = |n: usize| {
            methods
                .iter()
                .filter(|m| m.accepts_arity(n))
                .collect::<Vec<_>>()
        };
        let is_static = |m: &&calls::Candidate| m.flags & STATIC != 0;
        let bound = with_arity(arity);
        let unbound = match arity.checked_sub(1) {
            Some(n) if qualified => with_arity(n),
            _ => vec![],
        };
        if !accessible {
            return (methods.len() > 1 || bound.is_empty() && unbound.is_empty())
                .then(|| "(compiler.misc.incompatible.arg.types.in.mref)".into());
        }
        let wrong = if !qualified {
            (!bound.is_empty() && bound.iter().all(is_static)).then_some((&bound, false))?
        } else if bound.iter().any(is_static) || !unbound.iter().all(is_static) {
            return None;
        } else if bound.is_empty() {
            (&unbound, true)
        } else {
            (&bound, true)
        };
        let [method] = wrong.0.as_slice() else {
            return None;
        };
        let key = match (wrong.1, method.flags & STATIC != 0) {
            (false, _) => "bad.static.method.in.bound.lookup",
            (true, true) => "bad.static.method.in.unbound.lookup",
            (true, false) => "bad.instance.method.in.unbound.lookup",
        };
        let symbol = crate::diagnostics::method_symbol(self.classes, method, name);
        Some(format!("(compiler.misc.{key}: kindname.method, {symbol})"))
    }

    /// Whether the type has a method with the name, regardless of access and arity.
    fn reference_named(&self, owner: &'a Class, owner_type: &Type, name: &str) -> Result<bool> {
        let owner = if matches!(owner_type, Type::Array(..)) {
            self.classes.get("java/lang/Object")?
        } else {
            owner
        };
        let parents = self.classes.superclasses(&owner.name)?;
        let interfaces = types::interfaces(owner, &parents, self.classes)?;
        let object = self.classes.find("java/lang/Object")?;
        // Private supertype methods are never inherited. Interfaces have only the public methods
        // of Object (JLS 9.2).
        let interface = owner.flags & INTERFACE != 0;
        Ok(owner.methods.iter().any(|m| m.name == name)
            || parents.into_iter().chain(interfaces).any(|c| {
                c.methods
                    .iter()
                    .any(|m| m.name == name && m.flags & PRIVATE == 0)
            })
            || object.is_some_and(|c| {
                c.methods.iter().any(|m| {
                    m.name == name
                        && m.flags & PRIVATE == 0
                        && (!interface || m.flags & PUBLIC != 0)
                })
            }))
    }

    pub(super) fn callback_checked_exceptions(
        &self,
        arg: &Expr,
        formal: &Type,
        variable: &Type,
    ) -> Option<Vec<Type>> {
        let (sam, params, result) = self.functional_signature(formal).ok()?;
        let allowed = self.functional_throws(formal, sam)?;
        if !allowed.contains(variable) {
            return None;
        }
        let mut pool = Pool::default();
        let mut probe = self.type_probe(&mut pool);
        let thrown = match arg {
            Expr::Lambda(lambda) => {
                let result = if result.signature().contains('#') {
                    result.erased()
                } else {
                    result
                };
                let method = lambda_method(
                    "<lambda>".into(),
                    self.method.flags & STATIC != 0,
                    result.clone(),
                    sam,
                );
                probe.method = &method;
                probe.before_super = false;
                probe.catches = vec!["java/lang/Throwable".into()];
                probe.thrown = Some(vec![]);
                for (name, ty) in lambda.params.iter().zip(&params) {
                    probe.declare(name, ty).ok()?;
                }
                match &lambda.body {
                    LambdaBody::Value(value) if result == Type::Void => {
                        if lambda.statement_error.is_some() {
                            return None;
                        }
                        probe.expr(&value.expr).ok()?;
                    }
                    LambdaBody::Value(value) => {
                        probe.checked_assignment(&value.expr, &result).ok()?
                    }
                    LambdaBody::Block(body) => {
                        probe.block(body).ok()?;
                    }
                }
                probe
                    .thrown
                    .take()?
                    .into_iter()
                    .map(|event| event.ty)
                    .collect::<Vec<_>>()
            }
            Expr::MethodReference(base, name, _, types) => {
                let (owner, qualified, super_target) = probe.reference_receiver(base, name).ok()?;
                let explicit = types.as_deref().and_then(InvocationTypes::explicit);
                let (m, _) = self
                    .referenced_method(
                        base,
                        &owner,
                        name,
                        explicit,
                        &params,
                        qualified,
                        super_target,
                        false,
                    )
                    .ok()?;
                m.throws().into_owned()
            }
            _ => return None,
        };
        let mut lower = Vec::new();
        for ty in thrown {
            let name = ty.class_name()?;
            if self
                .classes
                .is_subtype(&name, "java/lang/RuntimeException")
                .ok()?
                || self.classes.is_subtype(&name, "java/lang/Error").ok()?
            {
                continue;
            }
            if !lower.contains(&ty)
                && !allowed
                    .iter()
                    .filter(|t| !t.signature().contains('#'))
                    .any(|bound| types::assignable(self.classes, &ty, bound).unwrap_or(false))
            {
                lower.push(ty);
            }
        }
        Some(lower)
    }

    pub(super) fn deferred_lambda(&self, lambda: &Lambda) -> bool {
        if !lambda.params.is_empty() && lambda.explicit_types.is_empty() {
            return true;
        }
        let poly = |expr: &Expr| {
            matches!(
                expr,
                Expr::Lambda(_)
                    | Expr::MethodReference(..)
                    | Expr::Conditional(..)
                    | Expr::Switch(_)
            )
        };
        let has_poly_result = match &lambda.body {
            LambdaBody::Value(value) => poly(&value.expr),
            LambdaBody::Block(statements) => {
                let mut returns = Vec::new();
                specificity::return_expressions(statements, &mut returns);
                returns.iter().any(|e| poly(e))
            }
        };
        has_poly_result
            && self
                .lambda_returns(
                    lambda,
                    &lambda.explicit_types,
                    self.method,
                    probes::ReturnMode::Pertinence,
                )
                .is_some_and(|result| result.deferred)
    }

    pub(super) fn deferred_result(&self, expr: &Expr) -> bool {
        match expr {
            Expr::Lambda(lambda) => self.deferred_lambda(lambda),
            Expr::MethodReference(base, name, _, _) => self.inexact_reference(base, name),
            Expr::Conditional(_, a, b, _) => self.deferred_result(a) || self.deferred_result(b),
            Expr::Switch(s) => specificity::switch_results(s)
                .iter()
                .any(|v| self.deferred_result(v)),
            _ => false,
        }
    }

    pub(super) fn compatible_lambda_shape(&self, lambda: &Lambda, target: &Type) -> bool {
        let Ok((sam, params, result)) = self.functional_signature(target) else {
            return false;
        };
        match &lambda.body {
            LambdaBody::Value(_) => result != Type::Void || lambda.statement_error.is_none(),
            LambdaBody::Block(statements) if result == Type::Void => {
                let mut returns = Vec::new();
                specificity::return_expressions(statements, &mut returns);
                returns.is_empty()
            }
            LambdaBody::Block(statements) => {
                self.value_block_shape(lambda, statements, &params, sam)
                    == Some(probes::ValueBlock::Compatible)
            }
        }
    }

    pub(super) fn value_block_shape(
        &self,
        lambda: &Lambda,
        statements: &[Statement],
        params: &[Type],
        sam: &Method,
    ) -> Option<probes::ValueBlock> {
        use probes::ValueBlock;
        match specificity::simple_fallthrough(statements) {
            Some(true) => Some(ValueBlock::FallsThrough),
            Some(false) => Some(ValueBlock::Compatible),
            None => {
                // A shape probe only needs control flow. Nested calls in its scratch
                // body have their own solvers and cannot use the caller's variables.
                let inputs;
                let params = if params.iter().all(infer::proper) {
                    params
                } else {
                    inputs = params.iter().map(|t| {
                        crate::syntax::map_inference(t, &mut |_| Some(Type::Object("java/lang/Object".into())))
                    }).collect::<Vec<_>>();
                    &inputs
                };
                self.lambda_returns(lambda, params, sam, probes::ReturnMode::Shape)
                    .map(|r| r.block)
            }
        }
    }

    pub(super) fn standalone_return(&self, expr: &Expr) -> Result<bool> {
        match expr {
            Expr::Lambda(_)
            | Expr::MethodReference(..)
            | Expr::ArrayConstructor(..)
            | Expr::New(_, _, true, _) => Ok(false),
            Expr::Anonymous(_, args) if args.diamond.is_some() => Ok(false),
            Expr::MemberNew(_, new) if new.args.diamond.is_some() => Ok(false),
            Expr::Call(receiver, name, args, None, _) => {
                let mut methods = self.argument_methods(receiver.as_deref(), name, args)?;
                if methods.is_none()
                    // The receiver is typed standalone.
                    && let Some(ty) = receiver.as_deref().and_then(|base| self.receiver_type(base))
                {
                    methods = self.receiver_methods(&ty, name, args)?;
                }
                Ok(methods.is_some_and(|methods| {
                    !methods.is_empty()
                        && methods.iter().all(|method| {
                            !method
                                .binary_signature
                                .as_deref()
                                .is_some_and(crate::signature::result_depends_on_formals)
                        })
                }))
            }
            _ => Ok(true),
        }
    }

    pub(super) fn probe_return(&mut self, expr: &Expr) -> Result<Type> {
        if let Some(scopes) = &self.return_scopes {
            scopes.record(self, expr);
        }
        let returns = self.inferred_returns.as_ref().unwrap();
        let mode = returns.mode;
        let start = returns.types.len();
        if mode == probes::ReturnMode::Inference
            && let Some(diamond) = infer::ReturnedDiamond::from_expr(self, expr)
        {
            self.inferred_returns
                .as_mut()
                .unwrap()
                .diamonds
                .push(diamond);
            self.code.op(0x01, 1);
            return Ok(Type::Null);
        }
        if mode == probes::ReturnMode::Pertinence {
            let deferred = self.deferred_result(expr);
            self.inferred_returns.as_mut().unwrap().deferred |= deferred;
            self.code.op(0x01, 1);
            return Ok(Type::Null);
        }
        if mode == probes::ReturnMode::Shape
            || mode == probes::ReturnMode::Standalone && !self.standalone_return(expr)?
        {
            self.code.op(0x01, 1);
            return Ok(Type::Null);
        }
        let value = match expr {
            Expr::Conditional(condition, yes, no, offsets) => self.conditional_value(
                condition,
                yes,
                no,
                Some(offsets),
                ConditionalContext::ReturnEvidence,
            )?,
            Expr::Switch(switch) => self.switch_value(switch, YieldContext::ReturnEvidence)?,
            _ => self.invocation_expr(expr, CallContext::Evidence)?,
        };
        if matches!(expr, Expr::Conditional(..) | Expr::Switch(_)) {
            if value.reference() && types::unboxed(&value).is_none() {
                return Ok(value);
            }
            self.inferred_returns
                .as_mut()
                .unwrap()
                .types
                .truncate(start);
        }
        if value != Type::Null {
            let boxed = types::wrapper(&value)
                .map_or_else(|| value.clone(), |(n, _)| Type::Object(n.into()));
            self.inferred_returns.as_mut().unwrap().types.push(boxed);
        }
        Ok(value)
    }

    /// The scope of each result expression of a block lambda body.
    pub(super) fn return_scopes(
        &self,
        statements: &[Statement],
        params: &[Type],
        lambda: &Lambda,
        sam: &Method,
    ) -> Option<infer::BranchScopes> {
        let mut pool = Pool::default();
        let mut probe = self.type_probe(&mut pool);
        probe.catches = sam.exceptions.to_vec();
        for (name, input) in lambda.params.iter().zip(params) {
            probe.declare(name, input).ok()?;
        }
        let scopes = infer::BranchScopes::arms();
        probe.return_scopes = Some(scopes.clone());
        probe.inferred_returns = Some(probes::LambdaReturns {
            mode: probes::ReturnMode::Shape,
            block: probes::ValueBlock::Compatible,
            deferred: false,
            types: vec![],
            diamonds: vec![],
        });
        let block_method = lambda_method(
            "<lambda>".into(),
            self.before_super || self.method.flags & STATIC != 0,
            Type::Object("java/lang/Object".into()),
            sam,
        );
        probe.method = &block_method;
        probe.before_super = false;
        probe.tolerant_block(statements).ok()?;
        Some(scopes)
    }

    pub(super) fn lambda_returns(
        &self,
        lambda: &Lambda,
        params: &[Type],
        sam: &Method,
        mode: probes::ReturnMode,
    ) -> Option<probes::LambdaReturns> {
        self.probe_lambda(
            lambda,
            probes::Query::Returns(params.to_vec(), sam.exceptions.to_vec(), mode),
            |p| &mut p.returns,
            || {
                let mut pool = Pool::default();
                let mut probe = self.type_probe(&mut pool);
                let block_method;
                probe.catches = sam.exceptions.to_vec();
                if lambda.params.len() != params.len() {
                    return None;
                }
                for (name, input) in lambda.params.iter().zip(params) {
                    probe.declare(name, input).ok()?;
                }
                probe.inferred_returns = Some(probes::LambdaReturns {
                    mode,
                    block: probes::ValueBlock::Compatible,
                    deferred: false,
                    types: vec![],
                    diamonds: vec![],
                });
                match &lambda.body {
                    LambdaBody::Value(body) => {
                        probe.probe_return(&body.expr).ok()?;
                    }
                    LambdaBody::Block(statements) => {
                        block_method = lambda_method(
                            "<lambda>".into(),
                            self.before_super || self.method.flags & STATIC != 0,
                            Type::Object("java/lang/Object".into()),
                            sam,
                        );
                        probe.method = &block_method;
                        probe.before_super = false;
                        if probe.tolerant_block(statements).ok()? {
                            if mode != probes::ReturnMode::Shape {
                                return None;
                            }
                            let shape = &mut probe.inferred_returns.as_mut()?.block;
                            if *shape == probes::ValueBlock::Compatible {
                                *shape = probes::ValueBlock::FallsThrough;
                            }
                        }
                    }
                }
                probe.inferred_returns
            },
        )
    }

    pub(super) fn exact_reference_result(&self, base: &Expr, name: &str) -> Option<Type> {
        let (ty, qualified, super_target) = self
            .type_probe(&mut Pool::default())
            .reference_receiver(base, name)
            .ok()?;
        let owner = self.reference_class(&ty).ok()?;
        if self.raw_reference_qualifier(base, &ty, qualified) {
            return None;
        }
        let methods = if matches!(ty, Type::Array(..)) {
            self.array_reference_methods(&ty, name, None)
        } else if let Some(target) = super_target {
            self.lookup_class_methods_from(Some(target.host), owner, Some(&ty), name, None)
        } else {
            self.lookup_candidates(owner, Some(&ty), name, None)
        }
        .ok()?;
        // JLS 15.13.1: static members count against exactness for any qualifier.
        let mut members = methods.iter();
        let method = members.next()?;
        if members.next().is_some()
            || method.flags & VARARGS != 0
            || method
                .binary_signature
                .as_deref()
                .is_some_and(|s| s.starts_with('<'))
        {
            return None;
        }
        Some(if name == "<init>" {
            ty
        } else if name == "getClass" && method.owner.name == "java/lang/Object" {
            ty.runtime_class_type()
        } else {
            method.result.clone()
        })
    }

    pub(super) fn pertinent_reference_branch(&self, expr: &Expr) -> bool {
        if !matches!(expr, Expr::Conditional(..) | Expr::Switch(_)) {
            return false;
        }
        let mut reference = false;
        specificity::all_results(expr, &mut |part| {
            if self.deferred_result(part) {
                return false;
            }
            if !reference && let Expr::MethodReference(base, name, _, _) = part {
                reference = self.exact_reference(base, name);
            }
            true
        }) && reference
    }

    pub(super) fn reference_inputs(
        &self,
        base: &Expr,
        name: &str,
        arity: usize,
    ) -> Option<Vec<Type>> {
        let (ty, qualified, super_target) = self
            .type_probe(&mut Pool::default())
            .reference_receiver(base, name)
            .ok()?;
        let owner = self.reference_class(&ty).ok()?;
        if self.raw_reference_qualifier(base, &ty, qualified) {
            return None;
        }
        let mut found = None;
        for unbound in [false, true] {
            if unbound && (arity == 0 || !qualified || name == "<init>") {
                continue;
            }
            let n = arity - usize::from(unbound);
            let static_call = qualified && !unbound && name != "<init>";
            if static_call && matches!(ty, Type::Parameterized(..)) {
                continue;
            }
            let methods = match super_target {
                Some(target) => self.lookup_super_methods(target, Some(&ty), name, n),
                None if matches!(ty, Type::Array(..)) => {
                    self.array_reference_methods(&ty, name, Some(n))
                }
                None => self.lookup_candidates(owner, Some(&ty), name, Some(n)),
            }
            .ok()?;
            for m in methods {
                if (m.flags & STATIC != 0) != static_call {
                    continue;
                }
                if found.is_some() || m.flags & VARARGS != 0 {
                    return None;
                }
                // A loaded method's parameters are erased. Use its generic signature, like a
                // source method's declared parameters.
                let mut params = if m.generic()
                    && m.owner.hierarchy_sites.is_none()
                    && let Ok(Some((params, _))) =
                        generics::member_signature(self.classes, m.owner, &ty, &m)
                {
                    params
                } else {
                    m.params
                };
                if unbound {
                    params.insert(0, ty.clone());
                }
                found = Some(params);
            }
        }
        found
    }

    /// Whether `base::name` can refer to a generic method with a result that capture changes.
    pub(super) fn captured_reference(&self, base: &Expr, name: &str) -> bool {
        name != "<init>"
            && self
                .type_probe(&mut Pool::default())
                .reference_receiver(base, name)
                .is_ok_and(|(ty, ..)| {
                    self.reference_class(&ty)
                        .and_then(|owner| self.lookup_candidates(owner, None, name, None))
                        .is_ok_and(|methods| methods.iter().any(|m| m.generic() && infer::wildcarded(&m.result)))
                })
    }

    /// Whether `base::name` is an exact method reference (JLS 15.13.1): its type
    /// has exactly one such member, neither variable arity nor generic.
    pub(super) fn exact_reference(&self, base: &Expr, name: &str) -> bool {
        let Ok((ty, qualified, super_target)) = self
            .type_probe(&mut Pool::default())
            .reference_receiver(base, name)
        else {
            return false;
        };
        if matches!(ty, Type::Array(..)) {
            return false;
        }
        let Ok(owner) = self.reference_class(&ty) else {
            return false;
        };
        if self.raw_reference_qualifier(base, &ty, qualified) {
            return false;
        }
        let methods = match super_target {
            Some(target) => {
                self.lookup_class_methods_from(Some(target.host), owner, Some(&ty), name, None)
            }
            None => self.lookup_candidates(owner, Some(&ty), name, None),
        };
        match methods {
            Ok(methods) => match methods.as_slice() {
                // javac's getMemberReference gives an access error (HIDDEN), no exact method.
                [only] => {
                    only.flags & VARARGS == 0
                        && !only.generic()
                        && (super_target.is_some()
                            || self.protected_reference_accessible(base, name, only, &ty))
                }
                _ => false,
            },
            Err(_) => false,
        }
    }

    pub(super) fn array_constructor(
        &mut self,
        array: &Type,
        target: &Type,
        offset: usize,
        argument: bool,
        annotations: &[Annotation],
    ) -> Result<()> {
        if self.report_functional_target(target, offset, None)? {
            return Ok(());
        }
        let key = std::ptr::from_ref(array) as usize;
        let functional = self.functional_target(target, offset)?;
        if functional.invalid_implementation {
            self.code.op(0x01, 1);
            return Ok(());
        }
        let Some((sam, params, result)) = self.descriptor_at(
            &functional.descriptor,
            target,
            functional.descriptor.component,
            offset,
            argument,
        )?
        else {
            return Ok(());
        };
        if params.len() != 1
            || !self.convertible(&params[0], &Type::Int, true)?
            || result != Type::Void && !self.convertible(array, &result, true)?
        {
            return Err("incompatible array constructor reference".into());
        }
        if self.pool.emitting && !self.probing_types {
            let exceptions = self.functional_throws(target, sam).unwrap_or_default();
            self.check_functional_access(target, &params, &result, &exceptions, offset, offset)?;
        }
        self.record_unchecked(array, &result, Some(offset), None, argument)?;
        check_type(array, self.classes)?;
        // javac 25's `MemberReferenceToLambda` takes the descriptor's parameter type; javac 21
        // takes the implementation's `int`.
        let length = if self.classes.compiler_level >= 24 {
            params[0].erased()
        } else {
            Type::Int
        };
        let method = Method {
            deprecated: false,
            binary_metadata: None,
            source_span: None,
            name: "lambda$".into(),
            flags: PRIVATE | STATIC | 0x1000 | (self.method.flags & STRICTFP),
            params: vec![("length".into(), length.clone())],
            // javac's lambda has the erased function descriptor's return type.
            ret: result.erased(),
            annotations: Default::default(),
            parameter_annotations: Default::default(),
            final_params: Default::default(),
            body: vec![].into(),
            override_site: None,
            exceptions: Default::default(),
            binary_signature: None,
        };
        let mut code = Code::default();
        code.mark_line(self.class.source.as_ref().and_then(|s| s.line(offset)));
        code.load(0, &length)?;
        if let Some(primitive) = types::wrapper_primitive(&length) {
            let (owner, name) = types::wrapper(&primitive).ok_or("expected a wrapper")?;
            let unbox = self
                .pool
                .method(owner, name, &format!("(){}", primitive.descriptor()));
            code.indexed(0xb6, unbox, 0);
        }
        code.max_locals = 1;
        code.new_array(&array.descriptor(), self.pool)?;
        if result == Type::Void {
            code.op(0x57, -1);
            code.op(0xb1, 0);
        } else {
            code.op(0xb0, -1);
        }
        let sam_owner = functional.descriptor.owner;
        let serial = functional
            .serializable()
            .then(|| self.serial_lambda_prefix(LambdaOrigin::MethodReference, sam_owner, &[]));
        let body = self.prepare_synthetic(
            LambdaOrigin::MethodReference,
            key,
            (offset, offset),
            &method,
            serial,
        );
        let member = self.shared_synthetic(body, method, code, None)?;
        self.code.annotate_instruction(
            annotations,
            self.pool,
            AnnotationScope::new(self.class, self.method.flags),
            self.classes,
        )?;
        self.functional_factory(
            &functional,
            sam,
            &[],
            (6, member),
            &descriptor(&params, &result),
            false,
            offset,
        )
    }
    fn prepare_synthetic(
        &mut self,
        origin: LambdaOrigin,
        key: usize,
        order: (usize, usize),
        method: &Method,
        serial: Option<String>,
    ) -> SyntheticBody {
        let descriptor = method.descriptor();
        let signature = format!("{}{descriptor}", method.flags & STATIC);
        if let Some(member) = self.pool.synthetic_body(key, &signature) {
            return SyntheticBody::Existing(member);
        }
        let name = match serial {
            Some(prefix) => self.pool.serial_lambda_name(prefix, order),
            None => {
                let enclosing = self.lambda_enclosing_name(origin);
                self.pool.lambda_name(
                    self.class,
                    &enclosing,
                    &descriptor,
                    self.classes.compiler_level >= 24,
                    order,
                )
            }
        };
        SyntheticBody::New {
            key,
            signature,
            name,
            end: order.1,
        }
    }

    fn shared_synthetic(
        &mut self,
        body: SyntheticBody,
        mut method: Method,
        mut code: Code,
        lambda: Option<&Lambda>,
    ) -> Result<LambdaMember> {
        let (key, signature, name, end) = match body {
            SyntheticBody::Existing(member) => return Ok(member),
            SyntheticBody::New {
                key,
                signature,
                name,
                end,
            } => (key, signature, name, end),
        };
        method.name = name;
        let can_share =
            self.classes.deduplicate_lambdas && self.pool.emitting && !self.probing_types;
        let mut canonical = None;
        if can_share && let Some(lambda) = lambda {
            canonical = self.pool.deduplicate_lambda(lambda, &method, &mut code, end)?;
            if self.classes.dump_lambda_deduplication
                && let Some(name) = &canonical
            {
                let params = method.params.iter().map(|(_, ty)| ty.erased()).collect();
                self.classes.lambda_notes.borrow_mut().push((
                    lambda.offset,
                    lambda.body_end,
                    name.clone(),
                    params,
                ));
            }
        }
        let member = LambdaMember::new(
            &self.class.name,
            canonical.as_deref().unwrap_or(&method.name),
            method.descriptor(),
            self.class.flags & INTERFACE != 0,
        );
        self.pool
            .remember_synthetic_body(key, signature, member.clone());
        if canonical.is_none() {
            self.pool.add_lambda_method(method, code, end);
        }
        Ok(member)
    }

    /// Method reference javac converts to a lambda. Captures precede SAM parameters in `inputs`.
    fn reference_adapter(
        &mut self,
        key: usize,
        target: &calls::Candidate<'_>,
        inputs: &[Type],
        result: &Type,
        sam: &Method,
        shape: AdapterShape<'a>,
    ) -> Result<LambdaMember> {
        let AdapterShape {
            constructor_captures,
            expand,
            bridge,
            serial,
            from_this,
            super_target,
            offset,
            order,
            polymorphic,
        } = shape;
        let constructor = target.name == "<init>";
        let instance = !constructor && target.flags & STATIC == 0;
        // javac 25's lambda calls the method on its receiver parameter, so `Gen` qualifies the
        // call with that parameter's type.
        let mut binary_owner = target.binary_owner();
        if self.classes.compiler_level >= 24
            && instance
            && !from_this
            && super_target.is_none()
            && bridge.is_none()
            && polymorphic.is_none()
            && target.owner.name != "java/lang/Object"
            && let Some(Type::Object(site)) = inputs.first()
            && *site != binary_owner.name
            && self.classes.is_subtype(site, &binary_owner.name)?
            && let Some(class) = self.classes.find(site)?
        {
            binary_owner = class;
        }
        let owner = &binary_owner.name;
        let outer = constructor && target.qualifier.outer_instance().is_some();
        let via_this = constructor && from_this && self.captures_via_this(target.owner)?;
        let mut adapter = lambda_method("lambda$".into(), !from_this, result.clone(), sam);
        adapter.flags |= self.method.flags & STRICTFP;
        adapter.params = inputs
            .iter()
            .enumerate()
            .map(|(i, t)| (format!("arg{i}"), t.clone()))
            .collect();
        let mut inner = Context::new(self.class, self.classes, &adapter, self.pool);
        inner.method_owners = self.method_owners.clone();
        if from_this {
            inner.declare("this", &Type::Object(self.class.name.clone().into()))?;
        }
        inner.source_line(Some(offset));
        let base = usize::from(from_this);
        if constructor {
            inner.code.indexed(0xbb, inner.pool.class(owner), 1);
            inner.code.op(0x59, 1);
            if from_this && outer {
                inner.load_enclosing_instance_at(target.qualifier, Some(offset))?;
            } else if outer {
                inner.code.load(0, &inputs[0])?;
                if self.classes.compiler_level < 24 {
                    inner.check_not_null(None);
                }
            }
        } else if let Some(receiver) = super_target {
            if !from_this {
                inner.code.load(0, &inputs[0])?;
            } else if bridge.is_some() {
                inner.load_lexical_this(receiver.host)?;
            } else {
                inner.load_this()?;
            }
        } else if instance {
            inner.code.load(0, &inputs[0])?;
            inner.coerce(&inputs[0], &Type::Object(owner.clone().into()))?;
        }
        let start = usize::from((instance || outer) && !from_this);
        let first = start + constructor_captures.len();
        let args = &inputs[first..];
        let mut slot = base
            + inputs[..first]
                .iter()
                .map(|t| t.width() as usize)
                .sum::<usize>();
        // Like javac's `convertArgs`, adapt each argument to the erased parameter type.
        let declared: &Method = target;
        let params: Vec<Type> = if polymorphic.is_some() {
            args.to_vec()
        } else {
            declared.params.iter().map(|(_, t)| t.erased()).collect()
        };
        let fixed = params.len() - usize::from(expand);
        let mut args = args.iter();
        for param in &params[..fixed] {
            let arg = args.next().ok_or("too few method reference arguments")?;
            inner.code.load(slot, arg)?;
            // javac 25's lambda passes a parameter typed by the descriptor, which `TransTypes`
            // sees unerased. Here an interface parameter takes the erasure of an intersection.
            let unerased_subtype = self.classes.compiler_level >= 24
                && matches!(arg, Type::Object(_))
                && param
                    .class_name()
                    .map(|name| self.classes.find(&name))
                    .transpose()?
                    .flatten()
                    .is_some_and(|class| class.flags & INTERFACE != 0);
            if !unerased_subtype {
                inner.coerce(arg, param)?;
            }
            slot += arg.width() as usize;
        }
        if expand {
            // Like javac's `varargsElement`, give the array its instantiated element type.
            let array = target.params.last().map(Type::erased);
            let Some(array @ Type::Array(element, _)) = &array else {
                return Err("invalid varargs descriptor".into());
            };
            inner.code.integer(args.len() as i32, inner.pool);
            inner.code.new_array(&array.descriptor(), inner.pool)?;
            for (i, arg) in args.enumerate() {
                inner.code.op(0x59, 1);
                inner.code.integer(i as i32, inner.pool);
                inner.code.load(slot, arg)?;
                inner.coerce(arg, element)?;
                inner.code.array_store(element);
                slot += arg.width() as usize;
            }
        }
        let interface = binary_owner.flags & INTERFACE != 0;
        let mut capture_slot = base
            + inputs[..start]
                .iter()
                .map(|t| t.width() as usize)
                .sum::<usize>();
        // The constructor only takes the variables stored in its own fields.
        if !constructor_captures.is_empty() {
            let mut slots = HashMap::default();
            for (c, ty) in constructor_captures.iter().zip(&inputs[start..first]) {
                slots.insert(&c.variable, (capture_slot, ty));
                capture_slot += ty.width() as usize;
            }
            for field in target.owner.local_captures() {
                let (slot, ty) = slots
                    .get(&field.variable)
                    .ok_or("missing constructor capture")?;
                inner.code.load(*slot, ty)?;
            }
        }
        if via_this {
            for c in target.owner.local_captures() {
                inner.load_captured(c)?;
            }
        }
        let constructor_call = constructor
            .then(|| inner.constructor_target(target.owner, target))
            .transpose()?;
        let member = if let Some((desc, _)) = &constructor_call {
            inner.pool.method(owner, "<init>", desc)
        } else if let Some(desc) = &polymorphic {
            inner.pool.method(owner, &target.name, desc)
        } else if let Some(index) = bridge {
            index
        } else if interface {
            inner
                .pool
                .interface_method(owner, &target.name, &target.descriptor())
        } else {
            inner.pool.method(
                owner,
                &target.name,
                &target.qualifier.binary_descriptor(target),
            )
        };
        let parameter_slots = if polymorphic.is_some() {
            params.iter().map(Type::width).sum()
        } else {
            target.parameter_slots()
        };
        let returned = if polymorphic.is_some() {
            &target.result
        } else {
            &target.ret
        };
        let delta = returned.width()
            - i32::from(instance || constructor)
            - constructor_call.map_or(parameter_slots, |(_, slots)| slots);
        let special = instance
            && bridge.is_none()
            && (super_target.is_some()
                || self.classes.target_level < 11 && target.flags & PRIVATE != 0);
        if interface && instance && !special && bridge.is_none() {
            inner
                .code
                .invoke_interface(member, target.parameter_slots() as usize, delta)?;
        } else {
            let opcode = if constructor || special {
                0xb7
            } else if instance && bridge.is_none() {
                0xb6
            } else {
                0xb8
            };
            inner.code.indexed(opcode, member, delta);
        }
        let javac21_cast = self.classes.compiler_level < 24
            && !constructor
            && target.ret.reference()
            && target.result.reference();
        if polymorphic.is_some() {
            // The call already has the descriptor's return type.
            if *result == Type::Void {
                match target.result.width() {
                    1 => inner.code.op(0x57, -1),
                    2 => inner.code.op(0x58, -2),
                    _ => {}
                }
            } else {
                inner.coerce(&target.result.erased(), result)?;
            }
        } else if *result == Type::Void {
            if javac21_cast {
                inner.coerce(&target.ret.erased(), &target.result.erased())?;
            }
            match target.result.width() {
                1 => inner.code.op(0x57, -1),
                2 => inner.code.op(0x58, -2),
                _ => {}
            }
        } else if constructor {
            inner.coerce(&Type::Object(owner.clone().into()), result)?;
        } else if !result.reference() && target.ret.reference() {
            // For unboxing, javac first casts to the instantiated type.
            let boxed = target.result.erased();
            inner.coerce(&target.ret.erased(), &boxed)?;
            inner.convert(&boxed, result)?;
        } else if javac21_cast {
            // javac 21 coerces the call to the erased instantiated return type first.
            let instantiated = target.result.erased();
            inner.coerce(&target.ret.erased(), &instantiated)?;
            inner.coerce(&instantiated, result)?;
        } else {
            inner.coerce(&target.ret.erased(), result)?;
        }
        inner.emit_return_at(None)?;
        let code = inner.code;
        let body = self.prepare_synthetic(
            LambdaOrigin::MethodReference,
            key,
            order,
            &adapter,
            serial,
        );
        self.shared_synthetic(body, adapter, code, None)
    }

    /// Parameters from javac's `addParametersReturnReceiver`: captures, an unbound receiver of the
    /// erased SAM type, then implementation parameter types (SAM types for intersections), with
    /// varargs flattened.
    fn adapter_inputs(
        &self,
        captures: &[Type],
        method: &calls::Candidate<'_>,
        sam: &Method,
        params: &[Type],
        unbound: bool,
        expand: bool,
    ) -> Vec<Type> {
        let mut inputs = captures.to_vec();
        let mut erased = sam.params.iter().map(|(_, t)| t.erased());
        let mut described = params.iter();
        // javac 25's `MemberReferenceToLambda` takes the descriptor's parameter types.
        if self.classes.compiler_level >= 24 {
            let fixed = params
                .len()
                .min(usize::from(unbound) + method.params.len() - usize::from(expand));
            inputs.extend(params[..fixed].iter().map(Type::erased));
            if expand && let Some(Type::Array(element, _)) = method.params.last().map(Type::erased) {
                inputs.extend(params[fixed..].iter().map(|_| (*element).clone()));
            }
            return inputs;
        }
        if unbound {
            inputs.extend(erased.next());
            described.next();
        }
        let declared: &Method = method;
        let fixed = declared.params.len() - usize::from(expand);
        for (_, ty) in &declared.params[..fixed] {
            let sam_type = erased.next();
            let intersection = described.next().is_some_and(|d| match d {
                Type::Variable(_, bound) => bound.intersection_bounds().is_some(),
                d => d.intersection_bounds().is_some(),
            });
            match sam_type {
                Some(sam_type) if intersection => inputs.push(sam_type),
                _ => inputs.push(ty.erased()),
            }
        }
        if expand && let Some(Type::Array(element, _)) = method.params.last().map(Type::erased) {
            inputs.extend(described.map(|_| (*element).clone()));
        }
        inputs
    }

    /// javac converts `::new` on inner and directly or indirectly local classes to a lambda.
    fn inner_or_local(&self, class: &Class) -> Result<bool> {
        if class.outer_instance().is_some() {
            return Ok(true);
        }
        let mut current = class;
        loop {
            if current.local.is_some() || current.anonymous.is_some() {
                return Ok(true);
            }
            let Some(enclosing) = &current.enclosing else {
                return Ok(false);
            };
            current = self.classes.get(enclosing)?;
        }
    }

    fn super_reference_receiver(
        &mut self,
        target: SuperReceiver<'a>,
    ) -> std::result::Result<(Type, bool, Option<SuperReceiver<'a>>), ReceiverError> {
        if target.unavailable() {
            self.code.op(0x01, 1);
        } else if self.before_super {
            self.load_lexical_this(target.host)?;
        } else {
            self.load_this()?;
        }
        Ok((self.super_receiver_type(target)?, false, Some(target)))
    }

    pub(super) fn reference_receiver(
        &mut self,
        base: &Expr,
        name: &str,
    ) -> std::result::Result<(Type, bool, Option<SuperReceiver<'a>>), ReceiverError> {
        self.reference_receiver_at(base, name, None)
    }

    fn reference_receiver_at(
        &mut self,
        base: &Expr,
        name: &str,
        reference_site: Option<usize>,
    ) -> std::result::Result<(Type, bool, Option<SuperReceiver<'a>>), ReceiverError> {
        if let Expr::Super(qualifier, offset) = base {
            let target = self.super_receiver(qualifier.as_deref(), *offset, &[])?;
            return self.super_reference_receiver(target);
        }
        if let Expr::TypeQualifier(ty, offset) = base {
            if let Type::Variable(name, _) = ty
                && **name != *"<init>"
                && self.bound_name(name)?
            {
                let value = self.expr(&Expr::Name(name.to_string(), Some(*offset)))?;
                return Ok((value, false, None));
            }
            if !self.probing_types {
                self.check_declared_type(ty, Some(TypeUseSite::Qualifier(*offset)))?;
            }
            return Ok((ty.clone(), true, None));
        }
        let qualifier = if name == "<init>" {
            match self.qualifier(base, QualifierMode::Constructor)? {
                Qualifier::Class(owner) => Qualifier::Class(owner),
                Qualifier::Missing(offset, kind) => Qualifier::Missing(offset, kind),
                // javac attributes the qualifier of `::new` as a type only.
                Qualifier::Value(()) if let Expr::Name(name, Some(site)) = base => {
                    Qualifier::Missing(
                        *site,
                        BodyError::Invocation(format!(
                            "compiler.err.cant.resolve.location: kindname.class, {name}, , , (compiler.misc.location: kindname.{}, {}, null)",
                            self.class.location_kind(),
                            crate::diagnostics::location_name(self.classes, self.class, false)
                        )),
                    )
                }
                Qualifier::Value(()) if let Expr::Field(parent, member, Some(site)) = base => {
                    match self.qualifier(parent, QualifierMode::Constructor)? {
                        Qualifier::Class(owner) => {
                            let kind = if owner.flags & INTERFACE != 0 {
                                "interface"
                            } else {
                                "class"
                            };
                            let owner = Type::Object(owner.name.clone().into());
                            Qualifier::Missing(
                                site.selector,
                                BodyError::Invocation(
                                    self.missing_member_class(&owner, kind, member),
                                ),
                            )
                        }
                        Qualifier::Missing(offset, kind) => Qualifier::Missing(offset, kind),
                        Qualifier::Value(()) => match self
                            .qualifier(base, QualifierMode::Diagnose)?
                        {
                            Qualifier::Missing(offset, kind) => Qualifier::Missing(offset, kind),
                            _ => Qualifier::Value(self.materialized_expr(base)?),
                        },
                    }
                }
                Qualifier::Value(()) => Qualifier::Value(self.materialized_expr(base)?),
            }
        } else {
            self.materialized_qualifier(base, CallContext::standalone(base), reference_site)?
        };
        match qualifier {
            // javac types an inner class name as a member of its qualifier, or of the enclosing class
            // or supertype that declares it, like `Outer<T>.Inner`.
            Qualifier::Class(owner) => Ok((
                self.reference_class_site(base, owner)
                    .unwrap_or_else(|| Type::Object(owner.name.clone().into())),
                true,
                None,
            )),
            Qualifier::Value(ty) => Ok((ty, false, None)),
            Qualifier::Missing(offset, kind) => {
                Err(ReceiverError::Qualifier(BodyDiagnostic { offset, kind }))
            }
        }
    }
    fn reference_receiver_error(&mut self, offset: usize, kind: BodyError) -> Result<()> {
        if self.pool.emitting && !self.probing_types {
            self.attribution_error(offset, kind);
            Ok(())
        } else {
            self.case_error(offset, kind)
        }
    }

    pub(super) fn raw_constructor(&self, receiver: &Type, owner: &Class) -> Option<RawConstructor> {
        if !matches!(receiver, Type::Object(_)) {
            return None;
        }
        match self.classes.class_parameters(&owner.name).ok()? {
            ClassParameters::None => None,
            ClassParameters::Enclosing => Some(RawConstructor::Erase),
            ClassParameters::Declared => {
                let mut enclosing = owner.outer_instance();
                while let Some(outer) = enclosing.and_then(|name| self.classes.get(name).ok()) {
                    if outer
                        .signature
                        .as_deref()
                        .is_some_and(|s| s.starts_with('<'))
                    {
                        return Some(RawConstructor::Erase);
                    }
                    enclosing = outer.outer_instance();
                }
                Some(RawConstructor::Infer)
            }
        }
    }

    /// Use the same receiver and capture sites as the unbound lookup (JLS 15.13.1).
    pub(super) fn reference_inference_types<'t>(
        &self,
        owner: &'t Type,
        params: &[Type],
        unbound: bool,
        base: &Expr,
    ) -> (Cow<'t, Type>, Vec<Type>) {
        let (receiver, actual) = if unbound {
            let (first, rest) = params.split_first().expect("unbound reference has a receiver");
            let ty = self.unbound_reference_receiver(base, owner, first);
            (Cow::Owned(types::capture_receiver(self.classes, ty.clone(), base)), rest)
        } else {
            (Cow::Borrowed(owner), params)
        };
        // javac captures each descriptor parameter type before checking it against the method.
        let actual = actual
            .iter()
            .enumerate()
            .map(|(i, t)| {
                types::capture_at(self.classes, t.clone(), CaptureSite::part(base, 1 + i))
            })
            .collect();
        (receiver, actual)
    }

    fn infer_reference_result(
        &self,
        method: &mut calls::Candidate<'_>,
        owner_type: &Type,
        params: &[Type],
        unbound: bool,
        result: &Type,
        base: &Expr,
        offset: usize,
    ) -> Option<String> {
        if method.fixed_parameters
            || method.name == "<init>"
                && self.raw_constructor(owner_type, method.owner) != Some(RawConstructor::Infer)
        {
            return None;
        }
        let (receiver, actual) = self.reference_inference_types(owner_type, params, unbound, base);
        if let Some(call) = infer::from_arguments(
            self.classes,
            method.owner,
            Some(&receiver),
            method,
            &actual,
            CallContext::ReferenceResult(result),
        ) {
            method.params = call.params;
            method.result = call.result;
            method.inferred_exceptions = call
                .exceptions
                .or_else(|| method.inferred_exceptions.take());
            if call.target_error.is_some() && (self.solved_reference(offset) || self.propagated_to_diamond(Some(offset)) == Some(true))
                && method.name != "<init>"
                && infer::captured_reference_result(self, method, &receiver, &actual, result, base).is_some()
            {
                return None;
            }
            return call
                .target_error
                .map(|why| format!("(compiler.misc.incompatible.ret.type.in.lambda: {why})"));
        }
        None
    }

    pub(super) fn reference_return_type(
        &self,
        base: &Expr,
        name: &str,
        offset: usize,
        explicit: Option<&[Type]>,
        params: &[Type],
        result: &Type,
    ) -> std::result::Result<Type, ReferenceError> {
        let mut pool = Pool::default();
        let mut probe = self.type_probe(&mut pool);
        let (owner, qualified, super_target) =
            probe
                .reference_receiver(base, name)
                .map_err(|error| match error {
                    ReceiverError::Qualifier(diag) => {
                        ReferenceError::Diagnostic(diag.raw_message(self.classes))
                    }
                    ReceiverError::Other(message) => ReferenceError::Other(message),
                })?;
        let (mut method, _) = self.referenced_method(
            base,
            &owner,
            name,
            explicit,
            params,
            qualified,
            super_target,
            false,
        )?;
        let unbound = qualified && method.flags & STATIC == 0 && name != "<init>";
        if let Some(why) = self.infer_reference_result(
            &mut method,
            &owner,
            params,
            unbound,
            result,
            base,
            offset,
        ) {
            return Err(ReferenceError::Invalid(why));
        }
        Ok(method.result)
    }

    fn reference_diagnostic(
        &mut self,
        offset: usize,
        qualified: bool,
        target: &Type,
        error: BodyError,
    ) -> Result<()> {
        if let BodyError::Invocation(message) | BodyError::FunctionalTarget(message) = &error {
            self.note_compressed_reference(message);
        }
        self.case_error(offset, error)?;
        if !qualified {
            self.code.op(0x57, -1);
        }
        self.code.default_value(target);
        Ok(())
    }

    pub(super) fn method_reference(
        &mut self,
        base: &Expr,
        name: &str,
        types: Option<&InvocationTypes>,
        target: &Type,
        offset: usize,
        usage: FunctionalUse,
    ) -> Result<()> {
        let outer_lambdas = self.pool.numbered_lambdas();
        let interface_super = if let Expr::Super(Some(qualifier), site) = base
            && self.classes.get(qualifier)?.flags & INTERFACE != 0
        {
            let receiver = self.super_receiver(Some(qualifier), *site, &[])?;
            if receiver.state == super_access::SuperState::Unresolved {
                self.code.default_value(target);
                return Ok(());
            }
            Some(receiver)
        } else {
            None
        };
        if let Expr::StaticTypeVariable(var, site) = base
            && (name == "<init>" || !self.bound_name(var)?)
        {
            self.case_error(*site, BodyError::StaticTypeVariable(var.clone()))?;
            self.code.default_value(target);
            return Ok(());
        }
        let argument = usage == FunctionalUse::DirectArgument;
        if name == "<init>"
            && let Expr::TypeQualifier(ty, site) = base
        {
            if !ty.reference() {
                self.reference_receiver_error(
                    offset,
                    Self::invalid_reference_receiver(ty, name, types, &[]),
                )?;
                self.code.default_value(target);
                return Ok(());
            }
            // javac's checkConstructorRefType, at the type application.
            if !ty.direct_arguments().is_empty()
                && let Some(message) = self.instantiation_error(self.reference_class(ty)?, ty)
            {
                return self.reference_diagnostic(
                    *site,
                    true,
                    target,
                    BodyError::Invocation(message),
                );
            }
        }
        if name == "<init>"
            && let Some(kind) = base.constructor_value_kind()
        {
            let before = self.diagnostic_count();
            let ty = self.materialized_expr(base)?;
            self.discard(&ty);
            if before == self.diagnostic_count() {
                self.case_error(offset, BodyError::ConstructorQualifier(kind))?;
            }
            self.code.default_value(target);
            return Ok(());
        }
        if !argument && self.report_functional_target(target, offset, Some((base, name)))? {
            return Ok(());
        }
        // javac positions type annotations at the start of the expression, before the receiver.
        let start = self.code.position();
        let key = std::ptr::from_ref(base) as usize;
        let functional = match self.functional_target(target, offset) {
            Err(_) if self.report_unknown_reference_qualifier(base, name)? => {
                self.code.default_value(target);
                return Ok(());
            }
            result => result?,
        };
        let Some((sam, params, result)) = self.descriptor_at(
            &functional.descriptor,
            target,
            functional.descriptor.component,
            offset,
            argument,
        )?
        else {
            return Ok(());
        };
        let receiver = match interface_super {
            Some(receiver) => self.super_reference_receiver(receiver),
            None => self.reference_receiver_at(base, name, Some(offset)),
        };
        let (owner_type, qualified, super_target) = match receiver {
            Ok(receiver) => receiver,
            Err(ReceiverError::Qualifier(error)) => {
                self.reference_receiver_error(error.offset, error.kind)?;
                self.code.op(0x01, 1);
                return Ok(());
            }
            Err(ReceiverError::Other(message)) => return Err(message),
        };
        if !qualified && self.discard_missing_receiver(base, &owner_type)? {
            self.code.op(0x01, 1);
            return Ok(());
        }
        if !qualified
            && let Some(missing) = self.missing_class_path_argument(base, &owner_type, false)?
        {
            return self.reference_diagnostic(offset, false, target, BodyError::BadClass(missing));
        }
        if functional.invalid_implementation {
            if !qualified {
                self.discard(&owner_type);
            }
            self.code.op(0x01, 1);
            return Ok(());
        }
        if let Some(name) = self.classes.bad_signature_type(&owner_type)? {
            self.case_error(
                base.member_offset().unwrap_or(offset),
                BodyError::BadClass(name),
            )?;
            if !qualified {
                self.code.op(0x57, -1);
            }
            self.code.op(0x01, 1);
            return Ok(());
        }
        if !owner_type.reference() || owner_type == Type::Null {
            self.reference_receiver_error(
                offset,
                Self::invalid_reference_receiver(&owner_type, name, types, &params),
            )?;
            if !qualified {
                self.discard(&owner_type);
            }
            self.code.op(0x01, 1);
            return Ok(());
        }
        if name == "<init>"
            && qualified
            && let Type::Variable(var, _) = &owner_type
        {
            return self.reference_diagnostic(offset, true, target, BodyError::Invocation(format!("compiler.err.type.found.req: (compiler.misc.type.parameter: {var}), (compiler.misc.type.req.class.array)")));
        }
        let receiver = self.reference_class(&owner_type)?;
        if name == "<init>"
            && types.and_then(InvocationTypes::explicit).is_some()
            && self.raw_constructor(&owner_type, receiver).is_some()
        {
            return self.reference_diagnostic(
                offset,
                qualified,
                target,
                BodyError::Invocation("compiler.err.invalid.mref: kindname.constructor, (compiler.misc.mref.infer.and.explicit.params)".into()),
            );
        }
        let explicit = types.and_then(InvocationTypes::explicit);
        let (mut method, expand) = match self.referenced_method(
            base,
            &owner_type,
            name,
            explicit,
            &params,
            qualified,
            super_target,
            !self.probing_types,
        ) {
            Ok(found) => found,
            Err(error) => {
                let report = self.diagnostics.is_some() && !self.probing_types;
                let recover = !argument && report;
                let reason = match error {
                    ReferenceError::Invalid(reason) if recover => reason,
                    ReferenceError::PrivateMethod(kind) => {
                        self.recover_access_error(offset, *kind)?;
                        if !qualified {
                            self.discard(&owner_type);
                        }
                        self.code.default_value(target);
                        return Ok(());
                    }
                    ReferenceError::Plain(message) => {
                        self.classes.plain_attr_error(offset, message, || {
                            "compiler.err.prob.found.req".into()
                        });
                        if !qualified {
                            self.code.op(0x57, -1);
                        }
                        self.code.op(0x01, 1);
                        return Ok(());
                    }
                    // Report errors in the reference itself even when the reference is an argument.
                    ReferenceError::Diagnostic(message) if report => {
                        return self.reference_diagnostic(
                            offset,
                            qualified,
                            target,
                            BodyError::Invocation(message),
                        );
                    }
                    ReferenceError::Other(_)
                        if recover
                            && qualified
                            && name == "<init>"
                            && receiver.flags & (ABSTRACT | ENUM | INTERFACE) == 0
                            && let Some(reason) = self.constructor_reference_error(
                                receiver,
                                &owner_type,
                                &params,
                                base,
                            )? =>
                    {
                        reason
                    }
                    ReferenceError::Other(message)
                    | ReferenceError::Invalid(message)
                    | ReferenceError::Diagnostic(message) => {
                        return Err(message);
                    }
                };
                return self.reference_diagnostic(
                    offset,
                    qualified,
                    target,
                    BodyError::FunctionalTarget(reason),
                );
            }
        };
        if !self.probing_types
            && method.flags & STATIC != 0
            && let Expr::TypeQualifier(ty, site) = base
            && !ty.direct_arguments().is_empty()
        {
            self.attribution_error(*site, BodyError::ParameterizedStaticReference);
            self.code.op(0x01, 1);
            return Ok(());
        }
        let early_receiver = name == "<init>" && self.uninitialized_enclosing_instance(receiver)?;
        if early_receiver && !self.probing_types {
            self.reference_receiver_error(offset, BodyError::BeforeConstructor("this".into()))?;
            self.code.op(0x01, 1);
            return Ok(());
        }
        if name != "<init>"
            && let Some(owner) = owner_type.class_name()
            && !self.classes.is_bad_class(&owner)
        {
            self.classes.pass_supertypes(&owner)?;
        }
        if let Some(name) = method.bad_signature(self.classes)? {
            self.case_error(offset, BodyError::BadClass(name))?;
        }
        if super_target.is_some_and(|target| target.unavailable()) {
            self.code.op(0x57, -1);
            self.code.op(0x01, 1);
            return Ok(());
        }
        if self.pool.emitting {
            crate::lint::identity::target(
                self.classes,
                target,
                base.member_offset().unwrap_or(offset),
            );
            crate::lint::identity::invocation(self.classes, &method, types, &[], &[], false);
            if functional.serializable()
                && (self.classes.lint_serial || self.classes.warn_serial_access)
            {
                crate::lint::serial::AccessScope::Lambda.method(
                    self.classes,
                    method.owner,
                    &method,
                    Some(offset),
                    self.diagnostics.is_some(),
                );
            }
            crate::lint::api::method(
                self.classes,
                self.class,
                method.owner,
                &method,
                Some(offset),
                None,
            );
        }
        let unbound = qualified && method.flags & STATIC == 0 && name != "<init>";
        if let Some(calls) = &self.classes.this_escape
            && self.pool.emitting
            && !self.probing_types
            && !unbound
        {
            calls
                .borrow_mut()
                .record(self.class, offset, true, method.owner, &method);
        }
        if self.pool.emitting {
            if self.classes.rawtypes
                && unbound
                && let Some(offset) = base.member_offset()
                && matches!(owner_type, Type::Object(_))
                && matches!(
                    types::as_super(self.classes, &params[0], &receiver.name)?,
                    Some(Type::Object(_))
                )
            {
                self.classes
                    .warnings
                    .borrow_mut()
                    .push(crate::lint::Warning {
                        offset,
                        kind: crate::lint::WarningKind::RawType(receiver.name.clone(), Vec::new()),
                    });
            }
            // javac checks the qualifier before warning about the selected method.
            let order = match base {
                Expr::New(_, args, ..) | Expr::Anonymous(_, args) => args.end,
                // The cast warning sorts at its end, before the closing parenthesis.
                Expr::ReferenceCast(_, _, site, _) => site.end + 1,
                _ => base.member_offset().unwrap_or(offset),
            };
            // javac looks up the constructors of a raw class as for a diamond, with the class's
            // type parameters.
            let parameters = (name == "<init>").then(|| {
                let signature = receiver.signature.as_deref().unwrap_or_default();
                crate::signature::formals(signature).map_or(vec![], |(formals, _)| formals)
            });
            method.report_raw_call_at(self.classes, offset, order, parameters);
        }
        let actual = &params[usize::from(unbound)..];
        // For a signature-polymorphic method javac uses the functional descriptor as the method
        // type, retaining a declared return type other than Object.
        let polymorphic = matches!(
            method.owner.name.as_str(),
            "java/lang/invoke/MethodHandle" | "java/lang/invoke/VarHandle"
        ) && method.flags & (NATIVE | VARARGS) == NATIVE | VARARGS;
        // javac specializes the descriptor using all SAM parameters and then
        // checks it against the arguments remaining after receiver removal.
        if polymorphic && unbound && self.pool.emitting && !self.probing_types {
            use crate::diagnostics::TypePrinter;
            use crate::messages::{diag, frag, kind};
            let raw = self.diagnostics.is_some();
            let printer = TypePrinter::new(self.classes);
            let mut printer = if raw { printer } else { printer.plain() };
            let found = if actual.is_empty() {
                diag!(raw, "compiler.misc.no.args")
            } else {
                printer.print_types(actual)
            };
            let message = diag!(
                raw,
                "compiler.err.cant.apply.symbol",
                kind(raw, "method"),
                name,
                printer.print_types(&params),
                found,
                kind(raw, "class"),
                printer.class_name(&method.owner.name),
                frag!(raw, "compiler.misc.arg.length.mismatch")
            );
            if raw {
                return self.reference_diagnostic(offset, qualified, target, BodyError::Invocation(message));
            }
            self.plain_call_error(offset, message, "compiler.err.cant.apply.symbol")?;
            self.code.default_value(target);
            return Ok(());
        }
        let expand = expand && !polymorphic;
        if polymorphic && matches!(&method.ret, Type::Object(n) if n == "java/lang/Object") {
            method.result = result.clone();
        }
        if let Some(reason) =
            self.infer_reference_result(&mut method, &owner_type, &params, unbound, &result, base, offset)
        {
            if !argument && !self.probing_types && self.diagnostics.is_some() {
                return self.reference_diagnostic(
                    offset,
                    qualified,
                    target,
                    BodyError::FunctionalTarget(reason),
                );
            }
            return Err(reason);
        }
        if self.pool.emitting
            && expand
            && let Some(Type::Array(element, _)) = method.params.last()
        {
            method.warn_varargs_array(self.classes, offset, offset, element);
        }
        if method.owner.binary_on_class_path
            && let Some(missing) = self.classes.missing_binary_result(&method.ret)?
        {
            return self.reference_diagnostic(offset, qualified, target, BodyError::BadClass(missing));
        }
        // An inferred target can hold the capture of this reference's return type (JLS 18.2.1).
        if result != Type::Void
            && !self.convertible(&method.result, &result, true)?
            && !self.convertible(
                &types::capture_at(
                    self.classes,
                    method.result.clone(),
                    infer::reference_result_site(base),
                ),
                &result,
                true,
            )?
        {
            if !argument
                && !self.probing_types
                && self.diagnostics.is_some()
                && let Some(reason) = self.reference_return_reason(&method.result, &result)?
            {
                return self.reference_diagnostic(
                    offset,
                    qualified,
                    target,
                    BodyError::FunctionalTarget(format!(
                        "(compiler.misc.incompatible.ret.type.in.mref: {reason})"
                    )),
                );
            }
            return Err(format!(
                "incompatible return type for method reference {name}"
            ));
        }
        self.record_unchecked(
            &method.result,
            &result,
            Some(offset),
            None,
            usage != FunctionalUse::Assignment,
        )?;
        if early_receiver {
            self.code.op(0x01, 1);
            return Ok(());
        }
        let allowed = self
            .checked_functional_throws(target, sam, offset)?
            .unwrap_or_else(|| {
                sam.exceptions
                    .iter()
                    .cloned()
                    .map(|name| Type::Object(name.into()))
                    .collect()
            });
        let exceptions = method.throws();
        for exception in exceptions.iter() {
            let name = exception.class_name().ok_or("invalid exception type")?;
            if self
                .classes
                .is_subtype(&name, "java/lang/RuntimeException")?
                || self.classes.is_subtype(&name, "java/lang/Error")?
                || allowed
                    .iter()
                    .any(|bound| types::assignable(self.classes, exception, bound).unwrap_or(false))
            {
                continue;
            }
            if !self.probing_types {
                if self.diagnostics.is_some() {
                    let types = crate::diagnostics::print_types(self.classes, &exceptions);
                    return self.reference_diagnostic(
                        offset,
                        qualified,
                        target,
                        BodyError::Invocation(format!(
                            "compiler.err.incompatible.thrown.types.in.mref: {types}"
                        )),
                    );
                }
                return Err(format!(
                    "unhandled checked exception {name} in method reference"
                ));
            }
        }
        let intersection_receiver = owner_type.intersection_bounds().is_some();
        let mut captures = vec![];
        // Like javac's lambda for `Inner::new`, an instance method obtains its own enclosing
        // instance.
        let lowered_constructor = name == "<init>"
            && self.lambda_site.is_some()
            && (self.constructor_outer_parameter().is_some()
                || (!self.before_super
                    && matches!(self.lambda_receivers, ReceiverUses::Observe(_))))
            && receiver.outer_instance().is_some()
            && self
                .enclosing_instance(receiver)?
                .is_some_and(|scope| scope.name != self.class.name);
        let outer_from_this = name == "<init>"
            && !lowered_constructor
            && (receiver.outer_instance().is_some() || self.captures_via_this(receiver)?)
            && !self.before_super
            && self.method.flags & STATIC == 0;
        let from_this = outer_from_this || super_target.is_some() && !self.before_super;
        if let Some(receiver) = super_target {
            let capture = if from_this { self.class } else { receiver.host };
            captures.push(Type::Object(capture.name.clone().into()));
        } else if !qualified {
            let mut cast_site = base.member_offset().unwrap_or(offset);
            if self.classes.compiler_level >= 25
                && matches!(owner_type, Type::Capture(_))
                && owner_type.intersection_bounds().is_some()
                && !self.type_accessible(method.qualifier)?
            {
                self.case_error(
                    cast_site,
                    BodyError::InaccessibleMember("<captured wildcard>".into(), "null".into(), 0),
                )?;
                cast_site = offset;
            }
            let read = self.code.stack_type(&owner_type);
            let capture = self
                .cast_intersection_receiver(&owner_type, method.qualifier, |_| Some(cast_site))?
                .unwrap_or(match owner_type {
                    Type::Capture(_) | Type::Intersection(_) => read,
                    _ => owner_type,
                });
            // Whether javac 25's `TransTypes` makes the reference a lambda, before `Lower`.
            let early_lambda = self.classes.compiler_level >= 24
                && (expand
                    || self.classes.target_level < 15
                        && method.flags & PRIVATE != 0
                        && self.class.name != method.owner.name
                    || params.iter().any(|t| t.intersection_bounds().is_some())
                    || method.flags & PROTECTED != 0
                        && package(&method.owner.name) != package(&self.class.name)
                    || !self.type_accessible(method.owner)?);
            // Otherwise its `LambdaToMethod` sees an outer `X.this` after `Lower` made it a field
            // read.
            let lowered_outer = self.classes.compiler_level >= 24
                && !early_lambda
                && matches!(base, Expr::EnclosingThis(class, _) if *class != self.class.name);
            // `TransTypes` casts the null-checked receiver of a type variable type to its erasure.
            if early_lambda
                && matches!(capture, Type::Variable(..))
                && let Some(name) = capture.erased().class_name()
            {
                self.code.indexed(0xc0, self.pool.class(&name), 0);
            }
            // Like javac's `makeNullCheck`, treat `this`, `X.this` and `new` as non-null. Gen
            // loads only the value of a null check with a constant type.
            if (lowered_outer
                || !matches!(
                    base,
                    Expr::This(_)
                        | Expr::EnclosingThis(..)
                        | Expr::New(..)
                        | Expr::MemberNew(..)
                        | Expr::Anonymous(..)
                ))
                && self.constant(base)?.is_none()
            {
                self.check_not_null(self.tree_site(base).or(Some(offset)));
            }
            captures.push(capture);
        } else if outer_from_this {
            captures.push(self.load_this()?);
        } else if name == "<init>"
            && let Some(outer) = receiver.outer_instance()
        {
            self.load_enclosing_instance_at(receiver, Some(offset))?;
            captures.push(Type::Object(outer.into()));
        }
        let local_constructor =
            name == "<init>" && !(outer_from_this && self.captures_via_this(receiver)?);
        let constructor_captures = if local_constructor {
            self.constructor_lambda_captures(receiver)?
        } else {
            Vec::new()
        };
        if local_constructor {
            for c in &constructor_captures {
                self.load_captured(c)?;
                captures.push(c.field.ty.clone());
            }
        }
        if !captures.is_empty() && (super_target.is_some() || qualified) {
            self.coverage_captures += 1;
        }
        let is_static = method.flags & STATIC != 0;
        // javac turns such a reference into a lambda.
        let depth = self.access_frames.len();
        let lower = protected::enter_lambda(self.classes, self.class);
        self.defer_lambda_accesses();
        let bridge = if let Some(target) = super_target
            && !self.private_access_needed(&method)
        {
            target
                .bridged(self.class)
                .then(|| self.super_call_index(target, &method, Some(offset)))
        } else {
            (method.access_from.name != self.class.name)
                .then(|| self.protected_call_index(&method, Some(offset)))
        };
        self.finish_lambda_accesses(depth);
        drop(lower);
        let sam_owner = functional.descriptor.owner;
        let serial = if functional.serializable() {
            let mut captured = Vec::new();
            // javac 25's lambda captures a bound receiver as `rec$`.
            if self.classes.compiler_level >= 24
                && !qualified
                && super_target.is_none()
                && let Some(ty) = captures.first()
            {
                captured.push(("rec$".to_owned(), ty.clone()));
            }
            if local_constructor {
                for c in &constructor_captures {
                    // Lower substitutes the enclosing class's capture field before
                    // LambdaToMethod names the synthetic method on javac 24+.
                    let capture = if self.classes.compiler_level >= 24
                        && let Some((_, field)) = self.enclosing_capture(&c.variable)?
                    {
                        (field.field.name.clone(), field.field.ty.erased())
                    } else {
                        (
                            local_classes::variable_name(&c.variable).to_owned(),
                            c.field.ty.clone(),
                        )
                    };
                    captured.push(capture);
                }
            }
            Some(self.serial_lambda_prefix(LambdaOrigin::MethodReference, sam_owner, &captured))
        } else {
            None
        };
        // javac's `interfaceParameterIsIntersectionOrUnionType` checks only the descriptor's
        // parameters. A signature-polymorphic method keeps its own handle here.
        let intersection_params = params.iter().any(|t| t.intersection_bounds().is_some());
        // javac numbers lambdas in the receiver first, and javac 24+ also adds their methods first.
        let receiver_end = self.pool.lambdas_end(outer_lambdas);
        let position = receiver_end.map_or(offset, |end| end.max(offset));
        let order = if self.classes.compiler_level >= 24 {
            (position, position)
        } else {
            (position, offset)
        };
        // javac generates the lambda's method after the one that creates the lambda.
        let call_site = || descriptor(&captures, &Type::Object(functional.class.clone().into()));
        let implementation = if polymorphic && !intersection_params {
            let member = LambdaMember::new(
                &method.owner.name,
                name,
                descriptor(actual, &method.result),
                false,
            );
            (if method.flags & STATIC != 0 { 6 } else { 5 }, member)
        } else if name == "clone"
            && matches!(method.result, Type::Array(..))
            && method.owner.name == "java/lang/Object"
        {
            let array = &method.result;
            if self.classes.compiler_level >= 24 && !qualified {
                let slot = self.scratch_slot();
                self.code.store(slot, &captures[0])?;
                self.code.load(slot, &captures[0])?;
            }
            let receiver = if self.classes.compiler_level >= 24 {
                array.clone()
            } else {
                sam.params
                    .first()
                    .map_or(array.clone(), |(_, t)| t.erased())
            };
            self.pool.descriptor(&call_site());
            let mut adapter = lambda_method("lambda$".into(), true, result.clone(), sam);
            adapter.exceptions.clear();
            adapter.params.push(("array".into(), receiver.clone()));
            let mut code = Code::default();
            code.mark_line(self.class.source.as_ref().and_then(|s| s.line(offset)));
            code.load(0, &receiver)?;
            if receiver != *array {
                let name = array.class_name().ok_or("expected array type")?;
                code.indexed(0xc0, self.pool.class(&name), 0);
            }
            let clone = self
                .pool
                .method(&array.descriptor(), "clone", "()Ljava/lang/Object;");
            code.indexed(0xb6, clone, 0);
            // javac 21's `MemberReferenceToLambda` coerces the call to the array type, even
            // for a `void` method.
            let cast = if self.classes.compiler_level < 24 {
                Some(array)
            } else {
                Some(&result).filter(|r| {
                    **r != Type::Void && r.erased() != Type::Object("java/lang/Object".into())
                })
            };
            if let Some(name) = cast.and_then(|t| t.erased().class_name().map(Cow::into_owned)) {
                code.indexed(0xc0, self.pool.class(&name), 0);
            }
            if result == Type::Void {
                code.op(0x57, -1);
                code.op(0xb1, 0);
            } else {
                code.op(0xb0, -1);
            }
            let body = self.prepare_synthetic(
                LambdaOrigin::MethodReference,
                key,
                order,
                &adapter,
                serial,
            );
            (6, self.shared_synthetic(body, adapter, code, None)?)
        } else if expand
            || super_target.is_some()
            || name == "<init>" && self.inner_or_local(receiver)?
            || self.classes.target_level < 15
                && method.flags & PRIVATE != 0
                && self.class.name != method.owner.name
            || intersection_params
            || method.flags & PROTECTED != 0
                && package(&method.owner.name) != package(&self.class.name)
            || !self.type_accessible(method.owner)?
        {
            self.pool.descriptor(&call_site());
            self.early_lambda = true;
            if self.classes.compiler_level >= 24 && !qualified && super_target.is_none() {
                let slot = self.scratch_slot();
                let receiver = &captures[0];
                self.code.store(slot, receiver)?;
                self.code.load(slot, receiver)?;
            }
            let inputs = if polymorphic {
                let mut inputs = captures[usize::from(from_this)..].to_vec();
                inputs.extend(params.iter().map(Type::erased));
                inputs
            } else {
                self.adapter_inputs(
                    &captures[usize::from(from_this)..],
                    &method,
                    sam,
                    &params,
                    unbound,
                    expand,
                )
            };
            let shape = AdapterShape {
                constructor_captures,
                expand,
                bridge,
                serial,
                from_this,
                super_target,
                offset,
                order,
                polymorphic: polymorphic.then(|| descriptor(actual, &method.result)),
            };
            let member = self.reference_adapter(key, &method, &inputs, &result, sam, shape)?;
            let kind = if from_this {
                self.instance_handle_kind(self.class, PRIVATE)
            } else {
                6
            };
            (kind, member)
        } else if let Some(index) = bridge {
            (
                6,
                self.pool
                    .lambda_member(index)
                    .ok_or("missing access method")?,
            )
        } else {
            // An intersection inherits Object's implementation even when one of
            // its interfaces redeclares the method. SerializedLambda reports the
            // resolved virtual method, so the deserializer must agree with it.
            let owner = if intersection_receiver
                && method.owner.flags & INTERFACE != 0
                && !is_static
                && is_object_method(&method)
            {
                self.classes.get("java/lang/Object")?
            } else if method.owner.name == "java/lang/Object"
                && method.qualifier.flags & INTERFACE != 0
            {
                // For ordinary interface lookup Attr copies the Object method into the interface.
                method.qualifier
            } else {
                method.owner
            };
            let interface = owner.flags & INTERFACE != 0;
            let kind = if name == "<init>" {
                8
            } else if is_static {
                6
            } else {
                self.instance_handle_kind(owner, method.flags)
            };
            let descriptor = if interface {
                method.descriptor()
            } else {
                receiver.binary_descriptor(&method)
            };
            let member = LambdaMember::new(&owner.name, name, descriptor, interface);
            (kind, member)
        };
        // javac deserializes an Object method inherited by an interface as an Object method.
        let object_method = implementation.0 == 9 && method.owner.name == "java/lang/Object";
        if let Some(types) = types {
            self.code.annotate_instruction_at(
                start,
                &types.annotations,
                self.pool,
                AnnotationScope::new(self.class, self.method.flags),
                self.classes,
            )?;
        }
        self.check_functional_access(target, &params, &result, &allowed, offset, offset)?;
        self.functional_factory(
            &functional,
            sam,
            &captures,
            implementation,
            &descriptor(&params, &result),
            object_method,
            offset,
        )
    }
}
