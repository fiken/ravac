use super::*;
use crate::diagnostics::where_clauses::{Declaration, WhereClauses};
use crate::diagnostics::{TypePrinter, notes, print_types};
use crate::messages::{self, msg};

pub(super) const IMPLICIT_VOID_LAMBDA: &str =
    "(compiler.misc.incompatible.ret.type.in.lambda: (compiler.misc.missing.ret.val: void))";

pub(super) enum LinkedCheck {
    Input,
    Fixed,
    Result { reported: bool },
}

#[derive(Default)]
struct Argument<'e> {
    incompatible_block: std::cell::Cell<Option<usize>>,
    nested_error: Option<Inapplicable>,
    invalid_raw_target: bool,
    inference: Option<Box<crate::diagnostics::where_clauses::InferredArgument>>,
    expr: Option<&'e Expr>,
    ty: Option<Type>,
    display: Option<ArgumentDisplay>,
}

enum ArgumentDisplay {
    Text(String),
    Standalone(Type),
    Speculative(Type),
}

impl Argument<'_> {
    fn argument_list_type(&self) -> Option<&Type> {
        match &self.display {
            Some(ArgumentDisplay::Speculative(ty)) => Some(ty),
            _ => self.ty.as_ref(),
        }
    }
}

fn speculative_captures(ty: &mut Type) {
    match ty {
        Type::Capture(c) => {
            let c = std::rc::Rc::make_mut(c);
            c.pass = crate::syntax::CapturePass::Speculative;
            c.link = Default::default();
            speculative_captures(&mut c.upper);
            speculative_captures(&mut c.wildcard);
        }
        Type::Parameterized(_, args) | Type::Intersection(args) => {
            args.iter_mut().for_each(speculative_captures)
        }
        Type::Member(owner, inner) => {
            speculative_captures(owner);
            speculative_captures(inner);
        }
        Type::Array(t, _) | Type::Super(t) | Type::Extends(t) => speculative_captures(t),
        _ => {}
    }
}

/// Whether `call` passes on the capture of a conditional's only non-null arm, which javac captures
/// anew when it checks the call.
fn captures_sole_result(call: &Expr) -> bool {
    matches!(call, Expr::Call(_, _, args, None, _) if args.iter().any(|arg| {
        !std::ptr::eq(specificity::sole_result(arg), arg) || captures_sole_result(arg)
    }))
}

fn argument_types<'a>(printer: &mut TypePrinter<'a>, arguments: &'a [Argument]) -> String {
    arguments
        .iter()
        .map(|arg| match &arg.display {
            Some(ArgumentDisplay::Text(text)) => text.clone(),
            Some(ArgumentDisplay::Standalone(ty) | ArgumentDisplay::Speculative(ty)) => {
                printer.print(ty)
            }
            None => printer.print(arg.ty.as_ref().unwrap()),
        })
        .collect::<Vec<_>>()
        .join(",")
}

/// The end of the token at `start`.
fn token_end(source: &str, start: usize) -> Option<usize> {
    let rest = source.get(start..)?;
    let first = rest.chars().next()?;
    let ident = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    let len = if ident(first) {
        rest.find(|c: char| !ident(c)).unwrap_or(rest.len())
    } else if first == '"' || first == '\'' {
        let mut escaped = false;
        1 + rest[1..]
            .char_indices()
            .find(|&(_, c)| {
                let end = !escaped && c == first;
                escaped = !escaped && c == '\\';
                end
            })
            .map_or(rest.len() - 1, |(i, c)| i + c.len_utf8())
    } else {
        first.len_utf8()
    };
    Some(start + len)
}

/// The argument of a `MethodCheckDiag.ARG_MISMATCH` that javac's compact diagnostics keep.
fn compact_detail(reason: &str) -> Option<&str> {
    let reason = reason.strip_suffix(')')?;
    if let Some(detail) = reason.strip_prefix("(compiler.misc.no.conforming.assignment.exists: ") {
        return Some(detail);
    }
    let rest = reason.strip_prefix("(compiler.misc.infer.no.conforming.assignment.exists: ")?;
    Some(&rest[rest.find(", (compiler.misc.")? + 2..])
}

/// The groups of where clauses that explain a name in `reason` or in another kept group.
fn mentioned_clauses(reason: &str, clauses: &str) -> String {
    let word = |c: char| c.is_alphanumeric() || matches!(c, '_' | '$' | '.');
    let mut groups: Vec<_> = clauses.split("\n- ").skip(1).map(|group| (group, false)).collect();
    let mut text = reason.to_owned();
    while let Some((group, kept)) = groups.iter_mut().find(|(group, kept)| {
        let labels = group.split_once(": ").and_then(|(_, rest)| rest.split_once(",{"));
        !kept
            && labels.is_some_and(|(labels, _)| {
                labels.split(',').any(|label| {
                    let label = notes::strip(label);
                    if label.starts_with("compiler.misc.captured.type") {
                        text.contains("captureof") || text.contains(&*label)
                    } else if label.starts_with("compiler.misc.") {
                        text.contains(&*label) || label.contains("intersection") && text.contains('&')
                    } else {
                        notes::strip(&text).split(|c| !word(c)).any(|part| part == label)
                    }
                })
            })
    }) {
        *kept = true;
        text.push_str(group);
    }
    groups.iter().filter(|(_, kept)| *kept).map(|(group, _)| format!("\n- {group}")).collect()
}

/// Whether an argument mismatch in `message` names a variable being inferred, which javac's
/// `inferArgMismatchTemplate` does not match.
fn mentions_variables(message: &str) -> bool {
    let key = "(compiler.misc.infer.no.conforming.assignment.exists: ";
    let Some((_, rest)) = message.split_once(key) else { return false };
    let Some((variables, detail)) = rest.split_once(", (compiler.misc.") else { return false };
    let (variables, detail) = (notes::strip(variables), notes::strip(detail));
    let identifier = |c: char| c.is_alphanumeric() || matches!(c, '_' | '$' | '.');
    detail
        .split(|c| !identifier(c))
        .any(|word| variables.split(',').any(|v| v == word))
}

/// The parameter types that a `cant.apply.symbol` lists.
fn printed_formals(message: &str) -> Vec<&str> {
    let mut formals = vec![];
    let mut fields = message.splitn(3, ", ").skip(2);
    let Some(rest) = fields.next() else { return formals };
    let (mut depth, mut start) = (0, 0);
    for (i, c) in rest.char_indices() {
        match c {
            '<' => depth += 1,
            '>' => depth -= 1,
            ',' if depth == 0 => {
                formals.push(&rest[start..i]);
                start = i + 1;
                if rest[start..].starts_with(' ') {
                    break;
                }
            }
            _ => {}
        }
    }
    formals
}

/// Reason a candidate is inapplicable, following javac's `MethodCheckDiag` categories.
#[derive(Clone)]
struct Inapplicable {
    reason: String,
    arity: bool,
    /// The argument fits structurally but fails the check after method selection.
    deferred: bool,
    /// Argument and reason when javac's `-Xdiags:compact` can rewrite the error as `prob.found.req`
    /// at the argument.
    mismatch: Option<(MismatchSite, String)>,
}

impl Inapplicable {
    fn deferred_argument(reason: String, varargs: bool) -> Self {
        let key = if varargs {
            "varargs.argument.mismatch"
        } else {
            "no.conforming.assignment.exists"
        };
        Self {
            reason: format!("(compiler.misc.{key}: {reason})"),
            deferred: true,
            arity: false,
            mismatch: None,
        }
    }
}

impl From<String> for Inapplicable {
    fn from(reason: String) -> Self {
        Self {
            reason,
            arity: false,
            deferred: false,
            mismatch: None,
        }
    }
}

/// Where javac reports an incompatible argument (the argument, a conditional branch or the call
/// itself).
#[derive(Clone, Copy)]
enum MismatchSite {
    Argument(usize),
    Branch(usize),
    LambdaResult(usize),
    GenericLambda {
        wrong_arity: bool,
    },
    Call,
    /// Opening `(` of the call.
    Parens,
}

pub(in crate::compile) enum InvocationDiagnostic {
    Message(String),
    Inference { reason: String, clauses: String },
}

impl InvocationDiagnostic {
    fn append_clauses(&mut self, suffix: String) {
        match self {
            Self::Message(text) => text.push_str(&suffix),
            Self::Inference { clauses, .. } => *clauses = suffix,
        }
    }
}

impl std::fmt::Display for InvocationDiagnostic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Message(text) => f.write_str(text),
            Self::Inference { reason, clauses } => write!(f, "prob.found.req: {reason}{clauses}"),
        }
    }
}

/// Error at a call, possibly relocated to an argument.
pub(in crate::compile) struct InapplicableMessage {
    pub(in crate::compile) text: InvocationDiagnostic,
    pub(in crate::compile) plain: Option<String>,
    argument: Option<MismatchSite>,
    compressed: bool,
}

impl InapplicableMessage {
    fn verbose(text: String) -> Self {
        Self {
            text: InvocationDiagnostic::Message(text),
            plain: None,
            argument: None,
            compressed: false,
        }
    }

    /// `cant.apply.symbol`, or compact `prob.found.req` at the incompatible argument.
    fn single(text: String, reason: &Inapplicable, compact: bool) -> Self {
        match &reason.mismatch {
            Some((site, why)) if compact => Self {
                text: InvocationDiagnostic::Message(format!("prob.found.req: {why}")),
                plain: None,
                argument: Some(*site),
                compressed: true,
            },
            _ => Self::verbose(text),
        }
    }
}

impl Context<'_, '_> {
    // The second check against the signature-polymorphic descriptor is strict.
    // A standalone numeric conditional can supply an int parameter, but a poly
    // expression targeting Object cannot box its primitive results in this phase.
    fn strict_polymorphic_result(
        &self,
        expr: &Expr,
        offset: usize,
        scopes: &infer::BranchScopes,
    ) -> Option<(usize, String)> {
        let raw = self.diagnostics.is_some();
        match expr {
            Expr::Conditional(_, yes, no, site)
                if scopes.with_scope(self, expr, |ctx| infer::poly_argument(ctx, expr)) =>
            {
                for (arm, pos) in [(yes, site.arms[0].value), (no, site.arms[1].value)] {
                    if let Some((at, why)) = self.strict_polymorphic_result(arm, pos, scopes) {
                        return Some((at, messages::frag!(raw, "compiler.misc.incompatible.type.in.conditional", why)));
                    }
                }
                None
            }
            Expr::Switch(switch) => {
                let mut error = None;
                for group in &switch.groups {
                    specificity::exit_expressions(&group.body, &mut |value, _| {
                        if error.is_none() {
                            error = self.strict_polymorphic_result(
                                &value.expr, value.offset.unwrap_or(offset), scopes,
                            );
                        }
                    }, true);
                    if let Some((at, why)) = error {
                        return Some((at, messages::frag!(raw, "compiler.misc.incompatible.type.in.switch.expression", why)));
                    }
                }
                None
            }
            _ => scopes.with_scope(self, expr, |ctx| {
                let ty = if matches!(expr, Expr::Conditional(..)) {
                    ctx.probe_value_type(expr)?
                } else {
                    ctx.evidence(expr)?
                };
                if ty.reference() || matches!(ty, Type::Void | Type::Null) {
                    return None;
                }
                let found = TypePrinter::new(self.classes).print(&ty);
                Some((offset, messages::frag!(raw, "compiler.misc.inconvertible.types", found, if raw { self.classes.qualified_name("java/lang/Object") } else { "Object".into() })))
            }),
        }
    }

    pub(super) fn polymorphic_mismatch(
        &mut self,
        method: &Candidate<'_>,
        args: &[Expr],
        site: CallSite,
    ) -> Result<bool> {
        for (i, arg) in args.iter().enumerate() {
            if !matches!(arg, Expr::Switch(_) | Expr::Conditional(..)) || !infer::poly_argument(self, arg) {
                continue;
            }
            let Some(scopes) = infer::BranchScopes::collect(self, arg) else { continue };
            let pos = self.argument_position(i).unwrap_or(site.arguments);
            let Some((at, why)) = self.strict_polymorphic_result(arg, pos, &scopes) else { continue };
            let raw = self.diagnostics.is_some();
            let compact = self.classes.compact_method_diagnostics;
            let (at, message, key) = if compact {
                self.classes.compressed_diagnostics.set(true);
                (at, messages::diag!(raw, "compiler.err.prob.found.req", why), "compiler.err.prob.found.req")
            } else {
                let printer = TypePrinter::new(self.classes);
                let mut printer = if raw { printer } else { printer.plain() };
                let Some(mut inputs) = self.diagnostic_arguments(args, None, site.arguments) else {
                    return Err(why);
                };
                let params = inputs.iter_mut().zip(args).map(|(input, expr)| {
                    if matches!(expr, Expr::Switch(_)) && !raw {
                        input.display = Some(ArgumentDisplay::Text("<none>".into()));
                    }
                    if matches!(expr, Expr::Switch(_) | Expr::Conditional(..))
                        && infer::poly_argument(self, expr)
                    {
                        Type::Object("java/lang/Object".into())
                    } else {
                        match input.ty.as_ref() {
                            None | Some(Type::Null) => Type::Object("java/lang/Void".into()),
                            Some(ty) => ty.clone(),
                        }
                    }
                }).collect::<Vec<_>>();
                let text = messages::diag!(raw,
                    "compiler.err.cant.apply.symbol",
                    messages::kind(raw, "method"),
                    method.name,
                    printer.print_types(&params),
                    argument_types(&mut printer, &inputs),
                    messages::kind(raw, "class"),
                    printer.class_name(&method.owner.name),
                    messages::frag!(raw, "compiler.misc.no.conforming.assignment.exists", why)
                );
                (site.arguments, text, "compiler.err.cant.apply.symbol")
            };
            if self.diagnostics.is_some() {
                self.case_error(at, BodyError::Invocation(message))?;
            } else {
                self.plain_call_error(at, message, key)?;
            }
            return Ok(true);
        }
        Ok(false)
    }

