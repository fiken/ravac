use super::*;
use crate::constant::Constant;

#[derive(Clone)]
pub(super) enum YieldContext {
    Standalone,
    Assignment(Type),
    ReturnEvidence,
}

pub(super) struct YieldTarget {
    slot: usize,
    context: YieldContext,
    exits: Vec<YieldExit>,
    state: Option<FinalAssignments>,
    resources: usize,
}

struct YieldExit {
    jump: usize,
    ty: Type,
    int_constant: Option<i32>,
}

fn switch_result(classes: &Classes<'_>, exits: &[YieldExit]) -> Result<Type> {
    let first = &exits
        .first()
        .ok_or("switch expression has no yielding arm")?
        .ty;
    if exits.iter().all(|exit| exit.ty == *first) {
        return Ok(first.clone());
    }
    let primitives: Vec<_> = exits
        .iter()
        .map(|e| conversions::unboxed(&e.ty).unwrap_or_else(|| e.ty.clone()))
        .collect();
    if primitives.iter().all(|t| *t == Type::Boolean) {
        return Ok(Type::Boolean);
    }
    if primitives.iter().all(Type::numeric) {
        for ty in [Type::Double, Type::Float, Type::Long] {
            if primitives.contains(&ty) {
                return Ok(ty);
            }
        }
        for ty in [Type::Char, Type::Short, Type::Byte] {
            if primitives.contains(&ty)
                && primitives.iter().zip(exits).all(|(t, e)| {
                    t == &ty
                        || *t == Type::Byte && ty == Type::Short
                        || e.int_constant.is_some_and(|n| match ty {
                            Type::Char => u16::try_from(n).is_ok(),
                            Type::Short => i16::try_from(n).is_ok(),
                            _ => i8::try_from(n).is_ok(),
                        })
                })
            {
                return Ok(ty);
            }
        }
        return Ok(Type::Int);
    }
    let boxed: Vec<_> = exits
        .iter()
        .filter(|e| e.ty != Type::Null)
        .map(|e| {
            conversions::wrapper(&e.ty)
                .map_or_else(|| e.ty.clone(), |(n, _)| Type::Object(n.into()))
        })
        .collect();
    generics::common_reference_type(classes, &boxed)
        .ok_or_else(|| "cannot determine switch result type".into())
}

#[derive(Hash, Eq, PartialEq)]
enum Key {
    Null,
    Integer(i32),
    Text(String),
    Enum(String),
}

#[derive(Default)]
struct Arm {
    jumps: Vec<usize>,
    bindings: Vec<(String, Type, bool)>,
}

struct Dispatch {
    groups: Vec<Arm>,
    unmatched: Option<usize>,
    exhaustive: bool,
    enhanced: bool,
}

fn merge_state(join: &mut Option<FinalAssignments>, state: &FinalAssignments) {
    if let Some(previous) = join {
        previous.merge(state.clone());
    } else {
        *join = Some(state.clone());
    }
}

