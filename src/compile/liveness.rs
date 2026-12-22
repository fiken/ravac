//! javac's `Flow.AliveAnalyzer` for statements without errors, and the bindings that `Attr` lets
//! outlive a statement because of it.

use super::*;

/// What the analysis asks about expressions.
pub(super) struct Liveness<'a> {
    pub constant: &'a dyn Fn(&Expr) -> Option<bool>,
    /// Whether the selector is no `enum`, string or integer, given the locals declared before the
    /// `switch` in the analyzed code. Only asked if the labels do not show it.
    pub type_switch: &'a dyn Fn(&Switch, &[(&LocalDecl, Option<&Expr>)]) -> bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Alive {
    Yes,
    No,
    /// In unreachable code.
    Recovery,
}

impl Alive {
    fn from(alive: bool) -> Self {
        if alive { Self::Yes } else { Self::No }
    }

    fn or(self, other: Self) -> Self {
        match (self, other) {
            (Self::Yes, _) | (_, Self::Yes) => Self::Yes,
            (Self::No, other) => other,
            _ => self,
        }
    }
}

/// javac's `SnippetAliveAnalyzer`, or with a target its `SnippetBreakToAnalyzer`.
struct Flow<'a, 's> {
    with: &'a Liveness<'a>,
    alive: Alive,
    /// Pending jumps: whether it is a `break`, and its label.
    exits: Vec<(bool, Option<&'s str>)>,
    /// Labels directly on the next statement.
    labels: Vec<&'s str>,
    locals: Vec<(&'s LocalDecl, Option<&'s Expr>)>,
    target: Option<Target<'a>>,
    /// Loops and `switch` statements around the code.
    depth: usize,
    found: bool,
}

/// The statement around the code, or statements with labels there.
#[derive(Clone, Copy)]
enum Target<'a> {
    Innermost,
    Labels(&'a [&'a str]),
}

