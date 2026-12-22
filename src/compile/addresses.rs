//! javac's `AssignAnalyzer` numbers variables with `nextadr`. `visitForLoop` resets it after the
//! loop, also past the pattern variables its condition introduces after it. The variables
//! declared next get the same addresses, and `newVar` makes the pattern variable unassigned.

use super::hoisting::{Child, visit_children};
use super::*;
use crate::syntax::{LambdaBody, Stmt};
use std::rc::Rc;

/// The pattern variables whose address a later declaration reuses.
#[derive(Clone, Default)]
pub(super) struct ReusedAddresses {
    /// The groups at the address of a declaration, by its name offset.
    declared: HashMap<usize, Vec<usize>>,
    /// The pattern variables of one block at one address.
    groups: Vec<HashSet<String>>,
}

impl ReusedAddresses {
    fn is_empty(&self) -> bool {
        self.groups.is_empty()
    }

    fn groups_at(&self, offset: usize) -> &[usize] {
        self.declared.get(&offset).map_or(&[], |groups| groups)
    }

    pub(super) fn names(&self, offset: usize) -> impl Iterator<Item = &String> {
        self.groups_at(offset).iter().flat_map(|&group| &self.groups[group])
    }
}

/// The addresses in a block from its first loop that leaves pattern variables in scope.
pub(super) struct NumberedBlock {
    /// The address of each declaration and its place among those at the address.
    declared: HashMap<usize, (usize, usize)>,
    at: HashMap<usize, Vec<usize>>,
    groups: HashMap<usize, usize>,
}

/// A `try` with an empty `finally`: the number of yield, break, loop and label targets around it
/// and the variables not definitely assigned before it.
pub(super) struct EmptyFinally {
    targets: [usize; 4],
    unassigned: HashSet<String>,
}

struct Addresses {
    next: usize,
    level: u8,
    /// Name offset and address of each variable, in the order javac numbers them.
    declared: Vec<(usize, usize)>,
}

impl Addresses {
    fn declare(&mut self, offset: usize) {
        self.declared.push((offset, self.next));
        self.next += 1;
    }

    fn scoped(&mut self, f: impl FnOnce(&mut Self)) {
        let next = self.next;
        f(self);
        self.next = next;
    }

    fn block(&mut self, statements: &[Statement]) {
        self.scoped(|s| s.statements(statements));
    }

    fn statements(&mut self, statements: &[Statement]) {
        for statement in statements {
            self.statement(&statement.kind);
        }
    }

    fn statement(&mut self, statement: &Stmt) {
        match statement {
            Stmt::Local(local, init) => {
                self.declare(local.name_offset);
                if let Some(init) = init {
                    self.expr(&init.expr);
                }
            }
            Stmt::Locals(statements) | Stmt::Labeled(_, _, statements) => {
                self.statements(statements)
            }
            // Without a closing brace this only holds a `try` statement.
            Stmt::Block(statements, None) => self.statements(statements),
            Stmt::Block(statements, Some(_)) | Stmt::For(statements) => self.block(statements),
            Stmt::If(condition, yes, no, _) => {
                self.expr(condition);
                self.statements(yes);
                self.statements(no);
            }
            Stmt::Loop(condition, body, updates, _) => {
                if let Some(condition) = condition {
                    self.expr(condition);
                }
                self.statements(body);
                self.statements(updates);
            }
            Stmt::DoWhile(body, condition, _) => {
                self.statements(body);
                self.expr(condition);
            }
            Stmt::ForEach(local, iterable, body, _) => {
                self.declare(local.name_offset);
                self.scoped(|s| {
                    s.expr(&iterable.expr);
                    s.statements(body);
                });
            }
            Stmt::Synchronized(lock, body, _) => {
                self.expr(lock);
                self.block(body);
            }
            Stmt::Try(body, catches, _) => {
                self.protected(body);
                for catch in catches {
                    self.scoped(|s| {
                        s.declare(catch.name_offset);
                        s.block(&catch.body);
                    });
                }
            }
            Stmt::Finally(body, cleanup, _) => {
                self.protected(body);
                self.block(cleanup);
            }
            Stmt::Resource(local, value, body, _) => {
                if let Some(local) = local {
                    self.declare(local.name_offset);
                }
                self.expr(value);
                self.protected(body);
            }
            Stmt::Switch(switch) => self.switch(switch),
            Stmt::Assert(condition, message) => {
                self.expr(condition);
                if let Some(message) = message {
                    self.expr(message);
                }
            }
            Stmt::Assign(target, value) => {
                self.expr(target);
                self.expr(&value.expr);
            }
            Stmt::Yield { value, .. }
            | Stmt::Return {
                value: Some(value), ..
            } => self.expr(&value.expr),
            Stmt::Eval(value) | Stmt::Throw(value) => self.expr(value),
            _ => {}
        }
    }

