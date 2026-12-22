//! javac's `-XDfind=` analyzers suggest a lambda, diamond or `var` when it preserves the types.
use super::*;
use crate::lint::{Warning, WarningKind};
use crate::syntax::{Field, InvocationArgs, Lambda, LambdaBody, Stmt};

/// Visits expressions belonging directly to the statement. Like javac's analyzer, visits nested
/// block statements separately when they compile.
fn statement_exprs(stmt: &mut Statement, f: &mut dyn FnMut(&mut Expr)) {
    let mut each = |e: &mut Expr| visit(e, f);
    match &mut stmt.kind {
        Stmt::Assert(a, b) => {
            each(a);
            if let Some(b) = b {
                each(b);
            }
        }
        Stmt::Yield { value: v, .. } => each(&mut v.expr),
        Stmt::Synchronized(e, _, _)
        | Stmt::Resource(_, e, ..)
        | Stmt::Throw(e)
        | Stmt::Eval(e)
        | Stmt::DoWhile(_, e, _)
        | Stmt::If(e, ..)
        | Stmt::Loop(Some(e), ..) => each(e),
        Stmt::ForEach(_, e, _, _) => each(&mut e.expr),
        Stmt::Switch(s) => each(&mut s.selector),
        Stmt::Super(e, args) => {
            if let Some(e) = e {
                each(e);
            }
            args.values.iter_mut().for_each(each);
        }
        Stmt::This(args) => args.values.iter_mut().for_each(each),
        Stmt::Local(_, Some(e)) | Stmt::InitStatic(_, e) | Stmt::Return { value: Some(e), .. } => {
            each(&mut e.expr)
        }
        Stmt::Assign(a, b) => {
            each(a);
            each(&mut b.expr);
        }
        _ => {}
    }
}

/// Visits `expr` and its subexpressions, skipping lambdas and switch expression branches as javac
/// does.
fn visit(expr: &mut Expr, f: &mut dyn FnMut(&mut Expr)) {
    f(expr);
    let args = |a: &mut InvocationArgs, f: &mut dyn FnMut(&mut Expr)| {
        for v in &mut a.values {
            visit(v, f);
        }
    };
    match expr {
        Expr::Switch(s) => visit(&mut s.selector, f),
        Expr::ArrayInit(_, values, ..) => values.iter_mut().for_each(|v| visit(v, f)),
        Expr::NewArray(_, dims, _) => dims.iter_mut().for_each(|d| visit(&mut d.expr, f)),
        Expr::Anonymous(_, a) | Expr::EnumNew(a) | Expr::New(_, a, ..) => args(a, f),
        Expr::MemberNew(base, new) => {
            visit(base, f);
            args(&mut new.args, f);
        }
        Expr::ConstructorInvocation(target, a) => {
            if let ConstructorReceiver::Super(Some(base)) = target {
                visit(base, f);
            }
            args(a, f);
        }
        Expr::Index(a, b, _)
        | Expr::Compound(a, _, b, _)
        | Expr::And(a, b, _)
        | Expr::Or(a, b, _)
        | Expr::Compare(a, _, b, _)
        | Expr::Binary(a, _, b, ..) => {
            visit(a, f);
            visit(b, f);
        }
        Expr::InvalidWrite(target, rhs, _) => {
            visit(target, f);
            if let Some(rhs) = rhs {
                visit(rhs, f);
            }
        }
        Expr::Assign(a, b, _) => {
            visit(a, f);
            visit(&mut b.expr, f);
        }
        Expr::Conditional(a, b, c, _) => {
            visit(a, f);
            visit(b, f);
            visit(c, f);
        }
        Expr::MethodReference(e, ..)
        | Expr::InstanceOf(e, ..)
        | Expr::Matches(e, ..)
        | Expr::Increment(e, ..)
        | Expr::Unary(_, e, _)
        | Expr::ReferenceCast(_, e, ..)
        | Expr::TemplateProcessor { receiver: e, .. }
        | Expr::Field(e, ..) => visit(e, f),
        Expr::TemplateLiteral(_, values) => values.iter_mut().for_each(|v| visit(v, f)),
        Expr::Call(receiver, _, values, ..) => {
            if let Some(r) = receiver {
                visit(r, f);
            }
            values.iter_mut().for_each(|v| visit(v, f));
        }
        _ => {}
    }
}

