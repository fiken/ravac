//! javac's `TransPatterns.processCases`: consecutive record cases whose unrolled guards start
//! with the same component test share one label, and a nested `typeSwitch` on that component
//! selects among them. A failed nested case restarts the nested switch; its default restarts the
//! enclosing one after the shared label.

use super::patterns::ComponentType;
use super::*;
use crate::classfile::{PrimitiveLabel, SwitchEdge};

/// One test of an unrolled record guard: `source.component() instanceof label`.
#[derive(Clone)]
pub(super) struct MergeCheck {
    /// Path of the record whose accessor reads the component.
    source: Vec<usize>,
    component: usize,
    /// Where the component's pattern starts.
    start: usize,
    /// The accessor's value, after javac's cast to the erased component type.
    cast: Type,
    /// The erased pattern type.
    label: Type,
    nullable: bool,
    /// Whether the test also takes null and any other value as the last case of a nested switch.
    unconditional: bool,
    /// Hoisting key of the binding, `None` for an any pattern.
    key: Option<usize>,
    record: bool,
    unnamed: bool,
    primitive: bool,
}

impl MergeCheck {
    pub(super) fn path(&self) -> Vec<usize> {
        let mut path = self.source.clone();
        path.push(self.component);
        path
    }
}

pub(super) enum MergeNode {
    Single(usize),
    Merged(Vec<usize>, Vec<MergeNode>),
}

#[derive(Clone, Copy)]
pub(super) struct NestedTail {
    unconditional: bool,
    /// No default that restarts the enclosing switch.
    total: bool,
    /// A guard or later component can reject a null match.
    retry_null: bool,
}

pub(super) enum MergeEvent {
    /// Binds the shared record of a top-level merged case.
    Top,
    /// Starts the nested switch at `level`, with each case's label type.
    Open(usize, Vec<Type>, NestedTail),
    /// Enters case `number` of the nested switch at `level` and binds its label.
    Case(usize, usize),
    /// Ends the nested switch at `level` with its default case.
    Close(usize),
}

#[derive(Default)]
pub(super) struct GroupSchedule {
    pub(super) before: Vec<MergeEvent>,
    pub(super) after: Vec<MergeEvent>,
    /// Checks the enclosing nested switches consumed.
    pub(super) depth: usize,
    /// The group continues a top-level merged case.
    pub(super) continues: bool,
}

pub(super) struct MergePlan {
    pub(super) nodes: Vec<MergeNode>,
    pub(super) checks: HashMap<usize, Vec<MergeCheck>>,
    /// Groups with a `when` guard.
    pub(super) guarded: Vec<bool>,
}

pub(super) struct NestedLevel {
    /// javac's position for the nested switch.
    site: usize,
    /// Where it last was when it translated the label of the current case.
    label_site: usize,
    temp: usize,
    ty: Type,
    index: usize,
    restart: usize,
    cases: Vec<Vec<SwitchEdge>>,
    defaults: Vec<SwitchEdge>,
    exhausted: Option<usize>,
    base: usize,
    dispatch: usize,
    outer: usize,
    current: usize,
    pub(super) restarted: bool,
    /// Has no default that restarts.
    total: bool,
}

#[derive(Default)]
pub(super) struct MergeState {
    pub(super) levels: Vec<NestedLevel>,
    /// Where `TransPatterns` is when it merges the cases of the switch.
    pub(super) site: usize,
    /// Where the record pattern of the top-level merged case starts.
    top_site: usize,
    /// Locals before the top-level merged case.
    pub(super) previous: usize,
    pub(super) top_restarted: bool,
}

impl MergeState {
    /// The innermost nested switch's index, restart and current case.
    pub(super) fn innermost(&self) -> Option<((usize, usize), i32)> {
        self.levels
            .last()
            .map(|level| ((level.index, level.restart), level.current as i32))
    }

    pub(super) fn innermost_site(&self) -> usize {
        self.levels.last().map_or(self.site, |level| level.site)
    }
}

impl MergePlan {
    pub(super) fn merges(&self) -> bool {
        self.nodes
            .iter()
            .any(|n| matches!(n, MergeNode::Merged(..)))
    }

