//! Inference variables and their bounds, with incorporation (JLS 18.3).

use super::*;

#[derive(Clone, Default)]
pub(super) struct Var {
    pub(super) diamond_parameter: bool,
    /// Component of a varargs result returned from a lambda or a poly branch.
    pub(super) factory_component: bool,
    /// The method's only formal is A<? super T> and no result depends on T.
    pub(super) projected_capture: bool,
    /// Factory result Y extends X with only direct variable parameters.
    pub(super) direct_dependent_result: bool,
    /// Declared in a class file.
    pub(super) binary: bool,
    pub(super) name: String,
    /// Where the type parameter is declared, for the where clauses of plain text.
    pub(super) declared: Option<u32>,
    pub(super) eq: Bounds,
    pub(super) upper: Bounds,
    pub(super) declared_upper_count: usize,
    pub(super) lower: Bounds,
    /// The argument that gave each lower bound with an inner class type.
    pub(super) positions: Vec<(Type, u32)>,
    pub(super) throws: bool,
    /// The capture variable this variable stands for (JLS 18.5.2.1).
    pub(super) capture: Option<std::rc::Rc<CapturedType>>,
}

// A single direct variable can occur in thousands of bound lists. Share
// common indices without allocating an Rc or copying the full Type.
const DIRECT: &[Type; 512] = &{
    let mut list = [const { Type::Inference(0) }; 512];
    let mut i = 0;
    while i < list.len() {
        if let Type::Inference(n) = &mut list[i] {
            *n = i as u32;
        }
        i += 1;
    }
    list
};

#[derive(Clone)]
pub(super) enum Entry {
    Direct(&'static Type),
    Other(std::rc::Rc<Type>),
}

impl Entry {
    fn new(t: Type) -> Self {
        match t {
            Type::Inference(i) => Self::variable(i as usize),
            _ => Self::Other(std::rc::Rc::new(t)),
        }
    }

    fn variable(i: usize) -> Self {
        match DIRECT.get(i) {
            Some(v) => Self::Direct(v),
            None => Self::Other(std::rc::Rc::new(inference(i))),
        }
    }

    #[inline]
    fn ty(&self) -> &Type {
        match self {
            Self::Direct(ty) => ty,
            Self::Other(ty) => ty,
        }
    }
}

type Chunk = std::rc::Rc<Vec<Entry>>;

/// Most bounds fit in a single chunk. Store that pointer inline until the list grows.
#[derive(Clone, Default)]
enum Chunks {
    #[default]
    Empty,
    One(Chunk),
    Many(Vec<Chunk>),
}

impl Chunks {
    fn push(&mut self, chunk: Chunk) {
        match self {
            Self::Empty => *self = Self::One(chunk),
            Self::One(first) => *self = Self::Many(vec![first.clone(), chunk]),
            Self::Many(chunks) => chunks.push(chunk),
        }
    }

    fn last_mut(&mut self) -> Option<&mut Chunk> {
        match self {
            Self::Empty => None,
            Self::One(chunk) => Some(chunk),
            Self::Many(chunks) => chunks.last_mut(),
        }
    }
}

impl std::ops::Deref for Chunks {
    type Target = [Chunk];

    fn deref(&self) -> &[Chunk] {
        match self {
            Self::Empty => &[],
            Self::One(chunk) => std::slice::from_ref(chunk),
            Self::Many(chunks) => chunks,
        }
    }
}

/// The bounds of one kind on a variable, with the plain inference variables among them
/// indexed: incorporation asks again and again whether it already has one. The list lies in
/// shared chunks, so a solver copy that adds a bound copies at most one chunk.
#[derive(Clone, Default)]
pub(super) struct Bounds {
    chunks: Chunks,
    len: usize,
    variables: VariableBits,
}

// Most lists only mention early variables. A nested call often adds a
// single link to a much later variable, even in a very short bound list.
#[derive(Clone)]
enum VariableBits {
    // high is zero if there is no index >= 64.
    Inline { low: u64, high: usize },
    Dense(Box<[u64]>),
}

impl Default for VariableBits {
    fn default() -> Self {
        Self::Inline { low: 0, high: 0 }
    }
}

impl VariableBits {
    fn words(&self) -> usize {
        match self {
            Self::Inline { high, .. } => high / 64 + 1,
            Self::Dense(bits) => bits.len(),
        }
    }

    fn is_empty(&self) -> bool {
        matches!(self, Self::Inline { low: 0, high: 0 })
    }

    #[inline]
    fn word(&self, i: usize) -> u64 {
        match self {
            Self::Inline { low, .. } if i == 0 => *low,
            Self::Inline { high, .. } if high / 64 == i => 1 << (high % 64),
            Self::Inline { .. } => 0,
            Self::Dense(bits) => bits.get(i).copied().unwrap_or_default(),
        }
    }

