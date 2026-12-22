use super::{ClassGen, Code, class_gen::DuplicateLambda};
use crate::syntax::{Expr, Lambda, LambdaBody, Literal, Method, Statement, Stmt, Type};

#[derive(PartialEq, Eq, Hash)]
pub(super) enum Tree {
    Constant(Literal),
    Parameter(usize),
    Name(String),
    Type(Type),
    Op(&'static str, Vec<Tree>),
}

#[derive(Default)]
pub(super) struct Bodies {
    members: crate::hash::HashMap<usize, (Type, Literal)>,
    equivalent: crate::hash::HashMap<(u16, String, Tree), Vec<usize>>,
}

impl Bodies {
    pub(super) fn truncate(&mut self, len: usize) {
        self.equivalent.retain(|_, indices| {
            indices.retain(|&i| i < len);
            !indices.is_empty()
        });
    }
}

struct Builder<'a> {
    method: &'a Method,
    members: &'a crate::hash::HashMap<usize, (Type, Literal)>,
    nonconstant: std::cell::RefCell<crate::hash::HashSet<*const Expr>>,
}

impl Builder<'_> {
    fn constant(&self, expr: &Expr) -> Option<crate::constant::Constant> {
        let key = std::ptr::from_ref(expr);
        if self.nonconstant.borrow().contains(&key) {
            return None;
        }
        let field = |e: &Expr| {
            Ok(e.member_offset()
                .and_then(|pos| self.members.get(&pos))
                .map(|(ty, value)| crate::constant::Constant::from_field(value, ty)))
        };
        let result =
            crate::constant::evaluate_node(expr, &field, &|_, _, _| {}, &|e| Ok(self.constant(e)))
                .ok()?;
        if result.is_none() {
            self.nonconstant.borrow_mut().insert(key);
        }
        result
    }
}

impl Tree {
    fn expr(expr: &Expr, builder: &Builder) -> Option<Self> {
        use Expr::*;
        let child = |e: &Expr| Self::expr(e, builder);
        if let Some(value) = builder.constant(expr) {
            let ty = value.ty();
            return Some(Self::Constant(value.into_field(&ty)?));
        }
        let name = |n: &str| Self::Name(n.to_owned());
        let ty = |t: &Type| Self::Type(t.clone());
        let op = Self::Op;
        Some(match expr {
            Name(n, _) => builder
                .method
                .params
                .iter()
                .position(|(p, _)| p == n)
                .map(Self::Parameter)
                .unwrap_or_else(|| name(n)),
            This(_) => op("this", vec![]),
            Super(n, _) => op("super", n.iter().map(|n| name(n)).collect()),
            EnclosingThis(n, _) => op("enclosing.this", vec![name(n)]),
            Null => op("null", vec![]),
            Lambda(_) => op("lambda", vec![]),
            Switch(s) => Self::switch(s, builder)?,
            Matches(v, p, _) => op("instanceof", vec![child(v)?, Self::pattern(p)?]),
            Call(receiver, n, args, None, _) => {
                let mut nodes = vec![
                    name(n),
                    op(
                        "receiver",
                        receiver.iter().map(|r| child(r)).collect::<Option<_>>()?,
                    ),
                ];
                nodes.extend(args.iter().map(child).collect::<Option<Vec<_>>>()?);
                op("call", nodes)
            }
            Field(r, n, _) => op("field", vec![child(r)?, name(n)]),
            Binary(l, kind, r, _) => op(kind.symbol(), vec![child(l)?, child(r)?]),
            Compare(l, kind, r, _) => op(kind.symbol(), vec![child(l)?, child(r)?]),
            Unary(kind, v, _) => op(kind.symbol(), vec![child(v)?]),
            And(l, r, _) => op("&&", vec![child(l)?, child(r)?]),
            Or(l, r, _) => op("||", vec![child(l)?, child(r)?]),
            Conditional(c, y, n, _) => op("?:", vec![child(c)?, child(y)?, child(n)?]),
            Index(a, i, _) => op("index", vec![child(a)?, child(i)?]),
            Increment(v, inc, prefix, _) => op(
                match (inc, prefix) {
                    (true, true) => "++x",
                    (false, true) => "--x",
                    (true, false) => "x++",
                    (false, false) => "x--",
                },
                vec![child(v)?],
            ),
            Assign(l, r, _) => op("=", vec![child(l)?, child(&r.expr)?]),
            Compound(l, kind, r, _) => op(
                "compound",
                vec![op(kind.symbol(), vec![child(l)?, child(r)?])],
            ),
            ReferenceCast(t, v, _, annotations) if annotations.is_empty() => {
                op("cast", vec![ty(t), child(v)?])
            }
            InstanceOf(v, t, annotations, _) if annotations.is_empty() => {
                op("instanceof", vec![child(v)?, ty(t)])
            }
            ClassLiteral(t, _) => op("class", vec![ty(t)]),
            TypeQualifier(t, _) => ty(t),
            ArrayInit(t, exprs, annotations, _, explicit, _) if annotations.is_empty() => {
                let mut nodes = vec![ty(t)];
                nodes.extend(exprs.iter().map(child).collect::<Option<Vec<_>>>()?);
                op(
                    if *explicit {
                        "new-array-init"
                    } else {
                        "array-init"
                    },
                    nodes,
                )
            }
            NewArray(t, dims, annotations) if annotations.is_empty() => {
                let mut nodes = vec![ty(t)];
                nodes.extend(
                    dims.iter()
                        .map(|v| child(&v.expr))
                        .collect::<Option<Vec<_>>>()?,
                );
                op("new-array", nodes)
            }
            New(t, args, _, annotations)
                if annotations.is_empty() && args.constructor_types.is_none() =>
            {
                let mut nodes = vec![ty(t)];
                nodes.extend(args.values.iter().map(child).collect::<Option<Vec<_>>>()?);
                op("new", nodes)
            }
            _ => return None,
        })
    }