/// Collects anonymous classes in `statements`. Returns `None` if they declare a local class.
fn nested_classes(statements: &[Statement], found: &mut Vec<String>) -> Option<()> {
    for stmt in statements {
        if matches!(stmt.kind, Stmt::LocalClass(_)) {
            return None;
        }
        let mut stmt = stmt.clone();
        statement_exprs(&mut stmt, &mut |e| {
            if let Expr::Anonymous(name, _) = e {
                found.push(name.clone());
            }
        });
        match &stmt.kind {
            Stmt::Synchronized(_, b, _)
            | Stmt::Resource(_, _, b, _)
            | Stmt::ForEach(_, _, b, _)
            | Stmt::Labeled(_, _, b)
            | Stmt::DoWhile(b, _, _)
            | Stmt::Locals(b)
            | Stmt::Block(b, _)
            | Stmt::For(b)
            | Stmt::StaticBlock(_, _, b)
            | Stmt::Try(b, _, _) => nested_classes(b, found)?,
            Stmt::Finally(a, b, _) | Stmt::Loop(_, a, b, _) | Stmt::If(_, a, b, _) => {
                nested_classes(a, found)?;
                nested_classes(b, found)?;
            }
            _ => {}
        }
    }
    Some(())
}

fn declared_names(statements: &[Statement], names: &mut HashSet<String>) {
    for stmt in statements {
        match &stmt.kind {
            Stmt::Local(local, _) | Stmt::ForEach(local, ..) | Stmt::Resource(Some(local), ..) => {
                names.insert(local.name.clone());
            }
            _ => {}
        }
        match &stmt.kind {
            Stmt::Synchronized(_, b, _)
            | Stmt::Resource(_, _, b, _)
            | Stmt::ForEach(_, _, b, _)
            | Stmt::Labeled(_, _, b)
            | Stmt::DoWhile(b, _, _)
            | Stmt::Locals(b)
            | Stmt::Block(b, _)
            | Stmt::For(b)
            | Stmt::Try(b, _, _) => declared_names(b, names),
            Stmt::Finally(a, b, _) | Stmt::Loop(_, a, b, _) | Stmt::If(_, a, b, _) => {
                declared_names(a, names);
                declared_names(b, names);
            }
            _ => {}
        }
    }
}

fn used_names(statements: &[Statement], names: &mut HashSet<String>) {
    for stmt in statements {
        let mut stmt = stmt.clone();
        statement_exprs(&mut stmt, &mut |e| {
            if let Expr::Name(name, _) = e {
                names.insert(name.clone());
            }
        });
        match &stmt.kind {
            Stmt::Synchronized(_, b, _)
            | Stmt::Resource(_, _, b, _)
            | Stmt::ForEach(_, _, b, _)
            | Stmt::Labeled(_, _, b)
            | Stmt::DoWhile(b, _, _)
            | Stmt::Locals(b)
            | Stmt::Block(b, _)
            | Stmt::For(b)
            | Stmt::Try(b, _, _) => used_names(b, names),
            Stmt::Finally(a, b, _) | Stmt::Loop(_, a, b, _) | Stmt::If(_, a, b, _) => {
                used_names(a, names);
                used_names(b, names);
            }
            _ => {}
        }
    }
}

/// State before a statement, used to recheck it after compilation. Its anonymous classes are then
/// complete and the probe cannot change them.
pub(super) struct Snapshot<'a> {
    locals: super::SharedVec<(String, Type)>,
    local_constants: HashMap<String, Literal>,
    catches: Vec<String>,
    finals: FinalAssignments,
    before_super: bool,
    initializing_field: Option<&'a Field>,
}

enum Rewrite {
    Diamond {
        args: usize,
        angle: usize,
        explicit: Type,
    },
    Anonymous {
        args: usize,
        angle: usize,
        class: String,
    },
    Lambda(String),
}

