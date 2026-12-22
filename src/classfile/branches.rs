use super::{Code, MAX_CODE, Result};
use crate::hash::{HashMap, HashSet};

type Scope = (usize, usize, usize);
pub(super) type LocalRanges = HashMap<Scope, Vec<(usize, usize)>>;

#[derive(Default)]
pub(super) struct BlankLocals {
    scopes: Vec<(Scope, Option<usize>)>,
    removed: Vec<std::ops::Range<usize>>,
    stores: Vec<(usize, usize)>,
    /// Case entries and the first slot of their bindings, which the dispatch may have stored in
    /// slots of earlier cases' blank locals.
    entries: Vec<(usize, usize)>,
    /// `goto`s over blank code that javac does not emit.
    jumps: Vec<usize>,
}

impl BlankLocals {
    pub(super) fn is_empty(&self) -> bool {
        self.removed.is_empty() && self.scopes.is_empty()
    }

    pub(crate) fn reaches(&self, pc: usize) -> bool {
        self.removed.iter().any(|r| r.end > pc)
            || self.scopes.iter().any(|((_, end, _), _)| *end > pc)
            || self.stores.iter().any(|(at, _)| *at > pc)
    }

    pub(super) fn append(&mut self, other: Self, base: usize) {
        self.removed.extend(
            other
                .removed
                .into_iter()
                .map(|r| base + r.start..base + r.end),
        );
        self.scopes.extend(
            other
                .scopes
                .into_iter()
                .map(|((s, e, slot), local)| ((base + s, base + e, slot), local)),
        );
        self.stores
            .extend(other.stores.into_iter().map(|(pc, slot)| (base + pc, slot)));
        self.entries
            .extend(other.entries.into_iter().map(|(pc, slot)| (base + pc, slot)));
        self.jumps
            .extend(other.jumps.into_iter().map(|pc| base + pc));
    }
}

/// The slots of the entries in a frame's locals.
pub(super) fn entry_slots(locals: &[super::Type]) -> Vec<usize> {
    locals
        .iter()
        .scan(0, |next, ty| {
            let slot = *next;
            *next += ty.width() as usize;
            Some(slot)
        })
        .collect()
}

/// Index of the entry at `slot` in a frame's locals. A wide hoisted binding takes two entries
/// until it is assigned, so the index differs between frames.
pub(super) fn frame_entry(locals: &[super::Type], slots: &[usize], slot: usize) -> Option<usize> {
    // Constants without a slot come before the local at theirs.
    let index = slots.partition_point(|&at| at <= slot).checked_sub(1)?;
    (slots[index] == slot && locals[index].width() > 0).then_some(index)
}

#[derive(Clone, Copy)]
pub(super) struct Instruction {
    pub(super) pc: usize,
    end: usize,
    pub(super) op: u8,
    pub(super) target: Option<usize>,
    removed: bool,
}

fn destination(bytes: &[u8], pc: usize) -> usize {
    let offset = i16::from_be_bytes([bytes[pc + 1], bytes[pc + 2]]);
    pc.wrapping_add_signed(offset.into())
}

fn instructions(bytes: &[u8]) -> Option<Vec<Instruction>> {
    let mut result = vec![];
    let mut pc = 0;
    while pc < bytes.len() {
        let op = bytes[pc];
        let len = match op {
            0x10 | 0x12 | 0x15..=0x19 | 0x36..=0x3a | 0xbc => 2,
            0x11
            | 0x13..=0x14
            | 0x84
            | 0x99..=0xa7
            | 0xb2..=0xb8
            | 0xbb
            | 0xbd
            | 0xc0..=0xc1
            | 0xc6..=0xc7 => 3,
            0xc5 => 4,
            0xb9..=0xba | 0xc8 => 5,
            0xc4 if bytes.get(pc + 1) == Some(&0x84) => 6,
            0xc4 => 4,
            0xaa | 0xab => instruction_length(bytes, pc, 0),
            0xa8 | 0xa9 | 0xc9..=0xff => return None,
            _ => 1,
        };
        let end = pc + len;
        let target = match op {
            0x99..=0xa7 | 0xc6..=0xc7 => Some(destination(bytes, pc)),
            0xc8 => Some(pc.wrapping_add_signed(word(bytes, pc + 1) as isize)),
            _ => None,
        };
        result.push(Instruction {
            pc,
            end,
            op,
            target,
            removed: false,
        });
        pc = end;
    }
    Some(result)
}

fn switch_entries(bytes: &[u8], pc: usize, end: usize) -> impl Iterator<Item = usize> {
    offset_positions(bytes[pc], pc + 1 + switch_padding(pc), end)
}

fn offset_positions(op: u8, base: usize, end: usize) -> impl Iterator<Item = usize> {
    let stride = if op == 0xaa { 4 } else { 8 };
    std::iter::once(base).chain((base + 12..end).step_by(stride))
}

pub(super) fn switch_targets<'a>(
    bytes: &'a [u8],
    op: &Instruction,
) -> impl Iterator<Item = usize> + use<'a> {
    let (pc, end) = (op.pc, op.end);
    matches!(op.op, 0xaa | 0xab)
        .then(|| switch_entries(bytes, pc, end))
        .into_iter()
        .flatten()
        .map(move |at| pc.wrapping_add_signed(word(bytes, at) as isize))
}

impl Instruction {
    fn protects_handler(self) -> bool {
        !self.removed && !matches!(self.op, 0xa7 | 0xc8)
    }

    fn successors(self, bytes: &[u8]) -> impl Iterator<Item = usize> + '_ {
        let switch = matches!(self.op, 0xaa | 0xab);
        let falls = !switch && !matches!(self.op, 0xa7 | 0xac..=0xb1 | 0xbf | 0xc8);
        self.target
            .into_iter()
            .chain(falls.then_some(self.end))
            .chain(
                switch
                    .then(|| switch_entries(bytes, self.pc, self.end))
                    .into_iter()
                    .flatten()
                    .map(move |at| self.pc.wrapping_add_signed(word(bytes, at) as isize)),
            )
    }
}

struct ControlFlow<'a> {
    bytes: &'a [u8],
    ops: &'a [Instruction],
    index: &'a [usize],
    handlers: &'a [super::Handler],
}

impl ControlFlow<'_> {
    fn trace(
        &self,
        roots: impl IntoIterator<Item = usize>,
        range: std::ops::Range<usize>,
        stop: impl Fn(usize) -> bool,
    ) -> (Vec<bool>, Vec<bool>) {
        let mut live = vec![false; range.len()];
        let mut work: Vec<_> = roots.into_iter().collect();
        let mut active = vec![false; self.handlers.len()];
        loop {
            while let Some(pc) = work.pop() {
                if !range.contains(&pc)
                    || pc == self.index.len() - 1
                    || std::mem::replace(&mut live[pc - range.start], true)
                {
                    continue;
                }
                if !stop(pc) {
                    work.extend(self.ops[self.index[pc]].successors(self.bytes));
                }
            }
            for (h, seen) in self.handlers.iter().zip(&mut active) {
                let first = h.start.max(range.start);
                let last = h.end.min(range.end);
                if !*seen
                    && range.contains(&h.entry)
                    && first < last
                    && self.ops[self.index[first]..self.index[last]]
                        .iter()
                        .any(|op| live[op.pc - range.start] && op.protects_handler())
                {
                    *seen = true;
                    if !live[h.entry - range.start] {
                        work.push(h.entry);
                    }
                }
            }
            if work.is_empty() {
                return (live, active);
            }
        }
    }
    fn incoming_bounds(&self, reachable: &[bool]) -> Vec<(usize, usize)> {
        let mut incoming = vec![(usize::MAX, 0); self.index.len()];
        let mut edge = |from: usize, to: usize| {
            let (min, max) = &mut incoming[to];
            *min = (*min).min(from);
            *max = (*max).max(from);
        };
        for op in self.ops.iter().filter(|op| reachable[op.pc]) {
            for target in op.successors(self.bytes) {
                edge(op.pc, target);
            }
        }
        for handler in self.handlers {
            for op in &self.ops[self.index[handler.start]..self.index[handler.end]] {
                if reachable[op.pc] && op.protects_handler() {
                    edge(op.pc, handler.entry);
                }
            }
        }
        incoming
    }
}

