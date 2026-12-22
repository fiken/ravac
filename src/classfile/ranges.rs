//! Which hoisted variables have an open live range where the code ends, as javac's `state.defined`
//! has it. Each query only follows the code that is new since the last one.

use super::branches::{destination, instruction_length, offset_positions, switch_padding, word};
use super::*;

/// A hoisted variable whose scope is open.
pub(super) struct Scope {
    pub slot: usize,
    pub start: usize,
    /// Its bit in a [`Set`].
    id: usize,
}

#[derive(Clone, Default, PartialEq)]
struct Set(Rc<Vec<u64>>);

impl Set {
    fn contains(&self, id: usize) -> bool {
        self.0.get(id / 64).is_some_and(|word| word >> (id % 64) & 1 != 0)
    }

    fn insert(&mut self, id: usize) {
        let words = Rc::make_mut(&mut self.0);
        if words.len() <= id / 64 {
            words.resize(id / 64 + 1, 0);
        }
        words[id / 64] |= 1 << (id % 64);
    }

    fn and(self, other: Self) -> Self {
        if Rc::ptr_eq(&self.0, &other.0) {
            return self;
        }
        Set(Rc::new(self.0.iter().zip(&*other.0).map(|(a, b)| a & b).collect()))
    }
}

fn join(a: Option<Set>, b: Option<Set>) -> Option<Set> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.and(b)),
        (a, b) => a.or(b),
    }
}

/// What leads to a position. A `try` is given by its start.
#[derive(Clone, Copy, PartialEq)]
enum Edge {
    Jump(usize),
    Switch(usize),
    Try(usize),
}

impl Edge {
    fn from(self) -> usize {
        let (Edge::Jump(pc) | Edge::Switch(pc) | Edge::Try(pc)) = self;
        pc
    }
}

#[derive(Clone, Default)]
struct State {
    pc: usize,
    /// `None` after a jump, but javac's keeps what `last` has until code follows.
    defined: Option<Set>,
    last: Set,
}

/// The state at an instruction that jumps or is jumped to.
struct Point {
    /// Before anything lands there.
    arrival: State,
    joined: Option<Set>,
    /// After the instruction, also for its jumps.
    after: Option<Set>,
    falls: bool,
}

pub(super) struct Ranges {
    start: usize,
    state: State,
    points: Vec<Point>,
    edges: BTreeMap<usize, Vec<Edge>>,
    resolved: HashSet<usize>,
    handlers: usize,
}

impl Ranges {
    fn new(start: usize, resolved: &[usize]) -> Self {
        Self {
            start,
            state: Self::entry(start),
            points: vec![],
            edges: BTreeMap::default(),
            resolved: resolved.iter().copied().filter(|&pc| pc >= start).collect(),
            handlers: 0,
        }
    }

    fn entry(start: usize) -> State {
        State { pc: start, defined: Some(Set::default()), last: Set::default() }
    }

    /// Goes back to `pc` or before it.
    pub(super) fn rewind(&mut self, pc: usize) {
        if self.state.pc <= pc {
            return;
        }
        self.state = Self::entry(self.start);
        while let Some(point) = self.points.pop() {
            let at = point.arrival.pc;
            self.state = point.arrival;
            if at <= pc {
                return;
            }
        }
        if self.state.pc > pc {
            self.state = Self::entry(self.start);
        }
    }

    pub(super) fn truncate(&mut self, end: usize) {
        self.rewind(end);
        self.resolved.retain(|&pc| pc < end);
        for (target, edges) in self.edges.split_off(&end) {
            let edges: Vec<_> = edges.into_iter().filter(|edge| edge.from() < end).collect();
            if !edges.is_empty() {
                self.edges.insert(target, edges);
            }
        }
    }

    pub(super) fn resolve(&mut self, jumps: &[usize]) {
        self.resolved.extend(jumps);
    }

    fn land(&mut self, edge: Edge, target: usize) {
        if edge.from() < self.start || target <= edge.from() {
            return;
        }
        let edges = self.edges.entry(target).or_default();
        if !edges.contains(&edge) {
            edges.push(edge);
        }
        self.rewind(target);
    }

    /// The jump at `pc` now goes to `target`. The walk finds the targets of jumps ahead of it.
    pub(super) fn jump(&mut self, pc: usize, target: usize) {
        if pc < self.state.pc {
            self.land(Edge::Jump(pc), target);
        }
    }

