use std::collections::HashMap;

use crate::classfile::{self, Code, Pool};
use crate::syntax::*;

pub type Classes<'a> = HashMap<&'a str, &'a Class>;

fn check_type(ty: &Type, classes: &Classes<'_>) -> Result<()> {
    if let Type::Object(name) = ty
        && name != "java/lang/String"
        && !classes.contains_key(name.as_str())
    {
        return Err(format!("unknown class '{name}'"));
    }
    Ok(())
}

fn expect(actual: &Type, wanted: &Type) -> Result<()> {
    if actual != wanted {
        return Err(format!(
            "expected {}, found {}",
            wanted.descriptor(),
            actual.descriptor()
        ));
    }
    Ok(())
}

pub fn compile(class: &Class, classes: &Classes<'_>) -> Result<Vec<u8>> {
    let mut pool = Pool::default();
    let mut methods = vec![];
    for field in &class.fields {
        check_type(&field.ty, classes)?;
    }
    for method in &class.methods {
        let context = Context {
            class,
            classes,
            method,
            locals: vec![],
            initializing: None,
            pool: &mut pool,
            code: Code::default(),
        };
        methods.push(
            context
                .compile_method()
                .map_err(|err| format!("{}: {err}", method.name))?,
        );
    }
    classfile::encode(class, pool, methods)
}

struct Context<'a, 'p> {
    class: &'a Class,
    classes: &'a Classes<'a>,
    method: &'a Method,
    locals: Vec<(String, Type)>,
    initializing: Option<String>,
    pool: &'p mut Pool,
    code: Code,
}

