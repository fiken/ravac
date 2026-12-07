use super::Printer;
use crate::syntax::{Expr, Method, STATIC, Type};
use std::fmt::Write;

impl Printer<'_, '_> {
    pub(super) fn convert(&mut self, mut expr: Printed, target: &Type) -> Option<Printed> {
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

    pub(super) fn expression(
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

    pub(super) fn typed_expression(
        &mut self,
        expr: &Expr,
        method: Option<&Method>,
        tokens: &[(usize, &str)],
    ) -> Option<Printed> {
        let value = self.expression(expr, method, tokens)?;
        let ty = value.ty.clone();
        self.convert(value, &ty)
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
            Expr::String(s) => {
                let mut value = Printed::new(quoted(s), Type::Object("java/lang/String".into()));
                value.string_tail = true;
                Some(value)
            }
            Expr::Binary(left, crate::syntax::BinaryOp::Add, right, site) => {
                let op = tokens.iter().position(|w| w.0 == site.operator)?;
                let left = self.expression(left, method, &tokens[..op])?;
                let literal = matches!(&**right, Expr::String(_));
                let right = self.expression(right, method, &tokens[op + 1..])?;
                let literal = literal && right.groups == 0;
                let string = Type::Object("java/lang/String".into());
                let ty = if left.ty == string || right.ty == string {
                    string
                } else if left.ty == Type::Int && right.ty == Type::Int {
                    Type::Int
                } else {
                    return None;
                };
                let mut operands = |expr: Printed| {
                    if expr.ty.erased() == Type::Object("java/lang/String".into()) {
                        let ty = expr.ty.clone();
                        self.convert(expr, &ty)
                    } else {
                        Some(expr)
                    }
                };
                let left = operands(left)?;
                let right = operands(right)?;
                let text = if literal && left.string_tail && left.groups == 0 {
                    let mut text = left.text;
                    text.pop();
                    text.push_str(&right.text[1..]);
                    text
                } else {
                    format!("{} + {}", left.render(), right.render())
                };
                let mut result = Printed::new(text, ty);
                result.string_tail = literal;
                Some(result)
            }
            Expr::Unary(crate::syntax::UnaryOp::Not, e, _) => {
                let v = self.expression(e, method, &tokens[1..])?;
                if v.ty != Type::Boolean {
                    return None;
                }
                Some(Printed::new(format!("!{}", v.render()), Type::Boolean))
            }
            Expr::Lambda(lambda) => self.lambda_expression(lambda, method, tokens),
            Expr::This(_) => {
                let mut value = Printed::new("this".into(), self.class.declaration_type());
                value.nonnull = true;
                Some(value)
            }
            Expr::Name(name, _) => {
                if let Some(ty) = self.locals.get(name).or_else(|| {
                    method.and_then(|m| m.params.iter().find(|(n, _)| n == name).map(|(_, t)| t))
                }) {
                    return Some(Printed::new(name.clone(), ty.clone()));
                }
                let scope = std::iter::successors(Some(self.class), |c| {
                    c.enclosing
                        .as_deref()
                        .and_then(|o| self.classes.source_class(o))
                })
                .find_map(|c| {
                    self.classes
                        .find_field(c, name)
                        .ok()?
                        .map(|(owner, field)| (c, owner, field))
                })?;
                let (receiver, owner, field) = scope;
                let text = if field.flags & STATIC == 0
                    && let Some(q) = self.captured_receiver(method, &receiver.name)
                {
                    format!("{q}.{name}")
                } else {
                    name.clone()
                };
                self.field_value(text, &receiver.declaration_type(), owner, field)
            }
            Expr::EnclosingThis(owner, _) => {
                self.spelling = tokens.first()?.0..tokens.last()?.0;
                let text = match self.captured_receiver(method, owner) {
                    Some(q) => q,
                    None => format!("{}.this", self.object_name(owner)?),
                };
                Some(Printed::new(text, Type::Object(owner.clone())))
            }
            Expr::Field(base, name, _) => {
                let dot = tokens.len().checked_sub(2)?;
                let base = self.expression(base, method, &tokens[..dot])?;
                let c = self.classes.find(&base.ty.class_name()?).ok()??;
                let (owner, field) = self.classes.find_field(c, name).ok()??;
                let target = base.ty.clone();
                let base = self.convert(base, &target)?;
                self.field_value(
                    format!("{}.{name}", base.receiver()),
                    &base.ty,
                    owner,
                    field,
                )
            }
            Expr::Call(base, name, args, None, Some(site)) => {
                let calls = self.classes.source_output.as_ref()?.calls.borrow();
                let call = calls.get(&self.class.name)?.get(&site.selector)?;
                let open = tokens.iter().position(|w| w.0 == site.arguments)?;
                let receiver = if let Some(base) = base {
                    let dot = open.checked_sub(2)?;
                    let value = self.expression(base, method, &tokens[..dot])?;
                    let target = value.ty.clone();
                    let value = self.convert(value, &target)?;
                    Some(value.receiver())
                } else if !call.static_member {
                    self.captured_receiver(method, &call.owner)
                } else {
                    None
                };
                let args = self.arguments(site.selector, args, method, &tokens[open + 1..])?;
                let prefix = receiver.map_or_else(String::new, |r| format!("{r}."));
                let mut value =
                    Printed::new(format!("{prefix}{name}({args})"), call.result.clone());
                value.erased = call.erased.clone();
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
                    && args.constructor_types.is_none()
                    && args.type_arguments.is_none() =>
            {
                self.spelling = args.offset..args.end;
                let open = tokens.iter().position(|w| w.1 == "(")?;
                let arguments = if args.values.is_empty() {
                    String::new()
                } else {
                    self.arguments(args.offset, &args.values, method, &tokens[open + 1..])?
                };
                self.spelling = args.offset..tokens[open].0;
                let mut value =
                    Printed::new(format!("new {}({arguments})", self.ty(ty)?), ty.clone());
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

    fn field_value(
        &self,
        text: String,
        receiver: &Type,
        owner: &crate::syntax::Class,
        field: &crate::syntax::Field,
    ) -> Option<Printed> {
        let (ty, _) = crate::compile::field_type(self.classes, owner, receiver, field).ok()?;
        let mut value = Printed::new(text, ty);
        value.erased = field.ty.erased();
        Some(value)
    }

    pub(super) fn arguments(
        &mut self,
        site: usize,
        args: &[Expr],
        method: Option<&Method>,
        mut tokens: &[(usize, &str)],
    ) -> Option<String> {
        let calls = self.classes.source_output.as_ref()?.calls.borrow();
        let call = calls.get(&self.class.name)?.get(&site)?;
        if call.params.len() != args.len() {
            return None;
        }
        let mut out = Vec::new();
        for (i, (arg, ty)) in args.iter().zip(&call.params).enumerate() {
            let sep = if i + 1 == args.len() { ")" } else { "," };
            let end = delimiter(tokens, sep)?;
            let value = self.expression(arg, method, &tokens[..end])?;
            out.push(self.convert(value, ty)?.render());
            tokens = &tokens[end + 1..];
        }
        Some(out.join(", "))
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
                locals: Default::default(),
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

pub(super) struct Printed {
    text: String,
    ty: Type,
    pub(super) erased: Type,
    cast: bool,
    nonnull: bool,
    string_tail: bool,
    groups: usize,
}

impl Printed {
    fn receiver(&self) -> String {
        if self.cast && self.groups == 0 {
            format!("({})", self.text)
        } else {
            self.render()
        }
    }

    pub(super) fn render(&self) -> String {
        format!(
            "{}{}{}",
            "(".repeat(self.groups),
            self.text,
            ")".repeat(self.groups)
        )
    }
    pub(super) fn new(text: String, ty: Type) -> Self {
        Self {
            text,
            erased: ty.erased(),
            ty,
            cast: false,
            nonnull: false,
            string_tail: false,
            groups: 0,
        }
    }
}

pub(super) fn delimiter(tokens: &[(usize, &str)], delimiter: &str) -> Option<usize> {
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

fn quoted(s: &str) -> String {
    let mut out = String::from("\"");
    for ch in crate::syntax::unicode::utf16_units(s) {
        match ch {
            8 => out.push_str("\\b"),
            9 => out.push_str("\\t"),
            10 => out.push_str("\\n"),
            12 => out.push_str("\\f"),
            13 => out.push_str("\\r"),
            34 | 39 | 92 => {
                out.push('\\');
                out.push(char::from_u32(ch.into()).unwrap());
            }
            32..=126 => out.push(char::from_u32(ch.into()).unwrap()),
            _ => write!(out, "\\u{ch:04x}").unwrap(),
        }
    }
    out.push('"');
    out
}