impl<'a> Context<'a, '_> {
    pub(super) fn analyzing(&self) -> bool {
        !self.probing_types && self.pool.emitting && self.classes.analyzers.any()
    }

    pub(super) fn snapshot(&self) -> Snapshot<'a> {
        Snapshot {
            locals: self.locals.clone(),
            local_constants: self.local_constants.clone(),
            catches: self.catches.clone(),
            finals: self.finals.clone(),
            before_super: self.before_super,
            initializing_field: self.initializing_field,
        }
    }

    fn analysis_probe<'b>(&'b self, before: &Snapshot<'a>, pool: &'b mut Pool) -> Context<'a, 'b> {
        let mut probe = self.type_probe(pool);
        // Probe caches use expression addresses as keys. Rewritten copies are released between
        // analyses.
        probe.probes = Default::default();
        probe.locals.clone_from(&before.locals);
        probe.local_constants.clone_from(&before.local_constants);
        probe.catches.clone_from(&before.catches);
        probe.finals.clone_from(&before.finals);
        probe.before_super = before.before_super;
        probe.initializing_field = before.initializing_field;
        probe
    }

    /// Runs after `stmt` compiles without errors, using the state from before the statement.
    pub(super) fn analyze(&self, stmt: &Statement, before: &Snapshot<'a>) {
        let analyzers = self.classes.analyzers;
        let level = self.classes.source_level;
        let kept = self.classes.warnings.borrow().len();
        let mut found = vec![];
        if analyzers.local && level >= 10 {
            self.analyze_local(stmt, before, &mut found);
        }
        let mut copy = stmt.clone();
        let mut rewrites = vec![];
        statement_exprs(&mut copy, &mut |e| match e {
            Expr::New(explicit @ Type::Parameterized(..), args, false, _) if analyzers.diamond => {
                if let Some(angle) = args.type_arguments {
                    rewrites.push(Rewrite::Diamond {
                        args: args.offset,
                        angle,
                        explicit: explicit.clone(),
                    });
                }
            }
            // Like javac, prefer diamond analysis when the anonymous class has type arguments.
            Expr::Anonymous(class, args) if analyzers.diamond && args.type_arguments.is_some() => {
                rewrites.push(Rewrite::Anonymous {
                    args: args.offset,
                    angle: args.type_arguments.unwrap(),
                    class: class.clone(),
                });
            }
            Expr::Anonymous(class, args) if analyzers.lambda && args.values.is_empty() => {
                rewrites.push(Rewrite::Lambda(class.clone()));
            }
            _ => {}
        });
        for rewrite in rewrites {
            let mut pool = Pool::default();
            let mut probe = self.analysis_probe(before, &mut pool);
            match rewrite {
                Rewrite::Diamond {
                    args,
                    angle,
                    explicit,
                } => {
                    let mut copy = stmt.clone();
                    statement_exprs(&mut copy, &mut |e| {
                        if let Expr::New(ty, a, diamond, _) = e
                            && a.offset == args
                            && let Some(name) = ty.class_name()
                        {
                            *ty = Type::Object(name.into_owned().into());
                            a.diamond = Some(angle);
                            a.type_arguments = None;
                            *diamond = true;
                        }
                    });
                    probe.observe = Some(args);
                    let observed = probe.statement(&copy).ok().and(probe.observed.take());
                    if observed.and_then(|t| self.resolve_unconstrained(t)) == Some(explicit) {
                        found.push((angle, WarningKind::RedundantDiamond));
                    }
                }
                Rewrite::Anonymous { args, angle, class } => {
                    // Diamond with an anonymous class requires Java 9. Inferring its arguments
                    // suffices because the body stays the same when they match the explicit ones.
                    let explicit = self
                        .classes
                        .get(&class)
                        .ok()
                        .and_then(|c| c.anonymous.as_ref()?.generic_parent.get());
                    if level < 9 || explicit.is_none() {
                        continue;
                    }
                    probe.observe = Some(args);
                    let observed = probe.statement(stmt).ok().and(probe.observed.take());
                    if observed
                        .and_then(|t| self.resolve_unconstrained(t))
                        .as_ref()
                        == explicit
                    {
                        found.push((angle, WarningKind::RedundantDiamond));
                    }
                }
                Rewrite::Lambda(class) => {
                    if let Some((body, lambda)) = self.lambda_rewrite(&class, stmt) {
                        let mut copy = stmt.clone();
                        let mut lambda = Some(lambda);
                        statement_exprs(&mut copy, &mut |e| {
                            if matches!(e, Expr::Anonymous(c, _) if *c == class)
                                && let Some(l) = lambda.take()
                            {
                                *e = Expr::Lambda(Box::new(l));
                            }
                        });
                        if probe.statement(&copy).is_ok() {
                            found.push((body, WarningKind::PotentialLambda));
                        }
                    }
                }
            }
        }
        let mut warnings = self.classes.warnings.borrow_mut();
        warnings.truncate(kept);
        warnings.extend(
            found
                .into_iter()
                .map(|(offset, kind)| Warning { offset, kind }),
        );
    }

    /// Ravac leaves unconstrained diamond arguments as `?`. Under JLS 18.4 they take their declared
    /// bound when it is a simple class type.
    fn resolve_unconstrained(&self, ty: Type) -> Option<Type> {
        let Type::Parameterized(name, mut args) = ty else {
            return Some(ty);
        };
        if args
            .iter()
            .any(|t| matches!(t, Type::Wildcard | Type::Extends(_) | Type::Super(_)))
        {
            let class = self.classes.get(&name).ok()?;
            let (params, _) = crate::signature::formals(class.signature.as_deref()?)?;
            for (arg, (_, bounds)) in args.iter_mut().zip(params) {
                let [bound] = bounds.as_slice() else {
                    return None;
                };
                let simple = bound.strip_prefix('L')?.strip_suffix(';')?;
                if simple.contains(['<', ';', '.']) {
                    return None;
                }
                let declared = Type::Object(simple.into());
                *arg = match std::mem::replace(arg, Type::Wildcard) {
                    Type::Wildcard => declared,
                    Type::Super(lower) => *lower,
                    Type::Extends(upper) if simple == "java/lang/Object" || *upper == declared => {
                        *upper
                    }
                    Type::Extends(_) => return None,
                    other => other,
                };
            }
        }
        Some(Type::Parameterized(name, args))
    }

    fn analyze_local(
        &self,
        stmt: &Statement,
        before: &Snapshot<'a>,
        found: &mut Vec<(usize, WarningKind)>,
    ) {
        // Locals in field initializers belong to the field. javac does not suggest `var` for them.
        if before.initializing_field.is_some()
            && !matches!(self.capture_context, CaptureKind::Lambda)
        {
            return;
        }
        let (local, init) = match &stmt.kind {
            Stmt::Local(local, Some(init)) => (local, &init.expr),
            Stmt::Resource(Some(local), init, ..) => (local, init),
            Stmt::ForEach(local, iterable, _, _) => {
                if let Some(declared) = &local.ty
                    && let Some(element) = self.element_type(&iterable.expr, before)
                    && types::upward(self.classes, element) == *declared
                {
                    found.push((local.name_offset, WarningKind::RedundantLocalType));
                }
                return;
            }
            _ => return,
        };
        let Some(declared) = &local.ty else { return };
        if local.name_in_initializer
            || matches!(
                init,
                Expr::ArrayInit(_, _, _, _, false, _)
                    | Expr::Lambda(_)
                    | Expr::MethodReference(..)
                    | Expr::Null
            )
        {
            return;
        }
        let mut pool = Pool::default();
        let Ok(ty) = self
            .analysis_probe(before, &mut pool)
            .invocation_expr(init, CallContext::LocalInitializer)
        else {
            return;
        };
        if matches!(ty, Type::Null | Type::Void) {
            return;
        }
        if types::upward(self.classes, ty) == *declared {
            found.push((local.name_offset, WarningKind::RedundantLocalType));
        }
    }

    fn element_type(&self, iterable: &Expr, before: &Snapshot<'a>) -> Option<Type> {
        let mut pool = Pool::default();
        match self.analysis_probe(before, &mut pool).expr(iterable).ok()? {
            Type::Array(element, _) => Some(*element),
            collection => {
                match types::as_super(self.classes, &collection, "java/lang/Iterable").ok()?? {
                    Type::Parameterized(_, mut args) if args.len() == 1 => {
                        Some(args.pop()?.read_type())
                    }
                    Type::Object(_) => Some(Type::Object("java/lang/Object".into())),
                    _ => None,
                }
            }
        }
    }

    /// Builds the lambda javac would try for an anonymous class implementing a single functional
    /// interface with one non-generic method.
    fn lambda_rewrite(&self, class: &str, stmt: &Statement) -> Option<(usize, Lambda)> {
        let anonymous = self.classes.get(class).ok()?;
        let body = anonymous.hierarchy_sites.as_ref()?.declaration;
        if anonymous.interfaces.len() != 1
            || anonymous
                .parent
                .as_deref()
                .is_some_and(|p| p != "java/lang/Object")
            || !anonymous.fields.is_empty()
            || !anonymous.initializer_blocks.is_empty()
            || !anonymous.nested.is_empty()
        {
            return None;
        }
        let mut methods = anonymous.methods.iter().filter(|m| m.name != "<init>");
        let method = methods.next()?;
        if methods.next().is_some()
            || method.flags & STATIC != 0
            || method
                .binary_signature
                .as_deref()
                .is_some_and(|s| s.starts_with('<'))
        {
            return None;
        }
        let interface = self.classes.get(&anonymous.interfaces[0]).ok()?;
        self.functional_method(interface, None).ok()?;
        // Member types inherited from the interface are in scope only inside the anonymous class.
        // Type names are already resolved, so the probe would miss their disappearance in a lambda.
        let mut nested = vec![];
        nested_classes(&method.body, &mut nested)?;
        let inherited = types::interfaces(interface, &[], self.classes).ok()?;
        for name in nested {
            let parent = self.classes.get(&name).ok()?.anonymous_parent();
            let owner = self.classes.get(parent).ok()?.enclosing.as_deref();
            if std::iter::once(interface)
                .chain(inherited.iter().copied())
                .any(|i| owner == Some(i.name.as_str()))
            {
                return None;
            }
        }
        // A local variable is visible in its initializer, preventing a lambda from declaring
        // another variable of the same name.
        if let Stmt::Local(local, _) = &stmt.kind {
            let mut declared: HashSet<String> =
                method.params.iter().map(|(n, _)| n.clone()).collect();
            declared_names(&method.body, &mut declared);
            if declared.contains(&local.name) {
                return None;
            }
        }
        let mut names = HashSet::from_iter(["this".to_owned()]);
        used_names(&method.body, &mut names);
        Some((
            body,
            Lambda {
                parameter_offsets: vec![body; method.params.len()],
                parameter_type_offsets: vec![body; method.params.len()],
                offset: body,
                statement_error: None,
                grouped_body: false,
                body_offset: body,
                body_end: body,
                parameter_annotations: vec![vec![]; method.params.len()],
                explicit_types: method.params.iter().map(|(_, t)| t.clone()).collect(),
                erroneous_parameters: vec![],
                params: method.params.iter().map(|(n, _)| n.clone()).collect(),
                unqualified_calls: Box::default(),
                names: names.into_iter().map(|name| (name, body)).collect(),
                body: LambdaBody::Block(method.body.to_vec()),
            },
        ))
    }
}