    /// The block of a `try`, which can hold the rest of the same statement instead.
    fn protected(&mut self, body: &[Statement]) {
        match body {
            [Statement { kind: Stmt::Try(..) | Stmt::Resource(..), offset: None }] => {
                self.statements(body)
            }
            _ => self.block(body),
        }
    }

    fn switch(&mut self, switch: &Switch) {
        self.scoped(|s| {
            s.expr(&switch.selector);
            for group in &switch.groups {
                for label in &group.labels {
                    match label {
                        CaseLabel::Pattern(pattern, _) => s.pattern(pattern),
                        CaseLabel::Value { expr, .. } => s.expr(expr),
                        CaseLabel::Default(_) => {}
                    }
                }
                if let Some((guard, _)) = &group.guard {
                    s.expr(guard);
                }
                match group.block {
                    true => s.block(&group.body),
                    false => s.statements(&group.body),
                }
            }
        });
    }

    fn pattern(&mut self, pattern: &Pattern) {
        match pattern {
            Pattern::Bind(local, _) if local.any_pattern(self.level) => {}
            Pattern::Bind(local, _) => self.declare(local.name_offset),
            Pattern::Record(record) => record.components.iter().for_each(|p| self.pattern(p)),
        }
    }

    fn expr(&mut self, expr: &Expr) {
        if let Expr::Lambda(lambda) = expr {
            return self.scoped(|s| {
                for &offset in &lambda.parameter_offsets {
                    s.declare(offset);
                }
                match &lambda.body {
                    LambdaBody::Value(value) => s.expr(&value.expr),
                    LambdaBody::Block(body) => s.statements(body),
                }
            });
        }
        visit_children(expr, |child| match child {
            Child::E(e) => self.expr(e),
            Child::P(p) => self.pattern(p),
            Child::S(s) => self.switch(s),
            Child::A(a) => a.values.iter().for_each(|e| self.expr(e)),
        });
    }
}

/// A `for` statement, also below labels, whose condition introduces pattern variables after it.
fn binding_loop(statement: &Statement) -> Option<(&[Statement], Vec<&LocalDecl>)> {
    match &statement.kind {
        Stmt::Labeled(_, _, body) => match &body[..] {
            [only] => binding_loop(only),
            _ => None,
        },
        Stmt::For(parts) => {
            let Stmt::Loop(Some(test), ..) = &parts.last()?.kind else {
                return None;
            };
            let introduced = test.bindings(false);
            (!introduced.is_empty()).then_some((parts, introduced))
        }
        _ => None,
    }
}

impl Context<'_, '_> {
    /// Notes which variables declared in `rest` reuse the address of a pattern variable that the
    /// loop `statement` left in scope, at `scope` or later in `locals`.
    pub(super) fn reuse_addresses(
        &mut self,
        statement: &Statement,
        rest: &[Statement],
        scope: usize,
    ) {
        if self.probing_types || self.locals.len() <= scope {
            return;
        }
        let Some((parts, mut introduced)) = binding_loop(statement) else {
            return;
        };
        introduced.retain(|l| self.locals[scope..].iter().any(|(name, _)| *name == l.name));
        if introduced.is_empty() {
            return;
        }
        for local in &introduced {
            self.finals.local_writes.insert(local.name.clone());
        }
        if rest.is_empty() {
            return;
        }
        let block = rest.as_ptr_range().end as usize;
        let known = self.numbered_blocks.get(&block).is_some_and(|numbered| {
            introduced.iter().all(|l| numbered.declared.contains_key(&l.name_offset))
        });
        if !known {
            let mut addresses = Addresses {
                next: 0,
                level: self.classes.compiler_level,
                declared: vec![],
            };
            addresses.statements(parts);
            addresses.next = 0;
            addresses.statements(rest);
            let mut numbered = NumberedBlock {
                declared: HashMap::default(),
                at: HashMap::default(),
                groups: HashMap::default(),
            };
            for (offset, address) in addresses.declared {
                let at = numbered.at.entry(address).or_default();
                numbered.declared.insert(offset, (address, at.len()));
                at.push(offset);
            }
            self.numbered_blocks.insert(block, numbered);
        }
        let numbered = self.numbered_blocks.get_mut(&block).unwrap();
        let reused = Rc::make_mut(&mut self.reused_addresses);
        for local in introduced {
            let Some(&(address, index)) = numbered.declared.get(&local.name_offset) else {
                continue;
            };
            let group = *numbered.groups.entry(address).or_insert_with(|| {
                let group = reused.groups.len();
                reused.groups.push(HashSet::default());
                for &offset in &numbered.at[&address][index + 1..] {
                    reused.declared.entry(offset).or_default().push(group);
                }
                group
            });
            reused.groups[group].insert(local.name.clone());
        }
    }

