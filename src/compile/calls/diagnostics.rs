use super::*;
use crate::diagnostics::{TypePrinter, print_types};

struct Argument<'e> {
    expr: Option<&'e Expr>,
    ty: Option<Type>,
    display: String,
}

/// Hvorfor en kandidat ikke passer, slik javacs `MethodCheckDiag` skiller dem.
struct Inapplicable {
    reason: String,
    arity: bool,
    /// Argumentet og årsaken når javacs `-Xdiags:compact` kan skrive feilen om til
    /// `prob.found.req` ved argumentet.
    mismatch: Option<(MismatchSite, String)>,
}

impl From<String> for Inapplicable {
    fn from(reason: String) -> Self {
        Self {
            reason,
            arity: false,
            mismatch: None,
        }
    }
}

/// Hvor javac melder et argument som ikke passer: argumentet, en gren i et betinget
/// argument eller selve kallet.
#[derive(Clone, Copy)]
enum MismatchSite {
    Argument(usize),
    Branch(usize),
    Call,
}

/// En feil ved et kall, eventuelt flyttet til et argument.
struct InapplicableMessage {
    text: String,
    argument: Option<MismatchSite>,
    compressed: bool,
}

impl InapplicableMessage {
    fn verbose(text: String) -> Self {
        Self {
            text,
            argument: None,
            compressed: false,
        }
    }