impl BlankLocals {
    /// For each slot which may still need a blank mark, the corresponding
    /// entry in this frame. Case bindings and existing marks take priority.
    fn candidates(&self, pc: usize, frame: &super::Frame) -> Vec<Option<usize>> {
        let at = self.entries.partition_point(|&(entry, _)| entry < pc);
        let limit = self.entries.get(at)
            .filter(|&&(entry, _)| entry == pc)
            .map_or(usize::MAX, |&(_, first)| first);
        let marked = super::local_marks(frame.locals.len(), &frame.uninitialized);
        let mut slots = Vec::with_capacity(frame.locals.len().min(limit));
        for (index, ty) in frame.locals.iter().enumerate() {
            if slots.len() >= limit {
                break;
            }
            // Constants do not occupy a slot and the second half of a wide
            // entry cannot be marked independently.
            let width = ty.width();
            if width > 0 {
                slots.push((marked.get(index).is_none_or(Option::is_none)).then_some(index));
                if width == 2 {
                    slots.push(None);
                }
            }
        }
        slots
    }

    fn ranges(
        &self,
        flow: &ControlFlow<'_>,
        reachable: &[bool],
        offsets: &[usize],
        frames: &mut std::collections::BTreeMap<usize, super::Frame>,
        metadata: bool,
    ) -> LocalRanges {
        let mut result = HashMap::default();
        if self.scopes.is_empty() {
            return result;
        }
        let incoming = flow.incoming_bounds(reachable);
        let mut slots = HashMap::default();
        for &((start, end, slot), frame_slot) in &self.scopes {
            let range = start..end;
            let first = self.stores.partition_point(|&(pc, _)| pc < start);
            let stores: HashSet<_> = self.stores[first..]
                .iter()
                .take_while(|&&(pc, _)| pc < end)
                .filter(|&&(pc, s)| s == slot && reachable[pc])
                .map(|&(pc, _)| pc)
                .collect();
            // A local is visible only where every incoming path has assigned it.
            let in_scope = &flow.ops[flow.index[start]..flow.index[end]];
            let roots = in_scope.iter().map(|op| op.pc).filter(|&pc| {
                let (min, max) = incoming[pc];
                reachable[pc] && (pc == 0 || min < start || max >= end)
            });
            let (unassigned, _) = flow.trace(roots, range, |pc| stores.contains(&pc));
            if let Some(frame_slot) = frame_slot {
                for (&pc, frame) in frames.range_mut(start..=end) {
                    if (pc == end || unassigned[pc - start])
                        && let Some(local) = slots.entry(pc)
                            .or_insert_with(|| self.candidates(pc, frame))
                            .get_mut(frame_slot)
                            .and_then(Option::take)
                    {
                        frame.uninitialized.push((local, None));
                    }
                }
            }
            // Frame marks are needed even without a local variable table or
            // type annotations. Only those attributes use the live ranges.
            if !metadata {
                continue;
            }
            let spans: &mut Vec<(usize, usize)> = result.entry((start, end, slot)).or_default();
            for op in in_scope {
                let (from, to) = (offsets[op.pc], offsets[op.end]);
                if from == to || unassigned[op.pc - start] {
                    continue;
                }
                if let Some((_, last)) = spans.last_mut()
                    && *last == from
                {
                    *last = to;
                } else {
                    spans.push((from, to));
                }
            }
        }
        result
    }
}

impl Code {
    /// The local that the instruction at `pc` stores to.
    fn stored_slot(&self, pc: usize) -> Option<usize> {
        let bytes = &self.bytes;
        match bytes[pc] {
            0x36..=0x3a => Some(bytes[pc + 1].into()),
            op @ 0x3b..=0x4e => Some(usize::from((op - 0x3b) % 4)),
            0xc4 if matches!(bytes[pc + 1], 0x36..=0x3a) => {
                Some(u16::from_be_bytes([bytes[pc + 2], bytes[pc + 3]]).into())
            }
            _ => None,
        }
    }

    /// Whether code since `start` stores to `slot`, which opens javac's live range for it.
    pub fn stores_since(&self, start: usize, slot: usize) -> bool {
        let bytes = &self.bytes;
        let mut pc = start;
        while pc < bytes.len() {
            if self.stored_slot(pc) == Some(slot) {
                return true;
            }
            pc += instruction_length(bytes, pc, self.origin);
        }
        false
    }

    /// Notes that the scope of a hoisted variable starts here.
    pub fn open_scope(&mut self, slot: usize) {
        let start = self.position();
        self.hoisted.retain(|&(at, _)| at != slot);
        self.hoisted.push((slot, start));
    }

    pub fn has_scopes(&self) -> bool {
        !self.hoisted.is_empty()
    }

    /// Forgets the hoisted variables at `slot` and above.
    pub fn close_scopes(&mut self, slot: usize) {
        self.hoisted.retain(|&(at, _)| at < slot);
    }

    /// Whether the live range of the hoisted variable at `slot` is open, as javac's
    /// `state.defined` has it: jumps that are pending here do not count yet.
    pub fn range_open(&self, slot: usize) -> Option<bool> {
        let &(_, start) = self.hoisted.iter().find(|(at, _)| *at == slot)?;
        if self.skipped > 0 || !self.stores_since(start, slot) {
            return Some(false);
        }
        let end = self.position();
        let removed: Vec<_> = self.blanks.removed.iter().filter(|r| r.end > start).collect();
        let resolved: HashSet<_> = self.resolved.iter().filter(|&&pc| pc >= start).collect();
        let mut tries: Vec<_> = self.handlers.iter().filter(|h| h.start >= start).collect();
        tries.sort_by_key(|h| std::cmp::Reverse(h.start));
        let join = |a: Option<bool>, b: Option<bool>| match (a, b) {
            (Some(a), Some(b)) => Some(a && b),
            (a, b) => a.or(b),
        };
        // Whether the variable is defined at the jumps to a position: those that javac resolved
        // there, and those that it had pending when the next instruction came.
        let mut landing = HashMap::<usize, [Option<bool>; 2]>::default();
        let land = |landing: &mut HashMap<_, [_; 2]>, at, pending: bool, defined| {
            let state = &mut landing.entry(at).or_default()[usize::from(pending)];
            *state = join(*state, Some(defined));
        };
        // `state` is `None` after a jump, but javac's keeps what `last` has until code follows.
        let (mut state, mut last, mut pc) = (Some(false), false, start);
        while pc < end {
            let next = pc + instruction_length(&self.bytes, pc, self.origin);
            let op = self.bytes[pc];
            let [done, pending] = landing.remove(&pc).unwrap_or_default();
            if done.is_some() {
                state = join(state, done);
                last = state == Some(true);
            }
            let before = state;
            state = join(state, pending);
            let Some(mut defined) = state else {
                pc = next;
                continue;
            };
            while let Some(handler) = tries.pop_if(|h| h.start <= pc) {
                land(&mut landing, handler.entry, false, defined);
            }
            if removed.iter().any(|r| r.contains(&pc)) {
                pc = next;
                continue;
            }
            defined |= self.stored_slot(pc) == Some(slot);
            // A `goto` takes over the pending jumps, and is not emitted in dead code.
            last = match op {
                0xa7 | 0xc8 => before.unwrap_or(last),
                _ => defined,
            };
            let folded = self.folded.iter().find(|(_, jump, _)| *jump == pc).map(|f| f.2);
            let target = match op {
                _ if folded == Some(false) => None,
                0x99..=0xa7 | 0xc6..=0xc8 => Some(self.jump_target(pc)),
                _ => None,
            };
            if let Some(target) = target.filter(|&to| to > pc) {
                land(&mut landing, target, !resolved.contains(&pc), defined);
            }
            if matches!(op, 0xaa | 0xab) {
                let base = pc + 1 + switch_padding(self.origin + pc);
                for at in offset_positions(op, base, next) {
                    let target = pc.wrapping_add_signed(word(&self.bytes, at) as isize);
                    land(&mut landing, target, false, defined);
                }
            }
            let falls = folded != Some(true)
                && !matches!(op, 0xa7 | 0xaa | 0xab | 0xac..=0xb1 | 0xbf | 0xc8);
            state = falls.then_some(defined);
            pc = next;
        }
        match landing.get(&end) {
            Some(&[done @ Some(_), _]) => join(state, done),
            _ => Some(last),
        }
    }