impl Context<'_, '_> {
    fn covered_by_patterns(
        &self,
        class: &Class,
        cases: &HashSet<String>,
        path: &mut HashSet<String>,
    ) -> Result<bool> {
        for name in cases {
            if self.classes.is_subtype(&class.name, name)? {
                return Ok(true);
            }
        }
        let Sealing::Sealed(children) = &class.sealing else {
            return Ok(false);
        };
        if !path.insert(class.name.clone()) {
            return Err("cyclic sealed hierarchy".into());
        }
        for child in children {
            if !self.covered_by_patterns(self.classes.get(child)?, cases, path)? {
                path.remove(&class.name);
                return Ok(false);
            }
        }
        path.remove(&class.name);
        Ok(!children.is_empty())
    }
    fn case_key(&self, selector: &Type, label: &CaseLabel) -> Result<Key> {
        let value = match label {
            CaseLabel::Default | CaseLabel::Pattern(..) => unreachable!(),
            CaseLabel::Value(Expr::Null) if selector.reference() => return Ok(Key::Null),
            CaseLabel::Value(value) => value,
        };
        if let Type::Object(owner) = selector
            && self.classes.get(owner)?.flags & ENUM != 0
        {
            let name = match value {
                Expr::Name(name, _) => name,
                Expr::Field(base, name, _)
                    if self.classes.release >= 21
                        && self
                            .class_qualifier(base)?
                            .is_some_and(|c| &c.name == owner) =>
                {
                    name
                }
                _ => return Err("expected enum constant".into()),
            };
            if self
                .classes
                .get(owner)?
                .fields
                .iter()
                .any(|f| &f.name == name && f.flags & ENUM != 0)
            {
                return Ok(Key::Enum(name.clone()));
            }
            return Err(format!("unknown enum constant {owner}.{name}"));
        }
        let constant = if let Expr::Char(n) = value {
            Some(Constant::Int(i32::from(*n)))
        } else {
            self.constant(value)?
        };
        let primitive = conversions::unboxed(selector);
        if primitive == Some(Type::Int)
            && !matches!(value, Expr::Int(_))
            && self.type_probe(&mut Pool::default()).expr(value)? != Type::Int
        {
            return Err("Integer selector requires an int constant".into());
        }
        let selector = primitive.as_ref().unwrap_or(selector);
        match (selector, constant) {
            (Type::Object(n), Some(Constant::Text(s))) if n == "java/lang/String" => {
                Ok(Key::Text(s))
            }
            (Type::Int | Type::Short | Type::Char | Type::Byte, Some(Constant::Int(i))) => {
                let valid = match selector {
                    Type::Short => i16::try_from(i).is_ok(),
                    Type::Byte => i8::try_from(i).is_ok(),
                    Type::Char => u16::try_from(i).is_ok(),
                    _ => true,
                };
                if valid {
                    Ok(Key::Integer(i))
                } else {
                    Err("case value outside selector range".into())
                }
            }
            _ => Err("unsupported case label for selector type".into()),
        }
    }

    fn case_jump(&mut self, key: &Key, slot: usize, ty: &Type) -> Result<usize> {
        self.code.load(slot, ty)?;
        Ok(match key {
            Key::Null => self.code.jump(0xc6, -1),
            Key::Integer(n) => {
                self.convert(ty, &Type::Int)?;
                self.code.integer(*n, self.pool);
                self.code.jump(0x9f, -2)
            }
            Key::Text(s) => {
                self.code.indexed(0x13, self.pool.string(s), 1);
                self.code.op(0x5f, 0);
                let equals =
                    self.pool
                        .method("java/lang/String", "equals", "(Ljava/lang/Object;)Z");
                self.code.indexed(0xb6, equals, -1);
                self.code.jump(0x9a, -1)
            }
            Key::Enum(name) => {
                let owner = self.object(ty.clone())?;
                let field = self.pool.field(&owner.name, name, &ty.descriptor());
                self.code.indexed(0xb2, field, 1);
                self.code.jump(0xa5, -2)
            }
        })
    }

