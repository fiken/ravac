use super::{Printer, expressions::Printed, indent};
use crate::output::source::LoweredLambda;
use crate::syntax::{Lambda, LambdaBody, Method, STATIC, Type};
use std::fmt::Write;

impl Printer<'_, '_> {
    pub(super) fn lambda_expression(
        &mut self,
        lambda: &Lambda,
        method: Option<&Method>,
        tokens: &[(usize, &str)],
    ) -> Option<Printed> {
        let owners = self.classes.source_output.as_ref()?.lambdas.borrow();
        let plan = owners.get(&self.class.name)?.get(&lambda.offset)?;
        if self.classes.compiler_level >= 24 {
            let saved = self.locals.clone();
            let mut params = Vec::new();
            let mut start = lambda.offset;
            for (i, (name, ty)) in plan.method.params[plan.captures..].iter().enumerate() {
                let end = lambda.parameter_offsets[i];
                let text = if lambda.explicit_types.is_empty() {
                    name.clone()
                } else {
                    self.spelling = start..end;
                    let modifier = if tokens
                        .iter()
                        .any(|&(pos, t)| (start..end).contains(&pos) && t == "final")
                    {
                        "final "
                    } else {
                        ""
                    };
                    format!("{modifier}{} {name}", self.ty(ty)?)
                };
                params.push(text);
                self.locals.insert(name.clone(), ty.clone());
                start = end;
            }
            let body = match &lambda.body {
                LambdaBody::Block(stmts) => {
                    format!(
                        "{{\n{}}}",
                        indent(&self.statement_list(stmts, method, Some(&plan.method.ret))?)
                    )
                }
                LambdaBody::Value(value) => self
                    .expression(
                        &value.expr,
                        method,
                        &tokens[tokens.partition_point(|w| w.0 < lambda.body_offset)..],
                    )?
                    .render(),
            };
            self.locals = saved;
            return Some(Printed::new(
                format!("({})->{body}", params.join(", ")),
                plan.target.clone(),
            ));
        }
        let mut args = Vec::new();
        if plan.method.flags & STATIC == 0 {
            args.push("this".to_owned());
        }
        for (name, ty) in &plan.method.params[..plan.captures] {
            if let Some(owner) = enclosing_capture(name) {
                let receiver = match self.captured_receiver(method, owner) {
                    Some(captured) => captured,
                    None => format!("{}.this", self.generated_type(&ty.erased())?),
                };
                args.push(receiver);
            } else if name.starts_with('<') {
                return None;
            } else {
                args.push(name.clone());
            }
        }
        Some(Printed::new(
            format!(
                "{}.metafactory({})",
                self.generated_type(&Type::Object("java/lang/invoke/LambdaMetafactory".into()))?,
                args.join(", ")
            ),
            plan.target.clone(),
        ))
    }
    pub(super) fn lambda_method(&mut self, plan: &LoweredLambda) -> Option<String> {
        self.locals.clear();
        let lambda = &plan.expression;
        let method = &plan.method;
        let mut out = String::from("    \n    /*synthetic*/ private ");
        if method.flags & STATIC != 0 {
            out.push_str("static ");
        }
        if method.flags & STATIC == 0 && self.class.flags & crate::syntax::INTERFACE != 0 {
            out.push_str("default ");
        }
        let words = &self.source.words;
        let strict = |start, end| {
            words[words.partition_point(|w| w.0 < start)..words.partition_point(|w| w.0 < end)]
                .iter()
                .any(|w| w.1 == "strictfp")
        };
        if method.flags & crate::syntax::STRICTFP != 0
            || std::iter::successors(Some(self.class), |class| {
                class
                    .enclosing
                    .as_deref()
                    .and_then(|owner| self.classes.source_class(owner))
            })
            .any(|class| {
                class
                    .hierarchy_sites
                    .as_ref()
                    .is_some_and(|s| strict(s.start, s.declaration))
            })
            || plan
                .enclosing_span
                .as_ref()
                .is_some_and(|s| strict(s.start, s.name))
        {
            out.push_str("strictfp ");
        }
        // javac builds the result tree from the type symbol; every array has the synthetic Array symbol.
        let result = if matches!(method.ret.erased(), Type::Array(..)) {
            ".Array".to_owned()
        } else {
            self.generated_type(&method.ret.erased())?
        };
        write!(out, "{result} {}(", method.name).unwrap();
        let mut start = lambda.offset;
        for (i, (name, ty)) in method.params.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            if i < plan.captures {
                if name.starts_with('<') && enclosing_capture(name).is_none() {
                    return None;
                }
                out.push_str("/*synthetic*/ final ");
            } else {
                let end = lambda.parameter_offsets[i - plan.captures];
                if words
                    [words.partition_point(|w| w.0 < start)..words.partition_point(|w| w.0 < end)]
                    .iter()
                    .any(|w| w.1 == "final")
                {
                    out.push_str("final ");
                }
                start = end;
            }
            let name = enclosing_capture(name)
                .map(|q| format!("{}$this", q.replace('/', "$")))
                .unwrap_or_else(|| name.clone());
            write!(out, "{} {name}", self.generated_type(&ty.erased())?).unwrap();
        }
        out.push(')');
        if !method.exceptions.is_empty() {
            out.push_str(" throws ");
            for (i, ex) in method.exceptions.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                out.push_str(&self.generated_type(&Type::Object(ex.clone().into()))?);
            }
        }
        out.push_str(" {\n");
        let body = match &lambda.body {
            LambdaBody::Block(stmts) => self.statements(stmts, Some(method))?,
            LambdaBody::Value(value) => {
                let tokens = &words[words.partition_point(|w| w.0 < lambda.body_offset)
                    ..words.partition_point(|w| w.0 <= lambda.body_end)];
                let expr = self.expression(&value.expr, Some(method), tokens)?;
                if method.ret == Type::Void {
                    format!("{};\n", expr.render())
                } else {
                    format!("return {};\n", self.convert(expr, &method.ret)?.render())
                }
            }
        };
        out.push_str(&indent(&indent(&body)));
        out.push_str("    }\n");
        Some(out)
    }

    pub(super) fn captured_receiver(&self, method: Option<&Method>, owner: &str) -> Option<String> {
        method?
            .params
            .iter()
            .find(|(name, _)| enclosing_capture(name) == Some(owner))
            .map(|_| format!("{}$this", owner.replace('/', "$")))
    }
}
fn enclosing_capture(name: &str) -> Option<&str> {
    name.strip_prefix("<enclosing:")?.strip_suffix('>')
}
