//! Calls that javac infers together with the outermost invocation they are nested in.

use super::*;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

/// How the generic calls of an expression are inferred.
#[derive(Clone, Default)]
pub(super) enum Joint {
    /// Each is the outermost call of its expression.
    #[default]
    Outermost,
    /// The call with the argument list at this offset is the outermost one and supplies their targets.
    Nested(usize),
    /// With the type arguments found for the outermost call.
    Solved(Rc<infer::JointTypes>),
}

/// Calls that only compile with the types found for all calls nested in them at once, by module,
/// class and argument list. Compiling a body has side effects, so finding one runs the round again.
static CALLS: Mutex<Vec<(String, String, usize, Solution)>> = Mutex::new(Vec::new());
static MODULE: Mutex<String> = Mutex::new(String::new());
static COUNT: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone, Copy, PartialEq)]
enum Solution {
    Usable,
    /// Generating code with it fails too. The round after reports the errors without it.
    Rejected,
}

pub fn count() -> usize {
    COUNT.load(Ordering::Relaxed)
}

/// The module of the classes that compile from now on.
pub fn enter_module(name: &str) {
    name.clone_into(&mut MODULE.lock().unwrap());
}

fn solution(class: &Class, site: usize) -> Option<Solution> {
    if count() == 0 {
        return None;
    }
    let module = MODULE.lock().unwrap();
    let calls = CALLS.lock().unwrap();
    calls.iter().rev().find(|(m, c, s, _)| *s == site && *c == class.name && *m == *module).map(|(.., s)| *s)
}

fn record(class: &Class, site: usize, solution: Solution) {
    let module = MODULE.lock().unwrap().clone();
    CALLS.lock().unwrap().push((module, class.name.clone(), site, solution));
    COUNT.fetch_add(1, Ordering::Relaxed);
}

/// The types of the calls that a joint solution recovers, or `None` where it fails. Typing a call again
/// in the same scope, as each enclosing call does, must not solve it again.
pub(super) type Recovered = Rc<RefCell<HashMap<(usize, u64), Option<Type>>>>;

struct State {
    diagnostics: usize,
    attribution: usize,
    failure: bool,
    depth: (i32, usize),
    locals: usize,
    failed_value: Option<usize>,
    hidden_duplicates: usize,
    site: usize,
}

impl Context<'_, '_> {
    /// Whether a result of `arg` is a call with callbacks that the enclosing invocation infers with its own
    /// types, an implicit lambda, or a reference whose result is captured in that inference.
    pub(super) fn nested_call(&self, arg: &Expr) -> bool {
        !specificity::all_results(arg, &mut |part| match part {
            Expr::Call(_, _, args, None, _) => !args.iter().any(|arg| self.nested_call(arg)),
            Expr::Lambda(lambda) => !infer::implicit_lambda(part) && !specificity::lambda_results(lambda)
                .iter()
                .any(|result| infer::has_implicit_call_result(result) || self.nested_reference(result)),
            Expr::MethodReference(base, name, ..) => !self.captured_reference(base, name),
            _ => true,
        })
    }

    fn nested_reference(&self, arg: &Expr) -> bool {
        !specificity::all_results(arg, &mut |part| match part {
            Expr::MethodReference(base, name, ..) => !self.captured_reference(base, name),
            Expr::Lambda(lambda) => !specificity::lambda_results(lambda).iter().any(|result| self.nested_reference(result)),
            _ => true,
        })
    }

    pub(super) fn nested_inference(&self) -> bool {
        matches!(self.joint, Joint::Nested(_))
    }

    /// Whether the innermost call being compiled is the outermost one that is inferred.
    pub(super) fn outermost_inference(&self) -> bool {
        matches!((&self.joint, self.call_parens.last()), (Joint::Nested(outer), Some(Some(call))) if outer == call)
    }

    /// Whether the type arguments of calls come from the inference of the outermost one.
    pub(super) fn solved(&self) -> bool {
        matches!(self.joint, Joint::Solved(_))
    }

    /// Whether the method reference at `offset` was checked with the variables of the calls that are solved.
    pub(super) fn solved_reference(&self, offset: usize) -> bool {
        matches!(&self.joint, Joint::Solved(calls) if calls.contains_key(&offset))
    }