    fn switch_dispatch(
        &mut self,
        switch: &Switch,
        selector: &Expr,
        slot: usize,
        ty: &Type,
    ) -> Result<Dispatch> {
        let mut seen = HashSet::new();
        let mut default = None;
        let mut groups = vec![];
        let mut total_pattern = false;
        let mut coverage = HashSet::new();
        let mut dominating_types = Vec::new();
        let handles_null = switch
            .groups
            .iter()
            .flat_map(|g| &g.labels)
            .any(|l| matches!(l, CaseLabel::Value(Expr::Null)));
        let patterns = switch
            .groups
            .iter()
            .any(|g| matches!(g.labels.first(), Some(CaseLabel::Pattern(_))));
        let primitive = conversions::unboxed(ty).filter(|p| {
            !patterns && matches!(p, Type::Int | Type::Short | Type::Byte | Type::Char)
        });
        let mut null_jump = None;
        if ty.reference() && handles_null {
            null_jump = Some(self.case_jump(&Key::Null, slot, ty)?);
        } else if ty.reference() && primitive.is_none() {
            self.code.load(slot, ty)?;
            let require = self.pool.method(
                "java/util/Objects",
                "requireNonNull",
                "(Ljava/lang/Object;)Ljava/lang/Object;",
            );
            self.code.indexed(0xb8, require, 0);
            self.code.op(0x57, -1);
        }
        let (comparison_slot, comparison_type) = if let Some(primitive) = &primitive {
            self.code.load(slot, ty)?;
            self.convert(ty, primitive)?;
            let temp = self.local_slots();
            self.code.store(temp, primitive)?;
            (temp, primitive)
        } else {
            (slot, ty)
        };
        for (index, group) in switch.groups.iter().enumerate() {
            let mut arm = Arm::default();
            let previous_types = dominating_types.len();
            let mut unconditional = true;
            for (label_index, label) in group.labels.iter().enumerate() {
                if matches!(label, CaseLabel::Default) {
                    if default.replace(index).is_some() {
                        return Err("duplicate default".into());
                    }
                    continue;
                }
                if let CaseLabel::Pattern(pattern) = label {
                    let scope = self.locals.len();
                    let (pattern_type, mut misses, covers_type) = match pattern {
                        ComponentPattern::Bind(local) => {
                            let target = local.ty.as_ref().ok_or("expected a type pattern")?;
                            if !reference_cast(self.classes, ty, target)? {
                                return Err("incompatible switch pattern".into());
                            }
                            (
                                target,
                                vec![self.pattern_jump(selector, target, &local.name)?],
                                true,
                            )
                        }
                        ComponentPattern::Record(target, components) => {
                            let (misses, covers) =
                                self.record_case(selector, target, components)?;
                            (target, misses, covers)
                        }
                    };
                    for prior in &dominating_types {
                        if assignable(self.classes, pattern_type, prior)? {
                            return Err("dominated switch pattern".into());
                        }
                    }
                    if group.labels.len() > 1 {
                        self.truncate_locals(scope);
                    }
                    if let Some(guard) = &group.guard {
                        if label_index + 1 == group.labels.len() {
                            self.land_all(std::mem::take(&mut arm.jumps))?;
                            misses.extend(self.condition_jumps(guard, false)?.jumps);
                        }
                        unconditional = match self.constant(guard)? {
                            Some(Constant::Bool(false)) => return Err("false switch guard".into()),
                            Some(Constant::Bool(true)) => true,
                            _ => false,
                        };
                    }
                    if unconditional && covers_type {
                        coverage.insert(
                            pattern_type
                                .class_name()
                                .ok_or("expected reference pattern")?
                                .into_owned(),
                        );
                    }
                    if matches!(pattern, ComponentPattern::Bind(_)) {
                        total_pattern |=
                            unconditional && assignable(self.classes, ty, pattern_type)?;
                        dominating_types.push(pattern_type.clone());
                    }
                    arm.jumps.push(self.code.jump(0xa7, 0));
                    arm.bindings = self
                        .locals
                        .drain(scope..)
                        .map(|(name, ty)| {
                            let readonly = self.final_locals.contains_key(&name);
                            (name, ty, readonly)
                        })
                        .collect();
                    self.land_all(misses)?;
                    continue;
                }
                let key = self.case_key(ty, label)?;
                let jump = if key == Key::Null {
                    null_jump.take().ok_or("duplicate null label")?
                } else {
                    self.case_jump(&key, comparison_slot, comparison_type)?
                };
                arm.jumps.push(jump);
                if !seen.insert(key) {
                    return Err("duplicate switch label".into());
                }
            }
            if !unconditional {
                dominating_types.truncate(previous_types);
            }
            groups.push(arm);
        }
        if total_pattern && default.is_some() {
            return Err("unconditional pattern and default in the same switch".into());
        }
        let legacy_selector = match ty {
            Type::Object(n) => {
                n == "java/lang/String"
                    || self.classes.get(n)?.flags & ENUM != 0
                    || matches!(
                        conversions::unboxed(ty),
                        Some(Type::Int | Type::Char | Type::Byte | Type::Short)
                    )
            }
            t => !t.reference(),
        };
        let enhanced = handles_null || patterns || !legacy_selector;
        let exhaustive = default.is_some()
            || total_pattern
            || if let Type::Object(owner) | Type::Parameterized(owner, _) = ty {
                let class = self.classes.get(owner)?;
                (class.flags & ENUM != 0
                    && class
                        .fields
                        .iter()
                        .filter(|f| f.flags & ENUM != 0)
                        .all(|f| seen.contains(&Key::Enum(f.name.clone()))))
                    || (patterns
                        && self.covered_by_patterns(class, &coverage, &mut HashSet::new())?)
            } else {
                false
            };
        let unmatched = if let Some(index) = default {
            groups[index].jumps.push(self.code.jump(0xa7, 0));
            None
        } else {
            Some(self.code.jump(0xa7, 0))
        };
        Ok(Dispatch {
            groups,
            unmatched,
            exhaustive,
            enhanced,
        })
    }

