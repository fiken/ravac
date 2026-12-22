//! Constraint-based type inference following JLS chapter 18.
//!
//! Inference variables are `Type::Inference`. They never leave this module: every result is
//! substituted with the resolved instantiation before it is returned.

use super::*;

mod applicability;
pub(super) use applicability::*;
mod bounds;
use bounds::*;
mod diagnostics;
pub(super) use diagnostics::*;
mod diamond;
pub(super) use diamond::*;
mod fresh;
mod functional;
pub(super) use functional::*;
mod joint;
pub(super) use joint::*;
mod memo;
pub(super) use memo::*;
mod pattern;
pub(super) use pattern::*;
mod reduce;
pub(super) use reduce::*;
mod resolve;
use crate::diagnostics::where_clauses::{Declaration, WhereClauses};
use crate::signature::{Bindings, formals, ty};

const MAX_STEPS: usize = 1_000_000;

fn object() -> Type {
    Type::Object("java/lang/Object".into())
}

/// Inference variable `index`.
fn inference(index: usize) -> Type {
    Type::Inference(u32::try_from(index).expect("too many inference variables"))
}

fn ivar(t: &Type) -> Option<usize> {
    match t {
        Type::Inference(index) => Some(*index as usize),
        _ => None,
    }
}

// Most bounds are either a direct inference variable or a simple class.
// Keep those cases inline when visiting the bounds of many variables.
#[inline]
fn visit(t: &Type, f: &mut impl FnMut(usize)) {
    match t {
        Type::Inference(i) => f(*i as usize),
        Type::Object(_) => {}
        _ => visit_nested(t, f),
    }
}

fn visit_nested(t: &Type, f: &mut impl FnMut(usize)) {
    match t {
        Type::Array(e, _) | Type::Extends(e) | Type::Super(e) => visit(e, f),
        Type::Parameterized(_, args) | Type::Intersection(args) => {
            args.iter().for_each(|a| visit(a, f));
        }
        Type::Member(outer, inner) => {
            visit(outer, f);
            visit(inner, f);
        }
        Type::Capture(c) => visit(&c.upper, f),
        _ => {}
    }
}

fn input_variables(params: &[Type]) -> Vec<usize> {
    let mut inputs = vec![];
    for param in params {
        visit(param, &mut |i| {
            if !inputs.contains(&i) {
                inputs.push(i);
            }
        });
    }
    inputs
}

pub(super) fn proper(t: &Type) -> bool {
    let mut found = false;
    visit(t, &mut |_| found = true);
    !found
}

fn substitute(t: &Type, values: &[Option<Type>]) -> Type {
    crate::syntax::map_inference(t, &mut |index| values.get(index as usize)?.clone())
}

pub(super) fn debug() -> bool {
    static DEBUG: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *DEBUG.get_or_init(|| std::env::var_os("RAVAC_INFER_DEBUG").is_some())
}

fn wildcard(t: &Type) -> bool {
    matches!(t, Type::Wildcard | Type::Extends(_) | Type::Super(_))
}

pub(super) fn wildcarded(t: &Type) -> bool {
    match t {
        Type::Parameterized(_, args) => args.iter().any(wildcard),
        Type::Member(outer, inner) => wildcarded(outer) || wildcarded(inner),
        _ => false,
    }
}

/// A class or interface type other than `Object`.
fn proper_class(t: &Type) -> bool {
    matches!(t, Type::Parameterized(..)) || matches!(t, Type::Object(_)) && !is_object(t)
}

pub(super) fn is_object(t: &Type) -> bool {
    matches!(t, Type::Object(n) if n == "java/lang/Object")
}

fn boxed(t: &Type) -> Option<Type> {
    types::wrapper(t).map(|(name, _)| Type::Object(name.into()))
}

enum ReturnError {
    Incompatible,
    Instantiated(usize, Vec<Type>),
}