    #[inline]
    fn insert(&mut self, i: usize) {
        let bit = 1 << (i % 64);
        match self {
            Self::Inline { low, .. } if i < 64 => *low |= bit,
            Self::Inline { high, .. } if *high == 0 || *high == i => *high = i,
            Self::Dense(bits) if i / 64 < bits.len() => bits[i / 64] |= bit,
            _ => self.grow(i),
        }
    }

    fn grow(&mut self, i: usize) {
        let mut bits = match self {
            Self::Inline { low, high } => {
                debug_assert!(*high >= 64 && i >= 64);
                let mut bits = vec![0; i.max(*high) / 64 + 1];
                bits[0] = *low;
                bits[*high / 64] |= 1 << (*high % 64);
                bits
            }
            Self::Dense(old) => {
                let mut bits = vec![0; (i / 64 + 1).max(2 * old.len())];
                bits[..old.len()].copy_from_slice(old);
                bits
            }
        };
        bits[i / 64] |= 1 << (i % 64);
        *self = Self::Dense(bits.into_boxed_slice());
    }
}

impl Bounds {
    pub(super) fn push(&mut self, t: Type) {
        if let Some(i) = ivar(&t) {
            self.variables.insert(i);
        }
        let t = Entry::new(t);
        match self.chunks.last_mut() {
            Some(chunk) if chunk.len() < CHUNK => std::rc::Rc::make_mut(chunk).push(t),
            _ => {
                // Most bound lists are short. Let a chunk grow to CHUNK
                // instead of reserving space for that many types at once.
                let mut chunk = Vec::with_capacity(4);
                chunk.push(t);
                self.chunks.push(chunk.into());
            }
        }
        self.len += 1;
    }

    /// Rebuild a lifted list at a different variable offset. Preserve chunk
    /// boundaries, so indexing and the next push see the same layout.
    pub(super) fn remap(&self, shift: impl Fn(usize) -> usize, map: impl Fn(&Type) -> Type) -> Self {
        if self.variables.is_empty() && self.iter().all(|t| matches!(t, Type::Object(_))) {
            return self.clone();
        }
        let mut result = Self {
            chunks: if self.chunks.len() > 1 {
                Chunks::Many(Vec::with_capacity(self.chunks.len()))
            } else {
                Chunks::Empty
            },
            len: self.len,
            variables: VariableBits::default(),
        };
        for chunk in self.chunks.iter() {
            let copy: Vec<_> = chunk.iter().map(|t| {
                if let Type::Inference(i) = t.ty() {
                    let j = shift(*i as usize);
                    result.variables.insert(j);
                    Entry::variable(j)
                } else if matches!(t.ty(), Type::Object(_)) {
                    t.clone()
                } else {
                    Entry::new(map(t.ty()))
                }
            }).collect();
            result.chunks.push(copy.into());
        }
        result
    }

    #[inline]
    pub(super) fn contains(&self, t: &Type) -> bool {
        if let Some(i) = ivar(t) {
            self.variables.word(i / 64) & (1 << (i % 64)) != 0
        } else {
            self.contains_other(t)
        }
    }

    #[inline(never)]
    fn contains_other(&self, t: &Type) -> bool {
        if let Type::Object(n) = t {
            // Declared bounds and concrete arguments often precede a long
            // chain of inference variables. A target can also arrive last.
            let same = |u: &Entry| matches!(u.ty(), Type::Object(m) if n == m);
            let Some((first, rest)) = self.chunks.split_first() else { return false };
            let (head, tail) = first.split_at(first.len().min(4));
            head.iter().any(same)
                || rest.iter().rev().any(|c| c.iter().rev().any(same))
                || tail.iter().rev().any(same)
        } else {
            self.iter().any(|u| u == t)
        }
    }

    /// Compare the bound sets, disregarding the reciprocal edges of
    /// the variables being minimized. Direct variables are already indexed.
    pub(super) fn same_except(
        &self,
        other: &Self,
        skip: Option<usize>,
        other_skip: Option<usize>,
    ) -> bool {
        let word = |bounds: &Self, i: usize, except: Option<usize>| {
            let mut bits = bounds.variables.word(i);
            if let Some(n) = except && n / 64 == i {
                bits &= !(1 << (n % 64));
            }
            bits
        };
        (0..self.variables.words().max(other.variables.words()))
            .all(|i| word(self, i, skip) == word(other, i, other_skip))
            && self.iter().all(|t| ivar(t).is_some() || other.contains(t))
            && other.iter().all(|t| ivar(t).is_some() || self.contains(t))
    }

    pub(super) fn len(&self) -> usize {
        self.len
    }

    pub(super) fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub(super) fn iter(
        &self,
    ) -> impl DoubleEndedIterator<Item = &Type> + Clone + '_ {
        self.chunks.iter().flat_map(|c| c.iter()).map(Entry::ty)
    }

    pub(super) fn get(&self, i: usize) -> Option<&Type> {
        self.chunks.get(i / CHUNK)?.get(i % CHUNK).map(Entry::ty)
    }