    pub(super) fn switch(&mut self, pc: usize, target: usize) {
        if pc < self.state.pc {
            self.land(Edge::Switch(pc), target);
        }
    }

    fn point(&self, pc: usize) -> Option<&Point> {
        let index = self.points.binary_search_by_key(&pc, |point| point.arrival.pc).ok()?;
        Some(&self.points[index])
    }
}

impl Code {
    /// Notes that the scope of a hoisted variable starts here.
    pub fn open_scope(&mut self, slot: usize) {
        let start = self.position();
        self.hoisted.retain(|scope| scope.slot != slot);
        if self.hoisted.is_empty() {
            self.ranges = Default::default();
            self.scopes = 0;
        }
        self.hoisted.push(Scope { slot, start, id: self.scopes });
        self.scopes += 1;
    }

    pub fn has_scopes(&self) -> bool {
        !self.hoisted.is_empty()
    }

    /// Forgets the hoisted variables at `slot` and above.
    pub fn close_scopes(&mut self, slot: usize) {
        self.hoisted.retain(|scope| scope.slot < slot);
    }

    /// Keeps the open ranges in step with code that is cut off at the current position.
    pub(super) fn cut_ranges(&mut self) {
        let end = self.position();
        for scope in &mut self.hoisted {
            scope.start = scope.start.min(end);
        }
        let ranges = self.ranges.get_mut();
        match ranges {
            Some(known) if known.start > end => *ranges = None,
            Some(known) => known.truncate(end),
            None => {}
        }
    }

    /// Whether the live range of the hoisted variable at `slot` is open: jumps that are pending
    /// here do not count yet.
    pub fn range_open(&self, slot: usize) -> Option<bool> {
        let scope = self.hoisted.iter().find(|scope| scope.slot == slot)?;
        Some(self.skipped == 0 && self.open_set().contains(scope.id))
    }

    /// The slots of the hoisted variables with an open live range.
    pub fn open_slots(&self) -> Vec<usize> {
        if self.skipped > 0 || self.hoisted.is_empty() {
            return vec![];
        }
        let open = self.open_set();
        let scopes = self.hoisted.iter().filter(|scope| open.contains(scope.id));
        scopes.map(|scope| scope.slot).collect()
    }

    fn open_set(&self) -> Set {
        let mut ranges = self.ranges.borrow_mut();
        let start = || self.hoisted.iter().map(|scope| scope.start).min().unwrap_or(0);
        let ranges = ranges.get_or_insert_with(|| Box::new(Ranges::new(start(), &self.resolved)));
        self.follow(ranges);
        let end = self.position();
        match self.landed(ranges, end)[0].take() {
            Some(done) => join(ranges.state.defined.clone(), Some(done)).unwrap(),
            None => ranges.state.last.clone(),
        }
    }

    /// What is defined at the edges to `pc`: those that javac resolved there, and those that it
    /// had pending when the next instruction came.
    fn landed(&self, ranges: &Ranges, pc: usize) -> [Option<Set>; 2] {
        let mut landed = [None, None];
        for &edge in ranges.edges.get(&pc).into_iter().flatten() {
            let (defined, pending) = match edge {
                Edge::Jump(from) if self.jump_target(from) != pc => continue,
                Edge::Jump(from) => (
                    ranges.point(from).and_then(|point| point.after.clone()),
                    !ranges.resolved.contains(&from),
                ),
                Edge::Switch(from) => (ranges.point(from).and_then(|p| p.after.clone()), false),
                Edge::Try(from) => (self.first_defined(ranges, from), false),
            };
            let state = &mut landed[usize::from(pending)];
            *state = join(state.take(), defined);
        }
        landed
    }

    /// What is defined at the first instruction from `start` that is reached.
    fn first_defined(&self, ranges: &Ranges, start: usize) -> Option<Set> {
        let next = ranges.points.partition_point(|point| point.arrival.pc < start);
        let (mut pc, mut state) = match next.checked_sub(1).map(|i| &ranges.points[i]) {
            Some(point) => {
                let at = point.arrival.pc;
                let after = point.after.clone().filter(|_| point.falls);
                (at + instruction_length(&self.bytes, at, self.origin), after)
            }
            None => (ranges.start, Some(Set::default())),
        };
        if state.is_none() || ranges.points.get(next).is_some_and(|point| point.arrival.pc == start) {
            return ranges.points[next..].iter().find_map(|point| point.joined.clone());
        }
        while pc < start {
            self.define(&mut state, pc);
            pc += instruction_length(&self.bytes, pc, self.origin);
        }
        state
    }