    /// Compiles a statement of a lambda body, or a receiver, apart from the enclosing inference.
    pub(super) fn outermost<T>(&mut self, compile: impl FnOnce(&mut Self) -> T) -> T {
        let outer = std::mem::take(&mut self.joint);
        let result = compile(self);
        self.joint = outer;
        result
    }

    /// Keeps the overload that the joint inference chose for the call.
    pub(super) fn retain_solved_overload(&self, candidates: &mut Vec<calls::Candidate<'_>>, site: Option<CallSite>) {
        if let Joint::Solved(calls) = &self.joint
            && let Some(call) = site.and_then(|s| calls.get(&s.arguments))
        {
            candidates.retain(|m| std::ptr::eq(m.method, call.method));
            candidates.iter_mut().for_each(|m| m.fix_arity(call.expanded));
        }
    }

    fn call_state(&self, site: usize) -> State {
        State {
            diagnostics: self.diagnostic_count(),
            attribution: self.classes.plain_attr.borrow().len(),
            failure: self.classes.plain_failure.borrow().is_some(),
            depth: self.code.operands(),
            locals: self.locals.len(),
            failed_value: self.failed_value_site,
            hidden_duplicates: self.classes.hidden_duplicates.get(),
            site,
        }
    }

    /// Whether a call compiled since `before` without errors, with a result that fits its target.
    fn call_succeeded(&self, before: &State, result: &Result<Type>, context: CallContext) -> bool {
        result.as_ref().is_ok_and(|actual| match context {
            CallContext::Target(target) => self.convertible(actual, target, true).unwrap_or(true),
            _ => true,
        }) && !self.forced_target_errors.contains(&before.site)
            && self.diagnostic_count() == before.diagnostics
            && self.classes.hidden_duplicates.get() == before.hidden_duplicates
            && self.classes.plain_attr.borrow().len() == before.attribution
            && self.classes.plain_failure.borrow().is_some() == before.failure
    }