    /// `cant.apply.symbol`, eller i kompakt form `prob.found.req` ved argumentet som ikke passer.
    fn single(text: String, reason: &Inapplicable, compact: bool) -> Self {
        match &reason.mismatch {
            Some((site, why)) if compact => Self {
                text: format!("prob.found.req: {why}"),
                argument: Some(*site),
                compressed: true,
            },
            _ => Self::verbose(text),
        }
    }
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
                let column = |pos: usize| {
                    let text = self
                        .classes
                        .diagnostic_sources
                        .get(self.class.name.as_str())?;
                    Some(format!("@{}", text.position(pos).1))
                };
                let (ty, display) = if let Some(pos) = offset {
                    (None, column(pos)?)
                } else {
                    let ty = known
                        .and_then(|types| types.get(i))
                        .cloned()
                        .or_else(|| self.type_probe(&mut Pool::default()).expr(expr).ok())?;
                    // En poly-betinget er utsatt hos javac og vises med posisjonen sin.
                    let display = match expr {
                        Expr::Conditional(_, yes, no, [_, _, _, question, ..])
                            if !super::super::infer::standalone_conditional(self, yes, no) =>
                        {
                            column(*question)?
                        }
                        _ => TypePrinter::new(self.classes).print(&ty),
                    };
                    (Some(ty), display)
                };
                Some(Argument {
                    expr: Some(expr),
                    ty,
                    display,
                })
            })
            .collect()
    }

    pub(in crate::compile) fn conversion_reason(
        &self,
        from: &Type,
        to: &Type,
    ) -> Result<Option<String>> {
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

    /// Den første grenen i en poly-betinget som ikke passer målet, med javacs posisjon
    /// for grenen og årsaken. Nøstede betingede meldes ved den innerste grenen.
    fn conditional_mismatch(&self, expr: &Expr, to: &Type) -> Result<Option<(usize, String)>> {
        let Expr::Conditional(_, yes, no, [.., yes_pos, no_pos]) = expr else {
            return Ok(None);
        };
        if super::super::infer::standalone_conditional(self, yes, no) {
            return Ok(None);
        }
        for (branch, pos) in [(yes, *yes_pos), (no, *no_pos)] {
            let found = match self.conditional_mismatch(branch, to)? {
                Some(found) => Some(found),
                None => match self.type_probe(&mut Pool::default()).expr(branch) {
                    Ok(ty) => self.conversion_reason(&ty, to)?.map(|why| (pos, why)),
                    Err(_) => return Ok(None),
                },
            };
            if let Some((pos, why)) = found {
                return Ok(Some((
                    pos,
                    format!("(compiler.misc.incompatible.type.in.conditional: {why})"),
                )));
            }
        }
        Ok(None)
    }

    fn argument_mismatch(
        &self,
        index: usize,
        arg: &Argument,
        to: &Type,
    ) -> Result<Option<(MismatchSite, String)>> {
        if let Some(expr) = arg.expr
            && let Some((pos, why)) = self.conditional_mismatch(expr, to)?
        {
            return Ok(Some((MismatchSite::Branch(pos), why)));
        }
        Ok(self.plain_argument_mismatch(arg, to)?.map(|why| {
            // javac melder en lambda som ikke passer ved kallet, ikke ved argumentet.
            let site = if matches!(arg.expr, Some(Expr::Lambda(_))) {
                MismatchSite::Call
            } else {
                MismatchSite::Argument(index)
            };
            (site, why)
        }))
    }

    fn plain_argument_mismatch(&self, arg: &Argument, to: &Type) -> Result<Option<String>> {
        if let Some(from) = &arg.ty {
            let reason = self.conversion_reason(from, to)?;
            return Ok(if matches!(arg.expr, Some(Expr::Conditional(..))) {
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
        if let Some(Expr::MethodReference(base, name, _)) = arg.expr
            && name == "<init>"
            && let Ok((ty, true, _)) = self
                .type_probe(&mut Pool::default())
                .reference_receiver(base, Some(&result))
            && let Ok(owner) = self.object(ty.clone())
            && owner.flags & (ABSTRACT | ENUM | INTERFACE) == 0
            && let Some(reason) = self.constructor_reference_error(owner, &ty, &params, base)?
        {
            return Ok(Some(reason));
        }
        let from = match arg.expr {
            Some(Expr::MethodReference(base, name, _)) => {
                match self.reference_return_type(base, name, &params, &result) {
                    Ok(ty) => Some(ty),
                    Err(references::ReferenceError::Invalid(reason)) => return Ok(Some(reason)),
                    Err(_) => None,
                }
            }
            Some(Expr::ArrayConstructor(array, _))
                if params.len() == 1 && self.convertible(&params[0], &Type::Int, true)? =>
            {
                Some(array.clone())
            }
            _ => None,
        };
        if result != Type::Void
            && let Some(from) = from
        {
            return Ok(self
                .conversion_reason(&from, &result)?
                .map(|why| format!("(compiler.misc.incompatible.ret.type.in.mref: {why})")));
        }
        let Some(Expr::Lambda(lambda)) = arg.expr else {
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
    ) -> Result<Option<Inapplicable>> {
        let variables = method
            .binary_signature
            .as_deref()
            .and_then(crate::signature::warning_parameters)
            .map(|(v, _)| v)
            .filter(|_| !method.fixed_parameters)
            .unwrap_or_default();
        let vars = variables.trim_matches(['<', '>']);
        let Some(params) = method.parameters_for(args.len(), method.flags & VARARGS != 0)? else {
            return Ok(Some(Inapplicable {
                reason: if vars.is_empty() {
                    "(compiler.misc.arg.length.mismatch)".into()
                } else {
                    format!("(compiler.misc.infer.arg.length.mismatch: {vars})")
                },
                // javacs `filterCandidates` fjerner bare `arg.length.mismatch` uten argumenter.
                arity: vars.is_empty(),
                mismatch: None,
            }));
        };
        for (i, (arg, to)) in args.iter().zip(params).enumerate() {
            if let Some((site, why)) = self.argument_mismatch(i, arg, &to)? {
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
                        return Ok(Some(Inapplicable::from(format!(
                            "(compiler.misc.incompatible.bounds: {n}, (compiler.misc.upper.bounds: {}), (compiler.misc.lower.bounds: {}))",
                            self.classes.qualified_name(upper),
                            TypePrinter::new(self.classes).print(&lower)
                        ))));
                    }
                }
                let varargs = method.flags & VARARGS != 0 && i + 1 >= method.params.len();
                let key = if varargs {
                    "varargs.argument.mismatch"
                } else {
                    "no.conforming.assignment.exists"
                };
                // javacs `inferArgMismatchTemplate` krever at årsaken ikke nevner inferensvariablene.
                let mentions_variable = vars.split(',').any(|v| {
                    why.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$'))
                        .any(|word| word == v)
                });
                let mismatch = (!varargs && (vars.is_empty() || !mentions_variable))
                    .then(|| (site, why.clone()));
                let reason = if vars.is_empty() {
                    format!("(compiler.misc.{key}: {why})")
                } else {
                    format!("(compiler.misc.infer.{key}: {vars}, {why})")
                };
                return Ok(Some(Inapplicable {
                    reason,
                    arity: false,
                    mismatch,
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
        candidates: RejectedCandidates<'_, 'a>,
        args: &[Expr],
        known: Option<&[Type]>,
        offset: Option<usize>,
    ) -> Result<bool> {
        let Some(pos) = offset.filter(|_| self.diagnostics.is_some() && !self.probing_types) else {
            return Ok(false);
        };
        let Some(arguments) = self.diagnostic_arguments(args, known) else {
            return Ok(false);
        };
        let mut void_argument = false;
        for argument in &arguments {
            if argument.ty == Some(Type::Void)
                && let Some(Expr::Call(_, _, _, _, Some(site))) = argument.expr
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
        let compact = self.classes.compact_method_diagnostics;
        let Some(message) =
            self.inapplicable_message(owner, receiver, candidates, &arguments, compact)?
        else {
            return Ok(false);
        };
        let pos = match message.argument {
            Some(MismatchSite::Argument(index)) => self
                .argument_positions
                .last()
                .and_then(|positions| positions.get(index).copied())
                .unwrap_or(pos),
            Some(MismatchSite::Branch(branch)) => branch,
            Some(MismatchSite::Call) | None => pos,
        };
        if message.compressed {
            self.classes.compressed_diagnostics.set(true);
        }
        self.case_error(
            pos,
            BodyError::Invocation(format!("compiler.err.{}", message.text)),
        )?;
        Ok(true)
    }

    pub(in crate::compile) fn constructor_reference_error(
        &self,
        owner: &'a Class,
        receiver: &Type,
        params: &[Type],
        base: &Expr,
    ) -> Result<Option<String>> {
        let diamond = !matches!(base, Expr::TypeQualifier(..));
        let arguments = params
            .iter()
            .map(|ty| Argument {
                expr: None,
                display: TypePrinter::new(self.classes).print(ty),
                ty: Some(ty.clone()),
            })
            .collect::<Vec<_>>();
        Ok(self
            .inapplicable_message(
                owner,
                Some(receiver),
                RejectedCandidates::Constructors { diamond },
                &arguments,
                false,
            )?
            .map(|message| {
                format!(
                    "(compiler.misc.invalid.mref: kindname.constructor, (compiler.misc.{}))",
                    message.text
                )
            }))
    }

    fn inapplicable_message(
        &self,
        owner: &'a Class,
        receiver: Option<&Type>,
        candidates: RejectedCandidates<'_, 'a>,
        arguments: &[Argument],
        compact: bool,
    ) -> Result<Option<InapplicableMessage>> {
        let actual = if arguments.is_empty() {
            "compiler.misc.no.args".into()
        } else {
            arguments
                .iter()
                .map(|a| a.display.as_str())
                .collect::<Vec<_>>()
                .join(",")
        };
        let (attempted, method_name, imported, diamond) = match candidates {
            RejectedCandidates::Overloads(methods) => {
                let Some(first) = methods.first() else {
                    return Ok(None);
                };
                (methods, first.name.as_str(), first.imported, false)
            }
            RejectedCandidates::Constructors { diamond } => (&[][..], "<init>", false, diamond),
        };
        let constructor = method_name == "<init>";
        let kind = if constructor { "constructor" } else { "method" };
        let qualified = self.classes.qualified_name(&owner.name);
        let name = if constructor {
            qualified.rsplit('.').next().unwrap()
        } else {
            method_name
        };
        let alternatives = if constructor {
            self.lookup_class_methods_from(Some(owner), owner, receiver, method_name, None)?
        } else if imported {
            let mut methods = self.imported_methods(method_name, None)?;
            methods.reverse();
            methods
        } else {
            let mut methods =
                self.lookup_class_methods_from(None, owner, receiver, method_name, None)?;
            for m in attempted {
                if !methods.iter().any(|d| std::ptr::eq(m.method, d.method)) {
                    methods.push(m.clone());
                }
            }
            methods
        };
        let mut details = Vec::new();
        let types: Option<Vec<Type>> = arguments.iter().map(|a| a.ty.clone()).collect();
        let mut last_strict_access = false;
        let mut deferred_access = false;
        for declaration in &alternatives {
            let selected = attempted
                .iter()
                .find(|m| std::ptr::eq(m.method, declaration.method));
            let mut inferred;
            let m = if let Some(m) = selected {
                m
            } else if constructor
                && declaration.generic()
                && let Some(types) = &types
                && let Some(call) = generics::from_arguments(
                    self.classes,
                    owner,
                    receiver,
                    declaration,
                    types,
                    CallContext::Infer,
                )
            {
                inferred = declaration.clone();
                inferred.params = call.params;
                &inferred
            } else {
                declaration
            };
            let (strict, fixed) = if let Some(ts) = types
                .as_deref()
                .filter(|ts| constructor && ts.len() == m.params.len())
            {
                let strict = self.compatible(ts, &m.params, false)?;
                (
                    strict,
                    strict || m.flags & VARARGS != 0 && self.compatible(ts, &m.params, true)?,
                )
            } else {
                (false, false)
            };
            let reason = if fixed {
                None
            } else {
                self.applicability_reason(m, arguments)?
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
            let declaring = self.classes.qualified_name(&m.owner.name);
            let symbol = crate::diagnostics::instantiated_method_symbol(
                self.classes,
                m,
                if constructor { &declaring } else { name },
                params,
            );
            let access = reason.is_none()
                && constructor
                && selected.is_none()
                && !self
                    .classes
                    .member_accessible(self.class, m.owner, m.flags & !PROTECTED)?;
            let reason = if access {
                let mut access_symbol =
                    crate::diagnostics::method_symbol(self.classes, m, &declaring);
                if diamond
                    && let Some(signature) = owner.signature.as_deref()
                    && let Some((vars, _)) = crate::signature::formals(signature)
                {
                    let vars = vars
                        .iter()
                        .map(|(name, _)| *name)
                        .collect::<Vec<_>>()
                        .join(",");
                    access_symbol = if let Some(method_vars) = access_symbol.strip_prefix('<') {
                        format!("<{vars},{method_vars}")
                    } else {
                        format!("<{vars}>{access_symbol}")
                    };
                }
                let message = if m.flags & (PRIVATE | PROTECTED) == 0 {
                    format!("not.def.public.cant.access: {access_symbol}, {declaring}")
                } else {
                    let modifier = if m.flags & PRIVATE != 0 {
                        "private"
                    } else {
                        "protected"
                    };
                    format!("report.access: {access_symbol}, {modifier}, {declaring}")
                };
                if alternatives.len() == 1 {
                    return Ok(Some(InapplicableMessage::verbose(message)));
                }
                Inapplicable::from(format!("(compiler.misc.{message})"))
            } else if let Some(reason) = reason {
                reason
            } else {
                return Ok(None);
            };
            let formal = if params.is_empty() {
                "compiler.misc.no.args".into()
            } else {
                print_types(self.classes, params)
            };
            let owner_type = TypePrinter::new(self.classes).print(&m.owner.declaration_type());
            let owner_kind = m.owner.diagnostic_kind();
            let single = format!(
                "cant.apply.symbol: kindname.{kind}, {name}, {formal}, {actual}, kindname.{owner_kind}, {owner_type}, {}",
                reason.reason
            );
            if alternatives.len() == 1 {
                return Ok(Some(InapplicableMessage::single(single, &reason, compact)));
            }
            deferred_access = access && strict && !last_strict_access;
            last_strict_access = access && strict;
            let detail = format!(
                "(compiler.misc.inapplicable.method: kindname.{kind}, {declaring}, {symbol}, {})",
                reason.reason
            );
            details.push((detail, single, reason));
        }
        if details.is_empty() {
            return Ok(None);
        }
        // javac visits declarations in reverse and defers a lone access error until the next candidate.
        if deferred_access && details.len() >= 2 {
            let n = details.len();
            details.swap(n - 1, n - 2);
        }
        // Som javacs `filterCandidates`: kompakte diagnoser utelater kandidater med feil antall argumenter.
        let total = details.len();
        if compact && details.iter().any(|(_, _, r)| !r.arity) {
            details.retain(|(_, _, r)| !r.arity);
        }
        let compressed = details.len() != total;
        if let [(_, single, reason)] = details.as_slice() {
            let mut message = InapplicableMessage::single(single.clone(), reason, compact);
            message.compressed |= compressed;
            return Ok(Some(message));
        }
        let details: Vec<_> = details.into_iter().map(|(detail, ..)| detail).collect();
        Ok(Some(InapplicableMessage {
            text: format!(
                "cant.apply.symbols: kindname.{kind}, {name}, {actual},{{{}}}",
                details.join(",")
            ),
            argument: None,
            compressed,
        }))
    }
}
