use super::*;
use crate::classfile::CoverageRange;
use crate::syntax::unicode::Coverage;

pub(super) const STATEMENT: u16 = 0x1;
pub(super) const BLOCK: u16 = 0x2;
pub(super) const CONTROLLER: u16 = 0x8;
pub(super) const TARGET: u16 = 0x10;

/// How `Gen.genCond` records a condition for `-Xjcov`.
#[derive(Clone, Copy, Default)]
pub(super) struct CoverageRole {
    pub flags: u16,
    /// Whether the jumps on the outcome are recorded.
    pub marks: bool,
    /// Whether the parentheses are part of the condition.
    pub grouped: bool,
    /// Where the tree ended that Lower replaced by the condition, if it had an end.
    pub end: Option<Option<u32>>,
}

impl CoverageRole {
    pub const STATEMENT: Self = Self { flags: CONTROLLER, marks: true, grouped: false, end: None };
    pub const LEFT: Self = Self { flags: CONTROLLER, marks: true, grouped: true, end: None };
    pub const RIGHT: Self = Self { flags: TARGET, marks: false, grouped: true, end: None };
}

type PartialRange = (Option<u32>, Option<u32>);

/// What `cover_condition` found out about the conditions of a statement, by address and position.
/// Each operand of a long chain is covered as a part of all that follow.
#[derive(Default)]
pub(super) struct CoverageCache {
    ranges: std::cell::RefCell<HashMap<(usize, usize, bool), Option<PartialRange>>>,
    lowered: std::cell::RefCell<HashMap<(usize, usize), Option<bool>>>,
}

/// Where covered code starts.
#[derive(Clone, Copy)]
pub(super) struct CoverageStart {
    pub at: usize,
    captures: usize,
}

/// The end of the block that Lower leaves of a `try` without code to protect or to finish.
fn kept_block(body: &[Statement], cleanup: &[Statement], site: &FinallySite) -> Option<usize> {
    let (empty, end) = match body {
        [Statement { kind: Stmt::Try(body, _, end), .. }] => {
            (body.is_empty(), body.is_empty().then_some(*end))
        }
        _ => (body.is_empty(), Some(site.body_end)),
    };
    if empty && !cleanup.is_empty() { Some(site.end) } else { end.filter(|_| cleanup.is_empty()) }
}

impl Context<'_, '_> {
    /// With `-Xjcov`, reads the position like javac's `genStat` and `genCond`.
    pub(super) fn coverage_start(&mut self) -> Option<CoverageStart> {
        if !self.classes.debug.coverage {
            return None;
        }
        self.code.resolve_pending();
        Some(self.coverage_here())
    }

    pub(super) fn coverage_here(&self) -> CoverageStart {
        CoverageStart { at: self.code.position(), captures: self.coverage_captures }
    }

    fn coverage(&self) -> Option<&Coverage> {
        self.class.source.as_ref()?.coverage.as_deref()
    }

    /// Adds an entry for the code since `start`. Outside blocks, the arguments that a lambda
    /// captures are positioned at the top level class, or at a switch on an enum in it.
    pub(super) fn cover_since(
        &mut self,
        start: CoverageStart,
        end: usize,
        range: Option<(u32, u32)>,
        flags: u16,
    ) {
        let range = if flags & BLOCK != 0 {
            self.coverage_captures = start.captures;
            range.map(Into::into)
        } else {
            range.map(|range| self.merge_captures(self.coverage_captures - start.captures, range))
        };
        self.code.cover(start.at, end, range, flags);
    }