#[derive(Clone)]
pub(super) struct Solver<'c, 'l, 'e> {
    classes: &'c Classes<'l>,
    vars: Vars,
    /// Use known parts of an incomplete bound when the arguments do not determine the type.
    incomplete_bounds: Option<Box<Vec<(usize, Type)>>>,
    /// Remaining cheap lookups paid for during one declared subtype bound.
    edge_credits: Option<u8>,
    steps: usize,
    // On a failed nested invocation, retain the full bounds in incorporation order.
    trace: Option<Box<BoundTrace<'c>>>,
    /// Set when applicability needed an unchecked conversion (JLS 18.5.2.1).
    unchecked: bool,
    unchecked_bounds: bool,
    /// The failure is javac's `checkCompatibleUpperBounds`, reported as is.
    upper_glb_failure: bool,
    /// An instantiation that fails an equality bound after `instantiateAsUninferredVars`.
    uninferred_failure: Option<Box<(Type, Vec<Type>)>>,
    /// A fresh variable of `instantiateAsUninferredVars` below one of its proper lower bounds.
    uninferred_lower: Option<Box<(Type, Vec<Type>)>>,
    /// Report the first fresh variable of the context that is below a lower bound.
    first_lower: bool,
    /// A fresh variable of `instantiateAsUninferredVars` whose bound has no glb.
    uninferred_upper: bool,
    /// Keep `Object` upper bounds, which javac lists in a bound error.
    keep_object: bool,
    /// Accept a raw lower bound of a parameterized upper bound without marking the
    /// invocation unchecked.
    quiet_raw_bounds: bool,
    /// Captures the enclosing message shows before the failure's own.
    capture_base: usize,
    applicability_only: bool,
    infer_captures: bool,
    /// Check a new bound against the proper bounds first, as javac's incorporation queue does.
    proper_first: bool,
    /// Compare the supertypes of type variables among the upper bounds too. Method inference
    /// leaves them out, where the order of checks decides the bound error.
    variable_supertypes: bool,
    /// The bound error of the first functional node that did not fit (`reduce_nodes`).
    node_failure: Option<String>,
    /// List declared bounds first, as javac does for a variable lifted into an enclosing
    /// invocation.
    declared_first: bool,
    /// The first variable lifted from a nested invocation during applicability: javac
    /// lists its declared bounds first.
    lifted_from: Option<usize>,
    captured_calls: Option<Vec<CapturedCall>>,
    /// Functional arguments of lifted invocations, reduced only once the enclosing
    /// invocation has contributed its own constraints (JLS 18.5.2.2).
    deferred: Vec<Deferred<'e>>,
    /// Remains true after reduction takes the deferred nodes from the queue.
    had_deferred: bool,
    /// The enclosing method's return type is independent of inference.
    fixed_result: bool,
    /// The variable and bound kinds of the first bound check that failed.
    failure: Option<(usize, Bound, Bound)>,
    /// Name prefix for fresh type variables of a second resolution attempt (JLS 18.4),
    /// unique to the call they stand for.
    fresh_prefix: Option<std::rc::Rc<str>>,
    /// Instantiate a failed node as javac's `instantiateAsUninferredVars` does, even without
    /// a prefix of its own.
    uninferred_nodes: bool,
    /// A diamond is solved again with fresh variables, which its own arguments have to allow.
    diamond_retry: bool,
    /// The call to lift is the result of a lambda.
    lambda_result: bool,
    /// The target bounds the result before a callback that waits for its inputs does.
    target_first: bool,
    /// Check a node instantiated with fresh variables against all its bounds, and fail with it.
    strict_nodes: bool,
    /// The call is an argument of a diamond, whose variables join the node too.
    diamond_argument: bool,
    /// A node kept its instantiations though javac would have failed with it.
    lenient: std::rc::Rc<std::cell::Cell<bool>>,
    /// Failed on upper bounds that only differ after a substitution, which javac never compares.
    uncompared: std::rc::Rc<std::cell::Cell<bool>>,
    /// Keeps of a nested call what its return type reaches, as javac does in overload
    /// resolution, and not what its implicit lambdas wait for.
    overload_phase: bool,
    /// A nested call was erased for an implicit lambda, which javac does only once it has
    /// selected the method.
    late_erasure: u32,
    /// Keep the bounds that a failed branch of a lambda result breaks.
    branch_failures: bool,
    // Check the varargs rank when an equality fixes the outer array component.
    check_array_rank: bool,
    /// Reduces with the JLS 18.5.2.2 driver.
    jls: bool,
    /// End of the last large replay that renumbered its variables.
    remapped_end: usize,
    /// The nested calls lifted into this bound set, with the methods they invoke.
    lifted_calls: Option<std::rc::Rc<LiftedCall>>,
    /// The variables that `minimize` drops, when their instantiations are needed.
    merges: Option<Box<Merges>>,
    /// The inference of nested calls with the outermost one, when their type arguments are wanted.
    recorded: Option<Box<joint::Recorded>>,
    /// Reducing a type argument containment, where javac allows no unchecked conversion.
    containment: bool,
    /// Types of typed arguments that stand for an inference variable of a nested call.
    nested_results: Vec<Type>,
    /// Typed arguments that stand for the bare result variable of a nested call, which javac
    /// bounds by the variable of their formal and so infers in the same graph node.
    nested_variables: Vec<Type>,
    /// The bound of `nested_variables` that failed the variable of the formal.
    nested_failure: Option<Type>,
    /// The argument being reduced, which orders the lower bounds it gives.
    position: Option<u32>,
    /// The methods whose type parameters the variables stand for, when a diagnostic names them.
    origins: Option<Vec<(std::ops::Range<usize>, Declaration<'c>)>>,
}