    fn diagnostic_arguments<'e>(
        &self,
        args: &'e [Expr],
        known: Option<&[Type]>,
        diagnostic: usize,
    ) -> Option<Vec<Argument<'e>>> {
        self.probe_arguments(args, known, diagnostic, false, false)
    }

    fn argument_display_position(&self, diagnostic: usize) -> impl FnMut(usize) -> Option<String> + '_ {
        let mut diagnostic_line = None;
        move |offset| {
            let offset = self
                .class
                .source
                .as_ref()
                .and_then(|source| source.grouped_argument(offset))
                .copied()
                .unwrap_or(offset);
            // Only raw diagnostics and tracked keys show argument positions.
            if self.diagnostics.is_none() && !self.classes.track_keys {
                return None;
            }
            let source = self
                .classes
                .diagnostic_sources
                .get(self.class.name.as_str())?;
            let line = *diagnostic_line
                .get_or_insert_with(|| source.position_with_tabs(diagnostic, false).0);
            let (expr_line, column) = source.position_with_tabs(offset, false);
            Some(if expr_line == line {
                format!("@{column}")
            } else {
                format!("@{expr_line}:{column}")
            })
        }
    }

    /// A lambda or method reference argument as javac's `Pretty.toSimpleString` shows it in plain
    /// text, from its source.
    fn argument_text(&self, expr: &Expr) -> Option<String> {
        if !self.classes.plain_from_raw() {
            return None;
        }
        let source = &self.classes.diagnostic_sources.get(self.class.name.as_str())?.text;
        let contextual = self.classes.compiler_level >= 25;
        let simple = |text: &str| crate::syntax::simple_text(text, contextual);
        let text = match expr {
            Expr::Lambda(lambda) => {
                let params = if lambda.explicit_types.is_empty() {
                    format!("({})", lambda.params.join(","))
                } else {
                    let head = source.get(lambda.offset..lambda.body_offset)?;
                    let head = head[..head.rfind("->")?].trim();
                    let inner = head.strip_prefix('(')?.strip_suffix(')')?;
                    format!("({})", simple(inner))
                };
                let body = match &lambda.body {
                    LambdaBody::Value(_) => {
                        let end = lambda.body_end + crate::syntax::token_length(source.get(lambda.body_end..)?);
                        simple(source.get(lambda.body_offset..end)?)
                    }
                    LambdaBody::Block(_) => simple(source.get(lambda.body_offset..=lambda.body_end)?),
                };
                format!("{params}->{body}")
            }
            Expr::MethodReference(_, _, start, _) => {
                let colons = *start + source.get(*start..)?.find("::")?;
                let mut name = colons + 2;
                name += source[name..].len() - source[name..].trim_start().len();
                if source[name..].starts_with('<') {
                    name += source[name..].find('>')? + 1;
                    name += source[name..].len() - source[name..].trim_start().len();
                }
                simple(source.get(*start..token_end(source, name)?)?)
            }
            Expr::Conditional(_, _, _, site) => {
                crate::syntax::simple_argument(source.get(site.start..)?, contextual)
            }
            _ => return None,
        };
        Self::short_expression(text)
    }

    fn probe_arguments<'e>(
        &self,
        args: &'e [Expr],
        known: Option<&[Type]>,
        diagnostic: usize,
        warnings: bool,
        unresolved: bool,
    ) -> Option<Vec<Argument<'e>>> {
        let mut position = self.argument_display_position(diagnostic);
        // Beside a functional argument, javac resolves the call with the type that the syntax
        // gives an argument with erroneous operands.
        let functional = args.iter().any(|a| matches!(a, Expr::Lambda(_) | Expr::MethodReference(..)));
        args.iter()
            .enumerate()
            .map(|(i, expr)| {
                let offset = match expr {
                    Expr::Lambda(lambda) => Some(lambda.offset),
                    Expr::MethodReference(_, _, pos, _) | Expr::ArrayConstructor(_, pos, ..) => {
                        Some(*pos)
                    }
                    _ => None,
                };
                let (ty, display) = if let Some(pos) = offset {
                    let text = match self.argument_text(expr) {
                        Some(text) => text,
                        None => position(pos)?,
                    };
                    (None, Some(ArgumentDisplay::Text(text)))
                } else {
                    let ty = known
                        .and_then(|types| types.get(i))
                        .cloned()
                        .or_else(|| match expr {
                            Expr::Conditional(_, yes, no, _)
                                if !super::super::infer::standalone_conditional(self, yes, no) =>
                            {
                                // A missing method is reported before a deferred argument.
                                self.evidence(expr).or(unresolved.then_some(Type::Null))
                            }
                            Expr::Conditional(..) | Expr::Switch(_) => self.evidence(expr),
                            _ => {
                                let mut pool = Pool::default();
                                let mut probe = self.type_probe(&mut pool);
                                probe.argument_warnings = warnings;
                                probe.expr(expr).ok().or_else(|| self.syntactic_type(expr).filter(|_| functional))
                            }
                        });
                    // javac defers a poly conditional and displays its position.
                    let display = match expr {
                        Expr::Switch(_) => {
                            Some(ArgumentDisplay::Text("compiler.misc.type.none".into()))
                        }
                        Expr::Conditional(_, yes, no, site)
                            if !super::super::infer::standalone_conditional(self, yes, no) =>
                        {
                            self.argument_text(expr)
                                .or_else(|| position(site.question))
                                .map(ArgumentDisplay::Text)
                        }
                        _ if known.is_some() => self
                            .diagnostic_standalone_type(expr)
                            .map(ArgumentDisplay::Standalone),
                        _ => None,
                    };
                    if ty.is_none()
                        && (display.is_none() || self.deferred_functional_arm(expr) != Some(true))
                    {
                        return None;
                    }
                    let ty = ty.map(|t| types::capture_conversion(self.classes, t, expr));
                    let speculative = known.is_some() && (deferred_argument(expr) || self.grouped_argument(i))
                        || captures_sole_result(expr);
                    let display = if speculative
                        && let Some(t) = &ty
                        && !matches!(t, Type::Capture(_))
                        && t.contains_capture()
                        && !matches!(display, Some(ArgumentDisplay::Text(_)))
                    {
                        let mut t = match display {
                            Some(ArgumentDisplay::Standalone(t)) => t,
                            _ => t.clone(),
                        };
                        speculative_captures(&mut t);
                        Some(ArgumentDisplay::Speculative(t))
                    } else {
                        display
                    };
                    (ty, display)
                };
                Some(Argument {
                    expr: Some(expr),
                    ty,
                    display,
                    ..Default::default()
                })
            })
            .collect()
    }

    /// A conditional can be deferred when only its functional branches lack a target type.
    fn deferred_functional_arm(&self, expr: &Expr) -> Option<bool> {
        match expr {
            Expr::Lambda(_) => Some(true),
            Expr::Name(..) => Some(false),
            Expr::MethodReference(..) | Expr::ArrayConstructor(..) => self
                .reference_argument_errors(expr)
                .is_empty()
                .then_some(true),
            Expr::Conditional(condition, yes, no, _) => {
                self.type_probe(&mut Pool::default())
                    .condition_jumps(condition, false)
                    .ok()?;
                let left = self.deferred_functional_arm(yes)?;
                let right = self.deferred_functional_arm(no)?;
                Some(left || right)
            }
            Expr::Switch(switch) => {
                self.probe_value_type(&switch.selector)?;
                for result in specificity::switch_results(switch) {
                    if matches!(
                        result,
                        Expr::MethodReference(..) | Expr::ArrayConstructor(..)
                    ) || self.deferred_functional_arm(result)?
                    {
                        return Some(true);
                    }
                }
                Some(false)
            }
            _ => self
                .probe_value_type(expr)
                .filter(|t| *t != Type::Void)
                .map(|_| false),
        }
    }

    /// Why `T[]::new` cannot accept the function type's parameters. javac treats it as a
    /// constructor taking one `int`.
    pub(in crate::compile) fn array_constructor_mismatch(
        &self,
        params: &[Type],
    ) -> Result<Option<String>> {
        let why = match params {
            [param] => match self.conversion_reason(param, &Type::Int)? {
                Some(why) => format!("(compiler.misc.no.conforming.assignment.exists: {why})"),
                None => return Ok(None),
            },
            _ => "(compiler.misc.arg.length.mismatch)".into(),
        };
        let actual = if params.is_empty() {
            "compiler.misc.no.args".into()
        } else {
            print_types(self.classes, params)
        };
        Ok(Some(format!(
            "(compiler.misc.invalid.mref: kindname.constructor, (compiler.misc.cant.apply.array.ctor: int, {actual}, {why}))"
        )))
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
        let found = match from {
            Type::Capture(c) => std::borrow::Cow::Owned(self.method_result_found(c, from)),
            ty => std::borrow::Cow::Borrowed(ty),
        };
        Ok(Some(format!(
            "(compiler.misc.{key}: {}, {})",
            printer.print(&found),
            printer.print(to)
        )))
    }

    /// javac's `MethodResultInfo.check` takes the `cvarUpperBound` of a captured argument
    /// and captures it again; the captured variables it mentions are new ones.
    fn method_result_found(&self, captured: &CapturedType, from: &Type) -> Type {
        fn rename(ty: &mut Type, chain: &[CapturedType], site: CaptureSite) {
            match ty {
                Type::Capture(c) if chain.contains(c) => {
                    std::rc::Rc::make_mut(c).site = site;
                }
                Type::Array(t, _) | Type::Extends(t) | Type::Super(t) => rename(t, chain, site),
                Type::Parameterized(_, args) | Type::Intersection(args) => {
                    args.iter_mut().for_each(|t| rename(t, chain, site));
                }
                Type::Member(outer, inner) => {
                    rename(outer, chain, site);
                    rename(inner, chain, site);
                }
                _ => {}
            }
        }
        let mut chain = vec![captured.clone()];
        let mut upper = &captured.upper;
        while let Type::Capture(inner) = upper {
            chain.push((**inner).clone());
            upper = &inner.upper;
        }
        let mut upper = upper.clone();
        rename(&mut upper, &chain, CaptureSite::part(from, 1));
        types::capture_at(self.classes, upper, CaptureSite::part(from, 3))
    }

    /// javac's checkReferenceCompatible reports any return mismatch as inconvertible types.
    pub(in crate::compile) fn reference_return_reason(
        &self,
        from: &Type,
        to: &Type,
    ) -> Result<Option<String>> {
        Ok(self.conversion_reason(from, to)?.map(|reason| {
            reason.replacen(
                "(compiler.misc.possible.loss.of.precision:",
                "(compiler.misc.inconvertible.types:",
                1,
            )
        }))
    }

    fn expression_conversion_reason(
        &self,
        expr: Option<&Expr>,
        from: &Type,
        to: &Type,
    ) -> Result<Option<String>> {
        let reason = self.conversion_reason(from, to)?;
        if reason.is_some()
            && let Some(expr @ Expr::Call(_, _, _, None, Some(site))) = expr
        {
            let mut pool = Pool::default();
            let mut probe = self.type_probe(&mut pool);
            probe.nested_argument_reason = Some(site.arguments);
            let typed = probe.invocation_expr(expr, CallContext::Target(to)).is_ok();
            if (typed || probe.forced_target_errors.contains(&site.arguments))
                && let Some((inference, _)) = probe.target_errors.remove(&site.arguments)
            {
                return Ok(Some(inference));
            }
        }
        Ok(reason)
    }

    fn compact_argument_reason(
        &self,
        index: usize,
        arg: &Argument,
        param: &Type,
        method: &Candidate,
        mut why: String,
        with_where: bool,
    ) -> Result<String> {
        let has_captures = self
            .classes
            .simple_names()
            .is_some_and(|n| n.borrow().has_captures());
        if !has_captures && !with_where {
            return Ok(why);
        }
        let Some(from) = &arg.ty else { return Ok(why) };
        let mut parts = WhereClauses::default();
        parts.visit(
            self.classes,
            &shown_argument(from),
            Declaration(self.class, Some(self.method)),
        );
        parts.visit(
            self.classes,
            param,
            Declaration(method.owner, Some(method.method)),
        );
        let _scope = crate::diagnostics::names::NameScope::enter(self.classes, |n| {
            n.use_captures(parts.captures())
        });
        if !parts.captures().is_empty()
            && let Some((_, mismatch)) = self.argument_mismatch(index, arg, param)?
        {
            why = mismatch;
        }
        if with_where {
            why.push_str(&parts.render(self.classes));
        }
        Ok(why)
    }

    /// First branch of a poly conditional that fails to match the target, with javac's position and
    /// reason. Nested conditionals report the innermost branch.
    fn conditional_mismatch(
        &self,
        expr: &Expr,
        to: &Type,
    ) -> Result<Option<(MismatchSite, String)>> {
        let Expr::Conditional(_, yes, no, site) = expr else {
            return Ok(None);
        };
        if super::super::infer::standalone_conditional(self, yes, no) {
            return Ok(None);
        }
        let scopes = infer::BranchScopes::collect(self, expr).unwrap_or_default();
        for (branch, pos) in [
            (yes.as_ref(), site.arms[0].value),
            (no.as_ref(), site.arms[1].value),
        ] {
            let found = match self.conditional_mismatch(branch, to)? {
                Some(found) => Some(found),
                None if matches!(
                    branch,
                    Expr::Lambda(_) | Expr::MethodReference(..) | Expr::ArrayConstructor(..)
                ) =>
                {
                    let mut site = if matches!(branch, Expr::Lambda(_)) {
                        MismatchSite::Call
                    } else {
                        MismatchSite::Branch(pos)
                    };
                    self.plain_argument_mismatch(
                        &Argument {
                            expr: Some(branch),
                            ..Default::default()
                        },
                        to,
                        &mut site,
                    )?
                    .map(|why| (site, why))
                }
                None => match scopes.with_scope(self, branch, |ctx| {
                    ctx.type_probe(&mut Pool::default()).expr(branch)
                }) {
                    Ok(ty) => {
                        let ty = types::capture_conversion(self.classes, ty, branch);
                        self.expression_conversion_reason(Some(branch), &ty, to)?.map(|why| {
                            let why = match branch {
                                Expr::Conditional(..) => {
                                    format!("(compiler.misc.incompatible.type.in.conditional: {why})")
                                }
                                _ => why,
                            };
                            (MismatchSite::Branch(pos), why)
                        })
                    }
                    Err(_) => return Ok(None),
                },
            };
            if let Some((site, why)) = found {
                return Ok(Some((
                    site,
                    format!("(compiler.misc.incompatible.type.in.conditional: {why})"),
                )));
            }
        }
        Ok(None)
    }

    /// javac checks the arms of a conditional that is not pertinent to applicability only for
    /// potential compatibility (JLS 15.12.2.1) while resolving.
    fn potential_compatibility_error(&self, expr: &Expr, to: &Type) -> Option<String> {
        let arity = self.functional_signature(to).ok()?.1.len();
        let mut why = None;
        specificity::all_results(expr, &mut |arm| {
            why = match arm {
                Expr::Lambda(lambda) if lambda.params.len() != arity => {
                    Some("(compiler.misc.incompatible.arg.types.in.lambda)")
                }
                Expr::MethodReference(base, name, _, _)
                    if !self.potentially_compatible_reference(base, name, to) =>
                {
                    Some("(compiler.misc.incompatible.arg.types.in.mref)")
                }
                _ => None,
            };
            why.is_none()
        });
        why.map(Into::into)
    }

    /// Why a branch of the lambda's result does not fit `formal`.
    pub(in crate::compile) fn lambda_branch_mismatch(&self, lambda: &Lambda, formal: &Type) -> Option<String> {
        let LambdaBody::Value(value) = &lambda.body else { return None };
        let expr = &value.expr;
        let (_, params, result) = self.functional_signature(formal).ok()?;
        let mut pool = Pool::default();
        let mut probe = self.type_probe(&mut pool);
        for (name, ty) in lambda.params.iter().zip(&params) {
            probe.declare(name, ty).ok()?;
        }
        // A branch that is wrong by itself says nothing about the others.
        let branches = matches!(expr, Expr::Conditional(..) | Expr::Switch(_))
            && specificity::all_results(expr, &mut |part| probe.probe_value_type(part).is_some());
        let why = branches.then(|| probe.functional_branch_mismatch(expr, &result)).flatten()?;
        Some(format!("(compiler.misc.incompatible.ret.type.in.lambda: {why})"))
    }

    pub(in crate::compile) fn functional_branch_mismatch(
        &self,
        expr: &Expr,
        target: &Type,
    ) -> Option<String> {
        match expr {
            Expr::Conditional(..) => self
                .conditional_mismatch(expr, target)
                .ok()?
                .map(|(_, reason)| reason),
            Expr::Switch(switch) => specificity::switch_results(switch).iter().find_map(|arm| {
                let reason = self.functional_branch_mismatch(arm, target)?;
                Some(format!(
                    "(compiler.misc.incompatible.type.in.switch.expression: {reason})"
                ))
            }),
            Expr::Lambda(_) | Expr::MethodReference(..) | Expr::ArrayConstructor(..) => self
                .plain_argument_mismatch(
                    &Argument {
                        expr: Some(expr),
                        ..Default::default()
                    },
                    target,
                    &mut MismatchSite::Call,
                )
                .ok()?,
            _ => {
                let ty = self.probe_value_type(expr)?;
                self.conversion_reason(&ty, target).ok()?
            }
        }
    }

    fn argument_mismatch(
        &self,
        index: usize,
        arg: &Argument,
        to: &Type,
    ) -> Result<Option<(MismatchSite, String)>> {
        if let Some(expr @ Expr::Conditional(..)) = arg.expr
            && !super::super::infer::pertinent_result(self, expr)
            && let Some(why) = self.potential_compatibility_error(expr, to)
        {
            return Ok(Some((MismatchSite::Call, why)));
        }
        if let Some(expr) = arg.expr
            && let Some(mismatch) = self.conditional_mismatch(expr, to)?
        {
            return Ok(Some(mismatch));
        }
        // ArgumentAttr's `SwitchExpressionType` checks each yielded value against the parameter.
        if let Some(expr @ Expr::Switch(switch)) = arg.expr
            && self.functional_signature(to).is_err()
        {
            let results = specificity::switch_results(switch);
            if results.iter().all(|result| {
                !matches!(
                    result,
                    Expr::Lambda(_)
                        | Expr::MethodReference(..)
                        | Expr::ArrayConstructor(..)
                        | Expr::Conditional(..)
                        | Expr::Switch(_)
                )
            }) {
                let scopes = infer::BranchScopes::collect(self, expr).unwrap_or_default();
                for result in results {
                    if let Some(ty) = scopes.with_scope(self, result, |ctx| ctx.probe_value_type(result))
                        && let Some(reason) = self.conversion_reason(&ty, to)?
                    {
                        return Ok(Some((MismatchSite::Argument(index), reason)));
                    }
                }
            }
        }
        let mut site = match arg.expr {
            Some(Expr::Lambda(_)) => MismatchSite::Call,
            Some(expr @ Expr::Switch(_))
                if !specificity::all_results(
                    expr,
                    &mut |part| !matches!(part, Expr::MethodReference(base, name, _, _) if self.inexact_reference(base, name)),
                ) =>
            {
                MismatchSite::Call
            }
            Some(Expr::Switch(switch))
                if arg.ty.is_none() && self.functional_signature(to).is_err() =>
            {
                let mut site = MismatchSite::Argument(index);
                for result in specificity::switch_results(switch) {
                    match result {
                        Expr::MethodReference(_, _, pos, _)
                        | Expr::ArrayConstructor(_, pos, ..) => {
                            site = MismatchSite::Branch(*pos);
                            break;
                        }
                        Expr::Lambda(_) => {
                            site = MismatchSite::Call;
                            break;
                        }
                        _ if let Some(ty) = self.probe_value_type(result) => {
                            if !self.convertible(&ty, to, true)? {
                                break;
                            }
                        }
                        Expr::Name(..) => {}
                        _ => break,
                    }
                }
                site
            }
            _ => MismatchSite::Argument(index),
        };
        Ok(self
            .plain_argument_mismatch(arg, to, &mut site)?
            .map(|why| (site, why)))
    }

    pub(in crate::compile) fn inferred_lambda_mismatch(
        &self,
        expr: &Expr,
        target: &Type,
    ) -> Option<String> {
        if matches!(target, Type::Intersection(_))
            && let Some(problem) = self.functional_target_problem(target).ok()?
        {
            return Some(problem);
        }
        if !matches!(target, Type::Variable(..) | Type::Capture(_))
            && self.functional_signature(target).is_err()
            && let Ok(owner) = self.object(target.clone())
        {
            return references::functional_problem(
                self.classes,
                owner,
                references::raw_use(target, owner),
            )
            .ok()?;
        }
        self.plain_argument_mismatch(
            &Argument {
                expr: Some(expr),
                ..Default::default()
            },
            target,
            &mut MismatchSite::Call,
        )
        .ok()?
    }

    fn plain_argument_mismatch(
        &self,
        arg: &Argument,
        to: &Type,
        site: &mut MismatchSite,
    ) -> Result<Option<String>> {
        if let Some(from) = &arg.ty {
            let reason = self.expression_conversion_reason(arg.expr, from, to)?;
            if reason.is_some()
                && let Some((_, diamond)) = arg
                    .expr
                    .and_then(|arg| self.diamond_conversion_reason(arg, to))
            {
                return Ok(Some(diamond));
            }
            if matches!(arg.expr, Some(Expr::Conditional(..))) {
                return Ok(reason.map(|why| {
                    format!("(compiler.misc.incompatible.type.in.conditional: {why})")
                }));
            }
            // javac's inference detail has no position of its own.
            if reason.is_some() && reason != self.conversion_reason(from, to)? {
                *site = MismatchSite::Call;
            }
            return Ok(reason);
        }
        // javac's descriptor lookup rejects an ill-formed target before inference.
        if let Type::Parameterized(_, args) = to
            && generics::plain_arguments(args)
            && check_type(to, self.classes).is_err()
        {
            let to = TypePrinter::new(self.classes).print(to);
            return Ok(Some(format!(
                "(compiler.misc.no.suitable.functional.intf.inst: {to})"
            )));
        }
        let Ok((sam, params, result)) = self.functional_signature(to) else {
            if let Err(ground) = self.ground_target(to) {
                return Ok(Some(self.invalid_ground(&ground)));
            }
            return self.functional_target_problem(to);
        };
        if let Some(Expr::MethodReference(base, name, _, _)) = arg.expr
            && name == "<init>"
            && let Ok((ty, true, _)) = self
                .type_probe(&mut Pool::default())
                .reference_receiver(base, "<init>")
            && let Ok(owner) = self.object(ty.clone())
            && owner.flags & (ABSTRACT | ENUM | INTERFACE) == 0
            && let Some(reason) = self.constructor_reference_error(owner, &ty, &params, base)?
        {
            return Ok(Some(reason));
        }
        let from = match arg.expr {
            Some(Expr::MethodReference(base, name, site, types)) => {
                let explicit = types.as_deref().and_then(InvocationTypes::explicit);
                // javac searches with the inferred method's own variables free (JLS 18.2.1).
                let free = self
                    .reference_search_free
                    .borrow()
                    .clone()
                    .filter(|search| search.len() == params.len());
                // Free variables display as declared; resolved ones as their instantiation.
                *self.reference_display.borrow_mut() = free
                    .as_ref()
                    .filter(|search| search.contains(&Type::Null))
                    .map(|_| params.clone());
                let returned = self.reference_return_type(
                    base,
                    name,
                    *site,
                    explicit,
                    free.as_deref().unwrap_or(&params),
                    &result,
                );
                *self.reference_display.borrow_mut() = None;
                match returned {
                    Ok(ty) => Some(ty),
                    Err(references::ReferenceError::Invalid(reason)) => return Ok(Some(reason)),
                    Err(_) => None,
                }
            }
            Some(Expr::ArrayConstructor(array, _, ..)) => {
                if let Some(reason) = self.array_constructor_mismatch(&params)? {
                    return Ok(Some(reason));
                }
                Some(array.clone())
            }
            _ => None,
        };
        if result != Type::Void
            && let Some(from) = from
        {
            return Ok(self
                .reference_return_reason(&from, &result)?
                .map(|why| format!("(compiler.misc.incompatible.ret.type.in.mref: {why})")));
        }
        let Some(Expr::Lambda(lambda)) = arg.expr else {
            return Ok(None);
        };
        if let Some(reason) = self.generic_lambda_reason(to, sam, &params, &result)? {
            *site = MismatchSite::GenericLambda {
                wrong_arity: params.len() != lambda.params.len(),
            };
            return Ok(Some(reason));
        }
        let explicit = lambda.params.is_empty() || !lambda.explicit_types.is_empty();
        // javac grounds a wildcard target by an explicit lambda's parameters before its body.
        // An uninferred variable appears as an unbounded wildcard.
        if explicit
            && lambda.params.len() != params.len()
            && matches!(to, Type::Parameterized(_, args)
                if args.iter().any(|arg| matches!(arg, Type::Extends(_) | Type::Super(_))))
        {
            *site = MismatchSite::Branch(lambda.offset);
            return Ok(Some("(compiler.misc.incompatible.arg.types.in.lambda)".into()));
        }
        if result == Type::Void && (explicit || lambda.params.len() == params.len()) {
            match &lambda.body {
                LambdaBody::Value(_) if lambda.statement_error.is_some() && !explicit => {
                    // javac's potential compatibility check for an implicit lambda.
                    *site = MismatchSite::Branch(lambda.statement_error.unwrap());
                    return Ok(Some(IMPLICIT_VOID_LAMBDA.into()));
                }
                LambdaBody::Value(value) if let Some(offset) = lambda.statement_error => {
                    *site = MismatchSite::Branch(offset);
                    let mut pool = Pool::default();
                    let mut probe = self.type_probe(&mut pool);
                    for (name, ty) in lambda.params.iter().zip(&params) {
                        probe.push_local(name, ty);
                    }
                    let why = probe
                        .poly_void_error(&value.expr)
                        .unwrap_or(VoidTargetError::Statement);
                    return Ok(Some(why.reason(true, true)));
                }
                LambdaBody::Block(body) => {
                    let mut returns = Vec::new();
                    specificity::return_expressions(body, &mut returns);
                    if let Some(first) = returns.first() {
                        let pos = if explicit {
                            first.functional_site()
                        } else {
                            None
                        };
                        *site = MismatchSite::Branch(pos.unwrap_or(lambda.offset));
                        return Ok(Some(VoidTargetError::Return.reason(explicit, true)));
                    }
                }
                _ => {}
            }
        }
        if !lambda.explicit_types.is_empty()
            && lambda.params.len() == params.len()
            && !types::same_types(&lambda.explicit_types, &params)
            && let Some((reason, deferred)) =
                generics::explicit_lambda_problem(self, to, &lambda.explicit_types)
        {
            *site = if deferred {
                MismatchSite::LambdaResult(lambda.offset)
            } else {
                MismatchSite::Branch(lambda.offset)
            };
            return Ok(Some(reason));
        }
        if lambda.params.len() != params.len()
            || (!lambda.explicit_types.is_empty()
                && !types::same_types(&lambda.explicit_types, &params))
        {
            // javac's ArgumentAttr checks an explicit lambda's returns before its arity.
            if explicit
                && result != Type::Void
                && let LambdaBody::Value(value) = &lambda.body
                && let Some(offset) = value.offset
            {
                let mut pool = Pool::default();
                let mut probe = self.type_probe(&mut pool);
                for (n, t) in lambda.params.iter().zip(&lambda.explicit_types) {
                    probe.declare(n, t)?;
                }
                // A void body against an inference variable fails only at incorporation.
                if let Ok(from) = probe.target_expr(&value.expr, &result)
                    && from != Type::Void
                    && let Some(why) = self.conversion_reason(&from, &result)?
                {
                    *site = MismatchSite::LambdaResult(offset);
                    return Ok(Some(format!(
                        "(compiler.misc.incompatible.ret.type.in.lambda: {why})"
                    )));
                }
            }
            *site = MismatchSite::Branch(lambda.offset);
            return Ok(Some(
                "(compiler.misc.incompatible.arg.types.in.lambda)".into(),
            ));
        }
        let why = match &lambda.body {
            LambdaBody::Value(value) if result != Type::Void => {
                let expr = &value.expr;
                let mut pool = Pool::default();
                let mut probe = self.type_probe(&mut pool);
                for (n, t) in lambda.params.iter().zip(&params) {
                    probe.declare(n, t)?;
                }
                if !specificity::all_results(expr, &mut |part| {
                    !matches!(
                        part,
                        Expr::Lambda(_) | Expr::MethodReference(..) | Expr::ArrayConstructor(..)
                    )
                }) && let Some(reason) = probe.functional_branch_mismatch(expr, &result)
                {
                    if let Some(offset) = value.offset {
                        *site = MismatchSite::LambdaResult(offset);
                    }
                    return Ok(Some(format!(
                        "(compiler.misc.incompatible.ret.type.in.lambda: {reason})"
                    )));
                }
                let Ok(from) = probe.target_expr(expr, &result) else {
                    return Ok(None);
                };
                if let Some(offset) = value.offset {
                    *site = MismatchSite::LambdaResult(offset);
                }
                self.conversion_reason(&from, &result)?
            }
            LambdaBody::Block(body) if result != Type::Void => {
                let shape = self.value_block_shape(lambda, body, &params, sam);
                if shape == Some(probes::ValueBlock::Compatible)
                    || (shape.is_some() && !self.deferred_lambda(lambda))
                {
                    let mut pool = Pool::default();
                    let mut errors = Vec::new();
                    let mut probe = self.type_probe(&mut pool);
                    probe.diagnostics = Some(&mut errors);
                    if arg.expr.is_some_and(infer::lambda_functional_result) {
                        probe.probing_types = false;
                    }
                    let _ = probe.lambda(lambda, to, false);
                    for error in errors {
                        let why = match error.kind {
                            BodyError::LambdaReturn(from, to, Some(pos))
                                if pos == lambda.offset =>
                            {
                                self.conversion_reason(&from, &to)?.map(|why| {
                                    format!(
                                        "(compiler.misc.incompatible.ret.type.in.lambda: {why})"
                                    )
                                })
                            }
                            BodyError::TargetMismatch { site, reason, .. }
                                if site == lambda.offset =>
                            {
                                Some(reason)
                            }
                            BodyError::MissingLambdaReturn(_, Some(pos))
                                if pos == lambda.offset =>
                            {
                                break;
                            }
                            _ => None,
                        };
                        if why.is_some() {
                            *site = MismatchSite::LambdaResult(lambda.offset);
                            return Ok(why);
                        }
                    }
                }
                match shape {
                    Some(probes::ValueBlock::BareReturn)
                        if lambda.params.is_empty() || !lambda.explicit_types.is_empty() =>
                    {
                        Some("(compiler.misc.missing.ret.val)".into())
                    }
                    Some(probes::ValueBlock::FallsThrough | probes::ValueBlock::BareReturn) => {
                        if !explicit {
                            let mut returns = Vec::new();
                            specificity::return_expressions(body, &mut returns);
                            if !returns.is_empty() {
                                arg.incompatible_block.set(Some(lambda.body_offset));
                            }
                        }
                        Some(format!(
                            "(compiler.misc.missing.ret.val: {})",
                            TypePrinter::new(self.classes).print(&result)
                        ))
                    }
                    _ => None,
                }
            }
            _ => None,
        };
        Ok(why.map(|w| format!("(compiler.misc.incompatible.ret.type.in.lambda: {w})")))
    }

    fn declared_generic_lambda_reason(
        &self,
        method: &Candidate,
        receiver: Option<&Type>,
        arity: usize,
        index: usize,
    ) -> Result<Option<String>> {
        let Some(mut params) = method.declared_parameters(self.classes, receiver)? else {
            return Ok(None);
        };
        if method.flags & VARARGS != 0 && expand_varargs(&mut params, arity).is_none() {
            return Ok(None);
        }
        let Some(formal) = params.get(index) else {
            return Ok(None);
        };
        let Ok((sam, inputs, result)) = self.functional_signature(formal) else {
            return Ok(None);
        };
        self.generic_lambda_reason(formal, sam, &inputs, &result)
    }

    fn uninferred_mismatch(
        &self,
        method: &Candidate,
        receiver: Option<&Type>,
        args: &[Argument],
    ) -> Option<infer::UninferredMismatch> {
        let args: Vec<_> = args
            .iter()
            .map(|arg| Some((arg.expr?, arg.ty.as_ref())))
            .collect::<Option<_>>()?;
        infer::uninferred_argument_mismatch(self, method, receiver, &args)
    }

    /// javac's `cant.apply.symbols` text when every candidate fails as `uninferred_mismatch`.
    fn plain_uninferred<'a>(
        &'a self,
        kind: &str,
        name: &str,
        arguments: &[Argument],
        candidates: &[(Declaration<'a>, infer::UninferredMismatch)],
    ) -> Option<String> {
        let classes = self.classes;
        let caller = Declaration(self.class, Some(self.lexical_method));
        let actual: Vec<&Type> = arguments
            .iter()
            .map(|arg| arg.ty.as_ref())
            .collect::<Option<_>>()?;
        let mut clauses = WhereClauses::default();
        clauses.simple_names = true;
        for ty in &actual {
            clauses.visit(classes, ty, caller);
        }
        let mut shown = Vec::with_capacity(candidates.len());
        for (index, (declared, failure)) in candidates.iter().enumerate() {
            clauses.formals(classes, *declared);
            let mut variables = Vec::with_capacity(failure.variables.len());
            for (i, variable) in failure.variables.iter().enumerate() {
                let (_, owner, method) =
                    failure.methods.iter().find(|(vars, ..)| vars.contains(&i))?;
                let owner = classes.get(owner).ok()?;
                let scope = Declaration(owner, Some(owner.methods.get(*method)?));
                clauses.variable(classes, variable, scope);
                variables.push((variable, scope));
            }
            let formal = clauses.plain_fresh(classes, &failure.formal, index, *declared);
            shown.push((variables, formal));
        }
        let print = |ty: &Type| clauses.plain_print(classes, ty, caller);
        let arguments = actual.iter().map(|ty| print(ty)).collect::<Vec<_>>();
        let kind = messages::kind(false, kind);
        let mut subdiagnostics = Vec::new();
        for ((declared, failure), (variables, formal)) in candidates.iter().zip(&shown) {
            let owner = TypePrinter::new(classes).simple().class_name(&declared.0.name);
            let symbol = clauses.plain_symbol(classes, *declared, name);
            let variables = variables
                .iter()
                .map(|(variable, scope)| {
                    clauses
                        .plain_name(variable, *scope)
                        .unwrap_or_else(|| variable.to_string())
                })
                .collect::<Vec<_>>()
                .join(",");
            let mismatch = if failure.varargs {
                "compiler.misc.infer.varargs.argument.mismatch"
            } else {
                "compiler.misc.infer.no.conforming.assignment.exists"
            };
            let types = msg!(
                "compiler.misc.inconvertible.types",
                arguments[failure.index],
                clauses.plain_print(classes, formal, *declared)
            );
            subdiagnostics.push(msg!(
                "compiler.misc.inapplicable.method",
                kind,
                owner,
                symbol,
                msg!(mismatch, variables, types)
            ));
        }
        let mut text = messages::multiline(
            "compiler.err.cant.apply.symbols",
            &[&kind, &name, &arguments.join(",")],
            &subdiagnostics,
        );
        text.push_str(&clauses.render_plain(classes));
        Some(text)
    }

    fn applicability_reason<'a>(
        &'a self,
        method: &Candidate,
        receiver: Option<&Type>,
        args: &[Argument],
        clauses: &mut WhereClauses<'a>,
        raw_constructor: bool,
        overloaded: bool,
        compact: bool,
        with_where: bool,
    ) -> Result<Option<Inapplicable>> {
        if !method.fixed_parameters
            && let Some(actual) = args.iter().map(|arg| arg.ty.clone()).collect::<Option<Vec<_>>>()
            && let Some(sources) = args.iter().map(|arg| arg.expr.cloned()).collect::<Option<Vec<_>>>()
            && let Some((index, variable)) =
                infer::nested_variable_failure(self, &sources, method.owner, receiver, method.method, &actual)
        {
            let lower = TypePrinter::new(self.classes).print(&actual[index]);
            return Ok(Some(Inapplicable::from(format!(
                "(compiler.misc.inferred.do.not.conform.to.lower.bounds: {variable}, {lower})"
            ))));
        }
        if let Some(reason) = &method.driver_inapplicable {
            return Ok(Some(Inapplicable::from(reason.clone())));
        }
        if let Some(failure) = &method.capture_mismatch {
            let mut p = TypePrinter::new(self.classes);
            let variables = p.print_types(&failure.variables);
            let detail = format!(
                "(compiler.misc.inconvertible.types: {}, {})",
                p.print(&failure.actual),
                p.print(&failure.formal)
            );
            return Ok(Some(Inapplicable {
                reason: format!(
                    "(compiler.misc.infer.no.conforming.assignment.exists: {variables}, {detail})"
                ),
                arity: false,
                deferred: false,
                mismatch: Some((MismatchSite::Argument(failure.index), detail)),
            }));
        }
        if let Some(reason) = args.iter().find_map(|arg| {
            arg.inference
                .as_ref()
                .map(|error| {
                    Inapplicable::deferred_argument(error.reason(self.classes, clauses), false)
                })
                .or_else(|| arg.nested_error.clone())
        }) {
            return Ok(Some(reason));
        }
        let class = method
            .owner
            .signature
            .as_deref()
            .filter(|_| raw_constructor);
        let member = method
            .binary_signature
            .as_deref()
            .filter(|_| !method.fixed_parameters);
        let variables = [class, member]
            .into_iter()
            .flatten()
            .filter_map(crate::signature::formals)
            .flat_map(|(vars, _)| vars.into_iter().map(|(name, _)| name))
            .collect::<Vec<_>>()
            .join(",");
        let vars = variables.as_str();
        let shown_vars = {
            let method = Declaration(method.owner, Some(method.method));
            let _scope = clauses.scope(self.classes, method);
            notes::within(method, || {
                crate::diagnostics::names::type_parameters(self.classes, vars)
            })
        };
        if let Some(index) = args.iter().position(|arg| arg.invalid_raw_target)
            && let Some(target) = method.functional_parameter(index)
        {
            let why = self.invalid_ground(target);
            let varargs = method.is_varargs_element(index, target);
            let mut failure = Inapplicable::deferred_argument(why.clone(), varargs);
            if !vars.is_empty() {
                let reason = format!(
                    "(compiler.misc.infer.{}: {shown_vars}, {why})",
                    if varargs {
                        "varargs.argument.mismatch"
                    } else {
                        "no.conforming.assignment.exists"
                    }
                );
                failure.mismatch = Some((MismatchSite::Parens, reason.clone()));
                failure.reason = reason;
            } else if !varargs {
                failure.mismatch = Some((MismatchSite::Argument(index), why));
            }
            return Ok(Some(failure));
        }
        let params = method.parameters_for(args.len(), method.flags & VARARGS != 0)?;
        let Some(params) = params.map(std::borrow::Cow::into_owned) else {
            return Ok(Some(Inapplicable {
                reason: if vars.is_empty() {
                    "(compiler.misc.arg.length.mismatch)".into()
                } else {
                    format!("(compiler.misc.infer.arg.length.mismatch: {shown_vars})")
                },
                // javac's `filterCandidates` removes only `arg.length.mismatch` with no arguments.
                arity: vars.is_empty(),
                deferred: false,
                mismatch: None,
            }));
        };
        if !vars.is_empty()
            && args.iter().any(|arg| match arg.expr {
                Some(Expr::Lambda(_)) => true,
                Some(Expr::MethodReference(base, name, _, _)) => {
                    !self.inexact_reference(base, name)
                }
                Some(branch @ (Expr::Conditional(..) | Expr::Switch(_))) => {
                    infer::functional_branch(branch)
                }
                _ => false,
            })
            && let Some((deferred, reason)) = infer::functional_bound_error(
                self,
                method,
                receiver,
                method.flags & VARARGS != 0,
                args.iter().map(|a| (a.expr, a.ty.as_ref())),
            )
        {
            return Ok(Some(Inapplicable {
                arity: false,
                deferred,
                mismatch: deferred.then(|| (MismatchSite::Parens, reason.clone())),
                reason,
            }));
        }
        if let Some(failure) = self.uninferred_mismatch(method, receiver, args) {
            let mut p = TypePrinter::new(self.classes);
            let detail = format!(
                "(compiler.misc.inconvertible.types: {}, {})",
                p.print(args[failure.index].ty.as_ref().unwrap()),
                p.print(&failure.formal)
            );
            let key = if failure.varargs {
                "varargs.argument.mismatch"
            } else {
                "no.conforming.assignment.exists"
            };
            return Ok(Some(Inapplicable {
                reason: format!(
                    "(compiler.misc.infer.{key}: {}, {detail})",
                    failure.variables.join(",")
                ),
                arity: false,
                deferred: false,
                mismatch: (!failure.varargs)
                    .then(|| (MismatchSite::Argument(failure.index), detail)),
            }));
        }
        let mut parameters: Vec<_> = args.iter().zip(params).enumerate().collect();
        parameters.sort_by_key(|(_, (arg, to))| match arg.expr {
            Some(expr)
                if matches!(to, Type::Variable(name, _) if vars.split(',').any(|var| *var == **name))
                    && infer::functional_result(expr) =>
            {
                true
            }
            Some(expr @ Expr::Lambda(lambda)) => {
                self.deferred_lambda(lambda)
                    || (!vars.is_empty() && infer::lambda_functional_result(expr))
            }
            Some(Expr::MethodReference(base, name, _, _)) => self.inexact_reference(base, name),
            Some(branch) if !vars.is_empty() => infer::has_branch_lambda(branch),
            _ => false,
        });
        for (i, (arg, mut to)) in parameters {
            // Arity is checked before the invocation target constrains the method variables.
            if let Some(Expr::MethodReference(base, name, _, _)) = arg.expr
                && !method.fixed_parameters
                && method.inferred_parameter(i)
                && self.reference_shape(base, name, &to) == references::ReferenceShape::WrongArity
            {
                if let Some(mut declared) = method.declared_parameters(self.classes, receiver)? {
                    if method.flags & VARARGS != 0 {
                        expand_varargs(&mut declared, args.len())
                            .ok_or("invalid varargs descriptor")?;
                    }
                    if let Some(param) = declared.into_iter().nth(i)
                        && self.functional_signature(&param).is_ok()
                    {
                        to = param;
                    }
                }
            }
            let previous_captures = clauses.captures().len();
            let named_captures = self
                .classes
                .simple_names()
                .map(|n| n.borrow().capture_count());
            let _captures = if let Some(ArgumentDisplay::Speculative(_)) = &arg.display
                && let Some(checked) = &arg.ty
            {
                clauses.visit(
                    self.classes,
                    checked,
                    Declaration(self.class, Some(self.lexical_method)),
                );
                crate::diagnostics::names::NameScope::enter(self.classes, |names| {
                    if with_where {
                        names.where_captures(clauses.captures());
                    } else {
                        names.extend_captures(clauses.captures());
                    }
                })
            } else {
                None
            };
            let free = matches!(arg.expr, Some(Expr::MethodReference(..))) && !vars.is_empty();
            let mismatch = if free {
                let names: Vec<&str> = vars.split(',').collect();
                let declared = self
                    .functional_signature(&to)
                    .ok()
                    .map(|(_, params, _)| params);
                // A stuck (inexact) reference sees its input variables resolved (JLS 18.5.2.2).
                let stuck = matches!(arg.expr, Some(Expr::MethodReference(base, name, ..))
                    if self.inexact_reference(base, name));
                let search = declared.as_ref().map(|params| {
                    params
                        .iter()
                        .map(|p| match p {
                            Type::Variable(name, bound) if names.contains(&&**name) => {
                                if stuck {
                                    (**bound).clone()
                                } else {
                                    Type::Null
                                }
                            }
                            _ => p.clone(),
                        })
                        .collect::<Vec<_>>()
                });
                *self.reference_search_free.borrow_mut() = search;
                let mismatch = self.argument_mismatch(i, arg, &to);
                *self.reference_search_free.borrow_mut() = None;
                mismatch?
            } else {
                self.argument_mismatch(i, arg, &to)?
            };
            if let Some((mut site, mut why)) = mismatch {
                if let MismatchSite::GenericLambda { wrong_arity } = site
                    && let Some(Expr::Lambda(lambda)) = arg.expr
                {
                    if overloaded && wrong_arity && self.deferred_lambda(lambda) {
                        site = MismatchSite::Branch(lambda.offset);
                        why = "(compiler.misc.incompatible.arg.types.in.lambda)".into();
                    } else {
                        if !vars.is_empty()
                            && let Some(reason) = self.declared_generic_lambda_reason(
                                method,
                                receiver,
                                args.len(),
                                i,
                            )?
                        {
                            why = reason;
                        }
                        if !self.deferred_lambda(lambda) {
                            site = MismatchSite::Call;
                        }
                    }
                }
                let (why, deferred) = match arg.expr {
                    Some(Expr::MethodReference(base, name, _, _))
                        if self.inexact_reference(base, name) =>
                    {
                        match self.reference_shape_error(base, name, &to) {
                            Some(structural) => (structural, false),
                            None => (why, true),
                        }
                    }
                    Some(Expr::Lambda(lambda))
                        if matches!(
                            site,
                            MismatchSite::LambdaResult(_) | MismatchSite::GenericLambda { .. }
                        ) && self.deferred_lambda(lambda) =>
                    {
                        (why, true)
                    }
                    // javac checks an explicit lambda's inferred ground type against the
                    // wildcard target only in the check phase.
                    Some(Expr::Lambda(lambda))
                        if !lambda.explicit_types.is_empty()
                            && matches!(site, MismatchSite::LambdaResult(at) if at == lambda.offset)
                            && why.starts_with("(compiler.misc.inconvertible.types:") =>
                    {
                        (why, true)
                    }
                    // A conditional that is not pertinent to applicability fails in javac's
                    // check phase, which reports at the call's parenthesis.
                    Some(expr @ Expr::Conditional(..))
                        if matches!(
                            site,
                            MismatchSite::Branch(_) | MismatchSite::LambdaResult(_)
                        ) && !super::super::infer::pertinent_result(self, expr) =>
                    {
                        (why, true)
                    }
                    _ => (why, false),
                };
                // A function expression without a type is not pertinent to applicability.
                if !vars.is_empty()
                    && let Some(types) = args
                        .iter()
                        .map(|a| match (&a.ty, a.expr) {
                            (Some(ty), expr) => Some((ty, expr)),
                            (None, Some(e @ (Expr::Lambda(_) | Expr::MethodReference(..)))) => {
                                Some((&Type::Null, Some(e)))
                            }
                            _ => None,
                        })
                        .collect::<Option<Vec<_>>>()
                    && let Some(infer::ApplicabilityError::Reason(reason)) = {
                        // The bounds name their own captures, not the speculative argument's.
                        let _scope =
                            crate::diagnostics::names::NameScope::enter(self.classes, |names| {
                                if let Some(count) = named_captures {
                                    names.truncate_captures(count);
                                }
                            });
                        infer::applicability_error(
                            self,
                            method.owner,
                            receiver,
                            method,
                            &types,
                            if raw_constructor {
                                infer::InferenceSite::ConstructorReference(&shown_vars)
                            } else {
                                infer::InferenceSite::Method(&shown_vars)
                            },
                        )
                    }
                {
                    return Ok(Some(Inapplicable::from(reason)));
                }
                // javac's inference accepts an argument whose mismatch is only with the free
                // variables; a later functional argument fails instead.
                if !vars.is_empty()
                    && !deferred
                    && !matches!(
                        arg.expr,
                        Some(
                            Expr::Lambda(_)
                                | Expr::MethodReference(..)
                                | Expr::Conditional(..)
                                | Expr::Switch(_)
                        )
                    )
                    && args[i + 1..].iter().any(|a| {
                        matches!(a.expr, Some(Expr::Lambda(_) | Expr::MethodReference(..)))
                    })
                    && vars.split(',').any(|v| {
                        why.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$'))
                            .any(|word| word == v)
                    })
                {
                    continue;
                }
                if args.len() == 1
                    && let (Type::Variable(n, _), Some(from)) = (&to, &arg.ty)
                    && let Some((_, bound)) = method
                        .binary_signature
                        .as_deref()
                        .and_then(crate::signature::declaration_parameters)
                        .into_iter()
                        .flatten()
                        .find(|(v, _)| **v == **n)
                    && let Type::Variable(_, bound) = bound
                    && let Type::Object(upper) = bound.resolved().as_ref()
                {
                    let lower = types::wrapper(from)
                        .map(|(n, _)| Type::Object(n.into()))
                        .unwrap_or_else(|| from.clone());
                    if !types::assignable(self.classes, &lower, &Type::Object(upper.clone()))? {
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
                // javac's `inferArgMismatchTemplate` requires the reason to be free of inference
                // variables.
                let mentions_variable = vars.split(',').any(|v| {
                    why.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$'))
                        .any(|word| word == v)
                });
                let mismatch = if !varargs
                    && (!deferred || matches!(arg.expr, Some(Expr::Lambda(_))))
                    && (vars.is_empty() || !mentions_variable)
                {
                    let short = if compact && matches!(site, MismatchSite::Argument(_)) {
                        self.compact_argument_reason(i, arg, &to, method, why.clone(), with_where)?
                    } else {
                        why.clone()
                    };
                    Some((site, short))
                } else {
                    None
                };
                let reason = if vars.is_empty() {
                    format!("(compiler.misc.{key}: {why})")
                } else {
                    let mut shown_vars = shown_vars.clone();
                    for earlier in &args[..i] {
                        if let Some(expr) = earlier.expr {
                            for name in self.propagated_reference_variables(expr) {
                                shown_vars.push(',');
                                shown_vars.push_str(&name);
                            }
                        }
                    }
                    format!("(compiler.misc.infer.{key}: {shown_vars}, {why})")
                };
                let mismatch = if deferred
                    && !vars.is_empty()
                    && (matches!(arg.expr, Some(Expr::MethodReference(..)))
                        || matches!(site, MismatchSite::GenericLambda { .. }))
                {
                    Some((MismatchSite::Parens, reason.clone()))
                } else {
                    mismatch
                };
                return Ok(Some(Inapplicable {
                    reason,
                    arity: false,
                    deferred,
                    mismatch,
                }));
            }
            clauses.truncate_captures(previous_captures);
        }
        Ok(None)
    }
}

impl<'a> Context<'a, '_> {
    pub(in crate::compile) fn resource_close_error(
        &self,
        ty: &Type,
        site: usize,
    ) -> Result<Option<resources::CloseError>> {
        let owner = self.object(ty.clone())?;
        let mut methods = self.lookup_candidates(owner, Some(ty), "close", None)?;
        if methods.iter().any(|m| m.params.is_empty()) {
            return Ok(None);
        }
        let varargs = methods
            .iter()
            .filter(|m| m.flags & VARARGS != 0 && m.params.len() == 1)
            .count();
        if varargs == 1 {
            return Ok(None);
        }
        let mut thrown = vec![];
        let (raw, plain) = if varargs > 1 {
            let mut pool = Pool::default();
            let mut errors = vec![];
            let mut probe = self.type_probe(&mut pool);
            probe.probing_types = false;
            probe.diagnostics = Some(&mut errors);
            probe.thrown = Some(vec![]);
            let call = probe.select(
                owner,
                ReceiverType::Explicit(Some(ty)),
                &mut methods,
                &[],
                CallContext::ResourceClose,
                Some(site),
                ArgumentCheck::Invocation {
                    originals: None,
                    unchecked: false,
                    explicit: None,
                },
            )?;
            if let Some(call) = call {
                call.emit_arguments(&mut probe, None, None)?;
            }
            thrown = probe.thrown.take().unwrap();
            let Some(error) = errors.first() else {
                return Ok(None);
            };
            (
                error.raw_message(self.classes),
                "reference to close is ambiguous".into(),
            )
        } else if !methods.is_empty()
            && let Some(error) = self.inapplicable_message(
                owner,
                ReceiverType::Explicit(Some(ty)),
                RejectedCandidates::Overloads(&methods),
                &[],
                self.classes.compact_method_diagnostics,
                None,
                true,
            )?
        {
            (
                format!("compiler.err.{}", error.text),
                error
                    .plain
                    .unwrap_or_else(|| {
                        let method = messages::kind(false, "method");
                        msg!("compiler.err.cant.apply.symbols", method, "close", "")
                    }),
            )
        } else {
            self.unresolved_call_messages(
                owner,
                Some(ty.member_lookup_bound()),
                None,
                "close",
                &[],
                &[],
            )
        };
        Ok(Some(resources::CloseError { raw, plain, thrown }))
    }

    pub(in crate::compile) fn missing_call(
        &mut self,
        (owner, ty): (&'a Class, Option<&Type>),
        receiver: Option<&Expr>,
        name: &str,
        args: &[Expr],
        types: Option<&InvocationTypes>,
        site: CallSite,
    ) -> Result<bool> {
        let intersection = ty.and_then(Type::intersection_bounds).is_some();
        let parents = self.classes.superclasses(&owner.name)?;
        let interfaces = hierarchy::method_interfaces(owner, &parents, self.classes)?;
        if self.probing_types
            || std::iter::once(owner)
                .chain(parents.iter().copied())
                .chain(interfaces)
                .any(|c| {
                    c.methods.iter().any(|m| {
                        m.name == name
                            && lookup_method(c, m)
                            && hierarchy::method_in_scope(m, c, owner, &parents)
                            && (!intersection || hierarchy::inheritable_method(m, c))
                    })
                })
        {
            return Ok(false);
        }
        let before = self.classes.warnings.borrow().len();
        let Some(actual) = self.probe_arguments(args, None, site.selector, self.pool.emitting, true) else {
            return Ok(self.diagnose_argument_expressions(args, false));
        };
        self.diagnose_syntactic_arguments(args);
        if matches!(ty, Some(Type::Variable(name, bound))
                if bound.incomplete() || types::erroneous_class_formal(self.classes, name, bound))
            || args.iter().any(|arg| self.erroneous_argument(arg))
            // javac looks up `super` members of an anonymous class in its erroneous supertype.
            || !matches!(receiver, Some(Expr::Super(..)))
                && ty.is_some_and(|t| {
                    self.classes
                        .erroneous_type(t.member_lookup_bound())
                        .unwrap_or(false)
                })
        {
            return Ok(true);
        }
        let ty = match ty {
            Some(ty) => types::printed_receiver(ty).into_owned(),
            None if receiver.is_some() => Type::Object(owner.name.clone().into()),
            None => types::instance_type(self.classes, self.class)?,
        };
        let (location_type, variable) = match receiver {
            Some(Expr::This(_) | Expr::Super(..) | Expr::EnclosingThis(..)) => (None, None),
            Some(
                expr @ (Expr::Name(var, _) | Expr::Field(_, var, _) | Expr::ScopedName(var, ..)),
            ) if self.class_qualifier(expr)?.is_none() => (
                Some(self.declared_variable_type(expr).unwrap_or(&ty)),
                Some(var),
            ),
            // An anonymous class has an empty name, which javac omits as a location.
            _ if intersection || owner.anonymous.is_some() => (None, None),
            _ => (Some(ty.member_lookup_bound()), None),
        };
        let explicit = types.map_or(&[][..], |t| &t.args);
        let (message, text) = self.unresolved_call_messages(
            owner,
            location_type,
            variable.map(String::as_str),
            name,
            explicit,
            &actual,
        );
        // Standalone argument warnings precede lookup of the method.
        let warned = self.classes.warnings.borrow().len() > before
            && !args.iter().any(deferred_argument);
        if self.diagnostics.is_some() {
            let error = if warned {
                BodyError::InvocationAfterArguments(message, site.end)
            } else {
                BodyError::Invocation(message)
            };
            self.case_error(site.selector, error)?;
        } else {
            self.classes.plain_attr.borrow_mut().push((
                if warned { site.end } else { site.selector },
                Some(site.selector),
                crate::diagnostics::keys::Message::from(text).with_raw(&message),
            ));
        }
        for arg in args {
            if let Expr::Lambda(lambda) = arg {
                self.recover_lambda_body(lambda, &[]);
            } else if matches!(arg, Expr::Conditional(..)) && self.evidence(arg).is_none() {
                self.diagnose_argument_expressions(std::slice::from_ref(arg), false);
            }
        }
        Ok(true)
    }

    fn unresolved_call_messages(
        &self,
        owner: &Class,
        location_type: Option<&Type>,
        variable: Option<&str>,
        name: &str,
        explicit: &[Type],
        actual: &[Argument],
    ) -> (String, String) {
        let _names = crate::diagnostics::names::NameScope::enter(self.classes, |names| {
            for ty in explicit
                .iter()
                .chain(actual.iter().filter_map(|a| a.ty.as_ref()))
                .chain(location_type)
            {
                names.add(self.classes, ty);
            }
        });
        let mut printer = TypePrinter::new(self.classes);
        let params = printer.print_types(explicit);
        let actual_types = argument_types(&mut printer, actual);
        let location = location_type.map(|ty| {
            let printed = printer.print(ty);
            match variable {
                Some(var) => {
                    format!("(compiler.misc.location.1: kindname.variable, {var}, {printed})")
                }
                None => format!(
                    "(compiler.misc.location: kindname.{}, {printed}, null)",
                    owner.location_kind()
                ),
            }
        });
        let suffix = if params.is_empty() { "" } else { ".params" };
        let key = if location.is_some() {
            "cant.resolve.location.args"
        } else {
            "cant.resolve.args"
        };
        let mut message = format!(
            "compiler.err.{key}{suffix}: kindname.method, {name}, {params}, {actual_types}"
        );
        if let Some(location) = location {
            message.push_str(", ");
            message.push_str(&location);
        }
        let mut printer = TypePrinter::new(self.classes).plain();
        let params = printer.print_types(explicit);
        let args = argument_types(&mut printer, actual);
        let location = location_type.map(|ty| {
            let ty = printer.print(ty);
            match variable {
                Some(var) => {
                    let kind = messages::kind(false, "variable");
                    msg!("compiler.misc.location.1", kind, var, ty)
                }
                None => {
                    let kind = messages::kind(false, owner.location_kind());
                    msg!("compiler.misc.location", kind, ty)
                }
            }
        });
        let text = msg!(
            &format!("compiler.err.{key}{suffix}"),
            messages::kind(false, "method"),
            name,
            params,
            args,
            location.unwrap_or_default()
        );
        (message, text)
    }

    pub(in crate::compile) fn check_erased_anonymous_arguments(
        &mut self,
        candidate: &Candidate<'a>,
        params: &[Type],
        args: &InvocationArgs,
        super_site: Option<usize>,
        enclosing: Option<&Type>,
        expand: bool,
    ) -> Result<bool> {
        let erased = candidate
            .parameters_for(args.values.len(), expand)?
            .ok_or("invalid anonymous constructor arity")?;
        let mut actual = Vec::with_capacity(args.values.len());
        let mut mismatch = None;
        for (i, (arg, param)) in args.values.iter().zip(params).enumerate() {
            let target = self.type_probe(&mut Pool::default()).expr(arg).ok();
            actual.push(target.unwrap_or_else(|| {
                match arg {
                    Expr::Lambda(_) | Expr::MethodReference(..) | Expr::ArrayConstructor(..) => {
                        self.ground_target(param)
                            .map(std::borrow::Cow::into_owned)
                            .unwrap_or_else(|ground| ground)
                    }
                    _ => param.clone(),
                }
            }));
            if mismatch.is_none()
                && let Some(why) = self.erased_callback_mismatch(arg, param, &erased[i])?
            {
                mismatch = Some((i, why));
            }
        }
        if self.pool.emitting {
            candidate.warn_unchecked_arguments(
                self,
                &actual,
                args.offset,
                args.end,
                &args.positions,
                |i| {
                    params
                        .get(i)
                        .map(|p| (p, expand && i + 1 >= candidate.params.len()))
                },
            );
            if expand && let Some(element) = params.last() {
                candidate.warn_varargs_array(self, args.offset, args.end, element);
            }
            if let Some(site) = super_site {
                candidate.report_raw_call(self.classes, site);
            }
        }
        let Some((i, why)) = mismatch else {
            return Ok(true);
        };
        let (site, message) = if self.classes.compact_method_diagnostics {
            self.classes.compressed_diagnostics.set(true);
            (
                args.positions[i],
                format!("compiler.err.prob.found.req: {why}"),
            )
        } else {
            let actual = self
                .diagnostic_arguments(&args.values, Some(&actual), args.offset)
                .map(|a| argument_types(&mut TypePrinter::new(self.classes), &a))
                .unwrap_or_default();
            let enclosing = enclosing
                .map(|t| format!("{},", TypePrinter::new(self.classes).print(t)))
                .unwrap_or_default();
            let owner =
                TypePrinter::new(self.classes).print(&Type::Object(candidate.owner.name.clone().into()));
            let formals = print_types(self.classes, &candidate.params);
            let key = if expand && i + 1 >= candidate.params.len() {
                "varargs.argument.mismatch"
            } else {
                "no.conforming.assignment.exists"
            };
            (
                args.offset,
                format!(
                    "compiler.err.cant.apply.symbol: kindname.constructor, , {enclosing}{formals}, {enclosing}{actual}, kindname.class, compiler.misc.anonymous.class: {owner}, (compiler.misc.{key}: {why})"
                ),
            )
        };
        self.case_error(
            site,
            BodyError::AnonymousConstructor {
                message,
                after_super: super_site.unwrap_or(args.end) + 1,
            },
        )?;
        Ok(false)
    }

    /// Whether the super call in the constructor of the anonymous class `self` accepts the declared
    /// type variables of the superclass constructor (see `generics::foreign_type_variables`).
    pub(in crate::compile) fn check_anonymous_super_variables(
        &mut self,
        parent: &'a Class,
        receiver: &Type,
        variables: &[Type],
        params: &[Type],
        site: usize,
    ) -> Result<()> {
        let mut inputs = vec![];
        for (i, ty) in params.iter().enumerate() {
            let name = format!("<super-parameter-{i}>");
            self.declare(&name, ty)?;
            inputs.push(Expr::Name(name, None));
        }
        let candidates =
            self.lookup_class_methods_from(Some(self.class), parent, Some(receiver), "<init>", None)?;
        for candidate in &candidates {
            let mut applied = candidate.clone();
            if generics::explicit_arguments(self.classes, Some(receiver), &mut applied, variables).is_err() {
                continue;
            }
            for expand in [false, true] {
                if let Some(formals) = applied.parameters_for(params.len(), expand)?
                    && self.compatible(params, &formals, true)?
                {
                    return Ok(());
                }
            }
        }
        let known = ArgumentErrors::default();
        self.report_inapplicable(
            parent,
            ReceiverType::Explicit(Some(receiver)),
            RejectedCandidates::Explicit(&candidates, variables),
            &inputs,
            Some((params, &known)),
            Some(site),
        )?;
        Ok(())
    }

    /// Checks the arguments against the constructor of an anonymous class whose parameters name
    /// type variables that inference cannot choose (see `generics::foreign_type_variables`).
    pub(in crate::compile) fn check_anonymous_arguments(
        &mut self,
        method: &Candidate<'a>,
        receiver: &Type,
        params: Vec<Type>,
        args: &InvocationArgs,
        enclosing: Option<&Type>,
        site: usize,
    ) -> Result<()> {
        let mut constructor = method.clone();
        constructor.params = params;
        let mut mismatch = None;
        for expand in [false, true] {
            let Some(formals) = constructor.parameters_for(args.values.len(), expand)? else {
                continue;
            };
            let rejected = args
                .values
                .iter()
                .zip(formals.iter())
                .position(|(arg, param)| !self.accepts_target(arg, param));
            let Some(i) = rejected else { return Ok(()) };
            mismatch = Some((i, formals[i].clone(), expand));
        }
        let Some((i, param, expand)) = mismatch else { return Ok(()) };
        let Some(arguments) = self.diagnostic_arguments(&args.values, None, args.offset) else {
            return Ok(());
        };
        let why = match self.argument_mismatch(i, &arguments[i], &param)? {
            Some((_, why)) => why,
            None => format!(
                "(compiler.misc.inconvertible.types: {}, {})",
                argument_types(&mut TypePrinter::new(self.classes), &arguments[i..=i]),
                TypePrinter::new(self.classes).print(&param)
            ),
        };
        let (offset, message) = if self.classes.compact_method_diagnostics && !expand {
            self.classes.compressed_diagnostics.set(true);
            (args.positions[i], format!("compiler.err.prob.found.req: {why}"))
        } else {
            let mut printer = TypePrinter::new(self.classes);
            let actual = argument_types(&mut printer, &arguments);
            let enclosing = enclosing.map(|t| format!("{},", printer.print(t))).unwrap_or_default();
            let formals = printer.print_types(&constructor.params);
            let class = printer.print(receiver);
            let formal_variables = method.binary_signature.as_deref().and_then(crate::signature::formals);
            let names = formal_variables
                .map(|(f, _)| f.iter().map(|(name, _)| *name).collect::<Vec<_>>().join(","))
                .unwrap_or_default();
            let reason = match (args.constructor_types.is_some(), expand) {
                (true, true) => "varargs.argument.mismatch: ".to_owned(),
                (true, false) => "no.conforming.assignment.exists: ".to_owned(),
                (false, true) => format!("infer.varargs.argument.mismatch: {names}, "),
                (false, false) => format!("infer.no.conforming.assignment.exists: {names}, "),
            };
            // Inference reports the bounds of a nested call's variables as its own.
            let reason = if args.constructor_types.is_none() && why.starts_with("(compiler.misc.incompatible.bounds:") {
                why
            } else {
                format!("(compiler.misc.{reason}{why})")
            };
            (
                args.offset,
                format!(
                    "compiler.err.cant.apply.symbol: kindname.constructor, , {enclosing}{formals}, {enclosing}{actual}, kindname.class, compiler.misc.anonymous.class: {class}, {reason}"
                ),
            )
        };
        self.case_error(offset, BodyError::AnonymousConstructor { message, after_super: site + 1 })
    }

    /// The constructor that javac adds to an anonymous class passes its parameters on, captured. A
    /// type that names an uncaptured wildcard of the qualifier can then be no subtype of itself.
    pub(in crate::compile) fn check_passed_parameters(
        &mut self,
        parent: &Class,
        method: &Method,
        ty: &Type,
        site: usize,
    ) -> Result<()> {
        let wildcard = |t: &Type| matches!(t, Type::Wildcard | Type::Extends(_) | Type::Super(_));
        let Type::Member(outer, _) = ty else {
            return Ok(());
        };
        if !outer.direct_arguments().iter().any(wildcard) {
            return Ok(());
        }
        let vars = types::bindings(self.classes, parent, ty)?;
        let instantiated = |method: &Method| -> Vec<Type> {
            let bind = |name: &str, _: &Type| vars.get(name).cloned();
            let params = method.params.iter();
            params
                .map(|(_, ty)| types::collapse_wildcards(&crate::syntax::map_variables(ty, &bind)))
                .collect()
        };
        let params = instantiated(method);
        let Some(i) = params.iter().position(|ty| !passes_itself(ty)) else {
            return Ok(());
        };
        let actual: Vec<_> = params
            .iter()
            .enumerate()
            .map(|(n, ty)| types::capture_at(self.classes, ty.clone(), CaptureSite::part(method, n)))
            .collect();
        // The added constructor can call another overload.
        for other in parent.methods.iter().filter(|m| m.name == "<init>" && !std::ptr::eq(*m, method)) {
            let formals = instantiated(other);
            if formals.len() == actual.len() {
                let mut applies = true;
                for (from, to) in actual.iter().zip(&formals) {
                    applies &= passes_itself(to) && types::assignable(self.classes, from, to)?;
                }
                if applies {
                    return Ok(());
                }
            }
        }
        let mut printer = TypePrinter::new(self.classes);
        let (key, required) = match &params[i] {
            Type::Array(element, _) if method.flags & VARARGS != 0 && i + 1 == params.len() => {
                ("varargs.argument.mismatch", &**element)
            }
            ty => ("no.conforming.assignment.exists", ty),
        };
        let why = format!(
            "(compiler.misc.inconvertible.types: {}, {})",
            printer.print(&actual[i]),
            printer.print(required)
        );
        let message = if self.classes.compact_method_diagnostics && key.starts_with("no.") {
            self.classes.compressed_diagnostics.set(true);
            format!("compiler.err.prob.found.req: {why}")
        } else {
            let name = parent.name.rsplit(['/', '$']).next().unwrap_or_default();
            format!(
                "compiler.err.cant.apply.symbol: kindname.constructor, {name}, {}, {}, kindname.class, {}, (compiler.misc.{key}: {why})",
                print_types(self.classes, &params),
                print_types(self.classes, &actual),
                TypePrinter::new(self.classes).print(&types::instance_type(self.classes, parent)?),
            )
        };
        self.case_error(
            site,
            BodyError::AnonymousConstructor {
                message,
                after_super: site + 1,
            },
        )
    }

    /// javac checks the callbacks of an unchecked anonymous diamond against the erased parameters,
    /// but generates them for the types of the first inference.
    pub(in crate::compile) fn keep_callback_targets(
        candidate: &mut Candidate<'a>,
        params: &[Type],
        args: &[Expr],
        expand: bool,
    ) {
        for (i, (arg, param)) in args.iter().zip(params).enumerate() {
            let mut callback = false;
            specificity::all_results(arg, &mut |part| {
                callback |= matches!(
                    part,
                    Expr::Lambda(_) | Expr::MethodReference(..) | Expr::ArrayConstructor(..)
                );
                true
            });
            if !callback {
                continue;
            }
            let last = candidate.params.len() - 1;
            if expand && i >= last {
                candidate.params[last] = param.clone().array_of(1);
            } else {
                candidate.params[i] = param.clone();
            }
        }
    }

    fn erased_callback_mismatch(
        &self,
        expr: &Expr,
        original: &Type,
        erased: &Type,
    ) -> Result<Option<String>> {
        match expr {
            Expr::Conditional(_, yes, no, _) => {
                for part in [yes, no] {
                    if let Some(why) = self.erased_callback_mismatch(part, original, erased)? {
                        return Ok(Some(format!(
                            "(compiler.misc.incompatible.type.in.conditional: {why})"
                        )));
                    }
                }
                Ok(None)
            }
            Expr::Switch(switch) => {
                for part in specificity::switch_results(switch) {
                    if let Some(why) = self.erased_callback_mismatch(part, original, erased)? {
                        return Ok(Some(format!(
                            "(compiler.misc.incompatible.type.in.switch.expression: {why})"
                        )));
                    }
                }
                Ok(None)
            }
            Expr::Lambda(lambda) => {
                if !lambda.params.is_empty()
                    && self.functional_signature(original)?.1
                        != self.functional_signature(erased)?.1
                {
                    return Ok(Some(
                        "(compiler.misc.incompatible.arg.types.in.lambda)".into(),
                    ));
                }
                self.plain_argument_mismatch(
                    &Argument {
                        expr: Some(expr),
                        ty: None,
                        ..Default::default()
                    },
                    erased,
                    &mut MismatchSite::Call,
                )
            }
            Expr::MethodReference(..) | Expr::ArrayConstructor(..) => self.plain_argument_mismatch(
                &Argument {
                    expr: Some(expr),
                    ty: None,
                    ..Default::default()
                },
                erased,
                &mut MismatchSite::Call,
            ),
            _ => Ok(None),
        }
    }

    pub(super) fn report_inferred_argument_error(
        &mut self,
        method: &Candidate<'a>,
        receiver: Option<&Type>,
        args: &[Expr],
        context: CallContext,
        first: usize,
    ) -> Result<bool> {
        if let Some(errors) = self.diagnostics.as_deref()
            && errors[first..].iter().all(|error| {
                args.iter().any(|arg| {
                    matches!(arg, Expr::Lambda(lambda) if self.deferred_lambda(lambda)
                    && (lambda.offset..=lambda.body_end).contains(&error.offset))
                })
            })
            && let CallContext::Target(target) = context
            && let Some(site) = self.call_parens.last().copied().flatten()
        {
            if method.forced_target_error {
                return Ok(false);
            }
            let Some(reason) = infer::inferred_argument_error(self, method, receiver, args, target)
            else {
                return Ok(false);
            };
            self.diagnostics.as_deref_mut().unwrap().truncate(first);
            self.case_error(site, BodyError::InferredArgument(Box::new(reason)))?;
            return Ok(true);
        }
        Ok(false)
    }

    /// Why no instance of the result of the call `arg` conforms to its fixed parameter of `method`.
    pub(super) fn unfit_result(&self, receiver: ReceiverType, arg: &Expr, method: &Candidate<'_>) -> Option<&str> {
        let Expr::Call(_, _, _, None, Some(site)) = arg else { return None };
        let inferred = method.generic() && !method.fixed_parameters || matches!(receiver, ReceiverType::Diamond(_));
        if inferred || !self.forced_target_errors.contains(&site.arguments) {
            return None;
        }
        let (reason, _) = self.target_errors.get(&site.arguments)?;
        reason.starts_with("(compiler.misc.infer.no.conforming.instance.exists:").then_some(&**reason)
    }

    pub(super) fn report_poly_applicability(
        &mut self,
        owner: &'a Class,
        receiver: ReceiverType,
        method: &Candidate<'a>,
        args: &[Expr],
        index: usize,
        position: usize,
        diagnostic: std::ops::RangeInclusive<usize>,
    ) -> Result<()> {
        let fixed = || {
            let Expr::Call(_, _, _, None, Some(site)) = &args[index] else { return None };
            self.target_errors.get(&site.arguments).map(|(reason, _)| &**reason).filter(|reason| {
                self.forced_target_errors.contains(&site.arguments)
                    && reason.starts_with("(compiler.misc.inferred.do.not.conform.to.eq.bounds:")
            }).or_else(|| self.unfit_result(receiver, &args[index], method)).map(String::from)
        };
        let Some(reason) =
            infer::nested_applicability_failure(self, method, receiver.ty(), &args[index], index).or_else(fixed)
        else {
            return Ok(());
        };
        let Some(mut arguments) = self.diagnostic_arguments(args, None, position) else {
            return Ok(());
        };
        let mut position = position;
        let mut reason = reason;
        if let Expr::Call(_, _, inner, None, Some(site)) = &args[index]
            && inner.iter().any(|a| matches!(a, Expr::Call(..) | Expr::Conditional(..) | Expr::Switch(_)))
            && self.forced_target_errors.contains(&site.arguments)
            && let Some((original, _)) = self.target_errors.get(&site.arguments)
            && original.starts_with("(compiler.misc.inferred.do.not.conform.to.upper.bounds:")
        {
            position = self.call_parens.last().copied().flatten().unwrap_or(position);
            reason = original.clone();
            arguments[index].display = Some(ArgumentDisplay::Standalone(Type::Object("java/lang/Object".into())));
        }
        arguments[index].nested_error = Some(if method.generic() && !method.fixed_parameters {
            Inapplicable::from(reason)
        } else {
            Inapplicable {
                reason: format!("(compiler.misc.no.conforming.assignment.exists: {reason})"),
                deferred: false,
                arity: false,
                mismatch: Some((MismatchSite::Call, reason)),
            }
        });
        let Some(message) = self.inapplicable_message(
            owner,
            receiver,
            RejectedCandidates::Selected(method),
            &arguments,
            false,
            None,
            true,
        )?
        else {
            return Ok(());
        };
        let mut error = BodyDiagnostic {
            offset: position,
            kind: BodyError::Invocation(format!("compiler.err.{}", message.text)),
        };
        self.compact_error(args, Some(index), &mut error);
        let diagnostics = &mut self.diagnostics.as_deref_mut().unwrap()[diagnostic];
        diagnostics.rotate_right(1);
        diagnostics[0] = error;
        Ok(())
    }

    /// javac reports a non-generic call whose lambda argument returns a failed partially
    /// inferred call as inapplicable, after the inner failure.
    pub(super) fn report_returned_failure(
        &mut self,
        owner: &'a Class,
        receiver: ReceiverType,
        method: &Candidate<'a>,
        args: &[Expr],
        index: usize,
        reason: &str,
        position: usize,
    ) -> Result<()> {
        let Some(mut arguments) = self.diagnostic_arguments(args, None, position) else {
            return Ok(());
        };
        arguments[index].nested_error = Some(Inapplicable {
            reason: format!(
                "(compiler.misc.no.conforming.assignment.exists: (compiler.misc.incompatible.ret.type.in.lambda: {reason}))"
            ),
            deferred: false,
            arity: false,
            mismatch: None,
        });
        let Some(message) = self.inapplicable_message(
            owner,
            receiver,
            RejectedCandidates::Selected(method),
            &arguments,
            self.classes.compact_method_diagnostics,
            None,
            true,
        )?
        else {
            return Ok(());
        };
        self.rejected_call(args, Some(index), position, format!("compiler.err.{}", message.text))
    }

    pub(super) fn report_lifted_failure(
        &mut self,
        owner: &'a Class,
        receiver: ReceiverType,
        method: &Candidate<'a>,
        args: &[Expr],
        index: usize,
        reason: String,
        position: usize,
    ) -> Result<()> {
        let Some(mut arguments) = self.diagnostic_arguments(args, None, position) else {
            return Ok(());
        };
        arguments[index].nested_error = Some(Inapplicable::from(reason));
        let Some(message) = self.inapplicable_message(
            owner,
            receiver,
            RejectedCandidates::Selected(method),
            &arguments,
            self.classes.compact_method_diagnostics,
            None,
            true,
        )?
        else {
            return Ok(());
        };
        self.rejected_call(args, Some(index), position, format!("compiler.err.{}", message.text))
    }

    pub(super) fn report_missing_functional_target(
        &mut self,
        method: &Candidate<'_>,
        target: &Type,
        arg: &Expr,
        at: usize,
    ) -> Result<bool> {
        let Expr::Lambda(lambda) = arg else {
            if !matches!(arg, Expr::MethodReference(..) | Expr::ArrayConstructor(..)) {
                return Ok(false);
            }
            if self.classes.compiler_level < 25 {
                self.report_reference_argument_errors(arg);
            }
            return Ok(true);
        };
        // The missing declaration prevents descriptor checks on a deferred
        // lambda. A lambda with explicit inputs is checked at applicability.
        if lambda.params.is_empty() || !lambda.explicit_types.is_empty() {
            let name = if self.classes.compiler_level < 25 && matches!(target, Type::Parameterized(..)) {
                "<any>"
            } else {
                let Some(name) = target.declared_name() else { return Ok(false); };
                name
            };
            let simple = name.rsplit('/').next().unwrap();
            if self.diagnostics.is_some() {
                let Some(arg) = self.argument_display_position(at)(lambda.offset) else { return Ok(false); };
                let symbol = name.replace('/', ".");
                let reason = Inapplicable::deferred_argument(
                    format!("(compiler.misc.not.a.functional.intf: {symbol})"), false,
                );
                let owner = method.symbol_owner();
                let ty = TypePrinter::new(self.classes).print(&types::instance_type(self.classes, owner)?);
                let kind = owner.diagnostic_kind();
                let message = format!(
                    "compiler.err.cant.apply.symbol: kindname.method, {}, {simple}, {arg}, kindname.{kind}, {ty}, {}",
                    method.name, reason.reason,
                );
                self.case_error(at, BodyError::Invocation(message))?;
            } else {
                let reason = msg!("compiler.misc.not.a.functional.intf", simple);
                if self.classes.compact_method_diagnostics {
                    self.plain_call_error(at, msg!("compiler.err.prob.found.req", reason), "compiler.err.prob.found.req")?;
                } else {
                    let Some(found) = Self::supplier_text(lambda).filter(|_| lambda.params.is_empty())
                        else { return Ok(false); };
                    let owner = method.symbol_owner();
                    let message = msg!("compiler.err.cant.apply.symbol", messages::kind(false, "method"),
                        method.name, simple, found, messages::kind(false, owner.diagnostic_kind()),
                        TypePrinter::new(self.classes).plain().class_name(&owner.name),
                        msg!("compiler.misc.no.conforming.assignment.exists", reason));
                    self.plain_call_error(at, message, "compiler.err.cant.apply.symbol")?;
                }
            }
        }
        self.check_untyped_lambda_body(lambda, &[]);
        Ok(true)
    }

    fn supplier_text(lambda: &Lambda) -> Option<String> {
        Self::lambda_text(lambda, String::from("()->"))
    }

    fn lambda_text(lambda: &Lambda, mut text: String) -> Option<String> {
        let mut expr = match &lambda.body {
            LambdaBody::Value(value) => &value.expr,
            LambdaBody::Block(body) if body.is_empty() => {
                text.push_str("{ }");
                return Self::short_expression(text);
            }
            _ => return None,
        };
        let mut stack: Vec<&[Expr]> = Vec::new();
        loop {
            match expr {
                Expr::Call(None, name, args, None, _) => {
                    text.push_str(name);
                    text.push('(');
                    if let Some((first, rest)) = args.split_first() {
                        stack.push(rest);
                        expr = first;
                        continue;
                    }
                    text.push(')');
                }
                Expr::Null => text.push_str("null"),
                Expr::Int(i) => text.push_str(&i.to_string()),
                Expr::String(s) => text.push_str(&crate::syntax::quoted(s)),
                Expr::Name(n, _) => text.push_str(n),
                _ => return None,
            }
            while stack.last().is_some_and(|args| args.is_empty()) {
                stack.pop();
                text.push(')');
            }
            let Some((next, rest)) = stack.pop().and_then(|args| args.split_first()) else { break; };
            text.push_str(", ");
            stack.push(rest);
            expr = next;
        }
        Self::short_expression(text)
    }

    // A linked invocation contains a nullary factory and a lambda, so
    // even the shortest such conditional is abbreviated by javac. Only
    // render the visible ends; in particular a block on the left need
    // not be printable to show the trailing null.
    fn linked_conditional_text(condition: &Expr, yes: &Expr, no: &Expr) -> Option<String> {
        let condition = match condition {
            Expr::Name(name, _) => name.clone(),
            Expr::Int(value) => value.to_string(),
            Expr::Boolean(value) => value.to_string(),
            _ => return None,
        };
        let (head, tail) = match (yes, no) {
            (Expr::Call(None, name, args, None, _), Expr::Null) => {
                if let Some(Expr::Lambda(l)) = args.first() {
                    let head = format!("{condition} ? {name}(({})->", l.params.join(", "));
                    return Self::abbreviate_expression(&Self::short_expression(head)?, " null");
                }
                let Expr::Call(None, first, inner, None, _) = args.first()? else { return None };
                if !inner.is_empty() { return None; }
                (format!("{condition} ? {name}({first}(), "), " null".to_owned())
            }
            (Expr::Null, Expr::Call(_, _, args, _, _)) => {
                let Expr::Lambda(l) = args.last()? else { return None };
                let lambda = Self::lambda_text(l, format!("({})->", l.params.join(", ")))?;
                (format!("{condition} ? null : "), format!("{lambda})"))
            }
            _ => return None,
        };
        Self::abbreviate_expression(&Self::short_expression(head)?, &tail)
    }

    fn abbreviate_expression(head: &str, tail: &str) -> Option<String> {
        let (last, ch) = head.char_indices().nth(9)?;
        let end = last + ch.len_utf8();
        let start = tail.char_indices().nth_back(4)?.0;
        Some(format!("{}[...]{}", &head[..end], &tail[start..]))
    }

    fn short_expression(mut text: String) -> Option<String> {
        // Pretty escapes characters outside Latin-1 before shortening
        // expressions of 20 or more characters.
        if !text.is_ascii() {
            use std::fmt::Write;
            let mut escaped = String::new();
            for unit in text.encode_utf16() {
                if let Ok(byte) = u8::try_from(unit) {
                    escaped.push(char::from(byte));
                } else {
                    write!(escaped, "\\u{unit:04x}").unwrap();
                }
            }
            text = escaped;
        }
        if text.len() >= 20 && text.chars().count() >= 20 {
            return Self::abbreviate_expression(&text, &text);
        }
        Some(text)
    }

    fn report_plain_bounds(
        &mut self, method: &Candidate<'a>, args: &[Expr], known: &[Type],
        pos: usize, failure: infer::PlainBounds,
    ) -> Result<bool> {
        if let Some(index) = failure.compact_at {
            let at = self.argument_position(index).unwrap_or(pos);
            let mut text = msg!("compiler.err.prob.found.req", failure.reason);
            text.push_str(&failure.suffix);
            self.plain_call_error(at, text, "compiler.err.prob.found.req")?;
            return Ok(true);
        }
        let mut printer = TypePrinter::new(self.classes).plain();
        let found = args.iter().zip(known).enumerate().map(|(i, (arg, ty))| {
            if let Some((at, actual)) = &failure.standalone
                && *at == i
            {
                return TypePrinter::new(self.classes).plain().print(actual);
            }
            if let Expr::Lambda(l) = arg {
                if l.params.is_empty() && let Some(text) = Self::supplier_text(l) {
                    return text;
                }
                if let ([ty], [name]) = (&l.explicit_types[..], &l.params[..]) {
                    let ty = TypePrinter::new(self.classes).plain().simple().print(ty);
                    if let Some(text) = Self::lambda_text(l, format!("({ty} {name})->")) {
                        return text;
                    }
                }
            }
            if let Expr::MethodReference(base, name, ..) = arg {
                let name = if name == "<init>" { "new" } else { name.as_str() };
                if let Some((prefix, last)) = crate::constant::member(base) {
                    let mut qualifier = prefix.map_or_else(String::new, |prefix| {
                        format!("{}.", prefix.replace('/', "."))
                    });
                    qualifier.push_str(last);
                    return format!("{qualifier}::{name}");
                }
                match &**base {
                    Expr::This(_) => return format!("this::{name}"),
                    Expr::Super(None, _) => return format!("super::{name}"),
                    Expr::New(ty, args, false, _) if args.values.is_empty() => {
                        return format!("new {}()::{name}", printer.print(ty));
                    }
                    _ => {}
                }
            }
            if let Expr::Conditional(c, y, n, _) = arg {
                return Self::linked_conditional_text(c, y, n).unwrap_or_else(|| "<any>".into());
            }
            if matches!(arg, Expr::Switch(_)) { return "<none>".into(); }
            let standalone = self.diagnostic_standalone_type(arg);
            TypePrinter::new(self.classes).plain().print(standalone.as_ref().unwrap_or(ty))
        }).collect::<Vec<_>>().join(",");
        let mut text = msg!(
            "compiler.err.cant.apply.symbol",
            messages::kind(false, "method"),
            method.name,
            if failure.required.is_empty() { messages::text("compiler.misc.no.args", &[]) } else { failure.required },
            if found.is_empty() { messages::text("compiler.misc.no.args", &[]) } else { found },
            messages::kind(false, method.owner.diagnostic_kind()),
            printer.class_name(&method.owner.name),
            failure.reason.replace('\n', "\n  ")
        );
        text.push_str(&failure.suffix);
        self.plain_call_error(pos, text, "compiler.err.cant.apply.symbol")?;
        return Ok(true);
    }

    fn report_independent_array_errors(&mut self, args: &[Expr]) -> usize {
        let mut last = 0;
        for arg in args {
            if !matches!(arg, Expr::Conditional(..) | Expr::Switch(_) | Expr::Lambda(_)) { continue; }
            let mut pool = Pool::default();
            pool.emitting = true;
            let mut probe = self.type_probe(&mut pool);
            probe.probing_types = false;
            let start = self.classes.plain_attr.borrow().len();
            if let Expr::Lambda(lambda) = arg {
                probe.check_untyped_lambda_body(lambda, &[]);
            } else {
                probe.diagnose_argument_expressions(std::slice::from_ref(arg), false);
            }
            let errors = self.classes.plain_attr.borrow_mut().split_off(start);
            for (order, pos, message) in errors {
                last = last.max(order);
                self.record_branch_error(BranchError { order, site: pos, message, compact: false });
            }
        }
        last
    }

    fn report_array_bounds(
        &mut self, method: &Candidate<'a>, args: &[Expr], at: usize, failure: infer::PlainBounds,
    ) -> Result<bool> {
        let known: Vec<_> = args.iter().map(|arg| self.evidence(arg).unwrap_or(Type::Null)).collect();
        let reported = self.report_plain_bounds(method, args, &known, at, failure)?;
        if reported { self.report_independent_array_errors(args); }
        Ok(reported)
    }

    pub(super) fn report_array_conflict(
        &mut self, owner: &'a Class, receiver: ReceiverType, method: &Candidate<'a>,
        args: &[Expr], at: usize,
    ) -> Result<bool> {
        if self.diagnostics.is_none() && method.generic() && !method.fixed_parameters
            && method.flags & VARARGS == 0 && args.len() >= 2
            && args.iter().any(|arg| matches!(arg, Expr::Conditional(..) | Expr::Switch(_))
                && self.has_nested_callback(arg))
            && let Some(failure) = infer::plain_array_failure(self, method, receiver.ty(), args)
        {
            return self.report_array_bounds(method, args, at, failure);
        }
        let Some((reason, plain)) = infer::array_argument_conflict(self, method, receiver.ty(), args)
            else { return Ok(false) };
        if let infer::ArrayConflict::Deferred(text) = plain {
            let Some(paren) = self.call_parens.last().copied().flatten() else { return Ok(false); };
            if self.diagnostics.is_some() {
                self.diagnose_argument_expressions(args, false);
                self.case_error(paren, BodyError::Invocation(format!("compiler.err.prob.found.req: {reason}")))?;
            } else {
                let order = self.report_independent_array_errors(args).max(at);
                self.record_branch_error(BranchError {
                    order, site: Some(paren), compact: false,
                    message: self.classes.diagnostic_message(text, || "compiler.err.prob.found.req".into()),
                });
            }
            return Ok(true);
        }
        if self.diagnostics.is_none() {
            let plain = match plain {
                infer::ArrayConflict::Bounds(Some(failure)) => {
                    return self.report_array_bounds(method, args, at, *failure);
                }
                infer::ArrayConflict::Argument(text) => text,
                _ => return Ok(false),
            };
            let Some(Expr::Name(_, Some(site))) = args.last() else { return Ok(false) };
            self.record_branch_error(BranchError {
                order: at, site: Some(*site), compact: true,
                message: self.classes.diagnostic_message(plain, || "compiler.err.prob.found.req".into()),
            });
            self.report_independent_array_errors(args);
        } else {
            let mut rejected = method.clone();
            rejected.driver_inapplicable = Some(reason);
            let Some(arguments) = self.diagnostic_arguments(args, None, at) else { return Ok(false) };
            let Some(message) = self.inapplicable_message(
                owner, receiver, RejectedCandidates::Overloads(&[rejected]), &arguments, false, None, true,
            )? else { return Ok(false); };
            self.rejected_call(args, None, at, format!("compiler.err.{}", message.text))?;
        }
        Ok(true)
    }

    pub(super) fn report_supplier_failure(
        &mut self,
        owner: &'a Class,
        receiver: ReceiverType,
        method: &Candidate<'a>,
        args: &[Expr],
        offset: Option<usize>,
    ) -> Result<bool> {
        let Some(at) = offset else { return Ok(false); };
        let Some((reason, plain, offset)) = infer::supplier_failure(self, method, receiver.ty(), args)
            else { return Ok(false); };
        if let Some(failure) = plain {
            if let Some(pos) = offset {
                let mut text = msg!("compiler.err.prob.found.req", failure.reason);
                text.push_str(&failure.suffix);
                self.plain_call_error(pos, text, "compiler.err.prob.found.req")?;
                return Ok(true);
            }
            let mut printer = TypePrinter::new(self.classes).plain();
            let found = failure.standalone.as_ref()
                .map(|(_, ty)| printer.print(ty)).unwrap_or_else(|| "<any>".into());
            // Show the source form of a simple supplier chain. For a block
            // or a more complex body, show the functional interface instead.
            let supplier = match args.last() {
                Some(Expr::Lambda(l)) => Self::supplier_text(l),
                _ => None,
            }.unwrap_or_else(|| {
                TypePrinter::new(self.classes).plain().print(&method.params[args.len() - 1].erased())
            });
            let mut text = msg!(
                "compiler.err.cant.apply.symbol",
                messages::kind(false, "method"),
                method.name,
                failure.required,
                if args.len() == 3 {
                    let middle = match &args[1] {
                        Expr::Null => "<null>".into(),
                        arg => self.evidence(arg).map(|ty| TypePrinter::new(self.classes).plain().print(&ty)).unwrap_or_else(|| "<any>".into()),
                    };
                    format!("{found},{middle},{supplier}")
                } else {
                    format!("{found},{supplier}")
                },
                messages::kind(false, method.owner.diagnostic_kind()),
                printer.class_name(&method.owner.name),
                failure.reason
            );
            text.push_str(&failure.suffix);
            self.plain_call_error(at, text, "compiler.err.cant.apply.symbol")?;
        } else {
            let mut rejected = method.clone();
            rejected.driver_inapplicable = Some(reason);
            let Some(arguments) = self.diagnostic_arguments(args, None, at) else { return Ok(false) };
            let Some(message) = self.inapplicable_message(
                owner, receiver, RejectedCandidates::Overloads(&[rejected]), &arguments, false, None, true,
            )? else { return Ok(false); };
            self.rejected_call(args, None, at, format!("compiler.err.{}", message.text))?;
        }
        Ok(true)
    }

    pub(in crate::compile) fn fixed_input_branch(
        &mut self, owner: &'a Class, receiver: ReceiverType, methods: &[Candidate<'a>], args: &[Expr],
    ) -> Result<bool> {
        self.report_linked_argument(owner, receiver, methods, args, LinkedCheck::Fixed)
    }

    // Check the selectors and standalone siblings before reporting the
    // conflict. Attributing the callback invocation on its own would
    // lose its target and could introduce spurious lambda errors.
    pub(in crate::compile) fn diagnose_branch_inputs(&mut self, arg: &Expr) {
        match arg {
            Expr::Conditional(condition, yes, no, site) => {
                self.diagnose_argument_values(std::slice::from_ref(condition.as_ref()), false, Some(site.start));
                self.diagnose_branch_inputs(yes);
                self.diagnose_branch_inputs(no);
            }
            Expr::Switch(s) => {
                self.diagnose_argument_expressions(std::slice::from_ref(s.selector.as_ref()), false);
                for arm in specificity::switch_results(s) {
                    self.diagnose_branch_inputs(arm);
                }
            }
            Expr::Call(..) | Expr::Null => {}
            _ => { self.diagnose_argument_expressions(std::slice::from_ref(arg), false); }
        }
    }

    pub(super) fn report_linked_argument(
        &mut self,
        owner: &'a Class,
        receiver: ReceiverType,
        methods: &[Candidate<'a>],
        args: &[Expr],
        check: LinkedCheck,
    ) -> Result<bool> {
        let [arg] = args else { return Ok(false) };
        let branch = match arg {
            Expr::Call(..) => None,
            Expr::Conditional(..) => Some("compiler.misc.incompatible.type.in.conditional"),
            Expr::Switch(_) => Some("compiler.misc.incompatible.type.in.switch.expression"),
            _ => return Ok(false),
        };
        let call_expr = if branch.is_some() {
            if !matches!(check, LinkedCheck::Input | LinkedCheck::Fixed) { return Ok(false); }
            let expr = if methods.iter().any(|m| m.generic()) {
                infer::free_result_argument(self, args)
            } else {
                infer::unscoped_callback_argument(arg)
            };
            let Some(expr) = expr else { return Ok(false); };
            expr
        } else { arg };
        let Expr::Call(site, name, inner, None, Some(call)) = call_expr else { return Ok(false); };
        let nested = match inner.as_slice() {
            [arg @ Expr::Call(_, _, args, None, _)] if self.diagnostics.is_some()
                && branch.is_none() && matches!(check, LinkedCheck::Input)
                && matches!(args.as_slice(), [Expr::Call(..), _, Expr::Lambda(_)]) => Some(arg),
            [Expr::Call(_, _, input, None, _), Expr::Lambda(_)]
                if input.is_empty() && matches!(check, LinkedCheck::Input | LinkedCheck::Fixed) => None,
            [Expr::Null, Expr::Call(_, _, second, None, _), Expr::Lambda(_)]
                if matches!(second.as_slice(), [] | [Expr::Null]) && (branch.is_some() || matches!(check, LinkedCheck::Input)) => None,
            [Expr::Call(..), Expr::Null, Expr::Lambda(_)] => None,
            [Expr::Call(_, _, first, None, _), Expr::Call(_, _, second, None, _), Expr::Lambda(_)]
                if matches!(first.as_slice(), [] | [Expr::Null]) && matches!(second.as_slice(), [] | [Expr::Null])
                    && (branch.is_some() || matches!(check, LinkedCheck::Input)) => None,
            _ => return Ok(false),
        };
        let Some(at) = self.call_parens.last().copied().flatten() else { return Ok(false); };
        if (branch.is_none() && matches!(check, LinkedCheck::Input)
            || branch.is_some() && matches!(inner.as_slice(),
                [Expr::Call(..) | Expr::Null, Expr::Call(..), Expr::Lambda(_)])
                && (methods.iter().any(|m| infer::free_result_signature(self, receiver.ty(), m))
                    || infer::identity_parent_input(self, receiver.ty(), methods, inner)))
            && let Some(conflict) = infer::fresh_parent_conflict(self, receiver.ty(), methods, call_expr)
        {
            if branch.is_some() {
                self.diagnose_branch_inputs(arg);
            }
            let target = Type::Object("java/lang/Object".into());
            if self.diagnostics.is_some() {
                self.case_error(at, BodyError::Inference(conflict.raw(self.classes, &target), String::new()))?;
            } else {
                let message = conflict.plain(self.classes, &target, owner, self.lambda_site.is_some());
                self.classes.plain_inferred_error(at, message);
            }
            return Ok(true);
        }
        let mut method = if nested.is_some() {
            // A fresh reference can satisfy an interface bound even if
            // no concrete class target is available. Prefer that overload
            // to Object when reporting the enclosing invocation.
            let mut interfaces = methods.iter().filter(|m| !m.generic() && m.flags & VARARGS == 0
                && matches!(m.params.as_slice(), [p] if p.declared_name()
                    .and_then(|name| self.classes.get(name).ok()).is_some_and(|c| c.flags & INTERFACE != 0)));
            let first = interfaces.next();
            if interfaces.next().is_some() { return Ok(false); }
            let Some(candidate) = first.or_else(|| methods.iter().find(|m| !m.generic()
                && matches!(m.params.as_slice(), [p] if infer::is_object(p)))) else { return Ok(false) };
            candidate
        } else {
            // A generic selector may still contribute its own bounds.
            if methods.iter().any(|m| m.generic() || m.flags & VARARGS != 0) {
                return Ok(false);
            }
            let mut candidates = methods.iter().filter(|m| {
                matches!(m.params.as_slice(), [p] if infer::is_object(p) == matches!(check, LinkedCheck::Input | LinkedCheck::Fixed))
            });
            let Some(method) = candidates.next() else { return Ok(false) };
            if matches!(check, LinkedCheck::Result { .. }) && candidates.next().is_some() {
                return Ok(false);
            }
            method
        };
        let Some((ty, inner_methods)) = infer::invoked_methods(self, site.as_deref(), name, inner) else { return Ok(false) };
        let (reason, lambda, reversed) = match (nested, check) {
            (Some(input), _) => {
                // A failed generic argument also makes the enclosing call
                // inapplicable. Keep both positions for -XDrawDiagnostics.
                let Some(conflict) = infer::fresh_parent_conflict(self, ty.as_ref(), &inner_methods, input)
                    else { return Ok(false) };
                let reason = conflict.raw(self.classes, &Type::Object("java/lang/Object".into()));
                (reason.clone(), reason, false)
            }
            (None, check @ (LinkedCheck::Input | LinkedCheck::Fixed)) => {
                let [callee] = inner_methods.as_slice() else { return Ok(false) };
                // Before saving branch arguments the Object overload can
                // still be present. Selection may otherwise discard it before
                // checking a callback whose input is an inference variable.
                let alternate = methods.iter().find(|m| methods.len() == 2
                    && matches!(m.params.as_slice(), [p] if !infer::is_object(p)));
                let failure = |fixed| infer::linked_result_failure(self, callee, ty.as_ref(), inner, branch, fixed,
                    alternate.map(|m| &m.params[0]));
                let fixed = matches!(check, LinkedCheck::Fixed);
                let failure = if let Some(errors) = failure(fixed) {
                    errors
                } else if fixed && branch.is_some() && methods.len() > 1 {
                    let Some(errors) = failure(false) else { return Ok(false); };
                    // Selection stops here, so still attribute the branch for
                    // independent errors in the condition, labels or callback.
                    let before = self.diagnostic_count();
                    if !matches!(errors, infer::LinkedFailure::Input(..)) {
                        self.diagnose_argument_expressions(args, false);
                    }
                    if let Some(list) = self.diagnostics.as_deref_mut() {
                        // Replace the standalone error on this call with the
                        // inference error under its actual target below.
                        list.extract_if(before.., |e| e.offset == call.arguments).count();
                    }
                    errors
                } else {
                    return Ok(false);
                };
                match failure {
                    infer::LinkedFailure::Input(offset, message) => {
                        // Preserve unrelated diagnostics in the condition or block,
                        // replacing only the speculative error on this invocation.
                        let raw_start = self.diagnostic_count();
                        let plain_start = self.classes.plain_attr.borrow().len();
                        self.diagnose_argument_expressions(args, false);
                        if let Some(errors) = self.diagnostics.as_deref_mut() {
                            errors.extract_if(raw_start.., |e| e.offset == offset).count();
                        } else {
                            self.classes.plain_attr.borrow_mut()
                                .extract_if(plain_start.., |(_, at, _)| *at == Some(offset)).count();
                        }
                        if self.diagnostics.is_none() {
                            self.plain_call_error(offset, message, "compiler.err.cant.apply.symbol")?;
                        } else {
                            self.case_error(offset, BodyError::Invocation(message))?;
                        }
                        return Ok(true);
                    }
                    infer::LinkedFailure::Argument(reason, lambda, reversed) => (reason, lambda, reversed),
                    infer::LinkedFailure::Specific { reason, suffix, conflict } => {
                        method = alternate.unwrap_or(method);
                        if self.diagnostics.is_none() {
                            self.report_plain_linked(method, arg, at, call.arguments, &reason, &suffix, conflict)?;
                            return Ok(true);
                        }
                        (conflict.map_or_else(|| reason.clone(), |(outer, _)| outer), reason, false)
                    }
                    infer::LinkedFailure::PlainFixed { reason, suffix, conflict } => {
                        self.report_plain_linked(method, arg, at, call.arguments, &reason, &suffix, conflict)?;
                        return Ok(true);
                    }
                }
            }
            (None, LinkedCheck::Result { reported }) => {
                let [callee] = inner_methods.as_slice() else { return Ok(false) };
                // After failure, a single concrete parameter supplies the
                // target. javac also reports the argument without a target.
                let target = &method.params[0];
                let Some(Err(conflict)) = infer::linked_callback_target(self, callee, ty.as_ref(), inner, target)
                    else { return Ok(false); };
                if reported { return Ok(true); }
                let object = Type::Object("java/lang/Object".into());
                let lambda = if self.diagnostics.is_some() {
                    conflict.raw(self.classes, &object)
                } else {
                    conflict.plain(self.classes, &object, callee.owner, false)
                };
                if self.diagnostics.is_none() && !self.classes.compact_method_diagnostics {
                    // Keep the error in the argument ahead of the one on
                    // the enclosing invocation when ordered by offset.
                    let message = self.classes.diagnostic_message(lambda, || "compiler.err.prob.found.req".into());
                    self.classes.plain_attr.borrow_mut().push((at, Some(call.arguments), message));
                    let (reason, suffix) = conflict.plain_reason(self.classes, target, callee.owner);
                    self.report_plain_callback_result(method, args, 0, target, &Type::Error(None), &reason, &suffix)?;
                    return Ok(true);
                }
                (conflict.raw(self.classes, target), lambda, false)
            }
        };
        // When V resolves before U and T, a second interface bound
        // does not force Object during overload selection.
        let method = if reversed && methods.len() == 2 {
            methods.iter().find(|m| matches!(m.params.as_slice(), [p] if p.declared_name()
                .and_then(|name| self.classes.get(name).ok()).is_some_and(|c| c.flags & INTERFACE != 0)))
                .unwrap_or(method)
        } else {
            method
        };
        if self.diagnostics.is_none() {
            self.plain_call_error(call.arguments, lambda, "compiler.err.prob.found.req")?;
        } else {
            let (lambda, reason) = if let Some(key) = branch {
                (format!("({key}: {lambda})"), format!("({key}: {reason})"))
            } else {
                (lambda, reason)
            };
            // A failed poly argument may have no standalone type. Its
            // diagnostic display depends only on the expression site.
            let display = match arg {
                Expr::Conditional(_, _, _, site) => self.argument_display_position(at)(site.question)
                    .unwrap_or_else(|| "<any>".into()),
                Expr::Switch(_) => "compiler.misc.type.none".into(),
                _ => "<any>".into(),
            };
            let argument = Argument {
                expr: Some(arg),
                display: Some(ArgumentDisplay::Text(display)),
                nested_error: Some(Inapplicable::deferred_argument(reason, false)),
                ..Default::default()
            };
            let Some(message) = self.inapplicable_message(
                owner, receiver, RejectedCandidates::Selected(method), &[argument], false, None, true,
            )? else { return Ok(false) };
            self.case_error(call.arguments, BodyError::Inference(lambda, String::new()))?;
            self.rejected_call(std::slice::from_ref(arg), Some(0), at, format!("compiler.err.{}", message.text))?;
        }
        Ok(true)
    }

    pub(super) fn report_identity_argument(
        &mut self, owner: &'a Class, receiver: ReceiverType, methods: &[Candidate<'a>],
        arg: &Expr, offset: Option<usize>,
    ) -> Result<bool> {
        let Expr::Call(site, name, inner, None, Some(_)) = arg else { return Ok(false) };
        let Some(at) = self.call_parens.last().copied().flatten() else { return Ok(false) };
        let Some((ty, inner_methods)) = infer::invoked_methods(self, site.as_deref(), name, inner) else { return Ok(false) };
        let [callee] = inner_methods.as_slice() else { return Ok(false) };
        if !infer::object_parent_result(self, ty.as_ref(), callee, inner) { return Ok(false); }

        // Check the target after fixed-arity selection. A varargs method
        // participates with its array type, and an ambiguity can coexist
        // with the error on the first maximally specific candidate.
        let applicable: Vec<_> = methods.iter().filter(|m|
            matches!(m.params.as_slice(), [p] if p.reference())).collect();
        let maximal = maximally_specific(&applicable, |a, b| {
            self.at_least_as_specific(a, &a.params, b, &b.params, receiver.ty(), false, None)
        })?;
        let Some(&first) = maximal.first() else { return Ok(false) };
        let method = applicable[first];
        let target = match &method.params[0] {
            Type::Variable(_, upper) if method.generic() => &**upper,
            ty => ty,
        };
        let Some((actual, reason)) = infer::object_parent_reason(self, target) else { return Ok(false) };
        if let [.., prev, last] = maximal.as_slice() {
            self.ambiguous_call(offset, applicable[*prev], applicable[*last], AmbiguousCall::Invocation)?;
        }
        if method.generic() {
            if self.diagnostics.is_none() {
                let text = messages::text("compiler.err.prob.found.req", &[&reason.replace('\n', "\n  ")]);
                self.plain_call_error(at, text, "compiler.err.prob.found.req")?;
            } else {
                self.case_error(at, BodyError::Inference(reason, String::new()))?;
            }
            return Ok(true);
        }
        self.report_parent_failure(owner, receiver, method, arg, at, actual, reason)
    }

    #[allow(clippy::too_many_arguments)]
    fn report_parent_failure(
        &mut self, owner: &'a Class, receiver: ReceiverType, method: &Candidate<'a>,
        arg: &Expr, at: usize, actual: Type, reason: String,
    ) -> Result<bool> {
        if self.diagnostics.is_none() {
            self.report_plain_callback_result(method, std::slice::from_ref(arg), 0, &method.params[0], &actual, &reason, "")?;
        } else {
            let argument = Argument {
                expr: Some(arg),
                ty: Some(actual),
                nested_error: Some(Inapplicable::deferred_argument(reason, false)),
                ..Default::default()
            };
            let Some(message) = self.inapplicable_message(
                owner, receiver, RejectedCandidates::Selected(method), &[argument], false, None, true,
            )? else { return Ok(false) };
            self.rejected_call(std::slice::from_ref(arg), Some(0), at, format!("compiler.err.{}", message.text))?;
        }
        Ok(true)
    }

    pub(super) fn report_chain_target_failure(
        &mut self,
        owner: &'a Class,
        receiver: ReceiverType,
        method: &Candidate<'a>,
        args: &[Expr],
        context: CallContext,
        offset: Option<usize>,
    ) -> Result<bool> {
        if let [arg] = args
            && let Some(at) = offset
            && let Some((reason, suffix)) = infer::nested_identity_failure(self, method, receiver.ty(), arg)
        {
            if self.diagnostics.is_none() {
                self.plain_call_error(at, reason + &suffix, "compiler.err.cant.apply.symbol")?;
                return Ok(true);
            }
            let argument = Argument {
                expr: Some(arg),
                ty: Some(Type::Object("java/lang/Object".into())),
                nested_error: Some(Inapplicable::from(reason)),
                ..Default::default()
            };
            let Some(message) = self.inapplicable_message(
                owner, receiver, RejectedCandidates::Selected(method), &[argument], false, None, true,
            )? else { return Ok(false) };
            self.rejected_call(args, Some(0), at, format!("compiler.err.{}", message.text))?;
            return Ok(true);
        }
        // A single fixed parameter supplies the target directly. Report
        // the failure at the enclosing selector, as for other stuck lambdas.
        if let [arg @ Expr::Call(site, name, inner, None, _)] = args
            && matches!(inner.as_slice(), [Expr::Call(_, _, input, None, _), Expr::Lambda(_)] if input.is_empty())
            && let Some(at) = offset
            && !method.generic() && method.flags & VARARGS == 0
            && let [target] = method.params.as_slice()
            && !infer::is_object(target)
            && let Some((ty, methods)) = infer::invoked_methods(self, site.as_deref(), name, inner)
            && let [callee] = methods.as_slice()
            && let Some((actual, reason)) =
                infer::chain_target_failure(self, callee, ty.as_ref(), inner, target)
        {
            if self.diagnostics.is_none() && self.classes.compact_method_diagnostics {
                let text = messages::text("compiler.err.prob.found.req", &[&reason]);
                self.plain_call_error(at, text, "compiler.err.prob.found.req")?;
                return Ok(true);
            }
            return self.report_parent_failure(owner, receiver, method, arg, at, actual, reason);
        }
        // An argument to a generic method may still acquire new bounds
        // from its siblings. Leave it to enclosing inference.
        if self.argument_selector.is_none()
            && let CallContext::Target(target) = context
            && let Some(paren) = self.call_parens.last().copied().flatten()
            && let Some((_, reason)) =
                infer::chain_target_failure(self, method, receiver.ty(), args, target)
        {
            if self.diagnostics.is_none() {
                let text = messages::text("compiler.err.prob.found.req", &[&reason]);
                self.classes.plain_inferred_error(paren, text);
            } else {
                self.case_error(paren, BodyError::Inference(reason, String::new()))?;
            }
            return Ok(true);
        }
        Ok(false)
    }

    pub(super) fn report_nested_callback_bounds(
        &mut self,
        owner: &'a Class,
        receiver: ReceiverType,
        method: &Candidate<'a>,
        args: &[Expr],
        index: usize,
        target: &Type,
        first: usize,
    ) -> Result<bool> {
        let branches = match &args[index] {
            Expr::Conditional(_, yes, no, _) => {
                Some((vec![&**yes, &**no], "compiler.misc.incompatible.type.in.conditional"))
            }
            Expr::Switch(switch) => {
                Some((specificity::switch_results(switch), "compiler.misc.incompatible.type.in.switch.expression"))
            }
            _ => None,
        };
        if let Some((arms, key)) = branches {
            for arm in arms {
                if let Expr::Call(_, _, _, None, Some(site)) = arm
                    && let Some((actual, reason, suffix)) = infer::nested_callback_bounds(self, arm, target)
                {
                    if self.diagnostics.is_none() {
                        let reason = msg!(key, reason.replace('\n', "\n  "));
                        let mut text = msg!("compiler.err.prob.found.req", reason);
                        text.push_str(&suffix);
                        self.plain_call_error(site.arguments, text, "compiler.err.prob.found.req")?;
                        return Ok(true);
                    }
                    let reason = format!("({key}: {reason})");
                    return self.report_nested_argument_error(
                        owner, receiver, method, args, index, target, first, Some((actual, reason)),
                    );
                }
            }
        }
        let Some((actual, reason, suffix)) = infer::nested_callback_bounds(self, &args[index], target)
        else {
            return Ok(false);
        };
        if self.diagnostics.is_none() {
            self.report_plain_callback_result(method, args, index, target, &actual, &reason, &suffix)?;
            return Ok(true);
        }
        self.report_nested_argument_error(
            owner, receiver, method, args, index, target, first, Some((actual, reason)),
        )
    }

    fn report_plain_linked(
        &mut self,
        method: &Candidate<'_>,
        arg: &Expr,
        at: usize,
        inner: usize,
        reason: &str,
        suffix: &str,
        conflict: Option<(String, String)>,
    ) -> Result<()> {
        let mut primary = msg!("compiler.err.prob.found.req", reason);
        primary.push_str(suffix);
        if self.classes.compact_method_diagnostics || !self.pool.emitting
            || self.probing_types || self.branch_call_errors.is_some()
        {
            return self.plain_call_error(inner, primary, "compiler.err.prob.found.req");
        }
        let mut printer = TypePrinter::new(self.classes).plain();
        let found = match arg {
            Expr::Switch(_) => "<none>".into(),
            Expr::Conditional(c, y, n, _) => Self::linked_conditional_text(c, y, n)
                .unwrap_or_else(|| "<any>".into()),
            _ => "<any>".into(),
        };
        // Order by the outer call but point to the inner call first.
        let message = self.classes.diagnostic_message(primary, || "compiler.err.prob.found.req".into());
        self.classes.plain_attr.borrow_mut().push((at, Some(inner), message));
        let (reason, suffix) = conflict.as_ref().map_or((reason, suffix), |(r, s)| (r.as_str(), s.as_str()));
        let mut text = msg!(
            "compiler.err.cant.apply.symbol",
            messages::kind(false, "method"),
            method.name,
            printer.print_types(&method.params),
            found,
            messages::kind(false, method.owner.diagnostic_kind()),
            printer.class_name(&method.owner.name),
            msg!("compiler.misc.no.conforming.assignment.exists", reason)
        );
        text.push_str(suffix);
        self.plain_call_error(at, text, "compiler.err.cant.apply.symbol")
    }

    pub(super) fn report_plain_callback_result(
        &mut self,
        method: &Candidate<'_>,
        args: &[Expr],
        index: usize,
        target: &Type,
        actual: &Type,
        reason: &str,
        suffix: &str,
    ) -> Result<()> {
        let Expr::Call(_, _, _, _, Some(site)) = &args[index] else {
            return Err(reason.into());
        };
        let compact = self.classes.compact_method_diagnostics;
        let mut printer = TypePrinter::new(self.classes).plain();
        let reason = reason.replace('\n', "\n  ");
        let (at, mut message) = if compact {
            (site.arguments, msg!("compiler.err.prob.found.req", reason))
        } else {
            let formals = printer.print_types(&method.params);
            let owner = printer.class_name(&method.owner.name);
            let args = args
                .iter()
                .enumerate()
                .map(|(i, arg)| {
                    if i == index {
                        Some(actual.clone())
                    } else {
                        self.probe_value_type(arg)
                    }
                })
                .collect::<Vec<_>>();
            let found = args
                .iter()
                .map(|ty| {
                    ty.as_ref()
                        .map_or_else(|| "<any>".into(), |ty| printer.print(ty))
                })
                .collect::<Vec<_>>()
                .join(",");
            let mismatch = if method.is_varargs_element(index, target) {
                "compiler.misc.varargs.argument.mismatch"
            } else {
                "compiler.misc.no.conforming.assignment.exists"
            };
            (
                self.call_parens
                    .last()
                    .copied()
                    .flatten()
                    .unwrap_or(site.arguments),
                msg!(
                    "compiler.err.cant.apply.symbol",
                    messages::kind(false, "method"),
                    method.name,
                    formals,
                    found,
                    messages::kind(false, method.owner.diagnostic_kind()),
                    owner,
                    msg!(mismatch, reason)
                ),
            )
        };
        let key = if compact {
            "compiler.err.prob.found.req"
        } else {
            "compiler.err.cant.apply.symbol"
        };
        message.push_str(suffix);
        self.plain_call_error(at, message, key)
    }

    /// Reports `message` for the call at `at`, rewritten as javac's `-Xdiags:compact` does where
    /// one argument does not fit.
    pub(super) fn rejected_call(
        &mut self,
        args: &[Expr],
        index: Option<usize>,
        at: usize,
        message: String,
    ) -> Result<()> {
        let mut error = BodyDiagnostic { offset: at, kind: BodyError::Invocation(message) };
        self.compact_error(args, index, &mut error);
        self.case_error(error.offset, error.kind)
    }

    fn compact_error(&self, args: &[Expr], index: Option<usize>, error: &mut BodyDiagnostic) {
        if self.classes.compact_method_diagnostics
            && let BodyError::Invocation(message) = &error.kind
            && let Some((detail, offset)) = self.compact_rejection(args, index, message)
        {
            self.classes.compressed_diagnostics.set(true);
            let raw = format!("compiler.err.prob.found.req: {detail}");
            *error = BodyDiagnostic { offset, kind: BodyError::RewrittenInvocation(raw) };
        }
    }

    fn compact_rejection<'m>(
        &self,
        args: &[Expr],
        index: Option<usize>,
        message: &'m str,
    ) -> Option<(&'m str, usize)> {
        let message = message.strip_prefix("compiler.err.cant.apply.symbol: ")?;
        let message = message.split("\n- compiler.misc.where").next()?;
        let detail = compact_detail(&message[message.find(", (compiler.misc.")? + 2..])?;
        let formals = printed_formals(message);
        let fits = |i: usize, exact: bool| {
            let Some(types) = detail.strip_prefix("(compiler.misc.inconvertible.types: ") else {
                return true;
            };
            self.evidence(&args[i]).is_some_and(|ty| {
                types
                    .strip_prefix(&(TypePrinter::new(self.classes).print(&ty) + ", "))
                    .is_some_and(|to| {
                        !exact
                            || formals.get(i).is_some_and(|formal| {
                                notes::strip(to.strip_suffix(')').unwrap_or(to)) == notes::strip(formal)
                            })
                    })
            })
        };
        let poly = |i: usize| infer::poly_argument(self, &args[i]);
        let index = index.or_else(|| {
            if detail.starts_with("(compiler.misc.incompatible.ret.type.in.lambda:")
                || detail.starts_with("(compiler.misc.incompatible.arg.types.in.lambda")
            {
                return args.iter().rposition(|arg| matches!(arg, Expr::Lambda(_)));
            }
            let first = (0..args.len())
                .find(|&i| fits(i, true))
                .or_else(|| (0..args.len()).find(|&i| fits(i, false)))?;
            if detail.starts_with("(compiler.misc.inconvertible.types: ") {
                return Some(first);
            }
            Some((0..args.len()).find(|&i| poly(i)).unwrap_or(first))
        })?;
        let at = self.argument_position(index).or_else(|| match &args[index] {
            Expr::Call(_, _, _, _, Some(site)) => Some(site.arguments),
            Expr::Conditional(_, _, _, site) => Some(site.question),
            Expr::Name(_, site) => *site,
            Expr::Switch(switch) => Some(switch.offset),
            arg => arg.functional_site(),
        })?;
        Some((detail, self.rejected_position(&args[index], at, detail)))
    }

    /// The operand of `arg` that `reason` is about.
    fn rejected_position(&self, arg: &Expr, at: usize, reason: &str) -> usize {
        let inner = |key: &str| reason.strip_prefix(key)?.strip_prefix(": ");
        if let Some(reason) = inner("(compiler.misc.incompatible.type.in.conditional")
            && let Expr::Conditional(_, yes, no, site) = arg
        {
            if !infer::poly_argument(self, arg) {
                return site.question;
            }
            let arms = [(yes, site.arms[0].value), (no, site.arms[1].value)];
            let (arm, at) = arms
                .into_iter()
                .find(|(arm, _)| self.may_reject(arm, reason))
                .unwrap_or(arms[0]);
            return self.rejected_position(arm, at, reason);
        }
        if let Some(reason) = inner("(compiler.misc.incompatible.type.in.switch.expression")
            && let Expr::Switch(switch) = arg
        {
            let mut found = None;
            for group in &switch.groups {
                specificity::exit_expressions(&group.body, &mut |value, _| {
                    if found.is_none() && self.may_reject(&value.expr, reason) {
                        found = Some((&value.expr, value.offset.unwrap_or(at)));
                    }
                }, true);
            }
            return found.map_or(at, |(arm, at)| self.rejected_position(arm, at, reason));
        }
        if let Some(reason) = inner("(compiler.misc.incompatible.ret.type.in.lambda")
            && let Expr::Lambda(lambda) = arg
        {
            let mut found = None;
            match &lambda.body {
                LambdaBody::Value(value) => {
                    found = Some((&value.expr, value.offset.unwrap_or(lambda.body_offset)));
                }
                LambdaBody::Block(body) => specificity::exit_expressions(body, &mut |value, _| {
                    if found.is_none() && self.may_reject(&value.expr, reason) {
                        found = value.offset.map(|at| (&value.expr, at));
                    }
                }, false),
            }
            return found.map_or(at, |(value, at)| self.rejected_position(value, at, reason));
        }
        at
    }

    fn may_reject(&self, arm: &Expr, reason: &str) -> bool {
        match reason.strip_prefix("(compiler.misc.inconvertible.types: ") {
            Some(from) => self.evidence(arm).is_some_and(|ty| {
                from.starts_with(&(TypePrinter::new(self.classes).print(&ty) + ", "))
            }),
            None => {
                matches!(arm, Expr::Conditional(..) | Expr::Switch(_)) || infer::poly_argument(self, arm)
            }
        }
    }

    pub(in crate::compile) fn plain_call_error(
        &mut self,
        at: usize,
        message: String,
        key: &str,
    ) -> Result<()> {
        if self.branch_call_errors.is_none() && (!self.pool.emitting || self.probing_types) {
            return Err(message);
        }
        self.record_branch_error(BranchError {
            order: at, site: Some(at), compact: key == "compiler.err.prob.found.req",
            message: self.classes.diagnostic_message(message, || key.into()),
        });
        Ok(())
    }

    pub(in crate::compile) fn record_branch_error(&mut self, mut error: BranchError) {
        error.message.inferred = true;
        if let Some(errors) = &mut self.branch_call_errors {
            errors.push(error);
        } else {
            if error.compact {
                self.classes.compressed_diagnostics.set(true);
            }
            self.classes.plain_attr.borrow_mut().push((error.order, error.site, error.message));
        }
    }

    pub(super) fn report_nested_argument_error(
        &mut self,
        owner: &'a Class,
        receiver: ReceiverType,
        method: &Candidate<'a>,
        args: &[Expr],
        index: usize,
        target: &Type,
        first: usize,
        result_failure: Option<(Type, String)>,
    ) -> Result<bool> {
        let Some(outer) = self.call_parens.last().copied().flatten() else {
            return Ok(false);
        };
        let (reason, inference, result) = if let Expr::Call(_, _, _, None, Some(site)) =
            &args[index]
            && let Some([error]) = self
                .diagnostics
                .as_deref_mut()
                .and_then(|errors| errors.get_mut(first..))
            && error.offset == site.arguments
            && let BodyError::InferredArgument(mismatch) = &error.kind
        {
            if method.generic() && !method.fixed_parameters {
                error.offset = outer;
                return Ok(true);
            }
            (
                mismatch.diagnostic(self.classes).0,
                Some(mismatch.clone()),
                None,
            )
        } else if let Expr::Call(_, _, inner, None, Some(site)) = &args[index]
            // Only a stuck functional argument leaves the inner inference to the check phase.
            && inner.iter().any(|arg| match arg {
                Expr::Lambda(lambda) => self.deferred_lambda(lambda),
                Expr::MethodReference(base, name, ..) => self.inexact_reference(base, name),
                _ => false,
            })
            && let Some([error]) = self.diagnostics.as_deref().and_then(|errors| errors.get(first..))
            && error.offset == site.arguments
            && let BodyError::TargetMismatch { reason, .. } = &error.kind
            && let Some((vars, why)) = reason
                .strip_prefix("(compiler.misc.infer.no.conforming.assignment.exists: ")
                .and_then(|rest| rest.split_once(", "))
            && !vars.split(',').any(|v| {
                why.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$'))
                    .any(|word| word == v)
            })
        {
            // A standalone call fails on its own; the enclosing call fails with its own
            // variables on the erroneous argument.
            if method.generic()
                && !method.fixed_parameters
                && let Expr::Call(receiver, name, inner, ..) = &args[index]
                && self
                    .argument_methods(receiver.as_deref(), name, inner)?
                    .is_some_and(|methods| {
                        !methods.is_empty()
                            && methods.iter().all(|m| {
                                !infer::generic_result_signature(m.binary_signature.as_deref())
                            })
                    })
            {
                let variables = method
                    .binary_signature
                    .as_deref()
                    .and_then(crate::signature::formals)
                    .map(|(vars, _)| {
                        vars.into_iter().map(|(name, _)| name).collect::<Vec<_>>().join(",")
                    })
                    .unwrap_or_default();
                let reason = format!(
                    "(compiler.misc.infer.no.conforming.assignment.exists: {variables}, {reason})"
                );
                self.case_error(
                    outer,
                    BodyError::Invocation(format!("compiler.err.prob.found.req: {reason}")),
                )?;
                if let Some(errors) = self.diagnostics.as_deref_mut()
                    && errors.len() > first + 1
                {
                    errors[first..].rotate_right(1);
                }
                return Ok(true);
            }
            // javac's check of the partially inferred argument fails the enclosing call too.
            (reason.clone(), None, None)
        } else if let Expr::New(_, new, true, _) = &args[index]
            && let Some(diamond) = new.diamond
            && let Some([error]) = self
                .diagnostics
                .as_deref_mut()
                .and_then(|errors| errors.get_mut(first..))
            && error.offset == diamond
            && let BodyError::Invocation(message) = &error.kind
            && let Some(reason) = message.strip_prefix("compiler.err.prob.found.req: ")
            && let Some(inner) = reason
                .strip_prefix("(compiler.misc.cant.apply.diamond.1: ")
                .and_then(|rest| rest.split_once("), "))
                .map(|(_, inner)| &inner[..inner.len() - 1])
        {
            // A diamond whose stuck arguments fail in the check phase fails the enclosing call.
            if method.generic() && !method.fixed_parameters {
                error.kind =
                    BodyError::Invocation(format!("compiler.err.prob.found.req: {inner}"));
                error.offset = outer;
                return Ok(true);
            }
            (reason.to_string(), None, None)
        } else if let Some((actual, reason)) = result_failure {
            (reason, None, Some(actual))
        } else if self.has_nested_callback(&args[index])
            && let Some(reason) =
                infer::nested_callback_error(self, &args[index], Some(target), None, None)
        {
            (reason, None, None)
        } else {
            return Ok(false);
        };
        let inferred = inference.is_some();
        let suffix = inference
            .as_ref()
            .map(|m| m.diagnostic(self.classes).1)
            .unwrap_or_default();
        let error = |reason: String| {
            if inferred {
                BodyError::Inference(reason, suffix.clone())
            } else {
                BodyError::Invocation(format!("compiler.err.prob.found.req: {reason}"))
            }
        };
        if method.generic() && !method.fixed_parameters {
            self.diagnostics.as_deref_mut().unwrap().truncate(first);
            self.case_error(outer, error(reason))?;
        } else {
            if !inferred
                && result.is_none()
                && self.classes.compact_method_diagnostics
                && let Expr::Call(_, _, _, _, Some(site)) = &args[index]
                && self.diagnostics.as_deref().unwrap()[first..]
                    .iter()
                    .any(|e| e.offset == site.arguments)
            {
                self.classes.compressed_diagnostics.set(true);
                return Ok(true);
            }
            let mut standalone = Vec::new();
            let mut arguments = Vec::with_capacity(args.len());
            for (i, arg) in args.iter().enumerate() {
                let mut standalone_clauses = WhereClauses::default();
                let rich = inference.as_ref().filter(|_| self.classes.where_clauses.get());
                if let Some(mismatch) = rich {
                    mismatch.collect(self.classes, &mut standalone_clauses);
                }
                let standalone_error = (i == index || self.has_nested_callback(arg))
                    .then(|| {
                        infer::nested_callback_error(
                            self,
                            arg,
                            None,
                            (i == index).then_some(target),
                            rich.map(|_| &mut standalone_clauses),
                        )
                    })
                    .flatten();
                let nested = if i == index {
                    Some(reason.clone())
                } else if self.has_nested_callback(arg) {
                    method.params.get(i).and_then(|param| {
                        infer::nested_callback_error(self, arg, Some(param), None, None)
                    })
                } else {
                    None
                };
                if nested.is_some() || inferred && standalone_error.is_some() {
                    let ty = if i == index && result.is_some() {
                        result.clone()
                    } else if inferred && standalone_error.is_none() {
                        self.probe_value_type(arg)
                    } else {
                        None
                    };
                    let display = if i == index && result.is_some() && matches!(arg, Expr::Conditional(..) | Expr::Switch(_)) {
                        self.diagnostic_arguments(
                            std::slice::from_ref(arg),
                            result.as_ref().map(std::slice::from_ref),
                            outer,
                        ).and_then(|mut args| args.pop()?.display)
                    } else {
                        ty.is_none().then(|| ArgumentDisplay::Text("<any>".into()))
                    };
                    arguments.push(Argument {
                        expr: Some(arg),
                        display,
                        ty,
                        nested_error: nested.map(|why| {
                            Inapplicable::deferred_argument(
                                why,
                                i == index
                                    && result.is_some()
                                    && method.is_varargs_element(i, target),
                            )
                        }),
                        inference: if i == index { inference.clone() } else { None },
                        ..Default::default()
                    });
                    if let Expr::Call(_, _, _, _, Some(site)) = arg
                        && let Some(why) = standalone_error
                    {
                        let error = if rich.is_some() {
                            BodyError::Inference(why, standalone_clauses.render(self.classes))
                        } else {
                            error(why)
                        };
                        standalone.push((site.arguments, error));
                    }
                    if i == index
                        && let Expr::New(_, new, true, _) = arg
                        && let Some(site) = new.diamond
                        && reason.starts_with("(compiler.misc.cant.apply.diamond.1:")
                    {
                        standalone.push((site, error(reason.clone())));
                    }
                } else if let Some(typed) =
                    self.diagnostic_arguments(std::slice::from_ref(arg), None, outer)
                {
                    arguments.extend(typed);
                } else {
                    return Ok(false);
                }
            }
            if result.is_none()
                && self.classes.compact_method_diagnostics
                && let Expr::Call(_, _, _, _, Some(site)) = &args[index]
            {
                if !standalone.iter().any(|(pos, _)| *pos == site.arguments) {
                    standalone.push((site.arguments, error(reason)));
                }
                self.classes.compressed_diagnostics.set(true);
                self.diagnostics.as_deref_mut().unwrap().truncate(first);
                for (pos, why) in standalone {
                    self.case_error(pos, why)?;
                }
                return Ok(true);
            }
            let Some(message) = self.inapplicable_message(
                owner,
                receiver,
                RejectedCandidates::Selected(method),
                &arguments,
                false,
                None,
                true,
            )?
            else {
                return Ok(false);
            };
            self.diagnostics.as_deref_mut().unwrap().truncate(first);
            if result.is_some() && args[index].branches() {
                self.diagnose_argument_expressions(std::slice::from_ref(&args[index]), false);
            }
            for (pos, why) in standalone {
                self.case_error(pos, why)?;
            }
            let text = format!("compiler.err.{}", message.text);
            self.rejected_call(args, Some(index), outer, text)?;
        }
        Ok(true)
    }

    /// javac attributes an argument typed by its syntax, reporting the errors of its operands,
    /// before it resolves the call.
    fn diagnose_syntactic_arguments(&mut self, args: &[Expr]) {
        for arg in args {
            if self.syntactic_type(arg).is_some() && self.evidence(arg).is_none() {
                self.diagnose_argument_expressions(std::slice::from_ref(arg), false);
            }
        }
    }

    pub(in crate::compile) fn report_inapplicable(
        &mut self,
        owner: &'a Class,
        receiver: ReceiverType,
        candidates: RejectedCandidates<'_, 'a>,
        args: &[Expr],
        evaluated: Option<(&[Type], &ArgumentErrors)>,
        offset: Option<usize>,
    ) -> Result<bool> {
        let Some(pos) = offset.filter(|_| !self.probing_types) else {
            return Ok(false);
        };
        let (known, recovery) = evaluated.unzip();
        let raw_failure = match (&candidates, evaluated) {
            (RejectedCandidates::Selected(_), Some((actual, errors))) => {
                errors.invalid_raw_target.map(|i| (i, &actual[i]))
            }
            _ => None,
        };
        let recovery = recovery.filter(|_| raw_failure.is_none());
        if self.diagnostics.is_none()
            && let Some((index, target)) = raw_failure
        {
            let at = self.argument_position(index).unwrap_or(pos);
            let reason =
                BodyError::InvalidFunctionalGround(target.clone()).plain_message(self.classes);
            self.plain_call_error(at, reason, "compiler.err.prob.found.req")?;
            return Ok(true);
        }
        let failed = args.iter().any(|arg| {
            let mut pool = Pool::default();
            let mut probe = self.type_probe(&mut pool);
            probe.expr(arg).is_ok() && probe.failed_value(arg)
        });
        if failed || self.diagnostics.is_some() {
            let mut unknown = false;
            for arg in args {
                unknown |= self.report_reference_argument_errors(arg);
            }
            if failed {
                self.diagnose_argument_expressions(args, false);
            }
            if failed || unknown {
                return Ok(true);
            }
            if args.iter().any(|arg| self.erroneous_argument(arg)) {
                self.diagnose_argument_expressions(args, false);
                return Ok(true);
            }
        }
        self.diagnose_syntactic_arguments(args);
        if self.diagnostics.is_none() {
            if self.pool.emitting
                && let RejectedCandidates::Overloads([method]) = candidates
                && method.driver_inapplicable.is_some()
                && (args.is_empty() || args.iter().any(|a| {
                    matches!(a, Expr::MethodReference(..) | Expr::Call(..))
                        || matches!(a, Expr::Lambda(l) if !l.explicit_types.is_empty())
                }))
                && let Some(known) = known
                && let Some(failure) = infer::plain_reference_failure(self, method, receiver.ty(), args)
            {
                return self.report_plain_bounds(method, args, known, pos, failure);
            }
            if self.pool.emitting
                && let RejectedCandidates::Overloads([method]) = candidates
                && !method.fixed_parameters
                && !method.imported
                && let Some(known) = known
                && self.call_candidates(owner, receiver.ty(), &method.name, None, MethodAccess::All)?.len() == 1
                && let Some((index, variable)) =
                    infer::nested_variable_failure(self, args, method.owner, receiver.ty(), method.method, known)
            {
                let mut clauses = WhereClauses::default();
                let declaration = Declaration(method.owner, Some(method.method));
                clauses.formals(self.classes, declaration);
                let fresh = Type::Variable(
                    format!("{}0.{variable}", crate::syntax::FRESH_VARIABLE).into(),
                    Type::Object("java/lang/Object".into()).into(),
                );
                let fresh = clauses.plain_fresh(self.classes, &fresh, 0, declaration);
                let mut names = crate::diagnostics::names::SimpleNames::new(true);
                names.add_class(self.classes, &method.owner.name);
                for ty in known.iter().chain(&method.params) {
                    names.add(self.classes, ty);
                }
                let mut printer = TypePrinter::new(self.classes).plain().names(&names);
                let reason = messages::text(
                    "compiler.misc.inferred.do.not.conform.to.lower.bounds",
                    &[&printer.print(&fresh), &printer.print(&known[index])],
                );
                let mut text = msg!(
                    "compiler.err.cant.apply.symbol",
                    messages::kind(false, "method"),
                    method.name,
                    printer.print_types(&method.params),
                    printer.print_types(known),
                    messages::kind(false, method.owner.diagnostic_kind()),
                    printer.class_name(&method.owner.name),
                    reason.replace('\n', "\n  ")
                );
                text.push_str(&clauses.render_plain(self.classes));
                self.plain_call_error(pos, text, "compiler.err.cant.apply.symbol")?;
                return Ok(true);
            }
            if self.pool.emitting
                && let RejectedCandidates::Overloads([method]) | RejectedCandidates::Selected(method) = candidates
                && let Some(known) = known
                && let Some((text, compact)) = infer::plain_wildcard_failure(self, method, receiver.ty(), known)
            {
                if compact {
                    let at = self.argument_position(0).unwrap_or(pos);
                    self.plain_call_error(at, text, "compiler.err.prob.found.req")?;
                } else {
                    self.plain_call_error(pos, text, "compiler.err.cant.apply.symbol")?;
                }
                return Ok(true);
            }
            let uninferred = |methods: &[Candidate<'a>]| {
                known.is_some_and(|known| {
                    let args: Vec<_> = args.iter().zip(known).map(|(e, t)| (e, Some(t))).collect();
                    let receiver = receiver.ty();
                    methods.iter().any(|m| {
                        infer::uninferred_argument_mismatch(self, m, receiver, &args).is_some()
                    })
                })
            };
            let plain = self.pool.emitting
                && match candidates {
                    RejectedCandidates::Explicit(..) => true,
                    RejectedCandidates::Overloads(methods) => {
                        methods.iter().any(|m| m.capture_mismatch.is_some()) || uninferred(methods)
                    }
                    _ => false,
                };
            if plain {
                let Some(arguments) = self.diagnostic_arguments(args, known, pos) else {
                    return Ok(false);
                };
                let Some(message) = self.inapplicable_message(
                    owner,
                    receiver,
                    candidates,
                    &arguments,
                    self.classes.compact_method_diagnostics,
                    None,
                    true,
                )?
                else {
                    return Ok(false);
                };
                let Some(text) = message.plain else {
                    return Ok(false);
                };
                let pos = if let Some(MismatchSite::Argument(i)) = message.argument {
                    self.argument_position(i).unwrap_or(pos)
                } else {
                    pos
                };
                self.classes
                    .plain_attr_error(pos, text, || format!("compiler.err.{}", message.text));
                return Ok(true);
            }
            if self.pool.emitting && self.classes.track_keys {
                let failed = self
                    .classes
                    .plain_failure
                    .borrow()
                    .as_ref()
                    .filter(|(_, message)| {
                        message.key.as_deref() == Some("compiler.err.prob.found.req")
                    })
                    .map(|(at, _)| *at);
                if failed.is_some_and(|at| args.iter().any(|arg| matches!(arg, Expr::Lambda(l) if (l.offset..=l.body_end).contains(&at))))
                    && let Some(arguments) = self.diagnostic_arguments(args, known, pos)
                    && let Some(message) = self.inapplicable_message(owner, receiver, candidates, &arguments, false, None, true)?
                    && let Some((_, failure)) = self.classes.plain_failure.borrow_mut().as_mut()
                {
                    let raw = format!("compiler.err.{}", message.text);
                    failure.key = crate::diagnostics::keys::Message::raw_key(&raw).map(Into::into);
                }
            }
            return Ok(false);
        }
        let mut branch_errors = vec![];
        for arg in args
            .iter()
            .filter(|arg| matches!(arg, Expr::Conditional(..) | Expr::Switch(_)))
        {
            let mut pool = Pool::default();
            let mut probe = self.type_probe(&mut pool);
            probe.diagnostics = Some(&mut branch_errors);
            let _ = probe.invocation_expr(arg, CallContext::Infer);
        }
        branch_errors.retain(|error| matches!(error.kind, BodyError::VoidNotAllowed));
        if !branch_errors.is_empty() {
            self.diagnostics
                .as_deref_mut()
                .unwrap()
                .append(&mut branch_errors);
            return Ok(true);
        }
        let Some(mut arguments) = self.diagnostic_arguments(args, known, pos) else {
            // javac names no argument for a diamond with several candidates.
            if matches!(receiver, ReceiverType::Diamond(_))
                && matches!(candidates, RejectedCandidates::Overloads(methods) if methods.len() > 1)
                && args.iter().any(|arg| infer::ambiguous_allocation(self, arg))
            {
                let name = TypePrinter::new(self.classes).class_name(&owner.name);
                let message = format!("compiler.err.cant.apply.diamond: (compiler.misc.diamond: {name}), null");
                self.case_error(pos, BodyError::Invocation(message))?;
                self.diagnose_argument_expressions(args, false);
                return Ok(true);
            }
            return Ok(false);
        };
        if let Some((index, _)) = raw_failure {
            arguments[index].invalid_raw_target = true;
        }
        let mut void_argument = false;
        for argument in &arguments {
            if argument.ty == Some(Type::Void)
                && let Some(Expr::Call(_, _, _, _, Some(site))) = argument.expr
            {
                self.attribution_error(site.arguments, BodyError::VoidNotAllowed);
                void_argument = true;
            }
        }
        if void_argument || recovery.is_some_and(|errors| errors.failed_value) {
            return Ok(true);
        }
        let methods = match &candidates {
            RejectedCandidates::Selected(method) => std::slice::from_ref(*method),
            RejectedCandidates::Overloads(methods) | RejectedCandidates::Explicit(methods, _) => {
                *methods
            }
            _ => &[],
        };
        let compact = self.classes.compact_method_diagnostics;
        let Some(message) = self
            .inapplicable_message(owner, receiver, candidates, &arguments, compact, None, true)?
        else {
            return Ok(false);
        };
        for offset in arguments
            .iter()
            .filter_map(|arg| arg.incompatible_block.get())
        {
            self.case_error(offset, BodyError::IncompatibleLambdaBlock)?;
        }
        let pos = match message.argument {
            Some(MismatchSite::Argument(index)) => self.argument_position(index).unwrap_or(pos),
            Some(MismatchSite::Branch(offset) | MismatchSite::LambdaResult(offset)) => offset,
            Some(MismatchSite::Parens | MismatchSite::GenericLambda { .. }) => {
                self.call_parens.last().copied().flatten().unwrap_or(pos)
            }
            Some(MismatchSite::Call) | None => pos,
        };
        if message.compressed {
            self.classes.compressed_diagnostics.set(true);
        }
        let error = match message.text {
            InvocationDiagnostic::Inference { reason, clauses } => {
                BodyError::TargetMismatch {
                    site: pos,
                    order: pos,
                    reason,
                    clauses,
                }
            }
            InvocationDiagnostic::Message(text) => {
                let raw = format!("compiler.err.{text}");
                if message.compressed {
                    BodyError::RewrittenInvocation(raw)
                } else {
                    BodyError::Invocation(raw)
                }
            }
        };
        let mut error = BodyDiagnostic { offset: pos, kind: error };
        // The variables of a rejection by inference are already instantiated.
        let instantiated = matches!(methods, [method] if method.driver_inapplicable.is_some());
        if instantiated
            || !matches!(&error.kind, BodyError::Invocation(text) if mentions_variables(text))
        {
            self.compact_error(args, None, &mut error);
        }
        self.case_error(error.offset, error.kind)?;
        if self.trace_resolution && methods.len() > 1 {
            for arg in args {
                if let Expr::Lambda(lambda) = arg {
                    let mut pool = Pool::default();
                    let mut probe = self.type_probe(&mut pool);
                    probe.probing_types = false;
                    probe.trace_resolution = true;
                    let mut discard = vec![];
                    probe.diagnostics = Some(&mut discard);
                    probe.recover_lambda_body(lambda, &[]);
                }
            }
        }
        if let [method] = methods {
            for (i, arg) in args.iter().enumerate().rev() {
                if let Expr::Lambda(lambda) = arg
                    && let Some(target) = method.functional_parameter(i)
                    && let Ok((_, params, _)) = self.functional_signature(target)
                    && params.len() != lambda.params.len()
                {
                    self.recover_lambda_body(lambda, &params);
                }
            }
        }
        if !methods.is_empty() {
            self.report_branch_resolution_errors(args, methods);
        }
        // A sole candidate applicable by JLS 18.5.1 fails in invocation type inference, which
        // attributes its implicit lambdas first.
        let inferred = matches!(methods, [method] if method.generic())
            && args.iter().all(|arg| {
                !matches!(arg, Expr::Lambda(lambda)
                    if lambda.params.is_empty() || !lambda.explicit_types.is_empty())
            })
            && args.iter().any(|arg| matches!(arg, Expr::Lambda(_)))
            && [infer::Phase::Strict, infer::Phase::Loose]
                .into_iter()
                .any(|phase| {
                    infer::applicable(self, &methods[0], receiver.ty(), args, phase) == Some(true)
                });
        if let Some(recovery) = recovery.filter(|_| !inferred) {
            recovery.finish(
                self.diagnostics.as_deref_mut().unwrap(),
                ArgumentOrder::Reverse,
            );
        }
        Ok(true)
    }

    fn report_branch_resolution_errors(&mut self, args: &[Expr], methods: &[Candidate]) {
        let mut errors = vec![];
        let mut check = |arg: &Expr, target: Option<&Type>| {
            if !matches!(arg, Expr::Conditional(..) | Expr::Switch(_)) {
                return;
            }
            let mut pool = Pool::default();
            let mut probe = self.type_probe(&mut pool);
            probe.probing_types = false;
            probe.diagnostics = Some(&mut errors);
            if let Some(target) = target {
                let _ = probe.checked_expr(arg, target);
            } else {
                let _ = probe.invocation_expr(arg, CallContext::Infer);
            }
        };
        if let [method] = methods {
            for (i, arg) in args.iter().enumerate().rev() {
                check(arg, method.functional_parameter(i));
            }
        } else {
            for arg in args {
                check(arg, None);
            }
        }
        errors.retain(|err| {
            matches!(&err.kind, BodyError::Invocation(text)
                if text.starts_with("compiler.err.cant.resolve.location: kindname.variable,")
                    || text.starts_with("compiler.err.cant.resolve: kindname.variable,")
                    || text.starts_with("compiler.err.invalid.mref:"))
        });
        self.diagnostics.as_deref_mut().unwrap().append(&mut errors);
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
                ty: Some(ty.clone()),
                ..Default::default()
            })
            .collect::<Vec<_>>();
        Ok(self
            .inapplicable_message(
                owner,
                ReceiverType::Explicit(Some(receiver)),
                if let Some(raw) = self.raw_constructor(receiver, owner) {
                    RejectedCandidates::RawConstructorReference(raw)
                } else {
                    RejectedCandidates::Constructors { diamond }
                },
                &arguments,
                false,
                None,
                false,
            )?
            .map(|message| {
                format!(
                    "(compiler.misc.invalid.mref: kindname.constructor, (compiler.misc.{}))",
                    message.text
                )
            }))
    }

    fn selected(text: String, reason: &Inapplicable, compact: bool) -> InapplicableMessage {
        if let Some((MismatchSite::Parens, why)) = &reason.mismatch {
            return InapplicableMessage {
                text: InvocationDiagnostic::Inference {
                    reason: why.clone(),
                    clauses: String::new(),
                },
                plain: None,
                argument: Some(MismatchSite::Parens),
                compressed: false,
            };
        }
        let mut message = InapplicableMessage::single(text, reason, compact);
        if reason.deferred && !message.compressed {
            message.argument = Some(MismatchSite::Parens);
        }
        message
    }

    /// Why no method fits a method reference. javac lists all functional parameters, including the
    /// receiver for an unbound lookup.
    pub(in crate::compile) fn reference_inapplicable(
        &self,
        (owner, receiver): (&'a Class, &Type),
        raw_qualifier: bool,
        candidates: &[Candidate<'a>],
        (name, explicit): (&str, Option<&[Type]>),
        args: &[Type],
        shown: &str,
    ) -> Result<Option<InapplicableMessage>> {
        let all;
        let candidates = if candidates.is_empty() {
            all =
                self.call_candidates(owner, Some(receiver), name, None, MethodAccess::Reference)?;
            &all
        } else {
            candidates
        };
        let arguments = args
            .iter()
            .map(|ty| Argument {
                expr: None,
                ty: Some(ty.clone()),
                ..Default::default()
            })
            .collect::<Vec<_>>();
        let shown = if shown.is_empty() {
            "compiler.misc.no.args"
        } else {
            shown
        };
        let compact = self.classes.compact_method_diagnostics;
        self.inapplicable_message(
            owner,
            ReceiverType::Explicit(Some(receiver)),
            if !self.reference_site_accessible(owner, receiver)? {
                RejectedCandidates::InaccessibleReceiver(candidates, explicit)
            } else if let Some(types) = explicit {
                RejectedCandidates::Explicit(candidates, types)
            } else if raw_qualifier {
                RejectedCandidates::RawMethodReference(candidates)
            } else {
                RejectedCandidates::Overloads(candidates)
            },
            &arguments,
            compact,
            Some(shown),
            false,
        )
    }

    fn explicit_argument_reason(
        &self,
        error: generics::ExplicitArgumentError,
        method: &Candidate<'_>,
        receiver: Option<&Type>,
        types: &[Type],
    ) -> Option<(String, Option<String>)> {
        let plain = self.diagnostics.is_none();
        Some(match error {
            generics::ExplicitArgumentError::Count(arity) => (
                format!("(compiler.misc.wrong.number.type.args: {arity})"),
                plain.then(|| msg!("compiler.misc.wrong.number.type.args", arity)),
            ),
            generics::ExplicitArgumentError::Bounds(i) => {
                let bounds = generics::explicit_bounds(self.classes, receiver, method, types, i)?;
                let mut raw = TypePrinter::new(self.classes);
                (
                    format!(
                        "(compiler.misc.explicit.param.do.not.conform.to.bounds: {}, {})",
                        raw.print(&types[i]),
                        raw.print_types(&bounds)
                    ),
                    plain.then(|| {
                        let mut p = TypePrinter::new(self.classes).qualified(false);
                        msg!(
                            "compiler.misc.explicit.param.do.not.conform.to.bounds",
                            p.print(&types[i]),
                            p.print_types(&bounds)
                        )
                    }),
                )
            }
            generics::ExplicitArgumentError::Signature => return None,
        })
    }

    fn order_rejected_methods(
        &self,
        owner: &'a Class,
        receiver: Option<&Type>,
        methods: &mut [Candidate<'a>],
    ) -> Result<()> {
        let Some(first) = methods.first() else {
            return Ok(());
        };
        if methods.iter().any(|m| !std::ptr::eq(m.owner, first.owner)) {
            let supers = self.classes.superclasses(&owner.name)?;
            let (interfaces, default_only) =
                types::interface_closure(owner, &supers, self.classes)?;
            let mut defaults: HashSet<_> = interfaces[default_only.unwrap_or(interfaces.len())..]
                .iter()
                .map(|c| c.name.as_str())
                .collect();
            let bounds = receiver.and_then(Type::intersection_bounds);
            if let Some(bounds) = bounds {
                let mut pending = bounds.to_vec();
                while let Some(bound) = pending.pop() {
                    if let Some(nested) = bound.intersection_bounds() {
                        pending.extend_from_slice(nested);
                        continue;
                    }
                    let interface = self.object(bound)?;
                    if interface.flags & INTERFACE != 0 {
                        defaults.remove(interface.name.as_str());
                        for parent in types::interfaces(interface, &[], self.classes)? {
                            defaults.remove(parent.name.as_str());
                        }
                    }
                }
            }
            let mut ranks = HashMap::default();
            methods.sort_by_cached_key(|m| {
                let phase = if bounds.is_none()
                    && owner.flags & INTERFACE != 0
                    && m.owner.name == "java/lang/Object"
                {
                    0
                } else if bounds.is_none() && m.owner.name == owner.name {
                    4
                } else if m.owner.flags & INTERFACE == 0 {
                    3
                } else if defaults.contains(m.owner.name.as_str()) {
                    1
                } else {
                    2
                };
                (
                    phase,
                    types::hierarchy_rank(self.classes, &m.owner.name, &mut ranks),
                    std::cmp::Reverse(self.classes.qualified_name(&m.owner.name)),
                )
            });
        }
        Ok(())
    }

    fn diamond_message(
        &self,
        owner: &'a Class,
        receiver: Option<&Type>,
        alternatives: &[Candidate<'a>],
        arguments: &[Argument],
        compact: bool,
        with_where: bool,
    ) -> Result<Option<InapplicableMessage>> {
        let name = TypePrinter::new(self.classes).class_name(&owner.name);
        let diamond = format!("(compiler.misc.diamond: {name})");
        if alternatives.len() > 1 {
            return Ok(Some(InapplicableMessage::verbose(format!(
                "cant.apply.diamond: {diamond}, null"
            ))));
        }
        if let [method] = alternatives
            && let Some(types) = arguments
                .iter()
                .map(|a| Some((a.ty.as_ref()?, a.expr)))
                .collect::<Option<Vec<_>>>()
            && let Some(error) = infer::applicability_error(
                self,
                owner,
                receiver,
                method,
                &types,
                infer::InferenceSite::Diamond,
            )
        {
            let mut clauses = WhereClauses::default();
            if with_where {
                clauses.formals(self.classes, Declaration(owner, None));
                clauses.formals(self.classes, Declaration(owner, Some(method.method)));
            }
            let reason = match error {
                infer::ApplicabilityError::Reason(reason) => Inapplicable::from(reason),
                infer::ApplicabilityError::Argument {
                    index,
                    formal,
                    variables,
                    varargs,
                    proper,
                } => {
                    let arg = &arguments[index];
                    if with_where {
                        if let Some(actual) = &arg.ty {
                            clauses.visit(
                                self.classes,
                                &shown_argument(actual),
                                Declaration(self.class, Some(self.lexical_method)),
                            );
                        }
                        clauses.visit(
                            self.classes,
                            &formal,
                            Declaration(owner, Some(method.method)),
                        );
                    }
                    let Some((site, why)) = self.argument_mismatch(index, arg, &formal)? else {
                        return Ok(None);
                    };
                    let key = if varargs {
                        "varargs.argument.mismatch"
                    } else {
                        "no.conforming.assignment.exists"
                    };
                    let reason = format!("(compiler.misc.infer.{key}: {variables}, {why})");
                    let mismatch = if compact && proper && !varargs {
                        let short = if matches!(site, MismatchSite::Argument(_)) {
                            self.compact_argument_reason(
                                index, arg, &formal, method, why, with_where,
                            )?
                        } else {
                            why
                        };
                        Some((site, short))
                    } else {
                        None
                    };
                    Inapplicable {
                        mismatch,
                        ..Inapplicable::from(reason)
                    }
                }
            };
            let verbose = format!("cant.apply.diamond.1: {diamond}, {}", reason.reason);
            let mut message = InapplicableMessage::single(verbose, &reason, compact);
            if with_where && !message.compressed {
                message.text.append_clauses(clauses.render(self.classes));
            }
            return Ok(Some(message));
        }
        Ok(None)
    }

    fn inapplicable_message(
        &self,
        owner: &'a Class,
        receiver_type: ReceiverType,
        candidates: RejectedCandidates<'_, 'a>,
        arguments: &[Argument],
        compact: bool,
        shown: Option<&str>,
        top_level: bool,
    ) -> Result<Option<InapplicableMessage>> {
        let receiver = receiver_type.ty();
        let raw = match candidates {
            RejectedCandidates::RawConstructorReference(raw) => Some(raw),
            _ => None,
        };
        let raw_constructor = raw == Some(references::RawConstructor::Infer);
        let explicit = match candidates {
            RejectedCandidates::Explicit(_, args) => Some(args),
            RejectedCandidates::InaccessibleReceiver(_, args) => args,
            _ => None,
        };
        let inaccessible_receiver =
            matches!(candidates, RejectedCandidates::InaccessibleReceiver(..));
        let inaccessible =
            inaccessible_receiver || matches!(candidates, RejectedCandidates::Inaccessible(_));
        let (attempted, method_name, imported, diamond) = match candidates {
            RejectedCandidates::Selected(m) => {
                (std::slice::from_ref(m), m.name.as_str(), m.imported, false)
            }
            RejectedCandidates::Overloads(methods)
            | RejectedCandidates::RawMethodReference(methods)
            | RejectedCandidates::Explicit(methods, _)
            | RejectedCandidates::InaccessibleReceiver(methods, _)
            | RejectedCandidates::Inaccessible(methods) => {
                let Some(first) = methods.first() else {
                    return Ok(None);
                };
                (methods, first.name.as_str(), first.imported, false)
            }
            RejectedCandidates::Constructors { diamond } => (&[][..], "<init>", false, diamond),
            RejectedCandidates::RawConstructorReference(_) => (&[][..], "<init>", false, true),
        };
        let constructor = method_name == "<init>";
        let kind = if constructor { "constructor" } else { "method" };
        let qualified = self.classes.display_name(&owner.name, true);
        let name = if constructor {
            qualified.rsplit('.').next().unwrap()
        } else {
            method_name
        };
        let alternatives = if inaccessible_receiver
            || matches!(candidates, RejectedCandidates::Selected(_))
        {
            attempted.to_vec()
        } else if constructor {
            let mut methods =
                self.lookup_class_methods_from(Some(owner), owner, receiver, method_name, None)?;
            // Like the resolved candidates, a raw allocation erases the constructors.
            if !diamond
                && owner.signature.as_ref().is_some_and(|s| s.starts_with('<'))
                && match receiver {
                    None => true,
                    Some(ty) => matches!(
                        types::as_super(self.classes, ty, &owner.name)?,
                        Some(Type::Object(_))
                    ),
                }
            {
                for method in &mut methods {
                    method.erase();
                }
            }
            methods
        } else if inaccessible {
            self.inaccessible_call_candidates(owner, receiver, method_name)?
        } else if imported {
            let mut methods = self.imported_methods(method_name, None)?;
            methods.sort_by_key(|m| std::ptr::eq(m.owner, m.qualifier));
            methods
        } else {
            // javac's findMethod checks applicability before access, so inherited members
            // that are not accessible are listed too.
            let package = |name: &str| name.rsplit_once('/').map_or("", |(p, _)| p).to_owned();
            let mut methods: Vec<_> = self
                .call_candidates(owner, receiver, method_name, None, MethodAccess::All)?
                .into_iter()
                .filter(|m| {
                    std::ptr::eq(m.owner, owner)
                        || m.flags & PRIVATE == 0
                            && (m.flags & (PUBLIC | PROTECTED) != 0
                                || package(&m.owner.name) == package(&owner.name))
                })
                .collect();
            for m in attempted {
                if !methods.iter().any(|d| std::ptr::eq(m.method, d.method)) {
                    methods.push(m.clone());
                }
            }
            self.order_rejected_methods(owner, receiver, &mut methods)?;
            methods
        };
        let with_where = top_level && self.classes.where_clauses.get();
        let caller = Declaration(self.class, Some(self.lexical_method));
        let member_scope = |m: &Candidate<'a>, name: &str| {
            let declared = Declaration(m.owner, Some(m.method));
            if let ReceiverType::Explicit(Some(receiver)) = receiver_type
                && !m
                    .binary_signature
                    .as_deref()
                    .and_then(crate::signature::formals)
                    .is_some_and(|(vars, _)| vars.iter().any(|(v, _)| *v == name))
                && crate::diagnostics::names::mentions_variable(receiver, name)
            {
                caller
            } else {
                declared
            }
        };
        let failed_capture = |m: &Candidate| {
            attempted
                .iter()
                .find(|a| std::ptr::eq(a.method, m.method))?
                .capture_mismatch
                .as_deref()
        };
        let failed_capture_candidate = attempted.iter().any(|m| m.capture_mismatch.is_some());
        let deferred_display = |arg: &Argument| {
            matches!(arg.display, Some(ArgumentDisplay::Text(_)))
                && (failed_capture_candidate || matches!(arg.expr, Some(Expr::Conditional(..))))
        };
        let mut clauses = WhereClauses::default();
        let rich = with_where || top_level && self.classes.disambiguate_tvars.get();
        if rich {
            let single = alternatives.len() == 1;
            if single {
                let m = &alternatives[0];
                for param in &m.params {
                    clauses.visit_in(self.classes, param, &|name| member_scope(m, name));
                }
            }
            for arg in arguments
                .iter()
                .filter(|arg| !deferred_display(arg))
                .filter_map(Argument::argument_list_type)
            {
                clauses.visit(self.classes, arg, caller);
            }

            for m in &alternatives {
                let declared = Declaration(m.owner, Some(m.method));
                if single {
                    clauses.visit(
                        self.classes,
                        &types::instance_type(self.classes, m.owner)?,
                        Declaration(m.owner, None),
                    );
                }
                if let Some(failure) = failed_capture(m) {
                    for ty in &failure.variables {
                        clauses.visit(self.classes, ty, declared);
                    }
                }
                clauses.formals(self.classes, declared);
                if !single {
                    for param in &m.params {
                        clauses.visit_in(self.classes, param, &|name| member_scope(m, name));
                    }
                }
            }
        }
        if rich {
            for error in arguments.iter().filter_map(|arg| arg.inference.as_ref()) {
                error.collect(self.classes, &mut clauses);
            }
        }
        let _names = crate::diagnostics::names::NameScope::enter(self.classes, |names| {
            if !compact && let [method] = alternatives.as_slice() {
                for param in &method.params {
                    names.add(self.classes, param);
                }
            }
            let before = names.capture_count();
            for arg in arguments {
                let shown = match &arg.display {
                    _ if deferred_display(arg) => None,
                    Some(ArgumentDisplay::Standalone(ty)) => Some(ty),
                    _ => arg.argument_list_type(),
                };
                if let Some(ty) = shown {
                    names.add(self.classes, ty);
                }
            }
            // A reference displays the original descriptor arguments. Its
            // internal captures are first seen in the reason for rejection.
            if shown.is_some() {
                names.truncate_captures(before);
            }

            let visible = |m: &Candidate<'_>| {
                m.generic() && !m.fixed_parameters
                    || m.parameters_for(arguments.len(), m.flags & VARARGS != 0)
                        .is_ok_and(|params| params.is_some())
            };
            let filter = compact && alternatives.iter().any(visible);
            for declaration in &alternatives {
                if !filter || visible(declaration) {
                    if let Some(failure) = failed_capture(declaration) {
                        for ty in &failure.variables {
                            names.add(self.classes, ty);
                        }
                    }
                    declaration.collect_diagnostic_names(self.classes, names);
                }
            }
            if self.classes.disambiguate_tvars.get() {
                names.variables = clauses.labels();
            }
            if with_where {
                names.where_captures(clauses.captures());
            }
        });
        if matches!(receiver_type, ReceiverType::Diamond(_))
            && let Some(message) = self.diamond_message(
                owner,
                receiver,
                &alternatives,
                arguments,
                compact,
                with_where,
            )?
        {
            return Ok(Some(message));
        }
        // javac's enum constructors have no name and ordinal parameters.
        let hidden = if constructor && owner.flags & ENUM != 0 {
            2
        } else {
            0
        };
        let shown_arguments = &arguments[hidden.min(arguments.len())..];
        let actual = match shown {
            Some(shown) => shown.to_string(),
            None if shown_arguments.is_empty() => "compiler.misc.no.args".into(),
            None => {
                let _scope = clauses.scope(self.classes, caller);
                argument_types(&mut TypePrinter::new(self.classes), shown_arguments)
            }
        };
        let mut details = Vec::new();
        let mut plain_details = Vec::new();
        let mut uninferred = Vec::new();
        let types: Option<Vec<Type>> = arguments.iter().map(|a| a.ty.clone()).collect();
        let mut last_strict_access = false;
        let mut deferred_access = false;
        for declaration in &alternatives {
            let selected = attempted
                .iter()
                .find(|m| std::ptr::eq(m.method, declaration.method));
            let mut inferred;
            let m = if let Some(m) = selected.filter(|_| !inaccessible_receiver) {
                m
            } else if let (Some(raw), Some(types)) = (raw, &types) {
                inferred = declaration.clone();
                raw.instantiate(self.classes, receiver, &mut inferred, types);
                &inferred
            } else if (constructor || inaccessible_receiver && explicit.is_none())
                && declaration.generic()
                && let Some(types) = &types
                && let Some(call) = infer::from_arguments(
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
                .filter(|ts| (constructor || inaccessible) && ts.len() == m.params.len())
            {
                let strict = self.compatible(ts, &m.params, false)?;
                (
                    strict,
                    strict || m.flags & VARARGS != 0 && self.compatible(ts, &m.params, true)?,
                )
            } else {
                (false, false)
            };
            let mut applied;
            let mut explicit_reason = None;
            let mut plain_reason = None;
            let m = if let Some(types) = explicit {
                applied = m.clone();
                match generics::explicit_arguments(self.classes, receiver, &mut applied, types) {
                    Ok(()) => &applied,
                    Err(error) => {
                        let Some((raw, plain)) =
                            self.explicit_argument_reason(error, m, receiver, types)
                        else {
                            return Ok(None);
                        };
                        explicit_reason = Some(raw);
                        plain_reason = plain;
                        m
                    }
                }
            } else {
                m
            };
            if self.diagnostics.is_none()
                && let Some(failure) = &m.capture_mismatch
            {
                let mut p = TypePrinter::new(self.classes).plain();
                let types = msg!(
                    "compiler.misc.inconvertible.types",
                    p.print(&failure.actual),
                    p.print(&failure.formal)
                );
                plain_reason = Some(msg!(
                    "compiler.misc.infer.no.conforming.assignment.exists",
                    p.print_types(&failure.variables),
                    types
                ));
            }
            let noargs = explicit_reason.is_some();
            let reason = if let Some(reason) = explicit_reason {
                Some(Inapplicable::from(reason))
            } else if fixed {
                None
            } else {
                // The reason names the type variables of its generic candidate.
                let _names = m.generic().then(|| {
                    clauses.call_scope_for(self.classes, &|name| member_scope(m, name), Some(caller))
                });
                self.applicability_reason(
                    m,
                    receiver,
                    arguments,
                    &mut clauses,
                    raw_constructor,
                    alternatives.len() > 1,
                    compact,
                    with_where,
                )?
            };
            // A raw unbound reference uses the first descriptor argument
            // for lookup, but shows the erased declaration in diagnostics.
            let declared = if raw.is_some()
                || matches!(candidates, RejectedCandidates::RawMethodReference(_))
                    && declaration.flags & STATIC == 0
            {
                Some(declaration.declared_params())
            } else if matches!(receiver_type, ReceiverType::Lexical(_))
                && declaration.flags & PRIVATE != 0
                && !declaration.generic()
                && !std::ptr::eq(self.class, declaration.owner)
            {
                // javac's logResolveError shows the method as a member of the enclosing class.
                generics::member_signature(
                    self.classes,
                    declaration.owner,
                    &self.class.declaration_type(),
                    declaration.method,
                )?
                .map(|(params, _)| params)
            } else if declaration.generic() && !declaration.raw_receiver {
                declaration.declared_parameters(self.classes, receiver)?
            } else {
                None
            };
            let params = declared.as_deref().unwrap_or(&declaration.params);
            let params = &params[hidden.min(params.len())..];
            let declaring = TypePrinter::new(self.classes).class_name(&m.symbol_owner().name);
            let _method_names = clauses.scope_for(self.classes, &|name| member_scope(m, name));
            let symbol = crate::diagnostics::instantiated_method_symbol(
                self.classes,
                m,
                if constructor { &declaring } else { name },
                params,
            );
            drop(_method_names);
            let access = reason.is_none()
                && (inaccessible_receiver
                    || (inaccessible || constructor && selected.is_none())
                        && !self.classes.member_accessible(
                            self.class,
                            m.owner,
                            m.flags & !PROTECTED,
                        )?
                    || !constructor
                        && m.flags & PROTECTED == 0
                        && !self
                            .classes
                            .member_accessible(self.class, m.owner, m.flags)?
                    || !constructor
                        && !self.classes.protected_receiver_accessible(
                            m.access_from,
                            m.owner,
                            m.flags,
                            owner,
                        )?);
            let reason = if access {
                let mut access_symbol = crate::diagnostics::method_symbol(
                    self.classes,
                    m,
                    if constructor { &declaring } else { name },
                );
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
                let message = if inaccessible_receiver {
                    if matches!(receiver, Some(Type::Array(..))) && name == "clone" {
                        format!("not.def.access.class.intf.cant.access: {access_symbol}, Array")
                    } else {
                        crate::diagnostics::receiver_member(
                            self.classes,
                            &access_symbol,
                            &m.symbol_owner().name,
                            true,
                        ).trim_start_matches("compiler.err.").to_owned()
                    }
                } else if m.flags & (PRIVATE | PROTECTED) == 0 {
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
                let _scope = clauses.scope_for(self.classes, &|name| member_scope(m, name));
                let method = Declaration(m.owner, Some(m.method));
                notes::within(method, || print_types(self.classes, params))
            };
            let owner = Declaration(m.symbol_owner(), None);
            let _scope = clauses.scope(self.classes, Declaration(m.owner, None));
            let owner_type = types::instance_type(self.classes, m.symbol_owner())?;
            let owner_type =
                notes::within(owner, || TypePrinter::new(self.classes).print(&owner_type));
            let owner_kind = m.symbol_owner().diagnostic_kind();
            let single = if noargs {
                format!(
                    "cant.apply.symbol.noargs: kindname.{kind}, {name}, kindname.{owner_kind}, {owner_type}, {}",
                    reason.reason
                )
            } else {
                format!(
                    "cant.apply.symbol: kindname.{kind}, {name}, {formal}, {actual}, kindname.{owner_kind}, {owner_type}, {}",
                    reason.reason
                )
            };
            if alternatives.len() == 1 {
                let mut message = Self::selected(single, &reason, compact);
                if self.diagnostics.is_none() && reason.arity && explicit.is_none() {
                    let mut printer = TypePrinter::new(self.classes).qualified(false);
                    let owner_type = types::instance_type(self.classes, m.owner)?;
                    let owner_type = printer.print(&owner_type);
                    let required = printer.print_types(params);
                    let found = if arguments.is_empty() {
                        messages::text("compiler.misc.no.args", &[])
                    } else {
                        argument_types(&mut printer, arguments)
                    };
                    message.plain = Some(msg!(
                        "compiler.err.cant.apply.symbol",
                        messages::kind(false, kind),
                        name,
                        required,
                        found,
                        messages::kind(false, owner_kind),
                        owner_type,
                        msg!("compiler.misc.arg.length.mismatch")
                    ));
                } else if let Some(failure) = m
                    .capture_mismatch
                    .as_deref()
                    .filter(|_| compact && self.diagnostics.is_none())
                {
                    let mut printer = TypePrinter::new(self.classes).plain();
                    let types = msg!(
                        "compiler.misc.inconvertible.types",
                        printer.print(&failure.actual),
                        printer.print(&failure.formal)
                    );
                    message.plain = Some(msg!("compiler.err.prob.found.req", types));
                } else if let Some(why) = plain_reason {
                    let mut printer = TypePrinter::new(self.classes).qualified(false);
                    let owner_type = printer.print(&types::instance_type(self.classes, m.owner)?);
                    message.plain = Some(msg!(
                        "compiler.err.cant.apply.symbol.noargs",
                        messages::kind(false, kind),
                        name,
                        messages::kind(false, owner_kind),
                        owner_type,
                        why
                    ));
                }
                if with_where
                    && !noargs
                    && !matches!(message.argument, Some(MismatchSite::Argument(_)))
                {
                    let mut rendered = clauses.render(self.classes);
                    if let InvocationDiagnostic::Message(text) = &message.text
                        && let Some(why) = text
                            .strip_prefix("prob.found.req: (compiler.misc.incompatible.type.in.conditional: ")
                    {
                        rendered = mentioned_clauses(why, &rendered);
                    }
                    message.text.append_clauses(rendered);
                }
                return Ok(Some(message));
            }
            deferred_access = access && strict && !last_strict_access;
            last_strict_access = access && strict;
            let detail = format!(
                "(compiler.misc.inapplicable.method: kindname.{kind}, {declaring}, {symbol}, {})",
                reason.reason
            );
            if self.diagnostics.is_none()
                && let Some(failure) = self.uninferred_mismatch(m, receiver, arguments)
            {
                uninferred.push((Declaration(m.owner, Some(m.method)), failure));
            }
            if self.diagnostics.is_none()
                && (explicit.is_some() || reason.arity || failed_capture_candidate)
                && plain_reason.is_none()
            {
                if reason.arity {
                    plain_reason = Some(msg!("compiler.misc.arg.length.mismatch"));
                } else if let Some((MismatchSite::Argument(index), _)) = &reason.mismatch
                    && let Some(found) = arguments[*index].ty.as_ref()
                    && let Some(required) = m.params.get(*index)
                {
                    let mut p = TypePrinter::new(self.classes).qualified(false);
                    let types =
                        msg!("compiler.misc.inconvertible.types", p.print(found), p.print(required));
                    plain_reason = Some(msg!("compiler.misc.no.conforming.assignment.exists", types));
                }
            }
            if let Some(why) = plain_reason {
                let owner = TypePrinter::new(self.classes)
                    .qualified(false)
                    .class_name(&m.symbol_owner().name);
                plain_details.push(msg!(
                    "compiler.misc.inapplicable.method",
                    messages::kind(false, kind),
                    owner,
                    symbol,
                    why
                ));
            }
            details.push((detail, single, reason));
        }
        if details.is_empty() {
            return Ok(None);
        }
        // javac selects the sole structurally applicable candidate and reports its error.
        if let [(_, single, reason)] = details
            .iter()
            .filter(|(.., r)| r.deferred)
            .collect::<Vec<_>>()
            .as_slice()
        {
            return Ok(Some(Self::selected(single.clone(), reason, compact)));
        }
        // javac visits declarations in reverse and defers a lone access error until the next candidate.
        if deferred_access && details.len() >= 2 {
            let n = details.len();
            details.swap(n - 1, n - 2);
        }
        // Like javac's `filterCandidates`, compact diagnostics omit candidates with the wrong
        // arity.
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
        let plain = if uninferred.len() == details.len() && !compressed {
            self.plain_uninferred(kind, name, arguments, &uninferred)
        } else if plain_details.len() == details.len() && !compressed {
            let actual = if arguments.is_empty() {
                messages::text("compiler.misc.no.args", &[])
            } else {
                argument_types(
                    &mut TypePrinter::new(self.classes).qualified(false),
                    arguments,
                )
            };
            Some(messages::multiline(
                "compiler.err.cant.apply.symbols",
                &[&messages::kind(false, kind), &name, &actual],
                &plain_details,
            ))
        } else {
            None
        };
        let details: Vec<_> = details.into_iter().map(|(detail, ..)| detail).collect();
        Ok(Some(InapplicableMessage {
            plain,
            text: InvocationDiagnostic::Message(
                format!(
                    "cant.apply.symbols: kindname.{kind}, {name}, {actual},{{{}}}",
                    details.join(",")
                ) + &if with_where {
                    clauses.render(self.classes)
                } else {
                    String::new()
                },
            ),
            argument: None,
            compressed,
        }))
    }
}

/// Whether the capture of `ty` is a subtype of `ty`, in which wildcards can replace variables.
fn passes_itself(ty: &Type) -> bool {
    let wildcard = |t: &Type| matches!(t, Type::Wildcard | Type::Extends(_) | Type::Super(_));
    let wildcard_array = |t: &Type| {
        let mut element = t;
        while let Type::Array(inner, _) = element {
            element = inner;
        }
        wildcard(element)
    };
    match ty {
        Type::Parameterized(_, args) => args.iter().all(|arg| match arg {
            Type::Super(bound) => matches!(**bound, Type::Super(_)) || !wildcard_array(bound),
            Type::Extends(bound) => !matches!(**bound, Type::Array(..)) || !wildcard_array(bound),
            _ => true,
        }),
        Type::Member(outer, inner) => passes_itself(outer) && passes_itself(inner),
        _ => !wildcard_array(ty),
    }
}