    /// Replaces what a failed call left with a value of its type.
    fn recover_call(&mut self, before: &State, ty: &Type) {
        if let Some(diagnostics) = &mut self.diagnostics {
            diagnostics.truncate(before.diagnostics);
        }
        self.classes.plain_attr.borrow_mut().truncate(before.attribution);
        if !before.failure {
            self.classes.plain_failure.take();
        }
        self.forced_target_errors.remove(&before.site);
        self.target_errors.remove(&before.site);
        self.truncate_locals(before.locals);
        self.failed_value_site = before.failed_value;
        self.code.reset_operands(before.depth);
        if *ty != Type::Void {
            self.code.default_value(ty);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn target_call(
        &mut self,
        receiver: Option<&Expr>,
        name: &str,
        args: &[Expr],
        types: Option<&InvocationTypes>,
        site: Option<CallSite>,
        context: CallContext,
    ) -> Result<Type> {
        let Some(offset) = site.map(|s| s.arguments).filter(|_| !args.is_empty() || self.solved()) else {
            return self.resolved_call(receiver, name, args, types, site, context);
        };
        if types.is_some() {
            return self.outermost(|s| s.resolved_call(receiver, name, args, types, site, context));
        }
        let outer = match context {
            CallContext::Discard | CallContext::LocalInitializer => std::mem::take(&mut self.joint),
            _ => self.joint.clone(),
        };
        let restore = outer.clone();
        let result = self.outermost_call(receiver, name, args, site, context, outer, offset);
        self.joint = restore;
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn outermost_call(
        &mut self,
        receiver: Option<&Expr>,
        name: &str,
        args: &[Expr],
        site: Option<CallSite>,
        context: CallContext,
        joint: Joint,
        offset: usize,
    ) -> Result<Type> {
        match &joint {
            Joint::Nested(_) => return self.resolved_call(receiver, name, args, None, site, context),
            Joint::Solved(calls) if let Some(call) = calls.get(&offset).cloned() => {
                let types = call.types.explicit().map(|_| &call.types);
                let actual = self.resolved_call(receiver, name, args, types, site, context)?;
                return Ok(match context {
                    CallContext::Target(target) => infer::solved_result(self, actual, target),
                    _ => actual,
                });
            }
            // The solver typed an argument apart from the call it is nested in.
            Joint::Solved(_) if matches!(context, CallContext::Target(_)) && !self.argument_frames.is_empty()
                && infer::invoked_methods(self, receiver, name, args)
                    .is_some_and(|(_, methods)| methods.iter().any(|m| m.generic())) =>
            {
                return Err("argument without solved type arguments".into());
            }
            _ => {}
        }
        self.joint = Joint::Nested(offset);
        // Apart from the joint inference, a type variable can stand for one still being inferred.
        let variable = matches!(context, CallContext::Target(Type::Variable(..)));
        if matches!(context, CallContext::Evidence | CallContext::ReferenceResult(_))
            || !variable && !args.iter().any(|arg| self.nested_call(arg))
        {
            return self.resolved_call(receiver, name, args, None, site, context);
        }
        let emitting = self.pool.emitting && !self.probing_types;
        let known = solution(self.class, offset);
        let before = self.call_state(offset);
        let recovered = known == Some(Solution::Usable) && !emitting
            && matches!(self.recovered().borrow().get(&self.recovery_key(offset, context)), Some(Some(_)));
        if known == Some(Solution::Usable) && !recovered
            && let Some(result) = self.solved_call(receiver, name, args, site, context, offset)
        {
            let succeeded = self.call_succeeded(&before, &result, context);
            if emitting && !succeeded {
                record(self.class, offset, Solution::Rejected);
            }
            if !emitting && succeeded && let Ok(actual) = &result {
                self.recovered().borrow_mut().insert(self.recovery_key(offset, context), Some(actual.clone()));
            }
            return result;
        }
        let rounds = count();
        let result = self.resolved_call(receiver, name, args, None, site, context);
        if known.is_some() && !recovered || count() != rounds || self.call_succeeded(&before, &result, context) {
            return result;
        }
        self.recover_with_solution(receiver, name, args, site, context, before).unwrap_or(result)
    }

    fn recovered(&self) -> Recovered {
        self.probes.get_or_init(Default::default).borrow().recovered.clone()
    }

    fn recovery_key(&self, site: usize, context: CallContext) -> (usize, u64) {
        let target = match context {
            CallContext::Target(target) => Some(target),
            _ => None,
        };
        let kind = (std::mem::discriminant(&context), self.inferred_call, self.inferred_lambda);
        self.memo_key(site, (kind, self.before_super, self.recover_ambiguous_calls, &self.catches), &[target])
    }

    /// Replaces the failed call since `before` if it compiles with a joint solution.
    #[inline(never)]
    fn recover_with_solution(
        &mut self,
        receiver: Option<&Expr>,
        name: &str,
        args: &[Expr],
        site: Option<CallSite>,
        context: CallContext,
        before: State,
    ) -> Option<Result<Type>> {
        let emitting = self.pool.emitting && !self.probing_types;
        let mut pool = Pool::default();
        let mut probe = self.type_probe(&mut pool);
        probe.locals.truncate(before.locals);
        let key = probe.recovery_key(before.site, context);
        let recovered = probe.recovered();
        let known = recovered.borrow().get(&key).cloned();
        let actual = known.unwrap_or_else(|| {
            let errors = probe.call_state(before.site);
            let solved = probe.solved_call(receiver, name, args, site, context, before.site);
            let actual = solved.filter(|r| probe.call_succeeded(&errors, r, context)).and_then(Result::ok);
            recovered.borrow_mut().insert(key, actual.clone());
            actual
        })?;
        if emitting {
            record(self.class, before.site, Solution::Usable);
        }
        self.recover_call(&before, &actual);
        Some(Ok(actual))
    }

    #[inline(never)]
    fn solved_call(
        &mut self,
        receiver: Option<&Expr>,
        name: &str,
        args: &[Expr],
        site: Option<CallSite>,
        context: CallContext,
        offset: usize,
    ) -> Option<Result<Type>> {
        let target = match context {
            CallContext::Target(target) => Some(target),
            _ => None,
        };
        self.joint = Joint::Solved(Default::default());
        let fresh = probes::LambdaProbes::with_recovered(self.recovered());
        let probes = std::mem::replace(&mut self.probes, fresh.into());
        let calls = infer::joint_types(self, receiver, name, args, target, offset);
        let result = calls.map(|calls| {
            let call = calls.get(&offset).cloned();
            self.joint = Joint::Solved(Rc::new(calls));
            let types = call.as_ref().map(|c| &c.types).filter(|t| t.explicit().is_some());
            self.resolved_call(receiver, name, args, types, site, context)
        });
        self.probes = probes;
        self.joint = Joint::Nested(offset);
        result
    }
}
