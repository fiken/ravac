//! Types and constant values of nested operations.
//!
//! Compiling an operation asks for the type and the constant value of its operands first. An operand
//! that is an operation asks the same of its own operands, so both are kept per operation.

use super::*;
use crate::constant::{self, Constant};
use std::{
    cell::Cell,
    hash::{Hash, Hasher},
};

/// The address and position of an operation and a hash of the state it depends on. The position
/// tells it from a later temporary copy of another operation at the same address.
pub(super) type Key = (usize, usize, u64);

#[derive(Default)]
pub(super) struct Operations {
    types: HashMap<Key, Typing>,
    constants: HashMap<Key, Option<Constant>>,
}

#[derive(Clone)]
struct Typing {
    result: Result<Type>,
    effects: Effects,
}

/// What typing an expression in a probe leaves behind besides its value.
#[derive(Clone, Default)]
struct Effects {
    failed_value_site: Option<usize>,
    class_path_value: Option<ClassPathValue>,
    loose_applicability: bool,
    unchecked_argument: bool,
    /// Collected only where the caller collects them.
    thrown: Option<Vec<Thrown>>,
}

/// Hashes the upper bounds of captured types, which their identity omits.
fn hash_captured_bounds(ty: &Type, hasher: &mut impl Hasher) {
    match ty {
        Type::Capture(captured) => captured.upper.hash(hasher),
        Type::Array(ty, _) | Type::Super(ty) | Type::Extends(ty) => {
            hash_captured_bounds(ty, hasher);
        }
        Type::Member(outer, inner) => {
            hash_captured_bounds(outer, hasher);
            hash_captured_bounds(inner, hasher);
        }
        Type::Intersection(types) | Type::Parameterized(_, types) => {
            for ty in types {
                hash_captured_bounds(ty, hasher);
            }
        }
        _ => {}
    }
}

