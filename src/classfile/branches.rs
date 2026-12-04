use super::{Code, MAX_CODE, Result};
use std::collections::{HashMap, HashSet};

type Scope = (usize, usize, usize);
pub(super) type LocalRanges = HashMap<Scope, Vec<(usize, usize)>>;

#[derive(Default)]
pub(super) struct BlankLocals {
    pub(super) scopes: Vec<Scope>,
    stores: Vec<(usize, usize)>,
}

impl BlankLocals {
    pub(super) fn append(&mut self, other: Self, base: usize) {
        self.scopes.extend(
            other
                .scopes
                .into_iter()
                .map(|(s, e, slot)| (base + s, base + e, slot)),
        );
        self.stores
            .extend(other.stores.into_iter().map(|(pc, slot)| (base + pc, slot)));
    }
}

#[derive(Clone, Copy)]
struct Instruction {
    pc: usize,
    end: usize,
    op: u8,
    target: Option<usize>,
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
            0xaa | 0xab => instruction_length(bytes, pc),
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
        });
        pc = end;
    }
    Some(result)
}

fn switch_entries(bytes: &[u8], pc: usize, end: usize) -> impl Iterator<Item = usize> {
    let base = pc + 1 + switch_padding(pc);
    let (first, stride) = if bytes[pc] == 0xaa {
        (base + 12, 4)
    } else {
        (base + 12, 8)
    };
    std::iter::once(base).chain((first..end).step_by(stride))
}