impl Context<'_, '_> {
    /// javac 21's `Lower` drops a dead branch with the classes it declares.
    pub(super) fn omit_dead_classes(&self, statements: &[Statement]) {
        let mut found = vec![];
        dead_classes(statements, &mut found);
        for name in found {
            let Ok(class) = self.classes.get(&name) else {
                continue;
            };
            if let Some(anon) = &class.anonymous {
                anon.omitted.set(true);
            } else if let Some(local) = &class.local {
                local.omitted.set(true);
            }
        }
    }

    /// `Lower` drops the operand a constant `&&` or `||` never reaches, in javac 24+ before
    /// `LambdaToMethod` moves its lambda bodies.
    pub(super) fn omit_dead_operand(&self, operand: &Expr) {
        self.omit_dead_statements(vec![Statement {
            offset: None,
            kind: Stmt::Eval(operand.clone()),
        }]);
    }

    pub(super) fn omit_dead_statements(&self, statements: Vec<Statement>) {
        let mut pending = vec![statements];
        while let Some(statements) = pending.pop() {
            self.omit_dead_classes(&statements);
            if self.classes.compiler_level < 24 {
                break;
            }
            let mut lambdas = vec![];
            collect_lambdas(&statements, &mut lambdas);
            pending.extend(lambdas.into_iter().map(|lambda| match lambda.body {
                LambdaBody::Value(value) => vec![Statement {
                    offset: None,
                    kind: Stmt::Eval(value.expr),
                }],
                LambdaBody::Block(body) => body,
            }));
        }
    }
}

