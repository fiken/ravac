//! Frames after the negated conditional jumps of wide code. Short code has no frame there, so each
//! is settled to the locals that the verifier knows at that point.

use super::branches::{Instruction, switch_targets};
use super::{Code, Frame, Type};
use std::collections::BTreeMap;

/// A local by slot, with the allocation of an uninitialized one.
type Local = Option<(Type, Option<usize>)>;

fn slots(frame: &Frame) -> Vec<Local> {
    let marks = super::local_marks(frame.locals.len(), &frame.uninitialized);
    let mut slots = Vec::with_capacity(frame.locals.len());
    for (index, ty) in frame.locals.iter().enumerate() {
        if *ty == Type::Void {
            continue;
        }
        let mark = marks.get(index).copied().flatten();
        slots.push(match mark {
            Some((_, None)) => None,
            _ if *ty == Type::Wildcard => None,
            _ => Some((ty.clone(), mark.and_then(|(_, at)| *at))),
        });
        slots.resize(slots.len() + ty.width() as usize - 1, None);
    }
    slots
}

fn set_locals(frame: &mut Frame, slots: Vec<Local>) {
    frame.locals.clear();
    frame.uninitialized.clear();
    let mut slots = slots.into_iter();
    while let Some(local) = slots.next() {
        let (ty, allocation) = local.unwrap_or((Type::Wildcard, None));
        if allocation.is_some() {
            frame.uninitialized.push((frame.locals.len(), allocation));
        }
        if ty.width() == 2 {
            slots.next();
        }
        frame.locals.push(ty);
    }
    while frame.locals.last() == Some(&Type::Wildcard) {
        frame.locals.pop();
    }
}

fn require(need: &mut Vec<bool>, slot: usize) {
    if need.len() <= slot {
        need.resize(slot + 1, false);
    }
    need[slot] = true;
}

impl Code {
    /// The slot that the instruction at `pc` accesses, and whether it is a store.
    fn local_access(&self, pc: usize) -> Option<(usize, bool)> {
        let bytes = &self.bytes[pc..];
        let (op, slot) = match bytes[0] {
            op @ 0x1a..=0x2d => (op, (op - 0x1a) % 4),
            op @ 0x3b..=0x4e => (op, (op - 0x3b) % 4),
            op @ (0x15..=0x19 | 0x36..=0x3a | 0x84) => (op, bytes[1]),
            0xc4 => {
                let slot = u16::from_be_bytes([bytes[2], bytes[3]]);
                return Some((slot.into(), matches!(bytes[1], 0x36..=0x3a)));
            }
            _ => return None,
        };
        Some((slot.into(), matches!(op, 0x36..=0x4e)))
    }

    /// Settles the frames in `wide` against `frames`, both by new offsets: they keep the locals
    /// that are assigned, and get those that later code needs. `live` holds the instructions.
    pub(super) fn settle_wide_frames(
        &self,
        live: &[&Instruction],
        offsets: &[usize],
        frames: &BTreeMap<usize, Frame>,
        wide: &mut BTreeMap<usize, Frame>,
    ) {
        let frame_slots: BTreeMap<_, _> = frames.iter().map(|(&pc, f)| (pc, slots(f))).collect();
        let join = |need: &mut Vec<bool>, pc: usize| {
            for (slot, local) in frame_slots.get(&pc).into_iter().flatten().enumerate() {
                if local.is_some() {
                    require(need, slot);
                }
            }
        };
        let mut needs = BTreeMap::new();
        let mut need = vec![];
        for op in live.iter().rev() {
            let pc = offsets[op.pc];
            if matches!(op.op, 0xa7 | 0xaa..=0xb1 | 0xbf) {
                need.clear();
            }
            if let Some((slot, store)) = self.local_access(op.pc) {
                require(&mut need, slot);
                need[slot] = !store;
            }
            let handlers = self.handlers.iter().filter(|h| h.start <= pc && pc < h.end);
            for target in op
                .target
                .into_iter()
                .chain(switch_targets(&self.bytes, op))
                .map(|target| offsets[target])
                .chain(handlers.map(|h| h.entry))
            {
                join(&mut need, target);
            }
            if frames.contains_key(&pc) {
                need.clear();
                join(&mut need, pc);
            } else if wide.contains_key(&pc) {
                needs.insert(pc, need.clone());
            }
        }
        // Nothing stores a parameter before it is needed or claimed.
        let mut unstored = vec![true; need.len().max(self.parameters)];
        for (slot, unstored) in unstored.iter_mut().enumerate() {
            *unstored = slot < self.parameters || need[slot];
        }
        let mut state: Vec<Local> = vec![];
        for op in live {
            let pc = offsets[op.pc];
            if let Some(known) = frame_slots.get(&pc) {
                state.clone_from(known);
                unstored.clear();
            } else if let Some(frame) = wide.get_mut(&pc) {
                let claimed = slots(frame);
                let need = &needs[&pc];
                state.resize(state.len().max(claimed.len()), None);
                for (slot, local) in state.iter_mut().enumerate() {
                    let claim = claimed.get(slot).cloned().flatten();
                    match (&mut *local, claim) {
                        // A claim without a mark follows the constructor call.
                        (Some((_, allocation)), Some((_, claimed))) => *allocation = claimed,
                        (None, claim) if unstored.get(slot) == Some(&true) => *local = claim,
                        (_, None) if need.get(slot) != Some(&true) => *local = None,
                        _ => {}
                    }
                }
                unstored.clear();
                set_locals(frame, state.clone());
            }
            if let Some((slot, true)) = self.local_access(op.pc) {
                let ty = self.wide_stores.get(&op.pc).cloned().unwrap_or(Type::Int);
                state.resize(state.len().max(slot + 2), None);
                if slot > 0 && state[slot - 1].as_ref().is_some_and(|(ty, _)| ty.width() == 2) {
                    state[slot - 1] = None;
                }
                if ty.width() == 2 {
                    state[slot + 1] = None;
                }
                state[slot] = Some((ty, None));
                if let Some(unstored) = unstored.get_mut(slot) {
                    *unstored = false;
                }
            }
        }
    }
}
