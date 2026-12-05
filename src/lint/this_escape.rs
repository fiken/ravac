use super::{Category, SourceWarnings, Warning, WarningKind};
use crate::classpath::Classes;
use crate::syntax::*;
use std::collections::{HashMap, HashSet};

#[derive(Default)]
pub(crate) struct Calls(HashMap<String, HashMap<(usize, bool), Target>>);

struct Target {
    owner: String,
    declaration: Option<usize>,
    flags: u16,
    constructor: bool,
}

impl Calls {
    pub fn record(
        &mut self,
        caller: &Class,
        site: usize,
        reference: bool,
        owner: &Class,
        method: &Method,
    ) {
        self.0.entry(caller.name.clone()).or_default().insert(
            (site, reference),
            Target {
                owner: owner.name.clone(),
                declaration: method.source_span.map(|s| s.name),
                flags: method.flags,
                constructor: method.name == "<init>",
            },
        );
    }

    fn get(&self, class: &Class, site: usize, reference: bool) -> Option<&Target> {
        self.0.get(&class.name)?.get(&(site, reference))
    }
}

const DIRECT: u8 = 1;
const INDIRECT: u8 = 2;

#[derive(Clone, Default)]
struct Frame<'a> {
    receiver: u8,
    outer: u8,
    locals: Vec<(&'a str, u8)>,
    result: u8,
    yielded: u8,
}

impl Frame<'_> {
    fn local(&mut self, name: &str) -> Option<&mut u8> {
        self.locals
            .iter_mut()
            .rev()
            .find(|(n, _)| *n == name)
            .map(|(_, r)| r)
    }
}

struct Analyzer<'a> {
    classes: &'a Classes<'a>,
    calls: &'a Calls,
    source: &'a SourceWarnings,
    host: &'a Class,
    class: &'a Class,
    frame: Frame<'a>,
    stack: Vec<usize>,
    active: HashSet<(usize, u8, u8, Vec<u8>)>,
    trace: Option<Vec<usize>>,
}

fn externally_extendable<'a>(mut class: &'a Class, classes: &'a Classes<'_>) -> bool {
    if class.flags & FINAL != 0 || matches!(class.sealing, Sealing::Sealed(_)) {
        return false;
    }
    loop {
        if class.flags & PUBLIC == 0 || class.local.is_some() || class.anonymous.is_some() {
            return false;
        }
        match class
            .enclosing
            .as_deref()
            .and_then(|n| classes.source_class(n))
        {
            Some(outer) => class = outer,
            None => return true,
        }
    }
}

pub(crate) fn check(
    units: &[Class],
    origins: &[usize],
    classes: &Classes<'_>,
    calls: &Calls,
    sources: &mut [SourceWarnings],
    hosts: &HashSet<&str>,
    exported: impl Fn(usize, &Class) -> bool,
) {
    let mut traces: HashMap<(usize, &str), Vec<Vec<usize>>> = HashMap::new();
    for (class, &file) in units.iter().zip(origins) {
        let Some(source) = sources.get(file) else {
            continue;
        };
        if !externally_extendable(class, classes) {
            continue;
        }
        if !exported(file, class) {
            continue;
        }
        let Ok(host) = classes.nest_host(class) else {
            continue;
        };
        let Some(span) = host.hierarchy_sites.as_ref() else {
            continue;
        };
        if !hosts.contains(host.name.as_str()) {
            continue;
        }
        let mut constructors = class
            .methods
            .iter()
            .filter(|m| {
                m.name == "<init>"
                    && m.flags & (PUBLIC | PROTECTED) != 0
                    && !source.is_suppressed(
                        Category::ThisEscape,
                        m.source_span.map_or(span.declaration, |s| s.name),
                    )
            })
            .peekable();
        if constructors.peek().is_none() {
            continue;
        }
        let traces = traces.entry((file, &host.name)).or_default();
        let mut a = Analyzer {
            classes,
            calls,
            source,
            host,
            class,
            frame: Default::default(),
            stack: vec![],
            active: HashSet::new(),
            trace: None,
        };
        for field in &class.fields {
            if field.flags & STATIC != 0
                || field
                    .offset
                    .is_some_and(|site| source.is_suppressed(Category::ThisEscape, site))
            {
                continue;
            }
            if let Some(init) = &field.initializer {
                a.start();
                a.expr(&init.expr);
                traces.extend(a.trace.take());
            }
        }
        for init in &class.initializer_blocks {
            a.start();
            a.statements(&init.body);
            traces.extend(a.trace.take());
        }
        for constructor in constructors {
            a.start();
            a.frame.locals.extend(
                constructor
                    .params
                    .iter()
                    .map(|(name, _)| (name.as_str(), 0)),
            );
            a.statements(&constructor.body);
            traces.extend(a.trace.take());
        }
    }
    for ((file, _), mut traces) in traces {
        for trace in &mut traces {
            trace.reverse()
        }
        traces.sort();
        let mut previous: &[usize] = &[];
        let mut order = 0;
        for trace in &traces {
            if !previous.is_empty() && trace.starts_with(previous) {
                continue;
            }
            previous = trace;
            for (i, &offset) in trace.iter().rev().enumerate() {
                sources[file].events.push(Warning {
                    offset,
                    kind: WarningKind::ThisEscape {
                        order,
                        location: i != 0,
                    },
                });
                order += 1;
            }
        }
    }
}