    pub(super) fn emit_yield(&mut self, expr: &Expr) -> Result<()> {
        let entry = self
            .yields
            .last()
            .ok_or("yield outside switch expression")?;
        if entry.resources != self.resources.len() {
            return Err("yield across a cleanup scope is unsupported".into());
        }
        let slot = entry.slot;
        let standalone = !matches!(entry.context, YieldContext::Assignment(_));
        let ty = match entry.context.clone() {
            YieldContext::Assignment(expected) => {
                self.checked_assignment(expr, &expected)?;
                expected
            }
            YieldContext::ReturnEvidence => self.probe_return(expr)?,
            YieldContext::Standalone => self.expr(expr)?,
        };
        if ty == Type::Void {
            return Err("switch expression arm must produce a value".into());
        }
        let int_constant = if ty == Type::Int && standalone {
            match self.constant(expr)? {
                Some(Constant::Int(n)) => Some(n),
                _ => None,
            }
        } else {
            None
        };
        let entry = self.yields.last_mut().unwrap();
        self.code.store(slot, &ty)?;
        entry.exits.push(YieldExit {
            jump: self.code.jump(0xa7, 0),
            ty,
            int_constant,
        });
        merge_state(&mut entry.state, &self.finals);
        Ok(())
    }

    pub(super) fn switch_statement(&mut self, switch: &Switch) -> Result<bool> {
        self.switch_body(switch, None).map(|(_, falls)| falls)
    }
    pub(super) fn switch_value(&mut self, switch: &Switch, context: YieldContext) -> Result<Type> {
        self.switch_body(switch, Some(context))?
            .0
            .ok_or_else(|| "switch expression has no result".into())
    }
    fn enter_case(&mut self, base: usize, arm: Arm, falls: bool) -> Result<()> {
        if falls && !arm.bindings.is_empty() {
            return Err("cannot fall through to a pattern binding".into());
        }
        let shared = self.locals.split_off(base);
        let first_slot = self.local_slots();
        let fallthrough = (falls && !shared.is_empty()).then(|| self.code.jump(0xa7, 0));
        self.locals
            .extend(arm.bindings.iter().map(|(n, t, _)| (n.clone(), t.clone())));
        self.land_all(arm.jumps)?;
        self.truncate_locals(base);
        if !shared.is_empty() {
            // Dispatch placed pattern bindings immediately after the selector.
            let width: usize = shared.iter().map(|(_, t)| t.width() as usize).sum();
            let mut end = first_slot
                + arm
                    .bindings
                    .iter()
                    .map(|(_, t, _)| t.width() as usize)
                    .sum::<usize>();
            for (_, ty, _) in arm.bindings.iter().rev() {
                end -= ty.width() as usize;
                self.code.load(end, ty)?;
                self.code.store(end + width, ty)?;
            }
            let mut slot = first_slot;
            for (_, ty) in &shared {
                self.code.default_value(ty);
                self.code.store(slot, ty)?;
                slot += ty.width() as usize;
            }
            self.locals.extend(shared);
        }
        for (name, ty, readonly) in arm.bindings {
            let slot = self.declare(&name, &ty)?;
            if self.classes.debug.vars {
                self.code.start_local(self.locals.len(), slot, &name, &ty);
            }
            if readonly {
                self.final_locals.insert(
                    name.clone(),
                    (self.loops.len(), AssignmentError::FinalLocal),
                );
                self.finals.local_writes.insert(name);
            }
        }
        if let Some(jump) = fallthrough {
            self.land(jump)?;
        }
        Ok(())
    }

