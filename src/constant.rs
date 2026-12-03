use crate::syntax::{BinaryOp, Compare, Expr, Result, Shift, Type};

pub enum Constant {
    Long(i64),
    Int(i32),
    Bool(bool),
    Text(String),
}

impl std::fmt::Display for Constant {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Long(n) => n.fmt(f),
            Self::Int(n) => n.fmt(f),
            Self::Bool(b) => b.fmt(f),
            Self::Text(s) => s.fmt(f),
        }
    }
}

fn long_op(a: i64, b: i64, op: BinaryOp) -> Option<Constant> {
    Some(Constant::Long(match op {
        BinaryOp::BitAnd => a & b,
        BinaryOp::BitOr => a | b,
        BinaryOp::BitXor => a ^ b,
        BinaryOp::Add => a.wrapping_add(b),
        BinaryOp::Sub => a.wrapping_sub(b),
        BinaryOp::Mul => a.wrapping_mul(b),
        BinaryOp::Div if b != 0 => a.wrapping_div(b),
        BinaryOp::Rem if b != 0 => a.wrapping_rem(b),
        _ => return None,
    }))
}

fn comparison(a: Constant, op: Compare, b: Constant) -> Option<bool> {
    use Constant::*;
    let order = match (a, b) {
        (Bool(a), Bool(b)) if matches!(op, Compare::Eq | Compare::Ne) => a.cmp(&b),
        (Text(a), Text(b)) if matches!(op, Compare::Eq | Compare::Ne) => a.cmp(&b),
        (Int(a), Int(b)) => a.cmp(&b),
        (Long(a), Long(b)) => a.cmp(&b),
        (Int(a), Long(b)) => i64::from(a).cmp(&b),
        (Long(a), Int(b)) => a.cmp(&i64::from(b)),
        _ => return None,
    };
    Some(match op {
        Compare::Eq => order.is_eq(),
        Compare::Ne => order.is_ne(),
        Compare::Lt => order.is_lt(),
        Compare::Le => order.is_le(),
        Compare::Gt => order.is_gt(),
        Compare::Ge => order.is_ge(),
    })
}

pub fn member(expr: &Expr) -> Option<(Option<String>, &str)> {
    match expr {
        Expr::Name(name, _) => Some((None, name)),
        Expr::Field(base, name, _) => {
            let (prefix, last) = member(base)?;
            Some((
                Some(prefix.map_or_else(|| last.to_owned(), |p| format!("{p}/{last}"))),
                name,
            ))
        }
        _ => None,
    }
}

pub fn evaluate(
    expr: &Expr,
    field: &impl Fn(&Expr) -> Result<Option<Constant>>,
) -> Result<Option<Constant>> {
    evaluate_with_casts(expr, field, &|_, _, _| {})
}