    /// The hoisted slots whose live range pending jumps can change: those stored or declared since
    /// the last position that no jump or handler passes.
    pub fn joining_slots(&self) -> Vec<usize> {
        let end = self.position();
        let mut tries: Vec<_> = self.handlers.iter().collect();
        tries.sort_by_key(|h| std::cmp::Reverse(h.start));
        let (mut quiet, mut reach, mut pc) = (0, 0, 0);
        let mut stored = vec![];
        while pc < end {
            if reach < pc {
                quiet = pc;
                stored.clear();
            }
            while let Some(handler) = tries.pop_if(|h| h.start <= pc) {
                reach = reach.max(handler.entry);
            }
            stored.extend(self.stored_slot(pc));
            let next = pc + instruction_length(&self.bytes, pc, self.origin);
            let op = self.bytes[pc];
            match op {
                0x99..=0xa7 | 0xc6..=0xc8 => reach = reach.max(self.jump_target(pc)),
                0xaa | 0xab => {
                    let base = pc + 1 + switch_padding(self.origin + pc);
                    for at in offset_positions(op, base, next) {
                        reach = reach.max(pc.wrapping_add_signed(word(&self.bytes, at) as isize));
                    }
                }
                _ => {}
            }
            pc = next;
        }
        let joins = |&(slot, start): &(usize, usize)| {
            (start >= quiet || stored.contains(&slot)).then_some(slot)
        };
        self.hoisted.iter().filter_map(joins).collect()
    }

    fn jump_target(&self, pc: usize) -> usize {
        if self.bytes[pc] == 0xc8 {
            return pc.wrapping_add_signed(word(&self.bytes, pc + 1) as isize);
        }
        let distant = self.distant_jumps.iter().find(|&&(from, _)| from == pc);
        distant.map_or_else(|| destination(&self.bytes, pc), |&(_, to)| to)
    }

    pub fn empty_since(&self, start: usize) -> bool {
        let end = self.position();
        let mut from = start;
        while from < end {
            let removed = self.blanks.removed.iter().rev();
            let Some(to) = removed.filter(|r| r.start <= from && r.end > from).map(|r| r.end).max()
            else {
                return false;
            };
            from = to;
        }
        true
    }

    pub(super) fn discard_assertion_init(&mut self) -> Result<()> {
        if self.assertion_init_end > 0 {
            self.blanks.removed.push(0..self.assertion_init_end);
            self.assertion_stack = 0;
            self.compact()?;
        }
        Ok(())
    }

    pub fn blank_scope(
        &mut self,
        default: std::ops::Range<usize>,
        slot: usize,
        frame_slot: Option<usize>,
        metadata: bool,
    ) {
        let start = default.end;
        let end = self.position();
        self.blanks.removed.push(default);
        let frames = self.frames.range(start..=end).any(|(_, f)| {
            frame_slot
                .is_none_or(|slot| frame_entry(&f.locals, &entry_slots(&f.locals), slot).is_some())
        });
        if metadata || frames {
            self.blanks
                .scopes
                .push(((start, end, slot), frame_slot.filter(|_| frames)));
        }
    }

    /// Marks a `goto` over blank code, which goes even where javac fixed its target.
    pub fn blank_jump(&mut self, jump: usize) {
        self.blanks.jumps.push(jump);
    }

    /// Marks the `goto` that ends the code before `adopter`, if `adopter` only takes over the
    /// jumps pending there.
    pub(super) fn blank_adopted(&mut self, mut adopter: usize) {
        while !self.fixed.contains(&adopter) {
            let ends = |s: &Self, jump: usize| {
                s.bytes[jump] == 0xa7
                    && (jump + 3 == adopter
                        || jump + 6 == adopter
                            && s.bytes[jump + 3] == 0xa7
                            && s.frames.contains_key(&(jump + 3))
                            && !s.fixed.contains(&(jump + 3)))
            };
            let Some(jump) = self.branches_to(adopter).into_iter().find(|&jump| ends(self, jump))
            else {
                return;
            };
            self.blank_jump(jump);
            adopter = jump;
        }
    }

    /// Marks a case entry whose pattern bindings start at `first_slot`.
    pub fn case_entry(&mut self, first_slot: usize) {
        self.blanks.entries.push((self.position(), first_slot));
    }

    pub fn blank_store(&mut self, slot: usize) {
        self.blanks.stores.push((self.position(), slot));
    }

    /// Replaces a constant condition's code from `start` with javac's: a `goto` if `taken`, else
    /// nothing. Returns the remaining jumps, or `None` if metadata points into the code. `lines`
    /// is the state before the code, if known.
    pub fn drop_condition(
        &mut self,
        start: usize,
        taken: bool,
        lines: Option<super::debug::LineState>,
    ) -> Option<Vec<usize>> {
        let classes = self.take_class_references(start);
        let discarded = self.discard_since(start);
        self.class_references.extend(classes.map(|class| (start, class)));
        if !discarded {
            return None;
        }
        // The next instruction gets the line that the code took.
        match lines {
            Some(lines) => self.debug.restore_lines(lines),
            None => self.debug.reopen_line(start),
        }
        Some(if taken {
            vec![self.constant_goto()]
        } else {
            vec![]
        })
    }

    /// Removes self-contained code from `start`, such as a condition javac does not compile.
    pub fn discard_since(&mut self, start: usize) -> bool {
        let end = self.bytes.len();
        if self
            .distant_jumps
            .iter()
            .any(|&(from, to)| from >= start || to > start)
            || self.helper_uses.iter().any(|(pc, _)| *pc >= start)
            || self
                .handlers
                .iter()
                .any(|h| h.end > start || h.entry > start)
            || self.blanks.reaches(start)
            || self.type_annotations.iter().any(|batch| !batch.is_empty())
            || self.outer_this_store.is_some_and(|store| store.end > start)
        {
            return false;
        }
        self.bytes.truncate(start);
        drop(self.take_class_references(start));
        self.debug.retract(start, end);
        self.frames.split_off(&(start + 1));
        self.folded.retain(|&(at, ..)| at < start);
        self.fixed.retain(|&pc| pc <= start);
        for (_, from) in &mut self.hoisted {
            *from = (*from).min(start);
        }
        self.resolved.retain(|&pc| pc < start);
        self.blanks.entries.retain(|&(pc, _)| pc <= start);
        if let Some(accessors) = &mut self.record_accessors {
            accessors.retain(|&(_, to)| to <= start);
        }
        self.dead_jumps.retain(|&pc| pc < start);
        self.blanks.jumps.retain(|&pc| pc < start);
        let displaced = self.landing.0 > start;
        for landing in [&mut self.landing, &mut self.previous_landing] {
            if landing.0 > start {
                *landing = (start, vec![]);
            }
            landing.1.retain(|&pc| pc < start);
        }
        // Landings in the removed code displaced the branches that are pending here again.
        if displaced {
            self.landing.1 = self.branches_to(start);
        }
        if self
            .constant_push
            .as_ref()
            .is_some_and(|(at, _)| *at >= start)
        {
            self.constant_push = None;
        }
        true
    }

    pub fn fold_condition(&mut self, start: usize, jump: usize, taken: bool) {
        if taken {
            self.dead = true;
            self.constant_end = jump + 3;
        } else {
            self.dead_jumps.push(jump);
        }
        self.folded.push((start, jump, taken));
    }