/// Anonymous and local classes in `statements`, outside lambda bodies: `LambdaToMethod` moved
/// those to methods before `Lower`.
fn dead_classes(statements: &[Statement], found: &mut Vec<String>) {
    for stmt in statements {
        let mut stmt = stmt.clone();
        statement_exprs(&mut stmt, &mut |e| match e {
            Expr::Anonymous(name, _) => found.push(name.clone()),
            Expr::Switch(switch) => {
                for group in &switch.groups {
                    dead_classes(&group.body, found);
                }
            }
            _ => {}
        });
        match &stmt.kind {
            Stmt::LocalClass(name) => found.push(name.clone()),
            Stmt::Synchronized(_, b, _)
            | Stmt::Resource(_, _, b, _)
            | Stmt::ForEach(_, _, b, _)
            | Stmt::Labeled(_, _, b)
            | Stmt::DoWhile(b, _, _)
            | Stmt::Locals(b)
            | Stmt::Block(b, _)
            | Stmt::For(b)
            | Stmt::StaticBlock(_, _, b) => dead_classes(b, found),
            Stmt::Try(b, catches, _) => {
                dead_classes(b, found);
                for catch in catches {
                    dead_classes(&catch.body, found);
                }
            }
            Stmt::Finally(a, b, _) | Stmt::Loop(_, a, b, _) | Stmt::If(_, a, b, _) => {
                dead_classes(a, found);
                dead_classes(b, found);
            }
            Stmt::Switch(switch) => {
                for group in &switch.groups {
                    dead_classes(&group.body, found);
                }
            }
            _ => {}
        }
    }
}

