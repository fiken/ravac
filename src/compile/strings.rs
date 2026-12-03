use super::*;

const BUILDER: &str = "java/lang/StringBuilder";
const STRING: &str = "java/lang/String";

pub(super) enum Constant {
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

pub fn resolve_constants(units: &[Class], classes: &Classes<'_>) -> Result<()> {
    let mut pending = vec![];
    for class in units {
        let Some(init) = class.methods.iter().find(|m| m.name == "<clinit>") else {
            continue;
        };
        for stmt in &init.body {
            if let Stmt::InitStatic(name, expr) = stmt {
                let field = class.fields.iter().find(|f| &f.name == name).unwrap();
                if field.flags & FINAL != 0
                    && (matches!(field.ty, Type::Int | Type::Boolean | Type::Long)
                        || matches!(&field.ty, Type::Object(s) if s == STRING))
                {
                    pending.push((class, init, field, expr));
                }
            }
        }
    }
    loop {
        let size = pending.len();
        let mut unresolved = Vec::new();
        for (class, init, field, expr) in pending {
            let mut pool = Pool::default();
            let mut context = Context::new(class, classes, init, &mut pool);
            context.initializing_field = Some(field);
            let Some(value) = context.constant(expr)? else {
                unresolved.push((class, init, field, expr));
                continue;
            };
            let value = match (&field.ty, value) {
                (Type::Long, Constant::Int(n)) => Literal::Long(n.into()),
                (Type::Long, Constant::Long(n)) => Literal::Long(n),
                (Type::Int, Constant::Int(n)) => Literal::Int(n),
                (Type::Boolean, Constant::Bool(b)) => Literal::Int(i32::from(b)),
                (Type::Object(s), Constant::Text(t)) if s == STRING => Literal::String(t),
                _ => {
                    return Err(format!(
                        "invalid constant initializer for {}.{}",
                        class.name, field.name
                    ));
                }
            };
            let _ = field.constant.set(value);
        }
        if unresolved.len() == size || unresolved.is_empty() {
            break;
        }
        pending = unresolved;
    }
    Ok(())
}

impl Context<'_, '_> {
    pub(super) fn constant(&self, expr: &Expr) -> Result<Option<Constant>> {
        use Constant::*;
        match expr {
            Expr::String(s) => Ok(Some(Text(s.clone()))),
            Expr::Long(n) => Ok(Some(Long(*n))),
            Expr::Int(n) => Ok(Some(Int(*n))),
            Expr::Boolean(b) => Ok(Some(Bool(*b))),
            Expr::Neg(e) => Ok(match self.constant(e)? {
                Some(Int(n)) => Some(Int(n.wrapping_neg())),
                Some(Long(n)) => Some(Long(n.wrapping_neg())),
                _ => None,
            }),
            Expr::Binary(left, op, right) => {
                let (Some(l), Some(r)) = (self.constant(left)?, self.constant(right)?) else {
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
            Expr::Name(_) | Expr::Field(..) => {
                let (owner, name) = match expr {
                    Expr::Name(n) if self.slot(n).is_none() => (
                        match self.lexical_field(n)? {
                            Some(found) if found.capture.is_some() => return Ok(None),
                            Some(found) => found.owner,
                            None => self.imported_field_owner(n)?.unwrap_or(self.class),
                        },
                        n,
                    ),
                    Expr::Field(receiver, n) => match receiver.as_ref() {
                        Expr::Name(base) if !self.bound_name(base)? => (self.named_class(base)?, n),
                        _ => return Ok(None),
                    },
                    _ => return Ok(None),
                };
                if let Some((owner, field)) = self.find_field(owner, name)?
                    && field.flags & (STATIC | FINAL) == STATIC | FINAL
                    && let Some(value) = field.constant.get()
                {
                    if matches!(expr, Expr::Name(_)) {
                        self.check_forward_read(field)?;
                    }
                    self.access(owner, field.flags, name)?;
                    Ok(Some(match value {
                        Literal::Long(n) => Long(*n),
                        Literal::String(s) => Text(s.clone()),
                        Literal::Int(n) if field.ty == Type::Boolean => Bool(*n != 0),
                        Literal::Int(n) => Int(*n),
                    }))
                } else {
                    Ok(None)
                }
            }
            _ => Ok(None),
        }
    }

    pub(super) fn add(&mut self, left: &Expr, right: &Expr) -> Result<Type> {
        let string = Type::Object(STRING.into());
        if let (Some(l), Some(r)) = (self.constant(left)?, self.constant(right)?)
            && (matches!(l, Constant::Text(_)) || matches!(r, Constant::Text(_)))
        {
            self.code
                .indexed(0x13, self.pool.string(&format!("{l}{r}")), 1);
            return Ok(string);
        }
        let lhs = self.expr(left)?;
        if lhs.reference() {
            self.start_string(&lhs)?;
            let rhs = self.expr(right)?;
            if lhs != string && rhs != string {
                return Err("expected a String operand for concatenation".into());
            }
            self.append_string(&rhs)?;
        } else {
            let rhs = self.expr(right)?;
            if lhs.numeric() && rhs.numeric() {
                return self.arithmetic(&lhs, &rhs, 0x60);
            }
            if rhs != string || lhs == Type::Void {
                return Err("expected integers or a String operand for +".into());
            }
            let slot = self.scratch_slot();
            self.code.local(0x3a, slot, -1)?;
            self.start_string(&lhs)?;
            self.code.local(0x19, slot, 1)?;
            self.append_string(&rhs)?;
        }
        let end = self
            .pool
            .method(BUILDER, "toString", "()Ljava/lang/String;");
        self.code.indexed(0xb6, end, 0);
        Ok(string)
    }

    fn start_string(&mut self, first: &Type) -> Result<()> {
        self.code.indexed(0xbb, self.pool.class(BUILDER), 1);
        self.code.op(0x59, 1);
        self.code
            .indexed(0xb7, self.pool.method(BUILDER, "<init>", "()V"), -1);
        if first.width() == 2 {
            self.code.op(0x5b, 1);
            self.code.op(0x57, -1);
        } else {
            self.code.op(0x5f, 0);
        }
        self.append_string(first)
    }

    fn append_string(&mut self, value: &Type) -> Result<()> {
        let ty = match value {
            Type::Float => "F",
            Type::Double => "D",
            Type::Long => "J",
            Type::Char => "C",
            Type::Byte | Type::Short | Type::Int => "I",
            Type::Boolean => "Z",
            Type::Object(s) if s == STRING => "Ljava/lang/String;",
            t if t.reference() => "Ljava/lang/Object;",
            _ => return Err("expected a value for string concatenation".into()),
        };
        let method = self
            .pool
            .method(BUILDER, "append", &format!("({ty})L{BUILDER};"));
        self.code.indexed(0xb6, method, -value.width());
        Ok(())
    }
}