impl<'a> Analyzer<'a> {
    fn start(&mut self) {
        self.frame = Frame {
            receiver: DIRECT,
            ..Default::default()
        };
    }

    fn leak(&mut self, pos: usize) {
        if self.trace.is_none() {
            let mut trace = self.stack.clone();
            trace.push(pos);
            self.trace = Some(trace);
        }
    }

    fn closure(&mut self, run: impl FnOnce(&mut Self) -> u8) -> u8 {
        let frame = self.frame.clone();
        let old = self.trace.take();
        let leaks = run(self) != 0 || self.trace.is_some();
        self.trace = old;
        self.frame = frame;
        if leaks { INDIRECT } else { 0 }
    }

    fn invoke(
        &mut self,
        site: usize,
        target: Option<&'a Target>,
        receiver: u8,
        outer: u8,
        args: &'a [Expr],
        positions: &[usize],
    ) -> u8 {
        let target_class = target.and_then(|t| self.classes.source_class(&t.owner));
        if target.is_some_and(|t| t.owner == "java/lang/Object" && t.flags & FINAL != 0) {
            return 0;
        }
        let method = target.zip(target_class).and_then(|(t, c)| {
            if self.classes.nest_host(c).ok()?.name != self.host.name {
                return None;
            }
            if !t.constructor
                && t.flags & (STATIC | PRIVATE | FINAL) == 0
                && externally_extendable(c, self.classes)
            {
                return None;
            }
            c.methods
                .iter()
                .find(|m| {
                    m.source_span.map(|s| s.name) == t.declaration
                        && (t.declaration.is_some() || t.constructor && m.name == "<init>")
                })
                .map(|m| (c, m))
        });
        let receiver = if target.is_some_and(|t| t.flags & STATIC != 0) {
            0
        } else {
            receiver
        };
        if let Some((class, method)) = method {
            if method.name == "<init>"
                && method
                    .source_span
                    .is_some_and(|s| self.source.is_suppressed(Category::ThisEscape, s.name))
            {
                return 0;
            }
            let refs: Vec<u8> = args
                .iter()
                .take(method.params.len())
                .map(|a| self.expr(a))
                .collect();
            if receiver | outer == 0 && refs.iter().all(|r| *r == 0) {
                return 0;
            }
            let key = (site, receiver, outer, refs.clone());
            if !self.active.insert(key.clone()) {
                return 0;
            }
            let frame = Frame {
                receiver,
                outer,
                locals: method
                    .params
                    .iter()
                    .enumerate()
                    .map(|(i, (n, _))| (n.as_str(), refs.get(i).copied().unwrap_or(0)))
                    .collect(),
                ..Default::default()
            };
            let saved = std::mem::replace(&mut self.frame, frame);
            let caller = std::mem::replace(&mut self.class, class);
            self.stack.push(site);
            self.statements(&method.body);
            self.stack.pop();
            self.active.remove(&key);
            self.class = caller;
            std::mem::replace(&mut self.frame, saved).result
        } else {
            if receiver | outer != 0 {
                self.leak(site)
            }
            for (i, arg) in args.iter().enumerate() {
                if self.expr(arg) != 0 {
                    let pos = positions.get(i).copied().unwrap_or(site);
                    let start = self
                        .class
                        .source
                        .as_ref()
                        .and_then(|s| s.grouped_arguments.get(&pos))
                        .copied()
                        .unwrap_or(pos);
                    self.leak(start)
                }
            }
            0
        }
    }

    fn implicit_receiver(&self, target: Option<&Target>) -> u8 {
        if let Some(target) = target
            && self
                .classes
                .source_class(&target.owner)
                .is_some_and(|owner| self.class.lexically_within(owner))
            && !self
                .classes
                .is_subtype(&self.class.name, &target.owner)
                .unwrap_or(false)
        {
            return self.frame.outer;
        }
        self.frame.receiver
    }

