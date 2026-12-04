use super::*;
use crate::diagnostics::{TypePrinter, print_types};

struct Argument<'e> {
    expr: &'e Expr,
    ty: Option<Type>,
    display: String,
}

impl Context<'_, '_> {
    fn diagnostic_arguments<'e>(
        &self,
        args: &'e [Expr],
        known: Option<&[Type]>,
    ) -> Option<Vec<Argument<'e>>> {
        args.iter()
            .enumerate()
            .map(|(i, expr)| {
                let offset = match expr {
                    Expr::Lambda(lambda) => Some(lambda.offset),
                    Expr::MethodReference(_, _, pos) | Expr::ArrayConstructor(_, pos) => Some(*pos),
                    _ => None,
                };
                let (ty, display) = if let Some(pos) = offset {
                    let text = self
                        .classes
                        .diagnostic_sources
                        .get(self.class.name.as_str())?;
                    (None, format!("@{}", text.position(pos).1))
                } else {
                    let ty = known
                        .and_then(|types| types.get(i))
                        .cloned()
                        .or_else(|| self.type_probe(&mut Pool::default()).expr(expr).ok())?;
                    let display = TypePrinter::new(self.classes).print(&ty);
                    (Some(ty), display)
                };
                Some(Argument { expr, ty, display })
            })
            .collect()
    }

    fn conversion_reason(&self, from: &Type, to: &Type) -> Result<Option<String>> {
        if self.convertible(from, to, true)? {
            return Ok(None);
        }
        let key = if from.numeric() && to.numeric() {
            "possible.loss.of.precision"
        } else {
            "inconvertible.types"
        };
        let mut printer = TypePrinter::new(self.classes);
        Ok(Some(format!(
            "(compiler.misc.{key}: {}, {})",
            printer.print(from),
            printer.print(to)
        )))
    }

    fn argument_mismatch(&self, arg: &Argument, to: &Type) -> Result<Option<String>> {
        if let Some(from) = &arg.ty {
            let reason = self.conversion_reason(from, to)?;
            return Ok(if matches!(arg.expr, Expr::Conditional(..)) {
                reason.map(|why| format!("(compiler.misc.incompatible.type.in.conditional: {why})"))
            } else {
                reason
            });
        }
        let Ok((_, params, result)) = self.functional_signature(to) else {
            let ty = TypePrinter::new(self.classes).print(to);
            if let Ok(interface) = self.object(to.clone())
                && interface.flags & INTERFACE != 0
            {
                let key = match self.abstract_methods(interface)? {
                    references::AbstractMethods::None => "no.abstracts",
                    references::AbstractMethods::Multiple => "incompatible.abstracts",
                    references::AbstractMethods::One(..) => return Ok(None),
                };
                let name = self.classes.qualified_name(&interface.name);
                return Ok(Some(format!(
                    "(compiler.misc.not.a.functional.intf.1: {ty}, (compiler.misc.{key}: kindname.interface, {name}))"
                )));
            }
            return Ok(Some(format!("(compiler.misc.not.a.functional.intf: {ty})")));
        };
        if result != Type::Void {
            let from = match arg.expr {
                Expr::MethodReference(base, name, _) => {
                    self.reference_return_type(base, name, &params, &result)
                }
                Expr::ArrayConstructor(array, _)
                    if params.len() == 1 && self.convertible(&params[0], &Type::Int, true)? =>
                {
                    Some(array.clone())
                }
                _ => None,
            };
            if let Some(from) = from {
                return Ok(self
                    .conversion_reason(&from, &result)?
                    .map(|why| format!("(compiler.misc.incompatible.ret.type.in.mref: {why})")));
            }
        }
        let Expr::Lambda(lambda) = arg.expr else {
            return Ok(None);
        };
        if lambda.params.len() != params.len()
            || (!lambda.explicit_types.is_empty() && lambda.explicit_types != params)
        {
            return Ok(Some(
                "(compiler.misc.incompatible.arg.types.in.lambda)".into(),
            ));
        }
        let why = match &lambda.body {
            LambdaBody::Value(expr) if result != Type::Void => {
                let mut pool = Pool::default();
                let mut probe = self.type_probe(&mut pool);
                for (n, t) in lambda.params.iter().zip(&params) {
                    probe.declare(n, t)?;
                }
                let Ok(from) = probe.target_expr(expr, &result) else {
                    return Ok(None);
                };
                self.conversion_reason(&from, &result)?
            }
            LambdaBody::Block(body) if body.is_empty() && result != Type::Void => Some(format!(
                "(compiler.misc.missing.ret.val: {})",
                TypePrinter::new(self.classes).print(&result)
            )),
            LambdaBody::Value(_) if result == Type::Void && lambda.statement_error.is_some() => {
                Some("(compiler.misc.stat.expr.expected)".into())
            }
            _ => None,
        };
        Ok(why.map(|w| format!("(compiler.misc.incompatible.ret.type.in.lambda: {w})")))
    }

    fn applicability_reason(
        &self,
        method: &Candidate,
        args: &[Argument],
    ) -> Result<Option<String>> {
        let variables = method
            .binary_signature
            .as_deref()
            .and_then(crate::signature::warning_parameters)
            .map(|(v, _)| v)
            .unwrap_or_default();
        let vars = variables.trim_matches(['<', '>']);
        let Some(params) = method.parameters_for(args.len(), method.flags & VARARGS != 0)? else {
            return Ok(Some(if vars.is_empty() {
                "(compiler.misc.arg.length.mismatch)".into()
            } else {
                format!("(compiler.misc.infer.arg.length.mismatch: {vars})")
            }));
        };
        for (i, (arg, to)) in args.iter().zip(params).enumerate() {
            if let Some(why) = self.argument_mismatch(arg, &to)? {
                if args.len() == 1
                    && let (Type::Variable(n, _), Some(from)) = (&to, &arg.ty)
                    && let Some((_, bound)) = method
                        .binary_signature
                        .as_deref()
                        .and_then(crate::signature::declaration_parameters)
                        .into_iter()
                        .flatten()
                        .find(|(v, _)| v == n)
                    && let Type::Variable(_, bound) = bound
                    && let Type::Object(upper) = bound.resolved().as_ref()
                {
                    let lower = conversions::wrapper(from)
                        .map(|(n, _)| Type::Object(n.into()))
                        .unwrap_or_else(|| from.clone());
                    if !assignable(self.classes, &lower, &Type::Object(upper.clone()))? {
                        return Ok(Some(format!(
                            "(compiler.misc.incompatible.bounds: {n}, (compiler.misc.upper.bounds: {}), (compiler.misc.lower.bounds: {}))",
                            self.classes.qualified_name(upper),
                            TypePrinter::new(self.classes).print(&lower)
                        )));
                    }
                }
                let key = if method.flags & VARARGS != 0 && i + 1 >= method.params.len() {
                    "varargs.argument.mismatch"
                } else {
                    "no.conforming.assignment.exists"
                };
                return Ok(Some(if vars.is_empty() {
                    format!("(compiler.misc.{key}: {why})")
                } else {
                    format!("(compiler.misc.infer.{key}: {vars}, {why})")
                }));
            }
        }
        Ok(None)
    }
}

