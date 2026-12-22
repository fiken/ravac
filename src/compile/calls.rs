mod abstracts;
mod diagnostics;
mod missing;
use super::*;
use abstracts::{AbstractArity, MethodGroups};
use std::ops::ControlFlow;

pub type MethodOwners<'a> = std::rc::Rc<std::cell::RefCell<ClassLookups<'a>>>;

/// Repeated lookups shared across classes being compiled.
#[derive(Default)]
pub struct ClassLookups<'a> {
    /// Method lookup classes in a hierarchy, keyed by class address.
    pub(super) owners: HashMap<usize, std::rc::Rc<[&'a Class]>>,
    method_ranges: HashMap<usize, MethodRanges<'a>>,
    /// Type names looked up by the class at address `scope`.
    pub(super) scope: usize,
    /// Type names in qualifiers.
    pub(super) qualifiers: HashMap<String, Option<&'a Class>>,
    /// Classes in `new` expressions.
    pub(super) constructed: HashMap<String, &'a Class>,
    /// `class_method_groups` by scope, super host, owner, receiver, name, arity and access.
    groups: HashMap<GroupKey, MethodGroups<'a>>,
    /// `imported_methods` by class address, name and arity.
    imported: HashMap<(usize, String, Option<usize>), ImportedMethods<'a>>,
    /// `lexical_method_owner` by class address and name.
    pub(super) method_scopes: HashMap<(usize, String), Option<&'a Class>>,
    /// Field searches by scope, caller and name.
    pub(super) fields: HashMap<(usize, usize, String), crate::classpath::FieldSearch<'a>>,
}

struct ImportedMethods<'a> {
    methods: Vec<Candidate<'a>>,
    // A literal's value is irrelevant to invocation conversion. Keep
    // the mask with the exact list it indexes, not a copy of each method.
    literal_masks: std::cell::RefCell<HashMap<Type, Vec<bool>>>,
}

/// For large classes, index the span from the first to the last declaration
/// of each name once repeated lookups justify the cost.
#[derive(Default)]
struct MethodRanges<'a> {
    scans: u8,
    by_name: HashMap<&'a str, std::ops::Range<usize>>,
}

impl ClassLookups<'_> {
    /// Removes all entries, keeping the tables' capacity.
    pub fn clear(&mut self) {
        let Self {
            owners,
            method_ranges,
            scope,
            qualifiers,
            constructed,
            groups,
            imported,
            method_scopes,
            fields,
        } = self;
        owners.clear();
        method_ranges.clear();
        *scope = 0;
        qualifiers.clear();
        constructed.clear();
        groups.clear();
        imported.clear();
        method_scopes.clear();
        fields.clear();
    }
}

type GroupKey = (usize, usize, usize, Option<Type>, String, Option<usize>, u8);

/// Whether a class lives as long as the class being compiled, so its address can key a memo.
/// Probes may enter local and anonymous classes anew.
pub(super) fn lasting_class(class: &Class) -> bool {
    !class
        .name
        .split('$')
        .skip(1)
        .any(|part| part.starts_with(|c: char| c.is_ascii_digit()))
}

impl ClassLookups<'_> {
    /// Prepares the type name tables for the class at address `scope`.
    pub(super) fn enter(&mut self, scope: usize) -> &mut Self {
        if self.scope != scope {
            self.scope = scope;
            self.qualifiers.clear();
            self.constructed.clear();
        }
        self
    }
}

#[derive(Clone, Copy)]
pub(super) enum ConstructorUse {
    New {
        diamond: bool,
        /// The qualifier is raw, so a class without type parameters is too.
        raw: bool,
    },
    Super { raw: bool },
}

#[derive(Clone, Copy, PartialEq)]
#[repr(u8)]
pub(super) enum MethodAccess {
    Invocation,
    Reference,
    All,
}

#[derive(Clone, Copy)]
pub(super) enum ReceiverType<'a> {
    Lexical(Option<&'a Type>),
    Explicit(Option<&'a Type>),
    Diamond(Option<&'a Type>),
}

impl<'a> ReceiverType<'a> {
    pub(super) fn allocation(ty: Option<&'a Type>, diamond: bool) -> Self {
        if diamond {
            Self::Diamond(ty)
        } else {
            Self::Explicit(ty)
        }
    }

    pub(super) fn ty(self) -> Option<&'a Type> {
        match self {
            Self::Lexical(ty) | Self::Explicit(ty) | Self::Diamond(ty) => ty,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum ArgumentCheck<'t> {
    Applicability,
    TraceSuper,
    Invocation {
        originals: Option<&'t [Expr]>,
        unchecked: bool,
        explicit: Option<&'t [Type]>,
    },
}

pub(super) enum RejectedCandidates<'m, 'a> {
    Overloads(&'m [Candidate<'a>]),
    Selected(&'m Candidate<'a>),
    Inaccessible(&'m [Candidate<'a>]),
    InaccessibleReceiver(&'m [Candidate<'a>], Option<&'m [Type]>),
    Explicit(&'m [Candidate<'a>], &'m [Type]),
    Constructors { diamond: bool },
    RawMethodReference(&'m [Candidate<'a>]),
    RawConstructorReference(references::RawConstructor),
}

impl<'t> ArgumentCheck<'t> {
    pub(super) fn rejected<'m, 'a>(self, methods: &'m [Candidate<'a>]) -> RejectedCandidates<'m, 'a>
    where
        't: 'm,
    {
        match self {
            Self::Invocation {
                explicit: Some(args),
                ..
            } => RejectedCandidates::Explicit(methods, args),
            _ => RejectedCandidates::Overloads(methods),
        }
    }
}

#[derive(Clone, Copy)]
enum ArgumentOrder {
    Source,
    Reverse,
}

/// How typing one argument ends: with its type, already recorded, or ending the call.
enum TypedArgument {
    Type(Type),
    Recorded,
    Abort,
}

#[derive(Default)]
pub(super) struct ArgumentErrors {
    // Candidates with an exact reference typed without a jointly inferred target.
    reference_bound_checks: Vec<usize>,
    functional_arguments: Vec<usize>,
    invalid_raw_target: Option<usize>,
    deferred: Vec<std::ops::Range<usize>>,
    pub(super) erroneous: bool,
    failed_value: bool,
    last_failed: bool,
    failed_arguments: Vec<usize>,
    /// A nested generic call whose joint inference with the sole candidate fails.
    lifted_failure: Option<usize>,
}

pub(super) fn deferred_argument(arg: &Expr) -> bool {
    matches!(
        arg,
        Expr::Call(_, _, _, None, _)
            | Expr::Lambda(_)
            | Expr::MethodReference(..)
            | Expr::ArrayConstructor(..)
            | Expr::Conditional(..)
            | Expr::Switch(_)
            | Expr::New(_, _, true, _)
    ) || matches!(arg, Expr::MemberNew(_, new) if new.args.diamond.is_some())
}

/// javac warns about a raw call after attributing the standalone arguments, before the others.
pub(super) fn raw_call_order(args: &[Expr], offset: usize, end: usize) -> usize {
    let warns = |arg: &Expr| {
        !deferred_argument(arg)
            && !matches!(
                arg,
                Expr::Name(..) | Expr::Field(..) | Expr::This(_) | Expr::ClassLiteral(..)
                    | Expr::Null | Expr::String(_) | Expr::Int(_)
            )
            && !matches!(arg, Expr::New(Type::Parameterized(..), new, ..) if new.values.is_empty())
    };
    let Some(last) = args.iter().rposition(warns) else {
        return offset;
    };
    args.get(last + 1).map_or(end, |next| first_value_site(next).unwrap_or(end))
}

fn call_argument_at(expr: &Expr, pos: usize) -> bool {
    matches!(expr, Expr::Call(_, _, args, None, Some(site)) if site.arguments == pos
        || args.iter().any(|arg| call_argument_at(arg, pos)))
}

impl ArgumentErrors {
    pub(super) fn invalid_value(&self) -> bool {
        self.erroneous || self.failed_value
    }

    pub(super) fn record(
        &mut self,
        ctx: &Context<'_, '_>,
        index: usize,
        arg: &Expr,
        ty: &Type,
        start: usize,
    ) {
        let end = ctx.diagnostic_count();
        let failed_value = ctx.failed_value(arg);
        self.failed_value |= failed_value;
        self.last_failed = failed_value;
        if failed_value {
            self.failed_arguments.push(index);
        }
        if start >= end {
            self.erroneous |= failed_value;
            return;
        }
        self.erroneous |= erroneous_value(arg, ty);
        if deferred_argument(arg) || ctx.grouped_argument(index) {
            self.deferred.push(start..end);
        }
    }

    pub(super) fn report_receiver(
        &self,
        ctx: &mut Context<'_, '_>,
        offset: usize,
        error: BodyError,
    ) -> Result<()> {
        let Some(errors) = ctx.diagnostics.as_deref_mut() else {
            if ctx.probing_types {
                return Err(error.plain_message(ctx.classes));
            }
            ctx.attribution_error(offset, error);
            return Ok(());
        };
        errors.push(BodyDiagnostic {
            offset,
            kind: error,
        });
        self.finish(errors, ArgumentOrder::Source);
        Ok(())
    }

    fn finish(&self, errors: &mut Vec<BodyDiagnostic>, order: ArgumentOrder) {
        // javac reattributes deferred arguments in reverse order after overload lookup fails.
        let mut deferred = Vec::new();
        for range in self.deferred.iter().rev() {
            let drained = errors.drain(range.clone());
            match order {
                ArgumentOrder::Reverse => deferred.extend(drained),
                ArgumentOrder::Source => deferred.extend(drained.rev()),
            }
        }
        if matches!(order, ArgumentOrder::Source) {
            deferred.reverse();
        }
        errors.append(&mut deferred);
    }
}

#[derive(Clone, Copy, PartialEq)]
enum AmbiguousCall {
    Invocation,
    Diamond,
    AnonymousSuper,
}

enum OverloadTarget {
    Argument(Option<usize>),
    Captured(Option<usize>),
}

#[derive(Clone)]
pub(super) struct Candidate<'a> {
    pub(super) method: &'a Method,
    pub(super) raw_receiver: bool,
    pub(super) unchecked_inference: bool,
    /// Unchecked conversion during invocation type inference, after applicability.
    unchecked_target: Option<Box<[Type]>>,
    abstract_arity: AbstractArity,
    pub(super) imported: bool,
    pub(super) competing_overload: bool,
    pub(super) fixed_parameters: bool,
    pub(super) capture_mismatch: Option<Box<infer::CaptureMismatch>>,
    /// Why JLS 18.5.1 rejects a candidate the argument types alone accept.
    pub(super) driver_inapplicable: Option<String>,
    pub(super) inferred_exceptions: Option<Vec<Type>>,
    pub(super) access_from: &'a Class,
    pub(super) owner: &'a Class,
    pub(super) qualifier: &'a Class,
    pub(super) params: Vec<Type>,
    pub(super) result: Type,
    pub(super) inference_target: Option<Type>,
    /// Whether an argument of the call with `inference_target` is a conditional or switch.
    pub(super) branch_arguments: bool,
    /// The types of typed arguments that stand for inference variables of nested calls, and their
    /// type arguments.
    pub(super) nested_results: Vec<Type>,
    /// The arguments with such variables only in their type arguments.
    pub(super) rebuilt_results: Vec<usize>,
    /// The types of the branches of typed arguments, by argument (see `infer::branch_types`).
    pub(super) branch_types: Vec<(usize, Vec<Type>)>,
    /// Object selected over a single, fixed class parameter for a poly branch.
    class_fallback: bool,
    /// Why inference could not include the target type (see `InferredCall::target_error`).
    pub(super) target_error: Option<String>,
    /// `target_error` comes from inferring the invocation type, not from the result's fit.
    pub(super) forced_target_error: bool,
}

impl ArrayTarget {
    // A fixed array can target a supplier in an immediate result expression.
    // Do not pass that target through a further generic invocation.
    pub(super) fn for_argument(
        ctx: &Context<'_, '_>, index: usize, target: &Type, arg: &Expr, methods: &[Candidate<'_>],
    ) -> Self {
        if !matches!(target, Type::Array(..)) {
            return Self::Inferred;
        }
        if index == 1 && infer::fixed_array_branch(ctx, target, arg) {
            return Self::Fixed;
        }
        if methods.iter().any(|m| m.generic() && m.binary_signature.as_deref()
            .is_some_and(|sig| sig.contains(":T")))
        {
            if !ctx.probing_types && ctx.top_level_call()
                && methods.iter().all(|m| m.fixes_parent_array(ctx.classes, index, target) == Some(true)
                    || m.inference_target.as_ref().is_some_and(|t| !t.direct_arguments().is_empty())
                        && m.fixes_array_argument(ctx.classes, index, target) == Some(true))
            {
                return Self::Assignment;
            }
            return Self::Dependent;
        }
        // A nested invocation can still receive a provisional target from
        // a sibling. Only commit to an outer assignment after selection.
        if !ctx.probing_types && ctx.top_level_call() && !methods.is_empty()
            && !types::has_wildcard(infer::array_leaf(target).direct_arguments())
            && methods.iter().all(|m| m.fixes_array_argument(ctx.classes, index, target) == Some(true))
        {
            return Self::Assignment;
        }
        if methods.iter().all(|m| !m.generic())
            && !matches!(arg, Expr::Null)
            && specificity::all_results(arg, &mut |part| {
                if matches!(part, Expr::Null) {
                    return true;
                }
                let Expr::Call(_, _, args, None, _) = part else { return false };
                // A nested factory with no non-null arguments can leave
                // the varargs component fresh. With additional inputs the
                // enclosing overload may still constrain the result.
                if matches!(args.as_slice(), [Expr::Call(_, _, inputs, _, _)]
                    if inputs.iter().all(|e| matches!(e, Expr::Null)))
                {
                    return true;
                }
                // Only the supplier contributes a value. Other operands
                // of the factory could impose their own type constraints.
                let mut inputs = args.iter().filter(|a| !matches!(a, Expr::Null));
                matches!(inputs.next(), Some(Expr::Lambda(l)) if l.params.is_empty()
                    && inputs.next().is_none()
                    && specificity::lambda_results(l).iter().any(|r| matches!(r, Expr::Call(..))))
            })
        {
            return Self::Fixed;
        }
        Self::Inferred
    }
}

impl Candidate<'_> {
    fn method_variable_result(&self) -> bool {
        let Some((formals, rest)) = self.binary_signature.as_deref().and_then(crate::signature::formals) else {
            return false;
        };
        let ret = rest.split_once(')').map_or("", |(_, r)| r);
        let ret = ret.split('^').next().unwrap_or(ret);
        formals.iter().any(|(n, _)| ret == format!("T{n};"))
    }

    fn boolean_or_numeric_result(&self) -> Option<bool> {
        if let Some(signature) = self.binary_signature.as_deref()
            && signature.split_once(')')?.1.starts_with('T')
        {
            // A method variable is not a wrapper before inference. A
            // receiver variable may already have a concrete substitution.
            if self.method_variable_result() { return Some(false); }
            return types::wrapper_primitive(&self.result).map(|_| true);
        }
        match &self.result {
            Type::Boolean => Some(true),
            t if t.numeric() => Some(true),
            t @ Type::Object(_) => Some(types::wrapper_primitive(t).is_some()),
            Type::Parameterized(..) | Type::Array(..) => Some(false),
            _ => None,
        }
    }
}

pub(super) struct ArgumentCode {
    /// Position of the call or field that is the argument.
    read: Option<usize>,
    code: Code,
    /// javac's start of the argument.
    start: Option<usize>,
    erased_read: Option<Box<erasure::ErasedRead>>,
}

struct EvaluatedArguments {
    actual: Vec<Type>,
    code: Vec<ArgumentCode>,
    errors: ArgumentErrors,
    captured: Vec<infer::CapturedCall>,
}

#[derive(Clone, Copy)]
pub(super) struct VarargsSite {
    pub offset: usize,
    pub order: usize,
}

impl From<usize> for VarargsSite {
    fn from(offset: usize) -> Self {
        Self {
            offset,
            order: offset,
        }
    }
}

pub(super) struct SelectedCall<'m, 'a> {
    pub(super) method: &'m Candidate<'a>,
    /// Return type and thrown types after an unchecked argument conversion: javac erases the
    /// types instantiated without the target type.
    pub(super) unchecked: Option<(Type, Option<Vec<Type>>)>,
    pub(super) actual: Vec<Type>,
    recovered_actual: Option<Vec<Type>>,
    code: Vec<ArgumentCode>,
    pub(super) captured: Vec<infer::CapturedCall>,
    pub(super) errors: ArgumentErrors,
    pub(super) expand: bool,
    /// Operands below the arguments, for the frames of arguments compiled in advance.
    below: Vec<Held>,
    /// The arguments are already on the stack, the trailing ones packed into their array.
    pub(super) packed: bool,
}

/// A `SelectedCall` that names its method by position among the candidates.
pub(super) struct SelectedAt {
    method: usize,
    unchecked: Option<(Type, Option<Vec<Type>>)>,
    actual: Vec<Type>,
    recovered_actual: Option<Vec<Type>>,
    code: Vec<ArgumentCode>,
    captured: Vec<infer::CapturedCall>,
    errors: ArgumentErrors,
    expand: bool,
}

impl SelectedAt {
    fn offset(mut self, by: usize) -> Self {
        self.method += by;
        self
    }

    fn attach<'m, 'a>(self, methods: &'m [Candidate<'a>]) -> SelectedCall<'m, 'a> {
        SelectedCall {
            method: &methods[self.method],
            unchecked: self.unchecked,
            actual: self.actual,
            recovered_actual: self.recovered_actual,
            code: self.code,
            captured: self.captured,
            errors: self.errors,
            expand: self.expand,
            below: vec![],
            packed: false,
        }
    }
}

impl SelectedCall<'_, '_> {
    /// Emits the arguments in `code`, compiled in advance, above `below` on the stack.
    pub(super) fn stack_arguments(&mut self, code: Vec<Code>, below: Vec<Held>) {
        if code.is_empty() {
            return;
        }
        for (arg, code) in self.code.iter_mut().zip(code) {
            arg.code = code;
            arg.erased_read = None;
        }
        self.below = below;
    }

    pub(super) fn recovered_names(&self) -> bool {
        self.recovered_actual.is_some()
    }

    pub(super) fn report_warnings(
        &self,
        ctx: &Context<'_, '_>,
        offset: usize,
        end: usize,
        args: &[Expr],
        positions: &[usize],
        lifted: bool,
    ) {
        let classes = ctx.classes;
        self.method.report_raw_call_at(
            classes,
            offset,
            if classes.compiler_level >= 25 && self.errors.invalid_value() {
                end
            } else {
                raw_call_order(args, offset, end)
            },
            None,
        );
        // An enclosing invocation owns the warning for a poly argument.
        if !lifted && self.unchecked.is_none()
            && let Some(actual) = &self.method.unchecked_target
        {
            self.method.warn_unchecked_arguments(ctx, actual, offset, end, positions, |_| None);
        } else {
            self.report_unchecked(ctx, offset, end, positions);
        }
        self.warn_varargs_creation(ctx, offset, end);
    }

    pub(super) fn warn_varargs_creation(&self, ctx: &Context<'_, '_>, offset: usize, end: usize) {
        let method = self.method;
        if self.expand
            && method.target_error.is_none()
            && let Some(Type::Array(element, _)) = method.params.last()
        {
            method.warn_varargs_array(ctx, offset, end, element);
        }
    }

    pub(super) fn warn_identity(
        &self,
        ctx: &Context<'_, '_>,
        types: Option<&InvocationTypes>,
        positions: &[usize],
    ) {
        if ctx.pool.emitting {
            crate::lint::identity::invocation(
                ctx.classes,
                self.method,
                types,
                &self.actual,
                positions,
                self.expand,
            );
        }
    }
    /// `varargs.unsafe.use.varargs.param` for arguments against the instantiated parameters.
    pub(super) fn warn_unsafe_varargs(
        &self,
        ctx: &Context<'_, '_>,
        args: &[Expr],
        positions: &[usize],
    ) {
        if args.is_empty() || ctx.trusted_parameter().is_none() {
            return;
        }
        let method = self.method;
        let hidden = types::hidden_parameters(method.owner, method);
        let params = method.params.get(hidden..).unwrap_or_default();
        let declared: Vec<Type> = method
            .binary_signature
            .as_deref()
            .and_then(crate::signature::warning_parameters)
            .map(|(_, params)| params)
            .filter(|declared| declared.len() == params.len())
            .unwrap_or_else(|| {
                method.method.params[hidden..]
                    .iter()
                    .map(|(_, t)| t.clone())
                    .collect()
            });
        ctx.warn_unsafe_varargs_arguments(
            method.method,
            &declared,
            params,
            self.expand,
            args,
            positions,
        );
    }

    /// javac's `unchecked.meth.invocation.applied` and the unchecked argument conversions.
    pub(super) fn report_unchecked(
        &self,
        ctx: &Context<'_, '_>,
        offset: usize,
        end: usize,
        positions: &[usize],
    ) {
        let method = self.method;
        if self.unchecked.is_some() {
            method.warn_unchecked_arguments(
                ctx,
                self.recovered_actual.as_deref().unwrap_or(&self.actual),
                offset,
                end,
                positions,
                |i| {
                    let params = &method.params;
                    if self.expand && i + 1 >= params.len() {
                        if let Some(Type::Array(element, _)) = params.last() {
                            return Some((element.as_ref(), true));
                        }
                        None
                    } else {
                        params.get(i).map(|p| (p, false))
                    }
                },
            );
        }
    }

    pub(super) fn check_varargs_access(
        &self,
        ctx: &mut Context<'_, '_>,
        offset: Option<usize>,
        diamond: Option<usize>,
        source_types: &[Type],
    ) -> Result<bool> {
        if !self.expand || !ctx.pool.emitting {
            return Ok(true);
        }
        let Some(Type::Array(element, _)) = self.method.params.last() else {
            return Err("invalid varargs descriptor".into());
        };
        let erased = element.erased();
        let mut leaf = &erased;
        while let Type::Array(component, _) = leaf {
            leaf = component;
        }
        let Type::Object(name) = leaf else {
            return Ok(true);
        };
        // javac gives a missing type or one from a hidden package an erroneous type.
        if ctx.classes.missing_type(leaf)
            || ctx.type_accessible(ctx.classes.get(name)?)?
            || ctx.classes.hidden_import(name)
        {
            return Ok(true);
        }
        let ty = crate::diagnostics::TypePrinter::new(ctx.classes).print(element);
        if let Some((diagnostics, pos)) = ctx.diagnostics.as_deref_mut().zip(diamond.or(offset)) {
            let actual = if source_types.is_empty() {
                &self.actual
            } else {
                source_types
            };
            let message = self.inaccessible_varargs_message(
                ctx.classes,
                ctx.class,
                &ty,
                actual,
                diamond.is_some(),
            );
            diagnostics.push(BodyDiagnostic {
                offset: pos,
                kind: BodyError::Invocation(message),
            });
            return Ok(false);
        }
        Err(format!(
            "varargs element type {ty} is inaccessible from {}",
            ctx.class.name
        ))
    }

    fn inaccessible_varargs_message(
        &self,
        classes: &Classes<'_>,
        caller: &Class,
        ty: &str,
        actual: &[Type],
        diamond: bool,
    ) -> String {
        let origin = if let Some(local) = &caller.local {
            local.name.clone()
        } else if caller.anonymous.is_some() {
            format!(
                "compiler.misc.anonymous.class: {}",
                caller.name.replace('/', ".")
            )
        } else {
            classes.symbol_name(&caller.name)
        };
        let kind = caller.diagnostic_kind();
        let reason =
            format!("(compiler.misc.inaccessible.varargs.type: {ty}, kindname.{kind}, {origin})");
        let method = self.method;
        if diamond {
            let owner = classes.symbol_name(&method.owner.name);
            format!(
                "compiler.err.prob.found.req: (compiler.misc.cant.apply.diamond.1: (compiler.misc.diamond: {owner}), {reason})"
            )
        } else if method.generic() && !method.fixed_parameters {
            format!("compiler.err.prob.found.req: {reason}")
        } else {
            let owner = crate::diagnostics::declared_type(classes, method.owner);
            let (kind, name) = if method.name == "<init>" {
                (
                    "constructor",
                    crate::diagnostics::names::simple(&classes.symbol_name(&method.owner.name)).to_owned(),
                )
            } else {
                ("method", method.name.clone())
            };
            let formal = crate::diagnostics::print_types(classes, &method.params);
            let actual = if actual.is_empty() {
                "compiler.misc.no.args".into()
            } else {
                crate::diagnostics::print_types(classes, actual)
            };
            let owner_kind = method.owner.diagnostic_kind();
            format!(
                "compiler.err.cant.apply.symbol: kindname.{kind}, {name}, {formal}, {actual}, kindname.{owner_kind}, {owner}, {reason}"
            )
        }
    }

    pub(super) fn warn_inexact(
        &self,
        ctx: &Context<'_, '_>,
        VarargsSite { offset, order }: VarargsSite,
    ) -> Result<()> {
        let classes = ctx.classes;
        if self.expand || self.errors.last_failed || self.method.flags & VARARGS == 0 {
            return Ok(());
        }
        if let (Some(array @ Type::Array(element, _)), Some(actual)) =
            (self.method.params.last(), self.actual.last())
            && actual != array
            && actual.erased() != array.erased()
            && (types::assignable(classes, actual, element)?
                || types::unchecked_conversion(classes, actual, element)?)
        {
            classes.warnings.borrow_mut().push(crate::lint::Warning {
                offset,
                kind: crate::lint::WarningKind::InexactVarargs(
                    (**element).clone(), order, crate::lint::WarningScopes::body(ctx.class, ctx.lexical_method),
                ),
            });
        }
        Ok(())
    }

    pub(super) fn emit_arguments(
        self,
        ctx: &mut Context<'_, '_>,
        offset: Option<usize>,
        last: Option<VarargsSite>,
    ) -> Result<Vec<Type>> {
        if ctx.pool.emitting
            && let Some(last) = last
        {
            self.warn_inexact(ctx, last)?;
        }
        let inferred = match &self.unchecked {
            Some((_, thrown)) => thrown.as_deref(),
            None => self.method.inferred_exceptions.as_deref(),
        };
        for ty in self.method.exception_types(inferred).into_owned() {
            ctx.escape(Thrown::new(ty, offset))?;
        }
        if self.packed {
            return Ok(self.actual);
        }
        ctx.emit_arguments(
            self.method,
            &self.actual,
            self.code,
            self.expand,
            self.below,
        )?;
        Ok(self.actual)
    }
}

pub(super) fn intersect_throws<T: Eq + Clone>(
    left: &[T],
    right: &[T],
    mut subtype: impl FnMut(&T, &T) -> Result<bool>,
) -> Result<Vec<T>> {
    let mut common = vec![];
    for (clause, bounds) in [(left, right), (right, left)] {
        for exception in clause {
            for bound in bounds {
                if subtype(exception, bound)? {
                    if !common.contains(exception) {
                        common.push(exception.clone());
                    }
                    break;
                }
            }
        }
    }
    Ok(common)
}

pub(super) fn expand_varargs(params: &mut Vec<Type>, arity: usize) -> Option<()> {
    let Type::Array(element, _) = params.pop()? else {
        return None;
    };
    // Keep the element type for specificity when the varargs tail is empty.
    params.resize(arity.max(params.len() + 1), *element);
    Some(())
}

impl<'a> Candidate<'a> {
    pub(super) fn declared_parameters(
        &self,
        classes: &Classes<'_>,
        receiver: Option<&Type>,
    ) -> Result<Option<Vec<Type>>> {
        let signature = |site: &Type| generics::member_signature(classes, self.owner, site, self);
        let signature = match receiver {
            Some(site) => signature(site),
            None => signature(&self.owner.declaration_type()),
        }?;
        Ok(signature.map(|(params, _)| params))
    }

    fn clear_inference_target(
        &mut self,
        classes: &Classes<'_>,
        receiver: Option<&Type>,
    ) -> Result<()> {
        if self.inference_target.take().is_some() {
            let site = receiver
                .cloned()
                .unwrap_or_else(|| self.owner.declaration_type());
            (self.params, self.result) =
                generics::member_signature(classes, self.owner, &site, self.method)?
                    .unwrap_or_else(|| generics::declared_member_types(classes, self.method));
            self.inferred_exceptions =
                generics::receiver_throws(classes, self.owner, receiver, self.method);
        }
        Ok(())
    }

    pub(super) fn bad_signature(&self, classes: &Classes<'_>) -> Result<Option<String>> {
        if self.owner.source.is_none() {
            for ty in std::iter::once(&self.result).chain(&self.params) {
                if let Some(name) = classes.bad_signature_type(ty)? {
                    return Ok(Some(name));
                }
            }
        }
        Ok(None)
    }