    fn outer_ref(&self, target: Option<&Target>) -> u8 {
        if target
            .and_then(|t| self.classes.source_class(&t.owner))
            .is_some_and(|c| c.outer_instance().is_some() && c.lexically_within(self.class))
        {
            self.frame.receiver
        } else {
            0
        }
    }

    fn anonymous(&mut self, args: &'a InvocationArgs, base: Option<&'a Expr>) -> u8 {
        // Den syntetiske konstruktøren videresender argumentene til super(), som Flow hopper over.
        if let Some(base) = base {
            self.expr(base);
        }
        for arg in &args.values {
            self.expr(arg);
        }
        0
    }

    fn allocation(&mut self, args: &'a InvocationArgs, base: Option<&'a Expr>) -> u8 {
        let target = self.calls.get(self.class, args.offset, false);
        let outer = base
            .map(|b| self.expr(b))
            .unwrap_or_else(|| self.outer_ref(target));
        self.invoke(args.offset, target, 0, outer, &args.values, &args.positions)
    }

    fn expr(&mut self, expr: &'a Expr) -> u8 {
        match expr {
            Expr::This(_) | Expr::Super(..) => self.frame.receiver,
            Expr::EnclosingThis(name, _) => {
                if name == &self.class.name {
                    self.frame.receiver
                } else {
                    self.frame.outer
                }
            }
            Expr::Name(name, _) | Expr::ScopedName(name, ..) => {
                self.frame.local(name).copied().unwrap_or(0)
            }
            Expr::Call(base, _, args, _, Some(s)) => {
                let target = self.calls.get(self.class, s.selector, false);
                let receiver = base
                    .as_deref()
                    .map(|b| self.expr(b))
                    .unwrap_or_else(|| self.implicit_receiver(target));
                let positions = self
                    .class
                    .source
                    .as_ref()
                    .and_then(|sinfo| sinfo.call_arguments.get(&s.arguments));
                self.invoke(
                    s.arguments,
                    target,
                    receiver,
                    0,
                    args,
                    positions.map_or(&[], |r| r.as_ref()),
                )
            }
            Expr::New(_, args, ..) => self.allocation(args, None),
            Expr::Anonymous(_, args) => self.anonymous(args, None),
            Expr::MemberNew(base, new) if new.anonymous.is_some() => {
                self.anonymous(&new.args, Some(base))
            }
            Expr::MemberNew(base, new) => self.allocation(&new.args, Some(base)),
            Expr::ReferenceCast(_, value, ..) => self.expr(value),
            Expr::Index(array, index, _) => {
                let array = self.expr(array);
                self.expr(index);
                if array & INDIRECT != 0 {
                    DIRECT | INDIRECT
                } else {
                    0
                }
            }
            Expr::ArrayInit(_, elems, ..) => {
                if elems.iter().fold(0, |refs, e| refs | self.expr(e)) != 0 {
                    INDIRECT
                } else {
                    0
                }
            }
            Expr::Field(base, ..)
            | Expr::Unary(_, base, ..)
            | Expr::Increment(base, ..)
            | Expr::InstanceOf(base, ..)
            | Expr::Matches(base, ..) => {
                self.expr(base);
                0
            }
            Expr::Binary(a, _, b, _)
            | Expr::And(a, b, _)
            | Expr::Or(a, b, _)
            | Expr::Compare(a, _, b, _)
            | Expr::Compound(a, _, b, _) => {
                self.expr(a);
                self.expr(b);
                0
            }
            Expr::Conditional(cond, a, b, _) => {
                self.expr(cond);
                self.expr(a) | self.expr(b)
            }
            Expr::InvalidWrite(target, rhs, _) => {
                self.expr(target);
                if let Some(rhs) = rhs {
                    self.expr(rhs);
                }
                0
            }
            Expr::Assign(lhs, rhs, _) => {
                self.assign(lhs, &rhs.expr);
                0
            }
            Expr::Switch(sw) => self.switch(sw),
            Expr::Lambda(l) => self.closure(|a| {
                a.frame
                    .locals
                    .extend(l.params.iter().map(|n| (n.as_str(), 0)));
                match &l.body {
                    LambdaBody::Value(v) => a.expr(&v.expr),
                    LambdaBody::Block(b) => {
                        a.statements(b);
                        0
                    }
                }
            }),
            Expr::MethodReference(base, _, site, _) => {
                let receiver = self.expr(base);
                let Some(t) = self.calls.get(self.class, *site, true) else {
                    return 0;
                };
                let outer = self.outer_ref(Some(t));
                self.closure(|a| {
                    a.invoke(
                        *site,
                        Some(t),
                        receiver,
                        if t.constructor { outer } else { 0 },
                        &[],
                        &[],
                    );
                    0
                })
            }
            _ => 0,
        }
    }

