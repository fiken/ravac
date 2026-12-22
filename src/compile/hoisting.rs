//! javac's `TransPatterns` hoists pattern bindings to the outermost binding context below the
//! nearest block or lambda: an `if`, loop or `do` statement declares them before the statement in
//! declaration order; a binary, conditional or `instanceof` expression declares them in a `let`
//! around itself, in reverse order. ravac reserves their slots with placeholder locals and makes
//! each binding an alias of its placeholder.

use super::*;

pub(super) const PLACEHOLDER: &str = "<hoist:";
/// Keys of the synthetic binding javac declares for a record pattern.
const RECORD_KEY: usize = 1 << 40;
/// Keys of the synthetic binding of an erased operand of a primitive type test.
const ERASED_KEY: usize = 1 << 41;
const TEMPORARY: usize = usize::MAX;

#[derive(Clone)]
pub(super) struct HoistDecl {
    key: usize,
    ty: Type,
    unnamed: bool,
}

pub(super) fn record_key(record: &RecordPattern) -> usize {
    record.span.start | RECORD_KEY
}

pub(super) fn erased_key(operator: usize) -> usize {
    operator | ERASED_KEY
}

struct Scan<'c, 'a, 'p> {
    ctx: &'c Context<'a, 'p>,
    decls: Vec<HoistDecl>,
    records: bool,
}

impl Scan<'_, '_, '_> {
    fn declare(&mut self, key: usize, ty: Type) {
        self.decls.push(HoistDecl {
            key,
            ty,
            unnamed: false,
        });
    }

    /// javac 22+ parses a lone `_` as an any pattern, which declares nothing.
    fn bind(&mut self, local: &LocalDecl, ty: Option<Type>) {
        let unnamed = local.name == "_";
        if local.any_pattern(self.ctx.classes.compiler_level) {
            return;
        }
        let ty = ty.unwrap_or_else(|| Type::Object("java/lang/Object".into()));
        self.decls.push(HoistDecl {
            key: local.name_offset,
            ty,
            unnamed,
        });
    }

    fn pattern(&mut self, pattern: &Pattern) {
        match pattern {
            Pattern::Bind(local, _) => {
                let ty = local.binding_type().map(|t| t.into_owned());
                self.bind(local, ty);
            }
            Pattern::Record(record) if self.records => {
                self.declare(record_key(record), Type::Object("java/lang/Object".into()));
                self.record_guard(record);
            }
            Pattern::Record(_) => {}
        }
    }

    /// Declarations of javac's unrolled record guard: first-level component tests, then nested
    /// records' guards.
    fn record_guard(&mut self, record: &RecordPattern) {
        let components = record
            .ty
            .declared()
            .and_then(|ty| self.ctx.object(ty.clone()).ok())
            .and_then(|class| {
                class
                    .components
                    .as_ref()
                    .map(|c| c.iter().map(|c| c.ty.erased()).collect::<Vec<_>>())
            });
        for (i, child) in record.components.iter().enumerate() {
            match child {
                Pattern::Record(nested) => {
                    self.declare(record_key(nested), Type::Object("java/lang/Object".into()))
                }
                Pattern::Bind(local, _) => {
                    let ty = local
                        .binding_type()
                        .map(|t| t.into_owned())
                        .or_else(|| components.as_ref()?.get(i).cloned());
                    self.bind(local, ty);
                }
            }
        }
        for child in &record.components {
            if let Pattern::Record(nested) = child {
                self.record_guard(nested);
            }
        }
    }

    fn statements(&mut self, statements: &[Statement]) {
        for statement in statements {
            self.statement(statement);
        }
    }

    fn statement(&mut self, statement: &Statement) {
        match &statement.kind {
            Stmt::If(condition, yes, no, _) => {
                self.expr(condition);
                self.statements(yes);
                self.statements(no);
            }
            Stmt::Loop(condition, body, updates, _) => {
                if let Some(condition) = condition {
                    self.expr(condition);
                }
                self.statements(updates);
                self.statements(body);
            }
            Stmt::DoWhile(body, condition, _) => {
                self.statements(body);
                self.expr(condition);
            }
            Stmt::For(statements) | Stmt::Locals(statements) => self.statements(statements),
            Stmt::Labeled(_, _, body) => self.statements(body),
            Stmt::ForEach(_, value, body, _) => {
                self.expr(&value.expr);
                self.statements(body);
            }
            Stmt::Local(_, Some(value))
            | Stmt::InitStatic(_, value)
            | Stmt::Yield { value, .. }
            | Stmt::Return {
                value: Some(value), ..
            } => self.expr(&value.expr),
            Stmt::Assign(target, value) => {
                self.expr(target);
                self.expr(&value.expr);
            }
            Stmt::Eval(value) | Stmt::Throw(value) => self.expr(value),
            Stmt::Assert(condition, message) => {
                self.expr(condition);
                if let Some(message) = message {
                    self.expr(message);
                }
            }
            Stmt::Synchronized(lock, _, _) => self.expr(lock),
            Stmt::Resource(_, value, _, _) => self.expr(value),
            Stmt::Switch(switch) => self.switch(switch),
            _ => {}
        }
    }

    fn switch(&mut self, switch: &Switch) {
        self.expr(&switch.selector);
        for group in &switch.groups {
            for label in &group.labels {
                match label {
                    CaseLabel::Pattern(pattern, _) => self.pattern(pattern),
                    CaseLabel::Value { expr, .. } => self.expr(expr),
                    CaseLabel::Default(_) => {}
                }
            }
            if let Some((guard, _)) = &group.guard {
                self.expr(guard);
            }
            if !group.block {
                self.statements(&group.body);
            }
        }
    }

    fn args(&mut self, args: &InvocationArgs) {
        for value in &args.values {
            self.expr(value);
        }
    }

    /// javac's `TransPatterns` tests a generic operand that erasure widened against its type
    /// first, binding it to a synthetic variable.
    fn erased_operand(&mut self, value: &Expr, operator: usize) {
        if let Some(ty) = self.ctx.erased_operand(value) {
            self.declare(erased_key(operator), ty);
        }
    }

    fn expr(&mut self, expr: &Expr) {
        match expr {
            Expr::Matches(value, pattern @ Pattern::Bind(local, _), site)
                if local.ty.as_ref().is_some_and(|t| !t.reference()) =>
            {
                self.expr(value);
                self.erased_operand(value, site.operator);
                self.pattern(pattern);
                return;
            }
            Expr::InstanceOf(value, ty, _, site) if !ty.reference() => {
                self.expr(value);
                self.erased_operand(value, site.operator);
                return;
            }
            _ => {}
        }
        visit_children(expr, |child| match child {
            Child::E(e) => self.expr(e),
            Child::P(p) => self.pattern(p),
            Child::S(s) => self.switch(s),
            Child::A(a) => self.args(a),
        });
    }
}

