use super::patterns::TypedPattern;
use super::*;
use crate::classfile::{NO_JUMP, PrimitiveLabel};
use crate::constant::Constant;
use std::borrow::Cow;

#[derive(Clone)]
pub(super) enum YieldContext {
    BranchScopes(infer::BranchScopes),
    /// A switch whose standalone probe failed before a surrounding
    /// conditional introduced its pattern variables.
    ConditionalOperand,
    Standalone,
    PendingArgument,
    /// An argument typed without its target.
    Evidence,
    AnonymousQualifier,
    Assignment(Type),
    Argument(Type),
    Applicability(Type),
    ReturnEvidence,
    /// Boolean switch in a condition. Each `yield` branches out when its value matches the flag.
    /// The second flag tells that the switch has no target.
    Condition(bool, bool),
    /// javac's `Gen.pt` for an unparenthesized primitive switch: each value is generated for the
    /// first type, after Lower unboxed it to the switch's own type, the second.
    Coerce(Type, Type),
}

/// An operand below a switch expression with `try`, stored while the switch runs.
#[derive(Clone)]
pub(super) struct Stashed {
    slot: usize,
    ty: Type,
    item: Held,
}

pub(super) struct YieldTarget {
    offset: usize,
    /// Slot holding the result. Otherwise each `yield` leaves its value on the stack.
    slot: Option<usize>,
    /// Type of a dedicated result slot.
    result: Option<Type>,
    /// Each `yield` loads the result slot again before jumping, like javac's `switchResult`.
    reload: bool,
    /// javac's `stackBeforeSwitchExpression`: operands stored before the switch, bottom first,
    /// which each `yield` loads again.
    stash: Vec<Stashed>,
    /// The switch's type, known in advance, for converting values left on the stack.
    expected: Option<Type>,
    /// Values yielded across cleanup, with stored type and optional int constant (1 for the taken
    /// branch and 0 for fallthrough in a condition).
    crossing: Vec<(Type, Option<CaptureSite>, Option<i32>)>,
    context: YieldContext,
    exits: Vec<YieldExit>,
    void_arms: Vec<usize>,
    state: Option<FinalAssignments>,
    taken: Vec<usize>,
    taken_state: Option<FinalAssignments>,
    pub(super) resources: usize,
}

enum SwitchOutcome {
    Statement(bool),
    Value(Type),
    Condition(ConditionBranch),
}

struct YieldExit {
    jump: usize,
    ty: Type,
    /// Where javac captures the type, if it does.
    site: Option<CaptureSite>,
    int_constant: Option<i32>,
    /// The value is on the operand stack rather than in the result slot.
    stacked: bool,
}

impl YieldExit {
    fn captured(&self, classes: &Classes<'_>) -> Type {
        match self.site {
            Some(site) => types::capture_at(classes, self.ty.clone(), site),
            None => self.ty.clone(),
        }
    }
}

fn declares_locals(body: &[Statement]) -> bool {
    body.iter()
        .any(|stmt| matches!(stmt.kind, Stmt::Local(..) | Stmt::Locals(..)))
}

/// javac's `condType` before `lub`: the first type that takes all the others.
pub(super) fn accepting_type<'t>(
    classes: &Classes<'_>,
    arms: &'t [Type],
) -> Result<Option<&'t Type>> {
    for (index, ty) in arms.iter().enumerate() {
        // javac unboxes an erroneous type to a number.
        let mut takes_all = !ty.is_error() || !arms.iter().any(|t| types::unboxed(t).is_some());
        for (_, other) in arms.iter().enumerate().filter(|&(i, _)| i != index) {
            takes_all &= types::assignable(classes, other, ty)?
                || types::unchecked_conversion(classes, other, ty)?;
        }
        if takes_all {
            return Ok(Some(ty));
        }
    }
    Ok(None)
}

fn switch_result(classes: &Classes<'_>, exits: &[YieldExit]) -> Result<Type> {
    let first = &exits
        .first()
        .ok_or("switch expression has no yielding arm")?
        .ty;
    if exits.iter().all(|exit| exit.ty == *first) && exits.iter().all(|exit| exit.captured(classes) == *first) {
        return Ok(first.clone());
    }
    let primitives: Vec<_> = exits
        .iter()
        .map(|e| types::unboxed(&e.ty).unwrap_or_else(|| e.ty.clone()))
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
            types::wrapper(&e.ty).map_or_else(|| e.captured(classes), |(n, _)| Type::Object(n.into()))
        })
        .collect();
    if let Some(ty) = accepting_type(classes, &boxed)? {
        return Ok(ty.clone());
    }
    types::common_reference_type(classes, &boxed)
        .ok_or_else(|| "cannot determine switch result type".into())
}

// In javac's condType an error compares equal to the first result. If
// that doesn't give a common type, boxing still allows e.g. int, null,
// Integer and an unresolved name to agree on Integer.
fn recovered_switch_result(exits: &[YieldExit]) -> Option<Type> {
    let first = &exits.first()?.ty;
    if !exits.iter().any(|e| e.ty.is_error()) {
        return None;
    }
    if first.is_error() || exits.iter().all(|e| e.ty.is_error() || &e.ty == first) {
        return Some(first.clone());
    }
    let mut boxed = exits.iter()
        .filter(|e| e.ty != Type::Null)
        .map(|e| types::wrapper(&e.ty).map_or_else(|| e.ty.clone(), |(n, _)| Type::Object(n.into())));
    let head = boxed.next()?;
    Some(if boxed.all(|t| t.is_error() || t == head) {
        head
    } else {
        Type::Error(None)
    })
}

impl Context<'_, '_> {
    pub(super) fn speculative_switch_type(&self, switch: &Switch) -> Option<Type> {
        self.type_probe(&mut Pool::default())
            .switch_value(switch, YieldContext::ConditionalOperand)
            .ok()
    }

    // Keep each yield in its own scope. A cast supplies its own type
    // even if the operand fails, as does an array with an unknown index.
    // A call with an erroneous argument, however, has an erroneous type.
    fn speculative_yield_type(&self, expr: &Expr) -> Option<Type> {
        if let Expr::Switch(switch) = expr {
            return self.speculative_switch_type(switch);
        }
        if let Some(ty) = self.probe_value_type(expr) {
            return Some(ty);
        }
        match expr {
            Expr::ReferenceCast(ty, ..) | Expr::New(ty, _, false, _) => Some(ty.clone()),
            Expr::Index(base, ..) => {
                let Type::Array(element, _) = self.probe_value_type(base)? else { return None };
                Some(*element)
            }
            Expr::Conditional(_, yes, no, _) => {
                let Some(left) = self.probe_value_type(yes) else { return Some(Type::Error(None)) };
                let Some(right) = self.probe_value_type(no) else { return Some(left) };
                self.conditional_type(&left, yes, &right, no, ConditionalContext::Standalone).ok()
            }
            Expr::Call(receiver, name, args, ..) if args.iter().all(|a| {
                matches!(a, Expr::ReferenceCast(..)) || self.probe_value_type(a).is_some()
            }) => {
                let Some(methods) = self.argument_methods(receiver.as_deref(), name, args).ok()? else {
                    return Some(Type::Error(None));
                };
                let ty = &methods.first()?.result;
                methods.iter().all(|m| m.result == *ty).then(|| ty.clone())
            }
            // A lambda may instead cause inference to choose Object.
            _ if expr.any_operand(&infer::poly) => None,
            _ => Some(Type::Error(None)),
        }
    }
}

/// A switch on an int value computed from the selector on the stack, as javac's `Gen` sees it
/// after `Lower`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum DirectSwitch {
    Plain,
    /// The `$SwitchMap` array is on the stack below the selector.
    EnumMap,
}

#[derive(Hash, Eq, PartialEq)]
enum Key {
    Null,
    Integer(i32),
    Boolean(bool),
    Long(i64),
    Float(u32),
    Double(u64),
    Text(String),
    Enum(String, String),
}

#[derive(Default)]
struct Arm {
    switch_edges: Vec<crate::classfile::SwitchEdge>,
    jumps: Vec<usize>,
    /// Locals Flow found unassigned at a label, which `checkInit` then marks assigned.
    label_inits: Vec<String>,
    bindings: Vec<CaseBinding>,
}

struct CaseBinding {
    name: String,
    ty: Type,
    readonly: bool,
    /// Reads in the guard that fail if the body assigns to the binding.
    guard_reads: CaptureSites,
}

/// Labels of a pattern switch translated like javac's `TransPatterns`, with `typeSwitch` or
/// `enumSwitch` returning the index of the matching label.
#[derive(Default)]
struct IndyDispatch {
    labels: Vec<u16>,
    keys: Vec<(i32, usize)>,
    /// Each group's pattern label index, for restarting after a failed guard.
    numbers: Vec<Option<i32>>,
    default: Option<usize>,
}

struct Dispatch {
    groups: Vec<Arm>,
    indy: Option<IndyDispatch>,
    unmatched: Option<usize>,
    /// Default edges of a direct switch without a default label.
    unmatched_switch: Vec<crate::classfile::SwitchEdge>,
    direct_unmatched: bool,
    exhaustive: bool,
    enhanced: bool,
    /// A supertype of the patterns that cannot be loaded.
    bad_supertype: Option<String>,
    /// `pattern.dominated` positions, reported by javac after bodies and structural errors.
    dominated: Vec<usize>,
    /// Diagnostic count where each group's labels start.
    label_marks: Vec<usize>,
}

impl YieldTarget {
    pub(super) fn exit_counts(&self) -> [usize; 2] {
        [self.exits.len(), self.taken.len()]
    }
    /// Drops the jumps of the exits added since `counts`.
    pub(super) fn forget_jumps(&mut self, [exits, taken]: [usize; 2]) {
        for exit in &mut self.exits[exits..] {
            exit.jump = NO_JUMP;
        }
        self.taken[taken..].fill(NO_JUMP);
    }
    pub(super) fn exit_count(&self) -> usize {
        self.exits.len() + self.taken.len()
    }
    pub(super) fn repeat_exits(&mut self, written: &[String]) {
        for state in [&mut self.state, &mut self.taken_state].into_iter().flatten() {
            state.local_writes.extend(written.iter().cloned());
        }
    }
    pub(super) fn exit_after_cleanup(
        &mut self,
        jump: usize,
        value: usize,
        state: &FinalAssignments,
    ) {
        let (ty, site, int_constant) = self.crossing[value].clone();
        if matches!(self.context, YieldContext::Condition(..)) && int_constant == Some(1) {
            self.taken.push(jump);
            merge_state(&mut self.taken_state, state);
            return;
        }
        self.exits.push(YieldExit {
            jump,
            ty,
            site,
            int_constant,
            stacked: self.reload,
        });
        merge_state(&mut self.state, state);
    }
}

fn merge_state(join: &mut Option<FinalAssignments>, state: &FinalAssignments) {
    if let Some(previous) = join {
        previous.merge(state.clone());
    } else {
        *join = Some(state.clone());
    }
}

impl Context<'_, '_> {
    /// javac's `CaptureAnalyzer` allows a guard to read an external local only if it is effectively
    /// final.
    pub(super) fn guard_reference(&mut self, name: &str, offset: Option<usize>) -> Result<()> {
        if let Some(start) = self.guard_locals
            && self
                .local_index(name)
                .is_some_and(|i| i < start)
        {
            self.remember_capture(name, offset.map(|p| (p, CaptureKind::Guard)).into_iter())?;
        }
        Ok(())
    }

    /// A guard may assign only to variables declared within it.
    pub(super) fn guard_assignment(&mut self, target: &Expr, value: Option<&Expr>) -> Result<()> {
        let Some(start) = self.guard_locals else {
            return Ok(());
        };
        let (Expr::Name(name, _) | Expr::Field(_, name, _)) = target else {
            return Ok(());
        };
        if matches!(target, Expr::Name(..))
            && self
                .local_index(name)
                .is_some_and(|i| i >= start)
        {
            return Ok(());
        }
        let offset = target.member_offset();
        let end = value.map_or(0, |value| self.last_operand(value) + 1).max(offset.unwrap_or(0));
        let kind = CaptureKind::GuardAssignment(end);
        self.flow_issue(
            offset,
            BodyError::InvalidCapture(kind, name.clone()),
            || kind.message(name, false),
        )
    }

    /// The last position in `value` where a variable can be read.
    fn last_operand(&self, value: &Expr) -> usize {
        let last = std::cell::Cell::new(0);
        value.any_operand(&|part| {
            let end = match part {
                Expr::Lambda(lambda) => Some(lambda.body_end),
                Expr::Switch(switch) => Some(switch.end),
                _ => match part.anonymous_allocation() {
                    Some((name, _)) => self
                        .classes
                        .find(name)
                        .ok()
                        .flatten()
                        .and_then(|class| Some(class.hierarchy_sites.as_ref()?.end)),
                    None => part.member_offset(),
                },
            };
            last.set(last.get().max(end.unwrap_or(0)));
            false
        });
        last.get()
    }

    pub(super) fn case_error(&mut self, offset: usize, mut kind: BodyError) -> Result<()> {
        if let BodyError::SwitchFlow(message) = kind {
            return self.flow_issue(Some(offset), kind, || message.into());
        }
        if matches!(kind, BodyError::RestrictedTypeReference(_))
            && !self.probing_types
            && self.pool.emitting
        {
            self.attribution_error(offset, kind);
            return Ok(());
        }
        if let BodyError::BadClass(name) = &mut kind {
            *name = self.classes.missing_class_name(name).to_owned();
        }
        if let BodyError::BadClass(name) = &kind
            && self.diagnostics.is_none()
            && self.classes.find(name)?.is_none()
        {
            return Err(crate::classpath::completion::unknown_class_error(name));
        }
        let error = BodyDiagnostic { offset, kind };
        if let Some(errors) = self.diagnostics.as_deref_mut() {
            errors.push(error);
            Ok(())
        } else if matches!(error.kind, BodyError::BadSource(_))
            || self.pool.emitting
                && !self.probing_types
                && matches!(
                    error.kind,
                    BodyError::CompletionFailure(_)
                        | BodyError::ExpectedVariable
                        | BodyError::VoidTarget(..)
                        | BodyError::MissingLambdaReturn(..)
                        | BodyError::BadClass(_)
                        | BodyError::AmbiguousTypes(..)
                        | BodyError::StaticTypeVariable(_)
                        | BodyError::ConstructorQualifier(_)
                        | BodyError::GenericArray
                        | BodyError::InvalidFunctionalGround(_)
                        | BodyError::MissingQualifier(crate::diagnostics::MissingQualifier::Package(_))
                )
        {
            let message = error.kind.plain_message(self.classes);
            let raw = || error.raw_message(self.classes);
            let message = self.classes.plain_error(offset, message, raw);
            if let BodyError::BadClass(name) = &error.kind
                && let Some((_, failure)) = self.classes.plain_failure.borrow_mut().as_mut()
            {
                failure.bad_class = Some(name.as_str().into());
            }
            Err(message)
        } else {
            Err(error.raw_message(self.classes))
        }
    }