    /// `newVar` for the variable declared at `offset`, ahead of its initializer.
    pub(super) fn clear_address(&mut self, offset: usize) {
        if self.reused_addresses.is_empty() {
            return;
        }
        for name in self.reused_addresses.names(offset) {
            self.finals.unassigned.insert(name.clone());
            self.finals.local_writes.remove(name);
        }
        for &group in self.reused_addresses.groups_at(offset) {
            self.cleared_addresses.insert(group, self.next_loop);
        }
    }

    /// The variable of a for-each loop is not definitely assigned after it, but `letInit` has
    /// assigned it on the paths out of the body.
    pub(super) fn leave_for_each(&mut self, offset: usize) {
        for name in self.reused_addresses.names(offset) {
            self.finals.unassigned.insert(name.clone());
        }
    }

    /// Leaves out what the loop variable at `offset` wrote, for a loop whose body is never left.
    pub(super) fn before_for_each(&self, offset: usize, state: &mut FinalAssignments) {
        for name in self.reused_addresses.names(offset) {
            state.local_writes.remove(name);
        }
    }

    /// Whether a declaration in the loop `id` reuses the address of `name`.
    pub(super) fn cleared_in_loop(&self, name: &str, id: usize) -> bool {
        let groups = &self.reused_addresses.groups;
        let mut cleared = self.cleared_addresses.iter();
        cleared.any(|(&group, &next)| next > id && groups[group].contains(name))
    }

    /// Lets the new local `name` share its state with the pattern variables at its address.
    pub(super) fn share_address(&mut self, offset: usize, name: &str) {
        if self.reused_addresses.is_empty() {
            return;
        }
        let reused = &self.reused_addresses;
        let own = reused.groups_at(offset);
        self.shared_addresses.retain(|(group, local)| {
            local != name && !own.contains(group) && !reused.groups[*group].contains(name)
        });
        if !own.is_empty() {
            self.shared_addresses.extend(own.iter().map(|&group| (group, name.to_owned())));
            self.share_state(name);
        }
    }

    /// Assigns the variables whose addresses the bindings of a case take.
    pub(super) fn assign_case_addresses(&mut self, labels: &[CaseLabel]) {
        if self.reused_addresses.is_empty() {
            return;
        }
        let mut bindings = vec![];
        for label in labels {
            if let CaseLabel::Pattern(pattern, _) = label {
                pattern.collect_bindings(&mut bindings, true);
            }
        }
        for local in bindings {
            for name in self.reused_addresses.names(local.name_offset) {
                self.finals.unassigned.remove(name);
                self.finals.local_writes.insert(name.clone());
            }
        }
    }

    /// Copies the state of `name` to the variables at the same address.
    pub(super) fn share_state(&mut self, name: &str) {
        if self.shared_addresses.is_empty() {
            return;
        }
        // `local_writes` leaves out a variable initialized where it is declared.
        let unassigned = self.finals.unassigned.contains(name);
        let written = !unassigned || self.finals.local_writes.contains(name);
        for (group, local) in &self.shared_addresses {
            let names = &self.reused_addresses.groups[*group];
            if local != name && !names.contains(name) {
                continue;
            }
            for other in names.iter().chain([local]).filter(|other| *other != name) {
                for (state, holds) in [
                    (&mut self.finals.unassigned, unassigned),
                    (&mut self.finals.local_writes, written),
                ] {
                    if holds {
                        state.insert(other.clone());
                    } else {
                        state.remove(other);
                    }
                }
            }
        }
    }

    pub(super) fn enter_empty_finally(&mut self) {
        self.empty_finallies.push(EmptyFinally {
            targets: [self.yields.len(), self.breaks.len(), self.loops.len(), self.labels.len()],
            unassigned: self.finals.unassigned.clone(),
        });
    }

    /// `visitTry` takes what was assigned before the `try` as assigned after it, although the
    /// block can have made a variable unassigned by reusing its address.
    pub(super) fn leave_empty_finally(&mut self) {
        let before = self.empty_finallies.pop().unwrap().unassigned;
        if !self.reused_addresses.is_empty() {
            self.finals.unassigned.retain(|name| before.contains(name));
        }
    }

    /// The same for a jump out of the block, except a condition yielded from it.
    pub(super) fn exit_empty_finallies(&self, to: BranchTarget, state: &mut FinalAssignments) {
        if self.reused_addresses.is_empty() {
            return;
        }
        let (kind, index) = match to {
            BranchTarget::Yield(i, _) => (0, i),
            BranchTarget::Break(i) => (1, i),
            BranchTarget::Continue(i) => (2, i),
            BranchTarget::Label(i) => (3, i),
        };
        for outer in self.empty_finallies.iter().filter(|f| index < f.targets[kind]) {
            state.unassigned.retain(|name| outer.unassigned.contains(name));
        }
    }

    /// Takes `name` out of the unassigned variables. Returns whether it was one.
    pub(super) fn assume_assigned(&mut self, name: &str) -> bool {
        let unassigned = self.finals.unassigned.remove(name);
        if unassigned && !self.shared_addresses.is_empty() {
            self.share_state(name);
        }
        unassigned
    }
}