    fn switch_body(
        &mut self,
        switch: &Switch,
        context: Option<YieldContext>,
    ) -> Result<(Option<Type>, bool)> {
        let expression = context.is_some();
        if !self.code.empty_stack() {
            return Err("switch requires an empty operand stack".into());
        }
        let scope = self.locals.len();
        let ty = self.expr(&switch.selector)?;
        if !ty.reference() && !matches!(ty, Type::Int | Type::Short | Type::Byte | Type::Char) {
            return Err("invalid switch selector".into());
        }
        let selector_name = format!("<switch:{scope}>");
        let slot = self.declare(&selector_name, &ty)?;
        self.code.store(slot, &ty)?;
        let dispatch = self.switch_dispatch(switch, &Expr::Name(selector_name, None), slot, &ty)?;
        if !expression {
            self.breaks.push(self.jump_target());
        }
        if (expression || dispatch.enhanced) && !dispatch.exhaustive {
            return Err("switch is not exhaustive".into());
        }
        if let Some(context) = context {
            self.yields.push(YieldTarget {
                slot,
                context,
                exits: vec![],
                state: None,
                resources: self.resources.len(),
            });
        }
        let before = std::mem::replace(&mut self.conditional, true);
        let initial = self.finals.clone();
        let mut direct = initial.clone();
        let mut exits = vec![];
        let mut joined = None;
        let mut falls = false;
        for (group, arm) in switch.groups.iter().zip(dispatch.groups) {
            if falls {
                self.finals.merge(direct.clone());
            } else {
                self.finals = direct.clone();
            }
            let previous = self.locals.len();
            self.enter_case(scope + 1, arm, falls)?;
            if group.arrow {
                falls = self.block(&group.body)?;
                self.truncate_locals(previous);
            } else {
                falls = self.statements(&group.body)?;
                let mut keep = previous;
                for stmt in group.body.iter().flat_map(|stmt| match &stmt.kind {
                    Stmt::Locals(items) => items.as_slice(),
                    _ => std::slice::from_ref(stmt),
                }) {
                    if let Stmt::Local(local, init) = &stmt.kind {
                        direct.unassigned.insert(local.name.clone());
                        if init.is_some() {
                            direct.local_writes.insert(local.name.clone());
                        }
                        let index = self.locals[keep..]
                            .iter()
                            .position(|(n, _)| n == &local.name)
                            .ok_or("missing case local")?
                            + keep;
                        for (i, (name, _)) in self.locals[keep..index].iter_mut().enumerate() {
                            *name = format!("<case-slot:{}>", keep + i);
                        }
                        keep = index + 1;
                    }
                }
                self.truncate_locals(keep);
            }
            if falls && group.arrow {
                if expression {
                    return Err("switch arm can finish without yielding a value".into());
                }
                merge_state(&mut joined, &self.finals);
                exits.push(self.code.jump(0xa7, 0));
                falls = false;
            }
        }
        if falls {
            if expression {
                return Err("switch expression can finish without yielding a value".into());
            }
            merge_state(&mut joined, &self.finals);
        }
        self.close_local_annotations(scope + 1)?;
        self.truncate_locals(scope + 1);
        if let Some(edge) = dispatch.unmatched {
            if expression || dispatch.enhanced {
                if falls {
                    exits.push(self.code.jump(0xa7, 0));
                }
                self.land(edge)?;
                let (name, constructor, args) = if self.classes.release < 21 {
                    ("java/lang/IncompatibleClassChangeError", "()V", 0)
                } else {
                    (
                        "java/lang/MatchException",
                        "(Ljava/lang/String;Ljava/lang/Throwable;)V",
                        2,
                    )
                };
                self.code.indexed(0xbb, self.pool.class(name), 1);
                self.code.op(0x59, 1);
                for _ in 0..args {
                    self.code.op(0x01, 1);
                }
                self.code.indexed(
                    0xb7,
                    self.pool.method(name, "<init>", constructor),
                    -1 - args,
                );
                self.code.op(0xbf, -1);
            } else {
                exits.push(edge);
                merge_state(&mut joined, &initial);
            }
        }
        self.conditional = before;
        self.truncate_locals(scope);
        if expression {
            let target = self.yields.pop().unwrap();
            let result = switch_result(self.classes, &target.exits)?;
            let mut done = vec![];
            for exit in target.exits {
                if exit.ty == result
                    || exit.ty.reference()
                        && result.reference()
                        && assignable(self.classes, &exit.ty.erased(), &result.erased())?
                    || exit.ty.numeric()
                        && result.numeric()
                        && exit.ty.numeric_kind() == result.numeric_kind()
                {
                    done.push(exit.jump);
                    continue;
                }
                self.locals
                    .push((format!("<yield:{scope}>"), exit.ty.clone()));
                self.land(exit.jump)?;
                self.code.load(slot, &exit.ty)?;
                self.convert(&exit.ty, &result)?;
                self.code.store(slot, &result)?;
                self.locals.pop();
                done.push(self.code.jump(0xa7, 0));
            }
            self.locals
                .push((format!("<switch-result:{scope}>"), result.clone()));
            self.land_all(done)?;
            self.code.load(slot, &result)?;
            self.locals.pop();
            self.finals = target.state.unwrap();
            Ok((Some(result), true))
        } else {
            self.land_all(exits)?;
            let continues = joined.is_some();
            self.finals = joined.unwrap_or(initial);
            Ok((None, self.finish_break_target(continues)?))
        }
    }
}
