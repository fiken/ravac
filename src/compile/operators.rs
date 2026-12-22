use super::*;

pub(super) enum OperatorKind {
    Arithmetic,
    Bitwise,
    Shift,
    Relational,
}

impl OperatorKind {
    pub(super) fn of(op: BinaryOp) -> Self {
        match op {
            BinaryOp::BitAnd | BinaryOp::BitOr | BinaryOp::BitXor => Self::Bitwise,
            BinaryOp::Shift(_) => Self::Shift,
            _ => Self::Arithmetic,
        }
    }

    /// Checks operands after unboxing.
    pub(super) fn accepts(&self, left: &Type, right: &Type) -> bool {
        match self {
            Self::Arithmetic | Self::Relational => left.numeric() && right.numeric(),
            Self::Bitwise => {
                (*left == Type::Boolean && *right == Type::Boolean)
                    || (integral(left) && integral(right))
            }
            Self::Shift => integral(left) && integral(right),
        }
    }
}

/// Recovery type for an invalid operator expression. Keep a reference operand's type so `!n
/// instanceof Integer` produces no further error. Filter cascading errors at the same position like
/// javac.
fn recovery_type(operand: Option<&Type>, natural: Type) -> Type {
    match operand {
        Some(ty) if ty.reference() => ty.clone(),
        _ => natural,
    }
}

/// javac's `BinaryEqualityOperator.getKind`: `None` without an operator, else whether a
/// numeric or boolean comparison has matching operands after unboxing.
pub(super) fn equality_comparable(left: &Type, right: &Type) -> Option<bool> {
    let primitive = |t: &Type| !t.reference() && *t != Type::Null;
    let unary = |t: &Type| types::unboxed(t).unwrap_or_else(|| t.clone());
    let (left, right) = match (primitive(left), primitive(right)) {
        (false, false) => return Some(true),
        (true, true) => (left.clone(), right.clone()),
        _ => (unary(left), unary(right)),
    };
    if !primitive(&left) || !primitive(&right) {
        return None;
    }
    Some(left.numeric() && right.numeric() || left == Type::Boolean && right == Type::Boolean)
}

/// Whether an operand of `!`, `&&` or `||` is boolean after unboxing.
pub(super) fn boolean(ty: &Type) -> bool {
    types::unboxed(ty).as_ref().unwrap_or(ty) == &Type::Boolean
}

fn integral(ty: &Type) -> bool {
    ty.numeric() && ty.numeric_kind() <= 1
}

/// Binary operand as javac displays it in diagnostics, with its stack type.
pub(super) struct Operand<'t> {
    pub declared: &'t Type,
    pub stacked: &'t Type,
    pub offset: usize,
}

impl Context<'_, '_> {
    pub(super) fn report_body_error(&mut self, offset: usize, kind: BodyError) -> Result<()> {
        if let Some(errors) = self.diagnostics.as_deref_mut() {
            errors.push(BodyDiagnostic { offset, kind });
            Ok(())
        } else {
            Err(kind.plain_message(self.classes))
        }
    }

    /// Marks an erroneous operand at its (possibly parenthesized) position for [`Self::reject_binary`].
    pub(super) fn note_failed_operand(&mut self, operand: &Expr, offset: usize) {
        if self.failed_value(operand) {
            self.failed_value_site = Some(offset);
        }
    }

