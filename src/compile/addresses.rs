//! javac's `AssignAnalyzer` numbers variables with `nextadr`. `visitForLoop` resets it after the
//! loop, also past the pattern variables its condition introduces after it. The variables
//! declared next get the same addresses, and `newVar` makes the pattern variable unassigned.

use super::hoisting::{Child, visit_children};
use super::*;
use crate::syntax::{LambdaBody, Stmt};
use std::{cell::RefCell, rc::Rc};

/// The pattern variables whose address a later declaration reuses.
#[derive(Clone, Default)]
pub(super) struct ReusedAddresses {
    /// The groups at the address of a declaration, by its name offset.
    declared: HashMap<usize, Vec<usize>>,
    /// The pattern variables of one block at one address.
    groups: Vec<HashSet<String>>,
    /// The groups whose address only local variables and for-each variables reuse.
    plain: Vec<bool>,
    /// The declarations in the initializers of each class, before javac 24.
    initializers: HashMap<String, Vec<usize>>,
}

impl ReusedAddresses {
    pub(super) fn is_empty(&self) -> bool {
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
    plain: HashSet<usize>,
}

/// A `try` with an empty `finally`: the number of yield, break, loop and label targets around it
/// and the variables not definitely assigned before it.
pub(super) struct EmptyFinally {
    targets: [usize; 4],
    unassigned: HashSet<String>,
}

thread_local! {
    static OUTER: RefCell<OuterAddresses> = Default::default();
}

/// The reused addresses where the class now compiled is declared or created.
#[derive(Clone, Default)]
pub(super) struct OuterAddresses {
    reused: Rc<ReusedAddresses>,
    /// Variables whose state in the class is not followed, which count as assigned.
    skipped: Rc<HashSet<String>>,
}

pub(super) struct ClassBodies(OuterAddresses);

impl Drop for ClassBodies {
    fn drop(&mut self) {
        OUTER.replace(std::mem::take(&mut self.0));
    }
}

pub(super) fn outer_addresses() -> OuterAddresses {
    OUTER.with_borrow(Clone::clone)
}

struct Addresses<'c> {
    classes: &'c Classes<'c>,
    next: usize,
    level: u8,
    /// Name offset and address of each variable, in the order javac numbers them.
    declared: Vec<(usize, usize)>,
    /// The name offsets of local variables and for-each variables.
    plain: HashSet<usize>,
    initializers: HashMap<String, Vec<usize>>,
}