    /// `known` supplies a constant value unavailable from the expression itself.
    fn case_key(
        &mut self,
        selector: &Type,
        expr: &Expr,
        known: Option<Constant>,
        start: usize,
        offset: usize,
    ) -> Result<Option<(Key, Type)>> {
        if matches!(expr, Expr::Null) && selector.reference() {
            return Ok(Some((Key::Null, Type::Null)));
        }
        let enum_selector = if let Type::Object(n) = selector {
            self.classes.get(n)?.flags & ENUM != 0
        } else {
            false
        };
        let enum_field = match expr {
            Expr::Name(name, _) if enum_selector => Some((self.object(selector.clone())?, name)),
            Expr::Field(base, name, _) if enum_selector || self.classes.source_level >= 21 => self
                .class_qualifier(base)?
                .filter(|c| c.flags & ENUM != 0)
                .map(|c| (c, name)),
            // Attr attributes the label as an expression, which may name a field in scope or a
            // statically imported one.
            Expr::Name(name, _) if self.classes.source_level >= 21 && self.slot(name).is_none() => {
                let field = match self.lexical_field(name)? {
                    Some(scoped) => Some((scoped.owner, scoped.field)),
                    None => self.classes.imported_field(self.class, name)?,
                };
                field
                    .filter(|(owner, field)| owner.flags & ENUM != 0 && field.flags & ENUM != 0)
                    .map(|(owner, _)| (owner, name))
            }
            _ => None,
        };
        if let Some((owner, name)) = enum_field
            && owner
                .fields
                .iter()
                .any(|f| &f.name == name && f.flags & ENUM != 0)
        {
            let ty = Type::Object(owner.name.clone().into());
            if self.classes.source_level < 21 && matches!(expr, Expr::Field(..)) {
                self.case_error(
                    offset,
                    BodyError::MethodDeclaration(
                        "compiler.err.enum.label.must.be.unqualified.enum".into(),
                    ),
                )?;
                return Ok(None);
            }
            if types::assignable(self.classes, &ty, selector)? {
                return Ok(Some((Key::Enum(owner.name.clone(), name.clone()), ty)));
            }
            self.case_error(offset, BodyError::TypeMismatch(ty, selector.clone()))?;
            return Ok(None);
        }
        let constant = match known {
            Some(known) => Some(known),
            None => {
                let constant = self.constant(expr)?;
                if constant.is_some() {
                    self.warn_constant_fields(expr)?;
                }
                constant
            }
        };
        let primitive = types::wrapper_primitive(selector);
        let target = primitive.as_ref().unwrap_or(selector);
        let text = matches!(selector, Type::Object(n) if n == "java/lang/String");
        if text && let Some(Constant::Text(s)) = constant {
            return Ok(Some((Key::Text(s), selector.clone())));
        }
        if let Some(value) = &constant
            && self.classes.compiler_level >= 23
            && matches!(
                value,
                Constant::Bool(_) | Constant::Long(_) | Constant::Float(_) | Constant::Double(_)
            )
            && self.convertible(&value.ty(), selector, true)?
        {
            self.check_primitive_pattern_feature(start, false);
            if target == &value.ty() {
                let key = match value {
                    Constant::Bool(n) => Key::Boolean(*n),
                    Constant::Long(n) => Key::Long(*n),
                    Constant::Float(n) => {
                        Key::Float(if n.is_nan() { f32::NAN } else { *n }.to_bits())
                    }
                    Constant::Double(n) => {
                        Key::Double(if n.is_nan() { f64::NAN } else { *n }.to_bits())
                    }
                    _ => unreachable!(),
                };
                return Ok(Some((key, value.ty())));
            }
        }
        if let Some(value) = &constant
            && let Some(n) = value.as_int()
        {
            let fits = match target {
                Type::Int => primitive.is_none() || matches!(constant, Some(Constant::Int(_))),
                Type::Short => i16::try_from(n).is_ok(),
                Type::Char => u16::try_from(n).is_ok(),
                Type::Byte => i8::try_from(n).is_ok(),
                _ => false,
            };
            if fits {
                return Ok(Some((Key::Integer(n), value.ty())));
            }
        }
        let actual = match constant.as_ref() {
            Some(value) => Some(value.ty()),
            // Attr checks the type a type name denotes against the selector first.
            None if let Some(class) = self.class_qualifier(expr).ok().flatten() => {
                let ty = Type::Object(class.name.clone().into());
                if !self.convertible(&ty, selector, true)? {
                    self.case_error(offset, BodyError::TypeMismatch(ty, selector.clone()))?;
                    return Ok(None);
                }
                None
            }
            None => {
                let reported = self.diagnostic_count();
                let functional = matches!(
                    expr,
                    Expr::Lambda(..) | Expr::MethodReference(..) | Expr::ArrayConstructor(..)
                );
                let ty = if functional {
                    self.target_expr(expr, selector)?
                } else {
                    self.expr(expr)?
                };
                if self.discard_failed_value(expr, &ty) {
                    if enum_selector {
                        self.case_error(
                            offset,
                            BodyError::MethodDeclaration(
                                "compiler.err.enum.label.must.be.enum.constant".into(),
                            ),
                        )?;
                    }
                    return Ok(None);
                }
                self.discard(&ty);
                // An erroneous label has javac's error type, which converts to the selector.
                if self.diagnostic_count() > reported {
                    // Resolve's `StaticError` still gives the field, with its constant value.
                    if let Expr::Name(name, _) = expr
                        && self.slot(name).is_none()
                        && let Some(found) = self.lexical_field(name)?
                        && found.field.flags & FINAL != 0
                        && let Some(value) = found.field.constant.get()
                    {
                        let value = Constant::from_field(value, &found.field.ty);
                        return self.case_key(selector, expr, Some(value), start, offset);
                    }
                    return Ok(None);
                }
                Some(ty)
            }
        };
        let kind = if let Some(ty) = &actual
            && !self.convertible(ty, selector, true)?
        {
            BodyError::TypeMismatch(ty.clone(), selector.clone())
        } else {
            let key = if enum_selector {
                "compiler.err.enum.label.must.be.enum.constant"
            } else if actual.is_none() {
                "compiler.err.pattern.expected"
            } else if text {
                "compiler.err.string.const.req"
            } else if matches!(target, Type::Int | Type::Byte | Type::Char | Type::Short) {
                "compiler.err.const.expr.req"
            } else if let Some(value) = constant {
                let mut printer = crate::diagnostics::TypePrinter::new(self.classes);
                let ty = value.ty();
                let message = format!(
                    "compiler.err.constant.label.not.compatible: {}, {}",
                    printer.print(&ty),
                    printer.print(selector)
                );
                self.case_error(start, BodyError::MethodDeclaration(message))?;
                return Ok(None);
            } else {
                "compiler.err.pattern.or.enum.req"
            };
            BodyError::MethodDeclaration(key.into())
        };
        self.case_error(offset, kind)?;
        Ok(None)
    }

    fn case_jump(&mut self, key: &Key, slot: usize, ty: &Type) -> Result<usize> {
        self.code.load(slot, ty)?;
        Ok(match key {
            Key::Null => self.jump_if(0xc6, -1),
            Key::Boolean(value) => {
                self.convert(ty, &Type::Boolean)?;
                self.jump_if(if *value { 0x9a } else { 0x99 }, -1)
            }
            Key::Long(value) => {
                self.convert(ty, &Type::Long)?;
                self.code.long(*value, self.pool);
                self.code.op(0x94, -3);
                self.jump_if(0x99, -1)
            }
            Key::Float(bits) => {
                self.convert(ty, &Type::Float)?;
                self.code.float(f32::from_bits(*bits), self.pool);
                let compare = self.pool.method("java/lang/Float", "compare", "(FF)I");
                self.code.indexed(0xb8, compare, -1);
                self.jump_if(0x99, -1)
            }
            Key::Double(bits) => {
                self.convert(ty, &Type::Double)?;
                self.code.double(f64::from_bits(*bits), self.pool);
                let compare = self.pool.method("java/lang/Double", "compare", "(DD)I");
                self.code.indexed(0xb8, compare, -3);
                self.jump_if(0x99, -1)
            }
            Key::Integer(n) => {
                self.convert(ty, &Type::Int)?;
                self.code.integer(*n, self.pool);
                self.jump_if(0x9f, -2)
            }
            Key::Text(s) => {
                self.emit_string(s);
                self.code.op(0x5f, 0);
                let equals =
                    self.pool
                        .method("java/lang/String", "equals", "(Ljava/lang/Object;)Z");
                self.code.indexed(0xb6, equals, -1);
                self.jump_if(0x9a, -1)
            }
            Key::Enum(owner, name) => {
                let field = self.pool.field(owner, name, &format!("L{owner};"));
                self.code.indexed(0xb2, field, 1);
                self.jump_if(0xa5, -2)
            }
        })
    }

    fn enum_map_field(&mut self, owner: &str) -> Result<u16> {
        let host = self.classes.nest_host(self.class)?;
        let mut maps = self.classes.synthetic_helpers.borrow_mut();
        let map = maps
            .entry(host.name.clone())
            .or_insert_with(|| crate::classfile::synthetic::Helper::new(host, self.classes));
        let field = map.field(owner).to_owned();
        self.pool.enum_map = Some(map.name.clone());
        Ok(self.pool.field(&map.name, &field, "[I"))
    }

    /// Loads the `$SwitchMap` array onto the stack before the selector.
    fn prepare_enum_map(&mut self, switch: &Switch) -> Result<bool> {
        if !self.pool.emitting
            || !switch.groups.iter().flat_map(|g| &g.labels).all(|label| {
                matches!(
                    label,
                    CaseLabel::Default(_)
                        | CaseLabel::Value {
                            expr: Expr::Name(..) | Expr::Field(..),
                            ..
                        }
                )
            })
        {
            return Ok(false);
        }
        // Load the table before the selector because enum class initialization can have side
        // effects.
        let Ok(Type::Object(owner)) = self.type_probe(&mut Pool::default()).expr(&switch.selector)
        else {
            return Ok(false);
        };
        let Some(class) = self.classes.find(&owner)? else {
            return Ok(false);
        };
        if !class.is_enum_declaration() || self.knows_ordinals(class)? {
            return Ok(false);
        }
        let field = self.enum_map_field(&owner)?;
        self.code.load_enum_map(
            field,
            &owner,
            crate::classfile::synthetic::Site::new(switch),
        );
        Ok(true)
    }

    /// Lower's `enumNamesFor`: the ordinals of enums in this nest are known, except in the body
    /// of an enum constant.
    fn knows_ordinals(&self, owner: &Class) -> Result<bool> {
        if self.classes.nest_host(owner)?.name != self.classes.nest_host(self.class)?.name {
            return Ok(false);
        }
        let Some(parent) = &self.class.parent else {
            return Ok(true);
        };
        Ok(self
            .classes
            .find(parent)?
            .is_none_or(|parent| !parent.is_enum_declaration()))
    }

    /// Switch keys for enum labels: known ordinals, otherwise `$SwitchMap` values.
    fn enum_keys(&mut self, labels: &[(usize, String)], owner: &str) -> Result<Vec<(i32, usize)>> {
        let host = self.classes.nest_host(self.class)?;
        let class = self.classes.get(owner)?;
        if self.knows_ordinals(class)?
            || !self.pool.emitting
            || labels.is_empty()
        {
            let ordinals: HashMap<_, _> = class
                .fields
                .iter()
                .filter(|f| f.flags & ENUM != 0)
                .enumerate()
                .map(|(i, f)| (f.name.as_str(), i as i32))
                .collect();
            return Ok(labels
                .iter()
                .map(|(group, name)| (ordinals[name.as_str()], *group))
                .collect());
        }
        // A selector with an error has no map yet.
        self.enum_map_field(owner)?;
        let dropped = self.lower_drops_code();
        Ok(self
            .classes
            .synthetic_helpers
            .borrow_mut()
            .get_mut(&host.name)
            .unwrap()
            .keys(owner, labels, dropped))
    }

    /// Whether `Lower` drops the code being compiled, alone or with its class.
    fn lower_drops_code(&self) -> bool {
        self.code.pruned > 0 || self.classes.omitted(self.class)
    }

    fn ordinary_enum_cases(
        &mut self,
        labels: &[(usize, String)],
        owner: &str,
        slot: usize,
        ty: &Type,
        groups: &mut [Arm],
        switch: &Switch,
    ) -> Result<()> {
        let host = self.classes.nest_host(self.class)?;
        let class = self.classes.get(owner)?;
        let direct = self.knows_ordinals(class)? || !self.pool.emitting;
        let mut keys = if direct {
            let ordinals: HashMap<_, _> = class
                .fields
                .iter()
                .filter(|f| f.flags & ENUM != 0)
                .enumerate()
                .map(|(i, f)| (f.name.as_str(), i as i32))
                .collect();
            labels
                .iter()
                .map(|(group, name)| (ordinals[name.as_str()], *group))
                .collect()
        } else {
            let dropped = self.lower_drops_code();
            let field = self.enum_map_field(owner)?;
            self.code.load_enum_map(
                field,
                owner,
                crate::classfile::synthetic::Site::new(switch),
            );
            self.classes
                .synthetic_helpers
                .borrow_mut()
                .get_mut(&host.name)
                .unwrap()
                .keys(owner, labels, dropped)
        };
        self.code.load(slot, ty)?;
        self.code
            .indexed(0xb6, self.pool.method(owner, "ordinal", "()I"), 0);
        if !direct {
            self.code.op(0x2e, -1);
        }
        if keys.is_empty() {
            self.code.op(0x57, -1);
            return Ok(());
        }
        if !direct {
            self.code.enum_switch(owner, crate::classfile::synthetic::Site::new(switch), labels);
        }
        let (edges, defaults) = self.code.integer_switch(&mut keys);
        for (group, edge) in edges {
            groups[group].switch_edges.push(edge);
        }
        self.code.land_switch(&defaults, self.frame_locals());
        Ok(())
    }

    fn emit_enum_cases(
        &mut self,
        cases: &mut Vec<(usize, u16)>,
        groups: &mut [Arm],
        slot: usize,
        ty: &Type,
        enum_selector: Option<&str>,
    ) -> Result<()> {
        if cases.is_empty() {
            return Ok(());
        }
        let call = self.pool.enum_switch(
            enum_selector,
            cases.iter().map(|(_, label)| *label).collect(),
        )?;
        self.code.load(slot, ty)?;
        self.code.op(0x03, 1);
        self.code.invoke_dynamic(call, -1);
        let multiple = cases[0].0 != cases.last().unwrap().0;
        let temp = self.local_slots();
        if multiple {
            self.code.store(temp, &Type::Int)?;
        }
        let mut end = 0;
        for labels in cases.chunk_by(|a, b| a.0 == b.0) {
            end += labels.len();
            if multiple {
                self.code.load(temp, &Type::Int)?;
            }
            let jump = if end == 1 {
                self.jump_if(0x99, -1)
            } else {
                self.code.integer(end as i32, self.pool);
                self.jump_if(0xa1, -2)
            };
            groups[labels[0].0].jumps.push(jump);
        }
        cases.clear();
        Ok(())
    }

    /// When the selector has an error type, javac attributes simple-name constant labels without
    /// errors if they could all be enum constants. Otherwise each must be a constant and the error
    /// type counts as `String`.
    fn erroneous_dispatch(&mut self, switch: &Switch) -> Result<Dispatch> {
        let values = || {
            switch
                .groups
                .iter()
                .flat_map(|g| &g.labels)
                .filter_map(|l| match l {
                    CaseLabel::Value { expr, offset, .. } => Some((expr, *offset)),
                    _ => None,
                })
        };
        // javac's `isErrorEnumSwitch` treats plain names as exhaustive enum constants. With `case
        // null`, the switch is enhanced and labels are attributed as expressions.
        let null = values().any(|(expr, _)| matches!(expr, Expr::Null));
        let names = !null && values().all(|(expr, _)| matches!(expr, Expr::Name(..)));
        if !names {
            for (expr, offset) in values().filter(|(expr, _)| !matches!(expr, Expr::Null)) {
                let failed = self.failed_value_site;
                let ty = self.expr(expr)?;
                self.discard(&ty);
                let erroneous = self.failed_since(&ty, failed);
                let enum_constant = matches!(&ty, Type::Object(name)
                    if self.classes.get(name)?.flags & ENUM != 0);
                if !erroneous && !enum_constant && self.constant(expr)?.is_none() {
                    self.case_error(
                        offset,
                        BodyError::MethodDeclaration("compiler.err.string.const.req".into()),
                    )?;
                }
            }
        }
        let groups = switch
            .groups
            .iter()
            .map(|_| Arm {
                jumps: vec![self.code.jump(0xa7, 0)],
                ..Arm::default()
            })
            .collect();
        let default = switch
            .groups
            .iter()
            .flat_map(|g| &g.labels)
            .any(|l| matches!(l, CaseLabel::Default(_)));
        Ok(Dispatch {
            groups,
            indy: None,
            unmatched: (!default).then(|| self.code.jump(0xa7, 0)),
            unmatched_switch: vec![],
            direct_unmatched: false,
            exhaustive: names || default,
            enhanced: null,
            bad_supertype: None,
            dominated: vec![],
            label_marks: vec![],
        })
    }