impl<'s> Flow<'_, 's> {
    fn sequence(&mut self, body: &'s [Statement]) {
        for statement in body {
            if self.alive == Alive::No && !matches!(statement.kind, Stmt::Empty) {
                self.alive = Alive::Recovery;
            }
            self.statement(statement);
        }
    }

    /// A `yield` revives unreachable code after its `switch` expression.
    fn operand(&mut self, expr: &Expr) {
        if self.alive == Alive::Recovery && expr.any_operand(&|e| matches!(e, Expr::Switch(_))) {
            self.alive = Alive::Yes;
        }
    }

    fn condition(&mut self, test: &'s Expr) {
        self.operand(test);
        let bindings = [true, false].into_iter().flat_map(|outcome| test.bindings(outcome));
        self.locals.extend(bindings.map(|local| (local, None)));
    }

    /// Takes the exits since `start` that are `own`.
    fn resolve(&mut self, start: usize, own: impl Fn(bool, Option<&str>) -> bool) -> Alive {
        let mut end = start;
        for at in start..self.exits.len() {
            let (breaks, label) = self.exits[at];
            if !own(breaks, label) {
                self.exits.swap(end, at);
                end += 1;
            }
        }
        let resolved = end < self.exits.len();
        self.exits.truncate(end);
        Alive::from(resolved)
    }

    /// The body of a loop, and whether it breaks. Leaves whether the body gets to its end.
    fn looping(&mut self, labels: &[&str], body: &'s [Statement]) -> Alive {
        let start = self.exits.len();
        self.depth += 1;
        self.sequence(body);
        self.depth -= 1;
        let continues = self.resolve(start, |breaks, label| {
            !breaks && label.is_none_or(|label| labels.contains(&label))
        });
        self.alive = self.alive.or(continues);
        self.resolve(start, |breaks, label| breaks && label.is_none())
    }

    fn statement(&mut self, statement: &'s Statement) {
        let mut labels = std::mem::take(&mut self.labels);
        match &statement.kind {
            Stmt::Break(label) if let Some(target) = self.target => {
                self.found |= self.alive == Alive::Yes
                    && match (target, label) {
                        (Target::Innermost, None) => self.depth == 0,
                        (Target::Labels(labels), Some(label)) => labels.contains(&label.as_str()),
                        _ => false,
                    };
            }
            Stmt::Break(label) | Stmt::Continue(label) => {
                self.exits.push((matches!(statement.kind, Stmt::Break(_)), label.as_deref()));
                self.alive = Alive::No;
            }
            Stmt::Return { .. } | Stmt::Throw(_) | Stmt::Yield { .. } => self.alive = Alive::No,
            Stmt::Local(local, value) => {
                if let Some(value) = value {
                    self.operand(&value.expr);
                }
                self.locals.push((local, value.as_ref().map(|value| &value.expr)));
            }
            Stmt::Eval(value) => self.operand(value),
            Stmt::Assign(place, value) => {
                self.operand(place);
                self.operand(&value.expr);
            }
            Stmt::Block(body, _) | Stmt::StaticBlock(.., body) | Stmt::Locals(body) => {
                self.sequence(body);
            }
            Stmt::Synchronized(value, body, _) | Stmt::Resource(_, value, body, _) => {
                self.operand(value);
                self.sequence(body);
            }
            Stmt::For(body) => {
                for statement in body {
                    if matches!(statement.kind, Stmt::Loop(..)) {
                        self.labels.append(&mut labels);
                    }
                    self.statement(statement);
                }
            }
            Stmt::Labeled(name, _, body) => {
                let start = self.exits.len();
                labels.push(name);
                self.labels = labels;
                self.sequence(body);
                self.labels.clear();
                let breaks = self.resolve(start, |breaks, label| breaks && label == Some(name));
                self.alive = self.alive.or(breaks);
            }
            Stmt::If(test, yes, no, _) => {
                self.condition(test);
                self.sequence(yes);
                let after = std::mem::replace(&mut self.alive, Alive::Yes);
                self.sequence(no);
                self.alive = self.alive.or(after);
            }
            Stmt::Try(body, catches, _) => {
                self.sequence(body);
                for catch in catches {
                    let after = std::mem::replace(&mut self.alive, Alive::Yes);
                    self.sequence(&catch.body);
                    self.alive = self.alive.or(after);
                }
            }
            Stmt::Finally(body, cleanup, _) => {
                let start = self.exits.len();
                self.sequence(body);
                let exits = self.exits.split_off(start);
                let after = std::mem::replace(&mut self.alive, Alive::Yes);
                self.sequence(cleanup);
                if self.alive != Alive::No {
                    self.exits.extend(exits);
                    self.alive = after;
                }
            }
            Stmt::Loop(test, body, ..) => {
                let constant = test.as_ref().map_or(Some(true), |test| {
                    self.condition(test);
                    (self.with.constant)(test)
                });
                self.alive = Alive::from(constant != Some(false));
                self.alive = self.looping(&labels, body).or(Alive::from(constant != Some(true)));
            }
            Stmt::DoWhile(body, test, _) => {
                let breaks = self.looping(&labels, body);
                self.condition(test);
                if (self.with.constant)(test) == Some(true) {
                    self.alive = Alive::No;
                }
                self.alive = self.alive.or(breaks);
            }
            Stmt::ForEach(local, _, body, _) => {
                self.locals.push((local, None));
                self.looping(&labels, body);
                self.alive = Alive::Yes;
            }
            Stmt::Switch(switch) => {
                let start = self.exits.len();
                self.depth += 1;
                for group in &switch.groups {
                    self.alive = Alive::Yes;
                    self.sequence(&group.body);
                    if group.arrow && self.alive != Alive::No {
                        if self.target.is_none() {
                            self.exits.push((true, None));
                        }
                        self.alive = Alive::No;
                    }
                }
                self.depth -= 1;
                let breaks = self.resolve(start, |breaks, label| breaks && label.is_none());
                self.alive = self.alive.or(breaks);
                if self.alive != Alive::Yes && !self.exhaustive(switch) {
                    self.alive = Alive::Yes;
                }
            }
            _ => {}
        }
    }

    /// javac's `hasUnconditionalPattern` or `TreeInfo.expectedExhaustive`.
    fn exhaustive(&self, switch: &Switch) -> bool {
        let mut typed = false;
        for label in switch.groups.iter().flat_map(|group| &group.labels) {
            match label {
                CaseLabel::Value { expr, .. } if !matches!(expr, Expr::Null) => {
                    typed |= !matches!(expr, Expr::Int(_) | Expr::Char(_) | Expr::String(_));
                }
                _ => return true,
            }
        }
        (typed || switch.groups.is_empty())
            && (self.with.type_switch)(switch, &self.locals)
    }
}