    pub(super) fn merge_captures(&self, captures: usize, (start, end): (u32, u32)) -> CoverageRange {
        if captures == 0 {
            return (start, end).into();
        }
        let mut class = self.class;
        while let Some(outer) = class.enclosing.as_ref().and_then(|name| self.classes.source_class(name)) {
            class = outer;
        }
        // LambdaToMethod runs before Lower there, with its TreeMaker at the start of the file.
        let first = self.classes.compiler_level < 25;
        let at = if first {
            // TransPatterns moves it, mostly past what comes before the last pattern in the class.
            let span = class.hierarchy_sites.as_ref().map(|s| s.start..s.end);
            let moved = |at: &usize| span.as_ref().is_some_and(|span| span.contains(at));
            self.coverage().filter(|c| !c.sites.patterns.iter().any(moved)).map(|_| 0)
        } else {
            class.generated_start()
        };
        let class = at.and_then(|at| self.coverage()?.range(at, at));
        CoverageRange {
            start: class.map_or(start, |class| start.min(class.0)),
            end,
            own: (!first).then_some(start),
        }
    }

    pub(super) fn cover_statement(&mut self, start: CoverageStart, stmt: &Statement) {
        self.coverage_cache.ranges.get_mut().clear();
        self.coverage_cache.lowered.get_mut().clear();
        self.code.resolve_pending();
        // Lower leaves the branch that a constant condition takes.
        if let Stmt::If(condition, yes, no, _) = &stmt.kind
            && let Ok(Some(value)) = self.lowered_condition(condition, Some(usize::MAX))
            && (self.classes.compiler_level <= 21
                || analyzers::declares_no_class(if value { no } else { yes }))
        {
            let kept = if value { yes } else { no };
            if let [kept] = &kept[..]
                && let Some((inner, flags)) = self.statement_range(kept)
                && let Some((_, own)) = self.statement_range(stmt)
            {
                self.code.uncover(start.at);
                self.cover_since(start, self.code.position(), inner, flags & !TARGET | own);
            }
            return;
        }
        if let Stmt::Finally(body, cleanup, site) = &stmt.kind
            && let Some(end) = kept_block(body, cleanup, site)
        {
            if !cleanup.is_empty() {
                self.code.uncover(start.at);
            }
            self.cover_block(Some(start), Some(end), STATEMENT | BLOCK);
            return;
        }
        if let Some((range, mut flags)) = self.statement_range(stmt) {
            if let Stmt::Switch(switch) = &stmt.kind
                && let Some(i) = self.coverage_positions.iter().rposition(|p| p.0 == switch.offset)
            {
                let positions = self.coverage_positions[i].1;
                self.coverage_positions.truncate(i);
                // Lower's block with the switch on the position of the label.
                let range = self.positions_range(switch);
                self.cover_since(positions, self.code.position(), range, STATEMENT);
                flags |= BLOCK;
            }
            self.cover_since(start, self.code.position(), range, flags);
        }
    }

    fn positions_range(&self, switch: &Switch) -> Option<(u32, u32)> {
        let coverage = self.coverage()?;
        let start = coverage.range(switch.offset, switch.offset)?.0;
        let end = switch.groups.iter().filter_map(|group| self.case_range(group)).map(|r| r.1);
        Some((start, end.max()?))
    }

    fn case_range(&self, group: &SwitchGroup) -> Option<(u32, u32)> {
        if group.arrow && group.block {
            return self.coverage()?.block(group.end);
        }
        let statements = group.body.iter().flat_map(Statement::each);
        statements
            .filter_map(|stmt| self.statement_range(stmt)?.0)
            .reduce(|a, b| (a.0.min(b.0), a.1.max(b.1)))
    }

    /// The statement that LambdaToMethod makes of a lambda's expression.
    pub(super) fn cover_lambda_value(
        &mut self,
        start: Option<CoverageStart>,
        value: &LocatedExpr,
        result: Option<&Type>,
    ) {
        if let Some(start) = start {
            self.code.resolve_pending();
            let reference = result
                .cloned()
                .or_else(|| self.probe_value_type(&value.expr))
                .is_some_and(|ty| ty.reference());
            let range = self.expression_range(&value.expr, value.offset, true, reference);
            self.cover_since(start, self.code.position(), range, STATEMENT);
        }
    }