struct LiftedCall {
    site: usize,
    thrown: Box<[Type]>,
    method: usize,
    next: Option<std::rc::Rc<LiftedCall>>,
}

#[derive(Clone, Default)]
struct Merges {
    /// The argument list of each lifted invocation, with its variables.
    sites: Vec<(usize, std::ops::Range<usize>)>,
    /// Dropped variables with the variable that stands for each.
    kept: Vec<(usize, usize)>,
    /// Those that the invocation declaring them dropped.
    own: Vec<usize>,
    /// Variables below others by the containment of type arguments.
    contained: Vec<(usize, usize)>,
    /// Lower bounds that arguments give their variables directly.
    direct: Vec<(usize, Type, TypeInstance)>,
}

/// javac compares the bounds of variables by identity. This tells equal types of arguments apart.
#[derive(Clone, PartialEq)]
enum TypeInstance {
    /// The one of the class symbol.
    Symbol,
    /// The one that class files refer to.
    ClassFile,
    /// The one in the declaration of a variable or method.
    Declared(String),
    Expression(*const Expr),
}

type Outcome = std::result::Result<(), ()>;

impl<'c, 'l> Solver<'c, 'l, '_> {
    fn incomplete_bound(&self, id: usize) -> Option<&Type> {
        self.incomplete_bounds
            .as_ref()?
            .iter()
            .find(|(i, _)| *i == id)
            .map(|(_, ty)| ty)
    }

    fn new(classes: &'c Classes<'l>) -> Self {
        Self {
            classes,
            vars: Vars::default(),
            incomplete_bounds: None,
            edge_credits: None,
            steps: 0,
            trace: None,
            unchecked: false,
            unchecked_bounds: false,
            upper_glb_failure: false,
            uninferred_failure: None,
            uninferred_lower: None,
            first_lower: false,
            uninferred_upper: false,
            keep_object: false,
            variable_supertypes: false,
            quiet_raw_bounds: false,
            capture_base: 0,
            applicability_only: false,
            infer_captures: false,
            proper_first: false,
            node_failure: None,
            declared_first: false,
            lifted_from: None,
            captured_calls: None,
            deferred: vec![],
            had_deferred: false,
            fixed_result: false,
            failure: None,
            fresh_prefix: None,
            uninferred_nodes: false,
            target_first: false,
            diamond_retry: false,
            strict_nodes: false,
            diamond_argument: false,
            lenient: Default::default(),
            uncompared: Default::default(),
            lambda_result: false,
            overload_phase: false,
            late_erasure: 0,
            branch_failures: false,
            check_array_rank: false,
            jls: false,
            remapped_end: 0,
            nested_results: vec![],
            nested_variables: vec![],
            nested_failure: None,
            position: None,
            lifted_calls: None,
            merges: None,
            recorded: None,
            containment: false,
            origins: None,
        }
    }

    fn declare(&mut self, first: usize, owner: &Class, method: Option<&Method>) {
        if self.classes.plain_from_raw() {
            let scope = crate::diagnostics::notes::declare(Declaration(owner, method));
            for i in first..self.vars.len() {
                self.vars[i].declared = Some(scope);
            }
        }
    }

    /// Introduces one inference variable per formal type parameter, together with
    /// the bounds implied by their declarations (JLS 18.1.3).
    fn fresh<'a>(
        &mut self,
        formals: &[(&'a str, Vec<&'a str>)],
        outer: &Bindings<'a>,
        erroneous: &[usize],
        scoped: &types::ScopedBounds<'_>,
    ) -> Option<Bindings<'a>> {
        let mut vars = outer.clone();
        let first = self.vars.len();
        for (i, (name, _)) in formals.iter().enumerate() {
            vars.insert(
                name,
                inference(first + i),
            );
            self.vars.push(
                Var {
                    name: (*name).to_owned(),
                    ..Var::default()
                }
                .into(),
            );
        }
        for (i, (name, bounds)) in formals.iter().enumerate() {
            let var = vars[formals[i].0].clone();
            if erroneous.contains(&i) {
                let known = bounds
                    .iter()
                    .enumerate()
                    .map(|(j, b)| scoped.read(self.classes, name, j, b, &vars))
                    .collect::<Option<Vec<_>>>()?;
                self.incomplete_bounds
                    .get_or_insert_with(Default::default)
                    .push((first + i, Type::from_bounds(known)));
                continue;
            }
            let mut any = false;
            for (j, bound) in bounds.iter().enumerate() {
                let bound = scoped.read(self.classes, name, j, bound, &vars)?;
                if is_object(&bound) && bounds.len() == 1 {
                    continue;
                }
                any = true;
                // Incorporate declared dependencies after the invocation's own argument bounds.
                if self.trace.is_some() && ivar(&bound).is_some() {
                    self.vars[first + i].upper.push(bound);
                } else {
                    self.declare_bound(|s| s.subtype(&var, &bound)).ok()?;
                }
            }
            if !any {
                self.subtype(&var, &object()).ok()?;
            }
            let var = &mut self.vars[first + i];
            var.declared_upper_count = bounds.len().min(var.upper.len());
        }
        Some(vars)
    }

    fn declare_bound(&mut self, f: impl FnOnce(&mut Self) -> Outcome) -> Outcome {
        let previous = self.edge_credits.replace(0);
        let result = f(self);
        self.edge_credits = previous;
        result
    }

    fn incorporate_declared(&mut self, vars: std::ops::Range<usize>) -> Option<()> {
        for i in vars {
            for j in 0..self.vars[i].declared_upper_count {
                if let Some(upper) = ivar(&self.vars[i].upper[j]) {
                    let variable = inference(i);
                    self.declare_bound(|s| s.add_lower(upper, variable)).ok()?;
                }
            }
        }
        Some(())
    }

    fn mark_throws(&mut self, t: &Type) {
        if let Some(i) = ivar(t) {
            self.vars[i].throws = true;
        }
    }

    fn step(&mut self) -> Outcome {
        self.steps += 1;
        if self.steps > MAX_STEPS {
            Err(())
        } else {
            Ok(())
        }
    }
}