    fn define(&self, state: &mut Option<Set>, pc: usize) {
        if let Some(slot) = self.stored_slot(pc)
            && let Some(scope) = self.hoisted.iter().find(|s| s.slot == slot && s.start <= pc)
            && !self.blanks.removes(pc)
            && let Some(state) = state
            && !state.contains(scope.id)
        {
            state.insert(scope.id);
        }
    }

    fn jump_target(&self, pc: usize) -> usize {
        if self.bytes[pc] == 0xc8 {
            return pc.wrapping_add_signed(word(&self.bytes, pc + 1) as isize);
        }
        let distant = self.distant_jumps.iter().find(|&&(from, _)| from == pc);
        distant.map_or_else(|| destination(&self.bytes, pc), |&(_, to)| to)
    }

    /// The jump at `pc` is about to get another target.
    pub(super) fn leave_target(&mut self, pc: usize) {
        if self.ranges.get_mut().is_some() {
            let target = self.jump_target(pc);
            if let Some(ranges) = self.ranges.get_mut() && target > pc {
                ranges.rewind(target);
            }
        }
    }

    /// Follows the code up to the current position.
    fn follow(&self, ranges: &mut Ranges) {
        let end = self.position();
        let handlers = &self.handlers[ranges.handlers.min(self.handlers.len())..];
        let handlers = handlers.iter().map(|handler| (handler.start, handler.entry));
        for (start, entry) in handlers.chain(self.catch_alls.iter().copied()) {
            let known = ranges.edges.get(&entry);
            if !known.is_some_and(|edges| edges.contains(&Edge::Try(start))) {
                ranges.land(Edge::Try(start), entry);
            }
        }
        ranges.handlers = self.handlers.len();
        while ranges.state.pc < end {
            let pc = ranges.state.pc;
            let next = pc + instruction_length(&self.bytes, pc, self.origin);
            let op = self.bytes[pc];
            let jumps = matches!(op, 0x99..=0xa7 | 0xaa..=0xb1 | 0xbf | 0xc6..=0xc8);
            if !jumps && !ranges.edges.contains_key(&pc) {
                self.define(&mut ranges.state.defined, pc);
                if let Some(defined) = &ranges.state.defined
                    && !Rc::ptr_eq(&defined.0, &ranges.state.last.0)
                    && !self.blanks.removes(pc)
                {
                    ranges.state.last = defined.clone();
                }
                ranges.state.pc = next;
                continue;
            }
            let arrival = ranges.state.clone();
            let [done, pending] = self.landed(ranges, pc);
            let state = &mut ranges.state;
            if done.is_some() {
                state.defined = join(state.defined.take(), done);
                state.last = state.defined.clone().unwrap_or_default();
            }
            let before = state.defined.clone();
            state.defined = join(state.defined.take(), pending);
            let joined = state.defined.clone();
            state.pc = next;
            let mut point = Point { arrival, joined, after: state.defined.clone(), falls: true };
            if state.defined.is_none() || self.blanks.removes(pc) {
                ranges.points.push(point);
                continue;
            }
            self.define(&mut state.defined, pc);
            point.after.clone_from(&state.defined);
            // A `goto` takes over the pending jumps, and is not emitted in dead code.
            if !matches!(op, 0xa7 | 0xc8) {
                state.last = state.defined.clone().unwrap_or_default();
            } else if let Some(before) = before {
                state.last = before;
            }
            let folded = jumps.then(|| self.folded.iter().rev().find(|(_, jump, _)| *jump == pc));
            let folded = folded.flatten().map(|fold| fold.2);
            point.falls = folded != Some(true)
                && !matches!(op, 0xa7 | 0xaa | 0xab | 0xac..=0xb1 | 0xbf | 0xc8);
            if !point.falls {
                state.defined = None;
            }
            ranges.points.push(point);
            match op {
                0x99..=0xa7 | 0xc6..=0xc8 if folded != Some(false) => {
                    ranges.land(Edge::Jump(pc), self.jump_target(pc));
                }
                0xaa | 0xab => {
                    let base = pc + 1 + switch_padding(self.origin + pc);
                    let mut last = pc;
                    for at in offset_positions(op, base, next) {
                        let target = pc.wrapping_add_signed(word(&self.bytes, at) as isize);
                        if target != last {
                            ranges.land(Edge::Switch(pc), target);
                            last = target;
                        }
                    }
                }
                _ => {}
            }
        }
    }
}