    fn assign(&mut self, lhs: &'a Expr, rhs: &'a Expr) {
        self.expr(lhs);
        let refs = self.expr(rhs);
        if let Expr::Name(name, _) | Expr::ScopedName(name, ..) = lhs
            && let Some(var) = self.frame.local(name)
        {
            *var |= refs
        }
    }

    fn switch(&mut self, sw: &'a Switch) -> u8 {
        self.expr(&sw.selector);
        let previous = std::mem::take(&mut self.frame.yielded);
        let scope = self.frame.locals.len();
        for group in &sw.groups {
            self.statements(&group.body)
        }
        self.frame.locals.truncate(scope);
        std::mem::replace(&mut self.frame.yielded, previous)
    }

    fn block(&mut self, body: &'a [Statement]) {
        let scope = self.frame.locals.len();
        self.statements(body);
        self.frame.locals.truncate(scope);
    }

    fn looped(&mut self, mut run: impl FnMut(&mut Self)) {
        loop {
            let before = self.frame.locals.clone();
            run(self);
            if self.trace.is_some() || before == self.frame.locals {
                break;
            }
        }
    }

    fn statements(&mut self, statements: &'a [Statement]) {
        for statement in statements {
            if self.trace.is_some() {
                break;
            }
            match &statement.kind {
                Stmt::Local(decl, init) => {
                    let refs = init.as_ref().map_or(0, |v| self.expr(&v.expr));
                    self.frame.locals.push((&decl.name, refs));
                }
                Stmt::Eval(e) => {
                    self.expr(e);
                }
                Stmt::Assign(a, b) => self.assign(a, &b.expr),
                Stmt::Throw(e) => {
                    if self.expr(e) != 0
                        && let Some(site) = statement.offset
                    {
                        self.leak(site)
                    }
                }
                Stmt::Return {
                    value: Some(value), ..
                } => self.frame.result |= self.expr(&value.expr),
                Stmt::Yield { value, .. } => self.frame.yielded |= self.expr(&value.expr),
                Stmt::This(args) => {
                    let t = self.calls.get(self.class, args.offset, false);
                    self.invoke(
                        args.offset,
                        t,
                        self.frame.receiver,
                        0,
                        &args.values,
                        &args.positions,
                    );
                }
                Stmt::Block(b) | Stmt::For(b) | Stmt::Labeled(_, _, b) => self.block(b),
                Stmt::Locals(b) => self.statements(b),
                Stmt::Synchronized(e, b) => {
                    self.expr(e);
                    self.block(b);
                }
                Stmt::If(e, a, b, _) => {
                    self.expr(e);
                    self.block(a);
                    self.block(b);
                }
                Stmt::Switch(sw) => {
                    self.switch(sw);
                }
                Stmt::Try(b, catches) => {
                    self.block(b);
                    for c in catches {
                        self.frame.locals.push((&c.name, 0));
                        self.block(&c.body);
                        self.frame.locals.pop();
                    }
                }
                Stmt::Finally(a, b, _) => {
                    self.block(a);
                    self.block(b);
                }
                Stmt::Resource(d, e, b, _) => {
                    let refs = self.expr(e);
                    let scope = self.frame.locals.len();
                    if let Some(d) = d {
                        self.frame.locals.push((&d.name, refs));
                    }
                    self.block(b);
                    self.frame.locals.truncate(scope);
                }
                Stmt::Assert(e, msg) => {
                    self.expr(e);
                    if let Some(e) = msg {
                        self.expr(e);
                    }
                }
                Stmt::Loop(cond, body, step, _) => self.looped(|a| {
                    if let Some(c) = cond {
                        a.expr(c);
                    }
                    a.block(body);
                    a.block(step);
                }),
                Stmt::DoWhile(body, cond) => self.looped(|a| {
                    a.block(body);
                    a.expr(cond);
                }),
                Stmt::ForEach(d, e, b) => self.looped(|a| {
                    let array = a.expr(e);
                    let element = if array & INDIRECT != 0 {
                        DIRECT | INDIRECT
                    } else {
                        0
                    };
                    a.frame.locals.push((&d.name, element));
                    a.block(b);
                    a.frame.locals.pop();
                }),
                _ => (),
            }
        }
    }
}