struct MethodType {
    params: Vec<Type>,
    result: Type,
    thrown: Vec<Type>,
}

impl<'e> Solver<'_, '_, 'e> {
    /// Records that the variables from `first` on are declared in a class file, if `owner` is.
    fn mark_binary(&mut self, first: usize, owner: &Class) {
        if owner.source.is_none() {
            for i in first..self.vars.len() {
                self.vars[i].binary = true;
            }
        }
    }

    /// Introduces inference variables for the type parameters of `method`, a member
    /// of `owner` accessed through `receiver`, and returns its type in their terms.
    fn method_type(
        &mut self,
        owner: &Class,
        receiver: Option<&Type>,
        method: &Method,
    ) -> Option<MethodType> {
        let (formals, signature) = formals(method.binary_signature.as_deref()?)?;
        let mut outer = types::receiver_bindings(self.classes, owner, receiver)?;
        for (name, _) in &formals {
            outer.remove(name);
        }
        let first = self.vars.len();
        let vars = self.fresh(
            &formals,
            &outer,
            owner.erroneous_formals(Some(method)),
            &types::ScopedBounds::method(self.classes, owner, method, receiver),
        )?;
        self.mark_binary(first, owner);
        self.declare(first, owner, Some(method));
        let traced = self.trace.is_some()
            && (self.classes.where_clauses.get() || self.classes.disambiguate_tvars.get());
        if (traced || self.origins.is_some())
            && let Some(owner) = self.classes.find(&owner.name).ok().flatten()
            && let Some(method) = owner.methods.iter().find(|m| std::ptr::eq(*m, method))
        {
            let entry = (first..self.vars.len(), Declaration(owner, Some(method)));
            if let Some(origins) = &mut self.origins {
                origins.push(entry.clone());
            }
            if traced && let Some(trace) = &mut self.trace {
                trace.methods.push(entry);
            }
        }
        let (parameters, result) = signature.strip_prefix('(')?.split_once(')')?;
        let mut rest = parameters;
        let mut params = vec![];
        while !rest.is_empty() {
            params.push(ty(&mut rest, &vars)?);
        }
        let mut parts = result.split('^');
        let mut ret = parts.next()?;
        let mut result = ty(&mut ret, &vars)?;
        generics::specialize_method(
            self.classes,
            owner,
            receiver,
            method,
            &vars,
            &mut params,
            &mut result,
        );
        if first == 0 {
            self.fixed_result = proper(&result);
        } else if let Some(i) = ivar(&result)
            && i >= first && self.declared_parent(i).is_some()
            && params.iter().all(|p| ivar(p).is_some())
        {
            self.vars[i].direct_dependent_result = true;
        }
        if let [Type::Parameterized(_, args)] = params.as_slice()
            && proper(&result)
            && let [Type::Super(t)] = args.as_slice()
            && let Some(i) = ivar(t)
            && i >= first && self.vars[i].declared_upper_count == 1
        {
            self.vars[i].projected_capture = true;
        }
        let thrown = parts
            .map(|mut t| ty(&mut t, &vars))
            .collect::<Option<Vec<_>>>()?;
        for t in &thrown {
            self.mark_throws(t);
        }
        Some(MethodType {
            params,
            result,
            thrown,
        })
    }
}