pub(super) enum Child<'e> {
    E(&'e Expr),
    P(&'e Pattern),
    S(&'e Switch),
    A(&'e InvocationArgs),
}

/// Subtrees javac's `TreeTranslator` visits in order, without lambda and class bodies.
pub(super) fn visit_children(expr: &Expr, mut visit: impl FnMut(Child<'_>)) {
    use Child::{A, E, P, S};
    match expr {
        Expr::Switch(switch) => visit(S(switch)),
        Expr::ArrayInit(_, values, ..) => values.iter().map(E).for_each(visit),
        Expr::NewArray(_, dims, _) => dims.iter().map(|d| E(&d.expr)).for_each(visit),
        Expr::Anonymous(_, args) => visit(A(args)),
        Expr::Index(a, b, _)
        | Expr::Compound(a, _, b, _)
        | Expr::And(a, b, _)
        | Expr::Or(a, b, _)
        | Expr::Compare(a, _, b, _)
        | Expr::Binary(a, _, b, _) => {
            visit(E(a));
            visit(E(b));
        }
        Expr::MemberNew(outer, new) => {
            visit(E(outer));
            visit(A(&new.args));
        }
        Expr::MethodReference(receiver, ..) => visit(E(receiver)),
        Expr::Conditional(c, y, n, _) => {
            visit(E(c));
            visit(E(y));
            visit(E(n));
        }
        Expr::InstanceOf(value, ..)
        | Expr::Increment(value, ..)
        | Expr::ReferenceCast(_, value, ..)
        | Expr::Unary(_, value, _)
        | Expr::Misplaced(value, _)
        | Expr::Field(value, ..) => visit(E(value)),
        Expr::Matches(value, pattern, _) => {
            visit(E(value));
            visit(P(pattern));
        }
        Expr::Assign(target, value, _) => {
            visit(E(target));
            visit(E(&value.expr));
        }
        Expr::TemplateLiteral(_, values) => values.iter().map(E).for_each(visit),
        Expr::TemplateProcessor { receiver, .. } => visit(E(receiver)),
        Expr::ConstructorInvocation(receiver, args) => {
            if let ConstructorReceiver::Super(Some(outer)) = receiver {
                visit(E(outer));
            }
            visit(A(args));
        }
        Expr::Erroneous(_, values, _) => values.iter().map(E).for_each(visit),
        Expr::InvalidWrite(a, b, _) => {
            visit(E(a));
            if let Some(b) = b {
                visit(E(b));
            }
        }
        Expr::New(_, args, ..) => visit(A(args)),
        Expr::Call(receiver, _, args, ..) => receiver
            .iter()
            .map(|r| E(&**r))
            .chain(args.iter().map(E))
            .for_each(visit),
        _ => {}
    }
}

fn root_kind(expr: &Expr) -> bool {
    match expr {
        Expr::And(..)
        | Expr::Or(..)
        | Expr::Compare(..)
        | Expr::Binary(..)
        | Expr::Conditional(..)
        | Expr::Matches(..) => true,
        // An erased operand's test becomes a binary expression.
        Expr::InstanceOf(_, ty, ..) => !ty.reference(),
        _ => false,
    }
}

fn root_site(expr: &Expr) -> Option<usize> {
    match expr {
        Expr::Matches(.., site) | Expr::InstanceOf(.., site) => Some(site.operator),
        _ => value_site(expr),
    }
}

impl<'a, 'p> Context<'a, 'p> {
    fn scan(&self) -> Scan<'_, 'a, 'p> {
        Scan {
            ctx: self,
            decls: vec![],
            records: true,
        }
    }

    /// Entries in `locals` that hold no slot of their own.
    pub(super) fn alias_slot(&self, index: usize) -> Option<usize> {
        self.slot_aliases.get(&index).copied()
    }

    pub(super) fn slot_at(&self, index: usize) -> usize {
        if self.slot_aliases.is_empty() && self.virtual_locals.is_empty() {
            return self.locals[..index].iter().map(|(_, ty)| ty.width() as usize).sum();
        }
        if let Some(slot) = self.alias_slot(index) {
            return slot;
        }
        self.slots_before(index)
    }

    /// The first slot after the locals before `index`.
    pub(super) fn slots_before(&self, index: usize) -> usize {
        (0..index)
            .filter(|i| !self.slot_aliases.contains_key(i))
            .map(|i| self.local_width(i))
            .sum()
    }

    pub(super) fn positional_slots(&self) -> usize {
        self.slot_at(self.locals.len())
    }

    /// Whether the alias at `index` is in scope. A binding of an earlier case keeps its entry
    /// but leaves its slot unassigned.
    fn assigns_slot(&self, index: usize) -> bool {
        index < self.locals.len() && !self.locals[index].0.starts_with("<case-slot:")
    }

    /// Local types as recorded in stack map frames: aliases share their placeholder's entry, and
    /// an unassigned placeholder is `top`. A constant local without a slot is `void`.
    pub(super) fn frame_locals(&self) -> Vec<Type> {
        let own = |i: usize, name: &String, ty: &Type| {
            if self.virtual_locals.get(name) == Some(&i) {
                Type::Void
            } else {
                ty.clone()
            }
        };
        if self.slot_aliases.is_empty() && self.hoist_roots.is_empty() {
            return self
                .locals
                .iter()
                .enumerate()
                .map(|(i, (name, ty))| own(i, name, ty))
                .collect();
        }
        // Several bindings can share a slot. Index the latest live one
        // once per frame instead of scanning all aliases per placeholder.
        let mut assigned = HashMap::<usize, usize>::default();
        for (&index, &slot) in &self.slot_aliases {
            if self.assigns_slot(index) {
                let latest = assigned.entry(slot).or_insert(index);
                *latest = (*latest).max(index);
            }
        }
        let mut out = Vec::with_capacity(self.locals.len());
        let mut slot = 0;
        for (i, (name, ty)) in self.locals.iter().enumerate() {
            if self.slot_aliases.contains_key(&i) {
                continue;
            }
            if name.starts_with(PLACEHOLDER) {
                if *ty == Type::Void {
                    continue;
                }
                match assigned.get(&slot) {
                    Some(&index) => out.push(self.locals[index].1.clone()),
                    None => out.extend((0..ty.width()).map(|_| Type::Wildcard)),
                }
            } else {
                out.push(own(i, name, ty));
            }
            slot += self.local_width(i);
        }
        let used = out.iter().rposition(|ty| *ty != Type::Wildcard);
        out.truncate(used.map_or(0, |last| last + 1));
        out
    }

    /// Slot at which frames record the local at `index`, whichever bindings are assigned. A
    /// constant local without a slot has none.
    pub(super) fn frame_slot(&self, index: usize) -> Option<usize> {
        let end = index.min(self.locals.len());
        if index < self.locals.len() && self.local_width(index) == 0 {
            return None;
        }
        Some(self.slot_at(end) + index - end)
    }

    /// Whether the local at `index` only holds a slot: a hoisted binding's or a retired case
    /// local's. Its name tells frames whether the slot is assigned.
    pub(super) fn reserved_slot(&self, index: usize) -> bool {
        let name = &self.locals[index].0;
        name.starts_with(PLACEHOLDER) || name.starts_with("<case-slot:")
    }

    pub(super) fn forget_aliases_from(&mut self, len: usize) {
        if !self.slot_aliases.is_empty() {
            self.slot_aliases.retain(|&i, _| i < len);
        }
    }

    fn hoist_key(&self, key: usize) -> usize {
        self.hoist_aliases.get(&key).copied().unwrap_or(key)
    }

    fn placeholder(&self, key: usize) -> Option<usize> {
        let key = self.hoist_key(key);
        let name = format!("{PLACEHOLDER}{key}>");
        self.locals.iter().rposition(|(n, _)| *n == name)
    }

    /// The slot javac gives the binding with `key`, reserving its context's slots if needed.
    pub(super) fn hoisted_slot(&mut self, key: usize) -> Option<usize> {
        if self.hoist_disabled {
            return None;
        }
        let key = self.hoist_key(key);
        let decls = self.hoist_roots.get(&key)?.clone();
        if let Some(index) = self.placeholder(key) {
            return Some(self.slot_at(index));
        }
        // Index large groups once instead of searching the growing list for
        // each declaration. Unified pattern keys still need the alias lookup.
        let mut names = (decls.len() > 16 && self.hoist_aliases.is_empty()).then(|| {
            self.locals
                .iter()
                .filter(|(name, _)| name.starts_with(PLACEHOLDER))
                .map(|(name, _)| name.clone())
                .collect::<HashSet<_>>()
        });
        let mut next = None;
        for decl in decls.iter() {
            let name = format!("{PLACEHOLDER}{}>", decl.key);
            let present = match &mut names {
                Some(names) => !names.insert(name.clone()),
                None => self.placeholder(decl.key).is_some(),
            };
            if present {
                continue;
            }
            // Synthetic names never shadow slotless constants.
            let alias = self.pending_alias.is_some();
            let slot = self.push_local_at(&name, &decl.ty, next);
            next = (!alias).then_some(slot + decl.ty.width() as usize);
        }
        let index = self.placeholder(key)?;
        Some(self.slot_at(index))
    }

    /// Reserves `width` slots like javac's `newLocal` before the variable's initializer runs.
    pub(super) fn reserve_slots(&mut self, width: usize) -> usize {
        let scope = self.locals.len();
        for i in 0..width {
            self.push_local(&format!("{PLACEHOLDER}reserved{i}>"), &Type::Wildcard);
        }
        scope
    }

    fn register(&mut self, decls: Vec<HoistDecl>) {
        let decls: std::rc::Rc<[HoistDecl]> = decls.into();
        for decl in decls.iter() {
            self.hoist_roots.insert(decl.key, decls.clone());
        }
    }

    fn unnamed_hoisted(&self) -> bool {
        self.classes.compiler_level < 22
    }

    /// Reserves the bindings of an `if`, loop or `do` statement before it, unless an enclosing
    /// context declares them. Returns the first placeholder and the bindings that outlive it.
    pub(super) fn hoist_statement(&mut self, statement: &Statement) -> Option<(usize, Vec<usize>)> {
        if let Stmt::Switch(switch) = &statement.kind {
            self.hoist_case_preserved(switch);
        }
        if let Stmt::ForEach(_, _, body, _) = &statement.kind
            && !self.hoist_disabled
        {
            let mut preserved = vec![];
            for nested in body {
                preserved_bindings(nested, &mut preserved);
            }
            if !preserved.is_empty() {
                let mut scan = self.scan();
                scan.statements(body);
                self.hoist_preserved(scan.decls, &preserved);
            }
        }
        if !matches!(
            statement.kind,
            Stmt::If(..) | Stmt::Loop(..) | Stmt::DoWhile(..) | Stmt::For(..)
        ) {
            self.hoist_expressions(statement);
            return None;
        }
        let mut scan = self.scan();
        scan.statement(statement);
        let mut decls = scan.decls;
        // A switch before it may have declared its preserved bindings.
        decls.retain(|d| self.placeholder(d.key).is_none());
        if decls.is_empty() {
            return None;
        }
        if !self.unnamed_hoisted() {
            decls.retain(|d| !d.unnamed);
        }
        if decls.is_empty() {
            return None;
        }
        // javac's `tryPrepend` declares bindings that stay in scope after a nested statement
        // in the enclosing block, before the statement's own.
        let mut preserved = vec![];
        preserved_bindings(statement, &mut preserved);
        let kept = decls.iter().filter(|d| preserved.contains(&d.key)).count();
        decls.sort_by_key(|d| !preserved.contains(&d.key));
        let start = self.locals.len();
        let first = decls[0].key;
        self.register(decls);
        self.declare_hoisted(first);
        Some((start + kept, preserved))
    }

    /// Reserves the slots of a statement's bindings. javac's `addLocalVar` resolves pending jumps,
    /// but starts no line.
    fn declare_hoisted(&mut self, first: usize) {
        self.hoisted_slot(first);
        if self.code.jumps_pending() {
            let line = self.code.pending_line();
            self.code.set_pending_line(None);
            self.code.resolve_pending();
            self.code.set_pending_line(line);
        }
    }

    /// javac's `tryPrepend` declares the preserved bindings of a switch's case statements in the
    /// block around the switch, before it.
    fn hoist_case_preserved(&mut self, switch: &Switch) {
        if self.hoist_disabled {
            return;
        }
        let mut preserved = vec![];
        for group in switch.groups.iter().filter(|g| !g.block) {
            for statement in &group.body {
                preserved_bindings(statement, &mut preserved);
            }
        }
        if preserved.is_empty() {
            return;
        }
        let mut scan = self.scan();
        for group in switch.groups.iter().filter(|g| !g.block) {
            scan.statements(&group.body);
        }
        self.hoist_preserved(scan.decls, &preserved);
    }

    fn hoist_preserved(&mut self, mut decls: Vec<HoistDecl>, preserved: &[usize]) {
        decls.retain(|d| preserved.contains(&d.key) && self.placeholder(d.key).is_none());
        if !self.unnamed_hoisted() {
            decls.retain(|d| !d.unnamed);
        }
        if let Some(first) = decls.first().map(|d| d.key) {
            self.register(decls);
            self.declare_hoisted(first);
        }
    }

    /// Registers the binary, conditional and `instanceof` contexts in a statement's own
    /// expressions. Their slots are reserved when the first binding is matched.
    fn hoist_expressions(&mut self, statement: &Statement) {
        let mut exprs: Vec<&Expr> = vec![];
        match &statement.kind {
            Stmt::Local(_, Some(value))
            | Stmt::InitStatic(_, value)
            | Stmt::Yield { value, .. }
            | Stmt::Return {
                value: Some(value), ..
            } => exprs.push(&value.expr),
            Stmt::ForEach(_, value, _, _) => exprs.push(&value.expr),
            Stmt::Assign(target, value) => {
                exprs.push(target);
                exprs.push(&value.expr);
            }
            Stmt::Eval(value) | Stmt::Throw(value) | Stmt::Synchronized(value, _, _) => {
                exprs.push(value)
            }
            Stmt::Resource(_, value, _, _) => exprs.push(value),
            Stmt::Assert(condition, message) => {
                exprs.push(condition);
                exprs.extend(message.iter());
            }
            Stmt::Switch(switch) => exprs.push(&switch.selector),
            Stmt::Super(qualifier, args) => {
                exprs.extend(qualifier.iter());
                exprs.extend(args.values.iter());
            }
            Stmt::This(args) => exprs.extend(args.values.iter()),
            _ => {}
        }
        for expr in exprs {
            self.hoist_expression(expr, statement.offset);
        }
    }

    pub(super) fn hoist_expression(&mut self, expr: &Expr, offset: Option<usize>) {
        let mut roots = vec![];
        self.expression_roots(expr, &mut roots);
        if !roots.is_empty() {
            self.pool.pattern_site = value_site(expr).or(offset).or_else(|| root_site(expr)).unwrap_or_default();
        }
        for (root, question, mut decls) in roots {
            if decls.iter().any(|d| self.placeholder(d.key).is_some()) {
                continue;
            }
            if let Some(site) = question {
                self.binding_conditionals.push(site);
            }
            self.binding_roots.push((root, question, decls[0].key));
            decls.reverse();
            self.register(decls);
        }
    }

    /// Starts the declarations that TransPatterns puts before `expr`, if any. Returns the scope
    /// to close after it.
    pub(super) fn start_binding_root(&mut self, expr: &Expr) -> Option<usize> {
        if self.binding_roots.is_empty() || !root_kind(expr) {
            return None;
        }
        let i = self.binding_roots.iter().position(|r| std::ptr::eq(r.0, expr))?;
        Some(self.start_bindings(i, root_site(expr)))
    }

    pub(super) fn start_binding_conditional(&mut self, question: usize) -> Option<usize> {
        let i = self.binding_roots.iter().position(|r| r.1 == Some(question))?;
        Some(self.start_bindings(i, Some(question)))
    }

    fn start_bindings(&mut self, root: usize, site: Option<usize>) -> usize {
        let scope = self.locals.len();
        let (.., key) = self.binding_roots.swap_remove(root);
        self.source_line(site);
        self.hoisted_slot(key);
        scope
    }

    pub(super) fn binding_root(&self, expr: &Expr) -> bool {
        root_kind(expr) && self.binding_roots.iter().any(|r| std::ptr::eq(r.0, expr))
    }

    /// The position of the `LetExpr` that TransPatterns makes of a value with patterns.
    pub(super) fn bound_value_site(&self, expr: &Expr) -> Option<usize> {
        match expr {
            Expr::Switch(switch) => switch.groups.iter().rev().find_map(|g| g.pattern_start()),
            _ if self.binding_roots.iter().any(|r| std::ptr::eq(r.0, expr)) => root_site(expr),
            _ => None,
        }
    }

    fn expression_roots(
        &self,
        expr: &Expr,
        roots: &mut Vec<(*const Expr, Option<usize>, Vec<HoistDecl>)>,
    ) {
        if root_kind(expr) {
            let mut scan = self.scan();
            scan.expr(expr);
            if !scan.decls.is_empty() {
                let question = match expr {
                    Expr::Conditional(_, _, _, site) => Some(site.question),
                    _ => None,
                };
                roots.push((expr, question, scan.decls));
            }
            return;
        }
        visit_children(expr, |child| match child {
            Child::E(e) => self.expression_roots(e, roots),
            Child::S(s) => self.expression_roots(&s.selector, roots),
            Child::A(a) => {
                for value in &a.values {
                    self.expression_roots(value, roots);
                }
            }
            Child::P(_) => {}
        });
    }

    /// Compiles a condition whose bindings javac declares around it. Gen loads the value of that
    /// `LetExpr` before it branches. `None` for other conditions.
    pub(super) fn declared_condition(
        &mut self,
        expr: &Expr,
        when_true: bool,
    ) -> Result<Option<ConditionBranch>> {
        if let Expr::Unary(UnaryOp::Not, value, _) = expr {
            return self.declared_condition(value, !when_true);
        }
        if self.hoist_disabled || self.probing_assignments || !root_kind(expr) {
            return Ok(None);
        }
        let mut scan = self.scan();
        scan.expr(expr);
        let declares = scan.decls.first().is_some_and(|d| {
            self.hoist_roots.contains_key(&self.hoist_key(d.key))
                && self.placeholder(d.key).is_none()
        });
        if !declares {
            return Ok(None);
        }
        // `condition_jumps_at` reports an erroneous condition.
        if self.diagnostics.is_some()
            && !self
                .condition_operand(expr)
                .is_some_and(|ty| operators::boolean(&ty))
        {
            return Ok(None);
        }
        // javac's class fails verification where only one outcome assigns a local that is read
        // later. Jumps keep the states apart.
        if !self.probing_types && self.assigns_one_outcome(expr) {
            // `condition_jumps_at` asks again.
            self.one_outcome.insert(outcome_key(expr), true);
            return Ok(None);
        }
        (self.lower_condition, self.lower_conditional) = (false, false);
        let (ty, mut taken) = self.value_outcomes(expr, |s| s.expr(expr))?;
        self.start_value(&ty, None, expr, None);
        self.convert_at(&ty, &Type::Boolean, value_site(expr), None)?;
        let jumps = vec![self.code.jump(if when_true { 0x9a } else { 0x99 }, -1)];
        if when_true {
            std::mem::swap(&mut self.finals, &mut taken);
        }
        Ok(Some(ConditionBranch {
            jumps,
            taken,
            primitive_boolean: ty == Type::Boolean,
        }))
    }

    /// Whether a condition assigns a variable in only one of its outcomes. One probe answers for
    /// the conditions yielded in it too, so that nested switches take linear time.
    fn assigns_one_outcome(&mut self, expr: &Expr) -> bool {
        if self.finals.unassigned.is_empty()
            && !self.class.fields.iter().any(|f| self.tracks_final(f))
        {
            return false;
        }
        if let Some(known) = self.one_outcome.remove(&outcome_key(expr)) {
            return known;
        }
        let mut pool = Pool::default();
        let mut probe = self.type_probe(&mut pool);
        probe.probing_assignments = true;
        probe.probes = Default::default();
        let branch = probe.condition_jumps(expr, false);
        let differs = branch.is_ok_and(|branch| probe.finals.differs(&branch.taken));
        let nested = std::mem::take(&mut probe.one_outcome);
        drop(probe);
        self.one_outcome.extend(nested);
        differs
    }

    /// Records the outcomes of a condition yielded in the probe of `assigns_one_outcome`.
    pub(super) fn record_outcomes(&mut self, expr: &Expr, when_false: &FinalAssignments) {
        if self.probing_assignments {
            let differs = self.finals.differs(when_false);
            self.one_outcome.insert(outcome_key(expr), differs);
        }
    }

    /// Compiles a value and returns the state when it is false. `finals` becomes the one when it
    /// is true.
    pub(super) fn value_outcomes(
        &mut self,
        expr: &Expr,
        value: impl FnOnce(&mut Self) -> Result<Type>,
    ) -> Result<(Type, FinalAssignments)> {
        let root = match expr {
            Expr::Conditional(condition, ..) => condition,
            _ => expr,
        };
        let request = (std::ptr::from_ref(root) as usize, None);
        let outer = self.false_outcome.replace(request);
        let ty = value(self);
        let outcome = std::mem::replace(&mut self.false_outcome, outer);
        let ty = ty?;
        let constant = match self.constant(expr)? {
            Some(crate::constant::Constant::Bool(value)) => Some(value),
            _ => None,
        };
        let mut no = match outcome {
            Some((_, Some(no))) if constant.is_none() => no,
            _ => self.enter_condition_arm(constant, false),
        };
        if ty != Type::Boolean {
            self.finals.merge(no);
            no = self.finals.clone();
        }
        Ok((ty, no))
    }

    /// Where `value_outcomes` wants the state when the value of `root` is false.
    pub(super) fn false_outcome(&mut self, root: &Expr) -> Option<&mut Option<FinalAssignments>> {
        let root = std::ptr::from_ref(root) as usize;
        let (_, outcome) = self.false_outcome.as_mut().filter(|(at, _)| *at == root)?;
        Some(outcome)
    }

    /// Renames case locals from `start` so they keep their slots until the switch ends. Hoisted
    /// bindings leave with their names; their placeholders keep the slots.
    pub(super) fn retire_case_locals(&mut self, start: usize) {
        if !self.slot_aliases.keys().any(|&i| i >= start) {
            for (i, (name, _)) in self.locals[start..].iter_mut().enumerate() {
                *name = format!("<case-slot:{}>", start + i);
            }
            return;
        }
        self.code.close_locals(start);
        let tail = self.locals.split_off(start);
        let mut kept = vec![];
        for (i, (_, ty)) in tail.into_iter().enumerate() {
            if !self.slot_aliases.contains_key(&(start + i)) {
                kept.push((format!("<case-slot:{}>", start + kept.len()), ty));
            }
        }
        self.forget_aliases_from(start);
        self.match_bindings.retain(|&i| i < start);
        self.locals.extend(kept);
    }

    /// The slot of an erased operand's synthetic binding outside javac's hoisted contexts.
    pub(super) fn erased_slot(&mut self, operator: usize, ty: &Type) -> usize {
        let key = erased_key(operator);
        if let Some(slot) = self.hoisted_slot(key) {
            return slot;
        }
        self.push_local(&format!("{PLACEHOLDER}{key}>"), ty)
    }

    /// Slots of a record pattern's bindings and of its synthetic records.
    pub(super) fn record_slots(&self, record: &RecordPattern) -> (usize, usize) {
        let mut scan = self.scan();
        scan.declare(record_key(record), Type::Object("java/lang/Object".into()));
        scan.record_guard(record);
        let records = scan
            .decls
            .iter()
            .filter(|d| d.key & RECORD_KEY != 0)
            .count();
        let bindings = scan
            .decls
            .iter()
            .filter(|d| d.key & RECORD_KEY == 0)
            .map(|d| d.ty.width() as usize)
            .sum();
        (bindings, records)
    }

    /// javac's binding context of a `case`: its labels' synthetic records and bindings in label
    /// order, then its guard's bindings in declaration order.
    /// javac's binding context of a pattern `case`: its labels, guard and the bindings of its
    /// statements outside nested blocks.
    pub(super) fn hoist_case(
        &mut self,
        labels: &[&RecordPattern],
        guard: Option<&Expr>,
        body: &[Statement],
    ) {
        if self.hoist_disabled {
            return;
        }
        let mut scan = self.scan();
        for record in labels {
            scan.declare(record_key(record), Type::Object("java/lang/Object".into()));
            scan.record_guard(record);
        }
        if let Some(guard) = guard {
            scan.expr(guard);
        }
        scan.statements(body);
        let mut decls = scan.decls;
        decls.retain(|d| self.placeholder(d.key).is_none());
        if decls
            .iter()
            .any(|d| self.hoist_roots.contains_key(&self.hoist_key(d.key)))
        {
            return;
        }
        if !self.unnamed_hoisted() {
            decls.retain(|d| !d.unnamed);
        }
        if let Some(first) = decls.first().map(|d| d.key) {
            self.register(decls);
            self.hoisted_slot(first);
        }
    }

    /// A switch expression in a binary or conditional expression: javac's `LetExpr` declares
    /// the case bindings before the switch's own temporaries.
    pub(super) fn reserve_switch_root(&mut self, switch: &Switch) {
        if self.hoist_disabled || self.hoist_roots.is_empty() {
            return;
        }
        let mut scan = self.scan();
        scan.switch(switch);
        let key = scan
            .decls
            .iter()
            .map(|d| d.key)
            .find(|&key| {
                let Some(decls) = self.hoist_roots.get(&self.hoist_key(key)) else {
                    return false;
                };
                // A root in the selector declares its own when it starts.
                !self.binding_roots.iter().any(|r| decls.iter().any(|d| d.key == r.2))
            });
        if let Some(key) = key {
            self.hoisted_slot(key);
        }
    }

    /// javac's binding context of a merged `case`: each case's labels, guard and statements in
    /// order, without the bindings `processCases` replaces.
    pub(super) fn hoist_merged(
        &mut self,
        cases: &[(&RecordPattern, Option<&Expr>, &[Statement])],
        unified: Vec<(usize, usize)>,
    ) {
        if self.hoist_disabled {
            return;
        }
        let mut scan = self.scan();
        for (record, guard, body) in cases {
            scan.declare(record_key(record), Type::Object("java/lang/Object".into()));
            scan.record_guard(record);
            if let Some(guard) = guard {
                scan.expr(guard);
            }
            scan.statements(body);
        }
        let mut decls = scan.decls;
        decls.retain(|d| !unified.iter().any(|&(from, _)| from == d.key));
        if !self.unnamed_hoisted() {
            decls.retain(|d| !d.unnamed);
        }
        self.hoist_aliases.extend(unified);
        if let Some(first) = decls.first().map(|d| d.key) {
            self.register(decls);
            self.hoisted_slot(first);
        }
    }

    /// Registers a record pattern outside any registered context as its own: an `instanceof`
    /// declares in reverse order, a `case` label in declaration order.
    pub(super) fn hoist_record(&mut self, record: &RecordPattern, expression: bool) {
        if self.hoist_disabled
            || self
                .hoist_roots
                .contains_key(&self.hoist_key(record_key(record)))
        {
            return;
        }
        let mut scan = self.scan();
        scan.declare(record_key(record), Type::Object("java/lang/Object".into()));
        scan.record_guard(record);
        let mut decls = scan.decls;
        if expression {
            decls.reverse();
        } else if !self.unnamed_hoisted() {
            decls.retain(|d| !d.unnamed);
        }
        self.register(decls);
    }

    /// The bindings of the patterns of `test` that are defined where it has `outcome`, by name
    /// offset. The temporaries of record patterns are all `TEMPORARY`.
    fn outcome_keys(test: &Expr, outcome: bool) -> Vec<usize> {
        let mut keys: Vec<_> = test.bindings(outcome).iter().map(|local| local.name_offset).collect();
        if test.tests_record(outcome) {
            keys.push(TEMPORARY);
        }
        keys
    }

    /// The bindings of a condition's patterns that are defined in its last code.
    fn last_keys(&self, test: &Expr) -> Result<Vec<usize>> {
        if let Some(arm) = self.kept_arm(test) {
            return self.last_keys(arm);
        }
        let after = |test: &Expr, outcome, last: &Expr| {
            let mut keys = Self::outcome_keys(test, outcome);
            keys.extend(self.last_keys(last)?);
            Ok(keys)
        };
        match test {
            Expr::Matches(..) => Ok(Self::outcome_keys(test, true)),
            Expr::Unary(UnaryOp::Not, value, _) => self.last_keys(value),
            Expr::And(a, b, _) | Expr::Or(a, b, _) => {
                if self.constant(b)?.is_some() {
                    self.last_keys(a)
                } else {
                    after(a, matches!(test, Expr::And(..)), b)
                }
            }
            Expr::Conditional(test, yes, no, _) => {
                if self.constant(no)?.is_none() {
                    after(test, false, no)
                } else if self.constant(yes)?.is_none() {
                    after(test, true, yes)
                } else {
                    self.last_keys(test)
                }
            }
            _ => Ok(vec![]),
        }
    }

    /// The hoisted bindings defined in the last code of a branch since `start`, which runs where
    /// `test` has `outcome`. `None` if the branch does not change the state of javac's `Code`.
    pub(super) fn branch_keys(
        &self,
        start: (usize, bool),
        test: Option<&Expr>,
        outcome: bool,
    ) -> Option<Vec<usize>> {
        self.code.enters_since(start).then(|| {
            let mut keys = test.map_or(vec![], |test| Self::outcome_keys(test, outcome));
            if self.open_bindings.0 == self.code.position() {
                keys.extend(&self.open_bindings.1);
            }
            keys
        })
    }

    /// Notes that `count` locals from `scope` on have no open range, as they have no code.
    pub(super) fn close_bindings(&mut self, count: usize, scope: usize) {
        let position = self.code.position();
        if self.closed_bindings.0 != position {
            self.closed_bindings = (position, vec![]);
        }
        self.closed_bindings.1.extend(scope..scope + count);
    }

    /// Notes the bindings defined in the last code of a statement: `branch`, or else its `test`.
    /// Those that the statement introduces are in `locals` from `scope` on. Gen does not visit a
    /// statement that is not `reached`.
    pub(super) fn note_open_bindings(
        &mut self,
        reached: bool,
        test: Option<&Expr>,
        branch: Option<Vec<usize>>,
        introduced: &[&LocalDecl],
        scope: usize,
    ) -> Result<()> {
        if !reached {
            return Ok(());
        }
        let keys = match (branch, test) {
            (Some(keys), _) => keys,
            (None, Some(test)) => self.last_keys(test)?,
            (None, None) => vec![],
        };
        let position = self.code.position();
        let closed = introduced.iter().zip(scope..self.locals.len());
        let closed = closed.filter(|(local, _)| !keys.contains(&local.name_offset));
        self.closed_bindings = (position, closed.map(|(_, i)| i).collect());
        self.open_bindings = (position, keys);
        Ok(())
    }

    /// Ends the scope of the bindings that javac declares in a block around a statement, or of all
    /// but the `preserved`. Its `endScopes` reads the position if the last code has them defined.
    pub(super) fn end_open_bindings(&mut self, preserved: &[usize]) {
        let (position, mut open) = std::mem::take(&mut self.open_bindings);
        if position == self.code.position() {
            if open.iter().any(|key| !preserved.contains(key)) {
                self.code.resolve_pending();
                self.code.set_pending_line(None);
            }
            open.retain(|key| preserved.contains(key));
            self.open_bindings = (self.code.position(), open);
        }
    }

    /// Ends a statement's hoisting context. Bindings still in scope keep their slots until the
    /// enclosing block ends.
    pub(super) fn end_hoisted_statement(&mut self, (start, preserved): (usize, Vec<usize>)) {
        self.end_open_bindings(&preserved);
        let live = self.locals[start.min(self.locals.len())..]
            .iter()
            .any(|(name, _)| !name.starts_with(PLACEHOLDER));
        if !live && start <= self.locals.len() {
            self.truncate_locals(start);
        } else if live && (start..self.locals.len()).all(|i| {
            self.locals[i].0.starts_with(PLACEHOLDER)
                || self.alias_slot(i).is_some_and(|slot| slot < self.slot_at(start))
        }) {
            // The bindings that stay in scope share earlier slots.
            for (name, ty) in &mut self.locals[start..] {
                if name.starts_with(PLACEHOLDER) {
                    (*name, *ty) = (format!("{PLACEHOLDER}ended>"), Type::Void);
                }
            }
        }
    }
}

/// Name offsets of bindings that a statement, or one nested in it outside blocks, introduces
/// after itself, where that is evident without flow analysis.
fn preserved_bindings(statement: &Statement, out: &mut Vec<usize>) {
    match &statement.kind {
        Stmt::If(condition, yes, no, _) => {
            let introduced = match (
                merged_cases::completes_normally(yes),
                merged_cases::completes_normally(no),
            ) {
                (Some(false), Some(true)) => condition.bindings(false),
                (Some(true), Some(false)) if !no.is_empty() => condition.bindings(true),
                _ => vec![],
            };
            out.extend(introduced.iter().map(|local| local.name_offset));
            for nested in yes.iter().chain(no) {
                preserved_bindings(nested, out);
            }
        }
        Stmt::Labeled(_, _, body)
        | Stmt::Loop(_, body, ..)
        | Stmt::DoWhile(body, ..)
        | Stmt::For(body) => {
            if let Stmt::Loop(Some(test), ..) | Stmt::DoWhile(_, test, _) = &statement.kind
                && !may_break(body, false)
            {
                out.extend(test.bindings(false).iter().map(|local| local.name_offset));
            }
            for nested in body {
                preserved_bindings(nested, out);
            }
        }
        Stmt::ForEach(_, _, body, _) => {
            for nested in body {
                preserved_bindings(nested, out);
            }
        }
        Stmt::Switch(switch) => {
            for nested in switch.groups.iter().filter(|g| !g.block).flat_map(|g| &g.body) {
                preserved_bindings(nested, out);
            }
        }
        _ => {}
    }
}

/// Whether a `break` may leave a loop with `body`.
fn may_break(body: &[Statement], nested: bool) -> bool {
    body.iter().any(|statement| match &statement.kind {
        Stmt::Break(label) => label.is_some() || !nested,
        Stmt::Block(body, _)
        | Stmt::Labeled(_, _, body)
        | Stmt::Synchronized(_, body, _)
        | Stmt::Resource(_, _, body, _) => may_break(body, nested),
        Stmt::For(body)
        | Stmt::ForEach(_, _, body, _)
        | Stmt::Loop(_, body, ..)
        | Stmt::DoWhile(body, ..) => may_break(body, true),
        Stmt::If(_, yes, no, _) => may_break(yes, nested) || may_break(no, nested),
        Stmt::Finally(body, cleanup, _) => may_break(body, nested) || may_break(cleanup, nested),
        Stmt::Try(body, catches, _) => {
            may_break(body, nested) || catches.iter().any(|c| may_break(&c.body, nested))
        }
        Stmt::Switch(switch) => switch.groups.iter().any(|g| may_break(&g.body, true)),
        _ => false,
    })
}

/// A condition without its negations, which swap its outcomes.
fn outcome_key(expr: &Expr) -> (usize, Option<usize>) {
    match expr {
        Expr::Unary(UnaryOp::Not, value, _) => outcome_key(value),
        _ => (std::ptr::from_ref(expr) as usize, value_site(expr)),
    }
}