impl Addresses<'_> {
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
                self.plain.insert(local.name_offset);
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
                self.plain.insert(local.name_offset);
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
            Stmt::LocalClass(name) => self.class(name, 0),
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
        match expr {
            Expr::Anonymous(name, args) => self.class(name, args.values.len()),
            Expr::MemberNew(_, new) => {
                if let Some(name) = &new.anonymous {
                    self.class(name, new.args.values.len() + 1);
                }
            }
            _ => {}
        }
    }

    /// The members of a class in the block, for an anonymous one created with `args` arguments.
    fn class(&mut self, name: &str, args: usize) {
        let Ok(Some(class)) = self.classes.find(name) else {
            return;
        };
        self.scoped(|s| {
            let first = s.declared.len();
            s.blank_fields(class, STATIC);
            s.blank_fields(class, 0);
            for member in s.classes.local_groups.get(name).into_iter().flatten() {
                if member.member_name.is_some() && member.enclosing.as_deref() == Some(name) {
                    s.class(&member.name, 0);
                }
            }
            if s.level < 24 {
                s.initializers(class);
                let declared = s.declared[first..].iter().map(|(offset, _)| *offset);
                s.initializers.insert(name.to_owned(), declared.collect());
            } else {
                // javac 24 analyzes the initializers in the constructors.
                s.scoped(|s| {
                    let mut constructors = class.methods.iter().filter(|m| m.name == "<init>");
                    let span = constructors.next().and_then(|m| m.source_span.as_deref());
                    s.next += span.map_or(args, |span| span.parameters.len());
                    s.initializers(class);
                });
            }
            for method in class.methods.iter().filter(|m| !m.name.starts_with("<clinit")) {
                let Some(span) = method.source_span.as_deref() else {
                    continue;
                };
                s.scoped(|s| {
                    span.parameters.iter().for_each(|&offset| s.declare(offset));
                    method.body.iter().for_each(|statement| s.statement(&statement.kind));
                });
            }
        });
    }

    fn blank_fields(&mut self, class: &Class, kind: u16) {
        for field in &class.fields {
            if field.flags & (FINAL | STATIC) == FINAL | kind
                && !field.hidden_synthetic()
                && class.field_initializer(field).is_none()
            {
                match field.offset {
                    Some(offset) => self.declare(offset),
                    None => self.next += 1,
                }
            }
        }
    }

    fn initializers(&mut self, class: &Class) {
        let mut blocks = class.initializer_blocks.iter().peekable();
        for (index, field) in class.fields.iter().enumerate() {
            while let Some(block) = blocks.next_if(|b| b.before_field <= index) {
                self.block(&block.body);
            }
            if let Some(value) = field.initializer.as_deref().filter(|_| field.flags & STATIC == 0) {
                self.expr(&value.expr);
            }
        }
        blocks.for_each(|block| self.block(&block.body));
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

/// Stands in `definite` for a captured variable.
fn outer_key(variable: &str) -> String {
    format!("<address:{variable}>")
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
                classes: self.classes,
                next: 0,
                level: self.classes.compiler_level,
                declared: vec![],
                plain: HashSet::default(),
                initializers: HashMap::default(),
            };
            addresses.statements(parts);
            addresses.next = 0;
            addresses.statements(rest);
            let mut numbered = NumberedBlock {
                declared: HashMap::default(),
                at: HashMap::default(),
                groups: HashMap::default(),
                plain: addresses.plain,
            };
            let reused = Rc::make_mut(&mut self.reused_addresses);
            reused.initializers.extend(addresses.initializers);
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
                let later = &numbered.at[&address][index + 1..];
                reused.plain.push(later.iter().all(|offset| numbered.plain.contains(offset)));
                for &offset in later {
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
        self.taken_addresses.extend(self.reused_addresses.groups_at(offset));
    }

    /// The pattern variables at addresses from `nextadr` on, where javac's `inclRange` for dead
    /// code leaves the state as it is.
    pub(super) fn beyond_next_address(&self) -> Vec<String> {
        let reused = &self.reused_addresses;
        let groups = reused.groups.iter().enumerate();
        groups
            .filter(|(group, _)| reused.plain[*group] && !self.taken_addresses.contains(group))
            .flat_map(|(_, names)| names)
            .cloned()
            .collect()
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

    /// Compiles class bodies that can reuse the addresses of variables here.
    pub(super) fn enter_class_bodies(&self, class: &Class) -> ClassBodies {
        let mut addresses = OuterAddresses {
            reused: self.reused_addresses.clone(),
            skipped: self.outer_addresses.skipped.clone(),
        };
        let outer = &self.outer_addresses.reused.groups;
        // From javac 24 the parameters of the constructor have addresses in the initializers.
        let parameters = self.classes.compiler_level >= 24
            && class.anonymous.as_ref().is_some_and(|a| a.first_argument.is_some() || a.qualified);
        let own = parameters.then_some(&self.reused_addresses.groups);
        if !outer.is_empty() || own.is_some_and(|own| !own.is_empty()) {
            let names = outer.iter().chain(own.into_iter().flatten()).flatten();
            Rc::make_mut(&mut addresses.skipped).extend(names.cloned());
        }
        ClassBodies(OUTER.replace(addresses))
    }

    /// Before javac 24 the initializers of `class` can assign variables at the same addresses.
    pub(super) fn leave_class_bodies(&mut self, class: &Class) {
        let declared = self.reused_addresses.initializers.get(&class.name);
        for &offset in declared.into_iter().flatten() {
            for name in self.reused_addresses.names(offset) {
                self.finals.unassigned.remove(name);
            }
        }
        if self.classes.compiler_level < 24 && class.has_instance_initializers() {
            let names = self.outer_addresses.reused.groups.iter().flatten();
            self.finals.definite.extend(names.map(|name| outer_key(name)));
        }
    }

    /// Ends the scope of the pattern variables that loops left in the block.
    pub(super) fn close_numbered_block(&mut self, statements: &[Statement]) {
        // An empty block can lie right after another one in memory.
        if self.numbered_blocks.is_empty() || statements.is_empty() {
            return;
        }
        let block = statements.as_ptr_range().end as usize;
        // Blocks inside this one have ended, so all groups from its first one are its own.
        if let Some(numbered) = self.numbered_blocks.remove(&block)
            && let Some(&first) = numbered.groups.values().min()
        {
            let reused = Rc::make_mut(&mut self.reused_addresses);
            reused.groups.truncate(first);
            reused.plain.truncate(first);
            for offset in numbered.declared.keys() {
                if let Some(groups) = reused.declared.get_mut(offset) {
                    groups.retain(|&group| group < first);
                    if groups.is_empty() {
                        reused.declared.remove(offset);
                    }
                }
            }
            self.shared_addresses.retain(|&(group, _)| group < first);
            self.cleared_addresses.retain(|&group, _| group < first);
            self.taken_addresses.retain(|&group| group < first);
            // A block that failed to compile can be left.
            self.numbered_blocks.retain(|_, b| b.groups.values().all(|&group| group < first));
        }
    }

    /// Takes the captured variables at the address of the parameter or local `name` as assigned
    /// while it is.
    pub(super) fn share_outer_address(&mut self, offset: usize, name: &str) {
        if self.outer_addresses.reused.is_empty() {
            return;
        }
        let own = self.outer_addresses.reused.groups_at(offset);
        self.outer_shared.retain(|(group, local)| local != name && !own.contains(group));
        self.outer_shared.extend(own.iter().map(|&group| (group, name.to_owned())));
        self.share_outer_state(name);
    }

    fn share_outer_state(&mut self, name: &str) {
        let assigned = !self.finals.unassigned.contains(name);
        for (group, _) in self.outer_shared.iter().filter(|(_, local)| local == name) {
            for variable in &self.outer_addresses.reused.groups[*group] {
                let key = outer_key(variable);
                if assigned {
                    self.finals.definite.insert(key);
                } else {
                    self.finals.definite.remove(&key);
                }
            }
        }
    }

    /// Whether a local at the address of the captured `variable` has assigned it.
    pub(super) fn assigned_outer(&self, variable: &str) -> bool {
        if self.outer_addresses.skipped.contains(variable) {
            return true;
        }
        if self.outer_addresses.reused.is_empty() {
            return false;
        }
        // Before javac 24 the methods start with the state after the initializers.
        if self.classes.compiler_level < 24
            && self.initializer_static.is_none()
            && self.class.has_instance_initializers()
        {
            let mut groups = self.outer_addresses.reused.groups.iter();
            return groups.any(|names| names.contains(variable));
        }
        let mut fields = self.class.fields.iter().filter(|field| {
            let groups = field.offset.map_or(&[][..], |at| self.outer_addresses.reused.groups_at(at));
            groups.iter().any(|&group| self.outer_addresses.reused.groups[group].contains(variable))
        });
        match fields.next() {
            Some(field) if field.flags & STATIC != 0 => true,
            Some(field) => self.finals.definite.contains(&field.name),
            None => self.finals.definite.contains(&outer_key(variable)),
        }
    }

    /// Lets the new local `name` share its state with the pattern variables at its address.
    pub(super) fn share_address(&mut self, offset: usize, name: &str) {
        self.share_outer_address(offset, name);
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
        self.share_outer_state(name);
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