    /// Groups after the first of each top-level merged case.
    pub(super) fn continued(&self) -> Vec<usize> {
        self.nodes
            .iter()
            .filter_map(|n| match n {
                MergeNode::Merged(groups, _) => Some(&groups[1..]),
                MergeNode::Single(_) => None,
            })
            .flatten()
            .copied()
            .collect()
    }

    pub(super) fn schedules(&self, count: usize) -> Vec<GroupSchedule> {
        let mut out: Vec<GroupSchedule> = (0..count).map(|_| GroupSchedule::default()).collect();
        for node in &self.nodes {
            if let MergeNode::Merged(groups, children) = node {
                out[groups[0]].before.push(MergeEvent::Top);
                for &g in &groups[1..] {
                    out[g].continues = true;
                }
                self.schedule_level(children, 1, &mut out);
            }
        }
        out
    }

    fn schedule_level(&self, nodes: &[MergeNode], level: usize, out: &mut [GroupSchedule]) {
        let first = |node: &MergeNode| match node {
            MergeNode::Single(g) => *g,
            MergeNode::Merged(groups, _) => groups[0],
        };
        let last = |node: &MergeNode| match node {
            MergeNode::Single(g) => *g,
            MergeNode::Merged(groups, _) => *groups.last().unwrap(),
        };
        let labels = nodes
            .iter()
            .map(|n| self.checks[&first(n)][level - 1].label.clone())
            .collect();
        let tail = nodes.last().unwrap();
        let unconditional = self.checks[&first(tail)][level - 1].unconditional;
        // javac's processCases adds no continuing default after an unconditional last case
        // without a guard of its own.
        let guarded = match tail {
            MergeNode::Merged(..) => true,
            MergeNode::Single(g) => self.guarded[*g] || self.checks[g].len() > level,
        };
        let retry_null = unconditional && match tail {
            MergeNode::Merged(..) => true,
            MergeNode::Single(g) => self.guarded[*g]
                || self.checks[g][level..].iter().any(|c| !c.unconditional),
        };
        let tail = NestedTail { unconditional, total: unconditional && !guarded, retry_null };
        out[first(&nodes[0])].before.push(MergeEvent::Open(level, labels, tail));
        for (number, node) in nodes.iter().enumerate() {
            out[first(node)]
                .before
                .push(MergeEvent::Case(level, number));
            match node {
                MergeNode::Single(g) => out[*g].depth = level,
                MergeNode::Merged(_, children) => self.schedule_level(children, level + 1, out),
            }
        }
        out[last(nodes.last().unwrap())]
            .after
            .push(MergeEvent::Close(level));
    }

    /// The hoisting keys javac's `ReplaceVar` replaces with the first case's label binding.
    pub(super) fn unified(&self, records: &HashMap<usize, usize>) -> Vec<(usize, usize)> {
        let mut pairs = vec![];
        for node in &self.nodes {
            if let MergeNode::Merged(groups, children) = node {
                for &g in &groups[1..] {
                    pairs.push((records[&g], records[&groups[0]]));
                }
                self.unified_level(children, 1, &mut pairs);
            }
        }
        pairs
    }

    fn unified_level(&self, nodes: &[MergeNode], level: usize, pairs: &mut Vec<(usize, usize)>) {
        for node in nodes {
            if let MergeNode::Merged(groups, children) = node {
                let key = |g: &usize| self.checks[g][level - 1].key.unwrap();
                for g in &groups[1..] {
                    pairs.push((key(g), key(&groups[0])));
                }
                self.unified_level(children, level + 1, pairs);
            }
        }
    }

    pub(super) fn run_of(&self, group: usize) -> Option<&[usize]> {
        self.nodes.iter().find_map(|n| match n {
            MergeNode::Merged(groups, _) if groups.contains(&group) => Some(groups.as_slice()),
            _ => None,
        })
    }
}