    fn stmt(s: &Statement, builder: &Builder) -> Option<Self> {
        let value = |e| Self::expr(e, builder);
        let block = |s: &[Statement]| Self::block(s, builder);
        let op = Self::Op;
        Some(match &s.kind {
            Stmt::Return { value: v, .. } => op(
                "return",
                v.iter().map(|v| value(&v.expr)).collect::<Option<_>>()?,
            ),
            Stmt::Eval(e) => op("eval", vec![value(e)?]),
            Stmt::Switch(s) => Self::switch(s, builder)?,
            Stmt::Yield { value: v, .. } => op("yield", vec![value(&v.expr)?]),
            Stmt::Throw(e) => op("throw", vec![value(e)?]),
            Stmt::Assign(l, r) => op("eval", vec![op("=", vec![value(l)?, value(&r.expr)?])]),
            Stmt::If(c, y, n, has_else) => op(
                if *has_else { "if-else" } else { "if" },
                vec![value(c)?, block(y)?, block(n)?],
            ),
            Stmt::Empty => op("skip", vec![]),
            Stmt::Block(s, _) => block(s)?,
            Stmt::Local(d, init) if d.annotations.is_empty() => {
                let mut nodes = vec![Self::Name(d.name.clone())];
                nodes.extend(d.ty.iter().cloned().map(Self::Type));
                nodes.extend(
                    init.iter()
                        .map(|v| value(&v.expr))
                        .collect::<Option<Vec<_>>>()?,
                );
                op(if d.readonly { "final" } else { "local" }, nodes)
            }
            Stmt::Locals(s) => op("locals", vec![block(s)?]),
            Stmt::Break(l) | Stmt::Continue(l) => op(
                if matches!(s.kind, Stmt::Break(_)) {
                    "break"
                } else {
                    "continue"
                },
                l.iter().cloned().map(Self::Name).collect(),
            ),
            Stmt::Loop(c, b, u, _) => op(
                "loop",
                vec![
                    op("condition", c.iter().map(value).collect::<Option<_>>()?),
                    block(b)?,
                    block(u)?,
                ],
            ),
            Stmt::DoWhile(b, c, _) => op("do", vec![block(b)?, value(c)?]),
            Stmt::Try(body, catches, _) => {
                let mut nodes = vec![block(body)?];
                for c in catches {
                    let mut handler = vec![Self::Name(c.name.clone())];
                    for alt in &c.alternatives {
                        if !alt.annotations.is_empty() {
                            return None;
                        }
                        handler.push(Self::Name(alt.name.clone()));
                    }
                    handler.push(block(&c.body)?);
                    nodes.push(op(
                        if c.readonly { "final-catch" } else { "catch" },
                        handler,
                    ));
                }
                op("try", nodes)
            }
            Stmt::Finally(b, f, _) => op("finally", vec![block(b)?, block(f)?]),
            Stmt::Synchronized(lock, b, _) => op("synchronized", vec![value(lock)?, block(b)?]),
            Stmt::Assert(c, msg) => {
                let mut nodes = vec![value(c)?];
                nodes.extend(msg.iter().map(value).collect::<Option<Vec<_>>>()?);
                op("assert", nodes)
            }
            Stmt::For(s) => op("for", vec![block(s)?]),
            _ => return None,
        })
    }

