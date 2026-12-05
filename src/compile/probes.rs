use super::*;
use std::{
    cell::{OnceCell, RefCell},
    rc::Rc,
};

pub(super) type Shared = OnceCell<Rc<RefCell<LambdaProbes>>>;

#[derive(Default)]
pub(super) struct AnonymousParents<'a>(Vec<(&'a Anonymous, Option<Type>)>);

impl<'a> AnonymousParents<'a> {
    pub(super) fn bind(&mut self, class: &'a Anonymous, parent: Type) {
        self.0
            .push((class, class.probed_parent.replace(Some(parent))));
    }
}

impl Drop for AnonymousParents<'_> {
    fn drop(&mut self) {
        for (class, previous) in self.0.drain(..).rev() {
            class.probed_parent.replace(previous);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ReturnMode {
    All,
    Inference,
    Standalone,
    Shape,
    Pertinence,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum ValueBlock {
    Compatible,
    FallsThrough,
    BareReturn,
}

#[derive(Clone)]
pub(super) struct LambdaReturns {
    pub mode: ReturnMode,
    pub block: ValueBlock,
    pub deferred: bool,
    pub types: Vec<Type>,
    pub diamonds: Vec<infer::ReturnedDiamond>,
}

#[derive(PartialEq, Eq)]
pub(super) enum Query {
    Returns(Vec<Type>, Vec<String>, ReturnMode),
    Accepts(Type),
}

#[derive(PartialEq, Eq)]
pub(super) struct ProbeInputs {
    query: Query,
    locals: Vec<(String, Type)>,
    local_constants: HashMap<String, Literal>,
    before_super: bool,
    finals: FinalAssignments,
    catches: Vec<String>,
    method_name: String,
    flags: u16,
    ret: Type,
    params: Vec<(String, Type)>,
    final_params: HashSet<String>,
    exceptions: Vec<String>,
}

type Cache<T> = HashMap<usize, Vec<(ProbeInputs, T)>>;

#[derive(Default)]
pub(super) struct LambdaProbes {
    recovery: Shared,
    pub(super) returns: Cache<Option<LambdaReturns>>,
    pub(super) accepts: Cache<bool>,
    pub(super) diamonds: HashMap<(usize, u64), Result<Option<infer::Diamond>>>,
    pub(super) evidence: HashMap<(usize, u64), Option<Type>>,
    pub(super) typed: HashMap<(usize, u64), Result<Type>>,
}

fn contains_capture(ty: &Type) -> bool {
    match ty {
        Type::Capture(_) => true,
        Type::Variable(_, t) => contains_capture(t),
        Type::Array(t) | Type::Super(t) | Type::Extends(t) => contains_capture(t),
        Type::Member(owner, t) => contains_capture(owner) || contains_capture(t),
        Type::Intersection(ts) | Type::Parameterized(_, ts) => ts.iter().any(contains_capture),
        _ => false,
    }
}

impl<'a> Context<'a, '_> {
    pub(super) fn accepts_target(&self, arg: &Expr, target: &Type) -> bool {
        let check = || {
            self.type_probe(&mut Pool::default())
                .checked_expr(arg, target)
                .is_ok()
        };
        match arg {
            Expr::Lambda(lambda) => self.probe_lambda(
                lambda,
                Query::Accepts(target.clone()),
                |p| &mut p.accepts,
                check,
            ),
            _ => check(),
        }
    }

    pub(super) fn recover_lambda_targets(&self, arg: &Expr, targets: &mut Vec<&Type>) {
        let mut pool = Pool::default();
        let probe = self.recovery_probe(&mut pool);
        targets.retain(|target| probe.accepts_target(arg, target));
    }

    pub(super) fn recovery_probe<'b>(&'b self, pool: &'b mut Pool) -> Context<'a, 'b> {
        let mut probe = self.type_probe(pool);
        // Gjenopprettede kall kan få andre typer enn i en vanlig anvendelighetsprøve.
        let ordinary = self.probes.get().unwrap().borrow();
        ordinary.recovery.get_or_init(Default::default);
        probe.probes = ordinary.recovery.clone();
        probe.recover_ambiguous_calls = true;
        probe
    }

    pub(super) fn probe_lambda<T: Clone>(
        &self,
        lambda: &Lambda,
        query: Query,
        cache: fn(&mut LambdaProbes) -> &mut Cache<T>,
        compute: impl FnOnce() -> T,
    ) -> T {
        // Capture identity omits the inferred upper bound, which can differ between probes.
        let captures = match &query {
            Query::Returns(params, ..) => params.iter().any(contains_capture),
            Query::Accepts(target) => contains_capture(target),
        };
        if captures
            || contains_capture(&self.method.ret)
            || self
                .locals
                .iter()
                .chain(&self.method.params)
                .any(|(_, ty)| contains_capture(ty))
        {
            return compute();
        }
        let probes = self.probes.get_or_init(Default::default);
        let key = lambda as *const Lambda as usize;
        let method = self.method;
        let inputs = ProbeInputs {
            query,
            locals: self.locals.clone(),
            local_constants: self.local_constants.clone(),
            before_super: self.before_super,
            finals: self.finals.clone(),
            catches: self.catches.clone(),
            method_name: if method.flags & 0x1000 != 0 && method.name.starts_with("lambda$") {
                "<lambda>".into()
            } else {
                method.name.clone()
            },
            flags: method.flags,
            ret: method.ret.clone(),
            params: method.params.clone(),
            final_params: method.final_params.clone(),
            exceptions: method.exceptions.clone(),
        };
        if let Some(entries) = cache(&mut probes.borrow_mut()).get(&key)
            && let Some((_, result)) = entries.iter().find(|(seen, _)| seen == &inputs)
        {
            return result.clone();
        }
        let result = compute();
        cache(&mut probes.borrow_mut())
            .entry(key)
            .or_default()
            .push((inputs, result.clone()));
        result
    }
}