    fn exception_types<'e>(&self, inferred: Option<&'e [Type]>) -> std::borrow::Cow<'e, [Type]> {
        match inferred {
            Some(types) => std::borrow::Cow::Borrowed(types),
            None => std::borrow::Cow::Owned(
                self.exceptions
                    .iter()
                    .cloned()
                    .map(|name| Type::Object(name.into()))
                    .collect(),
            ),
        }
    }

    pub(super) fn throws(&self) -> std::borrow::Cow<'_, [Type]> {
        self.exception_types(self.inferred_exceptions.as_deref())
    }

    pub(super) fn warn_unchecked_arguments<'p>(
        &self,
        ctx: &Context<'_, '_>,
        actual: &[Type],
        offset: usize,
        end: usize,
        positions: &[usize],
        parameter: impl Fn(usize) -> Option<(&'p Type, bool)>,
    ) {
        let classes = ctx.classes;
        use crate::lint::{Warning, WarningKind};
        let method = self;
        // Without the name and ordinal of an enum constructor.
        let hidden = types::hidden_parameters(method.owner, method);
        let hidden = if actual
            .starts_with(&[Type::Object("java/lang/String".into()), Type::Int][..hidden])
        {
            hidden
        } else {
            0
        };
        let positions = if positions.len() == actual.len() {
            &positions[hidden..]
        } else {
            positions
        };
        let actual = &actual[hidden..];
        let declared: Vec<Type> = method
            .binary_signature
            .as_deref()
            .and_then(crate::signature::warning_parameters)
            .map(|(_, params)| params)
            .filter(|params| params.len() + hidden == method.method.params.len())
            .unwrap_or_else(|| {
                method.method.params[hidden..]
                    .iter()
                    .map(|(_, t)| t.clone())
                    .collect()
            });
        let declaration = crate::lint::WarningScopes::shared(
            method.owner, method.method, ctx.class, ctx.lexical_method, actual,
        );
        let mut warnings = classes.warnings.borrow_mut();
        warnings.push(Warning {
            offset,
            kind: WarningKind::UncheckedCall {
                end,
                declaration: declaration.clone(),
                name: method.name.clone(),
                formals: declared.clone(),
                actuals: actual.iter().map(shown_argument).collect(),
                owner: method.owner.name.clone(),
                kind: if method.owner.flags & INTERFACE != 0 {
                    "interface"
                } else if method.owner.flags & ENUM != 0 {
                    "enum"
                } else if method.owner.parent.as_deref() == Some("java/lang/Record")
                    && (method.owner.components.is_some() || method.owner.hierarchy_sites.is_none())
                {
                    "record"
                } else {
                    "class"
                },
            },
        });
        for (i, (actual, &position)) in actual.iter().zip(positions).enumerate() {
            let Some((param, vararg)) = parameter(i + hidden) else {
                break;
            };
            let formal = if vararg {
                param
            } else {
                declared.get(i).unwrap_or(param)
            };
            if types::unchecked_warning(classes, actual, param).unwrap_or(false) {
                warnings.push(Warning {
                    offset: position,
                    kind: WarningKind::Assignment(shown_argument(actual), formal.clone(), end, declaration.clone()),
                });
            }
        }
    }

    pub(super) fn warn_varargs_array(
        &self,
        ctx: &Context<'_, '_>,
        offset: usize,
        end: usize,
        element: &Type,
    ) {
        if !element.reifiable() && !safe_varargs::trusted(ctx.classes, self.method) {
            ctx.classes.warnings.borrow_mut().push(crate::lint::Warning {
                offset,
                kind: crate::lint::WarningKind::Array(element.clone().array_of(1), end, crate::lint::WarningScopes::body(ctx.class, ctx.lexical_method)),
            });
        }
    }

    pub(super) fn report_raw_call(&self, classes: &Classes<'_>, offset: usize) {
        self.report_raw_call_at(classes, offset, offset, None);
    }

    /// `class_parameters` are the class type parameters that a constructor reference adds.
    pub(super) fn report_raw_call_at(
        &self,
        classes: &Classes<'_>,
        offset: usize,
        order: usize,
        class_parameters: Option<Vec<(&str, Vec<&str>)>>,
    ) {
        use crate::lint::{Warning, WarningKind};
        if self.raw_receiver
            && let Some(sig) = &self.binary_signature
            && let Some((mut formals, params)) = crate::signature::warning_parameters(sig)
            && params.iter().any(|t| t.signature() != t.descriptor())
        {
            if let Some(class) = &class_parameters {
                let own = formals.trim_matches(['<', '>']).split(',').filter(|n| !n.is_empty());
                let names: Vec<_> = class.iter().map(|(name, _)| *name).chain(own).collect();
                formals = format!("<{}>", names.join(","));
            }
            classes.warnings.borrow_mut().push(Warning {
                offset,
                kind: WarningKind::RawCall {
                    order,
                    owner: self.owner.name.clone(),
                    name: self.name.clone(),
                    formals,
                    params,
                    varargs: self.flags & VARARGS != 0,
                    declaration: crate::lint::MethodIndex::new(self.owner, self.method),
                    class_parameters: class_parameters.is_some(),
                },
            });
        }
    }

    fn symbol_owner(&self) -> &Class {
        if self.imported {
            self.qualifier
        } else {
            self.owner
        }
    }

    pub(super) fn binary_owner(&self) -> &Class {
        if self.owner.name == "java/lang/Object" && self.qualifier.flags & INTERFACE == 0 {
            self.owner
        } else {
            self.qualifier
        }
    }

    /// Whether the type of parameter `index` mentions the method's own type
    /// parameters, so that only the invocation's inference determines it.
    pub(super) fn inferred_parameter(&self, index: usize) -> bool {
        let Some(signature) = self
            .binary_signature
            .as_deref()
            .filter(|s| s.starts_with('<'))
        else {
            return false;
        };
        let Some((formals, _)) = crate::signature::formals(signature) else {
            return false;
        };
        let Some((_, params)) = crate::signature::warning_parameters(signature) else {
            return false;
        };
        let Some(declared) = params.get(index).or(params.last()) else {
            return false;
        };
        let found = std::cell::Cell::new(false);
        crate::syntax::map_variables(declared, &|name, _| {
            if formals.iter().any(|(formal, _)| *formal == name) {
                found.set(true);
            }
            None
        });
        found.get()
    }

    /// Whether the type arguments are inferred, also together with those of an outer call.
    pub(super) fn infers(&self, ctx: &Context<'_, '_>) -> bool {
        self.generic() && (!self.fixed_parameters || ctx.solved()) && !self.raw_receiver
    }

    /// The declared type of argument `index` of a generic method.
    pub(super) fn generic_formal(&self, index: usize) -> Option<Type> {
        let signature = self.binary_signature.as_deref().filter(|s| s.starts_with('<'))?;
        let (_, mut params) = crate::signature::warning_parameters(signature)?;
        let last = params.len().checked_sub(1)?;
        Some(match params.swap_remove(index.min(last)) {
            Type::Array(element, _) if self.flags & VARARGS != 0 && index >= last => *element,
            formal => formal,
        })
    }

    /// The erasure of parameter `index` if it is declared as a type variable.
    fn variable_erasure(&self, index: usize) -> Option<Type> {
        let (_, declared) = crate::signature::warning_parameters(self.binary_signature.as_deref()?)?;
        let hidden = self.method.params.len().checked_sub(declared.len())?;
        matches!(declared.get(index)?, Type::Variable(..))
            .then(|| self.method.params[hidden + index].1.erased())
    }

    /// Gives the type parameters in `merged` their instantiations in the parameters and the result.
    fn apply_merged(&mut self, merged: &infer::MergedVariables, args: &[Expr]) {
        let method = self.method;
        let Some(signature) = method.binary_signature.as_deref().filter(|s| s.starts_with('<')) else { return };
        let Some((_, params)) = crate::signature::warning_parameters(signature) else { return };
        let Some(hidden) = self.params.len().checked_sub(params.len()) else { return };
        for (i, (ty, formal)) in self.params[hidden..].iter_mut().zip(&params).enumerate() {
            *ty = match args.get(i) {
                // A saved argument has been cast already.
                Some(arg) if !matches!(arg, Expr::Name(name, _) if name.starts_with('<')) => merged.cast(formal, ty, arg),
                arg => merged.apply(formal, ty, arg),
            };
        }
        if let Some((_, mut result)) = signature.split_once(')')
            && let Some(result) = crate::signature::read_placeholders(&mut result)
        {
            self.result = merged.apply(&result, &self.result, None);
        }
    }

    // Match variables in the assignment type's own argument order.
    // Sub<A, B> may implement an interface such as Pair<B, A>.
    fn result_at_target(&self, classes: &Classes<'_>, outer: &Type) -> Option<Type> {
        let (_, mut signature) = self.binary_signature.as_deref()?.split_once(')')?;
        let result = crate::signature::read_placeholders(&mut signature)?;
        if outer.direct_arguments().is_empty() || result.declared_name() == outer.declared_name() {
            return Some(result);
        }
        types::as_super(classes, &result, outer.declared_name()?).ok()?
    }

    // In <A, B extends A> Box<B, A>, an assignment to Box<?, Runnable[]>
    // supplies an upper bound for B even when B itself is a wildcard.
    fn fixes_parent_array(&self, classes: &Classes<'_>, index: usize, target: &Type) -> Option<bool> {
        let outer = self.inference_target.as_ref()?;
        if !outer.direct_arguments().contains(target) { return Some(false); }
        let Type::Variable(name, _) = self.generic_formal(index)? else { return Some(false) };
        let sig = self.binary_signature.as_deref()?;
        let (vars, _) = crate::signature::formals(sig)?;
        let (_, bounds) = vars.iter().find(|(n, _)| *n == name.as_ref())?;
        let &[mut bound] = bounds.as_slice() else { return Some(false) };
        let parent @ Type::Variable(..) = crate::signature::read_placeholders(&mut bound)? else {
            return Some(false);
        };
        let result = self.result_at_target(classes, outer)?;
        Some(result.erased() == outer.erased() && result.direct_arguments().iter()
            .zip(outer.direct_arguments()).any(|(var, ty)| *var == parent && ty == target))
    }

    // In Box<A, B> a concrete argument fixing A must not constrain B.
    // Match the declared variable at the corresponding result position.
    fn fixes_array_argument(&self, classes: &Classes<'_>, index: usize, target: &Type) -> Option<bool> {
        let outer = self.inference_target.as_ref()?;
        let fixes = |ty: &Type| ty == target || matches!(ty, Type::Extends(t) if **t == *target);
        if outer != target && !outer.direct_arguments().iter().any(fixes) { return Some(false); }
        let param @ Type::Variable(..) = self.generic_formal(index)? else { return Some(false) };
        let result = self.result_at_target(classes, outer)?;
        Some(result == param && outer == target
            || result.erased() == outer.erased()
                && result.direct_arguments().iter().zip(outer.direct_arguments())
                    .any(|(var, ty)| *var == param && fixes(ty)))
    }

    fn fixed_object_result(&self) -> Option<&Type> {
        if !matches!(self.result, Type::Object(_)) || self.generic() {
            return None;
        }
        if let Some(sig) = &self.binary_signature {
            let (_, result) = sig.split_once(')')?;
            if !result.starts_with(&self.result.descriptor()) {
                return None;
            }
        }
        Some(&self.result)
    }

    pub(super) fn erase(&mut self) {
        self.raw_receiver = true;
        self.params = self.declared_params();
        // The erasure of a class type parameter with a missing bound is javac's error type.
        let erroneous = matches!(&self.method.ret, Type::Variable(name, _) if {
            let erroneous = self.owner.erroneous_formals(None);
            !erroneous.is_empty()
                && self
                    .owner
                    .signature
                    .as_deref()
                    .and_then(crate::signature::formals)
                    .and_then(|(formals, _)| formals.iter().position(|(n, _)| **n == **name))
                    .is_some_and(|i| erroneous.contains(&i))
        });
        self.result = if erroneous {
            self.method.ret.clone()
        } else {
            self.method.ret.erased()
        };
        self.inferred_exceptions = None;
        self.fixed_parameters = true;
    }

    fn generic_member_parameters(
        &self,
        classes: &Classes<'_>,
        receiver: Option<&Type>,
    ) -> Result<Option<Vec<Type>>> {
        if self.fixed_parameters || self.raw_receiver || !self.generic() {
            return Ok(None);
        }
        if receiver.is_none() && self.flags & STATIC == 0 {
            return Ok(None);
        }
        self.declared_parameters(classes, receiver)
    }

    /// Limits the candidate to applicability by fixed or by variable arity.
    pub(super) fn fix_arity(&mut self, expanded: bool) {
        self.abstract_arity = if expanded { AbstractArity::Variable } else { AbstractArity::Fixed };
    }

    pub(super) fn accepts_arity(&self, arity: usize) -> bool {
        self.params.len() == arity || self.flags & VARARGS != 0 && self.params.len() <= arity + 1
    }

    fn functional_parameter(&self, index: usize) -> Option<&Type> {
        if let Some((Type::Array(element, _), fixed)) = self.params.split_last()
            && self.flags & VARARGS != 0
            && index >= fixed.len()
        {
            return Some(element);
        }
        self.params.get(index)
    }

    fn is_varargs_element(&self, index: usize, target: &Type) -> bool {
        self.flags & VARARGS != 0
            && index + 1 >= self.params.len()
            && self.functional_parameter(index) == Some(target)
    }

    pub(super) fn parameters_for(
        &self,
        arity: usize,
        expand: bool,
    ) -> Result<Option<std::borrow::Cow<'_, [Type]>>> {
        if matches!(
            (self.abstract_arity, expand),
            (AbstractArity::Fixed, true) | (AbstractArity::Variable, false)
        ) {
            return Ok(None);
        }
        if !expand {
            return Ok(
                (self.params.len() == arity).then(|| std::borrow::Cow::Borrowed(&self.params[..]))
            );
        }
        if self.flags & VARARGS == 0 {
            return Ok(None);
        }
        let mut params = self.params.clone();
        if arity.saturating_add(1) < params.len() {
            return Ok(None);
        }
        expand_varargs(&mut params, arity).ok_or("invalid varargs descriptor")?;
        Ok(Some(std::borrow::Cow::Owned(params)))
    }

    fn collect_diagnostic_names(
        &self,
        classes: &Classes<'_>,
        names: &mut crate::diagnostics::names::SimpleNames,
    ) {
        names.add(classes, &self.symbol_owner().declaration_type());
        for ty in &self.params {
            names.add(classes, ty);
        }
        if let Some((_, params)) = self
            .binary_signature
            .as_deref()
            .and_then(crate::signature::warning_parameters)
        {
            for ty in &params {
                names.add(classes, ty);
            }
        }
    }

    pub(super) fn declared_params(&self) -> Vec<Type> {
        self.method
            .params
            .iter()
            .map(|(_, ty)| ty.erased())
            .collect()
    }
}

fn expected_signature(err: &str) -> Option<&str> {
    Some(err.strip_prefix("expected ")?.split_once(", found ")?.0)
}

/// javac shows a captured argument by its bound.
fn shown_argument(ty: &Type) -> Type {
    match ty {
        Type::Capture(c) => c.upper.clone(),
        ty => ty.clone(),
    }
}

fn lookup_method(owner: &Class, method: &Method) -> bool {
    method.flags & SYNTHETIC == 0 || owner.hierarchy_sites.is_some() && method.flags & BRIDGE == 0
}

fn erased_parameters(raw: &[Type], params: &[Type]) -> bool {
    raw.len() == params.len() && raw.iter().zip(params).all(|(a, b)| *a == b.erased())
}

pub(super) fn maximally_specific<T>(
    candidates: &[T],
    mut as_specific: impl FnMut(&T, &T) -> Result<bool>,
) -> Result<Vec<usize>> {
    let mut maximal: Vec<usize> = Vec::new();
    for (i, current) in candidates.iter().enumerate() {
        let mut dominated = false;
        let mut j = 0;
        while j < maximal.len() {
            let previous = &candidates[maximal[j]];
            match (
                as_specific(current, previous)?,
                as_specific(previous, current)?,
            ) {
                (false, true) => {
                    dominated = true;
                    break;
                }
                (true, false) => {
                    maximal.remove(j);
                }
                _ => j += 1,
            }
        }
        if !dominated {
            maximal.push(i);
        }
    }
    Ok(maximal)
}

impl<'a> std::ops::Deref for Candidate<'a> {
    type Target = Method;
    fn deref(&self) -> &Method {
        self.method
    }
}