impl<'e> Solver<'_, '_, 'e> {
}

impl Context<'_, '_> {
    /// The type of the receiver of an invocation, which is typed standalone.
    pub(super) fn receiver_type(&self, base: &Expr) -> Option<Type> {
        self.memo(std::ptr::from_ref(base) as usize, "receiver", &[], || {
            let mut pool = Pool::default();
            self.type_probe(&mut pool).expr(base).ok()
        })
    }

    /// The standalone type of an argument expression, with `#name` placeholders for
    /// the type parameters of a generic call that its arguments leave open. Cached
    /// per expression and scope so that nested calls are not re-typed exponentially.
    pub(super) fn evidence(&self, arg: &Expr) -> Option<Type> {
        self.memo(std::ptr::from_ref(arg) as usize, "evidence", &[], || {
            let mut pool = Pool::default();
            self.type_probe(&mut pool)
                .invocation_expr(arg, CallContext::Evidence)
                .ok()
        })
    }
}

/// `FRESH_VARIABLE` followed by `suffix`, shared by the solvers on this thread.
fn fresh_prefix(suffix: &'static str) -> std::rc::Rc<str> {
    thread_local! {
        static PREFIXES: std::cell::RefCell<Vec<(&'static str, std::rc::Rc<str>)>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }
    PREFIXES.with_borrow_mut(|prefixes| {
        if let Some((_, prefix)) = prefixes.iter().find(|(s, _)| *s == suffix) {
            return prefix.clone();
        }
        let prefix: std::rc::Rc<str> = [crate::syntax::FRESH_VARIABLE, suffix].concat().into();
        prefixes.push((suffix, prefix.clone()));
        prefix
    })
}
