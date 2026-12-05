use super::Constant::{self, *};
use crate::syntax::{Literal, Type};

impl Constant {
    pub(crate) fn ty(&self) -> Type {
        match self {
            Byte(_) => Type::Byte,
            Short(_) => Type::Short,
            Char(_) => Type::Char,
            Int(_) => Type::Int,
            Long(_) => Type::Long,
            Float(_) => Type::Float,
            Double(_) => Type::Double,
            Bool(_) => Type::Boolean,
            Text(_) => Type::Object("java/lang/String".into()),
        }
    }

    pub(crate) fn from_field(value: &Literal, ty: &Type) -> Self {
        match value {
            Literal::Float(bits) => Float(f32::from_bits(*bits)),
            Literal::Double(bits) => Double(f64::from_bits(*bits)),
            Literal::Long(n) => Long(*n),
            Literal::String(s) => Text(s.clone()),
            Literal::Int(n) => match ty {
                Type::Boolean => Bool(*n != 0),
                Type::Byte => Byte(*n as i8),
                Type::Short => Short(*n as i16),
                Type::Char => Char(*n as u16),
                _ => Int(*n),
            },
        }
    }

    pub(crate) fn into_field(self, ty: &Type) -> Option<Literal> {
        let n = self.as_int();
        Some(match (ty, self) {
            (Type::Object(name), Text(t)) if name == "java/lang/String" => Literal::String(t),
            (Type::Boolean, Bool(b)) => Literal::Int(i32::from(b)),
            (Type::Byte, _) => Literal::Int(i8::try_from(n?).ok()?.into()),
            (Type::Short, _) => Literal::Int(i16::try_from(n?).ok()?.into()),
            (Type::Char, _) => Literal::Int(u16::try_from(n?).ok()?.into()),
            (Type::Int, _) => Literal::Int(n?),
            (Type::Long, Long(v)) => Literal::Long(v),
            (Type::Long, _) => Literal::Long(n?.into()),
            (Type::Float, v) => Literal::Float(v.as_float()?.to_bits()),
            (Type::Double, v) => Literal::Double(v.as_double()?.to_bits()),
            _ => return None,
        })
    }

    pub(crate) fn as_int(&self) -> Option<i32> {
        Some(match self {
            Byte(n) => i32::from(*n),
            Short(n) => i32::from(*n),
            Char(n) => i32::from(*n),
            Int(n) => *n,
            _ => return None,
        })
    }

    fn as_float(&self) -> Option<f32> {
        Some(match self {
            Float(n) => *n,
            Long(n) => *n as f32,
            _ => self.as_int()? as f32,
        })
    }

    fn as_double(&self) -> Option<f64> {
        Some(match self {
            Double(n) => *n,
            Float(n) => f64::from(*n),
            Long(n) => *n as f64,
            _ => f64::from(self.as_int()?),
        })
    }

    pub(super) fn cast(self, ty: &Type) -> Option<Self> {
        // A floating-point cast to byte, short or char goes through int, with saturation.
        let as_int = || {
            Some(match self {
                Float(n) => n as i32,
                Double(n) => n as i32,
                Long(n) => n as i32,
                _ => self.as_int()?,
            })
        };
        Some(match ty {
            Type::Byte => Byte(as_int()? as i8),
            Type::Short => Short(as_int()? as i16),
            Type::Char => Char(as_int()? as u16),
            Type::Int => Int(as_int()?),
            Type::Long => Long(match self {
                Long(n) => n,
                Float(n) => n as i64,
                Double(n) => n as i64,
                _ => self.as_int()?.into(),
            }),
            Type::Float => Float(match self {
                Double(n) => n as f32,
                _ => self.as_float()?,
            }),
            Type::Double => Double(self.as_double()?),
            Type::Boolean if matches!(self, Bool(_)) => self,
            Type::Object(s) if s == "java/lang/String" && matches!(self, Text(_)) => self,
            _ => return None,
        })
    }

    pub(crate) fn unary_promotion(self) -> Self {
        self.as_int().map(Int).unwrap_or(self)
    }

    pub(crate) fn numeric_sum(self, rhs: Self) -> Option<Self> {
        Some(match Self::promote(self, rhs)? {
            (Int(a), Int(b)) => Int(a.wrapping_add(b)),
            (Long(a), Long(b)) => Long(a.wrapping_add(b)),
            (Float(a), Float(b)) => Float(a + b),
            (Double(a), Double(b)) => Double(a + b),
            _ => return None,
        })
    }

    pub(super) fn promote(a: Self, b: Self) -> Option<(Self, Self)> {
        let ty = match (&a, &b) {
            (Double(_), _) | (_, Double(_)) => Type::Double,
            (Float(_), _) | (_, Float(_)) => Type::Float,
            (Long(_), _) | (_, Long(_)) => Type::Long,
            _ => Type::Int,
        };
        Some((a.cast(&ty)?, b.cast(&ty)?))
    }

    pub(super) fn conditional(yes: Self, no: Self, take_yes: bool) -> Option<Self> {
        let narrow = |a: &Self, b: &Self| match (a, b) {
            (Byte(_), Byte(_)) => Some(Type::Byte),
            (Byte(_), Short(_)) | (Short(_), Byte(_) | Short(_)) => Some(Type::Short),
            (Char(_), Char(_)) => Some(Type::Char),
            (Byte(_), Int(n)) if i8::try_from(*n).is_ok() => Some(Type::Byte),
            (Short(_), Int(n)) if i16::try_from(*n).is_ok() => Some(Type::Short),
            (Char(_), Int(n)) if u16::try_from(*n).is_ok() => Some(Type::Char),
            _ => None,
        };
        if let Some(ty) = narrow(&yes, &no).or_else(|| narrow(&no, &yes)) {
            return (if take_yes { yes } else { no }).cast(&ty);
        }
        let (a, b) = match (yes, no) {
            pair @ (Text(_), Text(_)) | pair @ (Bool(_), Bool(_)) => pair,
            (a, b) => Self::promote(a, b)?,
        };
        Some(if take_yes { a } else { b })
    }
}