    pub(super) fn first(&self) -> Option<&Type> {
        self.get(0)
    }

    pub(super) fn to_vec(&self) -> Vec<Type> {
        self.iter().cloned().collect()
    }

    /// Reverses the bounds from `at` on.
    pub(super) fn reverse_from(&mut self, at: usize) {
        let mut list = self.to_vec();
        list[at..].reverse();
        *self = list.into();
    }

    /// Removes and returns the bounds from `at` on.
    pub(super) fn split_off(&mut self, at: usize) -> Vec<Type> {
        let mut list = self.to_vec();
        let rest = list.split_off(at);
        *self = list.into();
        rest
    }

    pub(super) fn retain(&mut self, mut keep: impl FnMut(&Type) -> bool) {
        if self.iter().all(&mut keep) {
            return;
        }
        let kept: Vec<Type> = self.iter().filter(|t| keep(t)).cloned().collect();
        *self = kept.into();
    }
}

impl std::ops::Index<usize> for Bounds {
    type Output = Type;
    fn index(&self, i: usize) -> &Type {
        self.chunks[i / CHUNK][i % CHUNK].ty()
    }
}

impl From<Vec<Type>> for Bounds {
    fn from(list: Vec<Type>) -> Self {
        list.into_iter().collect()
    }
}

impl FromIterator<Type> for Bounds {
    fn from_iter<I: IntoIterator<Item = Type>>(iter: I) -> Self {
        let mut bounds = Self::default();
        for t in iter {
            bounds.push(t);
        }
        bounds
    }
}