/// Whether statements complete normally, where that is evident without flow analysis.
pub(super) fn completes_normally(statements: &[Statement]) -> Option<bool> {
    let Some(last) = statements.last() else {
        return Some(true);
    };
    match &last.kind {
        Stmt::Return { .. }
        | Stmt::Throw(_)
        | Stmt::Break(_)
        | Stmt::Continue(_)
        | Stmt::Yield { .. } => Some(false),
        Stmt::Eval(_)
        | Stmt::Assign(..)
        | Stmt::Local(..)
        | Stmt::Locals(_)
        | Stmt::Empty
        | Stmt::Assert(..) => Some(true),
        Stmt::Block(body, _) | Stmt::Synchronized(_, body, _) | Stmt::Resource(_, _, body, _) => {
            completes_normally(body)
        }
        Stmt::Try(body, catches, _) => {
            let mut falls = completes_normally(body)?;
            for handler in catches {
                falls |= completes_normally(&handler.body)?;
            }
            Some(falls)
        }
        Stmt::Finally(body, cleanup, _) => {
            Some(completes_normally(cleanup)? && completes_normally(body)?)
        }
        Stmt::If(_, yes, no, _) => match (completes_normally(yes)?, completes_normally(no)?) {
            (false, false) if !no.is_empty() => Some(false),
            _ => Some(true),
        },
        Stmt::Labeled(_, _, body) => completes_normally(body).filter(|&falls| falls),
        Stmt::For(body) => completes_normally(body),
        // A condition with a call or a pattern is not constant.
        Stmt::Loop(Some(test), ..) => test
            .any_operand(&|e| matches!(e, Expr::Matches(..) | Expr::Call(..)))
            .then_some(true),
        Stmt::ForEach(..) => Some(true),
        _ => None,
    }
}

fn single_record(group: &SwitchGroup) -> Option<&RecordPattern> {
    match group.labels.as_slice() {
        [CaseLabel::Pattern(Pattern::Record(record), _)] => Some(record),
        _ => None,
    }
}