    fn switch_dispatch(
        &mut self,
        switch: &Switch,
        selector: &Expr,
        slot: usize,
        ty: &Type,
        unresolved: bool,
        direct: Option<DirectSwitch>,
        indy: Option<&Type>,
    ) -> Result<Dispatch> {
        let mut info = indy.map(|_| IndyDispatch::default());
        let mut total_group = None;
        let mut seen = HashSet::default();
        let mut enum_counts = HashMap::default();
        let mut default = None;
        let mut groups = vec![];
        let mut total_pattern = false;
        let mut prior_patterns: Vec<TypedPattern> = Vec::new();
        let mut default_with_null = false;
        let mut reported_default_dominance = false;
        let mut dominated_labels = vec![];
        let mut covered = false;
        let both_booleans = |keys: &HashSet<Key>| {
            keys.contains(&Key::Boolean(true)) && keys.contains(&Key::Boolean(false))
        };
        let handles_null = switch.groups.iter().flat_map(|g| &g.labels).any(|l| {
            matches!(
                l,
                CaseLabel::Value {
                    expr: Expr::Null,
                    ..
                }
            )
        });
        let patterns = switch
            .groups
            .iter()
            .any(|g| matches!(g.labels.first(), Some(CaseLabel::Pattern(..))));
        let primitive = types::wrapper_primitive(ty).filter(|p| {
            !patterns && matches!(p, Type::Int | Type::Short | Type::Byte | Type::Char)
        });
        let enum_selector = match ty {
            Type::Object(n) if self.classes.get(n)?.flags & ENUM != 0 => Some(n.as_str()),
            _ => None,
        };
        let text = matches!(ty, Type::Object(n) if n == "java/lang/String");
        // A type variable bounded by Integer also unboxes to a legacy selector.
        // Keep its declared type for checking whether a case constant is assignable.
        let legacy_selector = enum_selector.is_some()
            || text
            || matches!(ty, Type::Int | Type::Char | Type::Byte | Type::Short)
            || matches!(
                types::unboxed(ty),
                Some(Type::Int | Type::Char | Type::Byte | Type::Short)
            );
        let restricted = matches!(ty, Type::Long | Type::Float | Type::Double | Type::Boolean);
        if restricted && self.classes.compiler_level >= 23 {
            self.check_primitive_pattern_feature(switch.selector_offset, false);
        } else if restricted
            && self.classes.compiler_level == 21
            && crate::messages::exists("compiler.err.selector.type.not.allowed")
        {
            // The selector check was backported to 21u alongside this diagnostic.
            self.attribution_error(
                switch.selector_offset,
                BodyError::InvalidSelector(ty.clone()),
            );
        } else if !legacy_selector && self.classes.source_level < 21 && !unresolved && *ty != Type::Void
        {
            self.attribution_error(switch.selector_offset, BodyError::PatternSwitchDisabled);
        }
        self.check_unboxing(ty, self.attribution_site.unwrap_or(switch.selector_offset))?;
        let enhanced = handles_null || patterns || !legacy_selector;
        let mut enum_cases = vec![];
        let mut ordinary = vec![];
        let mut null_jump = None;
        let mut direct_keys = vec![];
        let mut text_keys = vec![];
        let mut position = 0;
        // Labels of a direct switch emit no code. Code for erroneous labels does not use the
        // selector on the stack.
        let selector_depth = direct.map(|_| self.code.set_depth(0));
        if direct.is_some() || indy.is_some() {
        } else if ty.reference() && handles_null {
            null_jump = Some(self.case_jump(&Key::Null, slot, ty)?);
        } else if ty.reference() && primitive.is_none() && (enum_selector.is_none() || enhanced) {
            self.code.load(slot, ty)?;
            let require = self.pool.method(
                "java/util/Objects",
                "requireNonNull",
                "(Ljava/lang/Object;)Ljava/lang/Object;",
            );
            self.code.indexed(0xb8, require, 0);
            self.code.op(0x57, -1);
        }
        let (comparison_slot, comparison_type) = if direct.is_some() {
            (slot, ty)
        } else if let Some(primitive) = &primitive {
            self.code.load(slot, ty)?;
            self.convert(ty, primitive)?;
            let temp = self.local_slots();
            self.code.store(temp, primitive)?;
            (temp, primitive)
        } else {
            (slot, ty)
        };
        let mut label_marks = vec![];
        for (index, group) in switch.groups.iter().enumerate() {
            label_marks.push(self.diagnostic_len());
            groups.push(Arm::default());
            if let Some(info) = &mut info {
                info.numbers.push(None);
            }
            let mut group_patterns = Vec::new();
            let mut previous_bindings: Option<Vec<&LocalDecl>> = None;
            let mut unconditional = true;
            for (label_index, label) in group.labels.iter().enumerate() {
                // javac's `Lower.visitStringSwitch` numbers each label after expanding groups.
                position += 1;
                if let CaseLabel::Default(pos) = label {
                    let error = if default.is_some() {
                        Some("compiler.err.duplicate.default.label")
                    } else if total_pattern {
                        Some("compiler.err.unconditional.pattern.and.default")
                    } else if both_booleans(&seen) {
                        Some("compiler.err.default.and.both.boolean.values")
                    } else {
                        None
                    };
                    if let Some(key) = error {
                        self.case_error(*pos, BodyError::MethodDeclaration(key.into()))?;
                    }
                    default.get_or_insert(index);
                    if let Some(info) = &mut info {
                        info.default.get_or_insert(index);
                    }
                    default_with_null |= group.labels.len() > 1;
                    continue;
                }
                if let CaseLabel::Pattern(pattern, pos) = label {
                    let principal_type = match pattern {
                        Pattern::Bind(local, _) => local.ty.as_ref(),
                        Pattern::Record(record) => record.ty.declared(),
                    };
                    if let (Some(info), Some(stored)) = (&mut info, indy)
                        && let Some(target) = principal_type
                    {
                        let erased = target.erased();
                        let label = if !erased.reference() {
                            self.pool
                                .primitive_label(PrimitiveLabel::Class(erased.descriptor()))?
                        } else {
                            let principal = if ty.reference()
                                && types::assignable(self.classes, stored, &erased)?
                            {
                                stored.clone()
                            } else {
                                erased
                            };
                            let name = principal.class_name().ok_or("pattern requires a class")?;
                            self.pool.class(&name)
                        };
                        let number = info.labels.len() as i32;
                        info.labels.push(label);
                        info.keys.push((number, index));
                        info.numbers[index].get_or_insert(number);
                    }
                    self.emit_enum_cases(&mut enum_cases, &mut groups, slot, ty, enum_selector)?;
                    let scope = self.locals.len();
                    let outer_scope = std::mem::replace(&mut self.binding_scope, scope);
                    let (shape, mut misses) = match pattern {
                        Pattern::Bind(local, _) => {
                            let target = local.ty.as_ref().ok_or("expected a type pattern")?;
                            // javac's `checkCastablePattern` reports unchecked tests as for
                            // instanceof.
                            let primitive = self.classes.compiler_level >= 23
                                && (!target.reference() || !ty.reference());
                            if primitive {
                                self.check_binding(local)?;
                            }
                            if primitive && !target.reference() {
                                let any = local.type_offset == local.name_offset;
                                let at = if any { local.name_offset } else { *pos };
                                self.check_primitive_pattern_feature(at, false);
                            }
                            let error = if target.reference() || primitive {
                                let source =
                                    types::capture_conversion(self.classes, ty.clone(), selector);
                                self.pattern_cast_error(&source, target, false)?
                            } else {
                                None
                            };
                            let misses = if let Some(error) = error {
                                if target.reference() {
                                    let site = TypeUseSite::At(local.name_offset);
                                    self.check_declared_type(target, Some(site))?;
                                }
                                self.pattern_error(*pos, error)?;
                                if local.name != "_" {
                                    if !primitive {
                                        self.check_binding(local)?;
                                    }
                                    self.code.default_value(target);
                                    self.store_binding(local, target)?;
                                }
                                self.code.op(0x03, 1);
                                vec![self.jump_if(0x99, -1)]
                            } else if primitive
                                && !local.erroneous_type
                                && self.classes.resolved_type(target)?
                            {
                                if ty != target {
                                    self.check_primitive_pattern_feature(*pos, true);
                                }
                                self.primitive_binding_jumps(slot, ty, target, local)?
                            } else {
                                self.pattern_jump(selector, local, PatternSite::Case(*pos))?
                            };
                            // Like javac's error type, an erroneous type pattern covers everything.
                            let shape = if !local.erroneous_type
                                && (target.reference() || primitive)
                                && self.classes.resolved_type(target)?
                            {
                                TypedPattern::binding(target)
                            } else {
                                TypedPattern::binding(&Type::Null)
                            };
                            (shape, misses)
                        }
                        Pattern::Record(record) => {
                            let source = self.expr(selector)?;
                            self.record_case(&source, record, record.span.start)?
                        }
                    };
                    if group.labels.len() > 1 && self.classes.compiler_level >= 22 {
                        let mut names = Vec::new();
                        pattern.collect_bindings(
                            &mut names,
                            self.classes.source_level < 22 && !self.classes.preview,
                        );
                        if let Some(previous) = &previous_bindings {
                            names.retain(|local| {
                                previous.iter().any(|other| other.name == local.name)
                            });
                            if !names.is_empty() {
                                self.match_binding_exists(*pos)?;
                            }
                        }
                        previous_bindings = Some(names);
                    }
                    let label_bindings = self.locals.len() > scope;
                    if let Some((guard, guard_offset)) = &group.guard {
                        // A pattern switch from `typeSwitch` evaluates the guard in the case.
                        if label_index + 1 == group.labels.len() && indy.is_none() {
                            self.land_all(std::mem::take(&mut groups[index].jumps))?;
                            if let Some(ty) = guard.invalid_guard() {
                                let error = BodyError::TypeMismatch(ty, Type::Boolean);
                                self.case_error(*guard_offset, error)?;
                                misses.push(self.rejected_condition_jump(false));
                            } else {
                                let outer = self.guard_locals.replace(self.locals.len());
                                let branch = self.unscanned(|s| s.condition_jumps(guard, false))?;
                                misses.extend(branch.jumps);
                                self.guard_locals = outer;
                            }
                        }
                        unconditional = match self.constant(guard)? {
                            Some(Constant::Bool(false)) => {
                                if label_index + 1 == group.labels.len() {
                                    self.case_error(
                                        *guard_offset,
                                        BodyError::MethodDeclaration(
                                            "compiler.err.guard.has.constant.expression.false"
                                                .into(),
                                        ),
                                    )?;
                                }
                                false
                            }
                            Some(Constant::Bool(true)) => true,
                            _ => false,
                        };
                    }
                    // Multiple labels with bindings cause a structural error in javac. The guard
                    // still sees the final label's bindings.
                    if group.labels.len() > 1 && label_bindings {
                        self.truncate_locals(scope);
                    }
                    self.binding_scope = outer_scope;
                    let erroneous = shape.ty == Type::Null;
                    // Like javac's `lastPatternErroneous`, consider only the last pattern label.
                    covered = erroneous;
                    let total = !erroneous
                        && matches!(pattern, Pattern::Bind(..))
                        && unconditional
                        // javac's error type is a subtype of every type.
                        && (unresolved || primitive_tests::unconditionally_exact(self.classes, &ty.erased(), &shape.ty)?);
                    let conflict = if total && total_pattern {
                        Some("compiler.err.duplicate.unconditional.pattern")
                    } else if total && default.is_some() {
                        Some("compiler.err.unconditional.pattern.and.default")
                    } else if total && both_booleans(&seen) {
                        Some("compiler.err.unconditional.pattern.and.both.boolean.values")
                    } else {
                        None
                    };
                    if total && !total_pattern {
                        total_group = Some(index);
                    }
                    total_pattern |= total;
                    if let Some(key) = conflict {
                        self.case_error(*pos, BodyError::MethodDeclaration(key.into()))?;
                    }
                    if !erroneous {
                        group_patterns.push((*pos, shape, conflict.is_some(), default.is_some()));
                    }
                    groups[index].jumps.push(self.code.jump(0xa7, 0));
                    groups[index].bindings = self
                        .locals
                        .drain(scope..)
                        .map(|(name, ty)| CaseBinding {
                            readonly: self.final_locals.contains_key(&name),
                            guard_reads: self.capture_uses.remove(&name).unwrap_or_default(),
                            name,
                            ty,
                        })
                        .collect();
                    self.land_all(misses)?;
                    continue;
                }
                let CaseLabel::Value {
                    expr,
                    start,
                    offset,
                } = label
                else {
                    unreachable!()
                };
                // javac resolves a parenthesized enum label as an ordinary expression.
                if enum_selector.is_some()
                    && let Expr::Name(_, Some(name_offset)) = expr
                    && *name_offset != *start
                {
                    let actual = self.expr(expr)?;
                    if !self.discard_failed_value(expr, &actual) {
                        self.discard(&actual);
                    }
                    self.case_error(
                        *start,
                        BodyError::MethodDeclaration(
                            "compiler.err.enum.label.must.be.enum.constant".into(),
                        ),
                    )?;
                    continue;
                }
                let mut known = None;
                // Like javac's `enumConstant`, look for enum labels among constants first.
                if let Expr::Name(name, _) = expr
                    && enum_selector.is_none()
                    && let Some((local, init)) = block_local(switch, index, name)
                {
                    // A local from an earlier case is in scope but never definitely assigned at the
                    // label (javac's Flow).
                    let constant = match init {
                        Some(init) if local.readonly => self.constant(&init.expr)?,
                        _ => None,
                    };
                    let constant = constant.and_then(|value| {
                        let declared = local.ty.clone().unwrap_or_else(|| value.ty());
                        let constant_type = declared.numeric()
                            || declared == Type::Boolean
                            || declared == Type::Object("java/lang/String".into());
                        let field = value.into_field(&declared).filter(|_| constant_type)?;
                        Some(Constant::from_field(&field, &declared))
                    });
                    let Some(constant) = constant else {
                        self.case_error(
                            *offset,
                            BodyError::MethodDeclaration("compiler.err.const.expr.req".into()),
                        )?;
                        continue;
                    };
                    known = Some((constant, name));
                } else if let Expr::Name(name, _) = expr
                    && enum_selector.is_none()
                    && let key = self.local_key(name)
                    && self.finals.unassigned.contains(&*key)
                    && let Some((_, ty)) = self.slot(name)
                    && let Some(value) = self.local_constants.get(&*key)
                {
                    // An enclosing switch's local is a constant that Flow finds unassigned.
                    known = Some((Constant::from_field(value, &ty), name));
                }
                let uninitialized = known.as_ref().map(|(_, name)| *name);
                // A switch expression label is a poly expression whose type is the selector's,
                // including its constant value.
                let poly_label = if known.is_none() && matches!(expr, Expr::Switch(_)) {
                    self.constant(&switch.selector)?
                } else {
                    None
                };
                let Some((key, constant_type)) =
                    self.case_key(ty, expr, known.map(|(c, _)| c).or(poly_label), *start, *offset)?
                else {
                    continue;
                };
                if let Some(name) = uninitialized {
                    self.assignment_error(AssignmentError::Uninitialized, name, Some(*offset))?;
                    groups[index].label_inits.push(name.to_string());
                }
                let duplicate_site = if matches!(&key, Key::Null | Key::Enum(..)) {
                    *start
                } else {
                    group.offset
                };
                if seen.contains(&key) {
                    self.case_error(
                        duplicate_site,
                        BodyError::MethodDeclaration("compiler.err.duplicate.case.label".into()),
                    )?;
                    continue;
                }
                let mut dominated = default.is_some()
                    && (key == Key::Null || default_with_null && !reported_default_dominance);
                if dominated && key != Key::Null {
                    reported_default_dominance = true;
                }
                if !dominated && key != Key::Null && !prior_patterns.is_empty() {
                    for prior in &prior_patterns {
                        if primitive_tests::unconditionally_exact(
                            self.classes,
                            &constant_type,
                            &prior.ty,
                        )? {
                            dominated = true;
                            break;
                        }
                    }
                }
                if dominated {
                    dominated_labels.push(*start);
                }
                if let Key::Enum(owner, _) = &key {
                    *enum_counts.entry(owner.clone()).or_insert(0usize) += 1;
                }
                if let Some(info) = &mut info
                    && key != Key::Null
                {
                    let number = info.labels.len() as i32;
                    info.labels.push(match &key {
                        Key::Enum(owner, name) => {
                            self.pool.enum_label(owner, name, enum_selector.is_some())?
                        }
                        Key::Integer(n) => self.pool.int(*n),
                        Key::Text(text) => self.pool.string(text),
                        Key::Long(n) => self.pool.primitive_label(PrimitiveLabel::Long(*n))?,
                        Key::Float(n) => self.pool.primitive_label(PrimitiveLabel::Float(*n))?,
                        Key::Double(n) => self.pool.primitive_label(PrimitiveLabel::Double(*n))?,
                        Key::Boolean(b) => {
                            self.pool.primitive_label(PrimitiveLabel::Boolean(*b))?
                        }
                        Key::Null => return Err("unsupported constant in a pattern switch".into()),
                    });
                    info.keys.push((number, index));
                } else if let Some(info) = &mut info {
                    info.keys.push((-1, index));
                }
                if indy.is_some() {
                } else if let Key::Enum(owner, name) = &key {
                    if enhanced {
                        enum_cases.push((
                            index,
                            self.pool.enum_label(owner, name, enum_selector.is_some())?,
                        ));
                    } else {
                        ordinary.push((index, name.clone()));
                    }
                } else {
                    self.emit_enum_cases(&mut enum_cases, &mut groups, slot, ty, enum_selector)?;
                    if direct.is_some() {
                        match &key {
                            Key::Integer(n) => direct_keys.push((*n, index)),
                            Key::Text(text) => text_keys.push((text.clone(), position - 1, index)),
                            _ => return Err("unexpected key in direct switch".into()),
                        }
                        seen.insert(key);
                        continue;
                    }
                    let jump = if key == Key::Null {
                        null_jump.take().expect("first null case has a branch")
                    } else {
                        self.case_jump(&key, comparison_slot, comparison_type)?
                    };
                    groups[index].jumps.push(jump);
                }
                seen.insert(key);
            }
            let prior_count = prior_patterns.len();
            for (pos, pattern, conflict, after_default) in group_patterns {
                let mut dominated = after_default && !reported_default_dominance;
                reported_default_dominance |= dominated;
                if !conflict {
                    for prior in &prior_patterns {
                        if prior.dominates(&pattern, self.classes)? {
                            dominated = true;
                            break;
                        }
                    }
                    if dominated {
                        dominated_labels.push(pos);
                    }
                }
                if unconditional || self.classes.source_level >= 22
                    || crate::versions::jdk21_update(self.classes.compiler_level, 2)
                {
                    prior_patterns.push(pattern);
                }
            }
            if !unconditional {
                prior_patterns.truncate(prior_count);
            }
        }
        self.emit_enum_cases(&mut enum_cases, &mut groups, slot, ty, enum_selector)?;
        let mut unmatched_switch = vec![];
        if let Some(depth) = selector_depth {
            self.code.set_depth(depth);
            let mut keys = direct_keys;
            if let Some(owner) = enum_selector {
                keys = self.enum_keys(&ordinary, owner)?;
                self.source_line(Some(switch.offset));
                self.code
                    .indexed(0xb6, self.pool.method(owner, "ordinal", "()I"), 0);
                if direct == Some(DirectSwitch::EnumMap) {
                    self.code.op(0x2e, -1);
                    let dropped =
                        self.code.drops_lowered() && !self.classes.omitted(self.class);
                    if dropped || !ordinary.is_empty() {
                        let site = crate::classfile::synthetic::Site::new(switch);
                        if dropped {
                            // Lower mapped the enum of code that Gen drops, also without labels.
                            let site = site.within(self.class, self.lambda_site, self.classes)?;
                            let host = &self.classes.nest_host(self.class)?.name;
                            let mut helpers = self.classes.synthetic_helpers.borrow_mut();
                            helpers.get_mut(host).unwrap().note_switch(owner, site, &ordinary);
                        } else {
                            self.code.enum_switch(owner, site, &ordinary);
                        }
                    }
                }
            } else if let Some(primitive) = &primitive {
                self.value_start = Some(switch.selector_offset);
                self.convert(ty, primitive)?;
            } else if text {
                if switch.groups.is_empty() {
                    self.check_not_null(value_site(&switch.selector));
                    self.coverage_selector = None;
                } else {
                    let covered = self.coverage_selector.take();
                    keys = self.string_positions(text_keys, switch, covered)?;
                }
            }
            if switch.groups.is_empty() {
                self.code.op(0x57, -1);
            }
            if let Some(start) = self.coverage_selector.take() {
                let at = Some(switch.selector_offset);
                let mut range = self.expression_range(&switch.selector, at, false, false);
                if direct == Some(DirectSwitch::EnumMap) {
                    range = self.moved_selector_range(switch);
                } else if enum_selector.is_some() {
                    range = self.ordinal_range(switch);
                }
                self.cover_since(start, self.code.position(), range, coverage::CONTROLLER);
            }
            let (edges, defaults) = if switch.groups.is_empty() {
                (vec![], vec![])
            } else {
                self.code.integer_switch(&mut keys)
            };
            for (group, edge) in edges {
                groups[group].switch_edges.push(edge);
            }
            match default {
                Some(index) => groups[index].switch_edges.extend(defaults),
                None => unmatched_switch = defaults,
            }
        } else if !enhanced && let Some(owner) = enum_selector {
            self.ordinary_enum_cases(&ordinary, owner, slot, ty, &mut groups, switch)?;
        }
        for (owner, labels) in enum_counts {
            let class = self.classes.get(&owner)?;
            if labels == class.fields.iter().filter(|f| f.flags & ENUM != 0).count() {
                prior_patterns.push(TypedPattern::binding(&Type::Object(owner.into())));
            }
        }
        let complete = default.is_some() || total_pattern || covered || both_booleans(&seen);
        let bad_supertype = match complete {
            true => None,
            false => TypedPattern::bad_supertype(self.classes, ty, &prior_patterns)?,
        };
        let exhaustive = complete
            || TypedPattern::exhaustive(self.classes, ty, &prior_patterns)?
            || matches!(ty, Type::Object(owner) if { let class = self.classes.get(owner)?; class.flags & ENUM != 0 && class.fields.iter().all(|f| f.flags & ENUM == 0) });
        if let Some(info) = &mut info
            && default.is_none()
            && total_group.is_some()
            && let Some(group) = switch.groups.len().checked_sub(1)
            && let Some(number) = info.numbers[group]
        {
            // TransPatterns uses the last pattern as default when a total label exists.
            info.keys.retain(|&(key, _)| key != number);
            info.default = Some(group);
        }
        let unmatched = if direct.is_some() || indy.is_some() {
            None
        } else if let Some(index) = default {
            groups[index].jumps.push(self.code.jump(0xa7, 0));
            None
        } else {
            Some(self.code.jump(0xa7, 0))
        };
        Ok(Dispatch {
            groups,
            indy: info,
            unmatched,
            unmatched_switch,
            direct_unmatched: direct.is_some() && default.is_none(),
            exhaustive,
            enhanced,
            bad_supertype,
            dominated: dominated_labels,
            label_marks,
        })
    }

