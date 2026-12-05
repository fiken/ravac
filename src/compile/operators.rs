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

    /// Sjekker operandene etter unboxing.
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

/// Typen et ugyldig operatoruttrykk får videre. En referanseoperand beholder typen sin, så
/// `!n instanceof Integer` ikke gir en ny feil. Følgefeil i samme uttrykk har samme posisjon og
/// filtreres bort slik javac gjør.
fn recovery_type(operand: Option<&Type>, natural: Type) -> Type {
    match operand {
        Some(ty) if ty.reference() => ty.clone(),
        _ => natural,
    }
}

/// Om en operand til `!`, `&&` eller `||` er boolsk etter unboxing.
pub(super) fn boolean(ty: &Type) -> bool {
    conversions::unboxed(ty).as_ref().unwrap_or(ty) == &Type::Boolean
}

fn integral(ty: &Type) -> bool {
    ty.numeric() && ty.numeric_kind() <= 1
}

/// En binær operand slik javac viser den i diagnoser, og typen verdien har på stakken.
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

    /// Rapporterer en ugyldig binær operasjon og fjerner operandene fra stakken.
    /// Returnerer typen uttrykket får videre, se [`recovery_type`]. Ved sammensatt tilordning er det
    /// variabelens type.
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
        if failed {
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

    /// Rapporterer `&&` eller `||` med en ikke-boolsk operand. Venstre operand er enten på stakken
    /// eller allerede kompilert til hopp (`Void`).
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

    /// Hoppet en avvist betingelse kompileres til, slik at stakken og kontrollflyten forblir gyldige.
    pub(super) fn rejected_condition_jump(&mut self, when_true: bool) -> usize {
        self.code.integer(0, self.pool);
        self.code.jump(if when_true { 0x9a } else { 0x99 }, -1)
    }

    /// Rapporterer en ugyldig unær operasjon og erstatter operanden med en standardverdi.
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

    /// Den deklarerte typen til en operand av `!`, `&&` eller `||`, når diagnosene skal posisjoneres.
    /// Da avvises en ikke-boolsk operand med javacs operatorfeil i stedet for å avbryte.
    pub(super) fn condition_operand(&self, value: &Expr) -> Option<Type> {
        self.diagnostics.as_ref()?;
        self.probe_value_type(value)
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
            let unboxed = conversions::unboxed(&declared).unwrap_or_else(|| declared.clone());
            (unboxed, declared.clone())
        } else {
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
                let on_true = self.code.jump(0x9a, -1);
                self.code.op(0x04, 1);
                let end = self.code.jump(0xa7, -1);
                self.code.finish_condition(
                    vec![on_true],
                    false,
                    end,
                    self.locals.iter().map(|(_, ty)| ty.clone()).collect(),
                )?;
                Ok(Type::Boolean)
            }
            UnaryOp::Complement => {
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