    /// Covers the variable that Lower gives the array or iterator of a loop.
    pub(super) fn cover_iterable(&mut self, start: Option<CoverageStart>, value: &LocatedExpr) {
        if let Some(start) = start {
            self.code.resolve_pending();
            let range = self.expression_range(&value.expr, value.offset, true, true);
            self.cover_since(start, self.code.position(), range, STATEMENT);
        }
    }

    fn statement_range(&self, stmt: &Statement) -> Option<(Option<(u32, u32)>, u16)> {
        let coverage = self.coverage()?;
        let key = match &stmt.kind {
            Stmt::StaticBlock(start, end, _) => {
                return Some((coverage.range(*start, end + 1), STATEMENT | BLOCK));
            }
            // Lower moves the loop to the expression.
            Stmt::ForEach(_, iterable, ..) => {
                return Some((self.expression_range(&iterable.expr, iterable.offset, true, true), 1));
            }
            // Lower's block for a resource has no end.
            Stmt::Block(body, None)
                if matches!(body[..], [Statement { kind: Stmt::Resource(..), .. }]) =>
            {
                return None;
            }
            Stmt::InitStatic(index, _) => return self.field_range(*index),
            Stmt::Local(local, _) => {
                let site = coverage.sites.statements.get(&stmt.offset.unwrap_or(local.name_offset));
                let site = site?;
                let start = if site.start == local.type_offset {
                    self.lowered_type_start(local.type_offset, local.ty.as_ref())
                } else {
                    site.start
                };
                return Some((coverage.range(start, site.end), site.flags));
            }
            _ => stmt.offset,
        };
        let site = coverage.sites.statements.get(&key?)?;
        let start = match &stmt.kind {
            // Lower leaves the null check of a string.
            Stmt::Switch(switch)
                if switch.groups.is_empty()
                    && self.probe_value_type(&switch.selector)
                        == Some(Type::Object("java/lang/String".into())) =>
            {
                switch.selector_offset
            }
            _ => site.start,
        };
        Some((coverage.range(start, site.end), site.flags))
    }

    /// Lower replaces a member class qualified by classes, which leaves the position of the dot.
    fn lowered_type_start(&self, start: usize, ty: Option<&Type>) -> usize {
        let dot = || {
            let &(dot, names) = self.coverage()?.sites.qualified_types.get(&start)?;
            let name = infer::array_leaf(ty?).class_name()?.into_owned();
            let mut class = self.classes.find(&name).ok()??;
            let mut depth = 1;
            while let Some(outer) = &class.enclosing {
                class = self.classes.find(outer).ok()??;
                depth += 1;
            }
            (depth > 1 && names <= depth).then_some(dot)
        };
        dot().unwrap_or(start)
    }

    /// The range of the assignment that initializes a field.
    fn field_range(&self, index: usize) -> Option<(Option<(u32, u32)>, u16)> {
        let coverage = self.coverage()?;
        let field = &self.class.fields[index];
        let name = field.offset?;
        let site = coverage.sites.statements.get(&name)?;
        let start = if field.flags & ENUM != 0 {
            // The name and ordinal of a constant are at the class.
            self.class_start()?
        } else if field.flags & STATIC != 0 {
            name
        } else {
            self.lowered_type_start(site.start, Some(&field.ty))
        };
        Some((coverage.range(start, site.end), site.flags))
    }

    pub(super) fn cover_field(&mut self, start: Option<CoverageStart>, index: usize) {
        if let Some(start) = start
            && let Some((range, flags)) = self.field_range(index)
        {
            self.code.resolve_pending();
            self.cover_since(start, self.code.position(), range, flags);
        }
    }

    /// Covers code since `start` for the declaration at `key`.
    pub(super) fn cover_declaration(&mut self, start: Option<CoverageStart>, key: usize) {
        if let Some(start) = start {
            self.code.resolve_pending();
            let range = self.coverage().and_then(|coverage| {
                let site = coverage.sites.statements.get(&key)?;
                coverage.range(site.start, site.end)
            });
            self.cover_since(start, self.code.position(), range, STATEMENT);
        }
    }

