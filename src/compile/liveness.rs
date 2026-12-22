//! javac's `Flow.AliveAnalyzer` for statements without errors, and the bindings that `Attr` lets
//! outlive a statement because of it.

use super::*;

/// Whether the condition is constant and true.
pub(super) struct Liveness<'a>(pub &'a dyn Fn(&Expr) -> bool);

/// Whether a `break`, or else a `continue`, in `body` leaves the statement around it: one without
/// a label if `innermost`, or one that names one of `labels`.
#[derive(Clone, Copy)]
struct Target<'a> {
    labels: &'a [&'a str],
    innermost: bool,
    breaks: bool,
    /// Also counts jumps that a `finally` overrides, like javac's `breaksToTree`.
    overridden: bool,
}

impl Liveness<'_> {
    pub fn completes(&self, body: &[Statement]) -> bool {
        body.last().is_none_or(|last| self.statement(last))
    }

    fn statement(&self, statement: &Statement) -> bool {
        self.labeled(statement, &mut vec![])
    }

    fn labeled<'s>(&self, statement: &'s Statement, labels: &mut Vec<&'s str>) -> bool {
        match &statement.kind {
            Stmt::Return { .. }
            | Stmt::Throw(_)
            | Stmt::Break(_)
            | Stmt::Continue(_)
            | Stmt::Yield { .. } => false,
            Stmt::Block(body, _)
            | Stmt::StaticBlock(.., body)
            | Stmt::Synchronized(_, body, _)
            | Stmt::Resource(_, _, body, _)
            | Stmt::For(body) => self.completes(body),
            Stmt::Labeled(name, _, body) => {
                labels.push(name);
                body.last().is_none_or(|last| self.labeled(last, labels))
                    || self.breaks(body, &[name], false)
            }
            Stmt::If(_, yes, no, _) => self.completes(yes) || self.completes(no),
            Stmt::Try(body, catches, _) => {
                self.completes(body) || catches.iter().any(|c| self.completes(&c.body))
            }
            Stmt::Finally(body, cleanup, _) => self.completes(cleanup) && self.completes(body),
            Stmt::Loop(test, body, ..) => {
                test.as_ref().is_some_and(|test| !self.0(test)) || self.breaks(body, &[], true)
            }
            Stmt::DoWhile(body, test, _) => {
                let continues = Target { labels, innermost: true, breaks: false, overridden: false };
                // A `yield` in the condition makes the state alive again.
                let yields = || test.any_operand(&|e| matches!(e, Expr::Switch(_)));
                !self.0(test) && (self.completes(body) || self.leaves(body, continues) || yields())
                    || self.breaks(body, &[], true)
            }
            Stmt::Switch(switch) => {
                let exhaustive = |label: &CaseLabel| match label {
                    CaseLabel::Default(_) | CaseLabel::Pattern(..) => true,
                    CaseLabel::Value { expr, .. } => matches!(expr, Expr::Null),
                };
                let groups = &switch.groups;
                !groups.iter().flat_map(|g| &g.labels).any(exhaustive)
                    || groups.last().is_none_or(|g| self.completes(&g.body))
                    || groups
                        .iter()
                        .any(|g| g.arrow && self.completes(&g.body) || self.breaks(&g.body, &[], true))
            }
            _ => true,
        }
    }

    fn breaks(&self, body: &[Statement], labels: &[&str], innermost: bool) -> bool {
        self.leaves(body, Target { labels, innermost, breaks: true, overridden: false })
    }

    /// Whether `body` breaks to `label`, or without one to the statement it is the body of.
    pub fn breaks_to(&self, body: &[Statement], label: Option<&str>) -> bool {
        self.has_break(body, label.as_slice(), label.is_none())
    }

    fn has_break(&self, body: &[Statement], labels: &[&str], innermost: bool) -> bool {
        self.leaves(body, Target { labels, innermost, breaks: true, overridden: true })
    }

    fn leaves(&self, body: &[Statement], to: Target<'_>) -> bool {
        let nested = Target { innermost: false, ..to };
        body.iter().any(|statement| match &statement.kind {
            Stmt::Break(label) | Stmt::Continue(label) => {
                to.breaks == matches!(statement.kind, Stmt::Break(_))
                    && label
                        .as_ref()
                        .map_or(to.innermost, |label| to.labels.contains(&label.as_str()))
            }
            Stmt::Block(body, _)
            | Stmt::Labeled(_, _, body)
            | Stmt::Synchronized(_, body, _)
            | Stmt::Resource(_, _, body, _) => self.leaves(body, to),
            // The initializers hold no jumps.
            Stmt::For(body) => self.leaves(body, to),
            Stmt::ForEach(_, _, body, _) | Stmt::Loop(_, body, ..) | Stmt::DoWhile(body, ..) => {
                self.leaves(body, nested)
            }
            Stmt::If(_, yes, no, _) => self.leaves(yes, to) || self.leaves(no, to),
            Stmt::Finally(body, cleanup, _) => {
                self.leaves(cleanup, to)
                    || (to.overridden || self.completes(cleanup)) && self.leaves(body, to)
            }
            Stmt::Try(body, catches, _) => {
                self.leaves(body, to) || catches.iter().any(|c| self.leaves(&c.body, to))
            }
            Stmt::Switch(switch) => {
                let to = if to.breaks { nested } else { to };
                switch.groups.iter().any(|g| self.leaves(&g.body, to))
            }
            _ => false,
        })
    }

    /// Name offsets of the bindings that `statement`, or one nested in it outside blocks, leaves
    /// in scope after itself. It has `labels`.
    pub fn preserved<'s>(
        &self,
        statement: &'s Statement,
        labels: &mut Vec<&'s str>,
        out: &mut Vec<usize>,
    ) {
        let mut keep = |body: &[Statement], bindings: Vec<&LocalDecl>| {
            // Attr's `addBindings2Scope` drops them if a `break` leaves the statement's label.
            if !bindings.is_empty() && !self.has_break(body, labels, false) {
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
                let outcome = match (self.completes(yes), self.completes(no)) {
                    (false, true) => Some(false),
                    (true, false) => Some(true),
                    _ => None,
                };
                if let Some(outcome) = outcome {
                    keep(std::slice::from_ref(statement), condition.bindings(outcome));
                }
                all(&[yes, no], out);
            }
            Stmt::Loop(Some(test), body, ..) | Stmt::DoWhile(body, test, _) => {
                if !self.has_break(body, &[], true) {
                    keep(body, test.bindings(false));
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
    pub(super) fn constantly_true(&self, test: &Expr) -> bool {
        matches!(self.constant(test), Ok(Some(crate::constant::Constant::Bool(true))))
    }

    /// Whether statements complete normally.
    pub(super) fn completes_normally(&self, body: &[Statement]) -> bool {
        Liveness(&|test| self.constantly_true(test)).completes(body)
    }

    pub(super) fn preserved_bindings(
        &self,
        statement: &Statement,
        labels: &[String],
    ) -> Vec<usize> {
        let mut out = vec![];
        let mut labels = labels.iter().map(String::as_str).collect();
        Liveness(&|test| self.constantly_true(test)).preserved(statement, &mut labels, &mut out);
        out
    }
}