impl<'a> Context<'a, '_> {
    fn compile_method(mut self) -> Result<Code> {
        let method = self.method;
        check_type(&method.ret, self.classes)?;
        if method.flags & STATIC == 0 {
            self.declare("this", &Type::Object(self.class.name.clone()))?;
        }
        for (name, ty) in &method.params {
            self.declare(name, ty)?;
        }
        if self.locals.len() > 255 {
            return Err("too many method parameters".into());
        }
        if method.name == "<init>" {
            self.load_this()?;
            let init = self.pool.method("java/lang/Object", "<init>", "()V");
            self.code.indexed(0xb7, init, -1);
        }
        if self.block(&method.body)? {
            if method.ret != Type::Void {
                return Err("missing return value on some paths".into());
            }
            self.code.op(0xb1, 0);
        }
        Ok(self.code)
    }
    fn slot(&self, name: &str) -> Option<(usize, Type)> {
        self.locals
            .iter()
            .enumerate()
            .find(|(_, (n, _))| n == name)
            .map(|(slot, (_, ty))| (slot, ty.clone()))
    }
    fn declare(&mut self, name: &str, ty: &Type) -> Result<usize> {
        check_type(ty, self.classes)?;
        if self.slot(name).is_some() {
            return Err(format!("duplicate local '{name}'"));
        }
        let slot = self.locals.len();
        self.locals.push((name.into(), ty.clone()));
        self.code.max_locals = self.code.max_locals.max(slot + 1);
        Ok(slot)
    }
    fn load_this(&mut self) -> Result<Type> {
        if self.method.flags & STATIC != 0 {
            return Err("this requires an instance".into());
        }
        self.code.op(0x2a, 1);
        Ok(Type::Object(self.class.name.clone()))
    }
    fn checked_expr(&mut self, expr: &Expr, ty: &Type) -> Result<()> {
        expect(&self.expr(expr)?, ty)
    }
    fn object(&self, ty: Type) -> Result<&'a Class> {
        if let Type::Object(name) = ty {
            return self
                .classes
                .get(name.as_str())
                .copied()
                .ok_or_else(|| format!("unknown class '{name}'"));
        }
        Err(format!("expected object, found {}", ty.descriptor()))
    }
    fn named_class(&self, name: &str) -> Result<&'a Class> {
        self.object(Type::Object(self.class.qualify(name)))
    }
    fn field_access(&mut self, receiver: Option<&Expr>, name: &str) -> Result<(u16, &'a Field)> {
        let (owner, qualified, loaded) = match receiver {
            None => (self.class, false, false),
            Some(Expr::Name(n)) if !self.bound_name(n) => (self.named_class(n)?, true, false),
            Some(expr) => {
                let ty = self.expr(expr)?;
                (self.object(ty)?, false, true)
            }
        };
        let field = owner
            .fields
            .iter()
            .find(|f| f.name == name)
            .ok_or_else(|| format!("unknown field '{}.{name}'", owner.name))?;
        self.access(owner, field.flags, name)?;
        if field.flags & STATIC != 0 {
            if loaded {
                self.code.op(0x57, -1);
            }
        } else if qualified {
            return Err(format!("field '{name}' needs an instance"));
        } else if !loaded {
            self.load_this()?;
        }
        let index = self.pool.field(&owner.name, name, &field.ty.descriptor());
        Ok((index, field))
    }
    fn read_field(&mut self, receiver: Option<&Expr>, name: &str) -> Result<Type> {
        let (index, field) = self.field_access(receiver, name)?;
        if field.flags & STATIC != 0 {
            self.code.indexed(0xb2, index, 1);
        } else {
            self.code.indexed(0xb4, index, 0);
        }
        Ok(field.ty.clone())
    }
    fn access(&self, owner: &Class, flags: u16, name: &str) -> Result<()> {
        if flags & PRIVATE != 0 && owner.name != self.class.name {
            return Err(format!("'{}.{name}' is private", owner.name));
        }
        Ok(())
    }
    fn method_ref(&self, owner: &'a Class, name: &str) -> Result<&'a Method> {
        let method = owner
            .methods
            .iter()
            .find(|m| m.name == name)
            .ok_or_else(|| format!("unknown method '{}.{name}'", owner.name))?;
        self.access(owner, method.flags, name)?;
        Ok(method)
    }
    fn arguments(&mut self, method: &Method, args: &[Expr]) -> Result<()> {
        if method.params.len() != args.len() {
            return Err(format!(
                "{} expects {} arguments, got {}",
                method.name,
                method.params.len(),
                args.len()
            ));
        }
        for (arg, (_, ty)) in args.iter().zip(&method.params) {
            self.checked_expr(arg, ty)?;
        }
        Ok(())
    }
    fn bound_name(&self, name: &str) -> bool {
        self.slot(name).is_some() || self.class.fields.iter().any(|f| f.name == name)
    }
    fn call(&mut self, receiver: Option<&Expr>, name: &str, args: &[Expr]) -> Result<Type> {
        if let Some(Expr::Field(base, field)) = receiver
            && matches!(base.as_ref(), Expr::Name(n) if n == "System" && !self.bound_name(n))
            && field == "out"
            && name == "println"
        {
            let [arg] = args else {
                return Err("println expects one argument".into());
            };
            let out = self
                .pool
                .field("java/lang/System", "out", "Ljava/io/PrintStream;");
            self.code.indexed(0xb2, out, 1);
            let ty = self.expr(arg)?;
            let descriptor = match ty {
                Type::Int => "(I)V",
                Type::Object(s) if s == "java/lang/String" => "(Ljava/lang/String;)V",
                _ => return Err("unsupported println argument type".into()),
            };
            let println = self
                .pool
                .method("java/io/PrintStream", "println", descriptor);
            self.code.indexed(0xb6, println, -2);
            return Ok(Type::Void);
        }
        let (owner, has_instance) = match receiver {
            None => (self.class, None),
            Some(Expr::Name(n)) if !self.bound_name(n) => (self.named_class(n)?, Some(false)),
            Some(expr) => {
                let ty = self.expr(expr)?;
                (self.object(ty)?, Some(true))
            }
        };
        let method = self.method_ref(owner, name)?;
        let is_static = method.flags & STATIC != 0;
        match (has_instance, is_static) {
            (Some(false), false) => return Err(format!("'{name}' needs an instance")),
            (Some(true), true) => {
                return Err("calling static methods through objects is unsupported".into());
            }
            (None, false) => {
                self.load_this()?;
            }
            _ => {}
        }
        self.arguments(method, args)?;
        let index = self.pool.method(&owner.name, name, &method.descriptor());
        let delta = i32::from(method.ret != Type::Void) - args.len() as i32 - i32::from(!is_static);
        self.code
            .indexed(if is_static { 0xb8 } else { 0xb6 }, index, delta);
        Ok(method.ret.clone())
    }
    fn expr(&mut self, expr: &Expr) -> Result<Type> {
        match expr {
            Expr::Int(value) => {
                self.code.integer(*value, self.pool);
                Ok(Type::Int)
            }
            Expr::String(value) => {
                let constant = self.pool.string(value);
                self.code.indexed(0x13, constant, 1);
                Ok(Type::Object("java/lang/String".into()))
            }
            Expr::This => self.load_this(),
            Expr::Name(name) => {
                if self.initializing.as_ref() == Some(name) {
                    return Err(format!("local '{name}' used in its initializer"));
                }
                if let Some((slot, ty)) = self.slot(name) {
                    self.code
                        .local(if ty == Type::Int { 0x15 } else { 0x19 }, slot, 1)?;
                    return Ok(ty);
                }
                self.read_field(None, name)
            }
            Expr::Field(base, name) => self.read_field(Some(base), name),
            Expr::New(name, args) => {
                let owner = self.named_class(name)?;
                let method = self.method_ref(owner, "<init>")?;
                self.code.indexed(0xbb, self.pool.class(&owner.name), 1);
                self.code.op(0x59, 1);
                self.arguments(method, args)?;
                let index = self
                    .pool
                    .method(&owner.name, "<init>", &method.descriptor());
                self.code.indexed(0xb7, index, -(args.len() as i32) - 1);
                Ok(Type::Object(owner.name.clone()))
            }
            Expr::Call(receiver, name, args) => self.call(receiver.as_deref(), name, args),
            Expr::Neg(value) => {
                self.checked_expr(value, &Type::Int)?;
                self.code.op(0x74, 0);
                Ok(Type::Int)
            }
            Expr::Binary(lhs, op, rhs) => {
                self.checked_expr(lhs, &Type::Int)?;
                self.checked_expr(rhs, &Type::Int)?;
                self.code.op(
                    match op {
                        '+' => 0x60,
                        '-' => 0x64,
                        '*' => 0x68,
                        '/' => 0x6c,
                        '%' => 0x70,
                        _ => unreachable!(),
                    },
                    -1,
                );
                Ok(Type::Int)
            }
        }
    }
    fn assign(&mut self, lhs: &Expr, rhs: &Expr) -> Result<()> {
        let (receiver, name) = match lhs {
            Expr::Name(name) => {
                if let Some((slot, ty)) = self.slot(name) {
                    self.checked_expr(rhs, &ty)?;
                    return self
                        .code
                        .local(if ty == Type::Int { 0x36 } else { 0x3a }, slot, -1);
                }
                (None, name)
            }
            Expr::Field(receiver, name) => (Some(receiver.as_ref()), name),
            _ => return Err("expected local or field on left side of assignment".into()),
        };
        let (index, field) = self.field_access(receiver, name)?;
        if field.flags & FINAL != 0 {
            return Err(format!("cannot assign final field '{name}'"));
        }
        self.checked_expr(rhs, &field.ty)?;
        if field.flags & STATIC != 0 {
            self.code.indexed(0xb3, index, -1);
        } else {
            self.code.indexed(0xb5, index, -2);
        }
        Ok(())
    }
    fn block(&mut self, statements: &[Stmt]) -> Result<bool> {
        let scope = self.locals.len();
        let mut falls_through = true;
        for statement in statements {
            if !falls_through {
                return Err("unreachable statement".into());
            }
            falls_through = self.statement(statement)?;
        }
        self.locals.truncate(scope);
        Ok(falls_through)
    }
    fn land(&mut self, branch: usize) -> Result<()> {
        self.code.land(
            branch,
            self.locals.iter().map(|(_, ty)| ty.clone()).collect(),
        )
    }
    fn statement(&mut self, stmt: &Stmt) -> Result<bool> {
        match stmt {
            Stmt::Local(ty, name, init) => {
                let slot = self.declare(name, ty)?;
                self.initializing = Some(name.clone());
                self.checked_expr(init, ty)?;
                self.initializing = None;
                self.code
                    .local(if *ty == Type::Int { 0x36 } else { 0x3a }, slot, -1)?;
            }
            Stmt::InitStatic(name, expr) => {
                let (index, field) = self.field_access(None, name)?;
                self.checked_expr(expr, &field.ty)?;
                self.code.indexed(0xb3, index, -1);
            }
            Stmt::Assign(lhs, rhs) => self.assign(lhs, rhs)?,
            Stmt::Eval(expr) => {
                if !matches!(expr, Expr::Call(..) | Expr::New(..)) {
                    return Err("expected method call, constructor call or assignment".into());
                }
                if self.expr(expr)? != Type::Void {
                    self.code.op(0x57, -1);
                }
            }
            Stmt::Return(value) => {
                let ty = &self.method.ret;
                match (ty, value) {
                    (Type::Void, None) => self.code.op(0xb1, 0),
                    (Type::Void, Some(_)) => {
                        return Err("void method cannot return an expression".into());
                    }
                    (_, None) => return Err("missing return value".into()),
                    (_, Some(expr)) => {
                        self.checked_expr(expr, ty)?;
                        self.code.op(if *ty == Type::Int { 0xac } else { 0xb0 }, -1);
                    }
                }
                return Ok(false);
            }
            Stmt::Block(body) => return self.block(body),
            Stmt::If(lhs, op, rhs, yes, no) => {
                self.checked_expr(lhs, &Type::Int)?;
                self.checked_expr(rhs, &Type::Int)?;
                let inverse = match op {
                    Compare::Eq => 0xa0,
                    Compare::Ne => 0x9f,
                    Compare::Lt => 0xa2,
                    Compare::Le => 0xa3,
                    Compare::Gt => 0xa4,
                    Compare::Ge => 0xa1,
                };
                let otherwise = self.code.jump(inverse, -2);
                let yes_continues = self.block(yes)?;
                let end = (yes_continues && !no.is_empty()).then(|| self.code.jump(0xa7, 0));
                self.land(otherwise)?;
                let no_continues = self.block(no)?;
                if let Some(end) = end {
                    self.land(end)?;
                }
                return Ok(yes_continues || no_continues);
            }
        }
        Ok(true)
    }
}