    /// The variable that Lower declares at the `try` for a resource that is an expression.
    pub(super) fn cover_resource(&mut self, start: CoverageStart, at: usize, value: &Expr) {
        self.code.resolve_pending();
        let range = || {
            let end = self.expression_range(value, None, true, true)?.1;
            Some((self.coverage()?.range(at, at)?.0, end))
        };
        self.cover_since(start, self.code.position(), range(), STATEMENT);
    }

    /// Covers code since `start` for the `try` at `at` with the end of its body at `end`.
    pub(super) fn cover_try(&mut self, start: Option<CoverageStart>, at: usize, end: Option<usize>) {
        if let Some(start) = start {
            self.code.resolve_pending();
            let range = self.coverage().and_then(|coverage| {
                let end = end.filter(|end| coverage.sites.blocks.contains_key(end))?;
                coverage.range(at, end + 1)
            });
            self.cover_since(start, self.code.position(), range, STATEMENT);
        }
    }

    /// The range of an `assert`, which Lower turns into a throw on `condition`.
    pub(super) fn assert_range(&self, at: Option<usize>, condition: &Expr) -> Option<(u32, u32)> {
        let coverage = self.coverage()?;
        let end = self.condition_range(condition)?.1;
        Some((coverage.range(at?, at?)?.0, end))
    }