impl Context<'_, '_> {
    /// The unrolled guard of a record pattern in javac's order: first-level component tests, then
    /// each nested record's guard. `None` where ravac does not merge the pattern.
    fn merge_checks(
        &mut self,
        record: &RecordPattern,
        path: &[usize],
        types: &HashMap<Vec<usize>, ComponentType>,
        out: &mut Vec<MergeCheck>,
    ) -> Result<bool> {
        let Some(declared) = record.ty.declared() else {
            return Ok(false);
        };
        let owner = self.object(declared.clone())?;
        let Some(components) = owner.components.as_deref() else {
            return Ok(false);
        };
        if components.len() != record.components.len() {
            return Ok(false);
        }
        let mut nested = vec![];
        for (i, child) in record.components.iter().enumerate() {
            let mut component = path.to_vec();
            component.push(i);
            let Some(types) = types.get(&component) else {
                return Ok(false);
            };
            let ty = types.erased.clone();
            let start = match child {
                Pattern::Record(inner) => inner.span.start,
                Pattern::Bind(local, _) => local.type_offset,
            };
            let (label, nullable, key, is_record, unnamed) = match child {
                Pattern::Record(inner) => {
                    let Some(inner_ty) = inner.ty.declared() else {
                        return Ok(false);
                    };
                    nested.push((i, &**inner));
                    (
                        inner_ty.erased(),
                        false,
                        Some(hoisting::record_key(inner)),
                        true,
                        false,
                    )
                }
                Pattern::Bind(local, _) => {
                    if local.any_pattern(self.classes.compiler_level) {
                        (ty.clone(), true, None, false, true)
                    } else {
                        let label = local
                            .binding_type()
                            .map(|t| t.erased())
                            .unwrap_or_else(|| types.inferred.clone());
                        let boxed = match types::wrapper(&label) {
                            Some((name, _)) => Type::Object(name.into()),
                            None => label.clone(),
                        };
                        // javac's `isSubtype`: a primitive component never accepts null.
                        let nullable =
                            ty.reference() && types::assignable(self.classes, &ty, &boxed)?;
                        (
                            label,
                            nullable,
                            Some(local.name_offset),
                            false,
                            local.name == "_",
                        )
                    }
                }
            };
            let primitive = !ty.reference() || !label.reference();
            let javac22 = self.classes.compiler_level >= 22;
            out.push(MergeCheck {
                source: path.to_vec(),
                component: i,
                start,
                primitive,
                unconditional: nullable || javac22 && primitive && ty == label,
                cast: types.value.clone(),
                label,
                nullable,
                key,
                record: is_record,
                unnamed,
            });
        }
        for (i, inner) in nested {
            let mut inner_path = path.to_vec();
            inner_path.push(i);
            if !self.merge_checks(inner, &inner_path, types, out)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// javac's `processCases` for a switch.
    pub(super) fn merge_plan(
        &mut self,
        switch: &Switch,
        selector: &Type,
    ) -> Result<MergePlan> {
        let mut checks = HashMap::default();
        let class = |index: usize| {
            let ty = single_record(switch.groups.get(index)?)?.ty.declared()?;
            ty.class_name()
        };
        for (index, group) in switch.groups.iter().enumerate() {
            let own = class(index);
            if own.is_none() || own != class(index.wrapping_sub(1)) && own != class(index + 1) {
                continue;
            }
            // An erroneous pattern does not merge.
            if let Some(record) = single_record(group)
                && let Ok(types) = self.record_component_types(selector, record)
            {
                let mut out = vec![];
                if self.merge_checks(record, &[], &types, &mut out)? {
                    checks.insert(index, out);
                }
            }
        }
        let groups: Vec<usize> = (0..switch.groups.len()).collect();
        let mut plan = MergePlan {
            nodes: vec![],
            checks,
            guarded: switch.groups.iter().map(|g| g.guard.is_some()).collect(),
        };
        plan.nodes = self.plan_level(switch, &plan, &groups, 0)?;
        Ok(plan)
    }

    fn plan_level(
        &self,
        switch: &Switch,
        plan: &MergePlan,
        groups: &[usize],
        level: usize,
    ) -> Result<Vec<MergeNode>> {
        let label_of = |g: usize| -> Option<Type> {
            if level == 0 {
                single_record(&switch.groups[g])
                    .and_then(|r| r.ty.declared())
                    .map(|t| t.erased())
            } else {
                Some(plan.checks[&g][level - 1].label.clone())
            }
        };
        // javac 22+ checks Flow's completion, which ignores the `break` after a rule.
        let javac22 = self.classes.compiler_level >= 22;
        // From 21.0.5 the next case must also reject null to share a component read.
        let separate_nullable =
            javac22 || crate::versions::jdk21_update(self.classes.compiler_level, 5);
        // The case's synthetic guard starts with a binding test. An unconditional last case of a
        // nested switch gets a `null` label too, so it merges no further.
        let candidate = |g: usize| -> Option<&MergeCheck> {
            let checks = plan.checks.get(&g)?;
            if level > 0 && groups.last() == Some(&g) && checks[level - 1].unconditional {
                return None;
            }
            checks.get(level).filter(|c| c.key.is_some())
        };
        let completes = |g: usize| -> Option<bool> {
            if !javac22 || level > 0 {
                Some(false)
            } else {
                completes_normally(&switch.groups[g].body)
            }
        };
        let unified = |check: &MergeCheck, of: usize| -> bool {
            check.source.is_empty()
                || plan.checks[&of][..level]
                    .iter()
                    .any(|c| c.record && c.path() == check.source)
        };
        let mut result = vec![];
        let mut accumulated: Vec<usize> = vec![];
        let mut previous_nullable = false;
        let mut previous_completes = Some(false);
        let resolve = |accumulated: &mut Vec<usize>, result: &mut Vec<MergeNode>| -> Result<()> {
            if accumulated.len() > 1 {
                let groups = std::mem::take(accumulated);
                let children = self.plan_level(switch, plan, &groups, level + 1)?;
                result.push(MergeNode::Merged(groups, children));
            } else {
                result.extend(accumulated.drain(..).map(MergeNode::Single));
            }
            Ok(())
        };
        for &g in groups {
            let current = candidate(g);
            let current_nullable = current.is_some_and(|c| c.nullable);
            let current_completes = completes(g);
            if accumulated.is_empty() {
                if current.is_some() {
                    accumulated.push(g);
                } else {
                    result.push(MergeNode::Single(g));
                }
            } else {
                let common = accumulated[0];
                let joins = current.is_some_and(|current| {
                    let first = &plan.checks[&common][level];
                    label_of(common) == label_of(g)
                        && (level == 0
                            || !javac22
                            || plan.checks[&common][level - 1].unnamed
                                == plan.checks[&g][level - 1].unnamed)
                        && !previous_nullable
                        && (!separate_nullable || !current_nullable)
                        && first.source == current.source
                        && first.component == current.component
                        && first.cast == current.cast
                        && unified(current, g)
                });
                // ravac does not translate labels that convert a primitive, or a body whose
                // completion is not evident.
                let translated = |g: usize| {
                    let (check, group) = (&plan.checks[&g][level], &switch.groups[g]);
                    (!check.primitive || check.cast == check.label)
                        && (group.arrow || completes_normally(&group.body) == Some(false))
                };
                if joins
                    && previous_completes == Some(false)
                    && current_completes == Some(false)
                    && translated(common)
                    && translated(g)
                {
                    accumulated.push(g);
                } else {
                    resolve(&mut accumulated, &mut result)?;
                    if current.is_some() {
                        accumulated.push(g);
                    } else {
                        result.push(MergeNode::Single(g));
                    }
                }
            }
            previous_nullable = current_nullable;
            previous_completes = current_completes;
        }
        resolve(&mut accumulated, &mut result)?;
        Ok(result)
    }

    /// Code before a merged group's own label: the shared records and nested switches it starts.
    pub(super) fn merge_before(
        &mut self,
        events: &[MergeEvent],
        checks: &[MergeCheck],
        record: &RecordPattern,
        state: &mut MergeState,
        (slot, selector): (usize, &Type),
    ) -> Result<()> {
        let mut bound = false;
        for event in events {
            if bound && self.code.wide() && matches!(event, MergeEvent::Open(..)) {
                // javac jumps on a match also without a test.
                let matched = self.code.jump(0xa7, 0);
                self.land_all(vec![matched])?;
            }
            bound = false;
            match event {
                MergeEvent::Top => {
                    let ty = record
                        .ty
                        .declared()
                        .ok_or("record case without a type")?
                        .erased();
                    let target = self
                        .hoisted_slot(hoisting::record_key(record))
                        .ok_or("merged case without a hoisted slot")?;
                    state.top_site = record.span.start;
                    self.source_line(Some(record.span.start));
                    self.code.load(slot, selector)?;
                    self.cast_case_selector(selector, &ty)?;
                    self.bind_merged(target, &ty)?;
                    bound = true;
                }
                MergeEvent::Open(level, labels, tail) => {
                    let check = &checks[level - 1];
                    let source = if check.source.is_empty() {
                        (
                            hoisting::record_key(record),
                            record.ty.declared().unwrap().erased(),
                            record.span.start,
                        )
                    } else {
                        let parent = checks
                            .iter()
                            .find(|c| c.record && c.path() == check.source)
                            .ok_or("merged check without its record")?;
                        (parent.key.unwrap(), parent.label.clone(), parent.start)
                    };
                    // javac merges the cases of a nested switch after the label two levels out.
                    let site = match level {
                        1 => state.site,
                        2 => state.top_site,
                        _ => state.levels[level - 3].label_site,
                    };
                    let shape = (&labels[..], *tail);
                    self.open_nested((*level, site), check, source, shape, state)?;
                }
                MergeEvent::Case(level, number) => {
                    let nested = &mut state.levels[level - 1];
                    nested.current = *number;
                    let edges = std::mem::take(&mut nested.cases[*number]);
                    let (temp, ty, dispatch) = (nested.temp, nested.ty.clone(), nested.dispatch);
                    self.truncate_locals(dispatch);
                    let locals = self.frame_locals();
                    self.code.land_switch(&edges, locals);
                    let check = &checks[level - 1];
                    // javac 22+ binds nothing to an unnamed variable.
                    if check.unnamed && self.classes.compiler_level >= 22 {
                        nested.label_site = nested.site;
                        continue;
                    }
                    nested.label_site = check.start;
                    self.source_line(Some(check.start));
                    let target = self
                        .hoisted_slot(check.key.ok_or("merged label without a binding")?)
                        .ok_or("merged label without a hoisted slot")?;
                    if ty.reference() && !check.label.reference() {
                        self.primitive_binding_value(temp, &ty, &check.label)?;
                    } else {
                        self.code.load(temp, &ty)?;
                        if !types::assignable(self.classes, &ty, &check.label)? {
                            self.checkcast(&check.label)?;
                        }
                    }
                    self.bind_merged(target, &check.label)?;
                    bound = true;
                }
                MergeEvent::Close(_) => unreachable!("close before a case"),
            }
        }
        Ok(())
    }

    fn bind_merged(&mut self, slot: usize, ty: &Type) -> Result<()> {
        self.code.store(slot, ty)?;
        self.pending_alias = Some(slot);
        self.push_local(&format!("<merged:{slot}>"), ty);
        Ok(())
    }

    fn box_merged(&mut self, ty: &Type) {
        if let Some((class, _)) = types::wrapper(ty) {
            let sig = format!("({})L{class};", ty.descriptor());
            self.code.indexed(
                0xb8,
                self.pool.method(class, "valueOf", &sig),
                1 - ty.width(),
            );
        }
    }

    fn open_nested(
        &mut self,
        (level, site): (usize, usize),
        check: &MergeCheck,
        (source_key, source_ty, accessor): (usize, Type, usize),
        (labels, NestedTail { unconditional, total, retry_null }): (&[Type], NestedTail),
        state: &mut MergeState,
    ) -> Result<()> {
        let base = self.locals.len();
        let source = self
            .hoisted_slot(source_key)
            .ok_or("merged source without a hoisted slot")?;
        let owner = self.object(source_ty.clone())?;
        let component = &owner
            .components
            .as_deref()
            .ok_or("merged source has no record components")?[check.component];
        let descriptor = format!("(){}", component.ty.descriptor());
        self.source_line(Some(site));
        self.code.load(source, &source_ty)?;
        self.source_line(Some(accessor));
        let start = self.code.position();
        self.code.indexed(
            0xb6,
            self.pool.method(&owner.name, &component.name, &descriptor),
            check.cast.width() - 1,
        );
        let end = self.code.position();
        if check.cast.descriptor() != component.ty.erased().descriptor() {
            self.checkcast(&check.cast)?;
        }
        // javac 22+ types the selector `Object` for targets before 23. javac 21 passes `Object` to
        // the bootstrap.
        let object = Type::Object("java/lang/Object".into());
        let javac22 = self.classes.compiler_level >= 22;
        let ty = if javac22 && self.classes.target_level < 23 {
            object.clone()
        } else {
            check.cast.clone()
        };
        let bootstrap = if javac22 {
            ty.descriptor()
        } else {
            object.descriptor()
        };
        if ty.reference() {
            self.box_merged(&check.cast);
        }
        let temp = self.declare(&format!("<merged-selector:{base}>"), &ty)?;
        self.code.store(temp, &ty)?;
        self.record_accessor_ranges(vec![(start, end)], base)?;
        self.source_line(Some(site));
        let index = self.declare(&format!("<merged-index:{base}>"), &Type::Int)?;
        self.code.op(0x03, 1);
        self.code.store(index, &Type::Int)?;
        let locals = self.frame_locals();
        let restart = self.code.mark(locals);
        // typeSwitch returns -1 for null regardless of the restart index.
        // A nullable final arm whose guard failed must reach the default
        // instead of repeatedly selecting that same arm.
        let exhausted = if retry_null && ty.reference() {
            self.code.load(index, &Type::Int)?;
            self.code.integer(labels.len() as i32, self.pool);
            Some(self.code.jump(0x9f, -2))
        } else {
            None
        };
        let boxed = |t: &Type| match types::wrapper(t) {
            Some((name, _)) => Type::Object(name.into()),
            None => t.clone(),
        };
        let mut pool_labels = vec![];
        for label in labels {
            if javac22 && !ty.reference() {
                let class = PrimitiveLabel::Class(label.descriptor());
                pool_labels.push(self.pool.primitive_label(class)?);
                continue;
            }
            let label = &boxed(label);
            let principal = if ty.reference() && types::assignable(self.classes, &ty, label)? {
                ty.clone()
            } else {
                label.clone()
            };
            let name = principal.class_name().ok_or("pattern requires a class")?;
            pool_labels.push(self.pool.class(&name));
        }
        let call = self
            .pool
            .switch_bootstrap("typeSwitch", &bootstrap, pool_labels)?;
        self.code.load(temp, &ty)?;
        let popped = if javac22 {
            ty.width()
        } else {
            self.box_merged(&ty);
            1
        };
        self.code.load(index, &Type::Int)?;
        self.code.invoke_dynamic(call, -popped);
        let cases = labels.len();
        let mut keys: Vec<(i32, usize)> = (0..cases).map(|i| (i as i32, i)).collect();
        keys.push((-1, if unconditional { cases - 1 } else { cases }));
        // javac 22+ turns an unconditional last case into the default if there is no other.
        let last_default = javac22 && total;
        if last_default {
            keys.remove(cases - 1);
        }
        let (edges, mut defaults) = self.code.integer_switch(&mut keys);
        let mut by_case: Vec<Vec<SwitchEdge>> = (0..=cases).map(|_| vec![]).collect();
        for (case, edge) in edges {
            by_case[case].push(edge);
        }
        let mut null = by_case.pop().unwrap();
        if last_default {
            by_case[cases - 1].append(&mut defaults);
        }
        null.append(&mut defaults);
        if total && !last_default {
            let locals = self.frame_locals();
            self.code.land_switch(&std::mem::take(&mut null), locals);
            self.throw_unmatched();
        }
        let outer = match state.levels.last() {
            Some(enclosing) => enclosing.current,
            None => usize::MAX,
        };
        state.levels.push(NestedLevel {
            site,
            label_site: site,
            temp,
            ty,
            index,
            restart,
            cases: by_case,
            defaults: null,
            exhausted,
            base,
            dispatch: self.locals.len(),
            outer,
            current: 0,
            restarted: false,
            total,
        });
        debug_assert_eq!(state.levels.len(), level);
        Ok(())
    }

    /// Code after a merged group's body: the default cases of the nested switches it ends.
    pub(super) fn merge_after(
        &mut self,
        events: &[MergeEvent],
        state: &mut MergeState,
        top: (i32, (usize, usize)),
    ) -> Result<()> {
        for event in events {
            let MergeEvent::Close(level) = event else {
                unreachable!("only closes follow a case");
            };
            debug_assert_eq!(state.levels.len(), *level);
            let nested = state.levels.pop().unwrap();
            self.truncate_locals(nested.dispatch);
            if nested.total {
                // The nested switch's endScopes fixes the position.
                self.code.fix_position();
                self.truncate_locals(nested.base);
                continue;
            }
            let locals = self.frame_locals();
            self.code.land_switch(&nested.defaults, locals);
            if let Some(jump) = nested.exhausted {
                self.land(jump)?;
            }
            let (number, (index, restart)) = match state.levels.last_mut() {
                Some(enclosing) => {
                    enclosing.restarted = true;
                    (nested.outer as i32, (enclosing.index, enclosing.restart))
                }
                None => {
                    state.top_restarted = true;
                    top
                }
            };
            self.source_line(Some(state.innermost_site()));
            self.code.integer(number + 1, self.pool);
            self.code.store(index, &Type::Int)?;
            self.source_line(Some(nested.site));
            self.code.goto(restart)?;
            if nested.restarted {
                self.code.fix_position();
            }
            self.truncate_locals(nested.base);
        }
        Ok(())
    }

    /// Paths of the checks the enclosing nested switches of a merged group consumed.
    pub(super) fn consumed_paths(checks: &[MergeCheck], depth: usize) -> Vec<Vec<usize>> {
        checks[..depth].iter().map(MergeCheck::path).collect()
    }
}