    /// Reports an invalid binary operation and removes its operands from the stack. Returns the
    /// expression's [`recovery_type`], or the variable's type for a compound assignment.
    pub(super) fn reject_binary(
        &mut self,
        op: &'static str,
        operator: usize,
        operands: [Operand<'_>; 2],
        compound: bool,
    ) -> Result<Type> {
        let voids: Vec<_> = operands
            .iter()
            .filter(|o| *o.declared == Type::Void)
            .map(|o| o.offset)
            .collect();
        let failed = operands
            .iter()
            .any(|o| Some(o.offset) == self.failed_value_site);
        if failed || !compound {
            self.failed_value_site = Some(operator);
        }
        if failed && voids.is_empty() {
        } else if voids.is_empty() || compound {
            let types = operands.iter().map(|o| o.declared.clone()).collect();
            self.report_body_error(operator, BodyError::Operator(op, types))?;
        } else {
            for offset in voids {
                self.report_body_error(offset, BodyError::VoidNotAllowed)?;
            }
        }
        for operand in operands.iter().rev() {
            self.discard(operand.stacked);
        }
        if compound {
            return Ok(operands[0].declared.clone());
        }
        let first = operands
            .iter()
            .map(|o| o.declared)
            .find(|t| **t != Type::Void);
        Ok(recovery_type(first, Type::Int))
    }

    /// Reports a non-boolean operand of `&&` or `||`. The left operand is on the stack or already
    /// compiled to branches (`Void`).
    pub(super) fn reject_logical(
        &mut self,
        op: &'static str,
        site: OperatorSite,
        (left, left_stacked): (&Type, &Type),
        right: &Type,
    ) -> Result<()> {
        let operands = [
            Operand {
                declared: left,
                stacked: left_stacked,
                offset: site.left,
            },
            Operand {
                declared: right,
                stacked: right,
                offset: site.right,
            },
        ];
        self.reject_binary(op, site.operator, operands, false)?;
        self.failed_value_site = Some(site.operator);
        Ok(())
    }

    /// Branch emitted for a rejected condition to keep the stack and control flow valid.
    pub(super) fn rejected_condition_jump(&mut self, when_true: bool) -> usize {
        self.code.integer(0, self.pool);
        self.jump_if(if when_true { 0x9a } else { 0x99 }, -1)
    }

    /// Reports an invalid unary operation and replaces the operand with a default value.
    pub(super) fn reject_unary(
        &mut self,
        op: UnaryOp,
        site: OperatorSite,
        declared: &Type,
        stacked: &Type,
    ) -> Result<Type> {
        if *declared == Type::Void {
            self.report_body_error(site.left, BodyError::VoidNotAllowed)?;
        } else {
            if self.failed_value_site != Some(site.left) {
                self.report_body_error(
                    site.operator,
                    BodyError::Operator(op.symbol(), vec![declared.clone()]),
                )?;
            }
            self.discard(stacked);
        }
        let natural = if op == UnaryOp::Not {
            Type::Boolean
        } else {
            Type::Int
        };
        let recovery = recovery_type(Some(declared).filter(|t| **t != Type::Void), natural);
        self.code.default_value(&recovery);
        Ok(recovery)
    }

    /// Declared type of an operand of `!`, `&&` or `||` for positioned diagnostics. Report javac's
    /// operator error for a non-boolean operand and continue.
    pub(super) fn condition_operand(&self, value: &Expr) -> Option<Type> {
        self.diagnostics.as_ref()?;
        self.probe_value_type(value)
    }

    /// Whether a condition to diagnose has another type than `boolean`.
    pub(super) fn mistyped_condition(&self, value: &Expr) -> bool {
        self.condition_operand(value).is_some_and(|ty| !boolean(&ty))
    }

    pub(super) fn discard(&mut self, ty: &Type) {
        match ty.width() {
            _ if *ty == Type::Void => {}
            2 => self.code.op(0x58, -2),
            _ => self.code.op(0x57, -1),
        }
    }

    pub(super) fn unary_value(
        &mut self,
        op: UnaryOp,
        value: &Expr,
        site: OperatorSite,
    ) -> Result<Type> {
        let declared = self.expr(value)?;
        let operand_failed = self.failed_value(value);
        let (ty, stacked) = if op == UnaryOp::Complement {
            let unboxed = types::unboxed(&declared).unwrap_or_else(|| declared.clone());
            (unboxed, declared.clone())
        } else {
            self.start_value(&declared, None, value, Some(site.right));
            let unboxed = self.unbox_operand(&declared)?;
            (unboxed.clone(), unboxed)
        };
        let valid = match op {
            UnaryOp::Not => ty == Type::Boolean,
            UnaryOp::Neg | UnaryOp::Plus => ty.numeric(),
            UnaryOp::Complement => integral(&ty),
        };
        if !valid {
            let result = self.reject_unary(op, site, &declared, &stacked)?;
            if operand_failed || op == UnaryOp::Not {
                self.failed_value_site = Some(site.operator);
            }
            return Ok(result);
        }
        if op == UnaryOp::Not && self.failed_value(value) {
            self.failed_value_site = Some(site.operator);
        }
        match op {
            UnaryOp::Not => {
                let on_true = self.jump_if(0x9a, -1);
                self.code.op(0x04, 1);
                let end = self.code.jump(0xa7, -1);
                self.code
                    .finish_condition(vec![on_true], false, end, self.frame_locals())?;
                Ok(Type::Boolean)
            }
            UnaryOp::Complement => {
                self.start_value(&declared, None, value, Some(site.right));
                self.binary_value(declared, BinaryOp::BitXor, &Expr::Int(-1), site, false)
            }
            UnaryOp::Neg | UnaryOp::Plus => {
                if op == UnaryOp::Neg {
                    self.code.op(0x74 + ty.numeric_kind(), 0);
                }
                Ok(if ty.numeric_kind() == 0 {
                    Type::Int
                } else {
                    ty
                })
            }
        }
    }
}
