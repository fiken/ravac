use super::{Printer, indent};
use crate::output::source::LoweredLambda;
use crate::syntax::{Expr, LambdaBody, Method, STATIC, Stmt, Type};
use std::fmt::Write;

impl Printer<'_, '_> {
    pub(super) fn statements(
        &mut self,
        statements: &[crate::syntax::Statement],
        method: Option<&Method>,
    ) -> Option<String> {
        let mut out = String::new();
        for stmt in statements {
            let words = &self.source.words;
            let offset = stmt.offset?;
            let start = words.partition_point(|w| w.0 < offset);
            let tokens = &words[start..];
            let tokens = &tokens[..delimiter(tokens, ";")?];
            match &stmt.kind {
                Stmt::Super(None, args)
                    if method.is_some_and(|m| m.name == "<init>")
                        && args.values.is_empty()
                        && args.constructor_types.is_none()
                        && args.type_arguments.is_none() =>
                {
                    ()
                }
                Stmt::Return { value: None, .. } => out.push_str("return;\n"),
                Stmt::Return {
                    value: Some(value), ..
                } => {
                    let expr = self.expression(&value.expr, method, tokens.get(1..)?)?;
                    let expr = self.convert(expr, &method?.ret)?;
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

    fn convert(&mut self, mut expr: Printed, target: &Type) -> Option<Printed> {
        let target = target.erased();
        if expr.erased == target || expr.erased == Type::Null {
            return Some(expr);
        }
        if !expr.erased.reference() || !target.reference() {
            return None;
        }
        if !crate::compile::assignable(self.classes, &expr.erased, &target).ok()? {
            if !crate::compile::assignable(self.classes, &expr.ty, &target).ok()? {
                return None;
            }
            expr.text = format!("({}){}", self.generated_type(&target)?, expr.text);
            expr.cast = true;
            expr.erased = target;
        }
        Some(expr)
    }

    fn expression(
        &mut self,
        expr: &Expr,
        method: Option<&Method>,
        mut tokens: &[(usize, &str)],
    ) -> Option<Printed> {
        let mut groups = 0;
        while tokens.first()?.1 == "(" && delimiter(&tokens[1..], ")")? + 2 == tokens.len() {
            groups += 1;
            tokens = &tokens[1..tokens.len() - 1];
        }
        let mut result = self.unparenthesized(expr, method, tokens)?;
        result.groups = groups;
        Some(result)
    }

    fn unparenthesized(
        &mut self,
        expr: &Expr,
        method: Option<&Method>,
        tokens: &[(usize, &str)],
    ) -> Option<Printed> {
        match expr {
            Expr::Int(n) => Some(Printed::new(n.to_string(), Type::Int)),
            Expr::Boolean(b) => Some(Printed::new(b.to_string(), Type::Boolean)),
            Expr::Null => Some(Printed::new("null".into(), Type::Null)),
            Expr::String(s)
                if s.bytes()
                    .all(|c| (32..127).contains(&c) && !matches!(c, 34 | 39 | 92)) =>
            {
                Some(Printed::new(
                    format!("\"{s}\""),
                    Type::Object("java/lang/String".into()),
                ))
            }
            Expr::Lambda(lambda) => {
                let owners = self.classes.source_output.as_ref()?.lambdas.borrow();
                let plan = owners.get(&self.class.name)?.get(&lambda.offset)?;
                let mut args = Vec::new();
                if plan.method.flags & STATIC == 0 {
                    args.push("this");
                }
                for (name, _) in &plan.method.params[..plan.captures] {
                    if name.starts_with('<') {
                        return None;
                    }
                    args.push(name);
                }
                Some(Printed::new(
                    format!(
                        "{}.metafactory({})",
                        self.generated_type(&Type::Object(
                            "java/lang/invoke/LambdaMetafactory".into()
                        ))?,
                        args.join(", ")
                    ),
                    plan.target.clone(),
                ))
            }
            Expr::This(_) => {
                let mut value = Printed::new("this".into(), self.class.declaration_type());
                value.nonnull = true;
                Some(value)
            }
            Expr::Name(name, _) => {
                if let Some((_, ty)) = method.and_then(|m| m.params.iter().find(|(n, _)| n == name))
                {
                    return Some(Printed::new(name.clone(), ty.clone()));
                }
                let (owner, field) = self.classes.find_field(self.class, name).ok()??;
                let ty = crate::compile::field_type(
                    self.classes,
                    owner,
                    &self.class.declaration_type(),
                    field,
                )
                .ok()?;
                let mut value = Printed::new(name.clone(), ty);
                value.erased = field.ty.erased();
                Some(value)
            }
            Expr::ReferenceCast(ty, value, site, annotations) if annotations.is_empty() => {
                let close = delimiter(&tokens[1..], ")")? + 1;
                let mut value = self.expression(value, method, &tokens[close + 1..])?;
                if !value.erased.reference() || !ty.erased().reference() {
                    return None;
                }
                self.spelling = site.cast..site.operand;
                if matches!(ty, Type::Variable(..) | Type::Intersection(_)) {
                    return None;
                }
                let cast = self.ty(ty)?;
                if value.groups > 0
                    && !crate::compile::assignable(self.classes, &value.erased, &ty.erased())
                        .ok()?
                {
                    value.text = format!("({cast}){}", value.text);
                }
                let mut printed = Printed::new(format!("({cast}){}", value.render()), ty.clone());
                printed.cast = true;
                Some(printed)
            }
            Expr::New(ty, args, _, anns)
                if anns.is_empty()
                    && args.values.is_empty()
                    && args.constructor_types.is_none()
                    && args.type_arguments.is_none() =>
            {
                self.spelling = args.offset..args.end;
                let mut value = Printed::new(format!("new {}()", self.ty(ty)?), ty.clone());
                value.nonnull = true;
                Some(value)
            }
            Expr::MemberNew(base, new)
                if new.annotations.is_empty() && new.args.constructor_types.is_none() =>
            {
                self.member_new(base, new, method, tokens)
            }
            _ => None,
        }
    }

    pub(super) fn lambda_method(&mut self, plan: &LoweredLambda) -> Option<String> {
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
            || plan.enclosing_span.is_some_and(|s| strict(s.start, s.name))
        {
            out.push_str("strictfp ");
        }
        // javac builds the result tree from the type symbol; every array has the synthetic Array symbol.
        let result = if matches!(method.ret.erased(), Type::Array(_)) {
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
                if name.starts_with('<') {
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
            write!(out, "{} {name}", self.generated_type(&ty.erased())?).unwrap();
        }
        out.push(')');
        if !method.exceptions.is_empty() {
            out.push_str(" throws ");
            for (i, ex) in method.exceptions.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                out.push_str(&self.generated_type(&Type::Object(ex.clone()))?);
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

    fn member_new(
        &mut self,
        base: &Expr,
        new: &crate::syntax::QualifiedNew,
        method: Option<&Method>,
        tokens: &[(usize, &str)],
    ) -> Option<Printed> {
        let select = tokens
            .iter()
            .position(|w| w.0 == new.args.offset)?
            .checked_sub(1)?;
        let base = self.expression(base, method, &tokens[..select])?;
        let ty = base.ty.clone();
        let base = self.convert(base, &ty)?;
        let owner = ty.class_name()?;
        let member = self.classes.member_type(&owner, &new.member).ok()??;
        let name = &new.member;
        let receiver = if new.anonymous.is_some() && base.cast && base.groups == 0 {
            format!("({})", base.text)
        } else {
            base.render()
        };
        let text = if let Some(anon) = &new.anonymous {
            let class = self.classes.source_class(anon)?;
            let anon = class.anonymous.as_ref()?;
            let ctor = anon.super_constructor.get()?;
            let qualifier = ctor.qualifier.as_ref()?;
            let parent = self.classes.find(&member).ok()??;
            let selected = parent
                .methods
                .iter()
                .find(|m| m.name == "<init>" && parent.binary_descriptor(m) == ctor.descriptor)?;
            if selected.generic() {
                return None;
            }
            if self
                .classes
                .source_output
                .as_ref()?
                .bridge_owners
                .borrow()
                .contains(&class.name)
                || ctor.params.iter().any(|(name, _)| name == "x0")
                || ctor.varargs
                || ctor.params.len() != new.args.values.len()
                || anon.exceptions.get().is_some_and(|xs| !xs.is_empty())
                || !ctor.exceptions.is_empty()
            {
                return None;
            }
            let mut args = vec![if base.nonnull && base.groups == 0 {
                receiver
            } else {
                format!("<*nullchk*>{receiver}")
            }];
            let mut params = vec![format!("{} x0", self.synthetic_type(qualifier)?)];
            let mut forwarded = Vec::new();
            let open = select + 1 + tokens[select + 1..].iter().position(|w| w.1 == "(")?;
            let mut remaining = &tokens[open + 1..];
            for (i, ((name, ty), value)) in ctor.params.iter().zip(&new.args.values).enumerate() {
                let sep = if i + 1 == ctor.params.len() { ")" } else { "," };
                let end = delimiter(remaining, sep)?;
                let value = self.expression(value, method, &remaining[..end])?;
                args.push(self.convert(value, ty)?.render());
                remaining = &remaining[end + 1..];
                let modifier = if ctor.final_params.contains(name) {
                    "final "
                } else {
                    ""
                };
                params.push(format!("{modifier}{} {name}", self.synthetic_type(ty)?));
                forwarded.push(name.as_str());
            }
            let ctor = format!(
                "    \n    ({}) {{\n        x0.super({});\n    }}\n",
                params.join(", "),
                forwarded.join(", ")
            );
            let mut child = Printer {
                class,
                source: self.source,
                classes: self.classes,
                members: self.members,
                imports: vec![],
                spelling: 0..0,
            };
            let body = child.body("", Some(ctor))?;
            self.imports.extend(child.imports);
            format!("new {name}({}){{\n{body}}}", args.join(", "))
        } else if new.args.values.is_empty() {
            format!("{receiver}.new {name}()")
        } else {
            return None;
        };
        let mut value = Printed::new(text, Type::Object(member));
        value.nonnull = true;
        Some(value)
    }

    fn synthetic_type(&mut self, ty: &Type) -> Option<String> {
        match ty {
            Type::Object(name) | Type::Parameterized(name, _) => {
                let full = self.classes.qualified_name(name);
                Some(if name.contains('/') {
                    full
                } else {
                    format!(".{full}")
                })
            }
            Type::Array(element) => Some(format!("{}[]", self.synthetic_type(element)?)),
            Type::Variable(..) | Type::Member(..) => None,
            ty => self.ty(ty),
        }
    }
}

struct Printed {
    text: String,
    ty: Type,
    erased: Type,
    cast: bool,
    nonnull: bool,
    groups: usize,
}

impl Printed {
    fn render(&self) -> String {
        format!(
            "{}{}{}",
            "(".repeat(self.groups),
            self.text,
            ")".repeat(self.groups)
        )
    }
    fn new(text: String, ty: Type) -> Self {
        Self {
            text,
            erased: ty.erased(),
            ty,
            cast: false,
            nonnull: false,
            groups: 0,
        }
    }
}

fn delimiter(tokens: &[(usize, &str)], delimiter: &str) -> Option<usize> {
    let mut depth = 0usize;
    for (i, &(_, token)) in tokens.iter().enumerate() {
        if depth == 0 && token == delimiter {
            return Some(i);
        }
        match token {
            "(" | "[" | "{" => depth += 1,
            ")" | "]" | "}" => depth = depth.checked_sub(1)?,
            _ => (),
        }
    }
    None
}