impl Context<'_, '_> {
    fn operations(&self) -> std::cell::RefMut<'_, Operations> {
        let probes = self.probes.get_or_init(Default::default);
        std::cell::RefMut::map(probes.borrow_mut(), |probes| &mut probes.operations)
    }

    /// Whether only the type of an expression matters, not its code or diagnostics.
    pub(super) fn speculative(&self) -> bool {
        self.probing_types && self.diagnostics.is_none() && !self.pool.emitting
    }

    /// The key of a nested operation, if its speculative type depends only on the state hashed.
    pub(super) fn typing_key(&self, expr: &Expr) -> Option<Key> {
        let site = match expr {
            // Probing each overload revisits constructor calls in conditional
            // arguments. A non-diamond allocation has no target type.
            Expr::New(_, args, false, _) => args.offset,
            Expr::Call(_, _, args, _, Some(site)) if self.speculative()
                && args.iter().any(|arg| matches!(arg, Expr::Conditional(..) | Expr::Switch(_))
                    || matches!(arg, Expr::Lambda(l) if !l.explicit_types.is_empty()
                        && matches!(l.body, LambdaBody::Block(_)))) =>
            {
                site.arguments
            }
            _ => expr.nested_operation_site()?,
        };
        Some((std::ptr::from_ref(expr) as usize, site, self.typing_scope()?))
    }

    /// Inference and evidence probes can revisit the same branch for each
    /// overload, and comparing two overloads types the results of a lambda for each of them.
    /// None takes a target type, but their results may differ.
    pub(super) fn invocation_key(&self, expr: &Expr, context: CallContext) -> Option<Key> {
        if !matches!(
            context,
            CallContext::Infer | CallContext::Evidence | CallContext::Standalone(_)
        ) || !matches!(expr, Expr::Call(..))
        {
            return None;
        }
        let (address, site, scope) = self.typing_key(expr)?;
        let mut hasher = crate::hash::FxHasher::default();
        scope.hash(&mut hasher);
        std::mem::discriminant(&context).hash(&mut hasher);
        if let CallContext::Standalone(site) = context {
            site.hash(&mut hasher);
        }
        Some((address, site, hasher.finish()))
    }

    /// The key of a switch typed on its own, or as an argument without its target.
    pub(super) fn switch_typing_key(&self, switch: &Switch, argument: bool) -> Option<Key> {
        let address = std::ptr::from_ref(switch) as usize + usize::from(argument);
        Some((address, switch.offset, self.typing_scope()?))
    }

    /// Hashes the state speculative typing depends on in a probe without special inputs or outputs.
    #[inline(never)]
    fn typing_scope(&self) -> Option<u64> {
        if !self.speculative()
            || self.probing_assignments
            || self.observe.is_some()
            || self.initializing.is_some()
            || self.inferring.is_some()
            || self.failed_value_site.is_some()
            || self.type_test_read.is_some()
            || self.guard_locals.is_some()
            || self.nested_argument_reason.is_some()
            || self.own_result
            || self.super_leak
            || matches!(self.lambda_receivers, references::ReceiverUses::Observe(_))
        {
            return None;
        }
        let mut hasher = crate::hash::FxHasher::default();
        self.method.name.hash(&mut hasher);
        (
            std::ptr::from_ref(self.class) as usize,
            self.method.flags,
            self.before_super,
            self.recover_ambiguous_calls,
            self.branch_call_errors.is_some(),
            self.initializing_field.is_some(),
            self.code.empty_stack(),
            self.constants_in_scope(),
            (self.fixed_generic_argument, self.generic_overload, self.array_target, self.nested_inference()),
        )
            .hash(&mut hasher);
        for (name, ty) in self.locals.iter() {
            name.hash(&mut hasher);
            ty.hash(&mut hasher);
            hash_captured_bounds(ty, &mut hasher);
        }
        Some(hasher.finish())
    }

    /// Types an operation in a probe, which leaves only its value on the stack, at most once.
    /// Not inlined, to keep the stack frames of nested operations small.
    #[inline(never)]
    pub(super) fn typed_once(
        &mut self,
        key: Key,
        compute: impl FnOnce(&mut Self) -> Result<Type>,
    ) -> Result<Type> {
        if let Some(result) = self.known_type(&key) {
            return result;
        }
        let constants = self.local_constants.len();
        let anonymous = self.anonymous_parents.len();
        let before = self.take_effects();
        let result = compute(self);
        let effects = self.take_effects();
        self.leave(&before);
        self.leave(&effects);
        // This probe binds the superclass of an anonymous class that the type may mention.
        let closed = self.anonymous_parents.len() == anonymous
            || matches!(&result, Ok(ty) if !ty.reference());
        // Branch probes collect plain invocation errors. A cache hit must
        // never skip a diagnostic, so keep only clean probes in this mode.
        if closed && !self.super_leak && self.local_constants.len() == constants
            && self.branch_call_errors.as_ref().is_none_or(Vec::is_empty)
        {
            let typing = Typing {
                result: result.clone(),
                effects,
            };
            self.operations().types.insert(key, typing);
        }
        result
    }

    #[inline(never)]
    fn known_type(&mut self, key: &Key) -> Option<Result<Type>> {
        let known = self.operations().types.get(key).cloned()?;
        if known.effects.thrown.is_none() && self.thrown.is_some() {
            return None;
        }
        if let Ok(ty) = &known.result
            && *ty != Type::Void
        {
            self.code.default_value(ty);
        }
        self.leave(&known.effects);
        Some(known.result)
    }

    fn take_effects(&mut self) -> Effects {
        Effects {
            failed_value_site: self.failed_value_site.take(),
            class_path_value: self.class_path_value.take(),
            loose_applicability: std::mem::take(&mut self.loose_applicability),
            unchecked_argument: std::mem::take(&mut self.unchecked_argument),
            thrown: self.thrown.as_mut().map(std::mem::take),
        }
    }

    fn leave(&mut self, effects: &Effects) {
        self.failed_value_site = effects.failed_value_site;
        self.class_path_value = effects.class_path_value.clone();
        self.loose_applicability |= effects.loose_applicability;
        self.unchecked_argument |= effects.unchecked_argument;
        if let (Some(events), Some(thrown)) = (&mut self.thrown, &effects.thrown) {
            for event in thrown {
                if !events.contains(event) {
                    events.push(event.clone());
                }
            }
        }
    }

    /// Keeps the types of the `&&` and `||` operands of a condition just typed, which compile to
    /// jumps instead of values.
    pub(super) fn keep_conditions(&mut self, expr: &Expr, (_, _, scope): Key) {
        if self.failed_value_site.is_some() || self.loose_applicability || self.unchecked_argument
            || self.branch_call_errors.as_ref().is_some_and(|errors| !errors.is_empty())
        {
            return;
        }
        let mut pending = vec![expr];
        while let Some(expr) = pending.pop() {
            let (Expr::And(a, b, _) | Expr::Or(a, b, _)) = expr else {
                continue;
            };
            for operand in [&**a, &**b] {
                if matches!(operand, Expr::And(..) | Expr::Or(..))
                    && let Some(site) = operand.nested_operation_site()
                {
                    let key = (std::ptr::from_ref(operand) as usize, site, scope);
                    self.operations().types.entry(key).or_insert(Typing {
                        result: Ok(Type::Boolean),
                        effects: Effects::default(),
                    });
                    pending.push(operand);
                }
            }
        }
    }

    /// The numbers of constant locals and of those that are not definitely assigned.
    fn constants_in_scope(&self) -> (usize, usize) {
        let unassigned = self
            .local_constants
            .keys()
            .filter(|name| self.finals.unassigned.contains(*name))
            .count();
        (self.local_constants.len(), unassigned)
    }

    /// Hashes the state that decides which names are constants in an expression.
    pub(super) fn constant_scope(&self) -> u64 {
        let mut hasher = crate::hash::FxHasher::default();
        (
            self.locals.len(),
            self.constants_in_scope(),
            (self.fixed_generic_argument, self.generic_overload, self.array_target),
            self.initializing.is_some(),
            self.initializing_field.map(|f| std::ptr::from_ref(f) as usize),
            self.in_initializer_block,
            self.initializer_static,
            self.before_super,
            self.method.flags & STATIC,
        )
            .hash(&mut hasher);
        hasher.finish()
    }

    /// Evaluates `expr` and its nested operations, each at most once. `effects` counts possible
    /// warnings, for which an operation must be evaluated again.
    pub(super) fn folded(
        &self,
        expr: &Expr,
        scope: u64,
        effects: &Cell<usize>,
        field: &impl Fn(&Expr) -> Result<Option<Constant>>,
        cast: &impl Fn(&Type, &Expr, CastSite),
    ) -> Result<Option<Constant>> {
        let evaluate = || {
            constant::evaluate_node(expr, field, cast, &|operand| {
                self.folded(operand, scope, effects, field, cast)
            })
        };
        let Some(site) = expr.nested_operation_site() else {
            return evaluate();
        };
        let key = (std::ptr::from_ref(expr) as usize, site, scope);
        if let Some(known) = self.operations().constants.get(&key) {
            return Ok(known.clone());
        }
        let before = effects.get();
        let value = evaluate()?;
        // A string is as long as all its operands, so keeping one per level would grow the memo
        // quadratically.
        if effects.get() == before && !matches!(value, Some(Constant::Text(_))) {
            self.operations().constants.insert(key, value.clone());
        }
        Ok(value)
    }
}