    fn diagnostic_len(&self) -> usize {
        self.diagnostics.as_ref().map_or(0, |d| d.len())
    }

    /// javac's `handleSwitch` attributes each case's labels just before its body.
    fn order_case_diagnostics(
        &mut self,
        start: usize,
        label_end: usize,
        label_marks: &[usize],
        body_marks: &[usize],
    ) {
        let Some(errors) = self.diagnostics.as_deref_mut() else {
            return;
        };
        let end = errors.len();
        if label_marks.len() < 2 || body_marks.is_empty() || label_end <= start || end <= label_end
        {
            return;
        }
        let group =
            |marks: &[usize], i: usize| marks.partition_point(|&m| m <= i).saturating_sub(1);
        let mut keyed: Vec<_> = errors
            .drain(start..)
            .enumerate()
            .map(|(i, e)| {
                let i = start + i;
                let key = if i < label_end {
                    (group(label_marks, i), 0)
                } else {
                    (group(body_marks, i), 1)
                };
                (key, e)
            })
            .collect();
        keyed.sort_by_key(|(key, _)| *key);
        errors.extend(keyed.into_iter().map(|(_, e)| e));
    }

    pub(super) fn emit_yield(
        &mut self,
        value: &LocatedExpr,
        parenthesized: Option<usize>,
    ) -> Result<()> {
        let expr = &value.expr;
        let entry = self
            .yields
            .last()
            .ok_or("yield outside switch expression")?;
        let depth = entry.resources;
        let crossing =
            self.crosses_cleanup(depth, !matches!(entry.context, YieldContext::Condition(..)));
        let slot = entry.slot;
        if let YieldContext::Condition(when_true, operand) = entry.context {
            // Like javac's `visitYield`, the value jumps when false and the true path comes first.
            let scope = self.locals.len();
            let switch = entry.offset;
            let first = self.diagnostic_count();
            let branch = match self.declared_condition(expr, false)? {
                Some(branch) => branch,
                None => {
                    self.operand_condition = operand;
                    self.coverage_role = CoverageRole::RIGHT;
                    self.condition_jumps_at(expr, false, value.offset)?
                }
            };
            self.record_outcomes(expr, &branch.taken);
            self.wrap_arm_mismatches(first, expr, value.offset, switch, "switch.expression");
            let index = self.yields.len() - 1;
            let stash = self.yields[index].stash.clone();
            // The finalizer of an enclosing `try` reads the position, which lands the false path.
            let enclosed = self.code.alive() && self.resources.len() > depth;
            // javac reloads the stashed operands before each exit, so the false path then also
            // needs its own exit.
            let fall = if self.code.alive() || crossing || stash.is_empty() {
                self.condition_exit(index, depth, crossing, true, &stash)?
            } else {
                None
            };
            if branch.jumps.is_empty() {
                return self.add_condition_exits(when_true, fall, vec![], &branch.taken, !crossing);
            }
            let enclosed = enclosed && !crossing && stash.is_empty();
            if !crossing && stash.is_empty() && !enclosed {
                return self.add_condition_exits(
                    when_true,
                    fall,
                    branch.jumps,
                    &branch.taken,
                    true,
                );
            }
            let fall_state = std::mem::replace(&mut self.finals, branch.taken);
            self.code.close_locals(scope);
            self.hide_bindings(scope);
            self.land_all(branch.jumps)?;
            if enclosed {
                self.code.resolve_pending();
            }
            let jump = self.condition_exit(index, depth, crossing, false, &stash)?;
            let jump_state = std::mem::replace(&mut self.finals, fall_state);
            self.add_condition_exits(
                when_true,
                fall,
                jump.into_iter().collect(),
                &jump_state,
                !crossing,
            )?;
            self.finals = jump_state;
            return Ok(());
        }
        let standalone = !matches!(
            entry.context,
            YieldContext::Assignment(_)
                | YieldContext::Argument(_)
                | YieldContext::Applicability(_)
                | YieldContext::Coerce(..)
        );
        let targeted = matches!(
            entry.context,
            YieldContext::Assignment(_) | YieldContext::Argument(_)
        );
        let declared = match &entry.context {
            YieldContext::Assignment(t) | YieldContext::Argument(t) => Some(t.clone()),
            YieldContext::Standalone
            | YieldContext::Evidence
            | YieldContext::AnonymousQualifier => {
                entry.result.clone().or_else(|| entry.expected.clone())
            }
            _ => None,
        };
        let ty = match entry.context.clone() {
            YieldContext::ConditionalOperand => {
                let ty = self.speculative_yield_type(expr).ok_or("unresolved switch result")?;
                self.code.default_value(&ty);
                ty
            }
            YieldContext::BranchScopes(scopes) => {
                self.conditional_arm(expr, ConditionalContext::BranchScopes(&scopes))?
            }
            YieldContext::Assignment(expected) => {
                let switch = entry.offset;
                self.own_result = matches!(expr, Expr::Call(..));
                let first = self.diagnostic_count();
                let checked = self.yielded_assignment(value, &expected);
                self.own_result = false;
                checked?;
                self.wrap_arm_mismatches(first, expr, value.offset, switch, "switch.expression");
                expected
            }
            YieldContext::Argument(expected) => {
                self.own_result = matches!(expr, Expr::Call(..));
                let checked = self.checked_argument(expr, &expected, value.offset);
                self.own_result = false;
                let actual = checked?;
                if !(self.diagnostics.is_some() && self.inferred_argument)
                    && let Expr::Call(_, _, _, None, Some(site)) = expr
                    && self.forced_target_errors.contains(&site.arguments)
                {
                    self.convert_assignment(&actual, &expected, expr)?;
                }
                self.record_unchecked(&actual, &expected, value.offset, None, true)?;
                expected
            }
            YieldContext::Applicability(expected) => {
                let actual = self.applicability_argument(expr, &expected)?;
                self.convert(&actual, &expected)?;
                expected
            }
            YieldContext::ReturnEvidence => self.probe_return(expr)?,
            YieldContext::Evidence | YieldContext::PendingArgument
                if matches!(expr, Expr::Conditional(..) | Expr::Switch(_)) =>
            {
                self.invocation_expr(expr, CallContext::Evidence)?
            }
            YieldContext::Standalone | YieldContext::Evidence | YieldContext::PendingArgument => {
                self.expr(expr)?
            }
            YieldContext::AnonymousQualifier => self.anonymous_qualifier(expr)?,
            YieldContext::Coerce(pt, own) => self.coerced_value(expr, &pt, &own)?,
            YieldContext::Condition(..) => unreachable!(),
        };
        self.coerce_own_read(expr)?;
        // TransTypes retypes the erased value to the switch's type, a cast unless assignable.
        // javac 25+ erases that type first.
        if let Some(declared) = &declared
            && self.classes.compiler_level < 25
            && match declared {
                Type::Intersection(bounds) => {
                    // A targeted conditional or switch has the erasure of the target, a standalone
                    // conditional its own type.
                    let erased = targeted
                        && match expr {
                            Expr::Conditional(_, yes, no, _) => {
                                !infer::standalone_conditional(self, yes, no)
                                    || matches!(
                                        self.probe_value_type(expr),
                                        Some(Type::Intersection(_))
                                    )
                            }
                            _ => matches!(expr, Expr::Switch(_)),
                        };
                    let converted = targeted && !erased && self.code.read_type().is_none();
                    let stack = if erased { declared.erased() } else { self.code.stack_type(&ty) };
                    let mut all = true;
                    for bound in bounds {
                        all &= types::assignable(self.classes, &stack, &bound.erased())?;
                    }
                    // The own cast of a read with the erasure `Object` is already this one.
                    ty.reference() && !converted && !all && !ty.variable_first()
                }
                // A capture of `? super T` takes the erased value too.
                Type::Capture(capture) if matches!(capture.wildcard, Type::Super(_)) => {
                    match self.evidence(expr) {
                        Some(own) => !types::assignable(self.classes, &own.erased(), declared)?,
                        None => true,
                    }
                }
                _ => type_variable_element(declared),
            }
            && !matches!(expr, Expr::Null)
            && self.pool.emitting
        {
            self.checkcast(&declared.erased())?;
            self.code.set_read_type(declared.erased());
        }
        if ty == Type::Void {
            let entry = self.yields.last_mut().unwrap();
            let offset = if matches!(entry.context, YieldContext::PendingArgument) {
                value.offset
            } else {
                parenthesized.or(value.offset)
            };
            entry.void_arms.push(offset.ok_or("void switch arm")?);
        }
        let int_constant = if ty == Type::Int && standalone {
            match self.constant(expr)? {
                Some(Constant::Int(n)) => Some(n),
                _ => None,
            }
        } else {
            None
        };
        let entry = self.yields.last().unwrap();
        let (result, expected) = (entry.result.clone(), entry.expected.clone());
        let ty = match result {
            _ if ty == Type::Void => ty,
            Some(result) => {
                let target = self.joined_target(&ty, &result)?;
                self.convert_assignment(&ty, &target, expr)?;
                result
            }
            None => ty,
        };
        if ty != Type::Void
            && let Some(slot) = slot
        {
            // The result slot's frames follow its stores, as for a blank local.
            if self
                .scoped_locals
                .iter()
                .any(|local| local.blank_default.is_some() && local.slot == slot)
            {
                self.code.blank_store(slot);
            }
            self.code.store(slot, &ty)?;
        } else if ty != Type::Void
            && let Some(expected) = &expected
            && !self.same_switch_value(&ty, expected)?
        {
            let target = self.joined_target(&ty, expected)?;
            self.convert(&ty, &target)?;
        }
        let index = self.yields.len() - 1;
        let mut state = std::mem::take(&mut self.finals);
        self.exit_empty_finallies(BranchTarget::Yield(index, 0), &mut state);
        self.finals = state;
        let entry = self.yields.last_mut().unwrap();
        let site = (matches!(entry.context, YieldContext::Standalone) && !types::uncaptured(expr))
            .then(|| CaptureSite::of(expr));
        if crossing && slot.is_none() {
            return Err("yield across cleanup without a result slot".into());
        }
        // javac's `switchResult` is loaded again before the jump, above the stashed operands.
        let reload = (entry.reload && ty != Type::Void).then(|| entry.stash.clone());
        if crossing {
            entry.crossing.push((ty.clone(), site, int_constant));
            let target = BranchTarget::Yield(index, entry.crossing.len() - 1);
            let Some(stash) = reload else {
                return self.branch_to(target, self.finals.clone());
            };
            if self.unwind(depth)? {
                self.reload_switch_result(&stash, slot, &ty)?;
                let edge = self.code.jump(0xa7, 0);
                self.end_gaps(depth);
                self.route(target, edge, self.finals.clone());
                self.code.set_depth(0);
            } else {
                self.end_gaps(depth);
            }
            return Ok(());
        }
        let alive = self.unwind(depth)?;
        if let Some(stash) = &reload
            && alive
        {
            self.reload_switch_result(stash, slot, &ty)?;
        }
        let reload = reload.is_some();
        let jump = self.code.jump(0xa7, 0);
        self.end_gaps(depth);
        let entry = self.yields.last_mut().unwrap();
        entry.exits.push(YieldExit {
            jump,
            ty,
            site,
            int_constant,
            stacked: slot.is_none() || reload,
        });
        merge_state(&mut entry.state, &self.finals);
        if slot.is_none() || reload {
            self.code.set_depth(0);
        }
        Ok(())
    }

    /// One exit of a conditional `yield` for the value `value`, after the cleanup it crosses and
    /// with the stashed operands loaded again. Returns the jump unless cleanup routes it.
    fn condition_exit(
        &mut self,
        index: usize,
        depth: usize,
        crossing: bool,
        value: bool,
        stash: &[Stashed],
    ) -> Result<Option<usize>> {
        let taken = value == matches!(self.yields[index].context, YieldContext::Condition(true, _));
        if crossing {
            let entry = &mut self.yields[index];
            entry.crossing.push((Type::Boolean, None, Some(i32::from(taken))));
            let target = BranchTarget::Yield(index, entry.crossing.len() - 1);
            if stash.is_empty() {
                self.branch_to(target, self.finals.clone())?;
            } else if self.unwind(depth)? {
                self.load_stash(stash)?;
                let edge = self.code.jump(0xa7, 0);
                self.end_gaps(depth);
                self.route(target, edge, self.finals.clone());
                self.code.set_depth(0);
            } else {
                self.end_gaps(depth);
            }
            return Ok(None);
        }
        if self.unwind(depth)? {
            self.load_stash(stash)?;
        }
        let jump = self.code.jump(0xa7, 0);
        self.end_gaps(depth);
        if !stash.is_empty() {
            self.code.set_depth(0);
        }
        Ok(Some(jump))
    }

    /// Records the true path's exit `fall` and the false path's `jumps` of a conditional `yield`.
    fn add_condition_exits(
        &mut self,
        when_true: bool,
        fall: Option<usize>,
        jumps: Vec<usize>,
        jump_state: &FinalAssignments,
        merge: bool,
    ) -> Result<()> {
        let fall_state = self.finals.clone();
        let entry = self.yields.last_mut().unwrap();
        let fall: Vec<_> = fall.into_iter().collect();
        let (exits, taken, exit_state, taken_state) = if when_true {
            (jumps, fall, jump_state, &fall_state)
        } else {
            (fall, jumps, &fall_state, jump_state)
        };
        if merge || !exits.is_empty() {
            merge_state(&mut entry.state, exit_state);
        }
        entry.exits.extend(exits.into_iter().map(|jump| YieldExit {
            jump,
            ty: Type::Boolean,
            site: None,
            int_constant: None,
            stacked: false,
        }));
        if merge || !taken.is_empty() {
            merge_state(&mut entry.taken_state, taken_state);
        }
        entry.taken.extend(taken);
        Ok(())
    }

    /// Like `located_assignment`, but javac's `TransTypes.visitYield` translates the value for
    /// its own type, so an erased read is cast to that type and not to the switch's.
    fn yielded_assignment(&mut self, value: &LocatedExpr, ty: &Type) -> Result<()> {
        let expr = &value.expr;
        let actual = self.target_expr(expr, ty)?;
        self.coerce_own_read(expr)?;
        let actual = types::capture_value(self.classes, actual, expr);
        self.convert_assignment_at(&actual, ty, expr, value.offset)
    }

    /// javac's `genExpr(value, pt)`: a constant becomes an immediate of type `pt`, and any other
    /// value is coerced to it.
    pub(super) fn coerced_value(&mut self, expr: &Expr, pt: &Type, own: &Type) -> Result<Type> {
        if let Some(value) = self.constant(expr)?
            && let Some(literal) = immediate(&value, pt)
        {
            // Compile the operand only for its diagnostics.
            let outer = std::mem::take(&mut self.code);
            let result = self.expr(expr);
            let code = std::mem::replace(&mut self.code, outer);
            result?;
            self.code.max_locals = self.code.max_locals.max(code.max_locals);
            self.code.literal(&literal, self.pool);
            return Ok(pt.clone());
        }
        let mut ty = self.expr(expr)?;
        if let Some(primitive) = types::unboxed(&ty) {
            self.convert(&ty, &primitive)?;
            ty = primitive;
            if ty != *own && own.numeric() {
                self.coerce_numeric(&ty, own);
                ty = own.clone();
            }
        }
        if ty.numeric() && pt.numeric() {
            self.coerce_numeric(&ty, pt);
            return Ok(pt.clone());
        }
        Ok(ty)
    }

    /// javac's `Item.coerce` between primitive types.
    fn coerce_numeric(&mut self, from: &Type, to: &Type) {
        if from == to {
            return;
        }
        self.convert_numeric(from, to);
        self.narrow_integer(to);
    }

    fn reload_switch_result(
        &mut self,
        stash: &[Stashed],
        slot: Option<usize>,
        ty: &Type,
    ) -> Result<()> {
        self.load_stash(stash)?;
        self.code
            .load(slot.ok_or("reloaded switch result without a slot")?, ty)
    }