    /// What Lower leaves of `expr`.
    fn kept_operand<'e>(&self, mut expr: &'e Expr) -> &'e Expr {
        while let Some(arm) = self.kept_arm(expr) {
            expr = arm;
        }
        expr
    }

    /// The range of what Lower leaves of a condition. It gets the end of the parentheses.
    fn condition_range(&self, condition: &Expr) -> Option<(u32, u32)> {
        let kept = self.kept_operand(condition);
        let (start, end) = self.expression_range(kept, None, true, false)?;
        if std::ptr::eq(kept, condition) {
            return Some((start, end));
        }
        let key = condition.coverage_key(usize::MAX);
        let coverage = self.coverage()?;
        let group = coverage.sites.groups.get(&key).and_then(|&(start, end)| coverage.range(start, end));
        Some((start, group.map_or(end, |group| group.1)))
    }

    /// Whether the last operand that Gen tests in `expr` is a constant that makes it `value`.
    fn ends_in(&self, expr: &Expr, value: bool) -> bool {
        let expr = self.kept_operand(expr);
        match expr {
            Expr::Conditional(_, _, last, _) | Expr::And(_, last, _) | Expr::Or(_, last, _) => {
                self.ends_in(last, value)
            }
            Expr::Unary(UnaryOp::Not, inner, _) => self.ends_in(inner, !value),
            _ => self.lowered_condition(expr, None).ok().flatten() == Some(value),
        }
    }

    /// The `throw` of an `assert`, which ends with the detail.
    pub(super) fn cover_detail(&mut self, start: Option<CoverageStart>, at: Option<usize>) {
        if let Some(start) = start {
            self.code.resolve_pending();
            let range = at.and_then(|at| self.replaced_range(at, false));
            self.cover_since(start, self.code.position(), range, STATEMENT | TARGET);
        }
    }

    pub(super) fn cover_assert(
        &mut self,
        start: usize,
        test: CoverageStart,
        range: Option<(u32, u32)>,
        condition: &Expr,
        detail: bool,
        jumps: &[usize],
    ) {
        let end = self.code.position();
        // A condition that ends with a constant false leaves no jump for the `if`.
        let jumps = if self.ends_in(condition, false) { &[] } else { jumps };
        let jump = jumps.iter().copied().find(|jump| jump + 3 == end).unwrap_or(end);
        let captures = self.coverage_captures - test.captures;
        let range = range.map(|range| self.merge_captures(captures, range));
        // Lower negates the condition at the position of the detail, or else at the `assert`.
        let negated = range.filter(|_| !detail).or_else(|| {
            let range = self.condition_range(condition)?;
            Some(self.merge_captures(captures, range))
        });
        self.code.cover(test.at, jump, negated, TARGET);
        self.code.cover(start, jump, range, CONTROLLER);
        self.code.cover(jump, end, range, 0x100);
    }

    /// Covers code since `start` for the block with its closing brace at `end`.
    pub(super) fn cover_block(&mut self, start: Option<CoverageStart>, end: Option<usize>, flags: u16) {
        if let Some(start) = start {
            self.code.resolve_pending();
            let range = end.and_then(|end| self.coverage()?.block(end));
            self.cover_since(start, self.code.position(), range, flags);
        }
    }

    /// Javac's `genStats` for the statements of a case, to which it adds a `break` if `breaks`.
    /// Returns the range of a list of them, to cover after the `break`.
    pub(super) fn cover_case(
        &mut self,
        start: CoverageStart,
        group: &SwitchGroup,
        breaks: bool,
    ) -> Option<(u32, u32)> {
        if group.arrow && group.block {
            self.cover_block(Some(start), Some(group.end), STATEMENT | BLOCK);
            if breaks {
                return self.case_range(group);
            }
            self.code.cover_target(start.at);
            return None;
        }
        if !breaks && group.body.iter().flat_map(Statement::each).nth(1).is_none() {
            self.code.cover_target(start.at);
            return None;
        }
        self.case_range(group)
    }

    /// The source range of `expr`, whose value is at `at`.
    pub(super) fn expression_range(
        &self,
        expr: &Expr,
        at: Option<usize>,
        grouped: bool,
        reference: bool,
    ) -> Option<(u32, u32)> {
        let coverage = self.coverage()?;
        let key = expr.coverage_key(at.unwrap_or(usize::MAX));
        if self.replaced(expr) {
            // Lower drops the parentheses and gives the replacement their end.
            let start = coverage.expression(key, false)?.0;
            return Some((start, self.replaced_range(key, grouped)?.1));
        }
        let parentheses = coverage.sites.groups.contains_key(&key)
            || !grouped && coverage.sites.controls.contains_key(&key);
        let converted = || match expr {
            Expr::And(..)
            | Expr::Or(..)
            | Expr::Compare(..)
            | Expr::InstanceOf(..)
            | Expr::Matches(..)
            | Expr::Unary(UnaryOp::Not, ..) => reference,
            _ => self.probe_value_type(expr).is_some_and(|ty| ty.reference() != reference),
        };
        if parentheses && converted() {
            return self.replaced_range(key, grouped);
        }
        let (start, end) = self.merged_range(expr, at, grouped)?;
        Some((start?, end?))
    }

    fn merged_range(&self, expr: &Expr, at: Option<usize>, grouped: bool) -> Option<PartialRange> {
        if !matches!(expr, Expr::And(..) | Expr::Or(..) | Expr::Conditional(..)) {
            return self.merge_parts(expr, at, grouped);
        }
        let key = expr.coverage_key(at.unwrap_or(usize::MAX));
        let key = (std::ptr::from_ref(expr).addr(), key, grouped);
        if let Some(range) = self.coverage_cache.ranges.borrow().get(&key) {
            return *range;
        }
        let range = self.merge_parts(expr, at, grouped);
        self.coverage_cache.ranges.borrow_mut().insert(key, range);
        range
    }

    /// `lowered_condition` for the left operand of `&&` or `||`.
    fn lowered_operand(&self, expr: &Expr, start: Option<usize>) -> Option<bool> {
        let (Expr::And(a, b, site) | Expr::Or(a, b, site)) = expr else {
            return self.lowered_condition(expr, start).ok()?;
        };
        let key = (std::ptr::from_ref(expr).addr(), site.operator);
        if let Some(value) = self.coverage_cache.lowered.borrow().get(&key) {
            return *value;
        }
        let value = match self.lowered_operand(a, Some(site.left)) {
            Some(value) if value == matches!(expr, Expr::And(..)) => self.lowered_operand(b, Some(site.right)),
            decided => decided,
        };
        self.coverage_cache.lowered.borrow_mut().insert(key, value);
        value
    }

    /// Merges the parts of a tree without an end of its own. The translated names of variables in
    /// lambdas and the translated parts of patterns have no end.
    fn merge_parts(&self, expr: &Expr, at: Option<usize>, grouped: bool) -> Option<PartialRange> {
        let coverage = self.coverage()?;
        let key = expr.coverage_key(at.unwrap_or(usize::MAX));
        let own = |grouped| coverage.expression(key, grouped).map(|(start, end)| (Some(start), Some(end)));
        if grouped && coverage.sites.groups.contains_key(&key) {
            return own(true);
        }
        let merge = |parts: &[(&Expr, usize)]| {
            parts
                .iter()
                .map(|&(part, at)| self.merged_range(part, Some(at), true))
                .try_fold((None, None), |all: PartialRange, part| {
                    let part = part?;
                    let start = all.0.into_iter().chain(part.0).min();
                    Some((start, all.1.max(part.1)))
                })
        };
        match expr {
            Expr::Name(name, _) if self.lambda_site.is_some() && self.slot(name).is_some() => {
                Some((own(false)?.0, None))
            }
            Expr::Matches(value, Pattern::Bind(local, _), site) => match &**value {
                Expr::Name(name, _) if self.slot(name).is_some() => {
                    Some((Some(coverage.range(local.type_offset, local.type_offset)?.0), None))
                }
                _ => self.merged_range(value, Some(site.value), true),
            },
            // An `invokedynamic` has no range beyond that of a receiver.
            Expr::Lambda(_) => None,
            Expr::MethodReference(value, ..) => {
                self.probe_value_type(value)?;
                self.merged_range(value, None, true)
            }
            Expr::Unary(_, value, site) => {
                let end = self.merged_range(value, Some(site.right), true)?.1;
                Some((own(false)?.0, end))
            }
            Expr::And(a, b, site) | Expr::Or(a, b, site)
                if self.lowered_operand(a, Some(site.left)) == Some(matches!(expr, Expr::And(..))) =>
            {
                self.merged_range(b, Some(site.right), true)
            }
            Expr::Binary(a, _, b, site)
            | Expr::Compare(a, _, b, site)
            | Expr::And(a, b, site)
            | Expr::Or(a, b, site) => merge(&[(a, site.left), (b, site.right)]),
            Expr::Conditional(a, b, c, site) => merge(&[
                (a, site.condition),
                (b, site.arms[0].value),
                (c, site.arms[1].value),
            ]),
            _ => own(false),
        }
    }

    /// The range of a selector that Lower puts in another tree at the `switch`.
    pub(super) fn moved_selector_range(&self, switch: &Switch) -> Option<(u32, u32)> {
        let coverage = self.coverage()?;
        let start = coverage.range(switch.offset, switch.offset)?.0;
        let end = self.replaced_end(&switch.selector, Some(switch.selector_offset), false)?;
        Some((start, end))
    }

    /// Lower calls `ordinal()` on the parenthesized selector.
    pub(super) fn ordinal_range(&self, switch: &Switch) -> Option<(u32, u32)> {
        let start = self.coverage()?.range(switch.selector_offset, switch.selector_offset)?.0;
        let end = self.replaced_end(&switch.selector, Some(switch.selector_offset), false)?;
        Some((start, end))
    }

    /// Where the tree ends that Lower replaces by a part of `expr`.
    pub(super) fn replaced_end(
        &self,
        expr: &Expr,
        at: Option<usize>,
        grouped: bool,
    ) -> Option<u32> {
        Some(self.replaced_range(expr.coverage_key(at.unwrap_or(usize::MAX)), grouped)?.1)
    }

    fn replaced_range(&self, key: usize, grouped: bool) -> Option<(u32, u32)> {
        let coverage = self.coverage()?;
        match coverage.sites.controls.get(&key).filter(|_| !grouped) {
            Some(&(start, end)) => coverage.range(start, end),
            None => coverage.expression(key, true),
        }
    }

    /// Whether Lower qualifies a name or moves a switch.
    pub(super) fn replaced(&self, expr: &Expr) -> bool {
        match expr {
            Expr::Name(name, _) => {
                self.slot(name).is_none()
                    && !matches!(self.classes.find_field(self.class, name), Ok(Some(_)))
            }
            // The switch on the position of a string's label.
            Expr::Switch(switch) => {
                self.coverage_positions.iter().any(|p| p.0 == switch.offset)
            }
            _ => false,
        }
    }

    /// The role of `kept`, which Lower leaves of `expr`.
    pub(super) fn kept_role(
        &self,
        role: CoverageRole,
        expr: &Expr,
        kept: &Expr,
        at: Option<usize>,
    ) -> CoverageRole {
        let end = || {
            let coverage = self.coverage()?;
            let key = kept.coverage_key(at.unwrap_or(usize::MAX));
            if !role.grouped && coverage.sites.groups.contains_key(&key) {
                return None;
            }
            let key = expr.coverage_key(usize::MAX);
            let parentheses = role.grouped.then(|| coverage.sites.groups.contains_key(&key));
            let end = role.end.unwrap_or_else(|| {
                parentheses.unwrap_or(true).then(|| self.replaced_end(expr, None, role.grouped))?
            });
            Some(end)
        };
        if role.flags == 0 { role } else { CoverageRole { end: end(), ..role } }
    }

    /// The range of a condition that Lower gives the `end` of the tree it was in.
    fn kept_range(&self, expr: &Expr, at: Option<usize>, end: Option<u32>) -> Option<(u32, u32)> {
        let (start, own) = self.merged_range(expr, at, false)?;
        Some((start?, end.or(own)?))
    }

    /// Covers the `goto` of a condition that Lower or Gen decides.
    pub(super) fn cover_lowered(
        &mut self,
        start: CoverageStart,
        mut expr: &Expr,
        mut at: Option<usize>,
        when_true: bool,
        jumps: &[usize],
        mut role: CoverageRole,
    ) {
        if role.flags == 0 {
            return;
        }
        while let Some(kept) = self.kept_arm(expr) {
            at = match expr {
                Expr::And(_, b, site) | Expr::Or(_, b, site) if std::ptr::eq(kept, &**b) => {
                    Some(site.right)
                }
                Expr::And(_, _, site) | Expr::Or(_, _, site) => Some(site.left),
                Expr::Conditional(_, yes, _, site) => {
                    Some(site.arms[usize::from(!std::ptr::eq(kept, &**yes))].value)
                }
                _ => None,
            };
            role = self.kept_role(role, expr, kept, at);
            expr = kept;
        }
        self.cover_condition(start, expr, at, when_true, jumps, role);
    }

    pub(super) fn cover_condition(
        &mut self,
        start: CoverageStart,
        expr: &Expr,
        at: Option<usize>,
        when_true: bool,
        jumps: &[usize],
        role: CoverageRole,
    ) {
        let marked = self.coverage_arm.take();
        if role.flags == 0 {
            return;
        }
        let end = self.code.position();
        let mut jump = jumps.iter().copied().find(|jump| jump + 3 == end);
        // The jump of the left operand is the last if the right one always holds.
        if let Expr::And(_, last, site) | Expr::Or(_, last, site) = expr
            && matches!(self.lowered_condition(last, Some(site.right)), Ok(Some(value)) if value != when_true)
        {
            jump = None;
        }
        let range = match role.end {
            Some(end) => self.kept_range(expr, at, end),
            None => self.expression_range(expr, at, role.grouped, false),
        };
        let captures = self.coverage_captures - start.captures;
        let range = range.map(|range| self.merge_captures(captures, range));
        self.code.cover(start.at, jump.unwrap_or(end), range, role.flags);
        if let Some(jump) = jump
            && role.marks
        {
            let flags = if when_true { 0x80 } else { 0x100 };
            self.code.cover(jump, end, marked.map(Into::into).or(range), flags);
        }
    }
}
