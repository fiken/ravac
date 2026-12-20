use super::*;
use std::{
    cell::{OnceCell, RefCell},
    rc::Rc,
};

pub(super) type Shared = OnceCell<Rc<RefCell<LambdaProbes>>>;

#[derive(Default)]
pub(super) struct AnonymousParents<'a>(Vec<(&'a Anonymous, Option<Type>)>);

impl<'a> AnonymousParents<'a> {
    pub(super) fn len(&self) -> usize {
        self.0.len()
    }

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
    locals: super::SharedVec<(String, Type)>,
    local_constants: HashMap<String, Literal>,
    before_super: bool,
    finals: FinalAssignments,
    catches: Vec<String>,
    method_name: String,
    flags: u16,
    ret: Type,
    params: Vec<(String, Type)>,
    final_params: crate::syntax::Names,
    exceptions: Vec<String>,
    nested_inference: bool,
}

type Cache<T> = HashMap<usize, Vec<(ProbeInputs, T)>>;

#[derive(Default)]
pub(super) struct LambdaProbes {
    recovery: Shared,
    pub(super) recovered: joint::Recovered,
    pub(super) returns: Cache<Option<LambdaReturns>>,
    pub(super) accepts: Cache<bool>,
    pub(super) diamonds: HashMap<(usize, u64), Result<Option<infer::Diamond>>>,
    pub(super) evidence: HashMap<(usize, u64), Option<Type>>,
    pub(super) overloads: HashMap<(usize, u64), Option<usize>>,
    pub(super) failed_lifts: HashMap<(usize, u64), usize>,
    pub(super) remapped_lifts: std::collections::VecDeque<(usize, u64)>,
    pub(super) lifts: HashMap<(usize, u64), Rc<infer::LiftRecord>>,
    pub(super) covered: HashMap<(usize, u64), Box<[Type]>>,
    pub(super) applicable: HashMap<(usize, u64), Option<bool>>,
    pub(super) typed: HashMap<(usize, u64), Result<Type>>,
    pub(super) late: HashMap<(usize, u64), bool>,
    pub(super) operations: memo::Operations,
    /// Argument lists of calls whose inference variables join those of an enclosing call,
    /// and whether that is a diamond.
    pub(super) propagated: HashMap<usize, bool>,
    /// Those whose enclosing call was not inferred together with them.
    pub(super) unsolved: HashSet<usize>,
    /// See `infer::merged_instantiations`.
    pub(super) merged: HashMap<usize, Rc<infer::MergedVariables>>,
}

impl LambdaProbes {
    pub(super) fn with_recovered(recovered: joint::Recovered) -> Rc<RefCell<Self>> {
        Rc::new(RefCell::new(Self { recovered, ..Self::default() }))
    }
}

impl<'a> Context<'a, '_> {
    /// Whether `arg` fits `target`, which the invocation it is an argument of infers.
    pub(super) fn fits_inferred_target(&self, arg: &Expr, target: &Type) -> bool {
        let mut pool = Pool::default();
        let mut probe = self.type_probe(&mut pool);
        probe.inferred_call = true;
        probe.checked_expr(arg, target).is_ok()
    }

    pub(super) fn accepts_target(&self, arg: &Expr, target: &Type) -> bool {
        if self.classes.erroneous_type(target).unwrap_or(false) {
            return true;
        }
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
        // Recovered calls can have different types from those in a normal applicability probe.
        let ordinary = self.probes.get().unwrap().borrow();
        ordinary.recovery.get_or_init(|| LambdaProbes::with_recovered(ordinary.recovered.clone()));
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
            Query::Returns(params, ..) => params.iter().any(Type::contains_capture),
            Query::Accepts(target) => target.contains_capture(),
        };
        if captures
            || self.method.ret.contains_capture()
            || self
                .locals
                .iter()
                .chain(&self.method.params)
                .any(|(_, ty)| ty.contains_capture())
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
            exceptions: method.exceptions.to_vec(),
            nested_inference: self.nested_inference(),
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
