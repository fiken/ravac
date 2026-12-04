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
            0xb9..=0xba => 5,
            0xc4 if bytes.get(pc + 1) == Some(&0x84) => 6,
            0xc4 => 4,
            0xa8..=0xab | 0xc8..=0xff => return None,
            _ => 1,
        };
        let end = pc + len;
        let target = matches!(op, 0x99..=0xa7 | 0xc6..=0xc7).then(|| destination(bytes, pc));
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

impl Instruction {
    fn successors(self) -> impl Iterator<Item = usize> {
        let falls = !matches!(self.op, 0xa7 | 0xac..=0xb1 | 0xbf);
        self.target.into_iter().chain(falls.then_some(self.end))
    }
}

fn trace(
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
                work.extend(ops[index[pc]].successors());
            }
        }
        for (h, seen) in handlers.iter().zip(&mut active) {
            if !*seen
                && ops[index[h.start]..index[h.end]]
                    .iter()
                    .any(|op| live[op.pc] && op.op != 0xa7)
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
            let (unassigned, _) = trace(roots, ops, index, handlers, |pc| stores.contains(&pc));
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
        for (from, to) in self.distant_jumps.drain(..) {
            ops[index[from]].target = Some(to);
        }
        for &(start, jump, taken) in &self.folded {
            let target = ops[index[jump]].target.expect("condition ends in a branch");
            let op = &mut ops[index[start]];
            op.op = 0xa7;
            op.target = Some(if taken { target } else { jump + 3 });
        }

        let (reachable, active_handlers) = trace([0], &ops, &index, &self.handlers, |_| false);
        let mut live = reachable.clone();

        // Offsets from the end let us drop jumps over dead code in one reverse pass.
        let mut offsets = vec![0; len + 1];
        let mut size = 0;
        for op in ops.iter().rev() {
            if live[op.pc] {
                if op.op == 0xa7 && op.target.is_some_and(|t| t > op.pc && offsets[t] == size) {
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
        if size > MAX_CODE {
            return Ok(false);
        }
        for offset in &mut offsets {
            *offset = size - *offset;
        }
        let mut bytes = Vec::with_capacity(size);
        for op in ops.iter().filter(|op| live[op.pc]) {
            if let Some(target) = op.target {
                let delta = i16::try_from(offsets[target] as isize - bytes.len() as isize)
                    .map_err(|_| "branch exceeds signed 16-bit offset")?;
                bytes.push(op.op);
                bytes.extend(delta.to_be_bytes());
            } else {
                bytes.extend(&self.bytes[op.pc..op.end]);
            }
        }
        let ranges = self
            .blanks
            .ranges(&ops, &index, &self.handlers, &reachable, &offsets);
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
            .filter_map(|op| op.target.map(|t| offsets[t]))
            .chain(self.handlers.iter().map(|h| h.entry))
            .collect();
        let mut frames = std::collections::BTreeMap::new();
        for (pc, mut frame) in std::mem::take(&mut self.frames) {
            let new_pc = offsets[pc];
            if reachable[pc] && targets.contains(&new_pc) {
                for (_, alloc) in &mut frame.uninitialized {
                    *alloc = offsets[*alloc];
                }
                frames.insert(new_pc, frame);
            }
        }
        self.frames = frames;
        self.initialized_this_at = offsets[self.initialized_this_at];
        self.debug.relocate(&offsets, &ranges);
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
