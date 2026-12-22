mod numeric;
mod text;

use crate::syntax::{BinaryOp, Compare, Expr, Result, Shift, Type, UnaryOp};

#[derive(Clone)]
pub enum Constant {
    Byte(i8),
    Short(i16),
    Char(u16),
    Float(f32),
    Double(f64),
    Long(i64),
    Int(i32),
    Bool(bool),
    Text(String),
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

fn float_op<T>(a: T, b: T, op: BinaryOp) -> Option<T>
where
    T: std::ops::Add<Output = T>
        + std::ops::Sub<Output = T>
        + std::ops::Mul<Output = T>
        + std::ops::Div<Output = T>
        + std::ops::Rem<Output = T>,
{
    Some(match op {
        BinaryOp::Add => a + b,
        BinaryOp::Sub => a - b,
        BinaryOp::Mul => a * b,
        BinaryOp::Div => a / b,
        BinaryOp::Rem => a % b,
        _ => return None,
    })
}

fn comparison(a: Constant, op: Compare, b: Constant) -> Option<bool> {
    use Constant::*;
    let order = match (a, b) {
        (Bool(a), Bool(b)) if matches!(op, Compare::Eq | Compare::Ne) => a.cmp(&b),
        (Text(a), Text(b)) if matches!(op, Compare::Eq | Compare::Ne) => {
            use crate::syntax::unicode::utf16_units;
            if a == b || utf16_units(&a).eq(utf16_units(&b)) {
                return Some(matches!(op, Compare::Eq));
            }
            return Some(matches!(op, Compare::Ne));
        }
        (a, b) => {
            let order = match Constant::promote(a, b)? {
                (Int(a), Int(b)) => Some(a.cmp(&b)),
                (Long(a), Long(b)) => Some(a.cmp(&b)),
                (Float(a), Float(b)) => a.partial_cmp(&b),
                (Double(a), Double(b)) => a.partial_cmp(&b),
                _ => return None,
            };
            let Some(order) = order else {
                return Some(matches!(op, Compare::Ne));
            };
            order
        }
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
    evaluate_node(expr, field, cast, &|e| evaluate_with_casts(e, field, cast))
}

pub(crate) fn evaluate_node(
    expr: &Expr,
    field: &impl Fn(&Expr) -> Result<Option<Constant>>,
    cast: &impl Fn(&Type, &Expr, crate::syntax::CastSite),
    evaluate: &impl Fn(&Expr) -> Result<Option<Constant>>,
) -> Result<Option<Constant>> {
    use Constant::*;
    match expr {
        Expr::String(s) => Ok(Some(Text(s.clone()))),
        Expr::Char(n) => Ok(Some(Char(*n))),
        Expr::Float(n) => Ok(Some(Float(*n))),
        Expr::Double(n) => Ok(Some(Double(*n))),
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
            Ok(value.cast(ty))
        }
        Expr::Conditional(condition, yes, no, _) => {
            let Some(Bool(take_yes)) = evaluate(condition)? else {
                return Ok(None);
            };
            let (Some(yes), Some(no)) = (evaluate(yes)?, evaluate(no)?) else {
                return Ok(None);
            };
            Ok(Constant::conditional(yes, no, take_yes))
        }
        Expr::Unary(UnaryOp::Not, e, _) => Ok(match evaluate(e)? {
            Some(Bool(value)) => Some(Bool(!value)),
            _ => None,
        }),
        Expr::And(a, b, _) | Expr::Or(a, b, _) => Ok(match (evaluate(a)?, evaluate(b)?) {
            (Some(Bool(a)), Some(Bool(b))) => Some(Bool(if matches!(expr, Expr::And(..)) {
                a && b
            } else {
                a || b
            })),
            _ => None,
        }),
        Expr::Compare(a, op, b, _) => Ok(match (evaluate(a)?, evaluate(b)?) {
            (Some(a), Some(b)) => comparison(a, *op, b).map(Bool),
            _ => None,
        }),
        Expr::Unary(UnaryOp::Plus, e, _) => Ok(evaluate(e)?
            .map(Constant::unary_promotion)
            .filter(|v| matches!(v, Int(_) | Long(_) | Float(_) | Double(_)))),
        Expr::Unary(UnaryOp::Neg, e, _) => Ok(match evaluate(e)?.map(Constant::unary_promotion) {
            Some(Float(n)) => Some(Float(-n)),
            Some(Double(n)) => Some(Double(-n)),
            Some(Int(n)) => Some(Int(n.wrapping_neg())),
            Some(Long(n)) => Some(Long(n.wrapping_neg())),
            _ => None,
        }),
        Expr::Unary(UnaryOp::Complement, e, _) => {
            Ok(match evaluate(e)?.map(Constant::unary_promotion) {
                Some(Int(n)) => Some(Int(!n)),
                Some(Long(n)) => Some(Long(!n)),
                _ => None,
            })
        }
        Expr::Binary(left, BinaryOp::Shift(op), right, ..) => {
            let value = evaluate(left)?.map(Constant::unary_promotion);
            let distance = match evaluate(right)?.map(Constant::unary_promotion) {
                Some(Int(n)) => n as u32,
                // javac's `ConstFold` lacks `lushrl`.
                Some(Long(_)) if *op == Shift::UnsignedRight && matches!(value, Some(Long(_))) => {
                    return Ok(None);
                }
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
        Expr::Binary(left, op, right, ..) => {
            let (Some(l), Some(r)) = (evaluate(left)?, evaluate(right)?) else {
                return Ok(None);
            };
            if *op == BinaryOp::Add && (matches!(l, Text(_)) || matches!(r, Text(_))) {
                return Ok(l.concat(&r).map(Text));
            }
            let pair = match (l, r) {
                pair @ (Bool(_), Bool(_)) => pair,
                (a, b) => match Constant::promote(a, b) {
                    Some(pair) => pair,
                    None => return Ok(None),
                },
            };
            Ok(match pair {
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
                (Float(a), Float(b)) => float_op(a, b, *op).map(Float),
                (Double(a), Double(b)) => float_op(a, b, *op).map(Double),
                _ => None,
            })
        }
        Expr::Name(_, _) | Expr::Field(..) => field(expr),
        _ => Ok(None),
    }
}