    /// javac's `doHandleSwitchExpression` for a switch containing `try`: stores the operand stack
    /// to temporaries, top first, so that handlers start with an empty stack.
    fn stash_operands(&mut self) -> Result<Vec<Stashed>> {
        if !self.code.empty_stack() {
            return Err("untracked operand below a switch expression with try".into());
        }
        let mut stash = vec![];
        while let Some(item) = self.code.held_items().last() {
            let item = match item {
                Held::Class(_) => Held::Value(Type::Object(self.class.name.clone().into())),
                item => item.clone(),
            };
            let ty = match &item {
                Held::Value(ty) => ty.clone(),
                _ => Type::Object("java/lang/Object".into()),
            };
            self.code.release(1);
            let slot = self.declare(&format!("<stash:{}>", self.locals.len()), &ty)?;
            self.code.store(slot, &ty)?;
            self.code.stash_uninitialized(slot, &item);
            stash.push(Stashed { slot, ty, item });
        }
        stash.reverse();
        Ok(stash)
    }

    fn load_stash(&mut self, stash: &[Stashed]) -> Result<()> {
        for stashed in stash {
            self.code.load(stashed.slot, &stashed.ty)?;
        }
        Ok(())
    }

    /// Holds the stashed operands again below the switch's value, as `reload_switch_result`
    /// leaves them at each exit.
    fn restore_stash(&mut self, stash: &[Stashed]) -> Result<()> {
        let depth = self.code.stack_depth();
        self.code
            .set_depth(stash.iter().map(|s| s.ty.width()).sum());
        self.code
            .hold_below(stash.iter().map(|s| s.item.clone()).collect())?;
        self.code.set_depth(depth);
        Ok(())
    }

    /// A value of type `ty` needs no conversion to the switch's type `result`.
    fn same_switch_value(&self, ty: &Type, result: &Type) -> Result<bool> {
        Ok(ty == result
            || ty.reference()
                && result.reference()
                && types::assignable(self.classes, &ty.erased(), &result.erased())?
            || ty.numeric() && result.numeric() && ty.numeric_kind() == result.numeric_kind())
    }

    pub(super) fn switch_statement(&mut self, switch: &Switch) -> Result<bool> {
        match self.positioned_switch(switch, None)? {
            SwitchOutcome::Statement(falls) => Ok(falls),
            _ => unreachable!(),
        }
    }
    pub(super) fn switch_value(&mut self, switch: &Switch, context: YieldContext) -> Result<Type> {
        let argument = matches!(context, YieldContext::Evidence);
        match self.switch_typing_key(switch, argument) {
            Some(key) if argument || matches!(context, YieldContext::Standalone) => {
                self.typed_once(key, |s| s.computed_switch(switch, context))
            }
            _ => self.computed_switch(switch, context),
        }
    }
    fn computed_switch(&mut self, switch: &Switch, context: YieldContext) -> Result<Type> {
        self.reserve_switch_root(switch);
        match self.positioned_switch(switch, Some(context))? {
            SwitchOutcome::Value(ty) => {
                self.join_dead_writes();
                Ok(ty)
            }
            _ => unreachable!(),
        }
    }
    pub(super) fn switch_condition(
        &mut self,
        switch: &Switch,
        when_true: bool,
        operand: bool,
    ) -> Result<ConditionBranch> {
        self.reserve_switch_root(switch);
        match self.positioned_switch(switch, Some(YieldContext::Condition(when_true, operand)))? {
            SwitchOutcome::Condition(mut branch) => {
                self.code.emits_constant_goto();
                self.condition_goto = Some(true);
                branch.taken.keep_dead_writes(&self.dead_writes);
                self.join_dead_writes();
                Ok(branch)
            }
            SwitchOutcome::Value(_) => {
                self.join_dead_writes();
                Ok(ConditionBranch {
                    jumps: vec![self.jump_if(if when_true { 0x9a } else { 0x99 }, -1)],
                    taken: self.finals.clone(),
                    primitive_boolean: true,
                })
            }
            SwitchOutcome::Statement(_) => unreachable!(),
        }
    }
    /// `switch_body`, which leaves javac's `TransPatterns` at the last pattern case.
    fn positioned_switch(
        &mut self,
        switch: &Switch,
        value: Option<YieldContext>,
    ) -> Result<SwitchOutcome> {
        let outcome = self.switch_body(switch, value)?;
        if let Some(site) = self.switch_site.take() {
            self.pool.pattern_site = site;
        }
        Ok(outcome)
    }
    /// The last case whose pattern `TransPatterns` tests.
    fn last_pattern_case(&self, switch: &Switch) -> Option<usize> {
        let copies = self.classes.compiler_level >= 22;
        (0..switch.groups.len()).rev().find(|&i| {
            let group = &switch.groups[i];
            let entered = |previous: &SwitchGroup| {
                !previous.arrow && self.completes_normally(&previous.body)
            };
            let record = |label: &CaseLabel| {
                matches!(label, CaseLabel::Pattern(Pattern::Record(r), _) if !r.components.is_empty())
            };
            group.labels.iter().any(|label| matches!(label, CaseLabel::Pattern(..)))
                && (i == 0
                    || !entered(&switch.groups[i - 1])
                    || group.guard.is_some()
                    || copies && group.labels.iter().any(record))
        })
    }

    /// javac's `TreeInfo.endPos` for the statement before a `break` that it appends to a case.
    fn appended_break(&self, group: &SwitchGroup) -> Option<usize> {
        if group.block {
            return Some(group.end);
        }
        match group.body.last() {
            Some(Statement { kind: Stmt::Block(_, end), .. }) => *end,
            Some(last) => self.statement_position(last),
            None => Some(group.offset),
        }
    }

    /// The last position that `TransPatterns` visits before it merges cases.
    fn merge_site(&self, switch: &Switch) -> usize {
        let last = switch.groups.last().filter(|group| {
            group.arrow || self.completes_normally(&group.body)
        });
        let record = |label: &CaseLabel| match label {
            CaseLabel::Pattern(Pattern::Record(record), _) => Some(record.span.start),
            _ => None,
        };
        last.and_then(|group| self.appended_break(group))
            .or_else(|| {
                let mut labels = switch.groups.iter().rev().flat_map(|g| g.labels.iter().rev());
                labels.find_map(record)
            })
            .unwrap_or(switch.offset)
    }

    /// Checks label combinations and fallthrough to and from patterns as javac does. Like
    /// `checkSwitchCaseStructure`, report labels (pass 0) before fallthrough (pass 1).
    /// `unnamed_source` is the source level when multiple pattern labels need unnamed variables.
    fn check_case_structure(
        groups: &[SwitchGroup],
        index: usize,
        falls: bool,
        unnamed_source: Option<u8>,
    ) -> Vec<(u8, usize, Cow<'static, str>)> {
        let mut errors = vec![];
        let group = &groups[index];
        let label_offset = |label: &CaseLabel| match label {
            CaseLabel::Default(offset)
            | CaseLabel::Value { start: offset, .. }
            | CaseLabel::Pattern(_, offset) => *offset,
        };
        let binds = |label: &CaseLabel| matches!(label, CaseLabel::Pattern(p, _) if p.any_binding(&|_| true));
        let null = |label: &CaseLabel| {
            matches!(
                label,
                CaseLabel::Value {
                    expr: Expr::Null,
                    ..
                }
            )
        };
        let invalid = match group.labels.as_slice() {
            [first, rest @ ..] if null(first) => match rest {
                [CaseLabel::Default(_), next, ..] | [next, ..]
                    if !matches!(next, CaseLabel::Default(_)) =>
                {
                    Some((next, "invalid.case.label.combination"))
                }
                _ => None,
            },
            [CaseLabel::Value { .. }, rest @ ..] => rest
                .iter()
                .find(|l| !matches!(l, CaseLabel::Value { .. }) || null(l))
                .map(|l| (l, "invalid.case.label.combination")),
            [_, second, ..] if group.labels.iter().any(binds) => {
                Some((second, "flows.through.from.pattern"))
            }
            [CaseLabel::Pattern(..), rest @ ..] => rest
                .iter()
                .find(|l| !matches!(l, CaseLabel::Pattern(..)))
                .map(|l| (l, "invalid.case.label.combination")),
            _ => None,
        };
        if let Some((label, key)) = invalid {
            errors.push((0, label_offset(label), key.into()));
        } else if let (Some(source), [_, second, ..]) = (unnamed_source, group.labels.as_slice())
            && group
                .labels
                .iter()
                .all(|l| matches!(l, CaseLabel::Pattern(..)))
        {
            errors.push((
                0,
                label_offset(second),
                format!("feature.not.supported.in.source.plural: (compiler.misc.feature.unnamed.variables), {source}, 22").into(),
            ));
        }
        if !group.arrow
            && let Some(first) = group.labels.first()
            && (binds(first)
                || group
                    .guard
                    .as_ref()
                    .is_some_and(|(expr, _)| expr.any_binding(true, &|_| true)))
        {
            let key = if falls && !group.body.is_empty() {
                Some("flows.through.to.pattern")
            } else if group.body.is_empty()
                && groups[index + 1..].iter().any(|g| !g.body.is_empty())
            {
                Some("flows.through.from.pattern")
            } else {
                None
            };
            if let Some(key) = key {
                errors.push((1, label_offset(first), key.into()));
            }
        }
        errors
    }

    /// `blanked` holds the slots of the switch's locals that an earlier case made blank.
    fn enter_case(
        &mut self,
        base: usize,
        mut arm: Arm,
        falls: bool,
        empty: bool,
        blanked: &mut Vec<Option<usize>>,
    ) -> Result<()> {
        if falls && empty {
            // An empty group reached by fallthrough from the previous group has no usable bindings.
            arm.bindings.clear();
        }
        // Bindings of earlier cases that share their hoisted slots hold none of their own.
        let aliases: Vec<_> = (base..self.locals.len())
            .map(|i| self.slot_aliases.get(&i).copied())
            .collect();
        // Aliases and constants javac gives no slot take up none.
        let widths: Vec<_> = (base..self.locals.len())
            .zip(&aliases)
            .map(|(i, alias)| alias.map_or_else(|| self.local_width(i), |_| 0))
            .collect();
        let shared = self.locals.split_off(base);
        self.forget_aliases_from(base);
        let first_slot = self.local_slots();
        let blanks = widths.iter().any(|&width| width > 0);
        let fallthrough = (falls && blanks).then(|| self.code.jump(0xa7, 0));
        let entered = !arm.switch_edges.is_empty() || !arm.jumps.is_empty();
        self.locals
            .extend(arm.bindings.iter().map(|b| (b.name.clone(), b.ty.clone())));
        if !arm.switch_edges.is_empty() {
            let locals = self.frame_locals();
            self.code.land_switch(&arm.switch_edges, locals);
        }
        self.land_all(arm.jumps)?;
        if !arm.bindings.is_empty() {
            self.code.case_entry(first_slot);
        }
        self.truncate_locals(base);
        if !shared.is_empty() {
            // Dispatch placed pattern bindings immediately after the selector.
            let width: usize = widths.iter().sum();
            let mut end = first_slot
                + arm
                    .bindings
                    .iter()
                    .map(|b| b.ty.width() as usize)
                    .sum::<usize>();
            for CaseBinding { ty, .. } in arm.bindings.iter().rev() {
                end -= ty.width() as usize;
                self.code.load(end, ty)?;
                self.code.store(end + width, ty)?;
            }
            // Locals of earlier cases are unassigned here. Their default values only satisfy
            // frames until the blank local analysis removes them. The dispatch enters each case
            // from outside the switch, so a local's first blank scope covers the later cases.
            // The last local with a slot is blank again in every case, which keeps the entry
            // frame apart from frames of the body.
            let slots: Vec<_> = widths
                .iter()
                .scan(first_slot, |next, &width| {
                    let slot = *next;
                    *next += width;
                    Some((width > 0).then_some(slot))
                })
                .collect();
            let known = slots.iter().zip(&*blanked).take_while(|(a, b)| a == b);
            let last = slots.iter().rposition(Option::is_some).unwrap_or(0);
            let first = if entered { known.count() } else { 0 }.min(last);
            *blanked = slots;
            for (index, (_, ty)) in shared.iter().enumerate().skip(first) {
                let Some(slot) = blanked[index] else {
                    continue;
                };
                let at = self.code.position();
                self.code.default_value(ty);
                self.code.store(slot, ty)?;
                self.scoped_locals.push(super::ScopedLocal {
                    depth: base + index + 1,
                    start: self.code.position(),
                    slot,
                    declaration: LocalDecl {
                        type_offset: 0,
                        erroneous_type: false,
                        name_in_initializer: false,
                        identity_span: None,
                        name_offset: 0,
                        annotations: vec![],
                        name: "<case-blank>".into(),
                        ty: Some(ty.clone()),
                        readonly: false,
                    },
                    blank_default: Some(at),
                    unassigned_at: at,
                });
            }
            self.locals.extend(shared);
            for (index, alias) in aliases.into_iter().enumerate() {
                if let Some(alias) = alias {
                    self.slot_aliases.insert(base + index, alias);
                }
            }
        }
        let shared = self.locals.len();
        for CaseBinding {
            name,
            ty,
            readonly,
            guard_reads,
        } in arm.bindings
        {
            // The pattern already checked the binding against everything except locals from earlier
            // cases.
            if self.locals[base..shared].iter().any(|(n, _)| *n == name) {
                return Err(format!("duplicate local '{name}'"));
            }
            let slot = self.push_local(&name, &ty);
            self.match_bindings.insert(self.locals.len() - 1);
            if !guard_reads.is_empty() {
                self.capture_uses.insert(name.clone(), guard_reads);
            }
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
            self.code.blank_jump(jump);
            self.code.blank_adopted(jump);
            self.land(jump)?;
        }
        Ok(())
    }

    /// javac's `switchResult` temporary for a switch expression with a handler. It is unassigned
    /// until a `yield` stores to it.
    fn declare_switch_result(&mut self, scope: usize, ty: &Type, blank: bool) -> Result<usize> {
        let slot = self.declare(&format!("<switch-result:{scope}>"), ty)?;
        let at = self.code.position();
        self.code.default_value(ty);
        self.code.store(slot, ty)?;
        if !blank {
            return Ok(slot);
        }
        self.scoped_locals.push(super::ScopedLocal {
            depth: self.locals.len(),
            start: self.code.position(),
            slot,
            declaration: LocalDecl {
                type_offset: 0,
                erroneous_type: false,
                name_in_initializer: false,
                identity_span: None,
                name_offset: 0,
                annotations: vec![],
                name: "<switch-result>".into(),
                ty: Some(ty.clone()),
                readonly: false,
            },
            blank_default: Some(at),
            unassigned_at: at,
        });
        Ok(slot)
    }

    fn handles_null(switch: &Switch) -> bool {
        switch.groups.iter().flat_map(|g| &g.labels).any(|l| {
            matches!(
                l,
                CaseLabel::Value {
                    expr: Expr::Null,
                    ..
                }
            )
        })
    }

    /// A pattern switch that javac's `TransPatterns` translates and ravac supports: type patterns
    /// and constants, at most one pattern per case and guards without bindings.
    fn indy_switch(&mut self, switch: &Switch, ty: &Type) -> Result<bool> {
        let primitive = self.primitive_type_switch();
        // Constants of these wrappers are primitive patterns, which ravac lowers itself.
        let primitive_constants = !primitive
            && types::wrapper_primitive(ty).is_some_and(|p| {
                matches!(p, Type::Long | Type::Float | Type::Double | Type::Boolean)
            })
            && switch.groups.iter().any(|g| {
                g.labels.iter().any(
                    |l| matches!(l, CaseLabel::Value { expr, .. } if !matches!(expr, Expr::Null)),
                )
            });
        // Attr checks patterns against the null type itself.
        let null_patterns = *ty == Type::Null
            && switch
                .groups
                .iter()
                .flat_map(|g| &g.labels)
                .any(|l| matches!(l, CaseLabel::Pattern(..)));
        if self.classes.source_level < 21
            || !ty.reference() && !primitive && *ty != Type::Boolean
            || null_patterns
            || primitive_constants
        {
            return Ok(false);
        }
        let mut patterns = false;
        for group in &switch.groups {
            if group.guard.as_ref().is_some_and(|(guard, _)| guard.invalid_guard().is_some()) {
                return Ok(false);
            }
            let mut count = 0;
            for label in &group.labels {
                match label {
                    CaseLabel::Pattern(Pattern::Bind(local, _), _) => {
                        count += 1;
                        let Some(target) = &local.ty else {
                            return Ok(false);
                        };
                        if !target.reference() && !primitive
                            || local.erroneous_type
                            || !local.annotations.is_empty()
                            || !self.classes.resolved_type(target)?
                        {
                            return Ok(false);
                        }
                    }
                    CaseLabel::Pattern(Pattern::Record(record), _) => {
                        count += 1;
                        // Guards of a switch that ravac lowers itself reserve no hoisted slots.
                        if self.hoist_disabled
                            || !group.arrow && declares_locals(&group.body)
                            || !self.indy_record(record)?
                        {
                            return Ok(false);
                        }
                    }
                    _ => {}
                }
            }
            patterns |= count > 0;
            if count > 0 && group.labels.len() > count
                || count > 1
                    && group
                        .labels
                        .iter()
                        .any(|l| matches!(l, CaseLabel::Pattern(p, _) if p.any_binding(&|_| true)))
            {
                return Ok(false);
            }
        }
        Ok(patterns || !self.direct_selector(switch, ty)?)
    }

    /// javac 23+ for targets 23+ passes primitive selectors and labels to `typeSwitch`.
    pub(super) fn primitive_type_switch(&self) -> bool {
        self.classes.compiler_level >= 23 && self.classes.target_level >= 23
    }

    /// A record pattern whose types are all resolved.
    fn indy_record(&mut self, record: &RecordPattern) -> Result<bool> {
        let Some(ty) = record.ty.declared() else {
            return Ok(false);
        };
        if !self.classes.resolved_type(ty)? {
            return Ok(false);
        }
        for component in &record.components {
            match component {
                Pattern::Record(nested) => {
                    if !self.indy_record(nested)? {
                        return Ok(false);
                    }
                }
                Pattern::Bind(local, _) => {
                    if local.erroneous_type
                        || !local.annotations.is_empty()
                        || local
                            .ty
                            .as_ref()
                            .is_some_and(|t| !self.classes.resolved_type(t).unwrap_or(false))
                    {
                        return Ok(false);
                    }
                }
            }
        }
        Ok(true)
    }

