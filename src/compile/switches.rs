use super::*;
use crate::constant::Constant;

pub(super) struct YieldTarget {
    slot: usize,
    expected: Option<Type>,
    result: Option<Type>,
    exits: Vec<usize>,
    state: Option<FinalAssignments>,
    resources: usize,
}

#[derive(Hash, Eq, PartialEq)]
enum Key {
    Null,
    Integer(i32),
    Text(String),
    Enum(String),
    Pattern(String),
}

struct Dispatch {
    groups: Vec<Vec<usize>>,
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
        cases: &HashSet<Key>,
        path: &mut HashSet<String>,
    ) -> Result<bool> {
        for key in cases {
            if let Key::Pattern(name) = key
                && self.classes.is_subtype(&class.name, name)?
            {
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
            CaseLabel::Default => unreachable!(),
            CaseLabel::Pattern(ty, _) => {
                let owner = self.object(ty.clone())?;
                if !selector.reference() || matches!(ty, Type::Parameterized(..)) {
                    return Err(
                        "type pattern requires a reference selector and a reifiable type".into(),
                    );
                }
                return Ok(Key::Pattern(owner.name.clone()));
            }
            CaseLabel::Value(Expr::Null) if selector.reference() => return Ok(Key::Null),
            CaseLabel::Value(value) => value,
        };
        if let Type::Object(owner) = selector
            && self.classes.get(owner)?.flags & ENUM != 0
        {
            let name = match value {
                Expr::Name(name) => name,
                Expr::Field(base, name)
                    if self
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
            Key::Pattern(name) => {
                self.code.indexed(0xc1, self.pool.class(name), 0);
                self.code.jump(0x9a, -1)
            }
        })
    }

    fn switch_dispatch(&mut self, switch: &Switch, slot: usize, ty: &Type) -> Result<Dispatch> {
        let mut seen = HashSet::new();
        let mut default = None;
        let mut groups = vec![];
        let mut total_pattern = false;
        let handles_null = switch
            .groups
            .iter()
            .flat_map(|g| &g.labels)
            .any(|l| matches!(l, CaseLabel::Value(Expr::Null)));
        if ty.reference() && !handles_null {
            self.code.load(slot, ty)?;
            let require = self.pool.method(
                "java/util/Objects",
                "requireNonNull",
                "(Ljava/lang/Object;)Ljava/lang/Object;",
            );
            self.code.indexed(0xb8, require, 0);
            self.code.op(0x57, -1);
        }
        for (index, group) in switch.groups.iter().enumerate() {
            let mut jumps = vec![];
            for label in &group.labels {
                if matches!(label, CaseLabel::Default) {
                    if default.replace(index).is_some() {
                        return Err("duplicate default".into());
                    }
                    continue;
                }
                let key = self.case_key(ty, label)?;
                if let CaseLabel::Pattern(pattern, _) = label {
                    if group.labels.len() != 1 {
                        return Err("pattern requires its own switch label".into());
                    }
                    total_pattern |= assignable(self.classes, ty, pattern)?;
                }
                jumps.push(self.case_jump(&key, slot, ty)?);
                if !seen.insert(key) {
                    return Err("duplicate switch label".into());
                }
            }
            groups.push(jumps);
        }
        let patterns = seen.iter().any(|k| matches!(k, Key::Pattern(_)));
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
                    || (patterns && self.covered_by_patterns(class, &seen, &mut HashSet::new())?)
            } else {
                false
            };
        let unmatched = if let Some(index) = default {
            groups[index].push(self.code.jump(0xa7, 0));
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
        let ty = if let Some(expected) = entry.expected.clone() {
            self.checked_assignment(expr, &expected)?;
            expected
        } else {
            self.expr(expr)?
        };
        if ty == Type::Void {
            return Err("switch expression arm must produce a value".into());
        }
        let entry = self.yields.last_mut().unwrap();
        let common = match entry.result.as_ref() {
            Some(old) if old == &ty || ty == Type::Null && old.reference() => old.clone(),
            None => ty.clone(),
            Some(Type::Null) if ty.reference() => ty.clone(),
            Some(_) => return Err("switch arms with differing types require a target type".into()),
        };
        entry.result = Some(common);
        self.code.store(slot, &ty)?;
        entry.exits.push(self.code.jump(0xa7, 0));
        merge_state(&mut entry.state, &self.finals);
        Ok(())
    }

    pub(super) fn switch_statement(&mut self, switch: &Switch) -> Result<bool> {
        self.switch_body(switch, false, None)
            .map(|(_, falls)| falls)
    }
    pub(super) fn switch_value(
        &mut self,
        switch: &Switch,
        expected: Option<&Type>,
    ) -> Result<Type> {
        self.switch_body(switch, true, expected)?
            .0
            .ok_or_else(|| "switch expression has no result".into())
    }
    fn switch_body(
        &mut self,
        switch: &Switch,
        expression: bool,
        expected: Option<&Type>,
    ) -> Result<(Option<Type>, bool)> {
        if !self.code.empty_stack() {
            return Err("switch requires an empty operand stack".into());
        }
        let scope = self.locals.len();
        let ty = self.expr(&switch.selector)?;
        if !ty.reference() && !matches!(ty, Type::Int | Type::Short | Type::Byte | Type::Char) {
            return Err("invalid switch selector".into());
        }
        let slot = self.declare(&format!("<switch:{scope}>"), &ty)?;
        self.code.store(slot, &ty)?;
        let dispatch = self.switch_dispatch(switch, slot, &ty)?;
        if !expression {
            self.breaks.push(self.jump_target());
        }
        if (expression || dispatch.enhanced) && !dispatch.exhaustive {
            return Err("switch is not exhaustive".into());
        }
        if expression {
            self.yields.push(YieldTarget {
                slot,
                expected: expected.cloned(),
                result: None,
                exits: vec![],
                state: None,
                resources: self.resources.len(),
            });
        }
        let before = std::mem::replace(&mut self.conditional, true);
        let initial = self.finals.clone();
        let mut exits = vec![];
        let mut joined = None;
        let mut falls = false;
        for (group, jumps) in switch.groups.iter().zip(dispatch.groups) {
            if falls {
                self.finals.merge(initial.clone());
            } else {
                self.finals = initial.clone();
            }
            self.land_all(jumps)?;
            if let [CaseLabel::Pattern(pattern, name)] = group.labels.as_slice() {
                self.code.load(slot, &ty)?;
                self.checkcast(pattern)?;
                let local = self.declare(name, pattern)?;
                self.code.store(local, pattern)?;
            }
            falls = self.block(&group.body)?;
            self.locals.truncate(scope + 1);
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
        if let Some(edge) = dispatch.unmatched {
            if expression || dispatch.enhanced {
                if falls {
                    exits.push(self.code.jump(0xa7, 0));
                }
                self.land(edge)?;
                let name = "java/lang/MatchException";
                self.code.indexed(0xbb, self.pool.class(name), 1);
                self.code.op(0x59, 1);
                self.code.op(0x01, 1);
                self.code.op(0x01, 1);
                self.code.indexed(
                    0xb7,
                    self.pool
                        .method(name, "<init>", "(Ljava/lang/String;Ljava/lang/Throwable;)V"),
                    -3,
                );
                self.code.op(0xbf, -1);
            } else {
                exits.push(edge);
                merge_state(&mut joined, &initial);
            }
        }
        self.conditional = before;
        self.locals.truncate(scope);
        if expression {
            let target = self.yields.pop().unwrap();
            let result = target
                .result
                .ok_or("switch expression has no yielding arm")?;
            self.locals
                .push((format!("<switch-result:{scope}>"), result.clone()));
            self.land_all(target.exits)?;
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