fn collect_lambdas(statements: &[Statement], found: &mut Vec<Lambda>) {
    for stmt in statements {
        let mut stmt = stmt.clone();
        statement_exprs(&mut stmt, &mut |e| {
            if let Expr::Lambda(lambda) = e {
                found.push((**lambda).clone());
            }
        });
        match &stmt.kind {
            Stmt::Synchronized(_, b, _)
            | Stmt::Resource(_, _, b, _)
            | Stmt::ForEach(_, _, b, _)
            | Stmt::Labeled(_, _, b)
            | Stmt::DoWhile(b, _, _)
            | Stmt::Locals(b)
            | Stmt::Block(b, _)
            | Stmt::For(b)
            | Stmt::StaticBlock(_, _, b)
            | Stmt::Try(b, _, _) => collect_lambdas(b, found),
            Stmt::Finally(a, b, _) | Stmt::Loop(_, a, b, _) | Stmt::If(_, a, b, _) => {
                collect_lambdas(a, found);
                collect_lambdas(b, found);
            }
            _ => {}
        }
    }
}

/// javac's `Lower.noClassDefIn`: `statements` declare no local or anonymous class.
pub(super) fn declares_no_class(statements: &[Statement]) -> bool {
    !declares_class(statements, false)
}

/// Like [`declares_no_class`] for javac 24+, whose `Lower` still sees lambda bodies.
pub(super) fn declares_no_class_with_lambdas(statements: &[Statement]) -> bool {
    !declares_class(statements, true)
}

fn declares_class(statements: &[Statement], lambdas: bool) -> bool {
    statements.iter().any(|stmt| {
        let mut found = false;
        statement_exprs(&mut stmt.clone(), &mut |e| {
            found |= match e {
                Expr::Anonymous(..) => true,
                Expr::Switch(switch) => switch_declares_class(switch, lambdas),
                Expr::Lambda(lambda) if lambdas => match &lambda.body {
                    LambdaBody::Value(value) => expr_declares_class(&value.expr, lambdas),
                    LambdaBody::Block(body) => declares_class(body, lambdas),
                },
                _ => false,
            };
        });
        found
            || match &stmt.kind {
                Stmt::LocalClass(_) => true,
                Stmt::Synchronized(_, b, _)
                | Stmt::Resource(_, _, b, _)
                | Stmt::ForEach(_, _, b, _)
                | Stmt::Labeled(_, _, b)
                | Stmt::DoWhile(b, _, _)
                | Stmt::Locals(b)
                | Stmt::Block(b, _)
                | Stmt::For(b)
                | Stmt::StaticBlock(_, _, b) => declares_class(b, lambdas),
                Stmt::Try(b, catches, _) => {
                    declares_class(b, lambdas)
                        || catches.iter().any(|c| declares_class(&c.body, lambdas))
                }
                Stmt::Finally(a, b, _) | Stmt::Loop(_, a, b, _) | Stmt::If(_, a, b, _) => {
                    declares_class(a, lambdas) || declares_class(b, lambdas)
                }
                Stmt::Switch(switch) => switch_declares_class(switch, lambdas),
                _ => false,
            }
    })
}

fn switch_declares_class(switch: &Switch, lambdas: bool) -> bool {
    switch.groups.iter().any(|group| {
        declares_class(&group.body, lambdas)
            || group.guard.as_ref().is_some_and(|(guard, _)| expr_declares_class(guard, lambdas))
    })
}

fn expr_declares_class(expr: &Expr, lambdas: bool) -> bool {
    declares_class(&[Statement { offset: None, kind: Stmt::Eval(expr.clone()) }], lambdas)
}
