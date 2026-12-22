//! javac's `AssignAnalyzer` makes every variable unassigned where the code dies, but a `try` it
//! leaves abruptly keeps its writes assigned if the finalizer completes. The `for` updates and
//! the `do` condition after an abrupt body do the same. The next join takes over these writes.

use super::*;

#[derive(Default)]
pub(super) struct DeadWrites {
    pub(super) locals: HashSet<String>,
    pub(super) fields: HashSet<String>,
}

impl DeadWrites {
    fn is_empty(&self) -> bool {
        self.locals.is_empty() && self.fields.is_empty()
    }

    pub(super) fn extend(&mut self, other: Self) {
        self.locals.extend(other.locals);
        self.fields.extend(other.fields);
    }
}

impl FinalAssignments {
    pub(super) fn keep_dead_writes(&mut self, writes: &DeadWrites) {
        self.local_writes.extend(writes.locals.iter().cloned());
        self.possible.extend(writes.fields.iter().cloned());
    }
}

impl Context<'_, '_> {
    pub(super) fn take_dead_writes(&mut self) -> DeadWrites {
        std::mem::take(&mut self.dead_writes)
    }

    /// Leaves dead code with the current state.
    pub(super) fn leave_dead_code(&mut self) {
        self.dead_writes.locals.extend(self.finals.local_writes.iter().cloned());
        self.dead_writes.fields.extend(self.finals.possible.iter().cloned());
    }

    /// `uninitsTry.andSet(uninits)` at the end of a nested `try`.
    pub(super) fn protect_writes(&mut self) {
        for outer in &mut self.protected_writes {
            outer.possible.extend(self.finals.possible.iter().cloned());
            outer.local_writes.extend(self.finals.local_writes.iter().cloned());
            outer.keep_dead_writes(&self.dead_writes);
        }
    }

    pub(super) fn join_dead_writes(&mut self) {
        if !self.dead_writes.is_empty() {
            let writes = self.take_dead_writes();
            self.finals.keep_dead_writes(&writes);
        }
    }

    /// The `for` updates or `do` condition after a loop body that cannot complete normally.
    pub(super) fn unreached<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        let dead_code = std::mem::replace(&mut self.dead_code, true);
        self.finals = self.enter_condition_arm(Some(true), false);
        self.join_dead_writes();
        let start = self.code.position();
        let result = self.unemitted(false, |s| {
            let result = f(s);
            s.code.discard_since(start);
            result
        });
        self.dead_code = dead_code;
        result
    }

    /// The back edge of a loop whose body cannot complete normally.
    pub(super) fn check_dead_backedge(
        &mut self,
        before: &HashSet<String>,
        writes: &LoopWrites,
    ) -> Result<()> {
        if self.dead_writes.is_empty() {
            return Ok(());
        }
        let mut state = self.finals.clone();
        state.local_writes.clone_from(before);
        state.possible.clear();
        state.keep_dead_writes(&self.dead_writes);
        let fields: Vec<_> = self.dead_writes.fields.iter().cloned().collect();
        self.repeat_field_exits(&fields, writes);
        let finals = std::mem::replace(&mut self.finals, state);
        let result = self.check_loop_backedge(before, writes);
        self.finals = finals;
        result
    }
}