impl Liveness<'_> {
    fn flow<'s>(&self, body: &'s [Statement], target: Option<Target<'_>>) -> (bool, bool) {
        let mut flow = Flow {
            with: self,
            alive: Alive::Yes,
            exits: vec![],
            labels: vec![],
            locals: vec![],
            target,
            depth: 0,
            found: false,
        };
        flow.sequence(body);
        (flow.alive != Alive::No, flow.found)
    }

    pub fn completes(&self, body: &[Statement]) -> bool {
        self.flow(body, None).0
    }

    /// Whether `body` breaks to the loop it is the body of.
    pub fn leaves_loop(&self, body: &[Statement]) -> bool {
        self.flow(body, Some(Target::Innermost)).1
    }

    /// Whether `body` breaks to one of `labels` around it.
    pub fn leaves_label(&self, body: &[Statement], labels: &[&str]) -> bool {
        !labels.is_empty() && self.flow(body, Some(Target::Labels(labels))).1
    }

    /// Name offsets of the bindings that `statement`, or one nested in it outside blocks, leaves
    /// in scope after itself. It has `labels`.
    pub fn preserved<'s>(
        &self,
        statement: &'s Statement,
        labels: &mut Vec<&'s str>,
        out: &mut Vec<usize>,
    ) {
        let mut keep = |bindings: Vec<&LocalDecl>| {
            // Attr's `addBindings2Scope` drops them if a `break` leaves the statement's label.
            if !bindings.is_empty() && !self.leaves_label(std::slice::from_ref(statement), labels) {
                out.extend(bindings.iter().map(|local| local.name_offset));
            }
        };
        let all = |bodies: &[&'s [Statement]], out: &mut Vec<usize>| {
            for nested in bodies.iter().flat_map(|body| body.iter()) {
                self.preserved(nested, &mut vec![], out);
            }
        };
        match &statement.kind {
            Stmt::If(condition, yes, no, _) => {
                let bindings = [false, true].map(|outcome| condition.bindings(outcome));
                if bindings.iter().any(|bindings| !bindings.is_empty()) {
                    let [when_false, when_true] = bindings;
                    match (self.completes(yes), self.completes(no)) {
                        (false, true) => keep(when_false),
                        (true, false) => keep(when_true),
                        _ => {}
                    }
                }
                all(&[yes, no], out);
            }
            Stmt::Loop(Some(test), body, ..) | Stmt::DoWhile(body, test, _) => {
                let bindings = test.bindings(false);
                if !bindings.is_empty() && !self.leaves_loop(body) {
                    keep(bindings);
                }
                all(&[body], out);
            }
            Stmt::Labeled(name, _, body) => {
                labels.push(name);
                for nested in body {
                    self.preserved(nested, labels, out);
                }
            }
            // The loop follows its initializers.
            Stmt::For(body) => {
                for nested in body {
                    self.preserved(nested, labels, out);
                }
            }
            Stmt::Loop(None, body, ..) | Stmt::ForEach(_, _, body, _) => all(&[body], out),
            Stmt::Switch(switch) => {
                let open = switch.groups.iter().filter(|g| !g.block);
                all(&open.map(|g| &g.body[..]).collect::<Vec<_>>(), out);
            }
            _ => {}
        }
    }
}

impl Context<'_, '_> {
    fn with_liveness<T>(&self, analyze: impl FnOnce(&Liveness<'_>) -> T) -> T {
        analyze(&Liveness {
            constant: &|test| match self.constant(test) {
                Ok(Some(crate::constant::Constant::Bool(value))) => Some(value),
                _ => None,
            },
            type_switch: &|switch, locals| self.type_switch(switch, locals),
        })
    }

    /// Whether statements complete normally.
    pub(super) fn completes_normally(&self, body: &[Statement]) -> bool {
        self.with_liveness(|liveness| liveness.completes(body))
    }

    pub(super) fn preserved_bindings(
        &self,
        statement: &Statement,
        labels: &[String],
    ) -> Vec<usize> {
        let mut out = vec![];
        let mut labels = labels.iter().map(String::as_str).collect();
        self.with_liveness(|liveness| liveness.preserved(statement, &mut labels, &mut out));
        out
    }

    fn names_no_variable(&self, name: &str) -> bool {
        self.slot(name).is_none()
            && matches!(self.constant(&Expr::Name(name.into(), None)), Ok(None))
            && matches!(self.lexical_field(name), Ok(None))
            && matches!(self.classes.imported_field(self.class, name), Ok(None))
    }

    fn type_switch(&self, switch: &Switch, locals: &[(&LocalDecl, Option<&Expr>)]) -> bool {
        // Only places code, which a type probe throws away. Probes within it would multiply.
        if self.probing_types {
            return false;
        }
        // A simple name that is no variable is a constant of the selector's type.
        let mut labels = switch.groups.iter().flat_map(|group| &group.labels);
        let constant = |label: &CaseLabel| {
            matches!(label, CaseLabel::Value { expr: Expr::Name(name, _), .. }
                if !locals.iter().any(|(local, _)| local.name == *name) && self.names_no_variable(name))
        };
        if labels.any(constant) {
            return false;
        }
        let mut pool = Pool::default();
        let mut probe = self.type_probe(&mut pool);
        for (local, value) in locals {
            let ty = local.ty.clone().or_else(|| probe.expr((*value)?).ok());
            probe.locals.push((local.name.clone(), ty.unwrap_or(Type::None)));
        }
        let Ok(ty) = probe.expr(&switch.selector) else {
            return false;
        };
        match types::unboxed(&ty).unwrap_or(ty) {
            Type::Int | Type::Short | Type::Char | Type::Byte => false,
            Type::Object(name) => {
                name != "java/lang/String"
                    && self.classes.get(&name).is_ok_and(|class| class.flags & ENUM == 0)
            }
            _ => true,
        }
    }
}
