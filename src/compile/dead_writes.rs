//! javac's `AssignAnalyzer` makes every variable unassigned where the code dies, but a `try` it
//! leaves abruptly keeps its writes assigned if the finalizer completes. The `for` updates and
//! the `do` condition after an abrupt body do the same. The next join takes over these writes.

use super::hoisting::{Child, visit_children};
use super::*;
use crate::syntax::Stmt;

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
        let result = self.ungenerated(f);
        self.dead_code = dead_code;
        result
    }

    /// javac's `AliveAnalyzer` reports the first initializer or field of a class body in a
    /// condition or update that is never reached. The cases of a `switch` make it reachable.
    pub(super) fn unreached_class_bodies<'e>(
        &mut self,
        exprs: impl IntoIterator<Item = &'e Expr>,
    ) -> Result<()> {
        let mut offsets = vec![];
        let _ = exprs.into_iter().all(|expr| dead_members(self.classes, expr, &mut offsets));
        for offset in offsets {
            self.unreachable_statement(Some(offset))?;
        }
        Ok(())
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

pub(super) fn update_operands(updates: &[Statement]) -> Vec<&Expr> {
    let mut exprs = vec![];
    for update in updates {
        match &update.kind {
            Stmt::Eval(expr) => exprs.push(expr),
            Stmt::Assign(target, value) => exprs.extend([target, &value.expr]),
            _ => {}
        }
    }
    exprs
}

/// Returns whether the code after `expr` is still dead.
fn dead_members(classes: &Classes, expr: &Expr, offsets: &mut Vec<usize>) -> bool {
    let mut dead = true;
    visit_children(expr, |child| {
        dead = dead
            && match child {
                Child::E(e) => dead_members(classes, e, offsets),
                Child::A(a) => a.values.iter().all(|e| dead_members(classes, e, offsets)),
                Child::S(switch) => {
                    dead_members(classes, &switch.selector, offsets);
                    false
                }
                Child::P(_) => true,
            };
    });
    let body = match expr {
        Expr::Anonymous(name, _) => Some(name),
        Expr::MemberNew(_, new) => new.anonymous.as_ref(),
        _ => None,
    };
    if dead && let Some(Ok(Some(class))) = body.map(|name| classes.find(name)) {
        let of_kind = |kind: u16| {
            let fields = class.fields.iter().filter(move |f| f.flags & STATIC == kind);
            fields.filter(|f| !f.hidden_synthetic()).filter_map(|f| f.offset).min()
        };
        let blocks = class.initializer_blocks.iter().map(|b| b.offset);
        offsets.extend(of_kind(STATIC).or(of_kind(0).into_iter().chain(blocks).min()));
    }
    dead
}