    /// Returns `false` and leaves the code intact if the method is too large even after compaction.
    pub(super) fn compact_branches(&mut self) -> Result<bool> {
        let Some(mut ops) = instructions(&self.bytes) else {
            return Ok(true);
        };
        let len = self.bytes.len();
        let mut index = vec![0; len + 1];
        for (i, op) in ops.iter().enumerate() {
            index[op.pc] = i;
        }
        index[len] = ops.len();
        for &(from, to) in &self.distant_jumps {
            ops[index[from]].target = Some(to);
        }
        for &(start, jump, taken) in &self.folded {
            let target = ops[index[jump]].target.expect("condition ends in a branch");
            let op = &mut ops[index[start]];
            op.op = 0xa7;
            op.target = Some(if taken { target } else { jump + 3 });
            op.removed = !taken;
        }

        if self.labeled_goto || self.wide {
            // Folded branches can land on fallthrough instructions without a verifier frame.
            let mut threaded = false;
            for i in 0..ops.len() {
                let Some(mut target) = ops[i].target.filter(|&target| target < len) else {
                    continue;
                };
                // A pending branch joins the chain of the goto at its target, which can join
                // the next one.
                let mut from = ops[i].pc;
                for _ in 0..16 {
                    let next = ops[index[target]];
                    if next.op == 0xa7
                        && let Some(to) = next.target.filter(|&to| to < len)
                        && to != target
                        && to != ops[i].pc
                        && !self.resolved.contains(&from)
                        // javac finds no `goto` at the target of a wide jump.
                        && (!self.wide || target > from)
                        && !self.blanks.jumps.contains(&ops[i].pc)
                        // A `goto` in removed code is not there to join.
                        && !self.blanks.removed.iter().any(|r| r.contains(&target))
                        && self.frames.contains_key(&to)
                    {
                        ops[i].target = Some(to);
                        threaded = true;
                        from = next.pc;
                        target = to;
                    } else {
                        break;
                    }
                }
            }
            if !threaded
                && !self.unreachable
                && self.folded.is_empty()
                && self.blanks.is_empty()
                && !self.wide
            {
                return Ok(len <= MAX_CODE);
            }
        }
        for range in &self.blanks.removed {
            for op in &mut ops[index[range.start]..index[range.end]] {
                op.op = 0xa7;
                op.target = Some(range.end);
                op.removed = true;
            }
        }
        let flow = ControlFlow {
            bytes: &self.bytes,
            ops: &ops,
            index: &index,
            handlers: &self.handlers,
        };
        // javac emits a handler at an entry point even when its range ends up empty, unless the
        // `try` is dead.
        let mut empty_handlers: Vec<_> = self
            .handlers
            .iter()
            .filter(|h| h.entry < len && self.frames.contains_key(&h.entry))
            .filter(|h| h.start >= h.end || ops[index[h.start]..index[h.end]].iter().all(|op| op.removed))
            .map(|h| (h.start, h.entry))
            .collect();
        let mut empty_entries = vec![];
        let (reachable, active_handlers) = loop {
            let roots = std::iter::once(0).chain(empty_entries.iter().copied());
            let flow = flow.trace(roots, 0..len + 1, |_| false);
            let known = empty_entries.len();
            empty_handlers.retain(|&(start, entry)| {
                let live = flow.0[start];
                empty_entries.extend(live.then_some(entry));
                !live
            });
            if empty_entries.len() == known {
                break flow;
            }
        };
        let mut live = reachable.clone();
        for range in &self.blanks.removed {
            live[range.clone()].fill(false);
        }

        // A position javac fixed stays fixed after the blank code following it.
        let mut fixed: std::collections::BTreeSet<_> = self.fixed.iter().copied().collect();
        let mut ranges: Vec<_> = self.blanks.removed.iter().collect();
        ranges.sort_by_key(|r| r.start);
        for range in ranges {
            if fixed.contains(&range.start) {
                fixed.insert(range.end);
            }
        }
        let blank_jumps: HashSet<_> = self.blanks.jumps.iter().copied().collect();
        // Offsets from the end let us drop jumps over dead code in one reverse pass.
        let mut offsets = vec![0; len + 1];
        let mut size = 0;
        // Like javac's `Code.resolve`, which fixes the position after eliding a goto there.
        let mut elided_at = None;
        for op in ops.iter().filter(|_| self.wide) {
            live[op.pc] &= !op.removed && !blank_jumps.contains(&op.pc);
        }
        for op in ops.iter().rev().filter(|_| !self.wide) {
            if live[op.pc] {
                let blank = blank_jumps.contains(&op.pc);
                // A goto javac also emitted before a fixed position and the elided goto.
                let kept = |&(at, pc): &(usize, usize)| {
                    at == size && op.pc < pc && fixed.range(op.pc + 1..=pc).next().is_some()
                };
                if op.op == 0xa7
                    && op.target.is_some_and(|t| {
                        t > op.pc
                            && offsets[t] == size
                            && (blank
                                || fixed.range(op.pc + 1..=t).next().is_none()
                                    && !elided_at.as_ref().is_some_and(kept))
                    })
                {
                    if !blank {
                        elided_at = Some((size, op.pc));
                    }
                    live[op.pc] = false;
                } else {
                    size += if op.target.is_some() {
                        3
                    } else {
                        op.end - op.pc
                    };
                }
            }
            offsets[op.pc] = size;
        }
        if self.wide || ops.iter().any(|op| matches!(op.op, 0xaa | 0xab)) {
            size = 0;
            for op in &ops {
                offsets[op.pc] = size;
                if live[op.pc] {
                    size += match op.op {
                        0xaa | 0xab => {
                            op.end - op.pc - switch_padding(op.pc) + switch_padding(size)
                        }
                        0xa7 if self.wide => 5,
                        _ if op.target.is_some() => 3 + 5 * usize::from(self.wide),
                        _ => op.end - op.pc,
                    };
                }
            }
            offsets[len] = size;
        } else {
            for offset in &mut offsets {
                *offset = size - *offset;
            }
        }
        if size > MAX_CODE {
            // For `distant_tries`.
            for h in &mut self.handlers {
                h.end = offsets[h.end];
                h.entry = offsets[h.entry];
            }
            return Ok(false);
        }
        let mut bytes = Vec::with_capacity(size);
        for op in ops.iter().filter(|op| live[op.pc]) {
            if let Some(target) = op.target {
                if self.wide {
                    // javac's fat `Code.emitJump`.
                    if op.op != 0xa7 {
                        bytes.extend([negated(op.op), 0, 8]);
                    }
                    let delta = offsets[target] as i32 - bytes.len() as i32;
                    bytes.push(0xc8);
                    bytes.extend(delta.to_be_bytes());
                } else {
                    let delta = offsets[target] as isize - bytes.len() as isize;
                    let Ok(offset) = i16::try_from(delta) else {
                        self.far = true;
                        return Ok(true);
                    };
                    bytes.push(op.op);
                    bytes.extend(offset.to_be_bytes());
                }
            } else if matches!(op.op, 0xaa | 0xab) {
                relocate_switch(&self.bytes[op.pc..op.end], op.pc, &offsets, &mut bytes);
            } else {
                bytes.extend(&self.bytes[op.pc..op.end]);
            }
        }
        let metadata = self.debug.has_local_ranges()
            || self.type_annotations.iter().any(|batch| !batch.is_empty());
        let ranges = self.blanks.ranges(&flow, &reachable, &offsets, &mut self.frames, metadata);
        let mut handler_indices = vec![];
        let mut next_handler = 0u16;
        self.handlers.retain_mut(|h| {
            h.start = offsets[h.start];
            h.end = offsets[h.end];
            // A range can hold a single `goto`.
            let entered = active_handlers[handler_indices.len()] || live[h.entry];
            h.entry = offsets[h.entry];
            let keep = entered && h.start < h.end;
            handler_indices.push(keep.then_some(next_handler));
            next_handler += u16::from(keep);
            keep
        });
        // Preserve frames at eliminated jumps that still serve as incoming branch targets.
        let targets: crate::hash::HashSet<_> = ops
            .iter()
            .filter(|op| live[op.pc])
            .flat_map(|op| {
                let switch = switch_targets(&self.bytes, op);
                op.target.into_iter().chain(switch)
            })
            .map(|t| offsets[t])
            .chain(self.handlers.iter().map(|h| h.entry))
            .chain(empty_entries.iter().map(|&entry| offsets[entry]))
            .collect();
        let mut frames = std::collections::BTreeMap::new();
        let mut wide = std::collections::BTreeMap::new();
        for (pc, mut frame) in std::mem::take(&mut self.frames) {
            let new_pc = offsets[pc];
            let target = targets.contains(&new_pc);
            if reachable[pc] && (target || self.wide && frame.entry) {
                frame.relocate(|at| offsets[at]);
                let frames = if target { &mut frames } else { &mut wide };
                frames.insert(new_pc, frame);
            }
        }
        if self.wide {
            let live: Vec<_> = ops.iter().filter(|op| live[op.pc]).collect();
            for op in live.iter().filter(|op| op.target.is_some() && op.op != 0xa7) {
                let after = self.wide_frames.remove(&op.end);
                let mut after = after.ok_or("wide conditional jump without a frame")?;
                after.relocate(|at| offsets[at]);
                if !frames.contains_key(&offsets[op.end]) {
                    wide.insert(offsets[op.end], after);
                }
            }
            self.settle_wide_frames(&live, &offsets, &frames, &mut wide);
            frames.append(&mut wide);
        }
        self.frames = frames;
        self.distant_jumps.clear();
        self.initialized_this_at = offsets[self.initialized_this_at];
        self.assertion_init_end = offsets[self.assertion_init_end];
        if let Some(store) = self.outer_this_store {
            self.outer_this_store = live[store.end - 3].then_some(super::OuterStore {
                start: offsets[store.start],
                end: offsets[store.end],
                ..store
            });
        }
        self.debug.relocate(&offsets, &ranges);
        self.helper_uses.retain_mut(|(pc, _)| {
            let keep = live[*pc];
            *pc = offsets[*pc];
            keep
        });
        for (pc, _) in &mut self.enum_switches {
            *pc = offsets[*pc];
        }
        self.missing_parameters.retain(|(pc, _)| live[*pc]);
        self.class_references.retain_mut(|(pc, _)| {
            let keep = *pc == len || reachable[*pc];
            *pc = offsets[*pc];
            keep
        });
        for &(start, _, _) in &self.folded {
            live[start] = false;
        }
        for group in &mut self.type_annotations {
            group
                .retain_mut(|a| relocate_annotation(&mut a.bytes, &offsets, &live, &handler_indices, &ranges));
        }
        self.bytes = bytes;
        self.wide = false;
        Ok(true)
    }
}

