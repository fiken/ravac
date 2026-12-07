use super::{Printer, expressions::delimiter};
use crate::syntax::{Method, STATIC, Stmt, Type};
use std::fmt::Write;

impl Printer<'_, '_> {
    pub(super) fn statements(
        &mut self,
        statements: &[crate::syntax::Statement],
        method: Option<&Method>,
    ) -> Option<String> {
        self.locals.clear();
        self.statement_list(statements, method, method.map(|m| &m.ret))
    }

    pub(super) fn initializer(
        &mut self,
        value: &crate::syntax::LocatedExpr,
        ty: &Type,
        tokens: &[(usize, &str)],
    ) -> Option<String> {
        self.locals.clear();
        if tokens.first()?.1 != "=" {
            return None;
        }
        let end = delimiter(tokens, ";")?;
        if delimiter(&tokens[..end], ",").is_some() {
            return None;
        }
        let expr = self.expression(&value.expr, None, &tokens[1..end])?;
        Some(self.convert(expr, ty)?.render())
    }

    pub(super) fn statement_list(
        &mut self,
        statements: &[crate::syntax::Statement],
        method: Option<&Method>,
        return_type: Option<&Type>,
    ) -> Option<String> {
        let mut out = String::new();
        for stmt in statements {
            let words = &self.source.words;
            let offset = stmt.offset?;
            let start = words.partition_point(|w| w.0 < offset);
            let tokens = &words[start..];
            let tokens = &tokens[..delimiter(tokens, ";")?];
            let kind = match &stmt.kind {
                Stmt::Locals(locals) if locals.len() == 1 => &locals[0].kind,
                kind => kind,
            };
            match kind {
                Stmt::Super(None, args) | Stmt::This(args)
                    if method.is_some_and(|m| m.name == "<init>")
                        && args.constructor_types.is_none()
                        && args.type_arguments.is_none() =>
                {
                    let name = if matches!(&stmt.kind, Stmt::This(_)) {
                        "this"
                    } else {
                        "super"
                    };
                    let args = if args.values.is_empty() {
                        String::new()
                    } else {
                        self.arguments(args.offset, &args.values, method, &tokens[2..])?
                    };
                    writeln!(out, "{name}({args});").unwrap();
                }
                Stmt::Local(local, value) if local.annotations.is_empty() => {
                    // The bytecode capture analysis can count a shadowed field as a use of this.
                    if method.is_some_and(|m| {
                        m.flags & (crate::syntax::SYNTHETIC | STATIC) == crate::syntax::SYNTHETIC
                    }) && std::iter::successors(Some(self.class), |c| {
                        c.enclosing
                            .as_deref()
                            .and_then(|o| self.classes.source_class(o))
                    })
                    .any(|c| {
                        self.classes
                            .find_field(c, &local.name)
                            .ok()
                            .flatten()
                            .is_some()
                    }) {
                        return None;
                    }
                    let ty = local.ty.as_ref()?;
                    self.spelling = offset..local.name_offset;
                    let declared = self.ty(ty)?;
                    let modifier = if local.readonly { "final " } else { "" };
                    write!(out, "{modifier}{declared} {}", local.name).unwrap();
                    if let Some(value) = value {
                        let assign = delimiter(tokens, "=")?;
                        let expr = self.expression(&value.expr, method, &tokens[assign + 1..])?;
                        write!(out, " = {}", self.convert(expr, ty)?.render()).unwrap();
                    }
                    out.push_str(";\n");
                    self.locals.insert(local.name.clone(), ty.clone());
                }
                Stmt::Throw(value) => writeln!(
                    out,
                    "throw {};",
                    self.typed_expression(value, method, &tokens[1..])?.render()
                )
                .unwrap(),
                Stmt::If(test, yes, no, _)
                    if yes.len() == 1 && no.is_empty() && tokens.get(1)?.1 == "(" =>
                {
                    let close = delimiter(&tokens[2..], ")")? + 2;
                    if words
                        .get(start + tokens.len() + 1)
                        .is_some_and(|w| w.1 == "else")
                        || tokens.get(close + 1)?.1 == "{"
                    {
                        return None;
                    }
                    let cond = self.typed_expression(test, method, &tokens[2..close])?;
                    let body = self.statement_list(yes, method, return_type)?;
                    write!(out, "if ({}) {body}", cond.render()).unwrap();
                }
                Stmt::Return { value: None, .. } => out.push_str("return;\n"),
                Stmt::Return {
                    value: Some(value), ..
                } => {
                    let expr = self.expression(&value.expr, method, tokens.get(1..)?)?;
                    let expr = self.convert(expr, return_type?)?;
                    writeln!(out, "return {};", expr.render()).unwrap();
                }
                Stmt::Assign(lhs, rhs) => {
                    let assign = delimiter(tokens, "=")?;
                    let left = self.expression(lhs, method, &tokens[..assign])?;
                    let right = self.expression(&rhs.expr, method, &tokens[assign + 1..])?;
                    let right = self.convert(right, &left.erased)?;
                    writeln!(out, "{} = {};", left.render(), right.render()).unwrap();
                }
                Stmt::Eval(expr) => {
                    writeln!(out, "{};", self.expression(expr, method, tokens)?.render()).unwrap()
                }
                _ => return None,
            }
        }
        Some(out)
    }
}
