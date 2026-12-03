use crate::syntax::{Expr, Result};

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

fn long_op(a: i64, b: i64, op: char) -> Option<Constant> {
    Some(Constant::Long(match op {
        '&' => a & b,
        '|' => a | b,
        '^' => a ^ b,
        '+' => a.wrapping_add(b),
        '-' => a.wrapping_sub(b),
        '*' => a.wrapping_mul(b),
        '/' if b != 0 => a.wrapping_div(b),
        '%' if b != 0 => a.wrapping_rem(b),
        _ => return None,
    }))
}

pub fn evaluate(
    expr: &Expr,
    field: &impl Fn(&Expr) -> Result<Option<Constant>>,
) -> Result<Option<Constant>> {
    use Constant::*;
    match expr {
        Expr::String(s) => Ok(Some(Text(s.clone()))),
        Expr::Long(n) => Ok(Some(Long(*n))),
        Expr::Int(n) => Ok(Some(Int(*n))),
        Expr::Boolean(b) => Ok(Some(Bool(*b))),
        Expr::Neg(e) => Ok(match evaluate(e, field)? {
            Some(Int(n)) => Some(Int(n.wrapping_neg())),
            Some(Long(n)) => Some(Long(n.wrapping_neg())),
            _ => None,
        }),
        Expr::Binary(left, op, right) => {
            let (Some(l), Some(r)) = (evaluate(left, field)?, evaluate(right, field)?) else {
                return Ok(None);
            };
            Ok(match (l, r) {
                (Int(a), Int(b)) => match op {
                    '&' => Some(Int(a & b)),
                    '|' => Some(Int(a | b)),
                    '^' => Some(Int(a ^ b)),
                    '+' => Some(Int(a.wrapping_add(b))),
                    '-' => Some(Int(a.wrapping_sub(b))),
                    '*' => Some(Int(a.wrapping_mul(b))),
                    '/' if b != 0 => Some(Int(a.wrapping_div(b))),
                    '%' if b != 0 => Some(Int(a.wrapping_rem(b))),
                    _ => None,
                },
                (Bool(a), Bool(b)) => match op {
                    '&' => Some(Bool(a & b)),
                    '|' => Some(Bool(a | b)),
                    '^' => Some(Bool(a ^ b)),
                    _ => None,
                },
                (Long(a), Long(b)) => long_op(a, b, *op),
                (Int(a), Long(b)) => long_op(i64::from(a), b, *op),
                (Long(a), Int(b)) => long_op(a, i64::from(b), *op),
                (l, r) if *op == '+' && (matches!(l, Text(_)) || matches!(r, Text(_))) => {
                    Some(Text(format!("{l}{r}")))
                }
                _ => None,
            })
        }
        Expr::Name(_) | Expr::Field(..) => field(expr),
        _ => Ok(None),
    }
}