    /// Binds a pattern case's variables from the selector and tests its guard. A failed guard
    /// restarts the switch after this label. Returns whether the case can restart.
    fn indy_case(
        &mut self,
        group: &SwitchGroup,
        base: usize,
        bindings: Vec<CaseBinding>,
        (slot, selector): (usize, &Type),
        number: i32,
        (index, restart): (usize, usize),
        merged: Option<usize>,
    ) -> Result<bool> {
        let start = group.pattern_start();
        self.source_line(start);
        let shared = self.locals.len();
        let mut misses = vec![];
        let mut tests = vec![];
        let record = match group.labels.as_slice() {
            [CaseLabel::Pattern(Pattern::Record(record), _)] => Some(record),
            _ => None,
        };
        let records = record.is_some()
            || group
                .labels
                .iter()
                .any(|l| matches!(l, CaseLabel::Pattern(Pattern::Record(_), _)));
        let guarded = group.guard.as_ref().is_some_and(|(guard, _)| {
            !matches!(self.constant(guard), Ok(Some(Constant::Bool(true))))
        });
        if records {
            let labels: Vec<&RecordPattern> = group
                .labels
                .iter()
                .filter_map(|l| match l {
                    CaseLabel::Pattern(Pattern::Record(record), _) => Some(&**record),
                    _ => None,
                })
                .collect();
            let body = if group.block {
                &[][..]
            } else {
                &group.body[..]
            };
            self.hoist_case(&labels, group.guard.as_ref().map(|(guard, _)| guard), body);
        }
        if records && record.is_none() {
            misses = self.record_labels(group, (slot, selector), guarded, &mut tests)?;
        }
        if let Some(record) = record {
            // The labels already reported the pattern's errors.
            let reported = self.diagnostics.as_ref().map_or(0, |d| d.len());
            let label = self.record_case_label((slot, selector), record);
            if let Some(diagnostics) = self.diagnostics.as_deref_mut() {
                diagnostics.truncate(reported);
            }
            misses = label?;
            if !misses.is_empty() && !guarded {
                tests.push(self.code.jump(0xa7, 0));
            }
        }
        for CaseBinding {
            name,
            ty,
            readonly,
            guard_reads,
        } in bindings.into_iter().filter(|_| !records)
        {
            if self.locals[base..shared].iter().any(|(n, _)| *n == name) {
                return Err(format!("duplicate local '{name}'"));
            }
            let erroneous = matches!(ty, Type::Error(_) | Type::None);
            if !selector.reference() || !ty.original().reference() {
                let (converted, code) =
                    self.nested_code(|s| s.primitive_binding_value(slot, selector, &ty));
                match converted {
                    Ok(()) if !erroneous => self.code.append_expression(code)?,
                    // The label reported an inconvertible pattern.
                    _ if erroneous || self.diagnostics.as_ref().is_some_and(|d| !d.is_empty()) => {
                        self.code.default_value(&ty)
                    }
                    result => result?,
                }
            } else {
                self.code.load(slot, selector)?;
                self.cast_case_selector(selector, &ty)?;
            }
            // An enclosing binary or conditional expression declares the binding.
            let key = group.labels.iter().find_map(|label| match label {
                CaseLabel::Pattern(Pattern::Bind(local, _), _) if local.name == name => {
                    Some(local.name_offset)
                }
                _ => None,
            });
            self.pending_alias = key.and_then(|key| self.hoisted_slot(key));
            let binding = self.push_local(&name, &ty);
            self.code.store(binding, &ty)?;
            self.match_bindings.insert(self.locals.len() - 1);
            if !guard_reads.is_empty() {
                self.capture_uses.insert(name.clone(), guard_reads);
            }
            if self.classes.debug.vars {
                self.code
                    .start_local(self.locals.len(), binding, &name, &ty);
            }
            if readonly {
                self.final_locals.insert(
                    name.clone(),
                    (self.loops.len(), AssignmentError::FinalLocal),
                );
                self.finals.local_writes.insert(name);
            }
        }
        if !records
            && group
                .labels
                .iter()
                .all(|l| matches!(l, CaseLabel::Pattern(..)))
        {
            let body = if group.block {
                &[][..]
            } else {
                &group.body[..]
            };
            self.hoist_case(&[], group.guard.as_ref().map(|(guard, _)| guard), body);
        }
        // javac tests each of several patterns again before the guard.
        let types: Vec<&Type> = group
            .labels
            .iter()
            .filter_map(|label| match label {
                CaseLabel::Pattern(Pattern::Bind(local, _), _) if !records => local.ty.as_ref(),
                _ => None,
            })
            .collect();
        if types.len() > 1 {
            for (i, ty) in types.iter().enumerate() {
                self.code.load(slot, selector)?;
                let erased = ty.erased();
                let class = erased.class_name().ok_or("pattern requires a class")?;
                self.code.indexed(0xc1, self.pool.class(&class), 0);
                let miss = self.jump_if(0x99, -1);
                if i + 1 < types.len() || group.guard.is_none() {
                    tests.push(self.code.jump(0xa7, 0));
                }
                if i + 1 < types.len() {
                    self.land(miss)?;
                } else {
                    misses.push(miss);
                }
            }
        }
        let guard = group
            .guard
            .as_ref()
            .map(|(guard, _)| guard)
            .filter(|guard| !matches!(self.constant(guard), Ok(Some(Constant::Bool(true)))));
        let scope = self.locals.len();
        let mut taken = None;
        let guarded = guard.is_some();
        let body = if let Some(guard) = guard {
            self.land_all(std::mem::take(&mut tests))?;
            let outer = self.guard_locals.replace(scope);
            let jumps = self.unscanned(|s| s.guard_jumps(guard));
            self.guard_locals = outer;
            let (jumps, missed, state) = jumps?;
            // Attr's `caseGuard` joins the label's and the guard's bindings.
            let mut clash = false;
            for binding in guard.bindings(true) {
                let declared = group.labels.iter().any(|label| {
                    matches!(label, CaseLabel::Pattern(pattern, _)
                        if pattern.any_binding(&|name| name == binding.name))
                });
                if declared && self.clashed_bindings.insert(binding.name_offset) {
                    clash = true;
                }
            }
            if clash {
                self.match_binding_exists(group.offset)?;
            }
            misses.extend(missed);
            taken = Some(state);
            jumps
        } else {
            tests
        };
        // Lower drops the restart of a guard that always holds.
        let holds = taken.is_some() && !self.code.alive();
        if misses.is_empty() && (!guarded || holds) {
            // A label that always matches, like javac's `t || true`, leaves no restart.
            let mut body = body;
            if self.code.wide() && (records || !types.is_empty()) {
                body.push(self.code.jump(0xa7, 0));
            }
            self.land_all(body)?;
            if let Some(taken) = taken {
                self.finals = taken;
            }
            return Ok(false);
        }
        // A record's bindings may be unassigned where its components fail.
        let scope = if records { shared } else { scope };
        let hidden = self.hide_bindings(scope);
        let count = hidden.len();
        self.land_all(misses)?;
        let labels = if records {
            group.labels.len()
        } else {
            types.len().max(1)
        };
        self.source_line(merged.or(start));
        self.code.integer(number + labels as i32, self.pool);
        self.code.store(index, &Type::Int)?;
        self.code.goto(restart)?;
        self.restore_bindings(scope, hidden);
        self.match_bindings.extend(scope..scope + count);
        self.land_all(body)?;
        if let Some(taken) = taken {
            self.finals = taken;
        }
        Ok(true)
    }

    /// javac's `handleSwitch` for several patterns in one label, at least one a record: each label
    /// tests its type if the labels' types differ, then its unrolled guard. Returns the jumps taken
    /// when the last label does not match.
    fn record_labels(
        &mut self,
        group: &SwitchGroup,
        (slot, selector): (usize, &Type),
        guarded: bool,
        tests: &mut Vec<usize>,
    ) -> Result<Vec<usize>> {
        let mut types = vec![];
        for label in &group.labels {
            let ty = match label {
                CaseLabel::Pattern(Pattern::Record(record), _) => {
                    // javac declares every label's synthetic records before testing any.
                    self.hoist_record(record, false);
                    self.hoisted_slot(hoisting::record_key(record));
                    record.ty.declared().cloned()
                }
                CaseLabel::Pattern(Pattern::Bind(local, _), _) => local.ty.clone(),
                _ => None,
            };
            types.push(ty.ok_or("pattern label without a type")?.erased());
        }
        let different = types.iter().any(|t| *t != types[0]);
        let mut misses = vec![];
        for (i, (label, ty)) in group.labels.iter().zip(&types).enumerate() {
            let mut label_misses = vec![];
            if different {
                self.code.load(slot, selector)?;
                let class = ty.class_name().ok_or("pattern requires a class")?;
                self.code.indexed(0xc1, self.pool.class(&class), 0);
                label_misses.push(self.jump_if(0x99, -1));
            }
            if let CaseLabel::Pattern(Pattern::Record(record), _) = label {
                // The labels already reported the pattern's errors.
                let reported = self.diagnostics.as_ref().map_or(0, |d| d.len());
                let label = self.record_case_label((slot, selector), record);
                if let Some(diagnostics) = self.diagnostics.as_deref_mut() {
                    diagnostics.truncate(reported);
                }
                label_misses.extend(label?);
            }
            if i + 1 < types.len() {
                tests.push(self.code.jump(0xa7, 0));
                self.land_all(label_misses)?;
            } else {
                if !label_misses.is_empty() && !guarded {
                    tests.push(self.code.jump(0xa7, 0));
                }
                misses = label_misses;
            }
        }
        Ok(misses)
    }

    /// javac's jumps for a guard that is true, keeping pattern bindings in scope. Returns the jumps
    /// to the body, jumps to the restart and the state in the body. Falls through when false.
    fn guard_jumps(&mut self, guard: &Expr) -> Result<(Vec<usize>, Vec<usize>, FinalAssignments)> {
        if !guard.any_binding(true, &|_| true) {
            let scope = self.locals.len();
            let branch = self.condition_jumps(guard, true)?;
            // Bindings when false do not reach the restart.
            self.truncate_locals(scope);
            return Ok((branch.jumps, vec![], branch.taken));
        }
        if let Expr::And(a, b, _) = guard {
            let left: HashSet<&str> = a.bindings(true).iter().map(|l| l.name.as_str()).collect();
            if b.bindings(true)
                .iter()
                .all(|l| !left.contains(l.name.as_str()))
            {
                let first = self.condition_jumps(a, false)?;
                let (body, mut misses, taken) = self.guard_jumps(b)?;
                misses.splice(0..0, first.jumps);
                return Ok((body, misses, taken));
            }
        }
        let branch = self.condition_jumps(guard, false)?;
        let body = vec![self.code.jump(0xa7, 0)];
        let taken = std::mem::replace(&mut self.finals, branch.taken);
        Ok((body, branch.jumps, taken))
    }

    /// When targeting older class files javac uses Object as the
    /// typeSwitch selector, even for a switch on a concrete record.
    pub(super) fn cast_case_selector(&mut self, selector: &Type, target: &Type) -> Result<()> {
        let source = if self.classes.compiler_level >= 23 && self.classes.target_level < 23 {
            Type::Object("java/lang/Object".into())
        } else {
            selector.erased()
        };
        if !types::assignable(self.classes, &source, &target.erased())? {
            self.checkcast(target)?;
        }
        Ok(())
    }

    /// javac's `Attr`: a switch over an int-convertible or enum selector without patterns or `case
    /// null` is not a pattern switch.
    fn direct_selector(&mut self, switch: &Switch, ty: &Type) -> Result<bool> {
        let null = switch.groups.iter().flat_map(|g| &g.labels).any(|l| {
            matches!(
                l,
                CaseLabel::Value {
                    expr: Expr::Null,
                    ..
                }
            )
        });
        Ok(!null
            && match ty {
                Type::Int | Type::Short | Type::Byte | Type::Char => true,
                Type::Object(n) => {
                    n == "java/lang/String"
                        || self.classes.get(n)?.flags & ENUM != 0
                        || types::wrapper_primitive(ty).is_some_and(|p| {
                            matches!(p, Type::Int | Type::Short | Type::Byte | Type::Char)
                        })
                }
                _ => false,
            })
    }

    /// javac's `Lower.visitStringSwitch`: stores the selector and maps it to the label's position
    /// with a switch on its hash code. Returns the keys for the switch on the position.
    fn string_positions(
        &mut self,
        labels: Vec<(String, usize, usize)>,
        switch: &Switch,
        covered: Option<coverage::CoverageStart>,
    ) -> Result<Vec<(i32, usize)>> {
        let string = Type::Object("java/lang/String".into());
        let scope = self.locals.len();
        let selector = self.declare(&format!("<switch-string:{scope}>"), &string)?;
        self.code.store(selector, &string)?;
        if let Some(start) = covered {
            let range = self.moved_selector_range(switch);
            self.cover_since(start, self.code.position(), range, coverage::STATEMENT);
        }
        self.source_line(Some(switch.offset));
        let index = self.declare(&format!("<switch-index:{scope}>"), &Type::Int)?;
        self.code.op(0x02, 1);
        self.code.store(index, &Type::Int)?;
        self.code.load(selector, &string)?;
        let hash_code = self.pool.method("java/lang/String", "hashCode", "()I");
        self.code.indexed(0xb6, hash_code, 0);
        let mut hashes: indexmap::IndexMap<i32, Vec<(&str, usize)>> = Default::default();
        for (text, position, _) in &labels {
            hashes
                .entry(super::serialization::java_hash(text))
                .or_default()
                .push((text, *position));
        }
        let locals: Vec<Type> = self.frame_locals();
        let mut exits = vec![];
        let defaults = if hashes.is_empty() {
            self.code.op(0x57, -1);
            vec![]
        } else {
            let mut keys: Vec<_> = hashes.keys().enumerate().map(|(i, h)| (*h, i)).collect();
            let (edges, defaults) = self.code.integer_switch(&mut keys);
            let mut edges: Vec<_> = edges.into_iter().map(Some).collect();
            edges.sort_by_key(|edge| edge.unwrap().0);
            let equals = self
                .pool
                .method("java/lang/String", "equals", "(Ljava/lang/Object;)Z");
            for (case, (_, texts)) in hashes.iter().enumerate() {
                let (_, edge) = edges[case].take().unwrap();
                self.code.land_switch(&[edge], locals.clone());
                let mut miss = None;
                let mut mapped = vec![];
                for (i, (text, position)) in texts.iter().rev().enumerate() {
                    if let Some(jump) = miss.take() {
                        self.land(jump)?;
                    }
                    self.code.load(selector, &string)?;
                    self.emit_string(text);
                    self.code.indexed(0xb6, equals, -1);
                    let jump = self.jump_if(0x99, -1);
                    if i + 1 == texts.len() {
                        mapped.push(jump);
                    } else {
                        miss = Some(jump);
                    }
                    self.code.integer(*position as i32, self.pool);
                    self.code.store(index, &Type::Int)?;
                    if covered.is_none() || i + 1 < texts.len() {
                        mapped.push(self.code.jump(0xa7, 0));
                    }
                }
                if covered.is_some() {
                    // The `break` follows the `if`, whose end `genStat` reads.
                    self.land_all(std::mem::take(&mut mapped))?;
                    self.code.resolve_pending();
                    mapped.push(self.code.jump(0xa7, 0));
                    self.code.resolve_pending();
                }
                exits.extend(mapped);
            }
            defaults
        };
        if let Some(&last) = exits.last()
            && self.code.elide_goto(last)
        {
            exits.pop();
        }
        self.land_all(exits)?;
        if !defaults.is_empty() {
            self.code.land_switch(&defaults, locals);
        }
        if covered.is_some() {
            let start = self.coverage_start();
            self.coverage_positions.extend(start.map(|start| (switch.offset, start)));
        }
        if let Some((scope, ty)) = self.string_switch_result.take() {
            let stash = self.stash_operands()?;
            let slot = self.declare_switch_result(scope, &ty, true)?;
            self.string_switch_declared = Some((stash, slot));
        }
        self.code.load(index, &Type::Int)?;
        Ok(labels
            .into_iter()
            .map(|(_, position, group)| (position as i32, group))
            .collect())
    }