/// javac's `Code.negate`.
fn negated(op: u8) -> u8 {
    match op {
        0xc6 => 0xc7,
        0xc7 => 0xc6,
        _ => ((op + 1) ^ 1) - 1,
    }
}

fn word(bytes: &[u8], at: usize) -> i32 {
    i32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

fn switch_padding(pc: usize) -> usize {
    (4 - (pc + 1) % 4) % 4
}

/// Appends the instruction `switch`, which was at `pc`.
fn relocate_switch(switch: &[u8], pc: usize, offsets: &[usize], out: &mut Vec<u8>) {
    let next = out.len();
    out.push(switch[0]);
    out.resize(out.len() + switch_padding(next), 0);
    let mut start = 1 + switch_padding(pc);
    for at in offset_positions(switch[0], start, switch.len()) {
        out.extend_from_slice(&switch[start..at]);
        let target = pc.wrapping_add_signed(word(switch, at) as isize);
        out.extend(((offsets[target] as i64 - next as i64) as i32).to_be_bytes());
        start = at + 4;
    }
    out.extend_from_slice(&switch[start..]);
}

/// javac's choice between `tableswitch` and `lookupswitch` in `Gen.handleSwitch`.
fn fits_table(low: i32, high: i32, count: usize) -> bool {
    let (width, count) = (i64::from(high) - i64::from(low) + 1, count as i64);
    count > 0 && 4 + width + 3 * 3 <= 3 + 2 * count + 3 * count
}

/// The switch at `pc` with other keys, given in pairs of the old and the new key.
fn rekeyed_switch(bytes: &[u8], pc: usize, keys: &[(i32, i32)]) -> Vec<u8> {
    let base = pc + 1 + switch_padding(pc);
    let target = |key: i32| {
        if bytes[pc] == 0xaa {
            word(bytes, base + 12 + (key - word(bytes, base + 4)) as usize * 4)
        } else {
            let mut pairs = (base + 8..).step_by(8);
            word(bytes, pairs.find(|&at| word(bytes, at) == key).unwrap() + 4)
        }
    };
    let mut keys: Vec<_> = keys.iter().map(|&(old, new)| (new, target(old))).collect();
    keys.sort_unstable();
    let (low, high) = (keys[0].0, keys[keys.len() - 1].0);
    let table = fits_table(low, high, keys.len());
    let mut out = vec![if table { 0xaa } else { 0xab }];
    out.resize(1 + switch_padding(pc), 0);
    let default = word(bytes, base);
    out.extend(default.to_be_bytes());
    if table {
        out.extend(low.to_be_bytes());
        out.extend(high.to_be_bytes());
        let mut keys = keys.into_iter().peekable();
        for key in low..=high {
            let target = keys.next_if(|&(k, _)| k == key).map_or(default, |(_, to)| to);
            out.extend(target.to_be_bytes());
        }
    } else {
        out.extend((keys.len() as i32).to_be_bytes());
        for (key, target) in keys {
            out.extend(key.to_be_bytes());
            out.extend(target.to_be_bytes());
        }
    }
    out
}

#[derive(Clone, Copy)]
pub(crate) struct SwitchEdge {
    switch: usize,
    offset: usize,
}

impl Code {
    /// javac's `Gen.handleSwitch`: picks `tableswitch` or `lookupswitch` by its cost model. Returns
    /// the edges for each key's group and the default edges, including unused table entries.
    pub(crate) fn integer_switch(
        &mut self,
        keys: &mut [(i32, usize)],
    ) -> (Vec<(usize, SwitchEdge)>, Vec<SwitchEdge>) {
        keys.sort_unstable_by_key(|(key, _)| *key);
        let (low, high) = match keys {
            [] => (0, 0),
            [first, .., last] => (first.0, last.0),
            [only] => (only.0, only.0),
        };
        let table = fits_table(low, high, keys.len());
        let switch = self.position();
        self.op(if table { 0xaa } else { 0xab }, -1);
        self.bytes
            .resize(self.bytes.len() + switch_padding(self.origin + switch), 0);
        self.switches = true;
        let base = self.bytes.len();
        let mut defaults = vec![SwitchEdge {
            switch,
            offset: base,
        }];
        self.bytes.extend([0; 4]);
        if table {
            self.bytes.extend(low.to_be_bytes());
            self.bytes.extend(high.to_be_bytes());
        } else {
            self.bytes.extend((keys.len() as i32).to_be_bytes());
        }
        let mut edges = Vec::with_capacity(keys.len());
        for &(key, group) in keys.iter() {
            if table {
                let offset = base + 12 + (i64::from(key) - i64::from(low)) as usize * 4;
                while self.bytes.len() < offset {
                    defaults.push(SwitchEdge {
                        switch,
                        offset: self.bytes.len(),
                    });
                    self.bytes.extend([0; 4]);
                }
            } else {
                self.bytes.extend(key.to_be_bytes());
            }
            edges.push((
                group,
                SwitchEdge {
                    switch,
                    offset: self.bytes.len(),
                },
            ));
            self.bytes.extend([0; 4]);
        }
        (edges, defaults)
    }

    /// Like javac's `Code.entryPoint`, resolves pending jumps here.
    pub(crate) fn land_switch(&mut self, edges: &[SwitchEdge], locals: Vec<super::Type>) {
        self.resolve_pending();
        self.dead = false;
        let target = self.mark(locals);
        self.patch_switch(edges, target);
    }

    pub(crate) fn patch_switch(&mut self, edges: &[SwitchEdge], target: usize) {
        for edge in edges {
            let delta = (target - edge.switch) as i32;
            self.bytes[edge.offset..edge.offset + 4].copy_from_slice(&delta.to_be_bytes());
        }
    }

    pub(crate) fn negate_jump(&mut self, jump: usize) {
        self.bytes[jump] = negated(self.bytes[jump]);
    }

    /// Like javac's `Code.resolve`, drops a `goto` to the next instruction if nothing has landed
    /// after it.
    pub(crate) fn elide_goto(&mut self, jump: usize) -> bool {
        let end = self.bytes.len();
        // Branches landed here since the goto are still pending in javac, which resolves the goto
        // first and lands them where it was.
        let pending = self.landing.0 == end
            && !self.landing.1.is_empty()
            && self.depth == 0
            && self.frames.get(&end).is_some_and(|f| f.stack.is_none());
        if self.wide
            || jump + 3 != end
            || self.bytes[jump] != 0xa7
            || self.frames.contains_key(&end) && !pending
            || self.fixed.last() == Some(&end)
            || self.distant_jumps.iter().any(|&(from, _)| from == jump)
            || self
                .folded
                .iter()
                .any(|&(start, at, _)| start >= jump || at >= jump)
            || self.helper_uses.iter().any(|(pc, _)| *pc >= jump)
            || self
                .handlers
                .iter()
                .any(|h| h.end > jump || h.entry >= jump)
            || self.blanks.reaches(jump)
        {
            return false;
        }
        self.bytes.truncate(jump);
        for (pc, _) in &mut self.class_references {
            *pc = (*pc).min(jump);
        }
        if let Some(i) = self.dead_jumps.iter().position(|&pc| pc == jump) {
            self.dead_jumps.swap_remove(i);
        } else {
            self.dead = false;
        }
        self.fixed.retain(|&pc| pc <= jump);
        for (_, start) in &mut self.hoisted {
            *start = (*start).min(jump);
        }
        self.resolved.retain(|&pc| pc < jump);
        for (pc, _) in &mut self.blanks.entries {
            *pc = (*pc).min(jump);
        }
        self.landing.1.retain(|&pc| pc < jump);
        self.debug.retract(jump, end);
        for entry in self.type_annotations.iter_mut().flatten() {
            let annotation = &mut entry.bytes;
            if let 0x40 | 0x41 = annotation[0] {
                let word = |i| u16::from_be_bytes([annotation[i], annotation[i + 1]]);
                let start = usize::from(word(3));
                if (jump + 1..=end).contains(&(start + usize::from(word(5)))) {
                    let length = jump.saturating_sub(start) as u16;
                    annotation[5..7].copy_from_slice(&length.to_be_bytes());
                }
            }
        }
        // Branches that landed before the goto are pending again.
        let mut landed = match std::mem::take(&mut self.previous_landing) {
            (at, landed) if at == jump => landed,
            _ if self.landing.0 == jump => vec![],
            _ => self.branches_to(jump),
        };
        if self.landing.0 == jump {
            landed.append(&mut self.landing.1);
        }
        let moved = self.frames.remove(&end).map(|frame| {
            let locals = (*frame.locals).clone();
            self.frames.entry(jump).or_insert(frame);
            self.frame(locals);
            let moved = std::mem::take(&mut self.landing.1);
            for &branch in &moved {
                self.retarget(branch, jump);
            }
            moved
        });
        landed.extend(moved.iter().flatten());
        self.landing = (jump, landed);
        self.adopting = Some(jump);
        self.elided = jump;
        // javac adopts the branches without emitting a goto after dead code, so a goto before
        // them is the last instruction when they resolve.
        if let Some(moved) = moved
            && let Some(&before) = moved
                .iter()
                .find(|&&pc| pc + 3 == jump && self.bytes[pc] == 0xa7)
        {
            self.elide_goto(before);
        }
        true
    }

    /// A `goto` for a condition that is constant. javac emits it only once something needs the
    /// condition's jumps.
    pub fn constant_goto(&mut self) -> usize {
        let start = self.position();
        let jump = self.jump(0xa7, 0);
        if self.elided != start {
            self.constant_end = self.position();
        }
        jump
    }

    /// Forgets that the `goto` ending at `end` was elided if javac never emitted it.
    pub fn forget_constant_goto(&mut self, end: usize) {
        if self.constant_end == end && self.elided + 3 == end {
            self.elided = super::NO_JUMP;
        }
    }

    pub fn emits_constant_goto(&mut self) {
        self.constant_end = super::NO_JUMP;
    }

    /// Whether javac emits one of `jumps`.
    pub fn any_emitted(&self, jumps: &[usize]) -> bool {
        jumps.iter().any(|jump| *jump != super::NO_JUMP && !self.dead_jumps.contains(jump))
    }

    /// Emits a `goto` to here again that was removed last. javac keeps it if it resolves other
    /// jumps before it.
    pub fn restore_goto(&mut self) {
        let start = self.position();
        if self.elided != start
            || self.landing.0 != start
            || self.wide
            || !self.frames.contains_key(&start)
        {
            return;
        }
        let mut landed = std::mem::take(&mut self.landing.1);
        landed.extend(self.branches_to(start));
        landed.sort_unstable();
        landed.dedup();
        self.bytes.extend([0xa7, 0, 3]);
        let end = self.position();
        for &branch in &landed {
            self.retarget(branch, end);
        }
        // A switch may also jump to the `goto`.
        if let Some(frame) = self.frames.get(&start).cloned() {
            self.frames.insert(end, frame);
        }
        self.landing = (end, landed);
        self.landing.1.push(start);
        self.adopting = None;
    }

    /// Branches to `target`, the end of the code, when the landings there are no longer known.
    fn branches_to(&mut self, target: usize) -> Vec<usize> {
        if !self.frames.contains_key(&target) {
            return vec![];
        }
        // Switch padding in a nested buffer counts from its origin.
        let shift = if self.switches { self.origin % 4 } else { 0 };
        let Some(ops) = instructions(&[&[0; 3][..shift], &self.bytes[..]].concat()) else {
            // Keeps a goto to here, whose elision would retarget every branch.
            if self.fixed.last() != Some(&target) {
                self.fixed.push(target);
            }
            return vec![];
        };
        let near = ops.iter().filter(|op| op.target == Some(target + shift));
        let distant = self.distant_jumps.iter().filter(|&&(_, to)| to == target);
        near.map(|op| op.pc - shift)
            .chain(distant.map(|&(from, _)| from))
            .collect()
    }

    fn retarget(&mut self, branch: usize, target: usize) {
        if let Some(distant) = self
            .distant_jumps
            .iter_mut()
            .find(|(from, _)| *from == branch)
        {
            distant.1 = target;
        } else if let Ok(offset) = i16::try_from(target as i64 - branch as i64) {
            self.bytes[branch + 1..branch + 3].copy_from_slice(&offset.to_be_bytes());
        } else {
            self.bytes[branch + 1..branch + 3].fill(0);
            self.distant_jumps.push((branch, target));
        }
    }

    /// Lands `jumps` with a value of type `ty` on the stack, removing a final `goto` to here.
    pub(crate) fn land_values(
        &mut self,
        mut jumps: Vec<usize>,
        locals: Vec<super::Type>,
        ty: &super::Type,
    ) -> Result<()> {
        jumps.retain(|&jump| jump != super::NO_JUMP);
        if let Some(last) = jumps.iter().position(|&j| j + 3 == self.position())
            && self.elide_goto(jumps[last])
        {
            jumps.remove(last);
        }
        self.depth = 0;
        if !jumps.is_empty() {
            self.mark(locals.clone());
            self.frame(locals).stack = Some(super::Held::Value(super::frame_type(ty)));
            let target = self.position();
            for jump in jumps {
                self.patch_jump(jump, target)?;
            }
        }
        self.depth = ty.width();
        self.max_stack = self.max_stack.max(self.depth);
        self.read = None;
        Ok(())
    }
}

/// `origin` is the position of `bytes` in the method, which switch padding depends on.
pub(super) fn instruction_length(bytes: &[u8], pc: usize, origin: usize) -> usize {
    match bytes[pc] {
        0xaa => {
            let base = pc + 1 + switch_padding(origin + pc);
            let (low, high) = (word(bytes, base + 4), word(bytes, base + 8));
            base - pc + 12 + 4 * (high - low + 1) as usize
        }
        0xab => {
            let base = pc + 1 + switch_padding(origin + pc);
            base - pc + 8 + 8 * word(bytes, base + 4) as usize
        }
        0x10 | 0x12 | 0x15..=0x19 | 0x36..=0x3a | 0xa9 | 0xbc => 2,
        0x11
        | 0x13
        | 0x14
        | 0x84
        | 0x99..=0xa8
        | 0xb2..=0xb8
        | 0xbb
        | 0xbd
        | 0xc0
        | 0xc1
        | 0xc6
        | 0xc7 => 3,
        0xc5 => 4,
        0xb9 | 0xba | 0xc8 | 0xc9 => 5,
        0xc4 if bytes[pc + 1] == 0x84 => 6,
        0xc4 => 4,
        _ => 1,
    }
}

impl Code {
    pub(super) fn remap_members(&mut self, order: &super::MemberOrder) {
        let mut pc = 0;
        while pc < self.bytes.len() {
            if matches!(self.bytes[pc], 0xb2..=0xb9) {
                let bytes = &mut self.bytes[pc + 1..pc + 3];
                let old = u16::from_be_bytes([bytes[0], bytes[1]]);
                bytes.copy_from_slice(&order.index(old).to_be_bytes());
            }
            pc += instruction_length(&self.bytes, pc, 0);
        }
    }

    /// Removes straight-line code in `start..end` and relocates branches, switches, tables and
    /// frames. Removing the constructor's `this$N` store retains any null check as `aload_1; dup;
    /// requireNonNull; pop; pop`, as in javac.
    pub(crate) fn remove_outer_this_store(&mut self, null_check: bool) -> Result<()> {
        if self.outer_this_store.is_none() {
            return Ok(());
        }
        self.compact()?;
        let Some(super::OuterStore {
            start,
            end,
            stack,
            other_return,
            ..
        }) = self.outer_this_store.take()
        else {
            return Ok(());
        };
        if let Some(line) = other_return {
            self.debug.set_last_line(self.bytes.len() - 1, line);
        }
        if null_check {
            self.max_stack = self.max_stack.max(stack - 1);
            self.rewrite(&[(start, start + 1, &[]), (end - 3, end, &[0x57])])
        } else {
            self.rewrite(&[(start, end, &[])])
        }
    }

    /// Replaces whole instructions in `start..end` with branch-free `with` and relocates the rest.
    /// The edits are in order.
    pub(super) fn rewrite(&mut self, edits: &[(usize, usize, &[u8])]) -> Result<()> {
        self.rewrite_with(edits, &[])
    }

    /// Replaces the keys of the switches at given positions, in pairs of the old and the new key.
    pub(super) fn change_switch_keys(&mut self, switches: &[(usize, Vec<(i32, i32)>)]) -> Result<()> {
        let mut switches: Vec<_> = switches
            .iter()
            .map(|(pc, keys)| (*pc, rekeyed_switch(&self.bytes, *pc, keys)))
            .collect();
        switches.sort_by_key(|(pc, _)| *pc);
        self.rewrite_with(&[], &switches)
    }

    /// `switches` replaces switches by position, with offsets in the old code.
    fn rewrite_with(
        &mut self,
        edits: &[(usize, usize, &[u8])],
        switches: &[(usize, Vec<u8>)],
    ) -> Result<()> {
        let switch = |pc: usize| {
            let at = switches.binary_search_by_key(&pc, |(at, _)| *at).ok()?;
            Some(&switches[at].1)
        };
        let edit = |pc: usize| {
            let next = edits.partition_point(|(start, ..)| *start <= pc);
            edits[..next].last().filter(|(_, end, _)| pc < *end)
        };
        let len = self.bytes.len();
        let mut ops = vec![];
        let mut pc = 0;
        while pc < len {
            let size = instruction_length(&self.bytes, pc, 0);
            ops.push((pc, size));
            pc += size;
        }
        let mut offsets = vec![0; len + 1];
        let mut next = 0;
        for &(pc, size) in &ops {
            offsets[pc..pc + size].fill(next);
            next += match (edit(pc), self.bytes[pc]) {
                (Some((start, _, with)), _) => {
                    if pc == *start {
                        with.len()
                    } else {
                        0
                    }
                }
                (None, 0xaa | 0xab) => {
                    let size = switch(pc).map_or(size, Vec::len);
                    size - switch_padding(pc) + switch_padding(next)
                }
                (None, _) => size,
            };
        }
        offsets[len] = next;
        let bytes = &self.bytes;
        let mut out = Vec::with_capacity(next);
        for &(pc, size) in &ops {
            if let Some((start, _, with)) = edit(pc) {
                if pc == *start {
                    out.extend(*with);
                }
                continue;
            }
            let at = out.len();
            let target =
                |delta: i32| offsets[pc.wrapping_add_signed(delta as isize)] as i64 - at as i64;
            match bytes[pc] {
                op @ (0x99..=0xa8 | 0xc6 | 0xc7) => {
                    let delta = i16::from_be_bytes([bytes[pc + 1], bytes[pc + 2]]);
                    let moved = i16::try_from(target(delta.into()))
                        .map_err(|_| "branch exceeds signed 16-bit offset")?;
                    out.push(op);
                    out.extend(moved.to_be_bytes());
                }
                op @ (0xc8 | 0xc9) => {
                    out.push(op);
                    out.extend((target(word(bytes, pc + 1)) as i32).to_be_bytes());
                }
                0xaa | 0xab => {
                    let instruction = switch(pc).map_or(&bytes[pc..pc + size], Vec::as_slice);
                    relocate_switch(instruction, pc, &offsets, &mut out);
                }
                _ => out.extend(&bytes[pc..pc + size]),
            }
        }
        for h in &mut self.handlers {
            h.start = offsets[h.start];
            h.end = offsets[h.end];
            h.entry = offsets[h.entry];
        }
        self.frames = std::mem::take(&mut self.frames)
            .into_iter()
            .map(|(pc, mut frame)| {
                frame.relocate(|at| offsets[at]);
                (offsets[pc], frame)
            })
            .collect();
        self.initialized_this_at = offsets[self.initialized_this_at];
        if let Some(store) = &mut self.outer_this_store {
            store.start = offsets[store.start];
            store.end = offsets[store.end];
        }
        for (pc, _) in &mut self.class_references {
            *pc = offsets[*pc];
        }
        for (pc, _) in &mut self.enum_switches {
            *pc = offsets[*pc];
        }
        let ranges = LocalRanges::default();
        self.debug.relocate(&offsets, &ranges);
        let live = vec![true; len + 1];
        let handlers: Vec<_> = (0..self.handlers.len() as u16).map(Some).collect();
        for group in &mut self.type_annotations {
            group.retain_mut(|a| relocate_annotation(&mut a.bytes, &offsets, &live, &handlers, &ranges));
        }
        self.bytes = out;
        Ok(())
    }
}

// A blank local may already have several live ranges when a constructor
// is rewritten after compaction. Switch padding can also change a length
// without moving the start, so relocate both endpoints of every range.
fn map_local_ranges(a: &mut [u8], map: impl Fn(usize) -> usize) -> bool {
    let count = usize::from(u16::from_be_bytes([a[1], a[2]]));
    let mut live = false;
    for entry in a[3..3 + count * 6].chunks_exact_mut(6) {
        let start = usize::from(u16::from_be_bytes([entry[0], entry[1]]));
        let length = usize::from(u16::from_be_bytes([entry[2], entry[3]]));
        let end = map(start + length);
        let start = map(start);
        entry[..2].copy_from_slice(&(start as u16).to_be_bytes());
        entry[2..4].copy_from_slice(&((end - start) as u16).to_be_bytes());
        live |= start < end;
    }
    live
}

fn relocate_annotation(
    a: &mut Vec<u8>,
    offsets: &[usize],
    live: &[bool],
    handlers: &[Option<u16>],
    ranges: &LocalRanges,
) -> bool {
    let word = |i| usize::from(u16::from_be_bytes([a[i], a[i + 1]]));
    match a[0] {
        0x40 | 0x41 => {
            let start = word(3);
            let end = start + word(5);
            let slot = word(7);
            if word(1) == 1 && let Some(spans) = ranges.get(&(start, end, slot)) {
                if spans.is_empty() {
                    return false;
                }
                let mut table = (spans.len() as u16).to_be_bytes().to_vec();
                for &(from, to) in spans {
                    for n in [from, to - from, slot] {
                        table.extend((n as u16).to_be_bytes());
                    }
                }
                a.splice(1..9, table);
                return true;
            }
            map_local_ranges(a, |pc| offsets[pc])
        }
        0x42 => {
            let Some(i) = handlers[word(1)] else {
                return false;
            };
            a[1..3].copy_from_slice(&i.to_be_bytes());
            true
        }
        _ => {
            let pc = word(1);
            a[1..3].copy_from_slice(&(offsets[pc] as u16).to_be_bytes());
            live[pc]
        }
    }
}

impl BlankLocals {
    fn shift(&mut self, map: &impl Fn(usize) -> usize) {
        for range in &mut self.removed {
            *range = map(range.start)..map(range.end);
        }
        for ((start, end, _), _) in &mut self.scopes {
            *start = map(*start);
            *end = map(*end);
        }
        for (pc, _) in &mut self.stores {
            *pc = map(*pc);
        }
        for (pc, _) in &mut self.entries {
            *pc = map(*pc);
        }
        for pc in &mut self.jumps {
            *pc = map(*pc);
        }
    }
}

impl Code {
    /// Re-pads this buffer's switches for a start at `origin` instead of `self.origin`. Only the
    /// first switch's padding changes; later code keeps its alignment. Returns `false` if the
    /// bytes cannot be parsed.
    pub(super) fn realign(&mut self, origin: usize) -> bool {
        let padding = |pc: usize, origin: usize| switch_padding(origin + pc);
        let length = |bytes: &[u8], pc: usize, origin: usize| match bytes[pc] {
            0xa8 | 0xa9 | 0xc9..=0xff => 0,
            _ => instruction_length(bytes, pc, origin),
        };
        let mut ops = vec![];
        let mut pc = 0;
        while pc < self.bytes.len() {
            let len = length(&self.bytes, pc, self.origin);
            if len == 0 {
                return false;
            }
            ops.push(pc);
            pc += len;
        }
        let Some(&first) = ops
            .iter()
            .find(|&&pc| matches!(self.bytes[pc], 0xaa | 0xab))
        else {
            self.origin = origin;
            return true;
        };
        let (old, new) = (padding(first, self.origin), padding(first, origin));
        let delta = new as isize - old as isize;
        let map = |at: usize| {
            if at > first {
                at.wrapping_add_signed(delta)
            } else {
                at
            }
        };
        let mut bytes = Vec::with_capacity(self.bytes.len() + 3);
        for &pc in &ops {
            let op = self.bytes[pc];
            let at = bytes.len();
            let end = pc + length(&self.bytes, pc, self.origin);
            match op {
                0x99..=0xa7 | 0xc6 | 0xc7 => {
                    let target = destination(&self.bytes, pc);
                    let offset = i16::try_from(map(target) as isize - at as isize);
                    let offset = offset.unwrap_or_else(|_| {
                        self.distant_jumps.push((pc, target));
                        0
                    });
                    bytes.push(op);
                    bytes.extend(offset.to_be_bytes());
                }
                0xc8 => {
                    let target = pc.wrapping_add_signed(word(&self.bytes, pc + 1) as isize);
                    bytes.push(op);
                    bytes.extend(((map(target) as isize - at as isize) as i32).to_be_bytes());
                }
                0xaa | 0xab => {
                    let base = pc + 1 + padding(pc, self.origin);
                    bytes.push(op);
                    bytes.resize(bytes.len() + padding(at, origin), 0);
                    let stride = if op == 0xaa { 4 } else { 8 };
                    let mut start = base;
                    for entry in std::iter::once(base).chain((base + 12..end).step_by(stride)) {
                        bytes.extend_from_slice(&self.bytes[start..entry]);
                        let target = pc.wrapping_add_signed(word(&self.bytes, entry) as isize);
                        bytes.extend(((map(target) as isize - at as isize) as i32).to_be_bytes());
                        start = entry + 4;
                    }
                    bytes.extend_from_slice(&self.bytes[start..end]);
                }
                _ => bytes.extend_from_slice(&self.bytes[pc..end]),
            }
        }
        self.bytes = bytes;
        self.origin = origin;
        self.debug.shift(&map);
        self.blanks.shift(&map);
        for (start, jump, _) in &mut self.folded {
            *start = map(*start);
            *jump = map(*jump);
        }
        for (pc, _) in &mut self.helper_uses {
            *pc = map(*pc);
        }
        for (pc, _) in &mut self.class_references {
            *pc = map(*pc);
        }
        for pc in self
            .fixed
            .iter_mut()
            .chain(&mut self.resolved)
            .chain(&mut self.dead_jumps)
            .chain(&mut self.landing.1)
            .chain(&mut self.previous_landing.1)
        {
            *pc = map(*pc);
        }
        self.landing.0 = map(self.landing.0);
        for (_, start) in &mut self.hoisted {
            *start = map(*start);
        }
        self.previous_landing.0 = map(self.previous_landing.0);
        for (from, to) in &mut self.distant_jumps {
            *from = map(*from);
            *to = map(*to);
        }
        for entry in self.type_annotations.iter_mut().flatten() {
            let annotation = &mut entry.bytes;
            if let 0x40 | 0x41 = annotation[0] {
                map_local_ranges(annotation, map);
            } else if let 0x43..=0x4b = annotation[0] {
                let pc = u16::from_be_bytes([annotation[1], annotation[2]]);
                let pc = map(usize::from(pc)) as u16;
                annotation[1..3].copy_from_slice(&pc.to_be_bytes());
            }
        }
        for handler in &mut self.handlers {
            handler.start = map(handler.start);
            handler.end = map(handler.end);
            handler.entry = map(handler.entry);
        }
        for frames in [&mut self.frames, &mut self.wide_frames] {
            *frames = std::mem::take(frames)
                .into_iter()
                .map(|(pc, mut frame)| {
                    frame.relocate(map);
                    (map(pc), frame)
                })
                .collect();
        }
        self.wide_stores = std::mem::take(&mut self.wide_stores)
            .into_iter()
            .map(|(pc, ty)| (map(pc), ty))
            .collect();
        if let Some(ranges) = &mut self.record_accessors {
            for (start, end) in ranges {
                *start = map(*start);
                *end = map(*end);
            }
        }
        if let Some(store) = &mut self.outer_this_store {
            store.start = map(store.start);
            store.end = map(store.end);
        }
        if let Some((pc, _)) = &mut self.constant_push {
            *pc = map(*pc);
        }
        if let Some((pc, _)) = &mut self.last_op {
            *pc = map(*pc);
        }
        self.initialized_this_at = map(self.initialized_this_at);
        true
    }
}