impl Instruction {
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

fn trace(
    bytes: &[u8],
    roots: impl IntoIterator<Item = usize>,
    ops: &[Instruction],
    index: &[usize],
    handlers: &[super::Handler],
    stop: impl Fn(usize) -> bool,
) -> (Vec<bool>, Vec<bool>) {
    let mut live = vec![false; index.len()];
    let mut work: Vec<_> = roots.into_iter().collect();
    let mut active = vec![false; handlers.len()];
    loop {
        while let Some(pc) = work.pop() {
            if pc == index.len() - 1 || std::mem::replace(&mut live[pc], true) {
                continue;
            }
            if !stop(pc) {
                work.extend(ops[index[pc]].successors(bytes));
            }
        }
        for (h, seen) in handlers.iter().zip(&mut active) {
            if !*seen
                && ops[index[h.start]..index[h.end]]
                    .iter()
                    .any(|op| live[op.pc] && !matches!(op.op, 0xa7 | 0xc8))
            {
                *seen = true;
                if !live[h.entry] {
                    work.push(h.entry);
                }
            }
        }
        if work.is_empty() {
            return (live, active);
        }
    }
}

impl BlankLocals {
    fn ranges(
        &self,
        bytes: &[u8],
        ops: &[Instruction],
        index: &[usize],
        handlers: &[super::Handler],
        reachable: &[bool],
        offsets: &[usize],
    ) -> LocalRanges {
        let mut result = HashMap::new();
        for &(start, end, slot) in &self.scopes {
            let range = start..end;
            let stores: HashSet<_> = self
                .stores
                .iter()
                .filter(|&&(pc, s)| s == slot && reachable[pc] && range.contains(&pc))
                .map(|&(pc, _)| pc)
                .collect();
            let spans: &mut Vec<(usize, usize)> = result.entry((start, end, slot)).or_default();
            if stores.is_empty() {
                continue;
            }
            // A local is visible only where every incoming path has assigned it.
            let roots = ops
                .iter()
                .map(|op| op.pc)
                .filter(|&pc| reachable[pc] && (pc == 0 || !range.contains(&pc)));
            let (unassigned, _) = trace(bytes, roots, ops, index, handlers, |pc| {
                stores.contains(&pc)
            });
            for op in &ops[index[start]..index[end]] {
                let (from, to) = (offsets[op.pc], offsets[op.end]);
                if from == to || unassigned[op.pc] {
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
    pub fn blank_scope(&mut self, start: usize, slot: usize) {
        self.blanks.scopes.push((start, self.position(), slot));
    }

    pub fn blank_store(&mut self, slot: usize) {
        self.blanks.stores.push((self.position(), slot));
    }

    pub fn fold_condition(&mut self, start: usize, jump: usize, taken: bool) {
        self.folded.push((start, jump, taken));
    }

    /// Gir `false` uten å endre koden når metoden er for stor selv etter komprimering.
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
        }

        if self.labeled_goto {
            // Folded branches can land on fallthrough instructions without a verifier frame.
            let mut threaded = false;
            for i in 0..ops.len() {
                let Some(target) = ops[i].target.filter(|&target| target < len) else {
                    continue;
                };
                let next = ops[index[target]];
                if next.op == 0xa7
                    && let Some(to) = next.target
                    && to != target
                    && self.frames.contains_key(&to)
                    && i16::try_from(to as isize - ops[i].pc as isize).is_ok()
                {
                    ops[i].target = Some(to);
                    threaded = true;
                }
            }
            if !threaded && self.folded.is_empty() && self.blanks.scopes.is_empty() {
                return Ok(len <= MAX_CODE);
            }
        }
        let (reachable, active_handlers) =
            trace(&self.bytes, [0], &ops, &index, &self.handlers, |_| false);
        let mut live = reachable.clone();

        // Offsets from the end let us drop jumps over dead code in one reverse pass.
        let mut offsets = vec![0; len + 1];
        let mut size = 0;
        for op in ops.iter().rev() {
            if live[op.pc] {
                if op.op == 0xa7 && op.target.is_some_and(|t| t > op.pc && offsets[t] == size) {
                    live[op.pc] = false;
                } else {
                    size += if op.target.is_some() && op.op != 0xc8 {
                        3
                    } else {
                        op.end - op.pc
                    };
                }
            }
            offsets[op.pc] = size;
        }
        if ops.iter().any(|op| matches!(op.op, 0xaa | 0xab)) {
            size = 0;
            for op in &ops {
                offsets[op.pc] = size;
                if live[op.pc] {
                    size += match op.op {
                        0xaa | 0xab => {
                            op.end - op.pc - switch_padding(op.pc) + switch_padding(size)
                        }
                        _ if op.target.is_some() && op.op != 0xc8 => 3,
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
            return Ok(false);
        }
        let mut bytes = Vec::with_capacity(size);
        for op in ops.iter().filter(|op| live[op.pc]) {
            if let Some(target) = op.target {
                let delta = offsets[target] as isize - bytes.len() as isize;
                bytes.push(op.op);
                if op.op == 0xc8 {
                    bytes.extend((delta as i32).to_be_bytes());
                } else {
                    let offset =
                        i16::try_from(delta).map_err(|_| "branch exceeds signed 16-bit offset")?;
                    bytes.extend(offset.to_be_bytes());
                }
            } else if matches!(op.op, 0xaa | 0xab) {
                relocate_switch(&self.bytes, op.pc, op.end, &offsets, &mut bytes);
            } else {
                bytes.extend(&self.bytes[op.pc..op.end]);
            }
        }
        let ranges = self.blanks.ranges(
            &self.bytes,
            &ops,
            &index,
            &self.handlers,
            &reachable,
            &offsets,
        );
        let mut handler_indices = vec![];
        let mut next_handler = 0u16;
        self.handlers.retain_mut(|h| {
            h.start = offsets[h.start];
            h.end = offsets[h.end];
            h.entry = offsets[h.entry];
            let keep = active_handlers[handler_indices.len()] && h.start < h.end;
            handler_indices.push(keep.then_some(next_handler));
            next_handler += u16::from(keep);
            keep
        });
        // Preserve frames at eliminated jumps that still serve as incoming branch targets.
        let targets: std::collections::HashSet<_> = ops
            .iter()
            .filter(|op| live[op.pc])
            .flat_map(|op| {
                op.target.into_iter().chain(
                    matches!(op.op, 0xaa | 0xab)
                        .then(|| switch_entries(&self.bytes, op.pc, op.end))
                        .into_iter()
                        .flatten()
                        .map(|at| op.pc.wrapping_add_signed(word(&self.bytes, at) as isize)),
                )
            })
            .map(|t| offsets[t])
            .chain(self.handlers.iter().map(|h| h.entry))
            .collect();
        let mut frames = std::collections::BTreeMap::new();
        for (pc, mut frame) in std::mem::take(&mut self.frames) {
            let new_pc = offsets[pc];
            if reachable[pc] && targets.contains(&new_pc) {
                for alloc in frame
                    .uninitialized
                    .iter_mut()
                    .filter_map(|(_, at)| at.as_mut())
                {
                    *alloc = offsets[*alloc];
                }
                frames.insert(new_pc, frame);
            }
        }
        self.frames = frames;
        self.distant_jumps.clear();
        self.initialized_this_at = offsets[self.initialized_this_at];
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
        for &(start, _, _) in &self.folded {
            live[start] = false;
        }
        for group in &mut self.type_annotations {
            group
                .retain_mut(|a| relocate_annotation(a, &offsets, &live, &handler_indices, &ranges));
        }
        self.bytes = bytes;
        Ok(true)
    }
}

fn word(bytes: &[u8], at: usize) -> i32 {
    i32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

fn switch_padding(pc: usize) -> usize {
    (4 - (pc + 1) % 4) % 4
}

fn relocate_switch(bytes: &[u8], pc: usize, end: usize, offsets: &[usize], out: &mut Vec<u8>) {
    let next = out.len();
    out.push(bytes[pc]);
    out.resize(out.len() + switch_padding(next), 0);
    let mut start = pc + 1 + switch_padding(pc);
    for at in switch_entries(bytes, pc, end) {
        out.extend_from_slice(&bytes[start..at]);
        let target = pc.wrapping_add_signed(word(bytes, at) as isize);
        out.extend(((offsets[target] as i64 - next as i64) as i32).to_be_bytes());
        start = at + 4;
    }
    out.extend_from_slice(&bytes[start..end]);
}

#[derive(Clone, Copy)]
pub(crate) struct SwitchEdge {
    switch: usize,
    offset: usize,
}

impl Code {
    pub(crate) fn integer_switch(&mut self, keys: &mut [(i32, usize)]) -> Vec<(usize, SwitchEdge)> {
        keys.sort_unstable_by_key(|(key, _)| *key);
        let low = keys[0].0;
        let high = keys.last().unwrap().0;
        let width = (i64::from(high) - i64::from(low) + 1) as usize;
        let table = 4 + width + 3 * 3 <= 3 + 2 * keys.len() + 3 * keys.len();
        let switch = self.position();
        self.op(if table { 0xaa } else { 0xab }, -1);
        self.bytes
            .resize(self.bytes.len() + switch_padding(switch), 0);
        let base = self.bytes.len();
        let end = base
            + if table {
                12 + width * 4
            } else {
                8 + keys.len() * 8
            };
        let fallback = ((end - switch) as i32).to_be_bytes();
        self.bytes.extend(fallback);
        if table {
            self.bytes.extend(low.to_be_bytes());
            self.bytes.extend(high.to_be_bytes());
        } else {
            self.bytes.extend((keys.len() as i32).to_be_bytes());
        }
        let mut edges = Vec::with_capacity(keys.len());
        for &(key, group) in keys.iter() {
            if table {
                let offset = base + 12 + (key - low) as usize * 4;
                while self.bytes.len() < offset {
                    self.bytes.extend(fallback);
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
            self.bytes.extend(fallback);
        }
        edges
    }

    pub(crate) fn land_switch(&mut self, edges: &[SwitchEdge], locals: Vec<super::Type>) {
        let target = self.mark(locals);
        for edge in edges {
            let delta = (target - edge.switch) as i32;
            self.bytes[edge.offset..edge.offset + 4].copy_from_slice(&delta.to_be_bytes());
        }
    }
}

fn instruction_length(bytes: &[u8], pc: usize) -> usize {
    match bytes[pc] {
        0xaa => {
            let base = pc + 1 + switch_padding(pc);
            let (low, high) = (word(bytes, base + 4), word(bytes, base + 8));
            base - pc + 12 + 4 * (high - low + 1) as usize
        }
        0xab => {
            let base = pc + 1 + switch_padding(pc);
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
            pc += instruction_length(&self.bytes, pc);
        }
    }

    /// Fjerner rettlinjet kode i `start..end` og flytter hopp, switcher, tabeller og rammer.
    /// Fjerner lagringen av `this$N` i konstruktøren. Med nullsjekk står den igjen som
    /// `aload_1; dup; requireNonNull; pop; pop`, som hos javac.
    pub(crate) fn remove_outer_this_store(&mut self, null_check: bool) -> Result<()> {
        if self.outer_this_store.is_none() {
            return Ok(());
        }
        self.compact()?;
        let Some(super::OuterStore {
            start, end, stack, ..
        }) = self.outer_this_store.take()
        else {
            return Ok(());
        };
        if null_check {
            self.max_stack = self.max_stack.max(stack - 1);
            self.rewrite(&[(start, start + 1, &[]), (end - 3, end, &[0x57])])
        } else {
            self.rewrite(&[(start, end, &[])])
        }
    }

    /// Bytter hele instruksjoner i `start..end` med `with` (uten hopp) og flytter alt annet.
    fn rewrite(&mut self, edits: &[(usize, usize, &[u8])]) -> Result<()> {
        let edit = |pc: usize| {
            edits
                .iter()
                .find(|(start, end, _)| (*start..*end).contains(&pc))
        };
        let len = self.bytes.len();
        let mut ops = vec![];
        let mut pc = 0;
        while pc < len {
            let size = instruction_length(&self.bytes, pc);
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
                (None, 0xaa | 0xab) => size - switch_padding(pc) + switch_padding(next),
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
                0xaa | 0xab => relocate_switch(bytes, pc, pc + size, &offsets, &mut out),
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
                for alloc in frame
                    .uninitialized
                    .iter_mut()
                    .filter_map(|(_, at)| at.as_mut())
                {
                    *alloc = offsets[*alloc];
                }
                (offsets[pc], frame)
            })
            .collect();
        self.initialized_this_at = offsets[self.initialized_this_at];
        let ranges = LocalRanges::new();
        self.debug.relocate(&offsets, &ranges);
        let live = vec![true; len + 1];
        let handlers: Vec<_> = (0..self.handlers.len() as u16).map(Some).collect();
        for group in &mut self.type_annotations {
            group.retain_mut(|a| relocate_annotation(a, &offsets, &live, &handlers, &ranges));
        }
        self.bytes = out;
        Ok(())
    }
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
            if let Some(spans) = ranges.get(&(start, end, slot)) {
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
            let end = offsets[end];
            let start = offsets[start];
            a[3..5].copy_from_slice(&(start as u16).to_be_bytes());
            a[5..7].copy_from_slice(&((end - start) as u16).to_be_bytes());
            start < end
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