    fn pattern(p: &crate::syntax::Pattern) -> Option<Self> {
        use crate::syntax::Pattern;
        match p {
            Pattern::Bind(local, _) if local.annotations.is_empty() => {
                let mut nodes = vec![Self::Name(local.name.clone())];
                nodes.extend(local.ty.iter().cloned().map(Self::Type));
                Some(Self::Op("binding", nodes))
            }
            Pattern::Record(record) => {
                let mut nodes = vec![Self::Type(record.ty.declared()?.clone())];
                nodes.extend(
                    record
                        .components
                        .iter()
                        .map(Self::pattern)
                        .collect::<Option<Vec<_>>>()?,
                );
                Some(Self::Op("record", nodes))
            }
            _ => None,
        }
    }

    fn switch(s: &crate::syntax::Switch, builder: &Builder) -> Option<Self> {
        use crate::syntax::CaseLabel;
        let mut groups = vec![Self::expr(&s.selector, builder)?];
        for group in &s.groups {
            let mut nodes = Vec::new();
            for label in &group.labels {
                nodes.push(match label {
                    CaseLabel::Default(_) => Self::Op("default", vec![]),
                    CaseLabel::Value { expr, .. } => Self::expr(expr, builder)?,
                    CaseLabel::Pattern(p, _) => Self::pattern(p)?,
                });
            }
            if let Some((guard, _)) = &group.guard {
                nodes.push(Self::Op("guard", vec![Self::expr(guard, builder)?]));
            }
            nodes.push(Self::block(&group.body, builder)?);
            groups.push(Self::Op(if group.arrow { "rule" } else { "case" }, nodes));
        }
        Some(Self::Op("switch", groups))
    }

    fn block(stmts: &[Statement], builder: &Builder) -> Option<Self> {
        Some(Self::Op(
            "block",
            stmts
                .iter()
                .map(|s| Self::stmt(s, builder))
                .collect::<Option<_>>()?,
        ))
    }

    fn lambda(lambda: &Lambda, builder: &Builder) -> Option<Self> {
        match &lambda.body {
            LambdaBody::Block(stmts) => Self::block(stmts, builder),
            LambdaBody::Value(v) => {
                let statement = if builder.method.ret == Type::Void {
                    "eval"
                } else {
                    "return"
                };
                Some(Self::Op(
                    "block",
                    vec![Self::Op(statement, vec![Self::expr(&v.expr, builder)?])],
                ))
            }
        }
    }
}

impl ClassGen {
    pub fn lambda_constant(&mut self, offset: usize, ty: &Type, value: &Literal) {
        self.lambda_bodies
            .get_or_insert_with(Default::default)
            .members
            .insert(offset, (ty.clone(), value.clone()));
    }

    pub fn deduplicate_lambda(
        &mut self,
        lambda: &Lambda,
        method: &Method,
        code: &mut Code,
        end: usize,
    ) -> crate::syntax::Result<Option<String>> {
        if !code.helper_uses.is_empty() || code.type_annotations.iter().any(|a| !a.is_empty()) {
            return Ok(None);
        }
        let bodies = self.lambda_bodies.get_or_insert_with(Default::default);
        let Some(tree) = Tree::lambda(
            lambda,
            &Builder {
                method,
                members: &bodies.members,
                nonconstant: Default::default(),
            },
        ) else {
            return Ok(None);
        };
        if !code.compact()? {
            return Ok(None);
        }
        let key = (method.flags, method.descriptor(), tree);
        let candidates = bodies.equivalent.entry(key).or_default();
        for &index in candidates.iter() {
            let (prior, body, _) = &self.lambda_methods[index];
            if let Some(body) = body
                && body.bytes == code.bytes
                && body.handlers == code.handlers
            {
                self.duplicate_lambdas.push(DuplicateLambda {
                    canonical: index,
                    name: method.name.clone(),
                    end,
                });
                return Ok(Some(prior.name.clone()));
            }
        }
        candidates.push(self.lambda_methods.len());
        Ok(None)
    }
}