impl<'a> IntoIterator for &'a Bounds {
    type Item = &'a Type;
    type IntoIter = std::iter::Map<
        std::iter::FlatMap<
            std::slice::Iter<'a, Chunk>,
            std::slice::Iter<'a, Entry>,
            fn(&'a Chunk) -> std::slice::Iter<'a, Entry>,
        >,
        fn(&'a Entry) -> &'a Type,
    >;
    fn into_iter(self) -> Self::IntoIter {
        let entries: fn(&'a Chunk) -> std::slice::Iter<'a, Entry> = |c| c.iter();
        self.chunks.iter().flat_map(entries).map(Entry::ty)
    }
}

/// A variable shared between solver copies until one of them changes it, so trying a
/// bound on a copy costs only the variables it touches.
#[derive(Clone, Default)]
pub(super) struct SharedVar(pub(super) std::rc::Rc<Var>);

impl From<Var> for SharedVar {
    fn from(var: Var) -> Self {
        Self(std::rc::Rc::new(var))
    }
}

impl std::ops::Deref for SharedVar {
    type Target = Var;
    fn deref(&self) -> &Var {
        &self.0
    }
}

impl std::ops::DerefMut for SharedVar {
    fn deref_mut(&mut self) -> &mut Var {
        std::rc::Rc::make_mut(&mut self.0)
    }
}

const CHUNK: usize = 32;

/// The variables of a bound set in shared chunks, so copying a solver to try a bound costs a
/// pointer per chunk instead of one per variable.
#[derive(Clone, Default)]
pub(super) struct Vars {
    chunks: Vec<std::rc::Rc<Vec<SharedVar>>>,
    len: usize,
}

/// A lifted call owns a suffix of the solver's variables. Keep the first
/// partial chunk separate so the record doesn't retain unrelated variables.
pub(super) struct VarSuffix {
    head: Box<[SharedVar]>,
    tail: Box<[std::rc::Rc<Vec<SharedVar>>]>,
}

impl VarSuffix {
    pub(super) fn iter(&self) -> impl Iterator<Item = &SharedVar> {
        self.head.iter().chain(self.tail.iter().flat_map(|c| c.iter()))
    }
}

impl Vars {
    pub(super) fn suffix(&self, first: usize) -> VarSuffix {
        let end = first.next_multiple_of(CHUNK).min(self.len);
        VarSuffix {
            head: self.range(first..end).cloned().collect(),
            tail: self.chunks[end.div_ceil(CHUNK)..].into(),
        }
    }

    pub(super) fn len(&self) -> usize {
        self.len
    }

    pub(super) fn push(&mut self, var: SharedVar) {
        if self.len % CHUNK == 0 {
            self.chunks.push(std::rc::Rc::new(Vec::with_capacity(CHUNK)));
        }
        let last = self.chunks.last_mut().expect("chunk");
        std::rc::Rc::make_mut(last).push(var);
        self.len += 1;
    }

    pub(super) fn get(&self, i: usize) -> Option<&SharedVar> {
        self.chunks.get(i / CHUNK)?.get(i % CHUNK)
    }

    pub(super) fn iter(&self) -> impl DoubleEndedIterator<Item = &SharedVar> + Clone {
        self.chunks.iter().flat_map(|c| c.iter())
    }

    pub(super) fn iter_from(&self, first: usize) -> impl Iterator<Item = &SharedVar> {
        self.chunks
            .get(first / CHUNK..)
            .unwrap_or_default()
            .iter()
            .flat_map(|c| c.iter())
            .skip(first % CHUNK)
    }

    pub(super) fn range(&self, range: std::ops::Range<usize>) -> impl Iterator<Item = &SharedVar> {
        self.iter_from(range.start).take(range.len())
    }

    pub(super) fn iter_mut(&mut self) -> impl Iterator<Item = &mut SharedVar> {
        self.chunks
            .iter_mut()
            .flat_map(|c| std::rc::Rc::make_mut(c).iter_mut())
    }

    pub(super) fn iter_mut_from(&mut self, first: usize) -> impl Iterator<Item = &mut SharedVar> {
        let chunks = self.chunks.len().min(first / CHUNK);
        self.chunks[chunks..]
            .iter_mut()
            .flat_map(|c| std::rc::Rc::make_mut(c).iter_mut())
            .skip(first - chunks * CHUNK)
    }

    /// Whether the first `held.len()` variables are the ones `held` shares.
    pub(super) fn extends(&self, held: &Vars) -> bool {
        held.chunks.iter().zip(&self.chunks).all(|(a, b)| {
            std::rc::Rc::ptr_eq(a, b)
                || a.iter()
                    .zip(b.iter())
                    .all(|(x, y)| std::rc::Rc::ptr_eq(&x.0, &y.0))
        })
    }
}

impl FromIterator<SharedVar> for Vars {
    fn from_iter<I: IntoIterator<Item = SharedVar>>(iter: I) -> Self {
        let mut vars = Self::default();
        for var in iter {
            vars.push(var);
        }
        vars
    }
}

impl<'a> IntoIterator for &'a Vars {
    type Item = &'a SharedVar;
    type IntoIter = std::iter::FlatMap<
        std::slice::Iter<'a, std::rc::Rc<Vec<SharedVar>>>,
        std::slice::Iter<'a, SharedVar>,
        fn(&'a std::rc::Rc<Vec<SharedVar>>) -> std::slice::Iter<'a, SharedVar>,
    >;
    fn into_iter(self) -> Self::IntoIter {
        self.chunks.iter().flat_map(|c| c.iter())
    }
}

impl std::ops::Index<usize> for Vars {
    type Output = SharedVar;
    fn index(&self, i: usize) -> &SharedVar {
        &self.chunks[i / CHUNK][i % CHUNK]
    }
}

impl std::ops::IndexMut<usize> for Vars {
    fn index_mut(&mut self, i: usize) -> &mut SharedVar {
        &mut std::rc::Rc::make_mut(&mut self.chunks[i / CHUNK])[i % CHUNK]
    }
}

impl Var {
    /// The name in a raw diagnostic.
    pub(super) fn shown(&self) -> std::borrow::Cow<'_, str> {
        match self.declared {
            Some(scope) => crate::diagnostics::notes::variable(scope, &self.name).into(),
            None => self.name.as_str().into(),
        }
    }

    /// The type variable that stands for this one in a raw diagnostic.
    pub(super) fn shown_type(&self) -> Type {
        let name = match self.declared {
            Some(scope) => crate::diagnostics::notes::scoped_name(scope, &self.name).into(),
            None => self.name.as_str().into(),
        };
        Type::Variable(name, object().into())
    }

    /// The declared upper bound refers to this variable and no argument
    /// or target has added constraints to it.
    pub(super) fn only_recursive_bounds(&self, index: usize) -> bool {
        self.eq.is_empty() && self.lower.is_empty() && self.upper.len() == self.declared_upper_count
            && self.recursive_upper(index)
    }

    pub(super) fn recursive_upper(&self, index: usize) -> bool {
        self.upper.iter().take(self.declared_upper_count).any(|bound| {
            let mut recursive = false;
            visit(bound, &mut |i| recursive |= i == index);
            recursive
        })
    }

    pub(super) fn has_upper_target(&self) -> bool {
        self.upper.iter().skip(self.declared_upper_count).any(|u| proper(u) && !is_object(u))
    }

    pub(super) fn bounds(&self, kind: Bound) -> &Bounds {
        match kind {
            Bound::Eq => &self.eq,
            Bound::Upper => &self.upper,
            Bound::Lower => &self.lower,
        }
    }

    pub(super) fn diagnostic_bounds(&self, kind: Bound, declared_first: bool) -> impl Iterator<Item = &Type> {
        let initial = if kind == Bound::Upper {
            self.declared_upper_count
        } else {
            0
        };
        let bounds = self.bounds(kind);
        let declared = bounds.iter().take(initial);
        let inferred = bounds.iter().rev().take(bounds.len().saturating_sub(initial));
        let (before, after) = if declared_first {
            (Some(declared), None)
        } else {
            (None, Some(declared))
        };
        before.into_iter().flatten().chain(inferred).chain(after.into_iter().flatten())
    }
}

#[derive(Clone, Default)]
pub(super) struct BoundTrace<'a> {
    pub(super) methods: Vec<(std::ops::Range<usize>, Declaration<'a>)>,
}

impl<'a> BoundTrace<'a> {
    pub(super) fn declaration(&self, variable: usize) -> Option<Declaration<'a>> {
        self.methods
            .iter()
            .find(|(vars, _)| vars.contains(&variable))
            .map(|(_, scope)| *scope)
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Bound {
    Eq,
    Upper,
    Lower,
}

impl<'c, 'l> Solver<'c, 'l, '_> {
    // Incorporation (JLS 18.3.1).

    fn bound_subtype(&mut self, i: usize, from: &Type, to: &Type) -> Outcome {
        // Incorporation can rediscover the same variable edge through
        // every intermediate variable. Do not reduce a known edge again.
        if let Some(credits) = self.edge_credits
            && let (Some(a), Some(b)) = (ivar(from), ivar(to))
            && if self.trace.is_some() {
                self.known(b, Bound::Lower, from)
            } else {
                self.known(a, Bound::Upper, to)
            }
        {
            // A known edge needs only an indexed lookup. Charge one step
            // per group of four so dense declarations still have a budget.
            if credits == 0 {
                self.step()?;
                self.edge_credits = Some(3);
            } else {
                self.edge_credits = Some(credits - 1);
            }
            return Ok(());
        }
        self.subtype(from, to).or_else(|()| {
            // The argument has already been captured. Project its upper
            // bound by substitution for this declared bound, without
            // capturing M<?> again before projecting it to I<List<?>>.
            if self.vars[i].projected_capture
                && self.vars[i].upper.first() == Some(to)
                && let Type::Capture(c) = from
                && matches!(to, Type::Parameterized(..))
                && wildcarded(&c.upper)
                && proper(from) && proper(to)
                && types::cast_assignable(self.classes, &c.upper, to).unwrap_or(false)
            {
                return Ok(());
            }
            if proper(from)
                && proper(to)
                && let Some(warn) = types::unchecked_bound(self.classes, from, to)
            {
                self.unchecked |= warn;
                self.unchecked_bounds |= warn;
                Ok(())
            } else if self.raw_in_variable(from, to) {
                self.unchecked = true;
                self.unchecked_bounds = true;
                Ok(())
            } else {
                Err(())
            }
        })
    }

    // The wildcard fixes a capture's bounds. Propagate a relation to an ordinary variable on its other side.
    fn capture_bound(&mut self, a: usize, kind: Bound, t: &Type) -> Option<Outcome> {
        if !self.infer_captures {
            return None;
        }
        self.vars[a].capture.as_ref()?;
        let Some(b) = ivar(t).filter(|&b| self.vars[b].capture.is_none()) else {
            if let Some(recorded) = self.recorded.as_mut().filter(|_| ivar(t) != Some(a)) {
                recorded.dropped.push((a, kind, t.clone()));
            }
            return Some(Ok(()));
        };
        let captured = inference(a);
        Some(match kind {
            Bound::Eq => self.add_eq(b, captured),
            Bound::Upper => self.add_lower(b, captured),
            Bound::Lower => self.add_upper(b, captured),
        })
    }

    pub(super) fn add_eq(&mut self, a: usize, t: Type) -> Outcome {
        if let Some(outcome) = self.capture_bound(a, Bound::Eq, &t) {
            return outcome;
        }
        if ivar(&t) == Some(a) || self.vars[a].eq.contains(&t) {
            return Ok(());
        }
        if !t.reference()
            || matches!(
                t,
                Type::Null | Type::Wildcard | Type::Extends(_) | Type::Super(_)
            )
        {
            return Err(());
        }
        if self.proper_first
            && let Some(b) = ivar(&t)
        {
            self.seed(a, b)?;
        }
        // javac checks the new bound against the proper ones before the bounds it derives
        // for other variables are incorporated.
        let proper_first = proper(&t) && self.proper_first;
        // Capture before projecting the equality type through a recursive lower wildcard.
        let captured = (wildcarded(&t) && proper(&t))
            .then(|| types::capture_at(self.classes, t.clone(), CaptureSite::part(&t, a)));
        self.vars[a].eq.push(t);
        let var = self.vars[a].clone();
        // The snapshot shares its entries with the solver. Borrow the new
        // equality from it and compare only with the preceding bounds.
        let previous = var.eq.len() - 1;
        let t = &var.eq[previous];
        let upper_source = |u: &Type| {
            if let Some(source) = &captured
                && u.direct_arguments()
                    .iter()
                    .any(|arg| matches!(arg, Type::Super(b) if ivar(b) == Some(a)))
            {
                source
            } else {
                t
            }
        };
        let passes: &[Option<bool>] = if proper_first {
            &[Some(true), Some(false)]
        } else {
            &[None]
        };
        for &pass in passes {
            let included = |b: &Type| pass.is_none_or(|p| proper(b) == p);
            for e in var.eq.iter().take(previous).filter(|b| *b != t && included(b)) {
                self.equal(e, t)
                    .or_else(|()| self.bound_error(a, Bound::Eq, Bound::Eq))?;
            }
            for l in var.lower.iter().filter(|b| included(b)) {
                self.bound_subtype(a, l, t)
                    .or_else(|()| self.bound_error(a, Bound::Eq, Bound::Lower))?;
            }
            for u in var.upper.iter().filter(|b| included(b)) {
                self.bound_subtype(a, upper_source(u), u)
                    .or_else(|()| self.bound_error(a, Bound::Eq, Bound::Upper))?;
            }
        }
        if let Some(b) = ivar(t) {
            self.add_eq(
                b,
                inference(a),
            )?;
        }
        Ok(())
    }

    /// javac's breadth-first incorporation of `a == b`: `a` receives the proper bounds of
    /// `b` before any of them is checked.
    fn seed(&mut self, a: usize, b: usize) -> Outcome {
        let other = self.vars[b].clone();
        let mut added = vec![];
        for (kind, bounds) in [
            (Bound::Lower, &other.lower),
            (Bound::Eq, &other.eq),
            (Bound::Upper, &other.upper),
        ] {
            for t in bounds.iter().filter(|t| proper(t)) {
                let list = match kind {
                    Bound::Lower => &mut self.vars[a].lower,
                    Bound::Eq => &mut self.vars[a].eq,
                    Bound::Upper => &mut self.vars[a].upper,
                };
                if !list.contains(t) {
                    list.push(t.clone());
                    added.push((kind, t.clone()));
                }
            }
        }
        for (kind, t) in added {
            let list = match kind {
                Bound::Lower => &mut self.vars[a].lower,
                Bound::Eq => &mut self.vars[a].eq,
                Bound::Upper => &mut self.vars[a].upper,
            };
            let at = list.iter().position(|x| *x == t).expect("seeded");
            let rest = list.split_off(at);
            let outcome = match kind {
                Bound::Lower => self.add_lower(a, t),
                Bound::Eq => self.add_eq(a, t),
                Bound::Upper => self.add_upper(a, t),
            };
            let list = match kind {
                Bound::Lower => &mut self.vars[a].lower,
                Bound::Eq => &mut self.vars[a].eq,
                Bound::Upper => &mut self.vars[a].upper,
            };
            for x in rest.into_iter().skip(1) {
                if !list.contains(&x) {
                    list.push(x);
                }
            }
            outcome?;
        }
        Ok(())
    }

    /// Whether `add_upper` or `add_lower` would find the bound already there.
    #[inline(always)]
    pub(super) fn known(&mut self, a: usize, kind: Bound, t: &Type) -> bool {
        if kind == Bound::Lower {
            self.record_position(a, t);
        }
        (!self.infer_captures || self.vars[a].capture.is_none())
            && (ivar(t) == Some(a)
                || match kind {
                    Bound::Upper => self.vars[a].upper.contains(t),
                    Bound::Lower => self.vars[a].lower.contains(t),
                    Bound::Eq => self.vars[a].eq.contains(t),
                })
    }

    pub(super) fn add_upper(&mut self, a: usize, t: Type) -> Outcome {
        if let Some(outcome) = self.capture_bound(a, Bound::Upper, &t) {
            return outcome;
        }
        if ivar(&t) == Some(a) || self.vars[a].upper.contains(&t) {
            return Ok(());
        }
        // The wildcard bound below an uncaptured qualifier has no glb with another bound.
        let var = &self.vars[a];
        if proper(&t)
            && var.upper.iter().take(var.declared_upper_count).any(|u| wildcard(u) && !matches!(u, Type::Extends(b) if **b == t))
            && !var.eq.iter().any(wildcard)
        {
            self.vars[a].upper.push(t);
            return self.bound_error(a, Bound::Upper, Bound::Upper);
        }
        if self.trace.is_none()
            && !self.keep_object
            && is_object(&t)
            && !self.vars[a].upper.is_empty()
            && !self.vars[a]
                .eq
                .iter()
                .filter_map(ivar)
                .any(|i| self.vars[i].upper.contains(&t))
        {
            return Ok(());
        }
        self.vars[a].upper.push(t.clone());
        let var = self.vars[a].clone();
        for e in &var.eq {
            self.bound_subtype(a, e, &t)
                .or_else(|()| self.bound_error(a, Bound::Eq, Bound::Upper))?;
        }
        let traced = self.trace.is_some();
        let check = |l: &Type| {
            self.bound_subtype(a, l, &t)
                .or_else(|()| self.bound_error(a, Bound::Upper, Bound::Lower))
        };
        if traced {
            var.lower.iter().rev().try_for_each(check)?;
        } else {
            var.lower.iter().try_for_each(check)?;
        }
        if let Some(b) = ivar(&t) {
            let me = inference(a);
            if !self.vars[b].lower.contains(&me) {
                self.add_lower(b, me)?;
            }
            return Ok(());
        }
        // α <: S and α <: T with supertypes G<S..> and G<T..> imply Si = Ti for
        // non-wildcard arguments.
        let compared = |u: &Type| {
            proper_class(u) || self.variable_supertypes && matches!(u, Type::Variable(..))
        };
        if !compared(&t) {
            return Ok(());
        }
        let others: Vec<&Type> = var
            .upper
            .iter()
            .filter(|u| compared(u) && **u != t)
            .collect();
        if !others.is_empty() {
            for name in self.generic_supertypes(&t) {
                let Some(Type::Parameterized(_, args)) = self.supertype(&t, &name) else {
                    continue;
                };
                for u in &others {
                    // K<?> and K<String> share K as their most specific
                    // supertype. Projecting K<X> to I<List<X>> here would
                    // turn the wildcard into a spurious equality constraint.
                    if t.declared_name() == u.declared_name()
                        && t.declared_name() != Some(name.as_str())
                        && (wildcarded(&t) || wildcarded(u))
                    {
                        continue;
                    }
                    if let Some(Type::Parameterized(_, other)) = self.supertype(u, &name)
                        && other.len() == args.len()
                    {
                        for (x, y) in other.iter().zip(&args) {
                            if !wildcard(x) && !wildcard(y) {
                                self.equal(x, y).or_else(|()| {
                                    self.bound_error(a, Bound::Upper, Bound::Upper)
                                })?;
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Records the argument that gives `a` the lower bound `t`. javac keeps the first of equal
    /// bounds, but not all arguments are reduced in order here.
    fn record_position(&mut self, a: usize, t: &Type) {
        let Some(position) = self.position else { return };
        if *t == Type::Null || !t.mentions_member() || !proper(t) {
            return;
        }
        let known = self.vars[a].positions.iter().position(|(b, _)| b == t);
        if let Some(i) = known {
            if self.vars[a].positions[i].1 <= position {
                return;
            }
            self.vars[a].positions.remove(i);
        }
        self.vars[a].positions.push((t.clone(), position));
    }

    pub(super) fn add_lower(&mut self, a: usize, t: Type) -> Outcome {
        if let Some(outcome) = self.capture_bound(a, Bound::Lower, &t) {
            return outcome;
        }
        self.record_position(a, &t);
        if t == Type::Null || ivar(&t) == Some(a) || self.vars[a].lower.contains(&t) {
            return Ok(());
        }
        self.vars[a].lower.push(t.clone());
        // javac incorporates each variable's bounds in turn: a variable lifted after `a`
        // passes its proper bounds to `a` before its own new bounds are checked.
        if self.proper_first
            && let Some(b) = ivar(&t)
            && b > a
        {
            let inherited: Vec<Type> = self.vars[b]
                .eq
                .iter()
                .chain(&self.vars[b].lower)
                .filter(|l| proper(l))
                .cloned()
                .collect();
            for l in inherited {
                self.add_lower(a, l)?;
            }
        }
        let var = self.vars[a].clone();
        // As for an equality bound, javac checks a proper bound against the proper ones
        // first.
        let passes: &[Option<bool>] = if proper(&t) && self.proper_first {
            &[Some(true), Some(false)]
        } else {
            &[None]
        };
        for &pass in passes {
            let included = |b: &Type| pass.is_none_or(|p| proper(b) == p);
            for e in var.eq.iter().filter(|b| included(b)) {
                self.bound_subtype(a, &t, e)
                    .or_else(|()| self.bound_error(a, Bound::Eq, Bound::Lower))?;
            }
            for u in var.upper.iter().filter(|b| included(b)) {
                self.bound_subtype(a, &t, u)
                    .or_else(|()| self.bound_error(a, Bound::Upper, Bound::Lower))?;
            }
        }
        if let Some(b) = ivar(&t) {
            let me = inference(a);
            if !self.vars[b].upper.contains(&me) {
                self.add_upper(b, me)?;
            }
        }
        Ok(())
    }

    /// Records that bounds of kinds `first` and `second` of `a` conflict. A failure found
    /// while checking a bound derived from them is kept: javac reports that one.
    pub(super) fn bound_error(&mut self, a: usize, first: Bound, second: Bound) -> Outcome {
        self.failure.get_or_insert((a, first, second));
        Err(())
    }
}

#[test]
fn equivalent_bounds_mask_only_the_reciprocal_variables() {
    let object = Type::Object("java/lang/Object".into());
    let mut a: Bounds = vec![inference(63), object.clone(), inference(128)].into();
    let mut b: Bounds = vec![object.clone(), inference(64), inference(128)].into();
    assert!(a.same_except(&b, Some(63), Some(64)));
    assert!(!a.same_except(&b, Some(64), Some(63)));
    b.retain(|ty| *ty != inference(128));
    assert!(!a.same_except(&b, Some(63), Some(64)));
    a.split_off(2);
    assert!(a.same_except(&b, Some(63), Some(64)));
    a.push(inference(64));
    assert!(!a.same_except(&b, Some(63), Some(64)));
    assert!(a.same_except(&b, Some(63), None));
    b.retain(|ty| *ty != object);
    assert!(!a.same_except(&b, Some(63), None));
}

#[test]
fn renumbering_bounds_across_the_shared_variable_range() {
    let end = DIRECT.len();
    let start = end - CHUNK;
    let mut bounds: Bounds = (start..end + 2).map(inference).collect();
    let snapshot = bounds.clone();
    let object = Type::Object("java/lang/Object".into());
    bounds.push(object.clone());
    assert!(!snapshot.contains(&object));
    assert_eq!(snapshot.len(), CHUNK + 2);

    let shifted = bounds.remap(|n| n + CHUNK, Clone::clone);
    assert!(!shifted.contains(&inference(end - 1)));
    assert_eq!(shifted[0], inference(end));
    assert!(shifted.contains(&object));
    let restored = shifted.remap(|n| n - CHUNK, Clone::clone);
    assert_eq!(restored.to_vec(), bounds.to_vec());
    for n in start..end + 2 {
        assert!(restored.contains(&inference(n)));
        assert!(shifted.contains(&inference(n + CHUNK)));
    }
}

#[test]
fn bound_indices_follow_shifts_between_inline_and_extra_words() {
    let mut b: Bounds = [0, 3, 63].into_iter().map(inference).collect();
    let shifted = b.remap(|i| i + 65, Clone::clone);
    assert!(!shifted.contains(&inference(63)));
    assert!(shifted.contains(&inference(65)));
    assert!(shifted.contains(&inference(128)));
    let restored = shifted.remap(|i| i - 65, Clone::clone);
    assert!(restored.same_except(&b, None, None));
    b.push(inference(64));
    b.push(inference(129));
    b.push(inference(270));
    for i in 0..310 {
        assert_eq!(b.contains(&inference(i)), matches!(i, 0 | 3 | 63 | 64 | 129 | 270));
    }
}

#[test]
fn class_bounds_are_found_across_variable_chunks() {
    let class = Type::Object("java/lang/Integer".into());
    let mut bounds = Bounds::default();
    assert!(!bounds.contains(&class));
    for i in 0..=CHUNK * 2 {
        let mut with_class = bounds.clone();
        with_class.push(class.clone());
        assert!(with_class.contains(&class));
        for j in i..CHUNK * 2 {
            with_class.push(inference(j));
        }
        assert!(with_class.contains(&class));
        assert!(!with_class.contains(&object()));
        bounds.push(inference(i));
    }
}

#[test]
fn lifted_variable_suffix_preserves_order_and_isolation_across_chunks() {
    let mut vars = Vars::default();
    for n in 0..=CHUNK * 2 + 1 {
        for start in 0..=n {
            let saved = vars.suffix(start);
            let mut branch = vars.clone();
            branch.push(SharedVar::default());
            for v in branch.iter_mut_from(start) {
                v.name.clear();
            }
            let names: Vec<_> = saved.iter().map(|v| v.name.as_str()).collect();
            assert_eq!(names, (start..n).map(|i| i.to_string()).collect::<Vec<_>>());
        }
        vars.push(Var { name: n.to_string(), ..Var::default() }.into());
    }
}

#[test]
fn growing_shared_bounds_preserves_the_original_chunk() {
    let original: Bounds = (0..CHUNK).map(inference).collect();
    let mut extended = original.clone();
    extended.push(object());
    assert_eq!(original.len(), CHUNK);
    assert!(original.get(CHUNK).is_none());
    assert_eq!(extended[CHUNK], object());
    let shifted = extended.remap(|i| i + 1, Clone::clone);
    assert_eq!(shifted[0], inference(1));
    assert_eq!(shifted[CHUNK - 1], inference(CHUNK));
    assert_eq!(shifted[CHUNK], object());
    assert_eq!(original[0], inference(0));
}

#[test]
fn a_single_high_variable_survives_duplicates_and_growth() {
    for indices in [[63, 64, 64, 65, 0, 256], [2048, 0, 2048, 64, 127, 63]] {
        let mut bounds = Bounds::default();
        for (n, i) in indices.into_iter().enumerate() {
            let original = bounds.clone();
            bounds.push(inference(i));
            for j in [0, 1, 63, 64, 65, 127, 128, 256, 2047, 2048] {
                assert_eq!(original.contains(&inference(j)), indices[..n].contains(&j));
                assert_eq!(bounds.contains(&inference(j)), indices[..=n].contains(&j));
            }
        }
    }
}
