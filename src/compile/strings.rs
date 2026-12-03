use super::*;

const BUILDER: &str = "java/lang/StringBuilder";
const STRING: &str = "java/lang/String";

use crate::constant::{self, Constant};

pub fn resolve_constants<'a>(units: &'a [Class], classes: &Classes<'_>) -> Result<()> {
    let mut pending = vec![];
    for class in units {
        let mut consider = |init, field: &'a Field, expr| {
            if field.flags & FINAL != 0
                && (matches!(
                    field.ty,
                    Type::Int | Type::Byte | Type::Short | Type::Boolean | Type::Long
                ) || matches!(&field.ty, Type::Object(s) if s == STRING))
            {
                pending.push((class, init, field, expr));
            }
        };
        if let Some(init) = class.methods.iter().find(|m| m.name == "<init>") {
            for field in &class.fields {
                if let Some(expr) = &field.initializer {
                    consider(init, field, &expr.expr);
                }
            }
        }
        if let Some(init) = class.methods.iter().find(|m| m.name == "<clinit>") {
            for stmt in &init.body {
                if let Stmt::InitStatic(name, expr) = &stmt.kind {
                    let field = class.fields.iter().find(|f| &f.name == name).unwrap();
                    consider(init, field, &expr.expr);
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
                (Type::Byte, Constant::Int(n)) if i8::try_from(n).is_ok() => Literal::Int(n),
                (Type::Short, Constant::Int(n)) if i16::try_from(n).is_ok() => Literal::Int(n),
                (Type::Byte | Type::Short, _) => continue,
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
        let field = |expr: &Expr| {
            let (owner, name) = match expr {
                Expr::Name(n, _) if self.slot(n).is_none() => (
                    match self.lexical_field(n)? {
                        Some(found) if found.capture.is_some() => return Ok(None),
                        Some(found) => found.owner,
                        None => self.imported_field_owner(n)?.unwrap_or(self.class),
                    },
                    n,
                ),
                Expr::Field(receiver, n, _) => match receiver.as_ref() {
                    Expr::Name(base, _) if !self.bound_name(base)? => {
                        let owner = self.named_class(base)?;
                        self.mark_qualifier(receiver);
                        (owner, n)
                    }
                    _ => return Ok(None),
                },
                _ => return Ok(None),
            };
            if let Some((owner, field)) = self.find_field(owner, name)?
                && field.flags & FINAL != 0
                && (field.flags & STATIC != 0
                    || matches!(expr, Expr::Name(_, _))
                        && self.method.flags & STATIC == 0
                        && !self.before_super
                        && self.classes.is_subtype(&self.class.name, &owner.name)?)
                && let Some(value) = field.constant.get()
            {
                if matches!(expr, Expr::Name(_, _)) {
                    self.check_forward_read(field)?;
                }
                self.access(owner, field.flags, name)?;
                Ok(Some(match value {
                    Literal::Float(_) | Literal::Double(_) => return Ok(None),
                    Literal::Long(n) => Long(*n),
                    Literal::String(s) => Text(s.clone()),
                    Literal::Int(n) if field.ty == Type::Boolean => Bool(*n != 0),
                    Literal::Int(n) => Int(*n),
                }))
            } else {
                Ok(None)
            }
        };
        if self.pool.emitting && self.classes.lint_cast {
            constant::evaluate_with_casts(expr, &field, &|target, value, site| {
                if let Ok(source) = self.type_probe(&mut Pool::default()).expr(value) {
                    self.redundant_cast(&source, target, site);
                }
            })
        } else {
            constant::evaluate(expr, &field)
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
        let left = if let Expr::Conditional(c, yes, no, offsets) = left
            && (matches!(right, Expr::String(_))
                || self.type_probe(&mut Pool::default()).expr(right).ok() == Some(string))
        {
            self.conditional_value(c, yes, no, Some(offsets), ConditionalContext::StringOperand)?
        } else {
            self.expr(left)?
        };
        self.add_value(left, right)
    }

    pub(super) fn add_value(&mut self, left: Type, right: &Expr) -> Result<Type> {
        let string = Type::Object(STRING.into());
        let (lhs, rhs) = if left == string && right.branches() {
            self.start_string(&left)?;
            let builder = Type::Object(BUILDER.into());
            let rhs = self.with_saved_operand(&builder, |ctx| match right {
                Expr::Conditional(c, yes, no, offsets) => ctx.conditional_value(
                    c,
                    yes,
                    no,
                    Some(offsets),
                    ConditionalContext::StringOperand,
                ),
                other => ctx.expr(other),
            })?;
            (builder, rhs)
        } else {
            self.binary_operands(left, right, |ctx, lhs, rhs| {
                if *lhs == Type::Void || *rhs == Type::Void {
                    return Err("void operand in addition".into());
                }
                if *lhs == string || *rhs == string {
                    ctx.start_string(lhs)?;
                    Ok(Type::Object(BUILDER.into()))
                } else {
                    let numeric = ctx.unbox_operand(lhs)?;
                    if !numeric.numeric() {
                        return Err("expected numbers or a String operand for +".into());
                    }
                    Ok(numeric)
                }
            })?
        };
        if lhs.numeric() {
            let rhs = self.unbox_operand(&rhs)?;
            return self.arithmetic(&lhs, &rhs, 0x60);
        }
        self.append_string(&rhs)?;
        self.code.indexed(0xbb, self.pool.class(STRING), 1);
        self.code.op(0x5a, 1);
        self.code.op(0x5f, 0);
        let init = self
            .pool
            .method(STRING, "<init>", "(Ljava/lang/StringBuilder;)V");
        self.code.indexed(0xb7, init, -2);
        Ok(string)
    }

    fn start_string(&mut self, first: &Type) -> Result<()> {
        self.code.indexed(0xbb, self.pool.class(BUILDER), 1);
        self.code.op(0x59, 1);
        self.code
            .indexed(0xb7, self.pool.method(BUILDER, "<init>", "()V"), -1);
        self.code.move_receiver_below(first);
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