impl<'a> Context<'a, '_> {
    pub(super) fn grouped_argument(&self, index: usize) -> bool {
        self.class
            .source
            .as_ref()
            .zip(self.argument_position(index))
            .is_some_and(|(source, position)| source.grouped_argument(position).is_some())
    }

    pub(super) fn imported_methods(
        &self,
        name: &str,
        arity: Option<usize>,
    ) -> Result<Vec<Candidate<'a>>> {
        if !self.lasting {
            return self.imported_methods_uncached(name, arity);
        }
        let key = (std::ptr::from_ref(self.class) as usize, name.to_owned(), arity);
        if let Some(entry) = self.method_owners.borrow().imported.get(&key) {
            return Ok(entry.methods.clone());
        }
        let methods = self.imported_methods_uncached(name, arity)?;
        self.method_owners
            .borrow_mut()
            .imported
            .insert(key, ImportedMethods { methods: methods.clone(), literal_masks: Default::default() });
        Ok(methods)
    }

    /// `imported_methods` for a call with `args`, pruned as in `prune_overloads` before copying.
    fn pruned_imported_methods(&self, name: &str, args: &[Expr]) -> Result<Vec<Candidate<'a>>> {
        let arity = Some(args.len());
        let key = (std::ptr::from_ref(self.class) as usize, name.to_owned(), arity);
        if self.lasting
            && let Some(entry) = self.method_owners.borrow().imported.get(&key)
        {
            let methods = &entry.methods;
            let keep = if let [arg] = args
                && methods.len() > 1
                && let Some(ty) = Self::literal_type(arg)
            {
                entry.literal_masks.borrow_mut().entry(ty)
                    .or_insert_with(|| self.overload_mask(methods, args))
                    .clone()
            } else {
                self.overload_mask(methods, args)
            };
            return Ok(methods
                .iter()
                .zip(keep)
                .filter(|(_, kept)| *kept)
                .map(|(m, _)| m.clone())
                .collect());
        }
        let mut methods = self.imported_methods(name, arity)?;
        self.prune_overloads(&mut methods, args);
        Ok(methods)
    }

    fn imported_methods_uncached(
        &self,
        name: &str,
        arity: Option<usize>,
    ) -> Result<Vec<Candidate<'a>>> {
        let package = self.class.name.rsplit_once('/').map_or("", |p| p.0);
        let [named, wildcard] = self.class.imports.static_sources(name);
        for (owners, named) in [(named, true), (wildcard, false)] {
            let mut methods: Vec<Candidate<'a>> = vec![];
            let mut found_name = false;
            let mut imports = owners.iter();
            while let Some(import) = if named {
                imports.next()
            } else {
                imports.next_back()
            } {
                let Some(owner) = self.classes.find(import)? else {
                    continue;
                };
                let supers = self.classes.superclasses(&owner.name)?;
                found_name |= std::iter::once(owner)
                    .chain(supers.iter().copied())
                    .any(|c| {
                        self.named_methods(c, name).any(|m| {
                            statically_importable(m.flags, &c.name, package)
                                && hierarchy::method_in_scope(m, c, owner, &supers)
                        })
                    });
                for mut m in self.lookup_class_methods_from(None, owner, None, name, arity)? {
                    if statically_importable(m.flags, &m.owner.name, package)
                        && !methods
                            .iter()
                            .any(|prior| std::ptr::eq(prior.method, m.method))
                    {
                        m.imported = true;
                        methods.push(m);
                    }
                }
            }
            if found_name {
                // The first import in javac's search order owns the symbol. The resolver selects
                // among the last candidates.
                methods.reverse();
                return Ok(methods);
            }
        }
        Ok(vec![])
    }

    /// Whether `owner` has no type parameters itself, and is created or extended as a member of a
    /// raw type or a type variable.
    fn raw_member_class(
        &self,
        owner: &Class,
        receiver: Option<&Type>,
        usage: ConstructorUse,
    ) -> Result<bool> {
        if self.classes.class_parameters(&owner.name)? != ClassParameters::Enclosing {
            return Ok(false);
        }
        let (raw, extended) = match usage {
            ConstructorUse::New { raw, .. } => (raw, false),
            ConstructorUse::Super { raw } => (raw, true),
        };
        let Some(ty) = receiver.filter(|_| !raw) else {
            return Ok(raw);
        };
        Ok(ty.raw_in_variable().is_some()
            || extended
                && ty.class_name().is_some_and(|name| *name != *owner.name)
                && matches!(types::as_super(self.classes, ty, &owner.name)?, Some(Type::Object(_))))
    }

    pub(super) fn constructor_candidates(
        &mut self,
        owner: &'a Class,
        receiver: Option<&Type>,
        args: &[Expr],
        explicit: Option<&InvocationTypes>,
        offset: Option<usize>,
        usage: ConstructorUse,
    ) -> Result<Option<Vec<Candidate<'a>>>> {
        let name = "<init>";
        let arity = args.len();
        let host = matches!(usage, ConstructorUse::Super { .. }).then_some(self.class);
        let mut methods =
            self.lookup_class_methods_from(host, owner, receiver, name, Some(arity))?;
        if methods.is_empty() && self.diagnostics.is_some() {
            methods = self.lookup_class_methods_from(host, owner, receiver, name, None)?;
        }
        if methods.is_empty() {
            let diamond = matches!(usage, ConstructorUse::New { diamond: true, .. });
            if self.report_inapplicable(
                owner,
                ReceiverType::allocation(receiver, diamond),
                RejectedCandidates::Constructors { diamond },
                args,
                None,
                offset,
            )? {
                return Ok(None);
            }
            return Err(format!(
                "no method '{}.{name}' with {arity} supported parameters",
                owner.name
            ));
        }
        if self.raw_member_class(owner, receiver, usage)?
            || owner.signature.as_ref().is_some_and(|s| s.starts_with('<'))
                && match receiver {
                    None => true,
                    Some(ty) => matches!(
                        types::as_super(self.classes, ty, &owner.name)?,
                        Some(Type::Object(_))
                    ),
                }
        {
            for method in &mut methods {
                method.erase();
            }
        } else if let Some(types) = explicit {
            self.check_type_arguments(types)?;
            let mut rejected = None;
            methods.retain_mut(|m| {
                let declared = m.params.clone();
                let original = m.clone();
                if generics::explicit_arguments(self.classes, receiver, m, &types.args).is_err() {
                    rejected = Some(original);
                    return false;
                }
                // The generic signature omits synthetic leading parameters, such
                // as an enum constructor's name and ordinal.
                let synthetic = declared.len().saturating_sub(m.params.len());
                m.params.splice(0..0, declared[..synthetic].iter().cloned());
                true
            });
            if methods.is_empty() {
                if let Some(rejected) = rejected
                    && self.report_inapplicable(
                        owner,
                        ReceiverType::allocation(receiver, false),
                        RejectedCandidates::Explicit(std::slice::from_ref(&rejected), &types.args),
                        args,
                        None,
                        offset,
                    )?
                {
                    return Ok(None);
                }
                return Err(format!(
                    "no constructor of {} accepts the given type arguments",
                    owner.name
                ));
            }
        }
        // An inferred diamond can hold captures of the results of its functional or branching
        // arguments; those are typed against the wildcards again, as for an inferred method's
        // formals.
        if matches!(usage, ConstructorUse::New { diamond: true, .. })
            && receiver.is_some_and(|ty| ty.contains_capture())
        {
            for method in &mut methods {
                for param in &mut method.params {
                    for arg in args
                        .iter()
                        .filter(|arg| matches!(arg, Expr::Lambda(_) | Expr::MethodReference(..)
                            | Expr::Conditional(..) | Expr::Switch(_)))
                    {
                        *param = infer::uncapture(param, arg);
                    }
                }
            }
        }
        Ok(Some(methods))
    }
    pub(super) fn lookup_candidates(
        &self,
        owner: &'a Class,
        receiver: Option<&Type>,
        name: &str,
        arity: Option<usize>,
    ) -> Result<Vec<Candidate<'a>>> {
        Ok(self.call_candidates(owner, receiver, name, arity, MethodAccess::Invocation)?)
    }

    pub(super) fn call_candidates(
        &self,
        owner: &'a Class,
        receiver: Option<&Type>,
        name: &str,
        arity: Option<usize>,
        access: MethodAccess,
    ) -> crate::classpath::HierarchyResult<Vec<Candidate<'a>>> {
        if name != "<init>"
            && let Some(bounds) = receiver.and_then(Type::intersection_bounds)
            && bounds[0].class_name().as_deref() == Some(&owner.name)
        {
            let mut group = MethodGroups::default();
            let mut pending: Vec<_> = bounds.iter().rev().collect();
            while let Some(bound) = pending.pop() {
                if let Some(nested) = bound.intersection_bounds() {
                    pending.extend(nested.iter().rev());
                    continue;
                }
                let class = self.object(bound.clone())?;
                let members =
                    self.class_method_groups(None, class, receiver, name, arity, access)?;
                for mut candidate in members.declarations() {
                    if !hierarchy::inheritable_method(&candidate, candidate.owner) {
                        continue;
                    }
                    // An intersection's Object members come from its class, as in javac.
                    if class.name != owner.name || candidate.owner.name == "java/lang/Object" {
                        candidate.qualifier = candidate.owner;
                    }
                    if let Some(i) = group
                        .methods
                        .iter()
                        .position(|m| m.same_abstract_signature(&candidate))
                    {
                        group.peers.entry(i).or_default().push(candidate);
                    } else if let Some(prior) = group.methods.iter_mut().find(|m| {
                        m.params == candidate.params
                            && clashes::same_inherited_signature(
                                self.classes,
                                receiver,
                                m,
                                &candidate,
                            )
                            && (m.owner.name != candidate.owner.name
                                || std::ptr::eq(m.method, candidate.method))
                            && (m.flags & candidate.flags & ABSTRACT == 0
                                || m.generic()
                                || candidate.generic())
                    }) {
                        if prior.result != candidate.result
                            && types::assignable(self.classes, &candidate.result, &prior.result)?
                        {
                            *prior = candidate;
                        }
                    } else {
                        group.methods.push(candidate);
                    }
                }
            }
            return Ok(group.merged(self.classes)?);
        }
        Ok(self
            .class_method_groups(None, owner, receiver, name, arity, access)?
            .merged(self.classes)?)
    }
    pub(super) fn class_reference_methods(
        &self,
        owner: &'a Class,
        receiver: Option<&Type>,
        name: &str,
        arity: usize,
    ) -> Result<Vec<Candidate<'a>>> {
        self.class_method_groups(
            None,
            owner,
            receiver,
            name,
            Some(arity),
            MethodAccess::Reference,
        )?
        .merged(self.classes)
    }

    pub(super) fn lookup_class_methods_from(
        &self,
        super_host: Option<&'a Class>,
        owner: &'a Class,
        receiver: Option<&Type>,
        name: &str,
        arity: Option<usize>,
    ) -> Result<Vec<Candidate<'a>>> {
        self.class_method_groups(
            super_host,
            owner,
            receiver,
            name,
            arity,
            MethodAccess::Invocation,
        )?
        .merged(self.classes)
    }

    pub(super) fn inaccessible_call_candidates(
        &self,
        owner: &'a Class,
        receiver: Option<&Type>,
        name: &str,
    ) -> Result<Vec<Candidate<'a>>> {
        Ok(self.call_candidates(owner, receiver, name, None, MethodAccess::All)?)
    }

    fn hierarchy_owners(
        &self,
        class: &'a Class,
        compute: impl FnOnce() -> crate::classpath::HierarchyResult<Vec<&'a Class>>,
    ) -> crate::classpath::HierarchyResult<std::rc::Rc<[&'a Class]>> {
        let key = std::ptr::from_ref(class) as usize;
        if let Some(owners) = self.method_owners.borrow().owners.get(&key) {
            return Ok(owners.clone());
        }
        let owners: std::rc::Rc<[&'a Class]> = compute()?.into();
        self.method_owners
            .borrow_mut()
            .owners
            .insert(key, owners.clone());
        Ok(owners)
    }

    fn named_methods(&self, class: &'a Class, name: &str) -> impl Iterator<Item = &'a Method> {
        let mut methods = class.methods.as_slice();
        if methods.len() >= 128 && self.lasting && lasting_class(class)
            && let Ok(mut cache) = self.method_owners.try_borrow_mut()
        {
            let key = std::ptr::from_ref(class) as usize;
            let index = cache.method_ranges.entry(key).or_default();
            if index.scans < 16 {
                index.scans += 1;
            } else {
                if index.by_name.is_empty() {
                    for (i, method) in methods.iter().enumerate() {
                        index.by_name.entry(method.name.as_str()).or_insert(i..i + 1).end = i + 1;
                    }
                }
                methods = index.by_name.get(name).map_or(&[], |span| &methods[span.clone()]);
            }
        }
        // Overloads can be interleaved with unrelated methods.
        methods.iter().filter(move |m| m.name == name)
    }

    fn class_method_groups(
        &self,
        super_host: Option<&'a Class>,
        owner: &'a Class,
        receiver: Option<&Type>,
        name: &str,
        arity: Option<usize>,
        access: MethodAccess,
    ) -> crate::classpath::HierarchyResult<MethodGroups<'a>> {
        let key = (
            std::ptr::from_ref(self.class) as usize,
            super_host.map_or(0, |c| std::ptr::from_ref(c) as usize),
            std::ptr::from_ref(owner) as usize,
            receiver.cloned(),
            name.to_owned(),
            arity,
            access as u8,
        );
        if !self.lasting || !lasting_class(owner) {
            return self.class_method_groups_uncached(super_host, owner, receiver, name, arity, access);
        }
        if let Some(groups) = self.method_owners.borrow().groups.get(&key) {
            return Ok(groups.clone());
        }
        let groups =
            self.class_method_groups_uncached(super_host, owner, receiver, name, arity, access)?;
        let mut lookups = self.method_owners.borrow_mut();
        if lookups.groups.len() >= 4096 {
            lookups.groups.clear();
        }
        lookups.groups.insert(key, groups.clone());
        Ok(groups)
    }

    fn class_method_groups_uncached(
        &self,
        super_host: Option<&'a Class>,
        owner: &'a Class,
        receiver: Option<&Type>,
        name: &str,
        arity: Option<usize>,
        access: MethodAccess,
    ) -> crate::classpath::HierarchyResult<MethodGroups<'a>> {
        let scope = super_host.unwrap_or(self.class);
        let cached;
        let owners = if name == "<init>" {
            std::slice::from_ref(&owner)
        } else {
            cached = self.hierarchy_owners(owner, || {
                let mut owners = vec![owner];
                let supers = self.classes.superclasses(&owner.name)?;
                let mut interfaces = hierarchy::method_interfaces(owner, &supers, self.classes)?;
                let erroneous = super::erroneous_superclass(owner, &supers);
                owners.extend(supers);
                if owner.name != "java/lang/Object"
                    && owner.parent.is_some()
                    && !erroneous
                    && let Some(object) = self.classes.find("java/lang/Object")?
                {
                    if owner.flags & INTERFACE == 0 {
                        owners.push(object);
                    } else {
                        interfaces.push(object);
                    }
                }
                owners.extend(interfaces);
                Ok(owners)
            })?;
            &cached[..]
        };
        let mut group = MethodGroups::default();
        let mut seen = HashMap::default();
        // Methods of the wrong arity still override the varargs methods they hide.
        let mut other_arity: Vec<(&Class, &Method)> = vec![];
        for declaring in owners.iter().copied() {
            for method in self.named_methods(declaring, name) {
                if !lookup_method(declaring, method)
                    || self.classes.duplicate_method(declaring, method)
                        == Some(crate::classpath::DuplicateMethod::Hidden)
                {
                    continue;
                }
                if !hierarchy::method_in_scope(method, declaring, owner, owners) {
                    continue;
                }
                if arity.is_some_and(|n| {
                    method.params.len() != n
                        && !(method.flags & VARARGS != 0 && method.params.len() <= n + 1)
                }) {
                    other_arity.push((declaring, method));
                    continue;
                }
                // Descriptors are prefix-free, so their concatenation distinguishes signatures.
                let mut signature = String::with_capacity(48);
                for (_, ty) in &method.params {
                    ty.push_descriptor(&mut signature);
                }
                let (first_owner, first_method, concrete) =
                    seen.entry(signature).or_insert((declaring, method, false));
                let (first_owner, first_method) = (*first_owner, *first_method);
                // A method with the same erasure that is no subsignature does not override.
                let unrelated = !std::ptr::eq(first_owner, declaring)
                    && (first_method.binary_signature.is_some()
                        || method.binary_signature.is_some())
                    && !types::declared_subsignature(
                        self.classes,
                        first_owner,
                        first_method,
                        declaring,
                        method,
                    );
                // Binary methods in one class can have identical parameters and different return
                // types.
                let fresh = std::ptr::eq(first_owner, declaring)
                    || !*concrete && method.flags & ABSTRACT == 0
                    || unrelated;
                *concrete |= method.flags & ABSTRACT == 0;
                if fresh || method.flags & ABSTRACT != 0 || declaring.flags & INTERFACE != 0 {
                    let (params, result) =
                        generics::method_types(self.classes, declaring, receiver, method)?
                            .unwrap_or_else(|| {
                                generics::declared_member_types(self.classes, method)
                            });
                    let mut overridden = false;
                    let mut priors: Vec<_> = group
                        .methods
                        .iter()
                        .map(|c| (c.owner, c.method, std::borrow::Cow::Borrowed(&c.params)))
                        .collect();
                    if method.flags & VARARGS != 0 {
                        for &(prior_owner, prior_method) in &other_arity {
                            if prior_method.params.len() == params.len() {
                                let prior_params = generics::method_types(
                                    self.classes,
                                    prior_owner,
                                    receiver,
                                    prior_method,
                                )?
                                .map_or_else(
                                    || prior_method.params.iter().map(|(_, t)| t.clone()).collect(),
                                    |(params, _)| params,
                                );
                                priors.push((
                                    prior_owner,
                                    prior_method,
                                    std::borrow::Cow::Owned(prior_params),
                                ));
                            }
                        }
                    }
                    for (prior_owner, prior_method, prior_params) in priors {
                        if prior_owner.name == declaring.name
                            || prior_params.len() != params.len()
                            || unrelated && std::ptr::eq(prior_method, first_method)
                        {
                            continue;
                        }
                        // javac's `isSubSignature`: a generic method does not override a
                        // non-generic one.
                        let matching_parameters = !(prior_method.generic() && !method.generic())
                            && (*prior_params == params
                                || prior_owner.flags & INTERFACE == 0
                                    && erased_parameters(&prior_params, &params));
                        // javac compares the signatures as members of the overriding class,
                        // not of the receiver, unless a concrete method implements an abstract
                        // or default one.
                        let declared = || {
                            if (method.flags & ABSTRACT != 0 || declaring.flags & INTERFACE != 0)
                                && prior_method.flags & ABSTRACT == 0
                            {
                                return true;
                            }
                            let erased: Vec<_> =
                                method.params.iter().map(|(_, t)| t.erased()).collect();
                            prior_method
                                .params
                                .iter()
                                .map(|(_, t)| t.erased())
                                .eq(erased)
                                || types::declared_subsignature(
                                    self.classes,
                                    prior_owner,
                                    prior_method,
                                    declaring,
                                    method,
                                )
                        };
                        if (matching_parameters || method.generic())
                            && self
                                .classes
                                .is_subtype(&prior_owner.name, &declaring.name)?
                            && (matching_parameters && declared()
                                || types::declared_subsignature(
                                    self.classes,
                                    prior_owner,
                                    prior_method,
                                    declaring,
                                    method,
                                ))
                        {
                            overridden = true;
                            break;
                        }
                    }
                    if overridden
                        || (method.flags & ABSTRACT != 0 || declaring.flags & INTERFACE != 0)
                            && !std::ptr::eq(declaring, owner)
                            && clashes::overridden_in(
                                self.classes,
                                receiver,
                                owner,
                                declaring,
                                method,
                            )
                    {
                        continue;
                    }
                    let mut candidate = Candidate {
                        capture_mismatch: None,
                        driver_inapplicable: None,
                        raw_receiver: false,
                        unchecked_inference: false,
                        unchecked_target: None,
                        abstract_arity: AbstractArity::Both,
                        imported: false,
                        competing_overload: false,
                        inference_target: None,
                        branch_arguments: false,
                        nested_results: vec![],
                        rebuilt_results: vec![],
                        branch_types: vec![],
                        class_fallback: false,
                        target_error: None,
                        forced_target_error: false,
                        inferred_exceptions: generics::receiver_throws(
                            self.classes,
                            declaring,
                            receiver,
                            method,
                        ),
                        fixed_parameters: false,
                        access_from: scope,
                        owner: declaring,
                        qualifier: owner,
                        method,
                        params,
                        result,
                    };
                    if (super_host.is_none()
                        || super_host.is_some_and(|host| host.name == self.class.name)
                            && method.flags & PRIVATE != 0)
                        && name != "<init>"
                        && let Some(host) = self.protected_host(declaring, method.flags, owner)?
                    {
                        candidate.access_from = host;
                    } else if access != MethodAccess::All
                        && (!self.classes.member_accessible(
                            scope,
                            declaring,
                            if name == "<init>" && super_host.is_none() {
                                method.flags & !PROTECTED
                            } else {
                                method.flags
                            },
                        )? || access == MethodAccess::Invocation
                            && super_host.is_none()
                            && name != "<init>"
                            && !self.classes.protected_receiver_accessible(
                                scope,
                                declaring,
                                method.flags,
                                owner,
                            )?)
                    {
                        continue;
                    }
                    if name != "<init>"
                        && method.flags & STATIC == 0
                        && self.generic_member_class(declaring)
                        && let Some(ty) = receiver
                        && matches!(
                            types::as_super(self.classes, ty, &declaring.name)?,
                            Some(Type::Object(_))
                        )
                    {
                        candidate.erase();
                    }
                    // javac's mostSpecific keeps an interface method over the one it overrides.
                    let mut replaced = None;
                    if declaring.flags & INTERFACE != 0 {
                        for (i, m) in group.methods.iter().enumerate() {
                            if m.owner.flags & INTERFACE != 0
                                && m.owner.name != declaring.name
                                && m.params == candidate.params
                                && (m.flags ^ candidate.flags) & BRIDGE == 0
                                && self.classes.is_subtype(&declaring.name, &m.owner.name)?
                            {
                                replaced = Some(i);
                                break;
                            }
                        }
                    }
                    if let Some(i) = replaced {
                        group.methods[i] = candidate;
                        group.peers.remove(&i);
                    } else if !fresh && method.flags & ABSTRACT == 0 {
                    } else if candidate.flags & ABSTRACT != 0
                        && let Some(i) = group
                            .methods
                            .iter()
                            .position(|m| m.same_abstract_signature(&candidate))
                    {
                        group.peers.entry(i).or_default().push(candidate);
                    } else if fresh
                        || !*concrete
                            && group.methods.iter().any(|m| {
                                m.owner.name != owner.name
                                    && (m.erasure_alternative(&candidate)
                                        || !clashes::same_inherited_signature(
                                            self.classes,
                                            receiver,
                                            m,
                                            &candidate,
                                        ))
                            })
                    {
                        group.methods.push(candidate);
                    }
                }
            }
        }
        if access == MethodAccess::Reference {
            // javac starts an ambiguity with the second declaration first
            // when merging abstract methods, then visits later peers in order.
            // This choice is observable in SerializedLambda's implementation
            // class even when the declarations have identical descriptors.
            for (index, peers) in &mut group.peers {
                let first = &mut group.methods[*index];
                if let Some(second) = peers.first_mut()
                    && first.owner.flags & second.owner.flags & INTERFACE != 0
                    && !self.classes.is_subtype(&first.owner.name, &second.owner.name)?
                {
                    std::mem::swap(first, second);
                }
            }
        }
        Ok(group)
    }
    /// JLS 4.8: an inner member class of a raw type is raw too.
    fn generic_member_class(&self, class: &Class) -> bool {
        let mut current = class;
        loop {
            if current
                .signature
                .as_ref()
                .is_some_and(|s| s.starts_with('<'))
            {
                return true;
            }
            match current
                .enclosing_member_type()
                .and_then(|outer| self.classes.find(outer).ok().flatten())
            {
                Some(outer) => current = outer,
                None => return false,
            }
        }
    }
    fn polymorphic_argument(
        &mut self,
        index: usize,
        arg: &Expr,
        fixed: Option<&Type>,
    ) -> Result<Type> {
        // Deferred arguments first get a chance to match the fixed Object[] parameter.
        // A generic invocation already returning an array keeps its more specific
        // descriptor (e.g. Arrays.copyOf(String[], int) returns String[]).
        let branch = matches!(arg, Expr::Switch(_) | Expr::Conditional(..));
        if (branch || fixed.is_some() && matches!(arg, Expr::Call(..)))
            && infer::poly_argument(self, arg)
        {
            if let Some(array) = fixed
                && (branch || !matches!(self.probe_value_type(arg), Some(Type::Array(..))))
                && self.accepts_target(arg, array)
            {
                let actual = self.checked_argument(arg, array, self.argument_position(index))?;
                return Ok(if branch { array.clone() } else { actual });
            }
            if branch {
                let object = Type::Object("java/lang/Object".into());
                self.checked_argument(arg, &object, self.argument_position(index))?;
                return Ok(object);
            }
        }
        match self.invocation_expr(arg, CallContext::standalone(arg))? {
            Type::Void => Err("void argument in signature-polymorphic invocation".into()),
            Type::Null => Ok(Type::Object("java/lang/Void".into())),
            ty => Ok(ty),
        }
    }

    pub(super) fn polymorphic_call(
        &mut self,
        method: &Candidate<'_>,
        args: &[Expr],
        site: Option<CallSite>,
        context: CallContext<'_>,
    ) -> Result<Type> {
        let polymorphic_result = matches!(&method.ret, Type::Object(n) if n == "java/lang/Object");
        if let CallContext::Cast(_, operand) = context {
            operand.polymorphic.set(true);
        }
        let result = match context {
            CallContext::Cast(ty, _) if polymorphic_result && self.classes.source_level >= 24 => {
                ty.erased()
            }
            CallContext::Cast(ty, _) if polymorphic_result => ty.clone(),
            CallContext::Discard if polymorphic_result => Type::Void,
            _ => method.ret.clone(),
        };
        let is_static = method.flags & STATIC != 0;
        if let Some(site) = site
            && self.polymorphic_mismatch(method, args, site)?
        {
            return Ok(self.failed_call_value(context, &result, Some(site), Some(!is_static)));
        }
        let stacked = args.iter().any(Expr::branches);
        let held = self.code.held_count();
        if stacked && !is_static {
            self.code.hold_below(vec![Held::Value(Type::Object(
                method.owner.name.clone().into(),
            ))])?;
        }
        let mut descriptor = String::from("(");
        let mut slots = i32::from(!is_static);
        let fixed = match (args, method.params.as_slice()) {
            ([_], [array @ Type::Array(..)]) => Some(array),
            _ => None,
        };
        for (i, arg) in args.iter().enumerate() {
            let ty = self.polymorphic_argument(i, arg, fixed)?;
            descriptor.push_str(&ty.descriptor());
            slots += ty.width();
            if stacked {
                self.code.hold_value(&ty);
            }
        }
        self.code.release(self.code.held_count() - held);
        if slots > 255 {
            return Err("too many argument slots in method invocation".into());
        }
        descriptor.push(')');
        descriptor.push_str(&result.descriptor());
        for name in &method.exceptions {
            self.escape(Thrown::new(
                Type::Object(name.clone().into()),
                site.map(|s| s.arguments),
            ))?;
        }
        let index = self
            .pool
            .method(&method.owner.name, &method.name, &descriptor);
        let opcode = if is_static { 0xb8 } else { 0xb6 };
        self.source_line(site.map(|s| s.arguments));
        self.code.indexed(opcode, index, result.width() - slots);
        Ok(result)
    }

    pub(super) fn prune_overloads(&self, methods: &mut Vec<Candidate<'a>>, args: &[Expr]) {
        let mut keep = self.overload_mask(methods, args).into_iter();
        methods.retain(|_| keep.next().unwrap_or(true));
    }

    fn literal_type(expr: &Expr) -> Option<Type> {
        Some(match expr {
            Expr::Int(_) => Type::Int,
            Expr::Long(_) => Type::Long,
            Expr::Float(_) => Type::Float,
            Expr::Double(_) => Type::Double,
            Expr::Char(_) => Type::Char,
            Expr::Boolean(_) => Type::Boolean,
            Expr::String(_) => Type::Object("java/lang/String".into()),
            Expr::Null => Type::Null,
            _ => return None,
        })
    }

    /// Which of `methods` can take the literal arguments among `args`. A literal that no
    /// remaining overload takes leaves them all.
    fn overload_mask(&self, methods: &[Candidate<'a>], args: &[Expr]) -> Vec<bool> {
        let mut keep = vec![true; methods.len()];
        let mut alive = methods.len();
        for (i, expr) in args.iter().enumerate() {
            if alive < 2 {
                break;
            }
            let Some(ty) = Self::literal_type(expr) else { continue };
            let possible = |m: &Candidate<'_>| {
                if m.flags & VARARGS != 0 && i + 1 >= m.params.len()
                    || self.classes.recover_missing
                        && !m.owner.erroneous_formals(Some(m)).is_empty()
                {
                    return true;
                }
                m.params
                    .get(i)
                    .is_some_and(|p| self.convertible(&ty, &p.erased(), true).unwrap_or(true))
            };
            let possible: Vec<bool> = methods
                .iter()
                .zip(&keep)
                .map(|(m, &kept)| kept && possible(m))
                .collect();
            let count = possible.iter().filter(|&&p| p).count();
            if count > 0 {
                alive = count;
                keep = possible;
            }
        }
        keep
    }

    pub(super) fn known_expression_type(&self, base: &Expr) -> Result<Option<Type>> {
        match base {
            Expr::New(ty, _, false, _) | Expr::ReferenceCast(ty, ..) => Ok(Some(ty.clone())),
            Expr::Name(name, _) => Ok(self.slot(name).map(|(_, ty)| ty)),
            Expr::Call(receiver, name, args, _, _) => {
                let methods = self.argument_methods(receiver.as_deref(), name, args)?;
                Ok(methods.as_deref().and_then(|methods| {
                    let result = methods.first()?.fixed_object_result()?;
                    methods
                        .iter()
                        .all(|m| m.fixed_object_result() == Some(result))
                        .then(|| result.clone())
                }))
            }
            _ => Ok(None),
        }
    }

    pub(super) fn argument_methods(
        &self,
        receiver: Option<&Expr>,
        name: &str,
        args: &[Expr],
    ) -> Result<Option<Vec<Candidate<'a>>>> {
        let mut methods = match receiver {
            Some(base) => {
                if let Some(owner) = self.class_qualifier(base)? {
                    self.lookup_candidates(owner, None, name, Some(args.len()))?
                } else if let Some(ty) = self.known_expression_type(base)? {
                    return self.receiver_methods(&ty, name, args);
                } else {
                    return Ok(None);
                }
            }
            None => match self.lexical_method_owner(name)? {
                Some(owner) => {
                    let ty = self.lexical_instance_type(owner)?;
                    self.lookup_candidates(owner, Some(&ty), name, Some(args.len()))?
                }
                None => return self.pruned_imported_methods(name, args).map(Some),
            },
        };
        self.prune_overloads(&mut methods, args);
        Ok(Some(methods))
    }

    /// The candidates for `name` invoked on a receiver of type `ty`.
    pub(super) fn receiver_methods(
        &self,
        ty: &Type,
        name: &str,
        args: &[Expr],
    ) -> Result<Option<Vec<Candidate<'a>>>> {
        let Ok(owner) = self.object(ty.clone()) else {
            return Ok(None);
        };
        let mut methods = self.lookup_candidates(owner, Some(ty), name, Some(args.len()))?;
        self.prune_overloads(&mut methods, args);
        Ok(Some(methods))
    }

    pub(super) fn standalone_call(&self, arg: &Expr) -> Result<bool> {
        let Expr::Call(receiver, name, args, types, _) = arg else {
            return Ok(false);
        };
        if types.is_some() {
            return Ok(true);
        }
        let Some(methods) = self.argument_methods(receiver.as_deref(), name, args)? else {
            return Ok(false);
        };
        if methods.is_empty() || methods.iter().all(|m| m.generic()) {
            return Ok(false);
        }
        if methods.iter().all(|m| !m.generic()) {
            return Ok(true);
        }
        // The invoked method decides, when overload resolution settles it without a target.
        let Some((receiver, methods)) =
            infer::invoked_methods(self, receiver.as_deref(), name, args)
        else {
            return Ok(false);
        };
        Ok(matches!(
            self.applicable_overload(receiver.as_ref(), &methods, args),
            Ok(Some((index, _, None))) if !methods[index].generic()
        ))
    }

    /// Whether `expr` invokes a generic method whose declared return type is one of
    /// its own type parameters. JLS 15.25 classifies such an operand by the type
    /// before instantiation, so it is neither numeric nor boolean.
    pub(super) fn method_variable_result(&self, expr: &Expr) -> bool {
        let Expr::Call(receiver, name, args, _, _) = expr else {
            return false;
        };
        let Ok(Some(methods)) = self.argument_methods(receiver.as_deref(), name, args) else {
            return false;
        };
        !methods.is_empty() && methods.iter().all(Candidate::method_variable_result)
    }

    /// javac classifies a conditional before the pattern is in scope.
    /// A shadowed field can select a different overload, and an unresolved
    /// name acts as an error type in the speculative invocation.
    pub(super) fn pattern_call_numeric(&self, arm: &Expr, bindings: &[&LocalDecl]) -> Option<bool> {
        if bindings.is_empty() {
            return None;
        }
        let Expr::Call(base, name, args, _, _) = arm else { return None };
        let binding = |e: &Expr| matches!(e, Expr::Name(n, _) if bindings.iter().any(|b| b.name == *n));
        // Avoid speculatively retyping nested branch scopes.
        if !args.iter().any(|arg| arg.any_operand(&binding))
            || arm.any_operand(&|e| matches!(e, Expr::Matches(..) | Expr::Switch(_)))
        {
            return None;
        }
        let (receiver, mut candidates) = infer::invoked_methods(self, base.as_deref(), name, args)?;
        if candidates.iter().all(|m| m.boolean_or_numeric_result() == Some(false)) {
            return None;
        }
        let functional = args.iter().any(|arg| arg.any_operand(&infer::poly));
        if !functional && candidates.iter().all(|m| {
            m.params.len() == args.len() && !m.generic() && m.flags & VARARGS == 0
        }) {
            // An erroneous argument accepts every formal. The other
            // arguments still constrain the applicable overloads.
            let mut actual = vec![];
            for (i, arg) in args.iter().enumerate() {
                self.pattern_argument_types(i, arg, &mut actual);
            }
            let fits = |m: &Candidate<'_>, loose| {
                actual.iter().all(|(i, ty)| {
                    self.convertible(ty, &m.params[*i], loose).unwrap_or(false)
                })
            };
            let loose = !candidates.iter().any(|m| fits(m, false));
            candidates.retain(|m| fits(m, loose));
            if candidates.is_empty() {
                return Some(false);
            }
        } else {
            let mut pool = Pool::default();
            let mut probe = self.recovery_probe(&mut pool);
            let mut single = vec![];
            if !functional
                && let [arg @ (Expr::ReferenceCast(..) | Expr::Conditional(..))] = &args[..]
            {
                self.pattern_argument_types(0, arg, &mut single);
            }
            // An already typed argument can be used to infer method
            // variables without re-attributing an erroneous condition.
            if let [(_, ty)] = &single[..] {
                // Temporary expressions cannot share address-keyed caches.
                probe.probes = Default::default();
                probe.push_local("<argument>", ty);
                let value = Expr::Name("<argument>".into(), None);
                let selected = probe.applicable_overload(receiver.as_ref(), &candidates, &[value]).ok()?;
                return match selected {
                    Some((i, _, _)) => candidates[i].boolean_or_numeric_result(),
                    None => Some(false),
                };
            }
            if functional {
                for local in bindings {
                    if !args.iter().any(|arg| arg.any_operand(&|e| {
                        matches!(e, Expr::Name(n, _) if local.name == *n) && self.evidence(e).is_some()
                    })) {
                        probe.push_local(&local.name, &Type::Error(None));
                    }
                }
            }
            match probe.applicable_overload(receiver.as_ref(), &candidates, args).ok()? {
                Some((i, _, _)) => return candidates[i].boolean_or_numeric_result(),
                None if candidates.iter().any(|m| m.params.len() != args.len())
                    || args.iter().all(|arg| self.evidence(arg).is_some()) => return Some(false),
                None => {}
            }
        }
        // javac uses the first maximal symbol for an ambiguous call.
        let maximal = maximally_specific(&candidates, |a, b| {
            self.at_least_as_specific(a, &a.params, b, &b.params, receiver.as_ref(), false, None)
        }).ok()?;
        candidates[*maximal.first()?].boolean_or_numeric_result()
    }

    /// A standalone conditional contributes a single type even when
    /// checking its condition fails. Both results of a poly conditional
    /// must be compatible with the corresponding parameter.
    fn pattern_argument_types(&self, i: usize, arg: &Expr, out: &mut Vec<(usize, Type)>) {
        let ty = match arg {
            Expr::ReferenceCast(ty, value, ..) if self.evidence(value).is_none() => Some(ty.clone()),
            Expr::Conditional(_, a, b, _) if infer::standalone_conditional(self, a, b) => {
                self.evidence(a).zip(self.evidence(b)).and_then(|(x, y)| {
                    self.conditional_type(&x, a, &y, b, ConditionalContext::Standalone).ok()
                })
            }
            Expr::Conditional(_, a, b, _) => {
                self.pattern_argument_types(i, a, out);
                self.pattern_argument_types(i, b, out);
                return;
            }
            _ => self.evidence(arg),
        };
        if let Some(ty) = ty {
            out.push((i, ty));
        }
    }

    /// Classify an operand before attributing the conditional's arms. Probing the
    /// arguments outside their pattern scope can otherwise type a nested call
    /// once for every subset of the enclosing bindings.
    pub(super) fn boolean_or_numeric_call(&self, expr: &Expr) -> Option<bool> {
        let Expr::Call(receiver, name, args, _, _) = expr else {
            return None;
        };
        let Some(methods) = self.argument_methods(receiver.as_deref(), name, args).ok()? else {
            let (_, methods) = infer::invoked_methods(self, receiver.as_deref(), name, args)?;
            return (!methods.is_empty() && methods.iter().all(Candidate::method_variable_result))
                .then_some(false);
        };
        let mut results = methods.iter().map(|m| {
            if let Some(result) = m.boolean_or_numeric_result() {
                return Some(result);
            }
            // A generic method can also return its class's type variable.
            // Attribute the member type independently of its arguments,
            // which may mention pattern variables not yet in scope.
            if !m.generic() { return None; }
            let ty = self.known_expression_type(receiver.as_deref()?).ok()??;
            let sig = types::shared_signature(self.classes, m.owner, m.method, &ty)?;
            types::wrapper_primitive(&sig.result).map(|_| true)
        });
        let first = results.next()??;
        if results.all(|result| result == Some(first)) { return Some(first); }
        infer::recursive_identity_call(self, expr, &methods).then_some(false)
    }

    /// Whether the branch `part` has a raw type where the target `ty` is parameterized.
    fn raw_branch(&self, part: &Expr, ty: &Type) -> bool {
        !infer::poly_argument(self, part)
            && self.evidence(part).zip(ty.class_name()).is_some_and(|(actual, class)| {
                self.classes.get(&class).is_ok_and(|class| self.generic_member_class(&class))
                    && matches!(types::as_super(self.classes, &actual, &class), Ok(Some(Type::Object(_))))
            })
    }

    // For an invariant formal List<T>, a sole wildcard input fixes T to
    // its capture. Null supplies no constraint. Even an empty diamond
    // must accept that same capture through its bounds and supertypes.
    fn single_branch_input(&self, arg: &Expr, ty: &Type) -> bool {
        let captured = types::capture_conversion(self.classes, ty.clone(), arg);
        let mut inputs = 0;
        matches!(arg, Expr::Conditional(..) | Expr::Switch(_))
            && specificity::all_results(arg, &mut |part| {
                if matches!(part, Expr::New(_, args, true, _) if args.values.is_empty()) {
                    return self.accepts_target(part, &captured);
                }
                // An unchecked conversion supplies no constraint either.
                if !matches!(part, Expr::Null) && !self.raw_branch(part, ty) {
                    inputs += 1;
                }
                inputs <= 1
            })
            && inputs == 1
    }

    /// Whether the enclosing inference sees the type of `arg` uncaptured: a nested generic call
    /// that returns one of its own type parameters is not instantiated before a wildcard formal
    /// (JLS 18.5.2.1), and a functional result is checked against a bare variable's instantiation.
    pub(super) fn uncaptured_argument(
        &self,
        method: &Candidate<'a>,
        index: usize,
        arg: &Expr,
    ) -> bool {
        match method.generic_formal(index) {
            Some(Type::Variable(..)) => self.stuck_result(arg),
            // A saved branch checked against Box<? super T> already carries
            // the inferred upper bound on T. Capturing the wildcard again
            // can erase the varargs array to Object[] instead of T[].
            Some(formal) if method.flags & VARARGS != 0 && !method.fixed_parameters
                && index + 1 < method.params.len()
                && matches!(arg, Expr::Conditional(..) | Expr::Switch(_))
                && matches!(formal.direct_arguments(), [Type::Super(bound)]
                    if matches!(&**bound, Type::Variable(..))
                        && method.generic_formal(method.params.len() - 1).as_ref() == Some(&**bound)) =>
            {
                true
            }
            // Only the branches of a conditional are captured.
            Some(formal) if formal.direct_wildcard().is_some() => {
                matches!(arg, Expr::Conditional(..) | Expr::Switch(_))
                    || infer::poly(arg) || self.variable_call(arg)
            }
            _ => false,
        }
    }

    fn variable_call(&self, expr: &Expr) -> bool {
        matches!(expr, Expr::Call(_, _, _, None, _)) && self.method_variable_result(expr)
    }

    fn stuck_result(&self, arg: &Expr) -> bool {
        !specificity::all_results(arg, &mut |part| {
            !infer::poly(part)
                && !(matches!(part, Expr::Call(_, _, args, _, _) if args.iter().any(|a| self.stuck_result(a)))
                    && self.variable_call(part))
        })
    }

    /// javac checks a generic call returned by a lambda argument, whose stuck functional
    /// arguments leave it partially inferred, in the enclosing call's check phase. A generic
    /// enclosing call reports the inner failure at its own parenthesis (`paren`); otherwise the
    /// failure is returned for a `cant.apply.symbol` after the inner error.
    fn lift_returned_call_failures(
        &mut self,
        args: &[Expr],
        deferred: &[std::ops::Range<usize>],
        paren: Option<usize>,
    ) -> Option<(usize, String)> {
        let mut failed = None;
        let mut sites = vec![];
        let mut diamonds = vec![];
        for (index, arg) in args.iter().enumerate() {
            let Expr::Lambda(lambda) = arg else {
                continue;
            };
            let mut returns = Vec::new();
            match &lambda.body {
                LambdaBody::Value(value) => returns.push(&value.expr),
                LambdaBody::Block(body) => specificity::return_expressions(body, &mut returns),
            }
            for expr in returns {
                if let Expr::Call(_, _, inner, None, Some(site)) = expr
                    && inner.iter().any(|arg| match arg {
                        Expr::Lambda(lambda) => self.deferred_lambda(lambda),
                        Expr::MethodReference(base, name, ..) => self.inexact_reference(base, name),
                        _ => false,
                    })
                {
                    sites.push((lambda.offset, site.arguments, index));
                } else if let Expr::New(_, new, true, _) = expr
                    && let Some(site) = new.diamond
                {
                    diamonds.push((site, index));
                }
            }
        }
        let Some(diagnostics) = self.diagnostics.as_deref_mut() else {
            return None;
        };
        for range in deferred {
            let mut lifted = vec![];
            for (index, error) in diagnostics[range.clone()].iter_mut().enumerate() {
                if let Some(&(_, arg)) = diamonds.iter().find(|(site, _)| *site == error.offset)
                    && let BodyError::Invocation(message) = &error.kind
                    && let Some(inner) = message
                        .strip_prefix(
                            "compiler.err.prob.found.req: (compiler.misc.cant.apply.diamond.1: ",
                        )
                        .and_then(|rest| rest.split_once("), "))
                        .map(|(_, inner)| &inner[..inner.len() - 1])
                {
                    let Some(paren) = paren else {
                        failed.get_or_insert((
                            arg,
                            message["compiler.err.prob.found.req: ".len()..].to_string(),
                        ));
                        continue;
                    };
                    error.kind =
                        BodyError::Invocation(format!("compiler.err.prob.found.req: {inner}"));
                    error.offset = paren;
                    lifted.push(index);
                    continue;
                }
                let BodyError::TargetMismatch { site, reason, .. } = &error.kind else {
                    continue;
                };
                let Some(&(_, _, arg)) = sites
                    .iter()
                    .find(|&&(at, inner, _)| (at, inner) == (*site, error.offset))
                else {
                    continue;
                };
                let Some(inner) = reason
                    .strip_prefix("(compiler.misc.incompatible.ret.type.in.lambda: ")
                    .and_then(|rest| rest.strip_suffix(')'))
                else {
                    continue;
                };
                let Some((vars, why)) = inner
                    .strip_prefix("(compiler.misc.infer.no.conforming.assignment.exists: ")
                    .and_then(|rest| rest.split_once(", "))
                else {
                    continue;
                };
                if vars.split(',').any(|v| {
                    why.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$'))
                        .any(|word| word == v)
                }) {
                    continue;
                }
                failed.get_or_insert((arg, inner.to_string()));
                error.kind = BodyError::Invocation(format!("compiler.err.prob.found.req: {inner}"));
                if let Some(paren) = paren {
                    error.offset = paren;
                    lifted.push(index);
                }
            }
            // javac reports the enclosing call after attributing the lambda bodies.
            let errors = &mut diagnostics[range.clone()];
            for (moved, index) in lifted.into_iter().enumerate() {
                errors[index - moved..].rotate_left(1);
            }
        }
        failed
    }

    pub(super) fn has_nested_callback(&self, arg: &Expr) -> bool {
        match arg {
            Expr::Call(_, _, args, None, _) => {
                args.iter()
                    .any(|arg| matches!(arg, Expr::Lambda(_)) || self.has_nested_callback(arg))
                    || args.iter().any(infer::has_branch_lambda)
                        && infer::known_callback_inputs(self, arg)
            }
            Expr::Conditional(_, yes, no, _) => {
                self.has_nested_callback(yes) || self.has_nested_callback(no)
            }
            Expr::MethodReference(..) => true,
            Expr::Switch(switch) => specificity::switch_results(switch)
                .into_iter()
                .any(|expr| self.has_nested_callback(expr)),
            _ => false,
        }
    }

    pub(super) fn applicability_argument(&mut self, arg: &Expr, target: &Type) -> Result<Type> {
        let actual = match arg {
            Expr::Conditional(condition, yes, no, site)
                if !infer::standalone_conditional(self, yes, no) =>
            {
                self.conditional_value(
                    condition,
                    yes,
                    no,
                    Some(site),
                    ConditionalContext::Applicability(target),
                )
            }
            Expr::Switch(switch) => {
                self.switch_value(switch, YieldContext::Applicability(target.clone()))
            }
            Expr::Call(_, _, _, None, _)
                if self.has_nested_callback(arg)
                    && let Some(result) =
                        infer::nested_callback_applicability(self, arg, target)? =>
            {
                self.code.default_value(&result);
                Ok(result)
            }
            _ => self.conditional_arm(arg, ConditionalContext::Argument(target)),
        }?;
        // A conditional or switch can hide a boxing conversion in one of its arms.
        self.loose_applicability |= actual.reference() != target.reference();
        Ok(actual)
    }

    fn contributes_poly_constraints(&self, arg: &Expr) -> bool {
        !specificity::all_results(arg, &mut |part| {
            if let Expr::New(ty, args, true, _) = part
                && args.values.is_empty()
                && let Some(class) = ty
                    .class_name()
                    .and_then(|name| self.classes.get(&name).ok())
                && class.outer_instance().is_none()
                && let Some((vars, _)) = class
                    .signature
                    .as_deref()
                    .and_then(crate::signature::formals)
            {
                return vars
                    .iter()
                    .all(|(_, bounds)| bounds.as_slice() == ["Ljava/lang/Object;"]);
            }
            self.standalone_return(part).unwrap_or(false)
        })
    }

    fn needs_overload_target(&self, arg: &Expr) -> bool {
        match arg {
            Expr::Call(..) => self
                .evidence(arg)
                .is_some_and(|ty| ty.signature().contains("T#")),
            Expr::Conditional(..) | Expr::Switch(_) => {
                let Some(scopes) = infer::BranchScopes::collect(self, arg) else {
                    return true;
                };
                !specificity::all_results(arg, &mut |result| {
                    !scopes.with_scope(self, result, |ctx| ctx.needs_overload_target(result))
                }) || matches!(arg, Expr::Switch(_)) && self.probe_value_type(arg).is_none()
            }
            Expr::Lambda(_) | Expr::MethodReference(..) | Expr::ArrayConstructor(..) => true,
            _ if arg.uses_diamond() => self.diamond_allocation(arg).is_some_and(|allocation| {
                allocation
                    .owner
                    .signature
                    .as_deref()
                    .is_some_and(|s| s.starts_with('<'))
            }),
            _ => false,
        }
    }
    pub(super) fn select_diamond_constructor(
        &mut self,
        owner: &Class,
        methods: &mut Vec<Candidate<'_>>,
        choice: &infer::DiamondConstructor,
        super_site: Option<usize>,
        offset: usize,
    ) -> Result<()> {
        let find = |index: usize| {
            methods
                .iter()
                .position(|m| std::ptr::eq(m.method, &owner.methods[index]))
        };
        let Some(index) = find(choice.index) else {
            return Ok(());
        };
        if let Some((first, second)) = choice
            .ambiguous
            .and_then(|(a, b)| Some((find(a)?, find(b)?)))
        {
            self.ambiguous_call(
                Some(offset),
                &methods[first],
                &methods[second],
                AmbiguousCall::Diamond,
            )?;
        } else if let Some(site) = super_site {
            // The anonymous constructor passes its instantiated parameter types to super.
            let selected = &methods[index];
            for (i, other) in methods.iter().enumerate() {
                if i != index
                    && other.params == selected.params
                    && self.at_least_as_specific(
                        selected,
                        &selected.params,
                        other,
                        &other.params,
                        None,
                        false,
                        None,
                    )?
                    && self.at_least_as_specific(
                        other,
                        &other.params,
                        selected,
                        &selected.params,
                        None,
                        false,
                        None,
                    )?
                {
                    self.ambiguous_call(
                        Some(site),
                        &methods[i.min(index)],
                        &methods[i.max(index)],
                        AmbiguousCall::AnonymousSuper,
                    )?;
                    break;
                }
            }
        }
        let mut selected = methods.swap_remove(index);
        selected.unchecked_inference |= choice.unchecked;
        methods.clear();
        methods.push(selected);
        Ok(())
    }
    /// A local or a member of one with javac's error type.
    pub(super) fn erroneous_argument(&self, arg: &Expr) -> bool {
        match arg {
            Expr::Name(name, _) => self.local_index(name).is_some_and(|i| {
                let ty = &self.locals[i].1;
                ty.is_error() || self.classes.erroneous_type(ty).unwrap_or(false)
            }),
            Expr::Erroneous(..) => true,
            // A field of a missing type.
            Expr::Field(base, ..) => {
                self.erroneous_argument(base)
                    || matches!(self.evidence(arg), Some(Type::Null | Type::Error(_)))
            }
            Expr::Call(base, ..) => {
                base.as_ref().is_some_and(|base| self.erroneous_argument(base))
                    || self.evidence(arg).is_some_and(|ty| {
                        erroneous_value(arg, &ty) || self.classes.erroneous_type(&ty).unwrap_or(false)
                    })
            }
            Expr::Index(base, ..) => self.erroneous_argument(base),
            Expr::Binary(left, _, right, _)
            | Expr::Compare(left, _, right, _)
            | Expr::And(left, right, _)
            | Expr::Or(left, right, _) => {
                self.erroneous_argument(left) || self.erroneous_argument(right)
            }
            Expr::Unary(_, value, _)
            | Expr::Increment(value, ..)
            | Expr::Assign(value, ..)
            | Expr::Compound(value, ..) => self.erroneous_argument(value),
            // A diamond after a raw qualifier that fits no constructor.
            Expr::MemberNew(..) => arg.uses_diamond() && matches!(self.evidence(arg), Some(Type::Error(_))),
            _ => false,
        }
    }
    /// The type of an expression that javac takes from its syntax, even when its operands are
    /// erroneous.
    pub(super) fn syntactic_type(&self, arg: &Expr) -> Option<Type> {
        let ty = match arg {
            Expr::ReferenceCast(ty, ..) | Expr::NewArray(ty, ..) | Expr::ArrayInit(ty, ..) => ty,
            Expr::New(ty, new, false, _) if new.diamond.is_none() => ty,
            Expr::InstanceOf(..) | Expr::Matches(..) => return Some(Type::Boolean),
            _ => return None,
        };
        self.classes.resolved_type(ty).unwrap_or(false).then(|| ty.clone())
    }
    /// Whether javac's speculative attribution gives `arg` the error type before the enclosing
    /// call is resolved. A diamond with stuck arguments fails only later, against its target.
    fn speculatively_erroneous(&self, arg: &Expr) -> bool {
        match arg {
            Expr::New(_, new, _, _) | Expr::Anonymous(_, new)
                if new.diamond.is_some() && new.values.iter().any(infer::functional_result) =>
            {
                new.values.iter().any(|v| self.speculatively_erroneous(v))
            }
            _ if self.syntactic_type(arg).is_some() => false,
            _ => infer::erroneous_arguments(self, std::slice::from_ref(arg)),
        }
    }

    fn ambiguous_call(
        &mut self,
        offset: Option<usize>,
        first: &Candidate<'_>,
        second: &Candidate<'_>,
        usage: AmbiguousCall,
    ) -> Result<()> {
        let (first, second) = if !first.imported && first.owner.name != second.owner.name {
            (second, first)
        } else {
            (first, second)
        };
        if self.recover_ambiguous_calls && offset.is_some() {
            return Ok(());
        }
        if !self.probing_types
            && self.trace_resolution
            && let Some(notes) = &self.classes.resolution_notes
            && let Some(at) = offset
        {
            notes.ambiguous(at);
        }
        if self.branch_call_errors.is_some()
            && usage == AmbiguousCall::Invocation
            && let Some(at) = offset
        {
            let symbol = |method: &Candidate<'_>| {
                let owner = crate::diagnostics::TypePrinter::new(self.classes)
                    .plain()
                    .class_name(&method.owner.name);
                let symbol = crate::diagnostics::display_method_symbol(
                    self.classes,
                    method.method,
                    &method.name,
                    false,
                );
                format!("method {symbol} in {owner}")
            };
            let message = format!(
                "reference to {} is ambiguous\n  both {} and {} match",
                first.name,
                symbol(first),
                symbol(second)
            );
            return self.plain_call_error(at, message, "compiler.err.ref.ambiguous");
        }
        let Some((diagnostics, offset)) = self.diagnostics.as_deref_mut().zip(offset) else {
            return Err(format!(
                "ambiguous overload of '{}.{}'",
                first.owner.name, first.name
            ));
        };
        let _names = crate::diagnostics::names::NameScope::enter(self.classes, |names| {
            first.collect_diagnostic_names(self.classes, names);
            second.collect_diagnostic_names(self.classes, names);
        });
        let symbol = |m: &Candidate<'_>| -> (String, String) {
            let owner = crate::diagnostics::TypePrinter::new(self.classes)
                .class_name(&m.symbol_owner().name);
            let (kind, name) = if m.name == "<init>" {
                ("constructor", crate::diagnostics::names::simple(&owner))
            } else {
                ("method", m.name.as_str())
            };
            let (vars, params) = m
                .binary_signature
                .as_deref()
                .and_then(crate::signature::warning_parameters)
                .unwrap_or_else(|| {
                    (
                        String::new(),
                        m.method
                            .params
                            .iter()
                            .skip(types::hidden_parameters(m.owner, m))
                            .map(|(_, t)| t.clone())
                            .collect(),
                    )
                });
            let vars = if usage == AmbiguousCall::Diamond
                && let Type::Parameterized(_, formals) = m.owner.declaration_type()
            {
                let mut names = crate::diagnostics::print_types(self.classes, &formals);
                let vars = match self.classes.plain_from_raw() && !vars.is_empty() {
                    true => format!("<{}>", crate::diagnostics::names::type_parameters(self.classes, &vars[1..vars.len() - 1])),
                    false => vars,
                };
                if let Some(method_vars) = vars.strip_prefix('<').and_then(|v| v.strip_suffix('>'))
                {
                    names.push(',');
                    names.push_str(method_vars);
                }
                format!("<{names}>")
            } else if self.classes.plain_from_raw() && !vars.is_empty() {
                format!("<{}>", crate::diagnostics::names::type_parameters(self.classes, &vars[1..vars.len() - 1]))
            } else {
                vars
            };
            let symbol = if usage == AmbiguousCall::Invocation && kind != "constructor" {
                name
            } else {
                &owner
            };
            let mut params = crate::diagnostics::print_types(self.classes, &params);
            if m.flags & VARARGS != 0 && params.ends_with("[]") {
                params.truncate(params.len() - 2);
                params.push_str("...");
            }
            (
                name.to_owned(),
                format!("kindname.{kind}, {vars}{symbol}({params}), {owner}"),
            )
        };
        let symbol = |m: &Candidate<'_>| match self.classes.plain_from_raw() {
            true => crate::diagnostics::notes::within_symbol(m.method, || symbol(m)),
            false => symbol(m),
        };
        let (name, a) = symbol(first);
        let (_, b) = symbol(second);
        diagnostics.push(BodyDiagnostic {
            offset,
            kind: BodyError::Invocation(format!("compiler.err.ref.ambiguous: {name}, {a}, {b}")),
        });
        Ok(())
    }
    fn most_specific_target<'m, T: Clone + PartialEq>(
        &mut self,
        owner: &'a Class,
        receiver: Option<&Type>,
        candidates: impl Iterator<Item = (&'m Candidate<'a>, T)>,
        args: &[Expr],
        context: CallContext,
        site: OverloadTarget,
    ) -> Result<Option<(&'m Candidate<'a>, T)>>
    where
        'a: 'm,
    {
        let mut applicable = Vec::new();
        for (method, target) in candidates {
            let mut candidate = method.clone();
            // Applicability of a reference branch precedes inference from the invocation's result.
            let context = if candidate.inference_target.is_some()
                && (matches!(site, OverloadTarget::Captured(_))
                    || args.iter().zip(&candidate.params).any(|(arg, param)| {
                        param.direct_wildcard().is_some() && self.pertinent_reference_branch(arg)
                    })) {
                candidate.clear_inference_target(self.classes, receiver)?;
                CallContext::Infer
            } else {
                context
            };
            let mut pool = Pool::default();
            let mut probe = self.type_probe(&mut pool);
            if let Ok(Some(call)) = probe.select(
                owner,
                ReceiverType::Explicit(receiver),
                std::slice::from_mut(&mut candidate),
                args,
                context,
                None,
                ArgumentCheck::Applicability,
            ) && let Some(params) = call
                .method
                .parameters_for(args.len(), call.expand)?
                .map(std::borrow::Cow::into_owned)
            {
                let phase = if call.expand {
                    2
                } else {
                    u8::from(
                        probe.loose_applicability
                            || !self.compatible(&call.actual, &params, false)?,
                    )
                };
                if matches!(site, OverloadTarget::Captured(_)) && call.errors.erroneous {
                    return Ok(None);
                }
                applicable.push((method, target, params, phase, !call.captured.is_empty()));
            }
        }
        let Some(first) = applicable.iter().map(|(_, _, _, phase, _)| *phase).min() else {
            return Ok(None);
        };
        applicable.retain(|(_, _, _, phase, _)| *phase == first);
        let maximal = maximally_specific(&applicable, |a, b| {
            self.at_least_as_specific(a.0, &a.2, b.0, &b.2, receiver, first == 2, Some(args))
        })?;
        let offset = match site {
            OverloadTarget::Captured(_) if maximal.iter().all(|&i| !applicable[i].4) => {
                return Ok(None);
            }
            OverloadTarget::Argument(offset) | OverloadTarget::Captured(offset) => offset,
        };
        let last = *maximal.last().unwrap();
        let selected = if let Some(&previous) = maximal
            .iter()
            .rev()
            .find(|&&i| applicable[i].1 != applicable[last].1)
        {
            self.ambiguous_call(
                offset,
                applicable[previous].0,
                applicable[last].0,
                AmbiguousCall::Invocation,
            )?;
            previous
        } else {
            maximal[0]
        };
        Ok(Some((
            applicable[selected].0,
            applicable[selected].1.clone(),
        )))
    }
    pub(super) fn argument_evidence(&self, expr: &Expr, types: &mut Vec<Type>) {
        if let Expr::Conditional(_, yes, no, _) = expr {
            self.argument_evidence(yes, types);
            self.argument_evidence(no, types);
        } else if let Ok(ty) = self
            .type_probe(&mut Pool::default())
            .invocation_expr(expr, CallContext::Evidence)
            && ty != Type::Null
            && !ty.signature().contains("T#")
        {
            types.push(ty);
        }
    }

    fn poly_argument_target(
        &self,
        method: &Candidate<'_>,
        receiver: Option<&Type>,
        prefix: &[Type],
        args: &[Expr],
        context: CallContext,
        evidence: &mut HashMap<usize, Vec<Type>>,
        infer_target: infer::ArgumentTarget,
        on_fallback: impl FnOnce(),
    ) -> Option<Type> {
        if method.fixed_parameters {
            return None;
        }
        let index = prefix.len();
        let arg = args.get(index)?;
        let diamond = matches!(arg, Expr::New(..));
        let solve = || {
            infer_target(
                self,
                method,
                receiver,
                prefix,
                &args[index..],
                match context {
                    CallContext::Target(t) => Some(t),
                    _ => None,
                },
            )
        };
        if !diamond {
            let target = solve()
                .or_else(|| infer::recovery_argument_target(self, method, receiver, args, index));
            if target.is_none() {
                on_fallback();
            }
            return target;
        }
        on_fallback();
        let mut lifted_capture = false;
        let mut probe = |i: usize| {
            let Some(argument) = args.get(i) else {
                return vec![];
            };
            if matches!(argument, Expr::New(_, inputs, true, _) if i == index || inputs.values.is_empty())
            {
                return vec![];
            }
            let types = evidence.entry(i).or_insert_with(|| {
                let mut types = vec![];
                self.argument_evidence(argument, &mut types);
                types
            });
            if diamond {
                if matches!(argument, Expr::New(_, _, true, _)) {
                    // A sibling diamond's standalone type can also default the parameters its
                    // arguments leave open.
                    lifted_capture = true;
                } else if !matches!(argument, Expr::Conditional(..) | Expr::Switch(_))
                    && types.iter().any(|ty| ty.direct_wildcard().is_some())
                    && (!matches!(argument, Expr::Call(..))
                        || self.standalone_call(argument).unwrap_or(false))
                {
                    return types
                        .iter()
                        .cloned()
                        .map(|ty| types::capture_conversion(self.classes, ty, argument))
                        .collect();
                }
            }
            types.clone()
        };
        let (target, nested_variance) =
            generics::input_context(self.classes, receiver, method, prefix, arg, &mut probe)
                .map_or((None, false), |(target, nested)| (Some(target), nested));
        // A sibling diamond can widen a captured constructor argument. Its
        // standalone instantiation would incorrectly make that capture exact.
        if lifted_capture || nested_variance || matches!(context, CallContext::Target(_)) {
            solve().or(target)
        } else {
            target
        }
    }

    fn function_argument(&self, arg: &Expr) -> bool {
        match arg {
            Expr::Lambda(_) | Expr::MethodReference(..) | Expr::ArrayConstructor(..) => true,
            Expr::Conditional(..) | Expr::Switch(_) => {
                let mut deferred = false;
                specificity::all_results(arg, &mut |part| match part {
                    Expr::Lambda(_) | Expr::MethodReference(..) | Expr::ArrayConstructor(..) => {
                        deferred |= self.deferred_result(part);
                        true
                    }
                    Expr::Null => true,
                    _ => false,
                }) && deferred
            }
            _ => false,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn argument_code(
        &mut self,
        owner: &'a Class,
        receiver: ReceiverType,
        methods: &mut [Candidate<'a>],
        args: &[Expr],
        context: CallContext,
        offset: Option<usize>,
        check: ArgumentCheck,
    ) -> Result<Option<EvaluatedArguments>> {
        let saved = self.deferred_read.take();
        let input = self.callback_input_site;
        let enclosing = self.generic_parent;
        let parent_generic = self.generic_arguments;
        self.generic_parent = parent_generic && !self.fixed_generic_argument;
        self.generic_arguments = matches!(methods, [method] if method.generic());
        if self.pool.emitting
            && let [Expr::Call(_, _, inner, None, Some(site)), .., Expr::Lambda(_)] = args
            && inner.is_empty()
        {
            self.callback_input_site = std::num::NonZeroUsize::new(site.arguments);
        }
        let result =
            self.argument_code_inner(owner, receiver, methods, args, context, offset, check);
        self.generic_arguments = parent_generic;
        self.generic_parent = enclosing;
        self.callback_input_site = input;
        self.deferred_read = saved;
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn argument_code_inner(
        &mut self,
        owner: &'a Class,
        receiver: ReceiverType,
        methods: &mut [Candidate<'a>],
        args: &[Expr],
        context: CallContext,
        offset: Option<usize>,
        check: ArgumentCheck,
    ) -> Result<Option<EvaluatedArguments>> {
        let receiver_type = receiver.ty();
        let invocation_target = match context {
            CallContext::Target(t) => Some(t),
            _ => None,
        };
        let mut errors = ArgumentErrors::default();
        let first = self.diagnostic_count();
        let mut pending_inference = None;
        let mut pending_callback = false;
        let mut argument_diagnostics = vec![];
        let mut captured = vec![];
        let mut actual = Vec::with_capacity(args.len());
        let mut code = Vec::with_capacity(args.len());
        let capture = methods.iter().any(|m| {
            !m.fixed_parameters
                && m.binary_signature
                    .as_ref()
                    .is_some_and(|s| s.starts_with('<'))
        });
        let mut evidence = HashMap::default();
        let mut poly_inputs = None;
        let mut propagated = false;
        self.merge_variables(receiver, methods, args, invocation_target, offset);
        for (index, arg) in args.iter().enumerate() {
            let _tracing = if self.trace_resolution && !self.probing_types {
                self.classes
                    .resolution_notes
                    .as_ref()
                    .zip(offset)
                    .map(|(notes, site)| notes.argument(site, index, arg))
            } else {
                None
            };
            let first_error = self.diagnostic_count();
            let independent_diamond = arg.uses_diamond() && {
                let (first, second) = poly_inputs.get_or_insert_with(|| {
                    let mut inputs = args
                        .iter()
                        .enumerate()
                        .filter(|(_, arg)| self.contributes_poly_constraints(arg))
                        .map(|(i, _)| i);
                    (inputs.next(), inputs.next())
                });
                second.is_none() && first.is_none_or(|i| i == index)
            };
            let functional = self.function_argument(arg);
            if let [method] = &*methods {
                // Checking this argument can already reduce the later ones.
                let end = if std::mem::replace(&mut propagated, true) { index + 1 } else { args.len() };
                let diamond = matches!(receiver, ReceiverType::Diamond(_));
                for arg in &args[index..end] {
                    self.propagate_calls(arg, method.generic() && (!method.fixed_parameters || self.solved()), diamond);
                }
            }
            let original = match check {
                ArgumentCheck::Invocation { originals: Some(source), .. }
                    if !std::ptr::eq(source, args) =>
                {
                    source.get(index)
                }
                _ => None,
            };
            if functional || original.is_some_and(infer::functional_result) {
                errors.functional_arguments.push(index);
            }
            // A saved argument has the type that its own typing captured or left as inferred.
            let mut inferred_branch_target =
                original.is_some_and(|arg| methods.iter().any(|m| self.uncaptured_argument(m, index, arg)));
            self.deferred_read = erasure::read_site(arg);
            let ty = if matches!(
                arg,
                Expr::MethodReference(..) | Expr::ArrayConstructor(..) | Expr::Lambda(_)
            ) {
                // javac checks a stuck callback of a propagated call after that call.
                let diamond = matches!(receiver, ReceiverType::Diamond(_));
                let site = self.invocation_site(diamond, offset);
                let checked_late = matches!(methods, [method] if self.propagated(site)
                    && infer::stuck_callback(self, method, receiver_type, diamond, args.len(), index, arg));
                let unchecked = self.unchecked_argument;
                let typed = self.functional_argument(
                    owner,
                    receiver,
                    methods,
                    args,
                    context,
                    offset,
                    check,
                    receiver_type,
                    invocation_target,
                    &mut errors,
                    &mut actual,
                    &mut code,
                    index,
                    arg,
                    first_error,
                );
                if checked_late {
                    self.unchecked_argument = unchecked;
                }
                match typed? {
                    TypedArgument::Type(ty) => {
                        actual.push(ty);
                        // The later arguments have no target once this one erases the result.
                        self.unchecked_argument |= index + 1 < args.len()
                            && matches!(methods, [m] if m.generic() && !m.fixed_parameters
                                && infer::unchecked_callback_result(self, m, receiver_type, args, &actual, index));
                        actual.pop().unwrap()
                    }
                    TypedArgument::Recorded => continue,
                    TypedArgument::Abort => return Ok(None),
                }
            } else if let Some((name, arguments)) = arg.anonymous_allocation()
                && let class = self.classes.get(name)?
                && (class.anonymous.as_ref().is_some_and(|a| a.diamond)
                    || self.observe == Some(arguments.offset))
            {
                self.anonymous_argument(
                    class,
                    name,
                    arguments,
                    methods,
                    args,
                    receiver_type,
                    invocation_target,
                    &actual,
                    index,
                    arg,
                )?
            } else if independent_diamond
                || matches!(
                    arg,
                    Expr::New(_, _, true, _)
                        | Expr::Call(..)
                        | Expr::Conditional(..)
                        | Expr::Switch(_)
                )
                || arg.uses_diamond() && matches!(arg, Expr::MemberNew(..))
            {
                match self.poly_expression_argument(
                    owner,
                    receiver,
                    methods,
                    args,
                    context,
                    offset,
                    check,
                    receiver_type,
                    invocation_target,
                    &mut errors,
                    &mut pending_inference,
                    &mut pending_callback,
                    &argument_diagnostics,
                    &mut captured,
                    &actual,
                    capture,
                    &mut evidence,
                    index,
                    arg,
                    independent_diamond,
                    &mut inferred_branch_target,
                )? {
                    Some(ty) => ty,
                    None => return Ok(None),
                }
            } else {
                self.expr(arg)?
            };
            self.deferred_read = None;
            if let Some(offset) = offset
                && let Some(missing) = self.missing_class_path_argument(arg, &ty, false)?
            {
                self.case_error(offset, BodyError::BadClass(missing))?;
            }
            if matches!(context, CallContext::Evidence) && arg.branches() {
                // The type probe needs only a value of the branch's type on the stack.
                self.code = Code::default();
                self.code.default_value(&ty);
            }
            if self.diagnostic_count() > first_error {
                argument_diagnostics.push(index);
            }
            errors.record(self, index, arg, &ty, first_error);
            let ty = match receiver {
                ReceiverType::Diamond(_) => {
                    let ty = infer::projected_result(self, original.unwrap_or(arg), ty);
                    // The class variable keeps a capture where the call on its own has `Object`.
                    let captured = types::capture_at(self.classes, ty.clone(), CaptureSite::None);
                    let component = |m: &'_ Candidate<'_>| match m.params.last() {
                        Some(Type::Array(t, _)) if m.method.flags & VARARGS != 0 => Some((**t).clone()),
                        _ => None,
                    };
                    methods.iter().flat_map(|m| m.params.get(index).cloned().into_iter().chain(component(m)))
                        .find(|p| types::without_object_captures(p) == captured && *p != captured)
                        .filter(|_| infer::poly_argument(self, original.unwrap_or(arg)))
                        .unwrap_or(ty)
                }
                _ => ty,
            };
            if infer::nested_result(self, original.unwrap_or(arg), &ty) {
                let rebuilt = infer::rebuilt_result(self, original.unwrap_or(arg), &ty);
                methods.iter_mut().for_each(|m| {
                    m.rebuilt_results.extend(rebuilt.then_some(actual.len()));
                    m.nested_results.extend(std::iter::once(&ty).chain(ty.direct_arguments()).cloned());
                });
            } else if let Some(types) = infer::branch_types(self, original.unwrap_or(arg), &ty) {
                methods.iter_mut().for_each(|m| m.branch_types.push((actual.len(), types.clone())));
            }
            // The branches were checked against a target inferred from other arguments.
            let raw = (inferred_branch_target || ty.contains_capture())
                && matches!(arg, Expr::Conditional(..) | Expr::Switch(_))
                && !specificity::all_results(arg, &mut |part| !self.raw_branch(part, &ty))
                && specificity::all_results(arg, &mut |part| {
                    matches!(part, Expr::Null) || self.raw_branch(part, &ty)
                });
            actual.push(
                if raw {
                    ty.erased()
                } else if (capture
                    || methods
                        .iter()
                        .any(|m| m.params.get(index).is_some_and(|t| t.captures_from(arg))))
                    && (!inferred_branch_target
                        || ty.direct_arguments().iter().any(|t| matches!(t, Type::Extends(_) | Type::Super(_)))
                            && methods.iter().all(|m| m.generic_formal(index).is_some_and(|t| match t {
                                // A bare variable is the least upper bound of the branches.
                                Type::Variable(..) => !std::ptr::eq(specificity::sole_result(arg), arg),
                                t => t.direct_wildcard().is_none(),
                            }))
                            && self.single_branch_input(arg, &ty))
                    && !functional
                {
                    types::capture_conversion(self.classes, ty, arg)
                } else {
                    ty
                },
            );
            code.push(ArgumentCode {
                code: self.code.take(),
                start: self.argument_start(arg, index),
                read: self.read_start(arg),
                erased_read: self.take_erased_read(arg),
            });
        }
        if let Some((index, method, target, error)) = pending_inference {
            let dependent = argument_diagnostics.iter().all(|&sibling| {
                method.functional_parameter(sibling).is_some_and(|formal| {
                    matches!(
                        infer::nested_callback_applicability(self, &args[sibling], formal),
                        Ok(Some(_))
                    )
                })
            });
            if dependent || self.classes.compiler_level >= 25 {
                let diagnostics = self.diagnostics.as_deref_mut().unwrap();
                let first = if dependent { first } else { diagnostics.len() };
                diagnostics.truncate(first);
                diagnostics.push(error);
                self.report_nested_argument_error(
                    owner, receiver, &method, args, index, &target, first, None,
                )?;
            }
            return Ok(None);
        }
        Ok(Some(EvaluatedArguments {
            actual,
            code,
            errors,
            captured,
        }))
    }

    fn unary_factory_variable<'fv>(
        &self,
        factory: &'fv Candidate<'_>,
        output: &Type,
    ) -> Option<&'fv str> {
        let (vars, _) = crate::signature::formals(factory.binary_signature.as_deref()?)?;
        let [(var, bounds)] = vars.as_slice() else {
            return None;
        };
        if !bounds.iter().all(|b| *b == "Ljava/lang/Object;") {
            return None;
        }
        let result = factory.result_at_target(self.classes, output)?;
        match result.direct_arguments() {
            [Type::Variable(n, _)] if n.as_ref() == *var => Some(*var),
            _ => None,
        }
    }

    // In a forwarded call like chain(defer(() -> source.map(x -> ...))), the
    // mapper's free result variable can be solved against the enclosing target
    // before the mapper body supplies a narrower bound. Require an independent
    // input so this never changes the types of the mapper's parameters.
    fn forwards_mapper_result(&self, expr: &Expr, output: &Type) -> Option<()> {
        let Expr::Call(base, name, inner, None, _) = expr else {
            return None;
        };
        let [Expr::Lambda(mapper)] = inner.as_slice() else {
            return None;
        };
        // A poly result such as List.of(x) can still constrain the mapper
        // through its own inference variables. Leave it to ordinary inference.
        if !specificity::lambda_results(mapper)
            .into_iter()
            .all(|expr| specificity::all_results(expr, &mut |r| !deferred_argument(r)))
        {
            return None;
        }
        let (_, methods) = infer::invoked_methods(self, base.as_deref(), name, inner)?;
        let [factory] = methods.as_slice() else {
            return None;
        };
        let var = self.unary_factory_variable(factory, output)?;
        let variable = |ty: &Type| matches!(ty, Type::Variable(n, _) if n.as_ref() == var);
        let callback = factory.generic_formal(0)?;
        let (_, params, returns) = self.functional_signature(&callback).ok()?;
        (variable(&returns)
            && !params.iter().any(|p| p.contains_variable(&variable))
            && callback
                .direct_arguments()
                .iter()
                .any(|t| variable(t) || matches!(t, Type::Extends(bound) if variable(bound))))
        .then_some(())
    }

    // A factory returning Node<T, ? extends Leaf<T>> can fix the
    // recursive N in Supplier<Node<T,N>> to Leaf<T>. Check the factory
    // against its wildcard target without changing the inferred argument
    // type or widening an explicitly declared Supplier<Node<T,Leaf<T>>>.
    fn recursive_lambda_target(
        &self,
        method: &Candidate<'_>,
        receiver: Option<&Type>,
        index: usize,
        arg: &Expr,
        param: &Type,
    ) -> Option<Type> {
        let Expr::Lambda(lambda) = arg else { return None };
        if !lambda.params.is_empty() || !method.generic() || method.fixed_parameters {
            return None;
        }
        let Type::Parameterized(sam, parameters) = param else { return None };
        fn output_type(args: &[Type]) -> Option<&Type> {
            match args {
                [Type::Extends(t)] => Some(t),
                [t] => Some(t),
                _ => None,
            }
        }
        let output = output_type(parameters)?;
        let Type::Parameterized(owner, values) = output else { return None };
        let formals = method.generic_member_parameters(self.classes, receiver).ok()??;
        let declared = output_type(formals.get(index)?.direct_arguments())?;
        let Type::Parameterized(name, args) = declared else { return None };
        if owner != name || args.len() != values.len() {
            return None;
        }
        if self.generic_parent
            && self.generic_arguments
            && let [Type::Extends(variable)] = args.as_slice()
            && formals.len() == 1
            && let Type::Variable(v, _) = variable.as_ref()
            && v.as_ref() == self.unary_factory_variable(method, output)?
            && let [Type::Extends(bound)] = values.as_slice()
            && method.inferred_parameter(index)
        {
            let (descriptor, inputs, result) = self.functional_signature(param).ok()?;
            if !inputs.is_empty() || &result != output {
                return None;
            }
            let results = specificity::lambda_results(lambda);
            let [call @ Expr::Call(_, _, _, None, _)] = results.as_slice() else {
                return None;
            };
            match &lambda.body {
                LambdaBody::Value(_) => self.forwards_mapper_result(call, output)?,
                LambdaBody::Block(statements) => {
                    let scopes = self.return_scopes(statements, &[], lambda, descriptor)?;
                    scopes
                        .with_scope(self, call, |ctx| ctx.forwards_mapper_result(call, output))?;
                }
            }
            let projected = Type::Parameterized(owner.clone(), vec![(**bound).clone()]);
            return Some(Type::Parameterized(sam.clone(), vec![projected]));
        }
        let position = args.iter().zip(values).position(|(a, v)| {
            let Type::Variable(_, bound) = a else { return false };
            if !matches!(v, Type::Parameterized(..)) {
                return false;
            }
            // Additional interface bounds were checked by the joint solve.
            let resolved = bound.resolved();
            let primary = match &*resolved {
                Type::Intersection(bounds) => bounds.first(),
                ty => Some(ty),
            };
            primary.is_some_and(|t| t.signature() == declared.signature())
        })?;
        let (_, inputs, result) = self.functional_signature(param).ok()?;
        if !inputs.is_empty() || &result != output {
            return None;
        }
        let results = specificity::lambda_results(lambda);
        let [call @ Expr::Call(_, _, _, None, _)] = results.as_slice() else { return None };
        if self.standalone_call(call).ok()? {
            return None;
        }
        let mut projected = values.clone();
        projected[position] = Type::Extends(Box::new(values[position].clone()));
        Some(Type::Parameterized(sam.clone(), vec![Type::Parameterized(owner.clone(), projected)]))
    }

    /// Whether a result of `arg` is raw, which javac converts to the formal parameter even where
    /// `target`, inferred from the other results, has unbounded wildcards.
    pub(super) fn unchecked_branch(&self, method: &Candidate<'_>, index: usize, arg: &Expr, target: &Type) -> bool {
        matches!(arg, Expr::Conditional(..) | Expr::Switch(_))
            && matches!(method.generic_formal(index),
                Some(Type::Parameterized(_, args)) if !args.iter().all(Type::unbounded_wildcard))
            && !specificity::all_results(arg, &mut |part| !self.raw_branch(part, target))
    }

    /// Records the calls and diamonds that yield `arg`, whose inference variables join those of the invocation it
    /// is passed to if that is `generic` (JLS 18.5.2.1).
    pub(super) fn propagate_calls(&self, arg: &Expr, generic: bool, diamond: bool) {
        let mut probes = self.probes.get_or_init(Default::default).borrow_mut();
        result_sites(arg, &mut |site| {
            if generic || diamond {
                probes.propagated.insert(site, diamond);
            } else {
                probes.propagated.remove(&site);
            }
        });
    }

    /// Records that the invocation `arg` is passed to was not inferred together with the calls that yield it.
    pub(super) fn unsolved_argument(&self, arg: &Expr) {
        let mut probes = self.probes.get_or_init(Default::default).borrow_mut();
        probes.unsolved.extend(self.invocation_site(false, None));
        result_sites(arg, &mut |site| {
            probes.unsolved.insert(site);
        });
    }

    pub(super) fn unsolved(&self, site: Option<usize>) -> bool {
        site.is_some_and(|site| {
            self.probes.get().is_some_and(|probes| probes.borrow().unsolved.contains(&site))
        })
    }

    pub(super) fn invocation_site(&self, diamond: bool, offset: Option<usize>) -> Option<usize> {
        if diamond { offset } else { self.call_parens.last().copied().flatten() }
    }

    /// Finds the merged variables of the calls nested in an invocation that no other one infers.
    pub(super) fn merge_variables(
        &self,
        receiver: ReceiverType,
        methods: &[Candidate<'_>],
        args: &[Expr],
        target: Option<&Type>,
        offset: Option<usize>,
    ) {
        let diamond = matches!(receiver, ReceiverType::Diamond(_));
        if !self.pool.emitting || self.probing_types || self.merged(diamond, offset).is_some() {
            return;
        }
        let [method] = methods else { return };
        if method.raw_receiver || !diamond && (method.fixed_parameters || !method.generic())
            || !args.iter().any(|arg| infer::poly(arg) || arg.uses_diamond() || infer::has_implicit_call_result(arg))
        {
            return;
        }
        if let Some(found) = infer::merged_instantiations(self, method, receiver.ty(), args, target) {
            let mut probes = self.probes.get_or_init(Default::default).borrow_mut();
            probes.merged.extend(found.into_iter().map(|(site, merged)| (site, std::rc::Rc::new(merged))));
        }
    }

    pub(super) fn merged(&self, diamond: bool, offset: Option<usize>) -> Option<std::rc::Rc<infer::MergedVariables>> {
        if !self.pool.emitting || self.probing_types {
            return None;
        }
        let site = self.invocation_site(diamond, offset)?;
        self.probes.get()?.borrow().merged.get(&site).cloned()
    }

    pub(super) fn propagated(&self, site: Option<usize>) -> bool {
        site.is_some_and(|site| {
            self.probes.get().is_some_and(|probes| probes.borrow().propagated.contains_key(&site))
        })
    }

    /// Whether the call at `site` is propagated to a diamond, if it is propagated.
    pub(super) fn propagated_to_diamond(&self, site: Option<usize>) -> Option<bool> {
        self.probes.get()?.borrow().propagated.get(&site?).copied()
    }

    /// Types a lambda, method reference or array constructor argument against the candidates' functional parameters.
    fn functional_argument(
        &mut self,
        owner: &'a Class,
        receiver: ReceiverType,
        methods: &mut [Candidate<'a>],
        args: &[Expr],
        context: CallContext,
        offset: Option<usize>,
        check: ArgumentCheck,
        receiver_type: Option<&Type>,
        invocation_target: Option<&Type>,
        errors: &mut ArgumentErrors,
        actual: &mut Vec<Type>,
        code: &mut Vec<ArgumentCode>,
        index: usize,
        arg: &Expr,
        first_error: usize,
    ) -> Result<TypedArgument> {
        let unique = methods.len() == 1;
        for (candidate, method) in methods.iter_mut().enumerate() {
            let param_index = index.min(method.params.len().saturating_sub(1));
            let declared = method
                .params
                .get(param_index)
                .is_some_and(|param| *param == method.method.params[param_index].1);
            // A parameter guessed from the target alone yields only to the solver.
            let guessed = !declared && method.inference_target.is_some();
            let infer_target = |target| {
                infer::argument_target(self, method, receiver_type, &actual, &args[index..], target)
            };
            // The nested calls before the argument are typed on their own, which may not give
            // the types that javac finds with the variables of this call. They have to fit those.
            let joint_target = || {
                if index == 0 {
                    return None;
                }
                // Resolving a generic result with the preceding calls can erase
                // a recursive bound if none of its arguments constrain it.
                // Treat the lambda inputs as known for this check.
                if let Expr::Lambda(lambda) = arg
                    && !lambda.params.is_empty()
                    && specificity::lambda_results(lambda).iter().any(|e| {
                        matches!(e, Expr::Call(_, _, _, None, _)) && infer::forwards(self, &[], e)
                    })
                {
                    return None;
                }
                let (call, _) = infer::undetermined_invocation(self, method, receiver_type, args, false)?;
                actual
                    .iter()
                    .enumerate()
                    .all(|(i, ty)| {
                        call.parameter(i)
                            .is_some_and(|param| self.convertible(ty, param, true).unwrap_or(false))
                    })
                    .then(|| call.parameter(index).cloned())?
            };
            if !method.fixed_parameters
                && (declared || guessed)
                && let Some(target) = match context {
                    _ if let Some(t) = infer::raw_prefix_target(
                        self, method, receiver_type, &actual, args, invocation_target,
                    ) => Some(t),
                    _ if index == 2 && let Some(t) = infer::dependent_factory_target(
                        self, method, receiver_type, args, invocation_target,
                    ) => Some(t),
                    CallContext::Target(target) if method.generic() => {
                        // The standalone type of the first call may be narrower
                        // than the type inferred jointly with a lambda. Keep
                        // the selected overload's target while lifting that call.
                        let linked = infer::linked_callback_target(self, method, receiver_type, args, target)
                            .and_then(|check| check.ok());
                        linked.or_else(|| infer_target(Some(target))).or_else(|| {
                            if index > 0 && matches!(args[0], Expr::Call(..))
                                && let Expr::Lambda(l) = arg
                                && (l.params.is_empty()
                                        && (index == 1 || index == 2 && args.len() == 3 && matches!(args[1], Expr::Null))
                                    || index + 1 == args.len() && !l.params.is_empty()
                                        && method.flags & VARARGS == 0
                                        && infer::dependent_callback_input(self, method, receiver_type, &args[..index]))
                            {
                                return infer::driver_argument_target(
                                    self, method, receiver_type, args, target, index,
                                ).or_else(|| infer::supplier_target(self, method, receiver_type, args, target));
                            }
                            infer::proper_callback_target(self, method, receiver_type, args, target, &actual)
                        }).or_else(|| infer_target(None))
                    }
                    // For op(T, T -> T), joint inference can widen a fresh array
                    // to Object[] before checking the lambda result. Preserve
                    // the input when a discarded invocation has no target.
                    _ if unique && index == 1 && args.len() == 2
                        && method.params.len() == 2 && method.flags & VARARGS == 0
                        && matches!(arg, Expr::Lambda(l) if !l.params.is_empty())
                        && matches!(actual.first(), Some(Type::Array(component, _))
                            if matches!(component.as_ref(), Type::Variable(name, _) if name.starts_with(crate::syntax::FRESH_VARIABLE)))
                        && matches!(&method.params[0], Type::Variable(..))
                        && self.functional_signature(&method.params[index]).is_ok_and(|(_, inputs, result)|
                            result == method.params[0] && inputs.as_slice() == std::slice::from_ref(&result)) =>
                    {
                        infer_target(None).or_else(joint_target)
                    }
                    CallContext::Infer if index == 2 => {
                        infer::inferred_parent_target(self, method, receiver_type, args)
                            .or_else(joint_target).or_else(|| infer_target(None))
                    }
                    _ => joint_target().or_else(|| infer_target(None)),
                }
                .map(|target| {
                    // A variable-arity argument's target is the element type.
                    if method.flags & VARARGS != 0 && index + 1 >= method.params.len() {
                        target.array_of(1)
                    } else {
                        target
                    }
                })
                .or_else(|| {
                    if let Expr::MethodReference(base, name, _, _) = arg
                        && method.inferred_parameter(index)
                        && self.exact_reference(base, name)
                    {
                        errors.reference_bound_checks.push(candidate);
                    }
                    if guessed {
                        return None;
                    }
                    infer::recovery_argument_target(self, method, receiver_type, args, index)
                        .map(|target| {
                            if method.flags & VARARGS != 0 && index + 1 >= method.params.len() {
                                target.array_of(1)
                            } else {
                                target
                            }
                        })
                        .or_else(|| {
                            method
                                .generic_member_parameters(self.classes, receiver_type)
                                .ok()??
                                .into_iter()
                                .nth(param_index)
                        })
                })
            {
                method.params[param_index] = target;
            }
        }
        if let [method] = methods
            && let Some(merged) = self.merged(method.name == "<init>", offset)
        {
            method.apply_merged(&merged, args);
        }
        let mut targets = Vec::new();
        for param in methods.iter().filter_map(|m| m.functional_parameter(index)) {
            if self.classes.erroneous_type(param)? {
                if !targets.contains(&param) {
                    targets.push(param);
                }
                continue;
            }
            let Ok(desc) = self.functional_descriptor(param, None) else {
                continue;
            };
            if matches!(arg, Expr::Lambda(lambda) if lambda.params.len() != desc.method.params.len())
            {
                continue;
            }
            if !targets.contains(&param) {
                targets.push(param);
            }
        }
        if targets.len() > 1
            && let Expr::Lambda(lambda) = arg
            && lambda.params.is_empty()
            && let LambdaBody::Value(body) = &lambda.body
            && let Some(output) = self.known_expression_type(&body.expr)?
            && output.reference()
        {
            targets.retain(|target| {
                self.functional_signature(target)
                    .is_ok_and(|(_, _, result)| {
                        result == Type::Void
                            || self.convertible(&output, &result, true).unwrap_or(true)
                    })
            });
        }
        // With an uncertain target, javac reports a reference to an unknown name without
        // choosing a target or listing argument types. Constructor errors always use this
        // form.
        if (targets.len() > 1
            || methods.iter().any(|m| m.inferred_parameter(index))
            || matches!(arg, Expr::MethodReference(_, name, _, _) if name == "<init>")
            || matches!(arg, Expr::ArrayConstructor(..)))
            && !targets.is_empty()
            && (self.diagnostics.is_some() || self.pool.emitting)
            && !self.probing_types
            && self.report_reference_argument_errors(arg)
        {
            self.code.op(0x01, 1);
            errors.record(self, index, arg, targets[0], first_error);
            // javac's erroneous qualifier makes the reference fit any target.
            errors.erroneous |= matches!(arg, Expr::MethodReference(base, ..)
                if matches!(&**base, Expr::TypeQualifier(ty, _) if !ty.reference()));
            // So does javac's `checkConstructorRefType` for a class it cannot instantiate.
            errors.erroneous |= matches!(arg, Expr::MethodReference(_, name, ..) if name == "<init>")
                && self.reference_argument_errors(arg).iter().any(|e| {
                    matches!(&e.kind, BodyError::Invocation(m)
                        if m.starts_with("compiler.err.abstract.cant.be.instantiated")
                            || m.starts_with("compiler.err.enum.cant.be.instantiated"))
                });
            actual.push(targets[0].clone());
            code.push(ArgumentCode {
                code: self.code.take(),
                start: self.argument_start(arg, index),
                read: self.read_start(arg),
                erased_read: self.take_erased_read(arg),
            });
            return Ok(TypedArgument::Recorded);
        }
        let deferred = (targets.len() > 1 || matches!(check, ArgumentCheck::Applicability))
            && self.deferred_result(arg);
        if targets.len() > 1 && !deferred {
            if self.diagnostics.is_some() && matches!(arg, Expr::Lambda(_)) {
                let accepted: Vec<_> = targets
                    .iter()
                    .copied()
                    .filter(|ty| self.accepts_target(arg, ty))
                    .collect();
                if accepted.is_empty() {
                    self.recover_lambda_targets(arg, &mut targets);
                } else {
                    targets = accepted;
                }
            } else {
                targets.retain(|ty| self.accepts_target(arg, ty));
            }
        }
        // No candidate applies, which javac leaves unreported beside an erroneous argument.
        // It still attributes the lambda body for recovery.
        if targets.is_empty()
            && let Expr::Lambda(lambda) = arg
            && (self.diagnostics.is_some() || self.pool.emitting)
            && !self.probing_types
            && !methods.iter().any(|m| {
                let declared = &m.method.params;
                // javac defers a lambda for a type variable to the check phase.
                (declared.len() == args.len() || m.flags & VARARGS != 0)
                    && declared.get(index).is_some_and(|(_, ty)| matches!(ty, Type::Variable(..)))
            })
            && args.iter().enumerate().any(|(i, other)| i != index && self.speculatively_erroneous(other))
        {
            self.check_untyped_lambda_body(lambda, &[]);
            self.code.op(0x01, 1);
            errors.erroneous = true;
            actual.push(Type::Error(None));
            code.push(ArgumentCode {
                code: self.code.take(),
                start: self.argument_start(arg, index),
                read: self.read_start(arg),
                erased_read: self.take_erased_read(arg),
            });
            return Ok(TypedArgument::Recorded);
        }
        let (param, selected) = match targets.as_slice() {
            [ty] => (*ty, None),
            [] => return Err("no applicable functional parameter".into()),
            _ => {
                let candidates = methods.iter().filter_map(|m| {
                    let target = m
                        .functional_parameter(index)
                        .filter(|p| targets.contains(p))?;
                    Some((m, target))
                });
                let (method, param) = self
                    .most_specific_target(
                        owner,
                        receiver_type,
                        candidates,
                        args,
                        context,
                        OverloadTarget::Argument(offset),
                    )?
                    .ok_or("no applicable functional parameter")?;
                (param, Some(method))
            }
        };
        let recovered = selected
            .filter(|m| {
                deferred
                    && m.generic()
                    && !m.fixed_parameters
                    && self.diagnostic_count() > first_error
            })
            .and_then(|method| {
                infer::argument_target(
                    &self.recovery_probe(&mut Pool::default()),
                    method,
                    receiver_type,
                    &actual,
                    &args[index..],
                    invocation_target,
                )
            });
        let param = recovered.as_ref().unwrap_or(param);
        if matches!(check, ArgumentCheck::Invocation { .. })
            && args.len() == 1
            && !self.probing_types
            && (self.pool.emitting || self.diagnostics.is_some())
            && self.classes.missing_type(param)
            && let [method] = &*methods
            && !method.generic() && method.flags & VARARGS == 0 && method.name != "<init>"
            && let Some(pos) = offset
            // Overload pruning may already have discarded another viable
            // descriptor, e.g. when the alternative is a varargs method.
            && self.lookup_candidates(owner, receiver_type, &method.name, Some(1))
                .is_ok_and(|all| all.len() == 1)
            && self.report_missing_functional_target(method, param, arg, pos)?
        {
            return Ok(TypedArgument::Abort);
        }
        Ok(TypedArgument::Type(
            if deferred && matches!(check, ArgumentCheck::Applicability) {
                let compatible = match arg {
                    Expr::Lambda(lambda) => self.compatible_lambda_shape(lambda, param),
                    Expr::MethodReference(base, name, _, _) => {
                        self.potentially_compatible(base, name, param)
                    }
                    _ => unreachable!(),
                };
                if !compatible {
                    return Err("incompatible functional argument".into());
                }
                param.clone()
            } else if matches!(check, ArgumentCheck::Invocation { .. })
                && self.invalid_raw_functional_target(param)?
            {
                let before = self.diagnostic_count();
                if matches!(arg, Expr::Lambda(_)) {
                    self.code.default_value(param);
                } else {
                    self.target_expr_uncached(arg, param, FunctionalUse::DirectArgument)?;
                }
                if self.diagnostic_count() == before {
                    errors.invalid_raw_target.get_or_insert(index);
                } else {
                    errors.erroneous = true;
                }
                param.clone()
            } else {
                let infers = matches!(receiver, ReceiverType::Diamond(_)) || methods.iter().any(|m| m.infers(self));
                let outer = std::mem::replace(&mut self.inferred_call, infers);
                let attempt = if self.pool.emitting && matches!(index, 1 | 2) && index + 1 == args.len()
                    && let Expr::Lambda(l) = arg
                    && let [method] = &*methods
                    && let Some(site) = infer::fresh_array_site(self, method, receiver_type, args)
                {
                    self.lambda_with_array(l, param, true, Some(site)).map(|_| param.clone())
                } else if let [method] = &*methods
                    && let Some(target) = self.recursive_lambda_target(method, receiver_type, index, arg, param)
                {
                    self.target_expr_uncached(arg, &target, FunctionalUse::DirectArgument)
                        .map(|_| param.clone())
                } else {
                    self.target_expr_uncached(arg, param, FunctionalUse::DirectArgument)
                };
                self.inferred_call = outer;
                if (attempt.is_err() || self.diagnostic_count() > first_error)
                    // Multiple arguments or an enclosing call can contribute
                    // an independent error. Keep their normal recovery.
                    && !self.probing_types && args.len() == 1
                    && let [method] = &*methods
                    && method.generic() && !method.fixed_parameters && method.flags & VARARGS == 0
                    // An incompatible invocation target can force an earlier
                    // failure while resolving the method's result bounds.
                    && (invocation_target.is_none_or(|t| infer::is_object(t) || *t == Type::Void)
                        || !infer::generic_result_signature(method.binary_signature.as_deref()))
                    && let Expr::Lambda(lambda) = arg
                    && !lambda.params.is_empty() && lambda.explicit_types.is_empty()
                    && let [Some(paren)] = self.call_parens.as_slice()
                    && self.report_returned_reference(method, lambda, param, first_error, *paren)
                {
                    return Ok(TypedArgument::Abort);
                }
                match attempt {
                    Ok(ty) => ty,
                    Err(error) => {
                        // A failed exact reference may be a consequence of rejecting
                        // the sole candidate while lifting a nested invocation.
                        // Preserve independent errors in later functional arguments.
                        if !self.probing_types && self.diagnostic_count() == first_error
                            && !args[index + 1..].iter().any(|a| self.function_argument(a))
                            && let [only] = &*methods
                            && only.generic() && !only.fixed_parameters
                            && let Expr::MethodReference(base, name, _, _) = arg
                            && self.exact_reference(base, name)
                            && let Ok((_, params, result)) = self.functional_signature(param)
                            && self.reference_inputs(base, name, params.len()).is_some()
                            && let Some(out) = self.exact_reference_result(base, name)
                            && (result == Type::Void || out != Type::Void
                                && (matches!(result, Type::Variable(..) | Type::Inference(_))
                                    && infer::is_object(&result.erased())
                                    || self.convertible(&out, &result, true).unwrap_or(false)))
                            && let Some(reason) = infer::unsolvable_bounds(self, only, receiver_type, args)
                        {
                            let mut rejected = only.clone();
                            rejected.driver_inapplicable = Some(reason);
                            if self.report_inapplicable(
                                owner, receiver, RejectedCandidates::Selected(&rejected), args, None, offset,
                            )? {
                                return Ok(TypedArgument::Abort);
                            }
                        }
                        if let Some(target) = invocation_target
                            && !self.probing_types
                            && self.diagnostics.is_some()
                            && let Some(&Some(paren)) = self.call_parens.last()
                            && let Some(method) = selected.or_else(|| match &*methods {
                                [only] => Some(only),
                                _ => None,
                            })
                            && !method.fixed_parameters
                            && method.generic()
                        {
                            if let Some(reason) = infer::inferred_argument_error(
                                self,
                                method,
                                receiver_type,
                                args,
                                target,
                            ) {
                                self.case_error(
                                    paren,
                                    BodyError::InferredArgument(Box::new(reason)),
                                )?;
                                return Ok(TypedArgument::Abort);
                            }
                            if let Some((reason, clauses)) = infer::nested_target_error(
                                self,
                                method,
                                receiver_type,
                                args,
                                target,
                                infer::InvocationPhase::BeforeDeferred,
                            ) {
                                self.case_error(paren, BodyError::Inference(reason, clauses))?;
                                return Ok(TypedArgument::Abort);
                            }
                        }
                        if let Some(method) = selected.filter(|_| deferred)
                            && self.report_inapplicable(
                                owner,
                                receiver,
                                RejectedCandidates::Selected(method),
                                args,
                                None,
                                offset,
                            )?
                        {
                            return Ok(TypedArgument::Abort);
                        }
                        return Err(error);
                    }
                }
            },
        ))
    }

    /// Types an anonymous class argument whose diamond takes its target from the candidates.
    fn anonymous_argument(
        &mut self,
        class: &Class,
        name: &str,
        arguments: &InvocationArgs,
        methods: &[Candidate<'a>],
        args: &[Expr],
        receiver_type: Option<&Type>,
        invocation_target: Option<&Type>,
        actual: &[Type],
        index: usize,
        arg: &Expr,
    ) -> Result<Type> {
        let discovered = if self.classes.qualified_parents.is_some()
            && let Expr::MemberNew(base, new) = arg
        {
            let receiver = self.type_probe(&mut Pool::default()).expr(base)?;
            self.classes
                .member_type(&self.object(receiver)?.name, &new.member)?
        } else {
            None
        };
        let parent = discovered.as_deref().unwrap_or(class.anonymous_parent());
        let mut target = None;
        let elements = methods.len() == 1;
        for method in methods.iter() {
            let param = if !method.fixed_parameters && method.result == method.ret {
                infer::argument_target(
                    self,
                    method,
                    receiver_type,
                    &actual,
                    &args[index..],
                    invocation_target,
                )
            } else {
                None
            }
            .or_else(|| if elements { method.functional_parameter(index) } else { method.params.get(index) }.cloned());
            if let Some(param @ (Type::Parameterized(..) | Type::Member(..))) = param
                && self
                    .classes
                    .is_subtype(parent, &param.class_name().unwrap())?
            {
                if target.as_ref().is_some_and(|t| *t != param) {
                    return Err("ambiguous target for anonymous diamond".into());
                }
                target = Some(param);
            }
        }
        let ty = match arg {
            Expr::MemberNew(base, new) => self.member_new(base, new, target.as_ref(), CaptureSite::of(arg))?,
            _ => self.new_anonymous(name, arguments, target.as_ref(), None)?,
        };
        // javac types a diamond argument by its inferred superclass, not the anonymous class.
        Ok(class
            .anonymous
            .as_ref()
            .filter(|a| a.diamond)
            .and_then(|a| a.attributed_parent())
            .unwrap_or(ty))
    }

    /// Types a generic class instance creation, method invocation, conditional or switch argument,
    /// whose type may depend on the candidate's parameter.
    fn poly_expression_argument(
        &mut self,
        owner: &'a Class,
        receiver: ReceiverType,
        methods: &mut [Candidate<'a>],
        args: &[Expr],
        context: CallContext,
        offset: Option<usize>,
        check: ArgumentCheck,
        receiver_type: Option<&Type>,
        invocation_target: Option<&Type>,
        errors: &mut ArgumentErrors,
        pending_inference: &mut Option<(usize, Candidate<'a>, Type, BodyDiagnostic)>,
        pending_callback: &mut bool,
        argument_diagnostics: &[usize],
        captured: &mut Vec<infer::CapturedCall>,
        actual: &[Type],
        capture: bool,
        evidence: &mut HashMap<usize, Vec<Type>>,
        index: usize,
        arg: &Expr,
        independent_diamond: bool,
        inferred_branch_target: &mut bool,
    ) -> Result<Option<Type>> {
        // Before the arms are typed, their pattern variables are not in scope.
        // Keep the target even when it is Object so a boxed arm stays boxed.
        let binding_conditional = matches!(arg, Expr::Conditional(condition, ..)
            if !condition.recovered_bindings(true).is_empty()
                || !condition.recovered_bindings(false).is_empty());
        let mut nested_callback = None;
        let mut branch_reference = None;
        let mut captured_targets = vec![];
        if (methods.len() == 1 || matches!(arg, Expr::Conditional(..) | Expr::Switch(_)))
            && infer::has_implicit_call_result(arg)
        {
            captured_targets.extend(methods.iter().map(|method| {
                (method.generic() && !method.fixed_parameters)
                    .then(|| {
                        infer::captured_call_argument(
                            self,
                            method,
                            receiver_type,
                            &actual,
                            args,
                            &argument_diagnostics,
                            invocation_target,
                        )
                    })
                    .flatten()
            }));
        }
        let has_captures = captured_targets.iter().any(Option::is_some);
        let erroneous_prefix = args.iter().zip(actual).enumerate().any(|(i, (arg, ty))| {
            argument_diagnostics.contains(&i)
                && infer::erroneous_arguments(self, std::slice::from_ref(arg))
                || erroneous_value(arg, ty)
                || self.classes.erroneous_type(ty).unwrap_or(true)
        });
        // The type of a call does not depend on its implicitly typed lambdas.
        let unchecked = self.probing_types
            && self.diagnostics.is_none()
            && infer::implicit_stuck_argument(self, arg);
        let infer_target: infer::ArgumentTarget = if erroneous_prefix || unchecked {
            infer::fitting_argument_target
        } else {
            infer::argument_target
        };
        let mut argument_target = |candidate: usize, m: &Candidate<'a>| {
            if let Some(Some((target, _))) = captured_targets.get(candidate) {
                return Some(target.clone());
            }
            if index > 0 && methods.len() == 1 && m.generic() && !m.fixed_parameters
                && matches!(arg, Expr::Conditional(..) | Expr::Switch(..))
                && let Some(target) = infer::bounded_branch_target(self, m, receiver_type, actual, args, invocation_target)
            {
                return Some(target);
            }
            if index == 1 && methods.len() == 1 && m.generic() && !m.fixed_parameters
                && let Some(target) = infer::paired_array_target(self, m, receiver_type, actual, args, invocation_target)
            {
                return Some(target);
            }
            // javac types the results of an inapplicable call without a target.
            if methods.len() == 1
                && !m.fixed_parameters
                && m.generic()
                && matches!(arg, Expr::Conditional(..) | Expr::Switch(_))
                && infer::applicability_failure(self, m, receiver_type, args).is_some()
            {
                return None;
            }
            if methods.len() == 1
                && !m.fixed_parameters
                && m.generic()
                && matches!(arg, Expr::Call(_, _, _, None, _))
                && !self.standalone_call(arg).unwrap_or(true)
                && infer::applicable(self, m, receiver_type, args, infer::Phase::Loose)
                    == Some(false)
                && infer::uninferred_nested_failure(self, m, receiver_type, arg, index, 0).is_some()
            {
                // javac solves the invocation without its target while resolving.
                errors.lifted_failure.get_or_insert(index);
                return None;
            }
            // A sole candidate's argument is typed against its instantiated formal
            // (JLS 18.5.2.2).
            if methods.len() == 1
                && !m.fixed_parameters
                && m.generic()
                // Other diamonds check their own bounds when typed, with their siblings.
                && (!arg.uses_diamond()
                    // A supplier can narrow a bounded diamond before its upper
                    // bound becomes a standalone argument type. Keep recursive
                    // bounds and dependent lambda inputs on their usual path.
                    || index == 0
                        && matches!(args, [_, Expr::Lambda(l)] if l.params.is_empty())
                        && self.diamond_allocation(arg).is_some_and(|a| a.independent_bound())
                    || args.iter().filter(|a| a.uses_diamond()).all(|a| {
                        self.diamond_allocation(a).is_some_and(|a| a.unconstrained())
                    }))
                && let Some(target) = infer_target(
                    self,
                    m,
                    receiver_type,
                    &actual,
                    &args[index..],
                    invocation_target,
                )
                .or_else(|| {
                    // Inference against the target failed and is reported at the call;
                    // the arguments are typed against the applicable instantiation.
                    let target = invocation_target?;
                    infer::driver_argument_target(
                        self,
                        m,
                        receiver_type,
                        args,
                        target,
                        index,
                    )
                })
            {
                return Some(target);
            }
            let mut missing_target = || {
                if !m.fixed_parameters
                    && *branch_reference.get_or_insert_with(|| self.pertinent_reference_branch(arg))
                    && m.inferred_parameter(index)
                {
                    errors.reference_bound_checks.push(candidate);
                }
            };
            if let Some((array @ Type::Array(element, _), fixed)) = m.params.split_last()
                && m.flags & VARARGS != 0
                && index >= fixed.len()
                && (matches!(element.as_ref(), Type::Parameterized(..))
                    || matches!(arg, Expr::Conditional(..) | Expr::Switch(_))
                    || matches!(arg, Expr::Call(_, _, _, None, _)))
            {
                let accepts = |target: &Type| {
                    self.type_probe(&mut Pool::default())
                        .applicability_argument(arg, target)
                        .is_ok_and(|actual| {
                            self.convertible(&actual, target, true).unwrap_or(false)
                        })
                };
                let poly_call =
                    m.generic() && !m.fixed_parameters && infer::has_implicit_call_result(arg);
                let specialized = m.fixed_parameters
                    || !m
                        .binary_signature
                        .as_ref()
                        .is_some_and(|s| s.starts_with('<'))
                    || m.method.params.last().is_some_and(|(_, t)| t != array);
                if args.len() == m.params.len() {
                    if poly_call
                        && let Some(target @ Type::Array(..)) = infer::fixed_argument_target(
                            self,
                            m,
                            receiver_type,
                            &actual,
                            &args[index..],
                            invocation_target,
                        )
                    {
                        return Some(target);
                    }
                    if (poly_call || specialized) && accepts(array) {
                        return Some(array.clone());
                    }
                }
                if specialized {
                    // Once fixed arity has failed, a standalone probe can lose
                    // the Object target needed to type a nested callback.
                    let object_branch = methods.len() == 1 && !m.generic() && infer::is_object(element)
                        && matches!(arg, Expr::Conditional(..) | Expr::Switch(_))
                        && self.has_nested_callback(arg);
                    if object_branch || accepts(element) {
                        return Some((**element).clone());
                    }
                    if m.fixed_parameters || !infer::functional_branch(arg) {
                        return None;
                    }
                    return infer_target(
                        self,
                        m,
                        receiver_type,
                        &actual,
                        &args[index..],
                        invocation_target,
                    );
                }
            }
            // Trailing variable-arity arguments take the element type.
            let (param, declared) = match (m.params.get(index), m.method.params.get(index)) {
                (Some(Type::Array(param, _)), Some((_, Type::Array(declared, _))))
                    if m.flags & VARARGS != 0 && index + 1 == m.params.len()
                        && args.len() > m.params.len() => (&**param, &**declared),
                (Some(param), Some((_, declared))) => (param, declared),
                _ if m.flags & VARARGS != 0 => match (m.params.last(), m.method.params.last()) {
                    (Some(Type::Array(param, _)), Some((_, Type::Array(declared, _)))) => {
                        (&**param, &**declared)
                    }
                    _ => return None,
                },
                _ => return None,
            };
            if param.captures_from(arg) {
                let Type::Parameterized(owner, args) = param else {
                    return None;
                };
                let mut projected = args.clone();
                for ty in &mut projected {
                    if ty.captures_from(arg) {
                        let Type::Capture(capture) = ty else {
                            return None;
                        };
                        // Projecting Root<?> to Node<?> before capture would create
                        // a new Node capture instead of retaining the one from Root.
                        // Let the argument supply its own type before widening.
                        if capture.owner != *owner {
                            return None;
                        }
                        *ty = capture.wildcard.clone();
                    }
                }
                return Some(Type::Parameterized(owner.clone(), projected));
            }
            // A typed prefix does not retain a poly sibling's inference variables.
            if independent_diamond
                && !m.fixed_parameters
                && let Some(target) = infer_target(
                    self,
                    m,
                    receiver_type,
                    &actual,
                    &args[index..],
                    invocation_target,
                )
            {
                return Some(target);
            }
            // A target-first guess may not fit a nested generic call whose own
            // inference joins the invocation's (JLS 18.5.2.2), or the arms of a
            // reference conditional.
            if !m.fixed_parameters
                && m.inference_target.is_some()
                && param != declared
                && (matches!(arg, Expr::Call(_, _, _, None, _))
                    && !self.standalone_call(arg).unwrap_or(true)
                    || matches!(arg, Expr::Conditional(_, yes, no, _)
                        if !infer::standalone_conditional(self, yes, no)))
                && let Some(target) = infer_target(
                    self,
                    m,
                    receiver_type,
                    &actual,
                    &args[index..],
                    invocation_target,
                )
            {
                return Some(target);
            }
            if matches!(param, Type::Parameterized(..)) && (m.fixed_parameters || param != declared)
            {
                missing_target();
                return Some(param.clone());
            }
            let target = self.poly_argument_target(
                m,
                receiver_type,
                &actual,
                args,
                context,
                evidence,
                infer_target,
                missing_target,
            );
            target
            .filter(|guess| {
                m.inference_target.is_none() || param == declared || self.convertible(guess, param, true).unwrap_or(false)
            })
            .or_else(|| Some(param.clone()))
            .filter(|t| {
                matches!(t, Type::Parameterized(..) | Type::Intersection(_))
                    || matches!(t, Type::Member(..)) && arg.uses_diamond()
                        && (independent_diamond || matches!(context, CallContext::Target(_)))
                    || (m.fixed_parameters || !m.generic()) && matches!(t, Type::Variable(..) | Type::Member(..) | Type::Capture(_))
                    || matches!(t, Type::Object(name) if name != "java/lang/Object"
                        // Object can still trigger eager inference when sibling
                        // arguments supply different parameterizations (JLS 18.5.2.1).
                        || !m.generic() && (infer::independent_callback_result(self, arg, m.class_fallback)
                            || methods.len() == 1 && matches!(arg, Expr::Conditional(..) | Expr::Switch(_))
                                && self.has_nested_callback(arg)
                            || matches!(arg, Expr::Call(_, _, inner, None, _)
                                if inner.len() > 1 && inner.iter().any(|n| self.has_nested_callback(n))))
                        || (infer::functional_branch(arg) && m.inferred_parameter(index))
                        || binding_conditional)
                    || matches!(t, Type::Array(..) if m.flags & VARARGS == 0
                        || index + 1 < m.params.len() || args.len() > m.params.len()
                        || infer::has_implicit_call_result(arg))
                    || t.numeric()
                    || *t == Type::Boolean
            })
        };
        let first = argument_target(0, &methods[0]);
        let mut selected = (methods.len() == 1).then(|| &methods[0]);
        let expected = if has_captures && methods.len() > 1 {
            let candidates = methods
                .iter()
                .enumerate()
                .map(|(i, m)| (m, argument_target(i, m)))
                .collect::<Vec<_>>();
            self.most_specific_target(
                owner,
                receiver_type,
                candidates.into_iter(),
                args,
                context,
                OverloadTarget::Argument(offset),
            )?
            .and_then(|(method, target)| {
                selected = Some(method);
                target
            })
        } else if methods
            .iter()
            .enumerate()
            .skip(1)
            .all(|(i, m)| argument_target(i, m) == first)
        {
            first
        } else if self.standalone_call(arg)? {
            None
        } else if *nested_callback.get_or_insert_with(|| self.has_nested_callback(arg))
            || self.needs_overload_target(arg)
            || methods.iter().any(|m| matches!(m.params.get(index), Some(Type::Array(..))))
                && infer::boxed_array_call(self, arg)
            || binding_conditional
                && methods.iter().all(|m| m.params.get(index).is_some_and(Type::reference))
        {
            let candidates: Vec<_> = methods
                .iter()
                .enumerate()
                .map(|(i, m)| (m, argument_target(i, m)))
                .collect();
            match self.most_specific_target(
                owner,
                receiver_type,
                candidates.into_iter(),
                args,
                context,
                OverloadTarget::Argument(offset),
            )? {
                Some((method, target)) => {
                    selected = Some(method);
                    target
                }
                None => None,
            }
        } else if methods
            .iter()
            .all(|m| !matches!(m.params.get(index), Some(Type::Parameterized(..))))
        {
            None
        } else {
            let mut viable = methods.iter().enumerate().filter_map(|(i, m)| {
                let target = argument_target(i, m);
                let param = target.as_ref().or_else(|| m.params.get(index))?;
                self.type_probe(&mut Pool::default())
                    .checked_expr(arg, param)
                    .ok()?;
                Some(target)
            });
            match viable.next() {
                Some(first) if viable.all(|t| t == first) => first,
                Some(_) => {
                    let candidates: Vec<_> = methods
                        .iter()
                        .enumerate()
                        .map(|(i, m)| (m, argument_target(i, m)))
                        .collect();
                    self.most_specific_target(
                        owner,
                        receiver_type,
                        candidates.into_iter(),
                        args,
                        context,
                        OverloadTarget::Argument(offset),
                    )?
                    .and_then(|(_, target)| target)
                }
                None => None,
            }
        };
        let independent = if index == 0 && let [m] = &*methods {
            infer::output_array_argument(self, m, receiver_type, args)
        } else {
            None
        };
        let (expected, fresh_site) = independent.map_or((expected, None), |(t, site)| (Some(t), site));
        let allocation = if args.len() == 2
            && matches!(arg, Expr::Call(_, _, inner, None, _) if matches!(inner.as_slice(), [Expr::Call(..)]))
            && let [m] = &*methods
        {
            infer::paired_array_allocation(self, m, receiver_type, args, actual, invocation_target)
        } else {
            None
        };
        let allocated = allocation.is_some();
        let expected = allocation.or(expected);
        let merged = self.merged(matches!(receiver, ReceiverType::Diamond(_)), offset);
        let expected = match (&*methods, merged) {
            ([method], Some(merged)) => method.generic_formal(index)
                .map(|formal| merged.apply(&formal, expected.as_ref().unwrap_or(&Type::Void), Some(arg)))
                .filter(|t| *t != Type::Void)
                .or(expected),
            _ => expected,
        };
        let captured_target = selected.and_then(|selected| {
            let index = methods.iter().position(|m| std::ptr::eq(m, selected))?;
            captured_targets.get_mut(index)?.take()
        });
        // Capturing a target inferred from this argument would feed it back as a fresh input.
        *inferred_branch_target = capture
            && captured_target.is_none()
            && expected.as_ref().is_some_and(|target| {
                target.direct_wildcard().is_some()
                    && selected.is_some_and(|method| {
                        !method.fixed_parameters
                            && (self.uncaptured_argument(method, index, arg)
                                || (self.pertinent_reference_branch(arg)
                                    || infer::functional_branch(arg)
                                    || matches!(arg, Expr::Conditional(..) | Expr::Switch(_))
                                        // A shared bound inferred from the arms must not
                                        // become a fresh capture when checking them again.
                                        && target.direct_arguments().iter().any(|t| matches!(t, Type::Super(_) | Type::Extends(_))))
                                    && infer_target(
                                        self,
                                        method,
                                        receiver_type,
                                        &actual,
                                        &args[index..],
                                        None,
                                    )
                                    .as_ref()
                                        == Some(target))
                    })
            });
        // Every generic candidate reports a nested failure in the same way.
        let reporting = selected.or_else(|| {
            methods.iter().all(|m| m.generic() && !m.fixed_parameters).then(|| &methods[0])
        });
        if expected.is_none() && self.pool.emitting && !self.probing_types && !erroneous_prefix
            && matches!(arg, Expr::Call(_, _, inner, None, _) if inner.len() > 1)
            && let Some(method) = selected.filter(|m| {
                m.generic() && !m.fixed_parameters && m.inferred_parameter(index)
            })
            && let Some(paren) = self.call_parens.last().copied().flatten()
            && let Some((reason, plain)) =
                infer::eager_argument_failure(self, method, receiver_type, args, index)
        {
            let raw = || format!("compiler.err.prob.found.req: {reason}");
            if let Some(plain) = plain {
                self.classes.plain_inferred_error(paren, plain);
            } else {
                self.case_error(paren, BodyError::Invocation(raw()))?;
            }
            return Ok(None);
        }
        Ok(Some(if let Some((target, calls)) = captured_target {
            *inferred_branch_target = matches!(arg, Expr::Conditional(..) | Expr::Switch(_));
            let first = self.captured_calls.len();
            self.captured_calls.extend(calls);
            let typed = self.conditional_arm(arg, ConditionalContext::Argument(&target));
            captured.extend(self.captured_calls.drain(first..));
            typed?
        } else if matches!(check, ArgumentCheck::Applicability)
            && *nested_callback.get_or_insert_with(|| self.has_nested_callback(arg))
            && let Some(target) = expected.as_ref().or_else(|| methods[0].params.get(index))
        {
            self.applicability_argument(arg, target)?
        } else if let Some(target) = expected.as_ref() {
            // javac casts an argument to the parameter type instantiated by
            // the enclosing inference, which is not known yet.
            self.own_result = matches!(arg, Expr::Call(..))
                && methods.iter().any(|m| m.inferred_parameter(index));
            let before = self.diagnostic_count();
            let outer = std::mem::replace(&mut self.argument_selector, offset);
            let fixed = std::mem::replace(
                &mut self.fixed_generic_argument,
                !self.own_result && selected.is_some_and(|m| m.generic()),
            );
            let previous = self.array_target;
            self.array_target = if matches!(previous, ArrayTarget::Component { .. }) && args.len() == 1
                && matches!(target, Type::Array(..))
                && matches!(&*methods, [m] if infer::forwards_array_component(self, receiver_type, m))
            {
                previous
            } else {
                ArrayTarget::for_argument(self, index, target, arg, methods)
            };
            if self.array_target == ArrayTarget::Dependent && index == 0
                && let [method] = &*methods
                && infer::independent_array_parameter(self, receiver_type, method, args)
            {
                self.array_target = ArrayTarget::Fixed;
            }
            // Keep the allocation and the type used for the enclosing
            // conversion in sync when the component stays fresh.
            let old_site = self.fresh_array_site;
            self.fresh_array_site = fresh_site.or(old_site);
            // Preserve reifiable wildcard bounds during nested inference.
            // Only non-reifiable targets need an erased allocation type.
            let erased = (allocated && !target.reifiable()).then(|| target.erased());
            let inferred = std::mem::replace(
                &mut self.inferred_argument,
                selected.is_some_and(|m| m.inferred_parameter(index)),
            );
            let typed = self.conditional_arm(arg, ConditionalContext::Argument(erased.as_ref().unwrap_or(target)));
            self.inferred_argument = inferred;
            self.fresh_array_site = old_site;
            let typed = if fresh_site.is_some() || allocated {
                typed.map(|_| target.clone())
            } else { typed };
            let typed = if typed.is_ok() && self.diagnostics.is_none()
                && let Some(reason) = selected.and_then(|m| self.unfit_result(receiver, arg, m))
            {
                Err(format!("incompatible types: {reason}").into())
            } else { typed };
            self.array_target = previous;
            self.argument_selector = outer;
            self.fixed_generic_argument = fixed;
            self.own_result = false;
            self.unchecked_argument |= typed.is_ok()
                && matches!(&*methods, [method] if self.unchecked_branch(method, index, arg, target));
            // A deferred callback can fail against a fixed parameter even
            // when the standalone argument type happens to fit it.
            let forced_error = matches!(arg, Expr::Call(_, _, _, None, Some(site))
                if self.forced_target_errors.contains(&site.arguments));
            // Keep unrelated failures from the other conditional arm. For
            // a direct callback argument, expect() can already name the
            // chosen overload's parameter when a nested call fails.
            let result_mismatch = typed.as_ref().is_err_and(|error| {
                expected_signature(error).is_some_and(|expected| {
                    crate::signature::names_variable(expected)
                        || self.diagnostics.is_none()
                            && matches!(arg, Expr::Call(_, _, _, None, _))
                            && expected == target.signature()
                })
            });
            if (result_mismatch || forced_error)
                && self.diagnostic_count() == before
                && let Some(method) = selected.filter(|m| !m.generic() || m.fixed_parameters)
                && *nested_callback.get_or_insert_with(|| self.has_nested_callback(arg))
                && self.report_nested_callback_bounds(
                    owner, receiver, method, args, index, target, before,
                )?
            {
                return Ok(None);
            }
            let mut result_failure = None;
            if *nested_callback.get_or_insert_with(|| self.has_nested_callback(arg))
                && let Some(method) =
                    selected.filter(|m| m.fixed_parameters || !m.inferred_parameter(index))
                && (self.diagnostic_count() > before
                    || match &typed {
                        Err(_) => true,
                        Ok(actual) => {
                            methods.len() > 1 && !self.convertible(actual, target, true)?
                        }
                    })
            {
                result_failure =
                    infer::callback_result_mismatch(self, arg, target, self.diagnostics.is_none());
                if let Some((actual, reason)) = &result_failure
                    && self.diagnostics.is_none()
                {
                    self.report_plain_callback_result(method, args, index, target, actual, reason, "")?;
                    return Ok(None);
                }
            }
            // A failure forced by the driver is reported where the result is converted,
            // which the enclosing invocation does.
            let mut forced = None;
            if let Expr::Call(_, _, _, None, Some(site)) = arg
                && self.forced_target_errors.contains(&site.arguments)
                && let Some((reason, suffix)) = self.target_errors.get(&site.arguments).cloned()
                && let Some(diagnostics) = self.diagnostics.as_deref_mut()
                && !diagnostics[before..]
                    .iter()
                    .any(|d| d.offset == site.arguments)
            {
                forced = Some(diagnostics.len());
                diagnostics.push(BodyDiagnostic {
                    offset: site.arguments,
                    kind: BodyError::Inference(reason, suffix),
                });
            }
            if let (Some(method), Some(pos)) = (selected, offset)
                && let Expr::Call(_, _, _, None, Some(site)) = arg
                && let Some(error) = self.diagnostics.as_deref().and_then(|ds| {
                    ds[before..].iter().position(|d| {
                        d.offset == site.arguments
                            && matches!(
                                d.kind,
                                BodyError::Inference(..)
                                    | BodyError::TargetMismatch { .. }
                                    | BodyError::Invocation(_)
                                    | BodyError::RewrittenInvocation(_)
                            )
                    })
                })
            {
                let reported = (!method.generic() || method.fixed_parameters)
                    && self.diagnostic_count() == before + 1
                    && *nested_callback.get_or_insert_with(|| self.has_nested_callback(arg))
                    && self.report_nested_callback_bounds(
                        owner, receiver, method, args, index, target, before,
                    )?;
                if !reported {
                    self.report_poly_applicability(
                        owner,
                        receiver,
                        method,
                        args,
                        index,
                        pos,
                        before..=before + error,
                    )?;
                }
            }
            if let Some(at) = forced
                && let Some(diagnostics) = self.diagnostics.as_deref_mut()
                && diagnostics
                    .get(at)
                    .is_some_and(|d| matches!(d.kind, BodyError::Inference(..)))
            {
                // Only an inapplicable enclosing invocation reports it.
                diagnostics.remove(at);
            }
            if let Some(method) = selected
                && let Expr::Call(_, _, _, None, Some(site)) = arg
                && let Some(diagnostics) = self.diagnostics.as_deref_mut()
                && matches!(diagnostics.get(before..), Some([error]) if error.offset == site.arguments && matches!(error.kind, BodyError::InferredArgument(..)))
            {
                let error = diagnostics.pop().unwrap();
                let callback = method.generic()
                    && !method.fixed_parameters
                    && matches!(&error.kind, BodyError::InferredArgument(mismatch) if mismatch.deferred);
                if pending_inference.is_none() || callback && !*pending_callback {
                    *pending_inference = Some((index, method.clone(), target.clone(), error));
                    *pending_callback = callback;
                }
                target.clone()
            } else {
                // javac infers a nested call with a stuck lambda within the enclosing
                // inference, which fails on the bounds the lambda's result adds.
                if let Some(method) = selected
                    && method.generic()
                    && !method.fixed_parameters
                    && let Some(t) = invocation_target
                    && let Expr::Call(_, _, inner, None, _) = arg
                    && inner.iter().any(
                        |arg| matches!(arg, Expr::Lambda(lambda) if self.deferred_lambda(lambda)),
                    )
                    && self.diagnostics.as_deref().is_some_and(|d| {
                        matches!(d.get(before..), Some([error]) if matches!(
                            &error.kind,
                            BodyError::InferredArgument(_)
                                | BodyError::TargetMismatch { .. }
                        ))
                    })
                    && let Some(infer::InvocationIssue::Target(reason)) =
                        infer::invocation_issue(self, method, receiver_type, args, t, false)
                    && reason.starts_with("(compiler.misc.incompatible.")
                    && let Some(&Some(paren)) = self.call_parens.last()
                    && let Some(diagnostics) = self.diagnostics.as_deref_mut()
                {
                    diagnostics[before] = BodyDiagnostic {
                        offset: paren,
                        kind: BodyError::Invocation(format!(
                            "compiler.err.prob.found.req: {reason}"
                        )),
                    };
                    return Ok(None);
                }
                if let Some(method) = selected
                    && self.reject_by_nested_result(
                        owner, receiver, methods, method, args, index, before, offset, check,
                    )?
                {
                    return Ok(None);
                }
                if self.diagnostics.is_some()
                    && (result_failure.is_some()
                        || typed.is_err()
                        || self.diagnostic_count() > before)
                    && let Some(method) = reporting
                    && !erroneous_prefix
                    && !infer::erroneous_arguments(self, &args[index + 1..])
                    && self.report_nested_argument_error(
                        owner,
                        receiver,
                        method,
                        args,
                        index,
                        target,
                        before,
                        result_failure,
                    )?
                {
                    return Ok(None);
                }
                typed?
            }
        } else {
            let arg_context = if matches!(context, CallContext::Evidence) {
                CallContext::Evidence
            } else {
                CallContext::Infer
            };
            let before = self.diagnostic_count();
            let typed = self.invocation_expr(arg, arg_context);
            if let Some(method) = selected
                && self.reject_by_nested_result(
                    owner, receiver, methods, method, args, index, before, offset, check,
                )?
            {
                return Ok(None);
            }
            if let Some(method) = reporting
                && let Some(param) = method.params.get(index)
                && (self.diagnostics.as_deref().is_some_and(|errors| {
                    errors[before..]
                        .iter()
                        .any(|e| call_argument_at(arg, e.offset))
                }) && self.has_nested_callback(arg)
                    || matches!(arg, Expr::New(_, new, true, _)
                        if new.diamond.is_some_and(|site| self.diagnostics.as_deref()
                            .is_some_and(|errors| errors[before..].iter().any(|e| e.offset == site)))))
                && !erroneous_prefix
                && !infer::erroneous_arguments(self, &args[index + 1..])
                && self.report_nested_argument_error(
                    owner, receiver, method, args, index, param, before, None,
                )?
            {
                return Ok(None);
            }
            typed?
        }))
    }

    /// javac's `generateReturnConstraints` rejects the enclosing call when the nested call's
    /// result class cannot convert, before the nested call reports its own failure in
    /// recovery, where its uninferred variables are `Object`.
    #[allow(clippy::too_many_arguments)]
    fn reject_by_nested_result(
        &mut self,
        owner: &'a Class,
        receiver: ReceiverType,
        methods: &[Candidate<'a>],
        method: &Candidate<'a>,
        args: &[Expr],
        index: usize,
        before: usize,
        offset: Option<usize>,
        check: ArgumentCheck,
    ) -> Result<bool> {
        let Expr::Call(nested_receiver, name, inner, None, _) = &args[index] else {
            return Ok(false);
        };
        let Some(to) = method.params.get(index).and_then(Type::class_name) else {
            return Ok(false);
        };
        if self.diagnostics.is_none() || self.diagnostic_count() <= before {
            return Ok(false);
        }
        let Some(nested) = self.argument_methods(nested_receiver.as_deref(), name, inner)? else {
            return Ok(false);
        };
        let [nested] = &nested[..] else {
            return Ok(false);
        };
        if nested.flags & crate::syntax::STATIC == 0 {
            return Ok(false);
        }
        let Some(recovered) = infer::recovered_result(self, nested, None) else {
            return Ok(false);
        };
        if recovered
            .class_name()
            .is_none_or(|from| self.classes.is_subtype(&from, &to).unwrap_or(true))
        {
            return Ok(false);
        }
        // Only an applicable nested call is typed before its own check fails.
        let phases = [
            infer::Phase::Strict,
            infer::Phase::Loose,
            infer::Phase::Varargs,
        ];
        let receiver_type = receiver.ty();
        let applicable =
            |ctx: &Self, phase| infer::applicable(ctx, method, receiver_type, args, phase);
        if phases
            .iter()
            .any(|&phase| applicable(self, phase) != Some(false))
            || !phases
                .iter()
                .any(|&phase| infer::applicable(self, nested, None, inner, phase) == Some(true))
        {
            return Ok(false);
        }
        let mut known = vec![];
        for (i, arg) in args.iter().enumerate() {
            let ty = if i == index {
                Some(recovered.clone())
            } else {
                self.evidence(arg)
            };
            let Some(ty) = ty else {
                return Ok(false);
            };
            known.push(ty);
        }
        let end = self.diagnostic_count();
        let errors = ArgumentErrors::default();
        if !self.report_inapplicable(
            owner,
            receiver,
            check.rejected(methods),
            args,
            Some((&known, &errors)),
            offset,
        )? {
            return Ok(false);
        }
        if let Some(diagnostics) = self.diagnostics.as_deref_mut() {
            let added = diagnostics.len() - end;
            diagnostics[before..].rotate_right(added);
        }
        Ok(true)
    }

    pub(super) fn reject_cyclic_arguments(
        &self,
        methods: &mut [Candidate<'a>],
        receiver: Option<&Type>,
        args: &[Expr],
    ) -> usize {
        if !args.iter().any(|arg| {
            matches!(arg, Expr::Conditional(..) | Expr::Switch(_))
                && infer::has_implicit_call_result(arg)
        }) {
            return 0;
        }
        for method in methods
            .iter_mut()
            .filter(|m| m.generic() && !m.fixed_parameters)
        {
            method.capture_mismatch =
                infer::cyclic_argument_mismatch(self, method, receiver, args).map(Box::new);
        }
        methods
            .iter()
            .filter(|m| m.capture_mismatch.is_some())
            .count()
    }

    pub(super) fn select<'m>(
        &mut self,
        owner: &'a Class,
        receiver: ReceiverType,
        methods: &'m mut [Candidate<'a>],
        args: &[Expr],
        context: CallContext,
        offset: Option<usize>,
        check: ArgumentCheck,
    ) -> Result<Option<SelectedCall<'m, 'a>>> {
        let original = match check {
            ArgumentCheck::Invocation { originals: Some(source), .. } => source,
            _ => args,
        };
        self.missing_class_in_call(owner, methods, original)?;
        let whole = self.classes.missing_supertype.get();
        if let [method] = &*methods
            && (self.branch_call_errors.is_some() || self.diagnostics.is_some()
                || self.pool.emitting && !self.probing_types)
            && let Some(at) = offset
            && self.report_array_conflict(owner, receiver, method, original, at)?
        {
            return Ok(None);
        }
        if let [method] = &*methods
            && self.report_callback_bounds_failure(method, receiver.ty(), original, context)?
        {
            return Ok(None);
        }
        if self.pool.emitting && !self.probing_types
            && matches!(original, [Expr::Call(..)])
            && self.fixed_input_branch(owner, receiver, methods, original)?
        {
            return Ok(None);
        }
        if self.pool.emitting && !self.probing_types
            && let [arg @ Expr::Call(_, _, inner, None, Some(_))] = original
            && matches!(inner.as_slice(), [Expr::Call(_, _, args, None, _)] if matches!(args.as_slice(), [Expr::Call(..) | Expr::Null, _, Expr::Lambda(_)]))
            && self.report_identity_argument(owner, receiver, methods, arg, offset)?
        {
            return Ok(None);
        }
        if self.pool.emitting && !self.probing_types
            && self.report_linked_argument(owner, receiver, methods, original, diagnostics::LinkedCheck::Input)?
        {
            return Ok(None);
        }
        if self.pool.emitting && !self.probing_types
            && let [method] = &*methods
            && (self.report_chain_target_failure(owner, receiver, method, original, context, offset)?
                || self.report_supplier_failure(owner, receiver, method, original, offset)?)
        {
            return Ok(None);
        }
        // An unresolved parameter can fall through to the signature
        // mismatch in expect. Keep any earlier, more specific diagnostic.
        let before = self.diagnostic_count();
        let plain = self.classes.plain_attr.borrow().len();
        let previous = self.generic_overload;
        // An unbounded fallback beside a fixed overload imposes no additional
        // constraint on this branch when its result is independent.
        self.generic_overload = self.has_generic_overload(methods)
            && !(methods.len() == 2 && self.generic_branch_target(methods, args)
                .is_some_and(|(_, bound)| infer::is_object(&bound)));
        // A further enclosing generic invocation introduces its own
        // bounds. Forward the target only at the direct callback site.
        let callback = self.factory_callback_site;
        if self.generic_overload && !previous && !self.generic_arguments && !self.top_level_call()
            && let [Expr::Call(_, _, inner, None, Some(site))] = args
            && matches!(inner.as_slice(), [Expr::Call(..), Expr::Call(..), Expr::Lambda(_)])
            && infer::array_identity_pair(self, receiver.ty(), methods, args)
        {
            self.factory_callback_site = Some(site.arguments);
        }
        let free_callback = self.free_callback_site;
        self.record_free_callback(receiver.ty(), methods, args);
        self.record_factory_callback(methods, args);
        let selected = self.select_at(owner, receiver, methods, args, context, offset, check);
        self.free_callback_site = free_callback;
        self.factory_callback_site = callback;
        self.generic_overload = previous;
        if selected.as_ref().is_err_and(|error| {
            expected_signature(error).is_some_and(|ty| ty.starts_with('T') && crate::signature::names_variable(ty))
        }) && self.pool.emitting && !self.probing_types && self.diagnostic_count() == before
            && (self.diagnostics.is_some() || self.classes.plain_failure.borrow().is_none())
        {
            let reported = self.diagnostics.is_none() && self.classes.plain_attr.borrow().len() > plain;
            if self.argument_selector.is_none()
                && let [method] = &*methods
                && let CallContext::Target(target) = context
                && let Some(paren) = self.call_parens.last().copied().flatten()
                && let Some(Err(conflict)) = infer::linked_callback_target(self, method, receiver.ty(), args, target)
            {
                if self.diagnostics.is_some() {
                    self.case_error(paren, BodyError::Inference(conflict.raw(self.classes, target), String::new()))?;
                } else if !reported {
                    let message = conflict.plain(self.classes, target, method.owner, self.lambda_site.is_some());
                    self.classes.plain_inferred_error(paren, message);
                }
                return Ok(None);
            }
            let check = diagnostics::LinkedCheck::Result { reported };
            if self.report_linked_argument(owner, receiver, methods, original, check)? {
                return Ok(None);
            }
        }
        // The search came upon a class with a missing supertype.
        if !whole && self.classes.missing_supertype.get() {
            self.missing_class_in_call(owner, methods, original)?;
        }
        let selected = selected?;
        Ok(selected.map(|call| call.attach(methods)))
    }

    fn report_callback_bounds_failure(
        &mut self,
        method: &Candidate<'a>,
        receiver: Option<&Type>,
        args: &[Expr],
        context: CallContext,
    ) -> Result<bool> {
        if !self.pool.emitting || self.probing_types || !method.generic() {
            return Ok(false);
        }
        let Some(paren) = self.call_parens.last().copied().flatten() else { return Ok(false) };
        // A varargs declaration can apply in fixed arity before deferred
        // lambda results are checked (JLS 15.12.2.2, 18.5.2.2). A failure at
        // that point does not make the expanded invocation available.
        let fixed = method.flags & VARARGS != 0
            && args.len() == method.method.params.len()
            && args.split_last().is_some_and(|(last, prefix)| {
                self.has_nested_callback(last)
                    && !prefix.iter().any(|arg| infer::poly(arg) || self.has_nested_callback(arg))
            });
        let check = if fixed {
            infer::CallbackCheck::FixedArity
        } else if args.iter().any(|arg| self.has_nested_callback(arg)) {
            match context {
                CallContext::Target(t) if infer::is_object(t) => infer::CallbackCheck::StandaloneResult,
                CallContext::LocalInitializer | CallContext::Discard => infer::CallbackCheck::StandaloneResult,
                _ => infer::CallbackCheck::NestedResult,
            }
        } else {
            return Ok(false);
        };
        if let Some((reason, plain)) = infer::callback_failure(self, method, receiver, args, check) {
            // javac reports the errors in the arguments, such as in their lambda bodies, first.
            let before = self.classes.plain_attr.borrow().len();
            self.diagnose_argument_expressions(args, false);
            let raw = || format!("compiler.err.prob.found.req: {reason}");
            if let Some(plain) = plain {
                let message = crate::messages::text("compiler.err.prob.found.req", &[&plain]);
                let order = self.classes.plain_attr.borrow()[before..].iter().map(|(o, ..)| *o).fold(paren, usize::max);
                let message = self.classes.diagnostic_message(message, raw);
                self.classes.plain_attr.borrow_mut().push((order, Some(paren), message));
            } else {
                self.case_error(paren, BodyError::Invocation(raw()))?;
            }
            return Ok(true);
        }
        Ok(false)
    }

    /// A nested call fits the array parameter of a variable-arity method while its callbacks are
    /// deferred, which settles on fixed arity before their results are known (JLS 15.12.2.2).
    fn fixed_arity_mismatch(
        &self, methods: &mut [Candidate<'a>], receiver: Option<&Type>, args: &[Expr], actual: &[Type],
    ) -> Option<usize> {
        let (arg, ty) = (args.last()?, actual.last()?);
        if !matches!(arg, Expr::Call(..)) || !infer::poly_argument(self, arg) || !self.has_nested_callback(arg) {
            return None;
        }
        let candidate = |m: &Candidate<'a>| !m.generic() && m.flags & VARARGS != 0 && m.params.len() == args.len();
        if !methods.iter().any(candidate) {
            return None;
        }
        let selected = [infer::Phase::Strict, infer::Phase::Loose].into_iter().find_map(|phase| {
            let applicable: Vec<_> = (0..methods.len())
                .filter(|&i| infer::applicable(self, &methods[i], receiver, args, phase) == Some(true))
                .collect();
            (!applicable.is_empty()).then_some(applicable)
        })?;
        let [index] = selected[..] else { return None };
        let method = &mut methods[index];
        let formal = method.params.last()?;
        if !candidate(method) || self.convertible(ty, formal, true).unwrap_or(true) {
            return None;
        }
        method.driver_inapplicable = Some(infer::late_mismatch(self, arg, ty, formal)?);
        Some(index)
    }

    pub(super) fn record_factory_callback(&mut self, methods: &[Candidate<'_>], args: &[Expr]) {
        // With an Object fallback, selection can leave the callback's
        // return type open. A single fixed parameter instead constrains
        // it immediately. Only an unbounded identity preserves that choice.
        if let [input] = args
            && methods.len() == 2
            && methods.iter().all(|m| !m.generic() && m.flags & VARARGS == 0
                && matches!(m.params.as_slice(), [t] if t.reference()))
            && methods.iter().any(|m| infer::is_object(&m.params[0]))
            && let Some(arg @ Expr::Call(_, _, inner, None, Some(site))) = infer::unscoped_callback_argument(input)
        {
            match inner.as_slice() {
                [Expr::Call(..), Expr::Call(..), Expr::Lambda(_)] =>
                    self.factory_callback_site = Some(site.arguments),
                [Expr::Call(_, _, nested, None, Some(call))]
                    if matches!(input, Expr::Call(..))
                        && matches!(nested.as_slice(), [Expr::Call(..), Expr::Call(..), Expr::Lambda(_)])
                        && infer::identity_method(self, arg) =>
                    self.factory_callback_site = Some(call.arguments),
                _ => {}
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn select_at(
        &mut self,
        owner: &'a Class,
        receiver: ReceiverType,
        methods: &mut [Candidate<'a>],
        args: &[Expr],
        context: CallContext,
        offset: Option<usize>,
        check: ArgumentCheck,
    ) -> Result<Option<SelectedAt>> {
        let methods = if methods.last().is_some_and(|m| m.capture_mismatch.is_some()) {
            let applicable = methods.partition_point(|m| m.capture_mismatch.is_none());
            &mut methods[..applicable]
        } else {
            methods
        };
        // A fallback T[] relay(T[]) must not forward its target past
        // an overload that can impose a stricter component bound.
        if methods.len() > 1 && args.len() == 1 {
            for m in methods.iter_mut() {
                if m.flags & VARARGS == 0 && matches!(m.ret, Type::Array(..)) {
                    m.competing_overload = true;
                }
            }
        }
        // Include inherited and imported candidates. Expansion must not
        // displace a fixed-arity method that failed inference.
        if methods.len() > 1 && args.len() >= 3
            && methods.iter().any(|m| matches!(m.ret, Type::Array(..)))
        {
            // Varargs can compete in the fixed phase if the last argument
            // can be passed as an array, including the null literal.
            let array_possible = methods.iter().any(|m| m.flags & VARARGS != 0 && m.params.len() == args.len())
                && args.last().is_some_and(|arg| match arg {
                    Expr::Int(_) | Expr::Long(_) | Expr::Float(_) | Expr::Double(_)
                    | Expr::Char(_) | Expr::Boolean(_) | Expr::String(_) => false,
                    _ => self.known_expression_type(arg).ok().flatten()
                        .is_none_or(|ty| matches!(ty.erased(), Type::Array(..) | Type::Null)),
                });
            let fixed = methods.iter().filter(|m| m.params.len() == args.len()
                && (m.flags & VARARGS == 0 || array_possible)).count();
            let variable = methods.iter().filter(|m| m.flags & VARARGS != 0 && m.params.len() <= args.len() + 1).count();
            for m in methods.iter_mut() {
                m.competing_overload = if m.flags & VARARGS == 0 {
                    fixed > 1
                } else {
                    variable > 1 || fixed > usize::from(array_possible && m.params.len() == args.len())
                };
            }
        }
        let receiver_type = receiver.ty();
        if methods.len() > 1
            && let Some((index, applicable, ambiguous)) =
                self.applicable_overload(receiver_type, methods, args)?
            && (ambiguous.is_none() || !matches!(context, CallContext::ResourceClose))
        {
            if ambiguous.is_none()
                && self.report_callback_bounds_failure(&methods[index], receiver_type, args, context)?
            {
                return Ok(None);
            }
            if let ControlFlow::Break(selected) = self.select_preselected_overload(
                owner, receiver, methods, args, context, offset, check, index, applicable,
                ambiguous,
            )? {
                return Ok(selected);
            }
        }
        if methods.len() > 1
            && args.iter().enumerate().any(|(i, arg)| {
                let nested = !specificity::all_results(arg, &mut |part| match part {
                    Expr::Call(_, _, inputs, None, _) => {
                        !inputs.iter().any(infer::has_implicit_call_result)
                    }
                    _ => true,
                });
                nested
                    && methods
                        .iter()
                        .any(|m| !m.fixed_parameters && m.inferred_parameter(i))
                    && self.evidence(arg).is_some_and(|t| t.contains_capture())
            })
        {
            if let ControlFlow::Break(selected) = self.select_captured_overload(
                owner,
                receiver,
                methods,
                args,
                context,
                offset,
                check,
                receiver_type,
            )? {
                return Ok(selected);
            }
        }
        let outer = self.code.take();
        let first = self.diagnostic_count();
        let (evaluated, functional_unchecked) = self.track_unchecked(|ctx| {
            ctx.argument_code(owner, receiver, methods, args, context, offset, check)
        });
        self.code = outer;
        let EvaluatedArguments {
            mut actual,
            mut code,
            mut errors,
            mut captured,
        } = match evaluated {
            Ok(Some(values)) => values,
            Ok(None) => return Ok(None),
            Err(error) => {
                if self.report_inapplicable(
                    owner,
                    receiver,
                    check.rejected(methods),
                    args,
                    None,
                    offset,
                )? {
                    return Ok(None);
                }
                // A recursive lambda result may leave the nested call without
                // a target. Report the failed bound at the enclosing invocation
                // before returning the argument's conversion error.
                let reported = self.classes.plain_failure.borrow().is_some();
                if let [method] = &*methods
                    && self.pool.emitting
                    && !self.probing_types
                    && self.diagnostic_count() == first
                    && !reported
                    && let Some(paren) = self.call_parens.last().copied().flatten()
                    && let Some((reason, plain)) =
                        infer::unsolvable_callbacks(self, method, receiver_type, args)
                {
                    let raw = || format!("compiler.err.prob.found.req: {reason}");
                    if let Some(plain) = plain {
                        let message = crate::messages::text("compiler.err.prob.found.req", &[&plain]);
                        self.classes.plain_inferred_error(paren, message);
                    } else {
                        self.case_error(paren, BodyError::Invocation(raw()))?;
                    }
                    return Ok(None);
                }
                return Err(error);
            }
        };
        if let ControlFlow::Break(selected) = self.report_returned_failures(
            owner,
            receiver,
            methods,
            args,
            offset,
            receiver_type,
            &actual,
            &errors,
        )? {
            return Ok(selected);
        }
        if let ControlFlow::Break(selected) = self.report_deferred_body_errors(
            owner,
            receiver,
            methods,
            args,
            offset,
            check,
            receiver_type,
            &actual,
            &mut errors,
            first,
        )? {
            return Ok(selected);
        }
        let functional_unchecked = functional_unchecked
            || matches!(methods, [m] if m.generic() && !m.fixed_parameters
                && infer::unchecked_callback_result(self, m, receiver_type, args, &actual, 0));
        // An unchecked branch may already have the parameter type here.
        // Infer the varargs array without a target, as for the erased result.
        let unchecked = functional_unchecked
            || matches!(check, ArgumentCheck::Invocation { unchecked: true, .. });
        let inference_context = if unchecked
            && matches!(methods, [m] if m.flags & VARARGS != 0 && m.generic())
        {
            CallContext::Standalone(offset)
        } else {
            context
        };
        if let Some((reason, plain)) = self.prepare_candidates(
            owner,
            methods,
            args,
            inference_context,
            offset,
            check,
            receiver_type,
            &actual,
            &captured,
            unchecked,
        )? && let Some(paren) = self.call_parens.last().copied().flatten()
            && self.diagnostic_count() == first
            && self.classes.plain_failure.borrow().is_none()
        {
            let raw = || format!("compiler.err.prob.found.req: {reason}");
            if let Some(message) = plain {
                self.classes.plain_inferred_error(paren, message);
            } else {
                self.case_error(paren, BodyError::Invocation(raw()))?;
            }
            return Ok(None);
        }
        // An unchecked callback result erases the return type, so assignment
        // conversion cannot report an earlier target constraint conflict.
        if functional_unchecked
            && let CallContext::Target(target) = context
            && let [method] = methods
            && method.generic() && !method.fixed_parameters
            && let Some(reason) =
                infer::early_callback_conflict(self, method, receiver_type, args, target)
        {
            method.forced_target_error = true;
            method.target_error = Some(reason);
        }
        for (i, arg) in args.iter().enumerate() {
            if !infer::poly_argument(self, arg) || !self.has_nested_callback(arg) {
                continue;
            }
            for method in methods.iter_mut().filter(|m| !m.generic() && m.driver_inapplicable.is_none()) {
                // A diamond infers a type parameter of its class from the erased type.
                if matches!(receiver, ReceiverType::Diamond(_))
                    && method.variable_erasure(i).is_some_and(|bound| infer::selected_fits(self, arg, &bound))
                {
                    continue;
                }
                let Some(formal) = method.params.get(i).or(method.params.last()) else { continue };
                // The parameters of a diamond are instantiated from the erased types.
                let raw = !matches!(receiver, ReceiverType::Diamond(_)) && matches!(arg, Expr::Call(..))
                    && infer::mentions_raw(self, &actual[i])
                    && method.functional_parameter(i).is_some_and(|t| self.convertible(&actual[i], t, true).unwrap_or(false));
                if let Some(reason) = infer::selection_mismatch(self, arg, formal, raw)
                    && [infer::Phase::Strict, infer::Phase::Loose, infer::Phase::Varargs].into_iter()
                        .all(|phase| infer::applicable(self, method, receiver_type, args, phase) == Some(false))
                {
                    method.driver_inapplicable = Some(reason);
                }
            }
        }
        if self.pool.emitting && !self.probing_types
            && let Some(index) = self.fixed_arity_mismatch(methods, receiver_type, args, &actual)
        {
            let rejected = RejectedCandidates::Selected(&methods[index]);
            let site = self.call_parens.last().copied().flatten().or(offset);
            if self.report_inapplicable(owner, receiver, rejected, args, Some((&actual, &errors)), site)? {
                return Ok(None);
            }
        }
        // Like javac's error type, an argument that already produced an error fits any parameter.
        let erroneous: Vec<bool> = args
            .iter()
            .zip(&actual)
            .map(|(arg, ty)| erroneous_value(arg, ty))
            .collect();
        let mut driver_rejected = vec![false; methods.len()];
        if let ControlFlow::Break(selected) = self.select_in_phases(
            owner,
            receiver,
            methods,
            args,
            context,
            offset,
            check,
            receiver_type,
            first,
            functional_unchecked,
            &erroneous,
            &mut driver_rejected,
            &mut actual,
            &mut code,
            &mut errors,
            &mut captured,
        )? {
            return Ok(selected);
        }
        for (method, rejected) in methods.iter_mut().zip(driver_rejected) {
            if !rejected {
                method.driver_inapplicable = None;
            }
        }
        self.report_no_selection(
            owner,
            receiver,
            methods,
            args,
            context,
            offset,
            check,
            receiver_type,
            first,
            &actual,
            &errors,
        )
    }

    /// `select_at` step 7: no phase chose a candidate; reports why, or fails when nothing explains it.
    fn report_no_selection(
        &mut self,
        owner: &'a Class,
        receiver: ReceiverType,
        methods: &[Candidate<'a>],
        args: &[Expr],
        context: CallContext,
        offset: Option<usize>,
        check: ArgumentCheck,
        receiver_type: Option<&Type>,
        first: usize,
        actual: &[Type],
        errors: &ArgumentErrors,
    ) -> Result<Option<SelectedAt>> {
        if errors.failed_value && actual.contains(&Type::Void) {
            for (i, (ty, arg)) in actual.iter().zip(args).enumerate() {
                // A call javac fails to resolve has an erroneous type, not void.
                if *ty == Type::Void
                    && !errors.failed_arguments.contains(&i)
                    && let Expr::Call(_, _, _, _, Some(site)) = arg
                {
                    self.ordered_attribution_error(
                        offset.unwrap_or(site.arguments),
                        site.arguments,
                        BodyError::VoidNotAllowed,
                    );
                }
            }
            if let Some(diagnostics) = self.diagnostics.as_deref_mut() {
                errors.finish(diagnostics, ArgumentOrder::Source);
            }
            return Ok(None);
        }
        if let [method] = &*methods
            && self.report_inferred_argument_error(method, receiver_type, args, context, first)?
        {
            return Ok(None);
        }
        if errors.erroneous {
            // javac skips resolving a call with an erroneous argument and attributes the deferred
            // arguments afterwards.
            if let Some(diagnostics) = self.diagnostics.as_deref_mut() {
                errors.finish(diagnostics, ArgumentOrder::Source);
            }
            return Ok(None);
        }
        if let [method] = &*methods
            && let Some(paren) = self.call_parens.last().copied().flatten()
            && (self.diagnostics.is_some() || self.pool.emitting && !self.probing_types)
            && let Some((reason, plain)) = infer::check_phase_mismatch(
                self,
                method,
                receiver_type,
                args,
                actual,
                match context {
                    CallContext::Target(t) => Some(t),
                    _ => None,
                },
            )
            .or_else(|| {
                self.diagnostics.as_ref()?;
                infer::unsolvable_callbacks(self, method, receiver_type, args).map(|(raw, _)| (raw, None))
            })
        {
            let raw = || format!("compiler.err.prob.found.req: {reason}");
            if let Some(message) = plain {
                self.classes.plain_inferred_error(paren, message);
            } else {
                self.case_error(paren, BodyError::Invocation(raw()))?;
            }
            return Ok(None);
        }
        if self.report_inapplicable(
            owner,
            receiver,
            check.rejected(methods),
            args,
            Some((actual, errors)),
            offset,
        )? {
            return Ok(None);
        }
        // A nested call with an unresolved callback can fail before
        // report_inapplicable has a plain diagnostic. Preserve the failure
        // rather than falling back to a less specific overload.
        if let [method] = methods
            && self.pool.emitting && !self.probing_types && self.diagnostics.is_none()
            && !method.fixed_parameters && method.generic()
            && matches!(context, CallContext::Target(_))
            && self.argument_selector.is_some()
            && let Some((Expr::Lambda(lambda), prefix)) = args.split_last()
            && !lambda.params.is_empty() && lambda.explicit_types.is_empty()
            && !prefix.iter().any(|arg| infer::poly(arg))
            && let Some((ty, inputs)) = actual.split_last()
            && !ty.direct_arguments().is_empty()
            && ty.direct_arguments().iter().all(Type::unbounded_wildcard)
            && inputs.iter().any(|ty| matches!(ty, Type::Variable(n, _) if n.starts_with(crate::syntax::FRESH_VARIABLE)))
            && let Some(paren) = self.call_parens.last().copied().flatten()
            && let Some(message) = infer::unresolved_lambda_error(self, method, receiver_type, args)
        {
            self.plain_call_error(paren, message, "compiler.err.prob.found.req")?;
            return Ok(None);
        }
        // A lifted failure of a returned call already rejected the invocation.
        if self.diagnostics.is_some() && self.diagnostic_count() > first {
            return Ok(None);
        }
        if methods.len() == 1 {
            for (expected, got) in methods[0].params.iter().zip(actual) {
                expect(self.classes, got, expected)?;
            }
        }
        Err(format!(
            "no applicable overload of '{}.{}' for {actual:?}",
            owner.name, methods[0].name
        ))
    }

    /// `select_at` step 6: the phases of JLS 15.12.2.2–.4, strict, loose and variable arity, each choosing
    /// the most specific applicable candidate.
    fn select_in_phases(
        &mut self,
        owner: &'a Class,
        receiver: ReceiverType,
        methods: &mut [Candidate<'a>],
        args: &[Expr],
        context: CallContext,
        offset: Option<usize>,
        check: ArgumentCheck,
        receiver_type: Option<&Type>,
        first: usize,
        functional_unchecked: bool,
        erroneous: &[bool],
        driver_rejected: &mut [bool],
        actual: &mut Vec<Type>,
        code: &mut Vec<ArgumentCode>,
        errors: &mut ArgumentErrors,
        captured: &mut Vec<infer::CapturedCall>,
    ) -> Result<ControlFlow<Option<SelectedAt>>> {
        for (loose, expand) in [(false, false), (true, false), (true, true)] {
            let mut applicable = vec![];
            for (candidate, method) in methods.iter().enumerate() {
                let Some(params) = method.parameters_for(actual.len(), expand)? else {
                    continue;
                };
                if method.driver_inapplicable.is_some() {
                    driver_rejected[candidate] = true;
                    continue;
                }
                let checked: Vec<Type> = actual
                    .iter()
                    .zip(params.iter())
                    .zip(erroneous)
                    .map(|((ty, param), &erroneous)| if erroneous { param } else { ty }.clone())
                    .collect();
                if !self.compatible(&checked, &params, loose)?
                    || errors.functional_arguments.iter().any(|&i| {
                        params[i] != actual[i]
                            && !self.classes.erroneous_type(&params[i]).unwrap_or(false)
                            && self.functional_descriptor(&params[i], None).is_err()
                    })
                {
                    continue;
                }
                if errors.reference_bound_checks.contains(&candidate)
                    || method.generic()
                        && !method.fixed_parameters
                        && args.iter().enumerate().any(|(i, arg)| {
                            matches!(arg, Expr::MethodReference(..))
                                && method.inferred_parameter(i)
                                && method.params.get(i).is_some_and(|t| {
                                    t.direct_arguments()
                                        .iter()
                                        .any(|a| a.direct_wildcard().is_some())
                                })
                        })
                {
                    let inputs = args
                        .iter()
                        .zip(actual.as_slice())
                        .map(|(expr, ty)| (Some(expr), Some(ty)));
                    if infer::functional_bound_error(self, method, receiver_type, expand, inputs)
                        .is_some_and(|(deferred, _)| !deferred)
                    {
                        continue;
                    }
                }
                applicable.push((method, params));
            }
            if applicable.is_empty() {
                continue;
            }
            let mut ambiguous = false;
            let selected_index = if applicable.len() == 1 {
                0
            } else {
                let maximal = maximally_specific(&applicable, |a, b| {
                    self.at_least_as_specific(a.0, &a.1, b.0, &b.1, receiver_type, expand, None)
                })?;
                let maximal =
                    self.override_equivalent_choice(&applicable, maximal, receiver_type)?;
                // javac reports no resolution error for erroneous argument types.
                if let [.., previous, last] = maximal.as_slice()
                    && !errors.failed_value
                    && !args
                        .iter()
                        .zip(actual.as_slice())
                        .any(|(arg, ty)| erroneous_value(arg, ty) || self.erroneous_argument(arg))
                {
                    ambiguous = true;
                    self.ambiguous_call(
                        offset,
                        applicable[*previous].0,
                        applicable[*last].0,
                        AmbiguousCall::Invocation,
                    )?;
                    if matches!(context, CallContext::ResourceClose) {
                        if applicable[*previous].0.owner.name == applicable[*last].0.owner.name {
                            *previous
                        } else {
                            *last
                        }
                    } else {
                        maximal[0]
                    }
                } else {
                    maximal[0]
                }
            };
            if !ambiguous
                && let Some(notes) = &self.classes.resolution_notes
                && let Some(offset) = offset
            {
                let site = offset;
                let inputs = match check {
                    ArgumentCheck::Invocation {
                        originals,
                        explicit,
                        ..
                    } if !self.probing_types && self.trace_resolution => {
                        Some((originals.unwrap_or(args), explicit))
                    }
                    ArgumentCheck::TraceSuper => Some((args, None)),
                    _ => None,
                };
                if let Some((args, explicit)) = inputs {
                    let phase = if expand {
                        "VARARITY"
                    } else if loose {
                        "BOX"
                    } else {
                        "BASIC"
                    };
                    let implicit_super = matches!(check, ArgumentCheck::Invocation { .. })
                        && matches!(receiver, ReceiverType::Lexical(_))
                        && applicable[selected_index].0.name == "<init>"
                        && self.method.name == "<init>"
                        && !self
                            .method
                            .body
                            .first()
                            .is_some_and(|s| matches!(s.kind, Stmt::This(_) | Stmt::Super(..)));
                    let offset = self
                        .method
                        .source_span
                        .as_deref()
                        .filter(|_| implicit_super)
                        .map_or(offset, |s| s.body);
                    let invocation = resolution::Invocation {
                        owner,
                        offset,
                        receiver,
                        args,
                        actual: actual.as_slice(),
                        explicit,
                        phase,
                    };
                    match self.preselected_overloads.take() {
                        Some((preselected, listed, chosen)) if preselected == Some(site) => {
                            let listed = listed
                                .iter()
                                .map(|m| {
                                    let params = m
                                        .parameters_for(args.len(), expand)?
                                        .unwrap_or(std::borrow::Cow::Borrowed(&m.params[..]));
                                    Ok((m, params))
                                })
                                .collect::<Result<Vec<_>>>()?;
                            notes.selected(self, invocation, &listed, chosen);
                        }
                        _ => notes.selected(self, invocation, &applicable, selected_index),
                    }
                }
            }
            let (selected, params) = &applicable[selected_index];
            if let Some(index) = errors.invalid_raw_target {
                if errors.invalid_value() {
                    return Ok(ControlFlow::Break(None));
                }
                if self.pool.emitting
                    && let Some(pos) = offset
                {
                    selected.report_raw_call(self.classes, pos);
                }
                let site = self.call_parens.last().copied().flatten().or(offset);
                if self.report_inapplicable(
                    owner,
                    receiver,
                    RejectedCandidates::Selected(selected),
                    args,
                    Some((actual.as_slice(), &errors)),
                    site,
                )? {
                    return Ok(ControlFlow::Break(None));
                }
                return Err(self.invalid_ground(&actual[index]));
            }
            let mut unchecked = matches!(
                check,
                ArgumentCheck::Invocation {
                    unchecked: true,
                    ..
                }
            ) || functional_unchecked;
            if !selected.raw_receiver {
                for (from, to) in actual.iter().zip(params.iter()) {
                    if types::unchecked_warning(self.classes, from, to)? {
                        unchecked = true;
                        break;
                    }
                }
            }
            let unchecked = (unchecked || selected.unchecked_inference).then(|| {
                if !unchecked || selected.fixed_parameters || !selected.generic() {
                    return (
                        selected.result.erased(),
                        selected
                            .inferred_exceptions
                            .as_ref()
                            .map(|types| types.iter().map(Type::erased).collect()),
                    );
                }
                infer::from_arguments(
                    self.classes,
                    selected.owner,
                    receiver_type,
                    selected,
                    actual.as_slice(),
                    CallContext::Standalone(offset),
                )
                .map_or((selected.ret.erased(), None), |call| {
                    (call.result.erased(), call.exceptions)
                })
            });
            let recovered_actual = (self.classes.compiler_level >= 25
                && erroneous.iter().any(|&e| e))
            .then(|| {
                args.iter()
                    .zip(actual.as_slice())
                    .zip(erroneous)
                    .map(|((arg, ty), &bad)| {
                        if !bad {
                            return Some(ty.clone());
                        }
                        match arg {
                            Expr::Name(name, _) | Expr::ScopedName(name, ..) => {
                                Some(Type::Object(name.clone().into()))
                            }
                            _ => None,
                        }
                    })
                    .collect::<Option<Vec<_>>>()
            })
            .flatten();
            for (i, (param, &erroneous)) in params.iter().zip(erroneous).enumerate() {
                if erroneous {
                    let outer = std::mem::take(&mut self.code);
                    self.code.default_value(param);
                    code[i] = ArgumentCode {
                        code: std::mem::replace(&mut self.code, outer),
                        start: None,
                        read: None,
                        erased_read: None,
                    };
                    actual[i] = param.clone();
                }
            }
            if let Some(&Some(paren)) = self.call_parens.last() {
                match &selected.target_error {
                    Some(reason) => {
                        // A saved branch value no longer contains the nested calls
                        // that contributed bounds to the invocation.
                        let source = match check {
                            ArgumentCheck::Invocation { originals: Some(source), .. } => source,
                            _ => args,
                        };
                        if selected.forced_target_error
                            && !self.probing_types
                            && self.pool.emitting
                            && self.diagnostics.is_none()
                            && let CallContext::Target(target) = context
                            && let Some((message, lifted)) =
                                infer::plain_target_failure(self, selected, receiver_type, source, target)
                        {
                            let outer = if lifted { Some(paren) } else { self.argument_selector };
                            let position = if offset.is_some() && offset == self.argument_call
                                && let Some(outer) = outer
                            {
                                self.classes.compressed_diagnostics.set(true);
                                outer
                            } else {
                                paren
                            };
                            self.classes.plain_inferred_error(position, message);
                            return Ok(ControlFlow::Break(None));
                        }
                        if self.report_inferred_argument_error(
                            selected,
                            receiver_type,
                            args,
                            context,
                            first,
                        )? {
                            return Ok(ControlFlow::Break(None));
                        }
                        let joint = match context {
                            CallContext::Target(target)
                                if !self.probing_types && self.diagnostics.is_some() =>
                            {
                                infer::nested_target_error(
                                    self,
                                    selected,
                                    receiver_type,
                                    source,
                                    target,
                                    infer::InvocationPhase::Selected { expanded: expand },
                                )
                            }
                            _ => None,
                        };
                        let error = joint.unwrap_or_else(|| {
                            let suffix = if self.classes.where_clauses.get() {
                                use crate::diagnostics::where_clauses::{
                                    Declaration, WhereClauses,
                                };
                                let mut clauses = WhereClauses::default();
                                clauses.formals(
                                    self.classes,
                                    Declaration(selected.owner, Some(selected.method)),
                                );
                                clauses.render(self.classes)
                            } else {
                                String::new()
                            };
                            (reason.clone(), suffix)
                        });
                        // The captured result fits a fixed target only because `? super Object`
                        // leaves no capture.
                        let collapsed = !functional_unchecked && !selected.unchecked_inference
                            && !self.inferred_argument && !self.inferred_lambda
                            && matches!(context, CallContext::Target(target) if !target.is_error() && self.convertible(
                                &types::capture_at(self.classes, selected.result.clone(), CaptureSite::None), target, false,
                            )?);
                        if selected.forced_target_error || collapsed {
                            self.forced_target_errors.insert(paren);
                        } else {
                            self.forced_target_errors.remove(&paren);
                        }
                        self.target_errors.insert(paren, error)
                    }
                    None => {
                        self.forced_target_errors.remove(&paren);
                        self.target_errors.remove(&paren)
                    }
                };
            }
            let method = methods
                .iter()
                .position(|m| std::ptr::eq(m, *selected))
                .ok_or("selected method outside the candidates")?;
            // javac reports the deferred arguments when it checks them against the selected method.
            if let Some(diagnostics) = self.diagnostics.as_deref_mut() {
                errors.finish(diagnostics, ArgumentOrder::Source);
                let mut end = diagnostics.len();
                for range in errors.deferred.iter_mut().rev() {
                    let len = range.len();
                    *range = end - len..end;
                    end -= len;
                }
            }
            return Ok(ControlFlow::Break(Some(SelectedAt {
                captured: std::mem::take(captured),
                recovered_actual,
                method,
                unchecked,
                actual: std::mem::take(actual),
                code: std::mem::take(code),
                errors: std::mem::take(errors),
                expand,
            })));
        }
        Ok(ControlFlow::Continue(()))
    }

    /// `select_at` step 5: instantiates each candidate against the typed arguments: diamonds, inference
    /// targets and target errors.
    fn prepare_candidates(
        &mut self,
        owner: &'a Class,
        methods: &mut [Candidate<'a>],
        args: &[Expr],
        context: CallContext,
        offset: Option<usize>,
        check: ArgumentCheck,
        receiver_type: Option<&Type>,
        actual: &[Type],
        captured: &[infer::CapturedCall],
        unchecked: bool,
    ) -> Result<Option<infer::CallbackFailure>> {
        let check_callback = methods.len() == 1 && self.pool.emitting && !self.probing_types;
        let mut callback_failure = None;
        let merged = match &*methods {
            [method] => self.merged(method.name == "<init>", offset),
            _ => None,
        };
        for method in methods.iter_mut() {
            if method.name == "<init>"
                && generics::needs_diamond(owner, receiver_type)
                && let Some(inferred) = generics::diamond_from_arguments(
                    self.classes,
                    owner,
                    receiver_type,
                    method,
                    actual,
                )
                && let Some((params, _)) =
                    generics::method_types(self.classes, owner, Some(&inferred), method)?
            {
                method.params = params;
            }
            let inferred = if method.fixed_parameters {
                None
            } else {
                infer::from_arguments_in(
                    self,
                    match check {
                        ArgumentCheck::Invocation { originals: Some(originals), .. } => originals,
                        _ => args,
                    },
                    method.owner,
                    receiver_type,
                    method,
                    actual,
                    if !captured.is_empty()
                        && matches!(context, CallContext::Infer)
                        && args.iter().any(Expr::branches)
                    {
                        method
                            .inference_target
                            .as_ref()
                            .map_or(context, CallContext::Target)
                    } else {
                        context
                    },
                    offset.is_some() && offset == self.argument_call,
                )
            };
            let mut inferred = match context {
                // Object gives an unbounded variable no constraint beyond its
                // declared upper bound. Resolve nested calls together here too,
                // or a standalone argument can force an extra cast or a narrower
                // varargs array. Skip the repeated solve once the whole signature
                // has already widened to Object.
                CallContext::Target(t) if !infer::is_object(t)
                    || inferred.as_ref().is_some_and(|call| {
                        infer::is_object(&call.result) && call.exceptions.is_none()
                            && call.params.iter().all(infer::is_object)
                    }) => inferred,
                CallContext::ReferenceResult(_) | CallContext::Evidence => inferred,
                _ if inferred.as_ref().is_none_or(|call| call.unchecked) => inferred,
                _ => {
                    let args = match check {
                        ArgumentCheck::Invocation {
                            originals: Some(originals),
                            ..
                        } => originals,
                        _ => args,
                    };
                    match infer::undetermined_invocation(self, method, receiver_type, args, check_callback) {
                        // The arguments are already typed on their own, and may not fit.
                        Some((call, conflict))
                            if self.accepts_inferred_arguments(
                                actual,
                                &call.params,
                                call.expanded,
                            )? =>
                        {
                            callback_failure = conflict;
                            Some(call)
                        }
                        _ => inferred,
                    }
                }
            };
            if inferred.is_none()
                && let Some(params) =
                    method.generic_member_parameters(self.classes, receiver_type)?
            {
                method.params = params;
            }
            let failure = match context {
                // The old reduction typed functional arguments from guesses; the driver
                // reduces them as javac does.
                CallContext::Target(target) if !method.fixed_parameters => {
                    // Saved branch arguments are typed; the driver reduces the originals.
                    let args = match check {
                        ArgumentCheck::Invocation {
                            originals: Some(originals),
                            ..
                        } => originals,
                        _ => args,
                    };
                    if let Some(thrown) = infer::inferred_by_enclosing(self, method, args, target) {
                        if let Some(call) = &mut inferred
                            && !call.unchecked && !thrown.is_empty()
                        {
                            call.exceptions = Some(thrown.into_vec());
                        }
                        None
                    } else if check_callback
                        && callback_failure.is_none()
                        && let Some((reason, plain)) =
                            infer::eager_callback_failure(self, method, receiver_type, args, target)
                    {
                        if plain.is_some() {
                            if self.argument_selector.is_some() && self.classes.compact_method_diagnostics {
                                self.classes.compressed_diagnostics.set(true);
                            }
                            callback_failure = Some((reason, plain));
                            None
                        } else {
                            Some(reason)
                        }
                    } else {
                        match infer::invocation_issue(
                            self,
                            method,
                            receiver_type,
                            args,
                            target,
                            // The formal's own variables lift the call into the enclosing
                            // inference context.
                            self.nested_argument_reason.is_some()
                                && self.call_parens.last() == Some(&self.nested_argument_reason)
                                && target.contains_variable(&|_| true),
                        ) {
                            Some(infer::InvocationIssue::Unchecked(deferred)) => {
                                let mut types = actual.to_vec();
                                for (i, t) in deferred {
                                    if let Some(ty) = types.get_mut(i) {
                                        *ty = t;
                                    }
                                }
                                method.unchecked_target = Some(types.into_boxed_slice());
                                None
                            }
                            Some(infer::InvocationIssue::Target(reason)) => Some(reason),
                            // Argument typing checks a branch only against the erased formal.
                            Some(infer::InvocationIssue::Inapplicable(rejection))
                                if rejection.unsolvable
                                    || args.iter().any(|arg| {
                                        matches!(arg, Expr::Conditional(..) | Expr::Switch(_))
                                    }) =>
                            {
                                method.driver_inapplicable = rejection.reason;
                                None
                            }
                            _ => None,
                        }
                    }
                }
                _ if !method.fixed_parameters
                    && method.generic()
                    && args
                        .iter()
                        .any(|arg| matches!(arg, Expr::Conditional(..) | Expr::Switch(_))) =>
                {
                    let args = match check {
                        ArgumentCheck::Invocation {
                            originals: Some(originals),
                            ..
                        } => originals,
                        _ => args,
                    };
                    method.driver_inapplicable =
                        infer::applicability_failure(self, method, receiver_type, args);
                    None
                }
                CallContext::Evidence => None,
                _ if !method.fixed_parameters && method.generic() => {
                    let args = match check {
                        ArgumentCheck::Invocation {
                            originals: Some(originals),
                            ..
                        } => originals,
                        _ => args,
                    };
                    method.driver_inapplicable =
                        infer::unsolvable_bounds(self, method, receiver_type, args);
                    // A nested callback is checked in the same inference as the call, which then
                    // can fail without a target too.
                    let reference = method.result.reference();
                    if method.driver_inapplicable.is_none() && reference && check_callback
                        && callback_failure.is_none()
                        && args.iter().any(|arg| self.has_nested_callback(arg) || self.nested_call(arg))
                        && let Some(infer::InvocationIssue::Target(reason)) = infer::invocation_issue(
                            self, method, receiver_type, args, &Type::Object("java/lang/Object".into()), false,
                        )
                    {
                        callback_failure = Some((reason, None));
                    }
                    None
                }
                _ => None,
            };
            // An erased argument no longer shows the bounds that its own arguments or branches break.
            if method.driver_inapplicable.is_none() && !method.fixed_parameters && method.generic()
                && !matches!(context, CallContext::Evidence)
                && let Some(call) = &inferred && (unchecked || call.unchecked)
                && self.accepts_inferred_arguments(actual, &call.params, call.expanded)?
            {
                let args = match check {
                    ArgumentCheck::Invocation { originals: Some(originals), .. } => originals,
                    _ => args,
                };
                method.driver_inapplicable = infer::applicability_failure(self, method, receiver_type, args);
            }
            let upper_glb = inferred.as_ref().is_some_and(|call| call.forced_target);
            if let Some(call) = inferred
                && (method.result == method.ret
                    || self.convertible(
                        &call.result,
                        method.inference_target.as_ref().unwrap_or(&method.result),
                        false,
                    )? && self.accepts_inferred_arguments(actual, &call.params, call.expanded)?
                    // Applicability does not depend on the target type (JLS 15.12.2.2).
                    || (call.target_error.is_some() || method.inference_target.is_none())
                        && !self.accepts_inferred_arguments(actual, &method.params, call.expanded)?
                        && self.accepts_inferred_arguments(actual, &call.params, call.expanded)?)
            {
                method.params = call.params;
                method.result = call.result;
                method.target_error = call.target_error;
                method.forced_target_error |= call.forced_target;
                method.unchecked_inference = call.unchecked;
                if call.exceptions.is_some() {
                    method.inferred_exceptions = call.exceptions;
                }
            }
            if let Some(merged) = &merged
                && !method.unchecked_inference
            {
                method.apply_merged(merged, args);
            }
            if failure.is_some() && !upper_glb {
                // An error the old reduction also found is reported through its paths.
                method.forced_target_error = method.target_error.is_none();
                method.target_error = failure;
            }
        }
        Ok(callback_failure)
    }

    /// `select_at` step 3: failures of returned and lifted nested calls for a sole variable-arity or generic candidate.
    fn report_returned_failures(
        &mut self,
        owner: &'a Class,
        receiver: ReceiverType,
        methods: &mut [Candidate<'a>],
        args: &[Expr],
        offset: Option<usize>,
        receiver_type: Option<&Type>,
        actual: &[Type],
        errors: &ArgumentErrors,
    ) -> Result<ControlFlow<Option<SelectedAt>>> {
        if let [method] = &methods[..]
            && !method.fixed_parameters
        {
            if method.generic() {
                if let Some(paren) = self.call_parens.last().copied().flatten() {
                    self.lift_returned_call_failures(args, &errors.deferred, Some(paren));
                }
            } else if let Some((index, reason)) =
                self.lift_returned_call_failures(args, &errors.deferred, None)
                && let Some(position) = self.call_parens.last().copied().flatten().or(offset)
            {
                let end = self.diagnostic_count();
                self.report_returned_failure(
                    owner, receiver, method, args, index, &reason, position,
                )?;
                if self.diagnostic_count() > end {
                    return Ok(ControlFlow::Break(None));
                }
            }
            if let Some(index) = errors.lifted_failure
                && let Some(reason) = infer::uninferred_nested_failure(
                    self,
                    method,
                    receiver_type,
                    &args[index],
                    index,
                    {
                        let mut printer = crate::diagnostics::TypePrinter::new(self.classes);
                        printer.print_types(actual);
                        printer.capture_count()
                    },
                )
            {
                if self.diagnostics.is_none() {
                    return Err(reason);
                }
                if let Some(position) = offset {
                    let end = self.diagnostic_count();
                    self.report_lifted_failure(
                        owner, receiver, method, args, index, reason, position,
                    )?;
                    if self.diagnostic_count() > end {
                        return Ok(ControlFlow::Break(None));
                    }
                }
            }
        }
        Ok(ControlFlow::Continue(()))
    }

    /// `select_at` step 4: lambda body errors that make every candidate inapplicable, as javac reports them.
    fn report_deferred_body_errors(
        &mut self,
        owner: &'a Class,
        receiver: ReceiverType,
        methods: &mut [Candidate<'a>],
        args: &[Expr],
        offset: Option<usize>,
        check: ArgumentCheck,
        receiver_type: Option<&Type>,
        actual: &[Type],
        errors: &mut ArgumentErrors,
        first: usize,
    ) -> Result<ControlFlow<Option<SelectedAt>>> {
        if !errors.deferred.is_empty()
            && let Some(diagnostics) = self.diagnostics.as_deref()
        {
            let has_bound_error = || {
                methods.iter().any(|method| {
                    let inputs = args
                        .iter()
                        .zip(actual)
                        .map(|(expr, ty)| (Some(expr), Some(ty)));
                    method.generic()
                        && !method.fixed_parameters
                        && infer::functional_bound_error(
                            self,
                            method,
                            receiver_type,
                            method.flags & VARARGS != 0,
                            inputs,
                        )
                        .is_some()
                })
            };
            let mut lambda_bounds = None;
            let body_errors: Vec<_> = errors
                .deferred
                .iter()
                .cloned()
                .flatten()
                .filter(|&index| {
                    let error = &diagnostics[index];
                    args.iter().any(|arg| {
                        let Expr::Lambda(lambda) = arg else {
                            return false;
                        };
                        match &error.kind {
                            BodyError::VoidTarget(VoidTargetError::Return, Some(site)) => {
                                *site == lambda.offset
                            }
                            BodyError::IncompatibleLambdaParameters(_)
                                if error.offset == lambda.offset
                                    && !lambda.explicit_types.is_empty() =>
                            {
                                true
                            }
                            BodyError::VoidTarget(_, Some(_)) => {
                                lambda.statement_error == Some(error.offset)
                            }
                            BodyError::MissingLambdaReturn(_, site) => *site == Some(lambda.offset),
                            // javac reports a returned functional expression's target through
                            // the lambda's return check context.
                            BodyError::TargetMismatch { site, order, .. }
                                if *site == lambda.offset
                                    && returns_functional_at(lambda, *order) =>
                            {
                                true
                            }
                            BodyError::TargetMismatch { site, .. } if *site == lambda.offset => {
                                *lambda_bounds.get_or_insert_with(has_bound_error)
                            }
                            BodyError::Inference(..)
                            | BodyError::FunctionalTarget(_)
                            | BodyError::IncompatibleLambdaParameters(_)
                                if (lambda.offset..=lambda.body_end).contains(&error.offset) =>
                            {
                                *lambda_bounds.get_or_insert_with(has_bound_error)
                            }
                            _ => false,
                        }
                    })
                })
                .collect();
            let before = diagnostics.len();
            if !body_errors.is_empty()
                && (errors.erroneous
                    || self.report_inapplicable(
                        owner,
                        receiver,
                        check.rejected(methods),
                        args,
                        Some((actual, &ArgumentErrors::default())),
                        offset,
                    )?)
            {
                let paren = self.call_parens.last().copied().flatten();
                let diagnostics = self.diagnostics.as_deref_mut().unwrap();
                let mut added = diagnostics.len() - before;
                // javac attributes an implicit lambda that failed potential compatibility again
                // for recovery, which reports its body at the parenthesis.
                let recovered = body_errors.iter().find_map(|&i| match &diagnostics[i].kind {
                    BodyError::VoidTarget(why, _)
                        if args.iter().any(|arg| {
                            matches!(arg, Expr::Lambda(l) if l.statement_error == Some(diagnostics[i].offset)
                                && !l.params.is_empty() && l.explicit_types.is_empty())
                        }) =>
                    {
                        Some(why.reason(true, true))
                    }
                    _ => None,
                });
                if let (Some(why), Some(paren)) = (recovered, paren)
                    && added == 1
                    && let BodyError::Invocation(text) = &diagnostics[before].kind
                    && let Some((head, tail)) = text.split_once(diagnostics::IMPLICIT_VOID_LAMBDA)
                    && head.starts_with("compiler.err.cant.apply.symbol: ")
                {
                    let text = match head
                        .rfind("(compiler.misc.infer.no.conforming.assignment.exists: ")
                    {
                        Some(at) => {
                            format!("compiler.err.prob.found.req: {}{why}{tail}", &head[at..])
                        }
                        None => format!("{head}{why}{tail}"),
                    };
                    diagnostics.push(BodyDiagnostic {
                        offset: paren,
                        kind: BodyError::Invocation(text),
                    });
                    added += 1;
                }
                for i in body_errors.into_iter().rev() {
                    diagnostics.remove(i);
                }
                let structures = diagnostics[first..diagnostics.len() - added]
                    .iter()
                    .take_while(|e| matches!(e.kind, BodyError::IncompatibleLambdaBlock))
                    .count();
                diagnostics[first + structures..].rotate_right(added);
                return Ok(ControlFlow::Break(None));
            }
        }
        Ok(ControlFlow::Continue(()))
    }

    /// `select_at` step 2: the most specific target when a nested call's argument type has captures.
    fn select_captured_overload(
        &mut self,
        owner: &'a Class,
        receiver: ReceiverType,
        methods: &mut [Candidate<'a>],
        args: &[Expr],
        context: CallContext,
        offset: Option<usize>,
        check: ArgumentCheck,
        receiver_type: Option<&Type>,
    ) -> Result<ControlFlow<Option<SelectedAt>>> {
        let candidates = methods.iter().enumerate().map(|(i, m)| (m, i));
        if let Some((_, index)) = self.most_specific_target(
            owner,
            receiver_type,
            candidates,
            args,
            context,
            OverloadTarget::Captured(offset),
        )? {
            let selected = &mut methods[index];
            selected.clear_inference_target(self.classes, receiver_type)?;
            let call = self.select_at(
                owner,
                receiver,
                std::slice::from_mut(selected),
                args,
                context,
                offset,
                check,
            )?;
            return Ok(ControlFlow::Break(call.map(|call| call.offset(index))));
        }
        Ok(ControlFlow::Continue(()))
    }

    // For <W extends I> R pick(W), where R is independent of W, the
    // bound I suffices to type the branch once the generic overload
    // wins. A fixed pick(I) would impose I during applicability instead.
    // For <W> R pick(W) beside one fixed overload, Object plays the same role
    // if the callback can be checked independently of W.
    fn generic_branch_target(
        &self,
        methods: &[Candidate<'_>],
        args: &[Expr],
    ) -> Option<(usize, Type)> {
        let [arg @ (Expr::Conditional(..) | Expr::Switch(_))] = args else { return None; };
        let mut selected = None;
        let mut fallback = false;
        let mut fixed = None;
        for (index, m) in methods.iter().enumerate() {
            let [param] = m.params.as_slice() else { return None; };
            if !m.generic() {
                fixed = Some((m, param));
                if infer::is_object(param) {
                    fallback = true;
                } else if !matches!(param, Type::Array(..))
                    && !(methods.len() == 2 && matches!(param, Type::Object(_) | Type::Parameterized(..)))
                {
                    return None;
                }
                continue;
            }
            let Type::Variable(var, bound) = param else { return None; };
            let (vars, _) = crate::signature::formals(m.binary_signature.as_deref()?)?;
            if !matches!(vars.as_slice(), [(v, bounds)] if *v == &**var && bounds.len() == 1) {
                return None;
            }
            let Type::Object(name) = &**bound else { return None; };
            if selected.is_some() || m.fixed_parameters || m.flags & VARARGS != 0
                || m.result.contains_variable(&|_| true)
                || !infer::is_object(bound) && !infer::plain_interface_target(self, name)
            {
                return None;
            }
            selected = Some((index, (**bound).clone()));
        }
        selected.filter(|(_, bound)| {
            if infer::is_object(bound) {
                methods.len() == 2 && !fallback && fixed.is_some_and(|(m, param)| {
                    m.flags & VARARGS == 0
                        && infer::unbounded_callback_branch(self, arg, matches!(param, Type::Array(..)))
                })
            } else {
                fallback && infer::independent_callback_result(self, arg, false)
            }
        })
    }

    // With exactly one fixed overload beside Object, eliminating that
    // candidate leaves a known target. Some dependent chains also need
    // a class bound, since an interface may form a valid intersection.
    fn branch_pair(&self, methods: &[Candidate<'_>], args: &[Expr]) -> infer::BranchPair {
        use infer::BranchPair;
        if !matches!(args, [Expr::Conditional(..) | Expr::Switch(_)])
            || methods.len() != 2 || methods.iter().any(|m| m.generic() || m.flags & VARARGS != 0)
        {
            return BranchPair::None;
        }
        let ([a], [b]) = (methods[0].params.as_slice(), methods[1].params.as_slice())
            else { return BranchPair::None };
        let target = if infer::is_object(a) { b } else if infer::is_object(b) { a }
            else { return BranchPair::None };
        match target {
            Type::Object(name) if !infer::is_object(target)
                && self.classes.get(name).is_ok_and(|c| c.flags & INTERFACE == 0) => BranchPair::Class,
            Type::Object(_) | Type::Parameterized(..) | Type::Array(..) => BranchPair::Other,
            _ => BranchPair::None,
        }
    }

    /// `select_at` step 1: the overload the JLS 15.12.2 driver picked before typing the arguments.
    fn select_preselected_overload(
        &mut self,
        owner: &'a Class,
        receiver: ReceiverType,
        methods: &mut [Candidate<'a>],
        args: &[Expr],
        context: CallContext,
        offset: Option<usize>,
        check: ArgumentCheck,
        mut index: usize,
        applicable: Vec<usize>,
        ambiguous: Option<(usize, usize)>,
    ) -> Result<ControlFlow<Option<SelectedAt>>> {
        let first = self.diagnostic_count();
        let mut reported_ambiguity = false;
        // javac's `methodLogResolveHelper` reports nothing for erroneous arguments.
        if let Some((previous, last)) = ambiguous
            && !args.iter().any(|arg| self.erroneous_argument(arg))
        {
            // javac goes on with the method its diagnostic names first.
            if !methods[previous].imported
                && methods[previous].owner.name != methods[last].owner.name
            {
                index = last;
            }
            if infer::debug() {
                eprintln!(
                    "overload {}: ambiguous (probe {})",
                    methods[index].name, self.probing_types
                );
            }
            let (previous, last) = (methods[previous].clone(), methods[last].clone());
            // javac reports no resolution error for erroneous argument types.
            if !args.iter().any(|arg| matches!(arg, Expr::Erroneous(..))) {
                self.ambiguous_call(offset, &previous, &last, AmbiguousCall::Invocation)?;
                reported_ambiguity = true;
            }
        }
        if self.classes.resolution_notes.is_some() {
            let chosen = applicable.iter().position(|&i| i == index).unwrap_or(0);
            let listed = applicable.iter().map(|&i| methods[i].clone()).collect();
            self.preselected_overloads = Some((offset, listed, chosen));
        }
        let reported = self.diagnostic_count();
        // During argument typing only the selected descriptor is visible.
        // Retain whether a class bound ruled out the other overload.
        let class_fallback = applicable.len() == 1
            && matches!(methods[index].params.as_slice(), [t] if infer::is_object(t))
            && matches!(self.branch_pair(methods, args), infer::BranchPair::Class);
        let saved = if ambiguous.is_none() && methods[index].generic()
            && let Some((i, bound)) = self.generic_branch_target(methods, args)
            && i == index
        {
            let old = methods[index].clone();
            methods[index].fixed_parameters = true;
            methods[index].params[0] = bound;
            Some(old)
        } else { None };
        let previous = std::mem::replace(&mut methods[index].class_fallback, class_fallback);
        let selected = self.select_at(
            owner,
            receiver,
            std::slice::from_mut(&mut methods[index]),
            args,
            context,
            offset,
            check,
        );
        methods[index].class_fallback = previous;
        if !matches!(selected, Ok(Some(_))) && let Some(m) = saved {
            methods[index] = m;
        }
        // A branch inside a nested invocation can fail against the selected
        // wildcard before its saved arguments are typed. Retrying with Object
        // would either hide the lifted bound failure or report the arm twice.
        if (self.branch_call_errors.is_some() || self.diagnostic_count() > reported)
            && ambiguous.is_none()
            && applicable.len() > 1
            && !methods[index].generic()
            && let [target] = methods[index].params.as_slice()
            && target.direct_wildcard().is_some()
            && let [Expr::Call(base, name, inner, None, Some(site))] = args
            && inner.iter().any(Expr::branches)
        {
            if self.forced_target_errors.contains(&site.arguments)
                && let Some((reason, _)) = self.target_errors.get(&site.arguments)
                && reason.starts_with("(compiler.misc.inferred.do.not.conform.to.upper.bounds:")
                && let Some(errors) = self.diagnostics.as_deref_mut()
                && let Some([outer, arms @ ..]) = errors.get(reported..)
                && matches!(&outer.kind, BodyError::Invocation(text) if text.contains(reason))
                && !arms.is_empty()
                && arms.iter().all(|arm| {
                    // Only suppress a second report of the same bound failure on
                    // a direct branch result. Keep errors in its arguments.
                    let BodyError::TargetMismatch { reason: nested, .. } = &arm.kind else { return false };
                    let Some((failure, _)) = reason.split_once(',') else { return false };
                    nested.contains(failure) && inner.iter().any(|arg| {
                        arg.branches() && !specificity::all_results(arg, &mut |part| {
                            !matches!(part, Expr::Call(_, _, _, None, Some(call)) if call.arguments == arm.offset)
                        })
                    })
                })
            {
                errors.truncate(reported + 1);
                return Ok(ControlFlow::Break(None));
            }
            if self.branch_call_errors.as_ref().is_some_and(Vec::is_empty)
                && let Some((ty, choices)) = infer::invoked_methods(self, base.as_deref(), name, inner)
                && let [nested] = choices.as_slice()
                && let Some((message, true)) = infer::plain_target_failure(self, nested, ty.as_ref(), inner, target)
            {
                self.plain_call_error(site.arguments, message, "compiler.err.prob.found.req")?;
                return Ok(ControlFlow::Break(None));
            }
        }
        // Standalone argument types can make a wider overload look viable
        // after the selected target has already rejected a callback result.
        if (!matches!(selected, Ok(Some(_))) || self.diagnostic_count() > reported)
            && (self.diagnostics.is_some() || self.branch_call_errors.is_some()
                || self.pool.emitting && !self.probing_types)
            && ambiguous.is_none()
            && applicable.len() > 1
            && !methods[index].generic()
            && let [target] = methods[index].params.as_slice()
            && let [arg] = args
            && target.reference()
            && match arg {
                Expr::Conditional(..) | Expr::Switch(_) => self.has_nested_callback(arg),
                Expr::Call(_, _, inner, None, _) => inner.iter().any(|a| {
                    // In plain mode a failed implicit lambda can surface as
                    // a conversion error before its bounds are reported.
                    let Expr::Lambda(l) = a else { return false };
                    if l.params.is_empty() {
                        specificity::lambda_results(l).into_iter().any(infer::has_implicit_call_result)
                    } else {
                        self.diagnostics.is_none() && l.explicit_types.is_empty()
                    }
                }),
                _ => false,
            }
            && self.report_nested_callback_bounds(owner, receiver, &methods[index], args, 0, target, reported)?
        {
            return Ok(ControlFlow::Break(None));
        }
        // A fresh variable in the diagnostic can hide the descriptor chosen
        // by overload selection. Check the result against that descriptor
        // before falling back to standalone argument types.
        if let Err(err) = &selected
            && self.pool.emitting && !self.probing_types && self.diagnostics.is_none()
            && self.classes.plain_failure.borrow().is_none()
            && ambiguous.is_none() && applicable.len() > 1
            && !methods[index].generic()
            && let [target] = methods[index].params.as_slice()
            && expected_signature(err)
                .and_then(|ty| ty.strip_prefix('T'))
                .is_some_and(|s| s.starts_with(crate::syntax::FRESH_VARIABLE))
            && let [arg @ Expr::Call(_, _, _, None, Some(site))] = args
            && let Some(message) = infer::fresh_callback_error(self, arg, target)
        {
            self.plain_call_error(site.arguments, message, "compiler.err.prob.found.req")?;
            return Ok(ControlFlow::Break(None));
        }
        // A direct lambda in a generic argument may become incompatible only
        // during invocation typing. When this has already been reported on
        // the chosen overload, typing standalone arguments would discard it.
        if matches!(selected, Ok(None))
            && ambiguous.is_none()
            && applicable.len() > 1
            && !methods[index].generic()
            && let [target] = methods[index].params.as_slice()
            && target.reference()
            && let [arg @ Expr::Call(_, _, inner, None, _)] = args
            && inner.iter().any(|arg| matches!(arg, Expr::Lambda(_)))
            && let Some([error]) = self.diagnostics.as_deref().and_then(|d| d.get(reported..))
            && matches!(error.kind, BodyError::Invocation(_))
            && self.call_parens.last() == Some(&Some(error.offset))
        {
            if let Some(failure) = infer::selected_callback_mismatch(self, arg, target) {
                self.report_nested_argument_error(
                    owner, receiver, &methods[index], args, 0, target, reported, Some(failure),
                )?;
            }
            return Ok(ControlFlow::Break(None));
        }
        // A nested callback can fail once the enclosing invocation receives
        // the selected overload's target. Retrying with standalone argument
        // types would silently select a less specific overload.
        if !matches!(selected, Ok(Some(_)))
            // A branch probe can be the only pass that reports this call.
            && (!self.probing_types
                || self.diagnostics.is_some()
                || self.branch_call_errors.is_some())
            && ambiguous.is_none()
            && (applicable.len() > 1
                || self.diagnostic_count() > reported
                    && matches!(args, [Expr::Call(_, _, _, None, Some(site))]
                        if self.forced_target_errors.contains(&site.arguments)))
            && !methods[index].generic()
            && matches!(methods[index].params.as_slice(), [param] if param.reference())
            && let [arg @ Expr::Call(_, _, inner, None, _)] = args
        {
            let nested = inner.iter().any(|arg| self.has_nested_callback(arg));
            let linked = if nested { None } else { infer::linked_callback_error(self, arg) };
            if nested || linked.is_some() {
                let target = &methods[index].params[0];
                if self.diagnostic_count() == reported
                    && self.report_nested_callback_bounds(
                        owner, receiver, &methods[index], args, 0, target, reported,
                    )?
                {
                    return Ok(ControlFlow::Break(None));
                }
                if self.diagnostic_count() == reported
                    && self.report_inapplicable(
                        owner,
                        receiver,
                        RejectedCandidates::Selected(&methods[index]),
                        args,
                        None,
                        self.call_parens.last().copied().flatten().or(offset),
                    )?
                {
                    return Ok(ControlFlow::Break(None));
                }
                // A conversion inside the implicit lambda may surface here as
                // an erased descriptor mismatch. Report it on the inner call.
                if self.diagnostics.is_none()
                    && !self.probing_types
                    && self.pool.emitting
                    && selected
                        .as_ref()
                        .is_err_and(|e| expected_signature(e).is_some())
                    && let Expr::Call(_, _, _, None, Some(site)) = arg
                    && let Some(message) = linked
                {
                    self.plain_call_error(site.arguments, message, "compiler.err.prob.found.req")?;
                    return Ok(ControlFlow::Break(None));
                }
                return selected.map(|_| ControlFlow::Break(None));
            }
        }
        // An implicit lambda can invalidate the chosen method after
        // applicability. Retrying with standalone argument types would
        // silently select a less specific generic overload.
        if ambiguous.is_none() && applicable.len() > 1
            && (selected.as_ref().is_err_and(|error| {
                expected_signature(error).is_some_and(crate::signature::names_variable)
            }) || matches!(selected, Ok(None)) && self.diagnostic_count() > reported)
            && applicable.iter().all(|&i| methods[i].generic())
            && args.iter().any(|arg| self.has_nested_callback(arg))
        {
            return selected.map(|_| ControlFlow::Break(None));
        }
        let returns_void = |i: usize| {
            let param = methods[i].functional_parameter(0)?;
            let (_, _, result) = self.functional_signature(&param).ok()?;
            Some(result == Type::Void)
        };
        // The result of a statement-expression lambda can be discarded
        // by a void descriptor. Once javac selects the value descriptor,
        // failure to infer its result does not reopen overload selection.
        if !matches!(selected, Ok(Some(_)))
            && ambiguous.is_none()
            && applicable.len() > 1
            && matches!(args, [Expr::Lambda(l)] if l.params.is_empty())
            && returns_void(index) == Some(false)
            && applicable.iter().any(|&i| returns_void(i) == Some(true))
        {
            if selected.is_err() && self.pool.emitting && !self.probing_types
                && self.diagnostic_count() == first
                && self.classes.plain_failure.borrow().is_none()
                && let Some(paren) = self.call_parens.last().copied().flatten()
                && let Some((reason, plain)) =
                    infer::callback_failure(self, &methods[index], receiver.ty(), args, infer::CallbackCheck::Selected)
            {
                let raw = || format!("compiler.err.prob.found.req: {reason}");
                if let Some(plain) = plain {
                    let message = crate::messages::text("compiler.err.prob.found.req", &[&plain]);
                    self.classes.plain_inferred_error(paren, message);
                } else {
                    self.case_error(paren, BodyError::Invocation(raw()))?;
                }
                return Ok(ControlFlow::Break(None));
            }
            return selected.map(|_| ControlFlow::Break(None));
        }
        match selected {
            Ok(Some(call)) => return Ok(ControlFlow::Break(Some(call.offset(index)))),
            // javac reports the failure against the chosen overload.
            Ok(None) if self.diagnostic_count() > first && self.probing_types => {
                return Ok(ControlFlow::Break(None));
            }
            Ok(None) if methods[index].driver_inapplicable.is_some() && self.diagnostic_count() > reported => {
                return Ok(ControlFlow::Break(None));
            }
            // javac checks the arguments against the method it goes on with, where the typed
            // arguments could pick the other one.
            Ok(None)
                if reported_ambiguity
                    && !self.probing_types
                    && self.diagnostics.as_deref().is_some_and(|d| {
                        d.len() > reported
                            && d[reported..]
                                .iter()
                                .all(|e| !matches!(e.kind, BodyError::Invocation(_)))
                    }) =>
            {
                if infer::debug() {
                    eprintln!("overload {}: ambiguous choice fails", methods[index].name);
                }
                return Ok(ControlFlow::Break(None));
            }
            Err(_)
                if reported_ambiguity
                    && !self.probing_types
                    && self.diagnostic_count() == reported
                    && self.report_inapplicable(
                        owner,
                        receiver,
                        RejectedCandidates::Selected(&methods[index]),
                        args,
                        None,
                        offset,
                    )?
                    && self.diagnostic_count() > reported =>
            {
                if infer::debug() {
                    eprintln!("overload {}: ambiguous choice fails", methods[index].name);
                }
                return Ok(ControlFlow::Break(None));
            }
            _ => {}
        }
        // An argument that is ambiguous by itself is erroneous for every method.
        let erroneous_argument = self.diagnostics.as_deref().and_then(|d| d.get(reported..)).is_some_and(|d| {
            d.iter().any(|e| matches!(&e.kind, BodyError::Invocation(m) if m.starts_with("compiler.err.ref.ambiguous")))
        });
        if reported_ambiguity && !self.probing_types && !erroneous_argument
            && args.iter().any(|arg| matches!(arg, Expr::Call(..)) && self.has_nested_callback(arg))
        {
            return Ok(ControlFlow::Break(None));
        }
        if infer::debug() {
            eprintln!(
                "overload {}: falls back to typed arguments",
                methods[index].name
            );
        }
        // The selection by typed arguments reports the failure.
        let mut errors = self.diagnostics.as_deref_mut().map_or_else(Vec::new, |d| d.split_off(first));
        // Once selected, a method is not reconsidered for the results of a lambda without parameters.
        if !errors.is_empty()
            && !erroneous_argument
            && !matches!(selected, Ok(Some(_)))
            && ambiguous.is_none()
            && applicable.len() > 1
            && self.pool.emitting
            && !self.probing_types
            && matches!(args, [Expr::Lambda(l)] if l.params.is_empty())
        {
            let rejected = RejectedCandidates::Selected(&methods[index]);
            if !self.report_inapplicable(owner, receiver, rejected, args, None, offset)?
                && let Some(diagnostics) = self.diagnostics.as_deref_mut()
            {
                diagnostics.append(&mut errors);
            }
            return Ok(ControlFlow::Break(None));
        }
        Ok(ControlFlow::Continue(()))
    }
    /// JLS 15.12.2.2–.5 before any argument is typed against a candidate: the most specific
    /// of the candidates applicable in the first phase that has any. `None` leaves the choice
    /// and its diagnostics to the selection by typed arguments.
    pub(super) fn applicable_overload(
        &self,
        receiver: Option<&Type>,
        methods: &[Candidate<'a>],
        args: &[Expr],
    ) -> Result<Option<(usize, Vec<usize>, Option<(usize, usize)>)>> {
        use infer::Phase;
        // A generic sibling can still change the target of a branch.
        // Check its fresh bounds here only for a fixed overload set.
        let branch = match args {
            [Expr::Conditional(..) | Expr::Switch(_)] => methods.iter().all(|m| !m.generic()),
            [Expr::Call(_, _, inner, None, _)] if matches!(inner.last(), Some(Expr::Lambda(_))) => {
                // A single varargs parameter competes as an array in
                // the fixed-arity phases, before any expansion.
                methods.len() == 2
                    && methods.iter().all(|m| !m.generic() && (m.flags & VARARGS == 0 || m.params.len() == 1))
                    && methods.iter().any(|m| matches!(m.params.as_slice(), [p] if infer::is_object(p)))
            }
            [call @ Expr::Call(..)] => infer::identity_overloads(self, methods, call),
            _ => false,
        };
        let resolution = if branch {
            infer::Resolution::FixedBranch(self.branch_pair(methods, args))
        } else { infer::Resolution::Method };
        // The generic sibling and its bound are the same in every phase.
        let object_bound = std::cell::LazyCell::new(|| {
            self.generic_branch_target(methods, args).map(|(_, bound)| infer::is_object(&bound))
        });
        let free_result = std::cell::LazyCell::new(|| {
            methods.iter().any(|m| m.generic()) && infer::free_result_argument(self, args)
                .is_some_and(|arg| infer::free_result_overload(self, receiver, methods, arg))
        });
        for phase in [Phase::Strict, Phase::Loose, Phase::Varargs] {
            let mut applicable = vec![];
            for (i, method) in methods.iter().enumerate() {
                // The fixed candidate contributes its bounds during applicability.
                // Only arrays can also compete with a bounded generic sibling here.
                let array = matches!(method.params.as_slice(), [Type::Array(..)]);
                let resolution = if !method.generic()
                    && array && infer::array_identity_pair(self, receiver, methods, args)
                {
                    infer::Resolution::ArrayIdentity
                } else if !method.generic()
                    && (method.flags & VARARGS == 0 || !matches!(phase, Phase::Varargs))
                    && matches!(method.params.as_slice(), [p] if p.reference() && !infer::is_object(p))
                    && *free_result
                {
                    infer::Resolution::FreeResult
                } else if !branch && (array
                    || methods.len() == 2 && !method.generic()
                        && matches!(method.params.as_slice(), [Type::Object(_) | Type::Parameterized(..)]))
                    && let Some(object) = *object_bound
                    && (array || object)
                {
                    infer::Resolution::FixedBranch(if object {
                        infer::BranchPair::Other
                    } else { infer::BranchPair::None })
                } else { resolution };
                match infer::candidate_applicable(self, method, receiver, args, phase, resolution) {
                    Some(true) => applicable.push(i),
                    Some(false) if phase == Phase::Strict && method.generic()
                        && infer::dependent_identity_argument(self, receiver, methods, args) =>
                    {
                        applicable.push(i);
                    }
                    Some(false) => {}
                    None => {
                        if infer::debug() {
                            eprintln!("overload {} {phase:?}: undecided", method.name);
                        }
                        return Ok(None);
                    }
                }
            }
            if infer::debug() {
                eprintln!(
                    "overload {} {phase:?}: {:?}",
                    methods[0].name,
                    applicable
                        .iter()
                        .map(|&i| format!("{:?}", methods[i].params))
                        .collect::<Vec<_>>()
                );
            }
            let expand = phase == Phase::Varargs;
            let typed = applicable
                .iter()
                .map(|&i| {
                    let params = methods[i]
                        .parameters_for(args.len(), expand)?
                        .ok_or("no parameters for an applicable arity")?;
                    Ok((&methods[i], params))
                })
                .collect::<Result<Vec<_>>>()?;
            let maximal = match typed.len() {
                0 => continue,
                1 => vec![0],
                _ => {
                    let maximal = maximally_specific(&typed, |a, b| {
                        self.at_least_as_specific(
                            a.0,
                            &a.1,
                            b.0,
                            &b.1,
                            receiver,
                            expand,
                            Some(args),
                        )
                    })?;
                    self.override_equivalent_choice(&typed, maximal, receiver)?
                }
            };
            return Ok(match maximal.as_slice() {
                [one] => Some((applicable[*one], applicable, None)),
                // Like javac, an ambiguous call goes on with the first reported method. An
                // erroneous argument is not reported as ambiguous.
                [_, .., last]
                    if args.iter().all(|arg| {
                        (self.evidence(arg).is_some() || infer::poly_argument(self, arg))
                            && !infer::non_generic_diamond(self, arg)
                            && self.reference_argument_errors(arg).is_empty()
                    }) =>
                {
                    let previous = applicable[maximal[maximal.len() - 2]];
                    let last = applicable[*last];
                    Some((previous, applicable, Some((previous, last))))
                }
                _ => None,
            });
        }
        Ok(None)
    }

    /// JLS 15.12.2.5 selects the sole concrete override-equivalent method, or the abstract or
    /// default method with the most specific return type.
    /// Whether javac has attributed the declaration of `method` before the current method, as
    /// it attributes classes in source order and members in declaration order.
    fn attributed_before(&self, owner: &Class, method: &Method) -> bool {
        let (Some(span), Some(sites), Some(current)) = (
            method.source_span.as_deref(),
            owner.hierarchy_sites.as_ref(),
            self.class.hierarchy_sites.as_ref(),
        ) else {
            return false;
        };
        if !matches!((&owner.source, &self.class.source), (Some(a), Some(b)) if std::rc::Rc::ptr_eq(a, b))
        {
            return false;
        }
        if std::ptr::eq(owner, self.class) {
            self.lexical_method
                .source_span
                .as_deref()
                .is_none_or(|own| span.name <= own.name)
        } else {
            sites.declaration < current.declaration
        }
    }

    pub(super) fn override_equivalent_choice(
        &self,
        applicable: &[(&Candidate<'_>, std::borrow::Cow<'_, [Type]>)],
        mut maximal: Vec<usize>,
        receiver: Option<&Type>,
    ) -> Result<Vec<usize>> {
        // javac's ambiguityError prefers a method without the CLASH flag of a reported
        // erasure clash.
        if maximal.len() > 1 {
            let unclashed = |&i: &usize| {
                let m = applicable[i].0;
                self.classes.duplicate_method(m.owner, m.method).is_none()
                    && !(self.attributed_before(m.owner, m.method)
                        && m.method.flags & STATIC == 0
                        && types::instance_type(self.classes, m.owner).is_ok_and(|site| {
                            clashes::override_clash(
                                self.classes,
                                m.owner,
                                &site,
                                m.method,
                                &[],
                                true,
                            )
                            .is_some()
                        }))
            };
            if maximal.iter().any(unclashed) {
                maximal.retain(unclashed);
            } else {
                maximal.drain(..maximal.len() - 1);
            }
        }
        let [first, ..] = maximal.as_slice() else {
            return Ok(maximal);
        };
        let first_method = applicable[*first].0;
        if maximal.len() > 1 && first_method.imported {
            let mut visible = Vec::new();
            'member: for &i in &maximal {
                let m = applicable[i].0;
                if m.qualifier.flags & INTERFACE == 0 {
                    for &j in &maximal {
                        let other = applicable[j].0;
                        if other.qualifier.name != m.qualifier.name
                            && other.same_erased_parameters(m)
                            && self
                                .classes
                                .is_subtype(&other.qualifier.name, &m.qualifier.name)?
                            && clashes::inherited_subsignature(self.classes, None, other, m)
                        {
                            continue 'member;
                        }
                    }
                }
                visible.push(i);
            }
            return Ok(visible);
        }
        if maximal.len() < 2
            || maximal
                .iter()
                .any(|&i| !first_method.same_erased_parameters(applicable[i].0))
        {
            return Ok(maximal);
        }
        if maximal.iter().any(|&i| applicable[i].0.flags & BRIDGE == 0) {
            maximal.retain(|&i| applicable[i].0.flags & BRIDGE == 0);
        }
        let concrete: Vec<usize> = maximal
            .iter()
            .copied()
            .filter(|&i| {
                let m = applicable[i].0;
                m.flags & ABSTRACT == 0 && m.owner.flags & INTERFACE == 0
            })
            .collect();
        if !concrete.is_empty() {
            return Ok(if concrete.len() == 1 {
                concrete
            } else {
                maximal
            });
        }
        // javac's mostSpecific prefers the method that overrides the other.
        let overrides = |i: usize, j: usize| -> Result<bool> {
            let (m1, m2) = (applicable[i].0, applicable[j].0);
            Ok(!std::ptr::eq(m1.owner, m2.owner)
                && self.classes.is_subtype(&m1.owner.name, &m2.owner.name)?
                && (m1.owner.flags & INTERFACE == 0 || m2.owner.flags & INTERFACE != 0)
                && types::declared_subsignature(
                    self.classes,
                    m1.owner,
                    m1.method,
                    m2.owner,
                    m2.method,
                ))
        };
        let mut kept = Vec::with_capacity(maximal.len());
        for &j in &maximal {
            let mut overridden = false;
            for &i in &maximal {
                if i != j && overrides(i, j)? {
                    overridden = true;
                    break;
                }
            }
            if !overridden {
                kept.push(j);
            }
        }
        if !kept.is_empty() {
            maximal = kept;
        }
        if maximal.len() == 1 {
            return Ok(maximal);
        }
        for &i in &maximal {
            let result = &applicable[i].0.result;
            let mut most = true;
            for &j in &maximal {
                if !clashes::inherited_subsignature(
                    self.classes,
                    receiver,
                    applicable[i].0,
                    applicable[j].0,
                ) {
                    most = false;
                    break;
                }
                // javac's returnTypeSubstitutable compares with the erasure unless the methods have the same type parameters.
                let other = applicable[j].0;
                fn type_parameters(m: &Method) -> Option<&str> {
                    let s = m.binary_signature.as_deref()?;
                    s.starts_with('<')
                        .then(|| s.split_once('(').map(|(p, _)| p))?
                }
                let erased;
                let other_result =
                    if type_parameters(applicable[i].0.method) == type_parameters(other.method) {
                        &other.result
                    } else {
                        erased = other.method.ret.erased();
                        &erased
                    };
                // javac's covariantReturnType: primitive results must be the same type.
                most &= result == other_result
                    || result.reference()
                        && other_result.reference()
                        && types::assignable(self.classes, result, other_result)?;
            }
            if most {
                return Ok(vec![i]);
            }
        }
        Ok(maximal)
    }
    pub(super) fn at_least_as_specific(
        &self,
        method: &Candidate<'_>,
        params: &[Type],
        other: &Candidate<'_>,
        other_params: &[Type],
        receiver: Option<&Type>,
        expand: bool,
        args: Option<&[Expr]>,
    ) -> Result<bool> {
        let arity = params.len().max(other_params.len());
        let mut declared;
        let params = if method.generic()
            && !method.raw_receiver
            && let Some(formals) = method.declared_parameters(self.classes, receiver)?
        {
            declared = formals;
            if expand {
                expand_varargs(&mut declared, arity).ok_or("invalid varargs descriptor")?;
            }
            &declared[..]
        } else {
            params
        };
        if !expand
            && params == other_params
            && !method.generic()
            && !other.generic()
            && method.flags & ABSTRACT != 0
            && other.flags & ABSTRACT == 0
            && (method.flags ^ other.flags) & BRIDGE == 0
            && (other.owner.flags & INTERFACE == 0 || method.owner.flags & INTERFACE != 0)
        {
            return Ok(false);
        }
        // Resolve.signatureMoreSpecific takes capture lower bounds before
        // expanding varargs. A captured element of an array is not itself a
        // captured formal parameter.
        let fixed = if expand {
            method.params.len().saturating_sub(1)
        } else {
            params.len()
        };
        let mut lowered = std::borrow::Cow::Borrowed(params);
        for (i, param) in params.iter().take(fixed).enumerate() {
            if matches!(param, Type::Capture(_)) {
                let mut ty = param;
                while let Type::Capture(capture) = ty {
                    ty = match &capture.wildcard {
                        Type::Super(lower) => lower,
                        _ => &Type::Null,
                    };
                }
                lowered.to_mut()[i] = ty.clone();
            }
        }
        let params = &lowered[..];
        if (args.is_some() || (other.generic() && !other.raw_receiver))
            && let Some(specific) =
                infer::more_specific(self, receiver, params, other, other_params, expand, args)
        {
            return Ok(specific);
        }
        for (from, to) in params.iter().zip(other_params) {
            if !types::signature_subtype(self.classes, from, to)? {
                return Ok(false);
            }
        }
        if !expand
            && params == other_params
            && (method.generic() || other.generic())
            && !std::ptr::eq(method.method, other.method)
        {
            for ((_, a), (_, b)) in method.method.params.iter().zip(&other.method.params) {
                if !types::assignable(self.classes, &a.erased(), &b.erased())? {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
    fn accepts_inferred_arguments(
        &self,
        actual: &[Type],
        params: &[Type],
        expanded: bool,
    ) -> Result<bool> {
        if !expanded {
            return Ok(actual.len() == params.len() && self.compatible(actual, params, true)?);
        }
        let Some((Type::Array(component, _), fixed)) = params.split_last() else {
            return Ok(false);
        };
        if actual.len() < fixed.len() || !self.compatible(actual, fixed, true)? {
            return Ok(false);
        }
        for arg in &actual[fixed.len()..] {
            if !self.convertible(arg, component, true)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub(super) fn compatible(&self, actual: &[Type], params: &[Type], loose: bool) -> Result<bool> {
        for (ty, param) in actual.iter().zip(params) {
            if !self.convertible(ty, param, loose)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
    pub(super) fn emit_arguments(
        &mut self,
        method: &Candidate<'_>,
        actual: &[Type],
        code: Vec<ArgumentCode>,
        expand: bool,
        below: Vec<Held>,
    ) -> Result<()> {
        // Frames inside an argument list the operands below it, like javac's Gen.
        let branching = code.iter().any(|arg| arg.code.has_frames());
        let held = self.code.held_count();
        if branching {
            self.code.hold_below(below)?;
        }
        let fixed = method.params.len() - usize::from(expand);
        let mut args = code.into_iter().zip(actual);
        for (index, param) in method.params[..fixed].iter().enumerate() {
            let (arg, ty) = args.next().unwrap();
            // A variable-first intersection erases to Object, even when
            // the bytecode descriptor requires a narrower declared bound.
            let descriptor = if (infer::array_leaf(param).variable_first()
                || matches!(ty, Type::Array(..)) && infer::array_leaf(ty).variable_first())
                && let Some((_, formal)) = method.method.params.get(index)
                && !matches!(infer::array_leaf(formal).erased(), Type::Object(n) if n == "java/lang/Object")
                && (param.erased() == formal.erased() || !self.needless_checkcast(param, formal)?)
            {
                Some(formal.erased())
            } else {
                None
            };
            let target = descriptor.as_ref().unwrap_or(param);
            self.code.append_expression(arg.code)?;
            if let Some(read) = arg.erased_read {
                self.coerce_read(&read, target)?;
            } else if let Some(bound) = &descriptor {
                // A saved argument can lack a deferred read. Conversion
                // leaves a variable-first array at its original erasure.
                if !types::assignable(self.classes, &self.code.stack_type(ty), bound)? {
                    self.checkcast(bound)?;
                }
            } else if let (Type::Object(from), Type::Object(to)) = (ty.erased(), param.erased())
                // `convert` casts an intersection itself.
                && ty.intersection_bounds().is_none()
                && !self.classes.missing_type(ty)
                && !self.classes.is_subtype(&from, &to)?
            {
                // Like javac's `TransTypes.translateArgs`, coerce to the erased instantiated type.
                self.checkcast(&Type::Object(to))?;
            }
            self.value_start = arg.read.filter(|_| self.code.ends_in_cast()).or(arg.start);
            self.convert(ty, param)?;
            if branching {
                self.code.hold_value(target);
            }
        }
        if expand {
            let array = &method.params[fixed];
            let Type::Array(element, _) = array else {
                return Err("invalid varargs descriptor".into());
            };
            self.code.integer(args.len() as i32, self.pool);
            let allocated = self.allocated_varargs(method)?;
            let array = allocated.as_ref().unwrap_or(array);
            self.code.new_array(&array.descriptor(), self.pool)?;
            for (i, (arg, ty)) in args.enumerate() {
                self.code.op(0x59, 1);
                self.code.integer(i as i32, self.pool);
                if branching {
                    let array = Held::Value(array.clone());
                    self.code
                        .hold_below(vec![array.clone(), array, Held::Value(Type::Int)])?;
                }
                self.code.append_expression(arg.code)?;
                if let Some(read) = arg.erased_read {
                    self.coerce_read(&read, element)?;
                }
                self.value_start = arg.read.filter(|_| self.code.ends_in_cast()).or(arg.start);
                self.convert(ty, element)?;
                if branching {
                    self.code.release(3);
                }
                self.code.array_store(element);
            }
        }
        if branching {
            self.code.release(self.code.held_count() - held);
        }
        Ok(())
    }

    fn argument_start(&self, arg: &Expr, index: usize) -> Option<usize> {
        let at = self.argument_position(index);
        self.operand_start(arg, at, true).or_else(|| arg.start(at))
    }

    /// The array allocated for the varargs of `method` when its parameter has another erasure.
    pub(super) fn allocated_varargs(&self, method: &Candidate<'_>) -> Result<Option<Type>> {
        let (Some(array), Some((_, formal))) = (method.params.last(), method.method.params.last())
        else {
            return Ok(None);
        };
        if let Some(site) = self.fresh_array_site
            && self.call_parens.last() == Some(&Some(site.get()))
            && let Type::Array(..) = formal
        {
            // Erase the fresh variable, retaining the declared
            // dimensions of X[]... and higher-rank varargs.
            let mut rank = 0;
            let mut formal = formal;
            while let Type::Array(component, _) = formal {
                rank += 1;
                formal = component;
            }
            return Ok(Some(Type::Object("java/lang/Object".into()).array_of(rank)));
        }
        self.varargs_intersection_array(array, formal)
    }

    // A variable-first intersection erases to Object, but a class bound on X
    // can require Number[] (or Number[][] for X[]...). Use the same array
    // for allocation and stack maps. A factory supplying the callback
    // input keeps its declared interface erasure even when an outer call
    // forwards the result. Lambda results can still erase to Object.
    fn varargs_intersection_array(
        &self,
        mut actual: &Type,
        mut formal: &Type,
    ) -> Result<Option<Type>> {
        let mut rank = 0;
        while let (Type::Array(a, _), Type::Array(f, _)) = (actual, formal) {
            actual = a;
            formal = f;
            rank += 1;
        }
        if actual.variable_first()
            && let Type::Object(name) = formal.erased()
            && name != "java/lang/Object"
            && let Some(class) = self.classes.find(&name)?
            && (class.flags & INTERFACE == 0 || self.callback_input_site
                .is_some_and(|site| self.call_parens.last() == Some(&Some(site.get()))))
        {
            let bound = if class.flags & INTERFACE != 0
                && let Some(bounds) = formal.intersection_bounds()
                && bounds.len() > 1
            {
                let mut ordered = bounds.to_vec();
                types::order_intersection(self.classes, &mut ordered);
                ordered[0].erased()
            } else {
                Type::Object(name)
            };
            let first = actual.intersection_bounds().unwrap()[0].erased();
            let component = if types::assignable(self.classes, &first, &bound)? {
                first
            } else {
                bound
            };
            return Ok(Some(component.array_of(rank)));
        }
        Ok(None)
    }
}

fn returns_functional_at(lambda: &crate::syntax::Lambda, offset: usize) -> bool {
    let mut returns = Vec::new();
    match &lambda.body {
        LambdaBody::Value(value) => returns.push(&value.expr),
        LambdaBody::Block(body) => specificity::return_expressions(body, &mut returns),
    }
    returns.iter().any(|expr| {
        matches!(expr, Expr::Lambda(_) | Expr::MethodReference(..))
            && expr.functional_site() == Some(offset)
    })
}

/// The argument lists of the calls and diamonds, and the references, that yield `arg` or the result of a lambda.
fn result_sites(arg: &Expr, f: &mut impl FnMut(usize)) {
    specificity::all_results(arg, &mut |part| {
        let results = match part {
            Expr::Lambda(lambda) => specificity::lambda_results(lambda),
            _ => vec![part],
        };
        for result in results {
            specificity::all_results(result, &mut |part| {
                let site = match part {
                    Expr::Call(_, _, _, None, Some(site)) => Some(site.arguments),
                    Expr::New(_, args, true, _) => Some(args.offset),
                    Expr::MemberNew(_, new) if part.uses_diamond() && new.anonymous.is_none() => Some(new.args.offset),
                    Expr::MethodReference(_, _, site, _) => Some(*site),
                    _ => None,
                };
                if let Some(site) = site {
                    f(site);
                }
                true
            });
        }
        true
    });
}

#[test]
fn polymorphic_argument_types_distinguish_reference_and_numeric_conditionals() {
    let conditional = |yes: Expr, no: Expr| {
        Expr::Conditional(
            Box::new(Expr::Boolean(true)),
            Box::new(yes),
            Box::new(no),
            ConditionalSite {
                grouped: false,
                start: 0,
                condition: 0,
                question: 1,
                arms: [ConditionalArmSite {
                    start: 2,
                    value: 2,
                    grouped: false,
                    may_have_switch: false,
                }; 2],
            },
        )
    };
    with_test_context(|ctx| {
        let strings = conditional(Expr::String("a".into()), Expr::String("b".into()));
        assert_eq!(
            ctx.polymorphic_argument(0, &strings, None).unwrap(),
            Type::Object("java/lang/Object".into())
        );
        let ints = conditional(Expr::Int(1), Expr::Int(2));
        assert_eq!(ctx.polymorphic_argument(1, &ints, None).unwrap(), Type::Int);
    });
}