    pub(super) fn throw_unmatched(&mut self) {
        let (name, constructor, args) = if self.classes.source_level < 21 {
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
    }

    fn switch_body(
        &mut self,
        switch: &Switch,
        context: Option<YieldContext>,
    ) -> Result<SwitchOutcome> {
        let scope = self.locals.len();
        if !self.code.empty_stack() {
            return Err("switch requires an empty operand stack".into());
        }
        // javac stashes the operand stack of a switch expression with `try` before the enum map.
        let (map, held) = if context.is_some() && switch.has_try() {
            (None, Some(self.code.held_items().to_vec()))
        } else {
            self.coverage_selector = self.coverage_start();
            (Some(self.prepare_enum_map(switch)?), None)
        };
        let scoped = self.scoped_locals.len();
        let stashed = self.code.uninitialized_stash();
        let thrown = held.as_ref().map(|_| self.thrown.clone());
        let result =
            self.recovering_targets(|s| s.switch_body_with_map(switch, context, map));
        self.code.mark_uninitialized_stash(stashed);
        if result.is_err() {
            // Overload resolution may retry the argument in a fresh code buffer.
            // Discard local ranges and exceptions belonging to the failed attempt.
            self.scoped_locals.truncate(scoped);
            if let Some(thrown) = thrown {
                self.thrown = thrown;
            }
            // Callers release the operands they hold before they look at the error.
            if let Some(held) = held {
                self.code.restore_held(held);
            }
        }
        self.truncate_locals(scope);
        result
    }

    fn switch_body_with_map(
        &mut self,
        switch: &Switch,
        context: Option<YieldContext>,
        map: Option<bool>,
    ) -> Result<SwitchOutcome> {
        // Only a switch expression with a try defers its enum map. Reuse
        // the caller's scan, which includes all nested switch expressions.
        let has_try = map.is_none();
        let expression = context.is_some();
        let scope = self.locals.len();
        let result = match &context {
            Some(
                context @ (YieldContext::Standalone
                | YieldContext::PendingArgument
                | YieldContext::AnonymousQualifier
                | YieldContext::Assignment(_)
                | YieldContext::Argument(_)),
            ) if !self.probing_types && has_try => {
                // If the probe fails, actual compilation reports the error.
                let ty = match context {
                    YieldContext::Assignment(ty) | YieldContext::Argument(ty) => Some(ty.clone()),
                    _ => self
                        .type_probe(&mut Pool::default())
                        .switch_value(switch, context.clone())
                        .ok(),
                };
                ty.filter(|ty| *ty != Type::Void)
            }
            _ => None,
        };
        let patterns = switch
            .groups
            .iter()
            .flat_map(|g| &g.labels)
            .any(|l| matches!(l, CaseLabel::Pattern(..)));
        // Like javac, a switch with `try` stashes the operand stack and declares its result before
        // the selector. TransPatterns' temporaries come first.
        let trans_patterns = patterns
            || switch.groups.iter().flat_map(|g| &g.labels).any(|l| {
                matches!(
                    l,
                    CaseLabel::Value {
                        expr: Expr::Null,
                        ..
                    }
                )
            });
        let mut stash = vec![];
        // javac's `switchResult` for a condition with `try` takes a slot but holds nothing.
        let condition_try = matches!(context, Some(YieldContext::Condition(..)))
            && !self.probing_types
            && has_try
            && self.code.empty_stack();
        // Lower evaluates a string selector and its temporaries before the switch on them.
        let string_selector = (result.is_some() || condition_try)
            && !trans_patterns
            && self
                .type_probe(&mut Pool::default())
                .expr(&switch.selector)
                .ok()
                == Some(Type::Object("java/lang/String".into()));
        let mut deferred = None;
        if condition_try && string_selector {
            deferred = Some((scope, Type::Boolean));
        } else if condition_try && !trans_patterns {
            stash = self.stash_operands()?;
            self.declare_switch_result(scope, &Type::Boolean, true)?;
        }
        let mut result = match result {
            Some(ty) if string_selector => {
                deferred = Some((scope, ty.clone()));
                Some((usize::MAX, ty))
            }
            Some(ty) if !trans_patterns => {
                stash = self.stash_operands()?;
                Some((self.declare_switch_result(scope, &ty, true)?, ty))
            }
            Some(ty) => Some((usize::MAX, ty)),
            None => None,
        };
        let expected = match &context {
            Some(
                YieldContext::Assignment(ty)
                | YieldContext::Argument(ty)
                | YieldContext::Applicability(ty)
                | YieldContext::Coerce(ty, _),
            ) => Some(ty.clone()),
            Some(YieldContext::Condition(..)) | None => None,
            Some(_) if result.is_some() => None,
            Some(context) if self.pool.emitting && !self.probing_types => self
                .type_probe(&mut Pool::default())
                .switch_value(switch, context.clone())
                .ok()
                .filter(|ty| *ty != Type::Void),
            Some(_) => None,
        };
        let covered = match map {
            Some(_) => self.coverage_selector.take(),
            None => self.coverage_start(),
        };
        let map_on_stack = match map {
            Some(map) => map,
            None => self.prepare_enum_map(switch)?,
        };
        let failed = self.failed_value_site;
        // TransPatterns and Lower's string switch store the selector in a statement.
        if expression
            && (trans_patterns
                || string_selector
                || self.evidence(&switch.selector).is_some_and(|ty| {
                    matches!(&ty, Type::Object(n) if n == "java/lang/String")
                }))
        {
            self.source_line(Some(switch.offset));
        }
        // javac's variable for the selector takes its slot before the selector runs.
        let reserved = ((!self.binding_roots.is_empty()
                || matches!(*switch.selector, Expr::Switch(_)))
            && (trans_patterns
                || self.evidence(&switch.selector).is_some_and(|ty| {
                    matches!(&ty, Type::Object(n) if n == "java/lang/String")
                })))
        .then(|| self.reserve_slots(1));
        let map_held = map_on_stack && switch.selector.branches();
        if map_held {
            self.code.hold_below(vec![Held::Value(Type::Int.array_of(1))])?;
        }
        let selector = self.materialized_expr(&switch.selector);
        if map_held {
            self.code.release(1);
        }
        if let Some(scope) = reserved {
            self.truncate_locals(scope);
        }
        let mut ty = selector?;
        let read = ty
            .intersection_bounds()
            .map(|_| self.code.stack_type(&ty));
        let outer_string_result = std::mem::replace(&mut self.string_switch_result, deferred);
        let outer_string_declared = self.string_switch_declared.take();
        let erroneous = self.failed_since(&ty, failed);
        // The unresolved selector type was already reported. Like javac's error type, the switch
        // covers everything.
        let unresolved = !self.classes.resolved_type(&ty)?;
        if unresolved {
            ty = Type::Object("java/lang/Object".into());
        }
        let typed = switch.type_unnamed_labels(&ty);
        let switch = typed.as_ref().unwrap_or(switch);
        // javac attributes a void selector's labels against `void` and reports only them.
        let void_selector = ty == Type::Void && self.diagnostics.is_some();
        if void_selector {
            self.code.op(0x01, 1);
            // Without label errors, javac's Lower rejects the selector's null check.
            if !switch.groups.is_empty()
                && switch
                    .groups
                    .iter()
                    .flat_map(|g| &g.labels)
                    .all(|l| matches!(l, CaseLabel::Default(_)))
            {
                self.lower_error(
                    switch.selector_offset,
                    BodyError::MethodDeclaration(
                        "compiler.err.operator.cant.be.applied: <*nullchk*>, void".into(),
                    ),
                );
            }
        }
        if ty == Type::Void && !void_selector {
            return Err("invalid switch selector".into());
        }
        // Without a result slot, a `yield` across cleanup stores into the selector's slot.
        let stack = expression && (result.is_some() || condition_try || !has_try);
        let direct = if map_on_stack {
            Some(DirectSwitch::EnumMap)
        } else if !erroneous
            && !unresolved
            && !patterns
            && (stack || !expression)
            && self.direct_selector(switch, &ty)?
        {
            Some(DirectSwitch::Plain)
        } else {
            None
        };
        if map_on_stack && !matches!(&ty, Type::Object(n) if self.classes.get(n)?.flags & ENUM != 0)
        {
            return Err("enum switch map without an enum selector".into());
        }
        let indy = direct.is_none()
            && !erroneous
            && !unresolved
            && (stack || !expression)
            && self.indy_switch(switch, &ty)?;
        if indy && ty == Type::Null {
            // TransPatterns tests a `null` selector as an `Object`.
            ty = Type::Object("java/lang/Object".into());
        }
        self.coverage_selector = covered.filter(|_| direct.is_some());
        let merge_plan = if indy {
            Some(self.merge_plan(switch, &ty)?).filter(|plan| plan.merges())
        } else {
            None
        };
        let selector_name = format!("<switch:{scope}>");
        let slot = if direct.is_some() {
            usize::MAX
        } else {
            if indy && !Self::handles_null(switch) && ty.reference() {
                self.check_not_null(value_site(&switch.selector));
            }
            let slot = self.declare(&selector_name, &ty)?;
            self.code.store(slot, &ty)?;
            if void_selector {
                self.code.op(0x57, -1);
            }
            slot
        };
        // javac's selector variable has the type that the read left on the stack.
        let stored = match (&read, ty.intersection_bounds()) {
            (Some(read), Some(bounds)) if indy && *read != ty.erased() => {
                let mut bounds = bounds.to_vec();
                bounds.retain(|b| !infer::is_object(b));
                if bounds.first().map(Type::erased).as_ref() != Some(read) {
                    bounds.insert(0, read.clone());
                }
                Some((self.locals.len() - 1, Type::from_bounds(bounds)))
            }
            _ => None,
        };
        if !indy && trans_patterns {
            if let Some((slot, ty)) = &mut result {
                stash = self.stash_operands()?;
                *slot = self.declare_switch_result(scope, ty, true)?;
            } else if condition_try {
                stash = self.stash_operands()?;
                self.declare_switch_result(scope, &Type::Boolean, true)?;
            }
        }
        let restart = if indy {
            let index = self.declare(&format!("<switch-index:{scope}>"), &Type::Int)?;
            self.source_line(Some(switch.offset));
            self.code.op(0x03, 1);
            self.code.store(index, &Type::Int)?;
            if trans_patterns && let Some((slot, ty)) = &mut result {
                stash = self.stash_operands()?;
                *slot = self.declare_switch_result(scope, ty, true)?;
            } else if trans_patterns && condition_try {
                stash = self.stash_operands()?;
                self.declare_switch_result(scope, &Type::Boolean, true)?;
            }
            let mut locals = self.frame_locals();
            if let Some((local, stored)) = &stored {
                locals = primitive_tests::with_temps(locals, &[(self.slot_at(*local), stored)]);
            }
            Some((index, self.code.mark(locals)))
        } else {
            None
        };
        let label_start = self.diagnostic_len();
        let mut dispatch = if (erroneous || unresolved) && !patterns {
            self.erroneous_dispatch(switch)?
        } else if indy {
            // Labels emit no code here. Patterns bind in their cases.
            let outer = std::mem::take(&mut self.code);
            let hoisting = std::mem::replace(&mut self.hoist_disabled, true);
            let dispatch = self.switch_dispatch(
                switch,
                &Expr::Name(selector_name, None),
                slot,
                &ty,
                unresolved,
                direct,
                Some(&stored.as_ref().map_or(&ty, |(_, ty)| ty).erased()),
            );
            self.hoist_disabled = hoisting;
            self.code = outer;
            let mut dispatch = dispatch?;
            let info = dispatch
                .indy
                .as_mut()
                .ok_or("missing pattern switch labels")?;
            let (index, _) = restart.unwrap();
            if let Some(plan) = &merge_plan {
                // A merged case has one label, the first case's.
                let mut removed: Vec<i32> = plan
                    .continued()
                    .into_iter()
                    .filter_map(|g| info.numbers[g].take())
                    .collect();
                removed.sort_unstable_by(|a, b| b.cmp(a));
                for n in removed {
                    info.labels.remove(n as usize);
                    info.keys.retain(|&(key, _)| key != n);
                    for (key, _) in &mut info.keys {
                        if *key > n {
                            *key -= 1;
                        }
                    }
                    for number in info.numbers.iter_mut().flatten() {
                        if *number > n {
                            *number -= 1;
                        }
                    }
                }
            }
            for arm in &mut dispatch.groups {
                arm.jumps.clear();
                arm.switch_edges.clear();
            }
            let enum_selector = match &ty {
                Type::Object(n) if self.classes.get(n)?.flags & ENUM != 0 => Some(n.as_str()),
                _ => None,
            };
            // javac 23+ passes the selector's own type for targets 23+.
            let (method, descriptor) = match enum_selector {
                Some(_) => ("enumSwitch", ty.erased().descriptor()),
                None if self.classes.compiler_level >= 23 && self.classes.target_level >= 23 => {
                    ("typeSwitch", read.as_ref().unwrap_or(&ty).erased().descriptor())
                }
                None => ("typeSwitch", "Ljava/lang/Object;".into()),
            };
            let call = self.pool.switch_bootstrap(
                method,
                &descriptor,
                std::mem::take(&mut info.labels),
            )?;
            self.code.load(slot, &ty)?;
            if !ty.reference() && !self.primitive_type_switch() {
                self.convert(&ty, &Type::Object("java/lang/Object".into()))?;
            }
            self.code.load(index, &Type::Int)?;
            self.code.invoke_dynamic(call, -ty.width());
            let (edges, defaults) = self.code.integer_switch(&mut info.keys);
            for (group, edge) in edges {
                dispatch.groups[group].switch_edges.push(edge);
            }
            match info.default {
                Some(group) => dispatch.groups[group].switch_edges.extend(defaults),
                None => dispatch.unmatched_switch = defaults,
            }
            dispatch
        } else {
            let hoisting = std::mem::replace(&mut self.hoist_disabled, true);
            let dispatch = self.switch_dispatch(
                switch,
                &Expr::Name(selector_name, None),
                slot,
                &ty,
                unresolved,
                direct,
                None,
            );
            self.hoist_disabled = hoisting;
            dispatch?
        };
        if let Some((local, stored)) = stored {
            self.locals[local].1 = stored.clone();
            ty = stored;
        }
        self.string_switch_result = outer_string_result;
        if let Some((stashed, slot)) =
            std::mem::replace(&mut self.string_switch_declared, outer_string_declared)
        {
            stash = stashed;
            if let Some((result_slot, _)) = &mut result {
                *result_slot = slot;
            }
        } else if string_selector {
            stash = self.stash_operands()?;
            match &mut result {
                Some((slot, ty)) => *slot = self.declare_switch_result(scope, ty, true)?,
                None => _ = self.declare_switch_result(scope, &Type::Boolean, true)?,
            }
        }
        let cases = self.locals.len();
        let mut restarted = false;
        if !expression {
            self.breaks.push(JumpTarget {
                switch: true,
                ..self.jump_target()
            });
        }
        dispatch.exhaustive |= unresolved && patterns;
        if (expression || dispatch.enhanced)
            && let Some(name) = dispatch.bad_supertype.take()
        {
            let message = self.classes.bad_class_message(&name, false);
            let kind = BodyError::FlowBadClass(name);
            self.flow_issue(Some(switch.selector_offset), kind, || message)?;
        } else if (expression || dispatch.enhanced) && !dispatch.exhaustive {
            self.case_error(
                switch.offset,
                BodyError::SwitchFlow(if expression {
                    "compiler.err.not.exhaustive"
                } else {
                    "compiler.err.not.exhaustive.statement"
                }),
            )?;
        }
        if (expression || indy) && !dispatch.unmatched_switch.is_empty() {
            // Like javac's `Lower.addDefaultIfNeeded`, the default comes first.
            let edges = std::mem::take(&mut dispatch.unmatched_switch);
            let locals = self.frame_locals();
            self.code.land_switch(&edges, locals);
            self.throw_unmatched();
        }
        if let Some(context) = context {
            let stack = stack && result.is_none() && !matches!(context, YieldContext::Condition(..));
            self.yields.push(YieldTarget {
                offset: switch.offset,
                slot: result
                    .as_ref()
                    .map(|(slot, _)| *slot)
                    .or((!stack).then_some(slot)),
                reload: result.is_some(),
                stash: std::mem::take(&mut stash),
                result: result.map(|(_, ty)| ty),
                expected,
                crossing: vec![],
                context,
                exits: vec![],
                void_arms: vec![],
                state: None,
                taken: vec![],
                taken_state: None,
                resources: self.resources.len(),
            });
        }
        let mut initial = self.finals.clone();
        let mut direct = initial.clone();
        let mut exits = vec![];
        let mut joined = None;
        let mut falls = false;
        let mut last_case = self.locals.len();
        let mut previous_nonempty = false;
        let mut mixed = false;
        let mut structure = vec![];
        let schedules = match &merge_plan {
            Some(plan) => plan.schedules(switch.groups.len()),
            None => vec![],
        };
        let mut merge = merged_cases::MergeState::default();
        merge.site = self.merge_site(switch);
        let mut merge_top = 0;
        let mut blanked = vec![];
        let label_end = self.diagnostic_len();
        let label_marks = std::mem::take(&mut dispatch.label_marks);
        let mut body_marks = vec![];
        for (index, (group, arm)) in switch.groups.iter().zip(dispatch.groups).enumerate() {
            body_marks.push(self.diagnostic_len());
            self.recovering &= group.arrow;
            if falls && previous_nonempty && !expression && self.pool.emitting {
                self.classes
                    .warnings
                    .borrow_mut()
                    .push(crate::lint::Warning {
                        offset: group.offset,
                        kind: crate::lint::WarningKind::Fallthrough,
                    });
            }
            previous_nonempty = !group.body.is_empty();
            if falls {
                self.finals.unassigned.clear();
                self.finals.merge(direct.clone());
            } else {
                self.finals = direct.clone();
                self.join_dead_writes();
            }
            for name in &arm.label_inits {
                self.finals.unassigned.remove(name);
            }
            self.assign_case_addresses(&group.labels);
            // Like javac's Attr, report mixed case forms once at the first mismatch.
            if !mixed && group.arrow != switch.groups[0].arrow {
                mixed = true;
                self.case_error(
                    group.offset,
                    BodyError::MethodDeclaration("compiler.err.switch.mixing.case.types".into()),
                )?;
            }
            let unnamed_source = (self.classes.compiler_level >= 22
                && self.classes.source_level < 22)
                .then_some(self.classes.source_level);
            structure.extend(Self::check_case_structure(
                &switch.groups,
                index,
                falls,
                unnamed_source,
            ));
            let mut previous = self.locals.len();
            last_case = previous;
            let mut arm = arm;
            let bindings = if indy {
                std::mem::take(&mut arm.bindings)
            } else {
                vec![]
            };
            let schedule = schedules.get(index).filter(|s| s.depth > 0);
            if !schedule.is_some_and(|s| s.continues) {
                self.enter_case(cases, arm, falls, group.body.is_empty(), &mut blanked)?;
            }
            let number = dispatch.indy.as_ref().and_then(|info| info.numbers[index]);
            if let Some(schedule) = schedule {
                let plan = merge_plan.as_ref().unwrap();
                let record = match group.labels.as_slice() {
                    [CaseLabel::Pattern(Pattern::Record(record), _)] => &**record,
                    _ => return Err("merged case without a record label".into()),
                };
                if schedule
                    .before
                    .iter()
                    .any(|e| matches!(e, merged_cases::MergeEvent::Top))
                {
                    merge.previous = previous;
                    merge_top = number.ok_or("merged case without a label")?;
                    let run = plan.run_of(index).ok_or("merged case outside its run")?;
                    let mut records = HashMap::default();
                    let mut cases = vec![];
                    for (g, other) in switch.groups.iter().enumerate() {
                        if let [CaseLabel::Pattern(Pattern::Record(r), _)] = other.labels.as_slice()
                        {
                            records.insert(g, hoisting::record_key(r));
                            if run.contains(&g) {
                                let body = if other.block {
                                    &[][..]
                                } else {
                                    &other.body[..]
                                };
                                cases.push((
                                    &**r,
                                    other.guard.as_ref().map(|(guard, _)| guard),
                                    body,
                                ));
                            }
                        }
                    }
                    self.hoist_merged(&cases, plan.unified(&records));
                }
                let checks = &plan.checks[&index];
                self.merge_before(&schedule.before, checks, record, &mut merge, (slot, &ty))?;
                previous = self.locals.len();
                let (nested, current) = merge
                    .innermost()
                    .ok_or("merged case outside a nested switch")?;
                // The shared record is bound; the switch's selector only types its pattern.
                self.merged_prefix = Some(Self::consumed_paths(checks, schedule.depth));
                let site = Some(merge.innermost_site());
                let restarts =
                    self.indy_case(group, cases, bindings, (slot, &ty), current, nested, site);
                self.merged_prefix = None;
                if restarts? {
                    merge.levels.last_mut().unwrap().restarted = true;
                }
            } else if let (Some(number), Some(restart)) = (number, restart)
                && (!falls || group.guard.is_some())
            {
                restarted |=
                    self.indy_case(group, cases, bindings, (slot, &ty), number, restart, None)?;
            } else if !group.body.is_empty() {
                // Only reachable with javac's flows.through.to.pattern; keep the names resolvable.
                for binding in bindings {
                    self.push_local(&binding.name, &binding.ty);
                    self.match_bindings.insert(self.locals.len() - 1);
                }
            }
            let bound = self.locals.len();
            let covered = self.coverage_start();
            let list;
            if group.arrow {
                let start = if group.block {
                    self.locals.len()
                } else {
                    previous
                };
                falls = self.scoped(start, |s| {
                    let scope = s.locals.len();
                    let falls = s.statements(&group.body)?;
                    s.close_block(scope)?;
                    Ok(falls)
                })?;
                if self.recovering {
                    // AssignAnalyzer appends a `break`.
                    self.take_dead_writes();
                }
                list = covered.and_then(|at| self.cover_case(at, group, falls && !expression));
                if indy {
                    // Like javac, bindings keep their slots until the switch ends.
                    self.truncate_locals(bound);
                    self.retire_case_locals(previous);
                } else {
                    self.truncate_locals(previous);
                }
            } else {
                // javac 22+ (`patchCompletingNormallyCases`): falling into a guarded case runs a
                // copy of the following statements instead of the guard.
                let copied = &switch.groups[index + 1..];
                let copy = indy
                    && copied.first().is_some_and(|g| {
                        let synthetic_guard = g.labels.iter().any(|l| {
                            matches!(l, CaseLabel::Pattern(Pattern::Record(r), _)
                                if !r.components.is_empty())
                        });
                        (g.guard.is_some() || synthetic_guard)
                            && g.labels.iter().all(|l| {
                                !matches!(l, CaseLabel::Pattern(p, _) if p.any_binding(&|_| true))
                            })
                            && !g
                                .guard
                                .as_ref()
                                .is_some_and(|(guard, _)| guard.any_binding(true, &|_| true))
                    });
                falls = self.scoped(previous, |s| {
                    let mut falls = s.statements(&group.body)?;
                    if copy {
                        for next in copied {
                            if !falls {
                                break;
                            }
                            falls = s.statements(&next.body)?;
                        }
                    }
                    Ok(falls)
                })?;
                list = covered.and_then(|at| self.cover_case(at, group, false));
                if copy && falls {
                    merge_state(&mut joined, &self.finals);
                    exits.push(self.code.jump(0xa7, 0));
                    falls = false;
                }
                let mut keep = if indy { bound } else { previous };
                if !declares_locals(&group.body)
                    && self.slot_aliases.keys().any(|&i| i >= previous && i < keep)
                {
                    // `indy_switch` keeps record cases with body locals out of this path.
                    self.truncate_locals(keep);
                    self.retire_case_locals(previous);
                    keep = self.locals.len();
                } else {
                    for (i, (name, _)) in self.locals[previous..keep].iter_mut().enumerate() {
                        *name = format!("<case-slot:{}>", previous + i);
                    }
                }
                for stmt in group.body.iter().flat_map(Statement::each) {
                    if let Stmt::Local(local, init) = &stmt.kind {
                        direct.unassigned.insert(local.name.clone());
                        for name in self.reused_addresses.names(local.name_offset) {
                            for state in [&mut direct, &mut initial] {
                                state.unassigned.insert(name.clone());
                                state.local_writes.remove(name);
                            }
                        }
                        // A direct case entry bypasses the initializer. Carry the
                        // write only along the fall-through path, which may end
                        // before a later label. Final locals still forbid writes.
                        if init.is_some() && local.readonly {
                            direct.local_writes.insert(local.name.clone());
                        } else if init.is_some() && falls {
                            self.finals.local_writes.insert(local.name.clone());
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
                    self.case_error(
                        group.end,
                        BodyError::SwitchFlow("compiler.err.rule.completes.normally"),
                    )?;
                    self.code.op(0x01, 1);
                    self.code.op(0xbf, -1);
                    falls = false;
                    continue;
                }
                merge_state(&mut joined, &self.finals);
                let site = self.appended_break(group);
                self.source_line(site);
                exits.push(self.code.jump(0xa7, 0));
                falls = false;
            }
            if let Some(start) = covered {
                self.code.resolve_pending();
                self.cover_since(start, self.code.position(), list, coverage::TARGET);
            }
            if let Some(schedule) = schedules.get(index)
                && !schedule.after.is_empty()
            {
                let top = (merge_top, restart.ok_or("merged case without a restart")?);
                self.merge_after(&schedule.after, &mut merge, top)?;
                if merge.levels.is_empty() {
                    // The merged case's locals keep their slots until the switch ends.
                    self.retire_case_locals(merge.previous);
                }
            }
        }
        restarted |= merge.top_restarted;
        self.switch_site = self.last_pattern_case(switch).map(|index| {
            let merged = merge_plan.as_ref().is_some_and(|plan| plan.run_of(index).is_some());
            if merged { merge.site } else { switch.groups[index].offset }
        });
        self.order_case_diagnostics(label_start, label_end, &label_marks, &body_marks);
        if indy && falls && !expression {
            // TransPatterns appends a `break` to a last case that completes normally.
            let site = switch.groups.last().and_then(|group| self.appended_break(group));
            self.source_line(site);
            merge_state(&mut joined, &self.finals);
            exits.push(self.code.jump(0xa7, 0));
            falls = false;
        }
        if restarted {
            // javac resolves the restart jumps after the cases, which keeps the final exit jump.
            self.code.fix_position();
        }
        if falls {
            if expression {
                self.case_error(
                    switch.end,
                    BodyError::SwitchFlow("compiler.err.switch.expression.completes.normally"),
                )?;
                self.code.op(0x01, 1);
                self.code.op(0xbf, -1);
                falls = false;
            }
            if dispatch.direct_unmatched
                || dispatch.unmatched.is_some() && !expression && !dispatch.enhanced
            {
                // `handleSwitch` replaces `inits` with those before the cases.
                self.finals.unassigned.clear();
            }
            merge_state(&mut joined, &self.finals);
        }
        // Like javac's Attr, check structure and dominance after the bodies.
        let dominated = dispatch
            .dominated
            .iter()
            .map(|&at| (at, Cow::Borrowed("pattern.dominated")));
        structure.sort_by_key(|&(pass, ..)| pass);
        let structure = structure.into_iter().map(|(_, at, key)| (at, key));
        for (at, key) in structure.chain(dominated) {
            self.case_error(
                at,
                BodyError::MethodDeclaration(format!("compiler.err.{key}")),
            )?;
        }
        let open_range = !indy
            && dispatch.unmatched.is_none()
            && self.ends_open_range(last_case, self.locals.len());
        self.close_scoped_locals(cases)?;
        self.truncate_locals(cases);
        if let Some(edge) = dispatch.unmatched {
            if expression || dispatch.enhanced {
                if falls {
                    exits.push(self.code.jump(0xa7, 0));
                }
                self.land(edge)?;
                self.throw_unmatched();
            } else {
                exits.push(edge);
                merge_state(&mut joined, &initial);
            }
        }
        self.close_scoped_locals(scope)?;
        self.truncate_locals(scope);
        if expression {
            let target = self.yields.pop().unwrap();
            if self.classes.compiler_level >= 25 {
                // Lower builds new switches for enums and strings, without an end position.
                let rebuilt = !indy
                    && matches!(&ty, Type::Object(n) if n == "java/lang/String"
                        || self.classes.get(n).is_ok_and(|c| c.flags & ENUM != 0));
                self.source_line(Some(if rebuilt { switch.offset } else { switch.end }));
            }
            if target.exits.is_empty() && target.taken.is_empty() {
                let code = if switch.groups.is_empty() {
                    "compiler.err.switch.expression.empty"
                } else {
                    "compiler.err.switch.expression.no.result.expressions"
                };
                self.case_error(switch.offset, BodyError::MethodDeclaration(code.into()))?;
                let ty = match target.context {
                    YieldContext::Assignment(t)
                    | YieldContext::Argument(t)
                    | YieldContext::Applicability(t)
                    | YieldContext::Coerce(t, _) => t,
                    YieldContext::Condition(..) => Type::Boolean,
                    _ => Type::Object("java/lang/Object".into()),
                };
                self.restore_stash(&target.stash)?;
                self.code.default_value(&ty);
                self.finals = initial;
                return Ok(SwitchOutcome::Value(ty));
            }
            if matches!(target.context, YieldContext::Condition(..)) {
                self.restore_stash(&target.stash)?;
                // javac's `endScopes` for the stashed operands, the last case's locals and the
                // temporaries for the selector and index reads the position.
                let string = ty == Type::Object("java/lang/String".into());
                if !target.stash.is_empty()
                    || indy
                    || open_range
                    || string && !switch.groups.is_empty()
                {
                    self.code.fix_position();
                }
                self.land_all(target.exits.into_iter().map(|e| e.jump).collect())?;
                // No `yield` reaches an outcome that their constants rule out.
                let (state, taken) = match (target.state, target.taken_state) {
                    (Some(state), Some(taken)) => (state, taken),
                    (Some(state), None) => (state.clone(), self.unreachable_state(state)),
                    (None, Some(taken)) => (self.unreachable_state(taken.clone()), taken),
                    (None, None) => return Err("yield without an exit".into()),
                };
                self.finals = state;
                return Ok(SwitchOutcome::Condition(ConditionBranch {
                    jumps: target.taken,
                    taken,
                    primitive_boolean: true,
                }));
            }
            if !target.void_arms.is_empty() {
                let argument = matches!(target.context, YieldContext::PendingArgument);
                let mut values = target.exits;
                for exit in &values {
                    self.land(exit.jump)?;
                }
                values.retain(|e| e.ty != Type::Void);
                self.finals = target.state.unwrap();
                if values.is_empty() && !argument {
                    return Ok(SwitchOutcome::Value(Type::Void));
                }
                for offset in target.void_arms {
                    self.report_body_error(offset, BodyError::VoidNotAllowed)?;
                }
                self.failed_value_site = Some(switch.offset);
                let result = if argument && !values.is_empty() {
                    switch_result(self.classes, &values)?
                } else {
                    Type::Null
                };
                self.restore_stash(&target.stash)?;
                self.code.default_value(&result);
                return Ok(SwitchOutcome::Value(result));
            }
            let result = if matches!(target.context, YieldContext::ConditionalOperand)
                && let Some(ty) = recovered_switch_result(&target.exits)
            {
                ty
            } else {
                switch_result(self.classes, &target.exits)?
            };
            // javac's `endScopes` for the selector and index temporaries reads the position.
            let switch_temps =
                indy || ty == Type::Object("java/lang/String".into()) && !switch.groups.is_empty();
            let Some(slot) = target.slot else {
                let frame = target.expected.clone().unwrap_or_else(|| result.clone());
                if self.pool.emitting && !self.probing_types && self.diagnostic_count() == 0 {
                    let checked = match &target.expected {
                        Some(_) => vec![&result],
                        None => target.exits.iter().map(|e| &e.ty).collect(),
                    };
                    for ty in checked {
                        if !self.same_switch_value(ty, &frame)? {
                            return Err("switch expression value of unexpected type".into());
                        }
                    }
                }
                let locals = self.frame_locals();
                self.code.land_values(
                    target.exits.into_iter().map(|e| e.jump).collect(),
                    locals,
                    &frame,
                )?;
                if switch_temps {
                    self.code.resolve_pending();
                }
                self.finals = target.state.unwrap();
                return Ok(SwitchOutcome::Value(result));
            };
            if target.reload {
                let (stacked, stored): (Vec<_>, Vec<_>) =
                    target.exits.into_iter().partition(|e| e.stacked);
                if !stored.is_empty() {
                    self.land_all(stored.into_iter().map(|e| e.jump).collect())?;
                    self.code.load(slot, &result)?;
                }
                let locals = self.frame_locals();
                self.restore_stash(&target.stash)?;
                self.code.land_values(
                    stacked.into_iter().map(|e| e.jump).collect(),
                    locals,
                    &result,
                )?;
                // javac's `endScopes` for the result temporary reads the position too.
                self.code.resolve_pending();
                self.finals = target.state.unwrap();
                return Ok(SwitchOutcome::Value(result));
            }
            let mut done = vec![];
            for exit in target.exits {
                if exit.ty == result
                    || exit.ty.reference()
                        && result.reference()
                        && types::assignable(self.classes, &exit.ty.erased(), &result.erased())?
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
            Ok(SwitchOutcome::Value(result))
        } else {
            if dispatch.direct_unmatched {
                merge_state(&mut joined, &initial);
            }
            let mut exits = exits;
            if let Some(at) = self.code.position().checked_sub(3) {
                let breaks = &mut self.breaks.last_mut().unwrap().exits;
                if let Some(i) = exits.iter().position(|&j| j == at) {
                    if self.code.elide_goto(at) {
                        exits.remove(i);
                        self.join_elided();
                    }
                } else if let Some(i) = breaks.iter().position(|&j| j == at)
                    && self.code.elide_goto(at)
                {
                    breaks.remove(i);
                    self.join_elided();
                }
            }
            self.land_all(exits)?;
            // Flow leaves liveness as it was before a switch without cases.
            let continues = joined.is_some() || switch.groups.is_empty();
            self.finals = joined.unwrap_or(initial);
            let falls = self.finish_break_target(continues)?;
            // javac's `endScopes` for the selector and index temporaries of TransPatterns or
            // Lower's string switch reads the position.
            let string_temps =
                ty == Type::Object("java/lang/String".into()) && !switch.groups.is_empty();
            if indy || string_temps || open_range {
                if string_temps && !indy {
                    self.source_line(Some(switch.end));
                }
                self.code.resolve_pending();
                self.code.set_pending_line(None);
            }
            if !dispatch.unmatched_switch.is_empty() {
                let locals = self.frame_locals();
                self.code.land_switch(&dispatch.unmatched_switch, locals);
            }
            Ok(SwitchOutcome::Statement(falls))
        }
    }
}

/// Last local named `name` declared directly in a case before `group`.
fn block_local<'s>(
    switch: &'s Switch,
    group: usize,
    name: &str,
) -> Option<(&'s LocalDecl, Option<&'s LocatedExpr>)> {
    switch.groups[..group]
        .iter()
        .filter(|g| !g.arrow)
        .flat_map(|g| &g.body)
        .flat_map(|statement| match &statement.kind {
            Stmt::Locals(locals) => locals.iter().collect(),
            _ => vec![statement],
        })
        .filter_map(|statement| match &statement.kind {
            Stmt::Local(local, init) if local.name == name => Some((&**local, init.as_ref())),
            _ => None,
        })
        .last()
}

/// javac's `makeImmediateItem(pt, value)`: the constant read as a number of type `pt`.
fn immediate(value: &Constant, pt: &Type) -> Option<Literal> {
    let (int, long, double) = match *value {
        Constant::Byte(n) => (n.into(), n.into(), n.into()),
        Constant::Short(n) => (n.into(), n.into(), n.into()),
        Constant::Char(n) => (n.into(), n.into(), n.into()),
        Constant::Int(n) => (n, n.into(), n.into()),
        Constant::Long(n) => (n as i32, n, n as f64),
        Constant::Float(n) => (n as i32, n as i64, n.into()),
        Constant::Double(n) => (n as i32, n as i64, n),
        Constant::Bool(_) | Constant::Text(_) => return None,
    };
    Some(match pt {
        Type::Int => Literal::Int(int),
        Type::Short => Literal::Int((int as i16).into()),
        Type::Byte => Literal::Int((int as i8).into()),
        Type::Char => Literal::Int((int as u16).into()),
        Type::Long => Literal::Long(long),
        Type::Float => Literal::Float(
            (match *value {
                Constant::Long(n) => n as f32,
                Constant::Double(n) => n as f32,
                Constant::Float(n) => n,
                _ => int as f32,
            })
            .to_bits(),
        ),
        Type::Double => Literal::Double(double.to_bits()),
        _ => return None,
    })
}

/// A type variable or an array of them, to which no erased type is assignable.
fn type_variable_element(ty: &Type) -> bool {
    match ty {
        Type::Variable(..) | Type::Capture(_) => true,
        Type::Array(inner, _) => type_variable_element(inner),
        _ => false,
    }
}