pub fn evaluate_with_casts(
    expr: &Expr,
    field: &impl Fn(&Expr) -> Result<Option<Constant>>,
    cast: &impl Fn(&Type, &Expr, crate::syntax::CastSite),
) -> Result<Option<Constant>> {
    let evaluate = |expr: &Expr| evaluate_with_casts(expr, field, cast);
    use Constant::*;
    match expr {
        Expr::String(s) => Ok(Some(Text(s.clone()))),
        Expr::Long(n) => Ok(Some(Long(*n))),
        Expr::Int(n) => Ok(Some(Int(*n))),
        Expr::Boolean(b) => Ok(Some(Bool(*b))),
        Expr::ReferenceCast(ty, operand, site, annotations) => {
            let Some(value) = evaluate(operand)? else {
                return Ok(None);
            };
            if annotations.is_empty() {
                cast(ty, operand, *site);
            }
            let integer = match value {
                Int(n) => i64::from(n),
                Long(n) => n,
                Bool(_) if *ty == Type::Boolean => return Ok(Some(value)),
                Text(_) if matches!(ty, Type::Object(n) if n == "java/lang/String") => {
                    return Ok(Some(value));
                }
                _ => return Ok(None),
            };
            Ok(match ty {
                Type::Byte => Some(Int(i32::from(integer as i8))),
                Type::Short => Some(Int(i32::from(integer as i16))),
                Type::Int => Some(Int(integer as i32)),
                Type::Long => Some(Long(integer)),
                _ => None,
            })
        }
        Expr::Conditional(condition, yes, no, _) => {
            let Some(Bool(take_yes)) = evaluate(condition)? else {
                return Ok(None);
            };
            let (Some(yes), Some(no)) = (evaluate(yes)?, evaluate(no)?) else {
                return Ok(None);
            };
            Ok(match (yes, no) {
                (Int(a), Long(b)) => Some(Long(if take_yes { a.into() } else { b })),
                (Long(a), Int(b)) => Some(Long(if take_yes { a } else { b.into() })),
                (a @ Int(_), b @ Int(_))
                | (a @ Long(_), b @ Long(_))
                | (a @ Bool(_), b @ Bool(_))
                | (a @ Text(_), b @ Text(_)) => Some(if take_yes { a } else { b }),
                _ => None,
            })
        }
        Expr::Not(e) => Ok(match evaluate(e)? {
            Some(Bool(value)) => Some(Bool(!value)),
            _ => None,
        }),
        Expr::And(a, b) | Expr::Or(a, b) => Ok(match (evaluate(a)?, evaluate(b)?) {
            (Some(Bool(a)), Some(Bool(b))) => Some(Bool(if matches!(expr, Expr::And(..)) {
                a && b
            } else {
                a || b
            })),
            _ => None,
        }),
        Expr::Compare(a, op, b) => Ok(match (evaluate(a)?, evaluate(b)?) {
            (Some(a), Some(b)) => comparison(a, *op, b).map(Bool),
            _ => None,
        }),
        Expr::Plus(e) => Ok(evaluate(e)?.filter(|v| matches!(v, Int(_) | Long(_)))),
        Expr::Neg(e) => Ok(match evaluate(e)? {
            Some(Int(n)) => Some(Int(n.wrapping_neg())),
            Some(Long(n)) => Some(Long(n.wrapping_neg())),
            _ => None,
        }),
        Expr::Binary(left, BinaryOp::Shift(op), right) => {
            let value = evaluate(left)?;
            let distance = match evaluate(right)? {
                Some(Int(n)) => n as u32,
                Some(Long(n)) => n as u32,
                _ => return Ok(None),
            };
            Ok(match value {
                Some(Int(n)) => Some(Int(match op {
                    Shift::Left => n.wrapping_shl(distance),
                    Shift::Right => n.wrapping_shr(distance),
                    Shift::UnsignedRight => (n as u32).wrapping_shr(distance) as i32,
                })),
                Some(Long(n)) => Some(Long(match op {
                    Shift::Left => n.wrapping_shl(distance),
                    Shift::Right => n.wrapping_shr(distance),
                    Shift::UnsignedRight => (n as u64).wrapping_shr(distance) as i64,
                })),
                _ => None,
            })
        }
        Expr::Binary(left, op, right) => {
            let (Some(l), Some(r)) = (evaluate(left)?, evaluate(right)?) else {
                return Ok(None);
            };
            Ok(match (l, r) {
                (Int(a), Int(b)) => match op {
                    BinaryOp::BitAnd => Some(Int(a & b)),
                    BinaryOp::BitOr => Some(Int(a | b)),
                    BinaryOp::BitXor => Some(Int(a ^ b)),
                    BinaryOp::Add => Some(Int(a.wrapping_add(b))),
                    BinaryOp::Sub => Some(Int(a.wrapping_sub(b))),
                    BinaryOp::Mul => Some(Int(a.wrapping_mul(b))),
                    BinaryOp::Div if b != 0 => Some(Int(a.wrapping_div(b))),
                    BinaryOp::Rem if b != 0 => Some(Int(a.wrapping_rem(b))),
                    _ => None,
                },
                (Bool(a), Bool(b)) => match op {
                    BinaryOp::BitAnd => Some(Bool(a & b)),
                    BinaryOp::BitOr => Some(Bool(a | b)),
                    BinaryOp::BitXor => Some(Bool(a ^ b)),
                    _ => None,
                },
                (Long(a), Long(b)) => long_op(a, b, *op),
                (Int(a), Long(b)) => long_op(i64::from(a), b, *op),
                (Long(a), Int(b)) => long_op(a, i64::from(b), *op),
                (l, r)
                    if *op == BinaryOp::Add && (matches!(l, Text(_)) || matches!(r, Text(_))) =>
                {
                    Some(Text(format!("{l}{r}")))
                }
                _ => None,
            })
        }
        Expr::Name(_, _) | Expr::Field(..) => field(expr),
        _ => Ok(None),
    }
}