impl<'a> Context<'a, '_> {
    pub(in crate::compile) fn missing_call(
        &mut self,
        (owner, ty): (&'a Class, Option<&Type>),
        receiver: Option<&Expr>,
        name: &str,
        args: &[Expr],
        types: Option<&InvocationTypes>,
        site: CallSite,
    ) -> Result<bool> {
        let parents = self.classes.superclasses(&owner.name)?;
        let interfaces = hierarchy::interfaces(owner, &parents, self.classes)?;
        if self.probing_types
            || std::iter::once(owner)
                .chain(parents)
                .chain(interfaces)
                .any(|c| c.methods.iter().any(|m| m.name == name))
        {
            return Ok(false);
        }
        let Some(actual) = self.diagnostic_arguments(args, None) else {
            return Ok(false);
        };
        let actual = actual
            .iter()
            .map(|a| a.display.as_str())
            .collect::<Vec<_>>()
            .join(",");
        let params = types.map_or_else(String::new, |t| print_types(self.classes, &t.args));
        let ty = ty.cloned().unwrap_or_else(|| {
            if receiver.is_some() {
                Type::Object(owner.name.clone())
            } else {
                self.class.declaration_type()
            }
        });
        let printed = TypePrinter::new(self.classes).print(&ty);
        let location =
            match receiver {
                Some(Expr::This | Expr::Super(_) | Expr::EnclosingThis(_)) => None,
                Some(
                    Expr::Name(var, _) | Expr::Field(_, var, _) | Expr::LocalQualifier(var, ..),
                ) if self.class_qualifier(receiver.unwrap())?.is_none() => Some(format!(
                    "(compiler.misc.location.1: kindname.variable, {var}, {printed})"
                )),
                _ => Some(format!(
                    "(compiler.misc.location: kindname.{}, {printed}, null)",
                    owner.diagnostic_kind()
                )),
            };
        let suffix = if params.is_empty() { "" } else { ".params" };
        let key = if location.is_some() {
            "cant.resolve.location.args"
        } else {
            "cant.resolve.args"
        };
        let mut message =
            format!("compiler.err.{key}{suffix}: kindname.method, {name}, {params}, {actual}");
        if let Some(location) = location {
            message.push_str(", ");
            message.push_str(&location);
        }
        self.case_error(site.selector, BodyError::Invocation(message))?;
        Ok(true)
    }

    pub(in crate::compile) fn report_inapplicable(
        &mut self,
        owner: &'a Class,
        receiver: Option<&Type>,
        attempted: &[Candidate<'a>],
        args: &[Expr],
        known: Option<&[Type]>,
        offset: Option<usize>,
    ) -> Result<bool> {
        let Some(pos) = offset.filter(|_| self.diagnostics.is_some() && !self.probing_types) else {
            return Ok(false);
        };
        let Some(first) = attempted.first() else {
            return Ok(false);
        };
        let Some(arguments) = self.diagnostic_arguments(args, known) else {
            return Ok(false);
        };
        let mut void_argument = false;
        for argument in &arguments {
            if argument.ty == Some(Type::Void)
                && let Expr::Call(_, _, _, _, Some(site)) = argument.expr
            {
                self.case_error(
                    site.arguments,
                    BodyError::Invocation("compiler.err.void.not.allowed.here".into()),
                )?;
                void_argument = true;
            }
        }
        if void_argument {
            return Ok(true);
        }
        let actual = if arguments.is_empty() {
            "compiler.misc.no.args".into()
        } else {
            arguments
                .iter()
                .map(|a| a.display.as_str())
                .collect::<Vec<_>>()
                .join(",")
        };
        let kind = if first.name == "<init>" {
            "constructor"
        } else {
            "method"
        };
        let qualified = self.classes.qualified_name(&owner.name);
        let name = if kind == "constructor" {
            qualified.rsplit('.').next().unwrap()
        } else {
            &first.name
        };
        let alternatives = if first.imported {
            let mut methods = self.imported_methods(&first.name, None)?;
            methods.reverse();
            methods
        } else {
            let mut methods =
                self.lookup_class_methods_from(None, owner, receiver, &first.name, None)?;
            for m in attempted {
                if !methods.iter().any(|d| std::ptr::eq(m.method, d.method)) {
                    methods.push(m.clone());
                }
            }
            methods
        };
        let mut details = Vec::new();
        for declaration in &alternatives {
            let m = attempted
                .iter()
                .find(|m| std::ptr::eq(m.method, declaration.method))
                .unwrap_or(declaration);
            let Some(reason) = self.applicability_reason(m, &arguments)? else {
                return Ok(false);
            };
            let declared = if declaration.generic() && !declaration.raw_receiver {
                declaration
                    .binary_signature
                    .as_deref()
                    .and_then(crate::signature::warning_parameters)
                    .map(|(_, params)| params)
            } else {
                None
            };
            let params = declared.as_deref().unwrap_or(&declaration.params);
            if alternatives.len() == 1 {
                let formal = if params.is_empty() {
                    "compiler.misc.no.args".into()
                } else {
                    print_types(self.classes, params)
                };
                let declaring = TypePrinter::new(self.classes).print(&m.owner.declaration_type());
                let owner_kind = m.owner.diagnostic_kind();
                self.case_error(pos, BodyError::Invocation(format!(
                    "compiler.err.cant.apply.symbol: kindname.{kind}, {name}, {formal}, {actual}, kindname.{owner_kind}, {declaring}, {reason}"
                )))?;
                return Ok(true);
            }
            let symbol =
                crate::diagnostics::instantiated_method_symbol(self.classes, m, name, params);
            let declaring = self.classes.qualified_name(&m.owner.name);
            details.push(format!("(compiler.misc.inapplicable.method: kindname.{kind}, {declaring}, {symbol}, {reason})"));
        }
        self.case_error(
            pos,
            BodyError::Invocation(format!(
                "compiler.err.cant.apply.symbols: kindname.{kind}, {name}, {actual},{{{}}}",
                details.join(",")
            )),
        )?;
        Ok(true)
    }
}
