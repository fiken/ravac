use super::{Category, SourceWarnings, Warning, WarningKind};
use crate::classpath::Classes;
use crate::hash::{HashMap, HashSet};
use crate::syntax::*;
use crate::syntax::unicode::BodySites;

#[derive(Default)]
pub(crate) struct Calls {
    targets: HashMap<String, HashMap<(usize, bool), Target>>,
    iterables: HashMap<String, HashSet<usize>>,
    /// In a forked child, new records for the parent.
    log: Option<super::events::Writer>,
}

struct Target {
    owner: String,
    declaration: Option<usize>,
    flags: u16,
    constructor: bool,
    signature: Option<(String, String)>,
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
        let declaration = method.source_span.as_deref().map(|s| s.name);
        let constructor = method.name == "<init>";
        if let Some(log) = &mut self.log {
            // Forked workers only send records to their parent. The parent
            // builds the lookup tables for the later escape analysis.
            log.flag(true);
            log.text(&caller.name);
            log.number(site);
            log.flag(reference);
            log.text(&owner.name);
            log.option(declaration);
            log.number(method.flags.into());
            log.flag(constructor);
            log.flag(declaration.is_none());
            if declaration.is_none() {
                log.text(&method.name);
                log.text(&method.descriptor());
            }
            return;
        }
        let target = Target {
            owner: owner.name.clone(),
            declaration,
            flags: method.flags,
            constructor,
            signature: declaration.is_none().then(|| (method.name.clone(), method.descriptor())),
        };
        self.targets
            .entry(caller.name.clone())
            .or_default()
            .insert((site, reference), target);
    }

    pub fn record_iterable(&mut self, class: &Class, var: usize) {
        if let Some(log) = &mut self.log {
            log.flag(false);
            log.text(&class.name);
            log.number(var);
            return;
        }
        self.iterables
            .entry(class.name.clone())
            .or_default()
            .insert(var);
    }

    /// A forked child logs new records for the parent.
    pub fn start_log(&mut self) {
        self.log = Some(Default::default());
    }

    pub fn take_log(&mut self) -> Vec<u8> {
        self.log.as_mut().map_or_else(Vec::new, |log| std::mem::take(&mut log.0))
    }

    /// Adds records a child logged.
    pub fn replay(&mut self, bytes: &[u8]) -> Option<()> {
        let mut r = super::events::Reader(bytes);
        while !r.0.is_empty() {
            if r.flag()? {
                let caller = r.text()?;
                let site = r.number()?;
                let reference = r.flag()?;
                let target = Target {
                    owner: r.text()?,
                    declaration: r.option()?,
                    flags: u16::try_from(r.number()?).ok()?,
                    constructor: r.flag()?,
                    signature: if r.flag()? {
                        Some((r.text()?, r.text()?))
                    } else {
                        None
                    },
                };
                self.targets
                    .entry(caller)
                    .or_default()
                    .insert((site, reference), target);
            } else {
                let class = r.text()?;
                let var = r.number()?;
                self.iterables.entry(class).or_default().insert(var);
            }
        }
        Some(())
    }

    fn get(&self, class: &Class, site: usize, reference: bool) -> Option<&Target> {
        self.targets.get(&class.name)?.get(&(site, reference))
    }
}

const DIRECT: u8 = 1;
const INDIRECT: u8 = 2;
const HIDDEN_OUTER: u8 = 4;
const PUBLIC_OUTER: u8 = 8;
const OUTER: u8 = HIDDEN_OUTER | PUBLIC_OUTER;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
struct Refs<'a> {
    flags: u8,
    class: Option<&'a str>,
}

const NONE: Refs<'static> = Refs {
    flags: 0,
    class: None,
};
const DEFERRED: Refs<'static> = Refs {
    flags: INDIRECT,
    class: None,
};

impl<'a> Refs<'a> {
    fn direct(class: &'a Class) -> Self {
        Self {
            flags: DIRECT,
            class: Some(&class.name),
        }
    }

    fn can_escape(self) -> bool {
        self.flags & (DIRECT | INDIRECT | PUBLIC_OUTER) != 0
    }

    fn outer(self, inner: &'a Class, classes: &Classes<'_>) -> Self {
        if self.flags & DIRECT != 0 {
            Self {
                flags: if publicly_enclosed(inner, classes) {
                    PUBLIC_OUTER
                } else {
                    HIDDEN_OUTER
                },
                class: Some(&inner.name),
            }
        } else {
            NONE
        }
    }
}

impl std::ops::BitOr for Refs<'_> {
    type Output = Self;

    fn bitor(self, other: Self) -> Self {
        if self == NONE {
            return other;
        }
        if other == NONE {
            return self;
        }
        Self {
            flags: self.flags | other.flags,
            class: self.class.filter(|c| Some(*c) == other.class),
        }
    }
}

impl std::ops::BitOrAssign for Refs<'_> {
    fn bitor_assign(&mut self, other: Self) {
        *self = *self | other;
    }
}

#[derive(Clone, Default)]
struct Frame<'a> {
    receiver: Refs<'a>,
    outer: Refs<'a>,
    locals: Vec<(&'a str, Refs<'a>)>,
    result: Refs<'a>,
    yielded: Refs<'a>,
}

impl<'a> Frame<'a> {
    fn local(&mut self, name: &str) -> Option<&mut Refs<'a>> {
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
    active: HashSet<(usize, Refs<'a>, Refs<'a>, Vec<Refs<'a>>)>,
    trace: Option<Vec<usize>>,
    file: usize,
    fill: &'a dyn Fn(usize, &Method) -> BodySites,
    /// Positions in the bodies `fill` parsed.
    sites: BodySites,
}

fn externally_extendable<'a>(class: &'a Class, classes: &'a Classes<'_>) -> bool {
    class.flags & FINAL == 0
        && !matches!(class.sealing, Sealing::Sealed(_))
        && publicly_enclosed(class, classes)
}

fn publicly_enclosed<'a>(mut class: &'a Class, classes: &'a Classes<'_>) -> bool {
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
    fill: &dyn Fn(usize, &Method) -> BodySites,
    exported: impl Fn(usize, &Class) -> bool,
) {
    let mut traces: HashMap<(usize, &str), Vec<Vec<usize>>> = HashMap::default();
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
                        m.source_span
                            .as_deref()
                            .map_or(span.declaration, |s| s.name),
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
            active: HashSet::default(),
            trace: None,
            file,
            fill,
            sites: BodySites::default(),
        };
        if classes.compiler_level < 25 || constructors.clone().any(|m| a.reaches_initializers(m)) {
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
        }
        for constructor in constructors {
            a.start();
            a.frame.locals.extend(
                constructor
                    .params
                    .iter()
                    .map(|(name, _)| (name.as_str(), NONE)),
            );
            let body = a.body(constructor);
            a.statements(body);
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
    fn reaches_initializers(&self, mut constructor: &'a Method) -> bool {
        let mut visited = HashSet::default();
        loop {
            if !visited.insert(std::ptr::from_ref(constructor)) {
                return false;
            }
            let Some(call) = constructor.body.iter().find_map(|s| match &s.kind {
                Stmt::This(args) => Some(args),
                _ => None,
            }) else {
                return true;
            };
            let Some(decl) = self
                .calls
                .get(self.class, call.offset, false)
                .and_then(|t| t.declaration)
            else {
                return false;
            };
            if self.source.is_suppressed(Category::ThisEscape, decl) {
                return false;
            }
            let Some(next) = self
                .class
                .methods
                .iter()
                .find(|m| m.source_span.as_deref().is_some_and(|s| s.name == decl))
            else {
                return false;
            };
            constructor = next;
        }
    }

    fn body(&mut self, method: &'a Method) -> &'a [Statement] {
        if method.body.is_deferred() {
            let sites = (self.fill)(self.file, method);
            self.sites.call_arguments.extend(sites.call_arguments);
            self.sites.grouped_arguments.extend(sites.grouped_arguments);
        }
        &method.body
    }

    fn start(&mut self) {
        self.frame = Frame {
            receiver: Refs::direct(self.class),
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

    fn closure(&mut self, run: impl FnOnce(&mut Self) -> Refs<'a>) -> Refs<'a> {
        let frame = self.frame.clone();
        let old = self.trace.take();
        let leaks = run(self) != NONE || self.trace.is_some();
        self.trace = old;
        self.frame = frame;
        if leaks { DEFERRED } else { NONE }
    }

    fn invoke(
        &mut self,
        site: usize,
        target: Option<&Target>,
        receiver: Refs<'a>,
        outer: Refs<'a>,
        args: &'a [Expr],
        positions: &[usize],
    ) -> Refs<'a> {
        let target_class = target.and_then(|t| self.classes.source_class(&t.owner));
        if target.is_some_and(|t| t.owner == "java/lang/Object" && t.flags & FINAL != 0) {
            return NONE;
        }
        let mut method = target.zip(target_class).and_then(|(t, c)| {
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
                    m.source_span.as_deref().map(|s| s.name) == t.declaration
                        && (t.declaration.is_some() || t.constructor && m.name == "<init>")
                })
                .map(|m| (c, m))
        });
        if self.classes.compiler_level >= 23
            && method.is_none()
            && target_class.is_none()
            && let Some(t) = target
            && let Some((name, descriptor)) = &t.signature
            && let Some(class) = receiver.class.and_then(|c| self.classes.source_class(c))
            && let Ok(owner) = self.classes.get(&t.owner)
            && let Some(inherited) = owner
                .methods
                .iter()
                .find(|m| m.name == *name && m.descriptor() == *descriptor)
        {
            method = self.implementation(class, owner, inherited);
        }
        let receiver = if target.is_some_and(|t| t.flags & STATIC != 0) {
            NONE
        } else {
            receiver
        };
        self.evaluate_call(site, method, receiver, outer, args, positions)
    }

    fn implementation(
        &self,
        class: &'a Class,
        owner: &Class,
        inherited: &Method,
    ) -> Option<(&'a Class, &'a Method)> {
        let extendable = externally_extendable(class, self.classes);
        class
            .methods
            .iter()
            .find(|m| {
                m.flags & (STATIC | PRIVATE) == 0
                    && m.name == inherited.name
                    && (!extendable || m.flags & FINAL != 0)
                    && crate::types::declared_subsignature(self.classes, class, m, owner, inherited)
            })
            .map(|m| (class, m))
    }

    fn evaluate_call(
        &mut self,
        site: usize,
        method: Option<(&'a Class, &'a Method)>,
        receiver: Refs<'a>,
        outer: Refs<'a>,
        args: &'a [Expr],
        positions: &[usize],
    ) -> Refs<'a> {
        if let Some((class, method)) = method {
            if method.name == "<init>"
                && method
                    .source_span
                    .as_deref()
                    .is_some_and(|s| self.source.is_suppressed(Category::ThisEscape, s.name))
            {
                return NONE;
            }
            let refs: Vec<_> = args
                .iter()
                .take(method.params.len())
                .map(|a| self.expr(a))
                .collect();
            if receiver == NONE && outer == NONE && refs.iter().all(|r| *r == NONE) {
                return NONE;
            }
            let identity = if self.classes.compiler_level >= 22
                || crate::versions::jdk21_update(self.classes.compiler_level, 2)
            {
                std::ptr::from_ref(method).addr()
            } else {
                site
            };
            let key = (identity, receiver, outer, refs.clone());
            if !self.active.insert(key.clone()) {
                return NONE;
            }
            let outer = if self.classes.compiler_level >= 23 && receiver.flags & OUTER != 0 {
                receiver
                    .class
                    .and_then(|n| self.classes.source_class(n))
                    .and_then(|c| c.enclosing.as_deref())
                    .and_then(|n| self.classes.source_class(n))
                    .map_or(NONE, Refs::direct)
            } else {
                outer
            };
            let frame = Frame {
                receiver,
                outer,
                locals: method
                    .params
                    .iter()
                    .enumerate()
                    .map(|(i, (n, _))| (n.as_str(), refs.get(i).copied().unwrap_or(NONE)))
                    .collect(),
                ..Default::default()
            };
            let saved = std::mem::replace(&mut self.frame, frame);
            let caller = std::mem::replace(&mut self.class, class);
            self.stack.push(site);
            let body = self.body(method);
            self.statements(body);
            self.stack.pop();
            self.active.remove(&key);
            self.class = caller;
            std::mem::replace(&mut self.frame, saved).result
        } else {
            if (receiver | outer).can_escape() {
                self.leak(site)
            }
            for (i, arg) in args.iter().enumerate() {
                let refs = self.expr(arg);
                if refs.can_escape() {
                    let pos = positions.get(i).copied().unwrap_or(site);
                    let start = self
                        .class
                        .source
                        .as_ref()
                        .and_then(|s| s.grouped_argument(pos))
                        .or_else(|| self.sites.grouped_arguments.get(&pos))
                        .copied()
                        .unwrap_or(pos);
                    self.leak(start)
                }
            }
            NONE
        }
    }

    fn implicit_receiver(&self, target: Option<&Target>) -> Refs<'a> {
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

    fn outer_ref(&self, target: Option<&Target>) -> Refs<'a> {
        if target
            .and_then(|t| self.classes.source_class(&t.owner))
            .is_some_and(|c| c.outer_instance().is_some() && c.lexically_within(self.class))
        {
            self.frame.receiver
        } else {
            NONE
        }
    }

    fn anonymous(
        &mut self,
        name: &'a str,
        args: &'a InvocationArgs,
        base: Option<&'a Expr>,
    ) -> Refs<'a> {
        // The synthetic constructor forwards arguments to super(), which Flow skips.
        let outer = base.map(|e| self.expr(e)).unwrap_or(self.frame.receiver);
        for arg in &args.values {
            self.expr(arg);
        }
        if self.classes.compiler_level >= 23
            && let Some(class) = self.classes.source_class(name)
            && class.outer_instance().is_some()
        {
            return outer.outer(class, self.classes);
        }
        NONE
    }

    fn allocation(&mut self, args: &'a InvocationArgs, base: Option<&'a Expr>) -> Refs<'a> {
        let target = self.calls.get(self.class, args.offset, false);
        let outer = base
            .map(|b| self.expr(b))
            .unwrap_or_else(|| self.outer_ref(target));
        let result = self.invoke(
            args.offset,
            target,
            NONE,
            outer,
            &args.values,
            &args.positions,
        );
        if self.classes.compiler_level >= 23
            && let Some(c) = target.and_then(|t| self.classes.source_class(&t.owner))
        {
            return result
                | if base.is_some() {
                    outer
                        .class
                        .and_then(|name| self.classes.source_class(name))
                        .map_or(NONE, |class| outer.outer(class, self.classes))
                } else {
                    outer.outer(c, self.classes)
                };
        }
        result
    }

    fn expr(&mut self, expr: &'a Expr) -> Refs<'a> {
        match expr {
            Expr::This(_) | Expr::Super(..) => self.frame.receiver,
            Expr::EnclosingThis(name, _) => {
                if name == &self.class.name {
                    self.frame.receiver
                } else if self.classes.compiler_level >= 23
                    && self.class.enclosing.as_ref() != Some(name)
                {
                    NONE
                } else {
                    self.frame.outer
                }
            }
            Expr::Name(name, _) | Expr::ScopedName(name, ..) => {
                self.frame.local(name).copied().unwrap_or(NONE)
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
                    .and_then(|sinfo| sinfo.call_argument_sites(s.arguments))
                    .or_else(|| self.sites.call_arguments.get(&s.arguments))
                    .cloned();
                self.invoke(
                    s.arguments,
                    target,
                    receiver,
                    NONE,
                    args,
                    positions.as_deref().unwrap_or_default(),
                )
            }
            Expr::New(_, args, ..) => self.allocation(args, None),
            Expr::Anonymous(name, args) => self.anonymous(name, args, None),
            Expr::MemberNew(base, new) if new.anonymous.is_some() => {
                self.anonymous(new.anonymous.as_deref().unwrap(), &new.args, Some(base))
            }
            Expr::MemberNew(base, new) => self.allocation(&new.args, Some(base)),
            Expr::ReferenceCast(_, value, ..) => self.expr(value),
            Expr::Index(array, index, _) => {
                let array = self.expr(array);
                self.expr(index);
                if array.flags & INDIRECT != 0 {
                    Refs {
                        flags: DIRECT | INDIRECT,
                        class: None,
                    }
                } else {
                    NONE
                }
            }
            Expr::ArrayInit(_, elems, ..) => {
                if elems.iter().fold(NONE, |refs, e| refs | self.expr(e)).flags
                    & (DIRECT | INDIRECT)
                    != 0
                {
                    DEFERRED
                } else {
                    NONE
                }
            }
            Expr::Field(base, ..)
            | Expr::Unary(_, base, ..)
            | Expr::Increment(base, ..)
            | Expr::InstanceOf(base, ..)
            | Expr::Matches(base, ..) => {
                self.expr(base);
                NONE
            }
            Expr::Binary(a, _, b, _)
            | Expr::And(a, b, _)
            | Expr::Or(a, b, _)
            | Expr::Compare(a, _, b, _)
            | Expr::Compound(a, _, b, _) => {
                self.expr(a);
                self.expr(b);
                NONE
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
                NONE
            }
            Expr::Assign(lhs, rhs, _) => {
                self.assign(lhs, &rhs.expr);
                NONE
            }
            Expr::Switch(sw) => self.switch(sw),
            Expr::Lambda(l) => self.closure(|a| {
                a.frame
                    .locals
                    .extend(l.params.iter().map(|n| (n.as_str(), NONE)));
                match &l.body {
                    LambdaBody::Value(v) => a.expr(&v.expr),
                    LambdaBody::Block(b) => {
                        a.statements(b);
                        NONE
                    }
                }
            }),
            Expr::MethodReference(base, _, site, _) => {
                let receiver = self.expr(base);
                let Some(t) = self.calls.get(self.class, *site, true) else {
                    return NONE;
                };
                let outer = self.outer_ref(Some(t));
                self.closure(|a| {
                    let result = a.invoke(
                        *site,
                        Some(t),
                        receiver,
                        if t.constructor { outer } else { NONE },
                        &[],
                        &[],
                    );
                    if a.classes.compiler_level >= 23 {
                        result
                    } else {
                        NONE
                    }
                })
            }
            _ => NONE,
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

    fn switch(&mut self, sw: &'a Switch) -> Refs<'a> {
        self.expr(&sw.selector);
        let previous = std::mem::take(&mut self.frame.yielded);
        let scope = self.frame.locals.len();
        for group in &sw.groups {
            self.statements(&group.body)
        }
        self.frame.locals.truncate(scope);
        std::mem::replace(&mut self.frame.yielded, previous)
    }

    fn iterator_call(
        &mut self,
        site: usize,
        receiver: Refs<'a>,
        owner: &str,
        name: &str,
    ) -> Refs<'a> {
        if receiver == NONE {
            return NONE;
        }
        let method = self.classes.get(owner).ok().and_then(|owner| {
            let class = self.classes.source_class(receiver.class?)?;
            let inherited = owner
                .methods
                .iter()
                .find(|m| m.name == name && m.params.is_empty())?;
            self.implementation(class, owner, inherited)
        });
        self.evaluate_call(site, method, receiver, NONE, &[], &[])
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
                    let refs = init.as_ref().map_or(NONE, |v| self.expr(&v.expr));
                    self.frame.locals.push((&decl.name, refs));
                }
                Stmt::Eval(e) => {
                    self.expr(e);
                }
                Stmt::Assign(a, b) => self.assign(a, &b.expr),
                Stmt::Throw(e) => {
                    if self.expr(e) != NONE
                        && let Some(site) = statement.offset
                    {
                        self.leak(site)
                    }
                }
                Stmt::Return {
                    value: Some(value), ..
                } => {
                    let refs = self.expr(&value.expr);
                    self.frame.result |= refs;
                }
                Stmt::Yield { value, .. } => {
                    let refs = self.expr(&value.expr);
                    self.frame.yielded |= refs;
                }
                Stmt::This(args) => {
                    let t = self.calls.get(self.class, args.offset, false);
                    self.invoke(
                        args.offset,
                        t,
                        self.frame.receiver,
                        NONE,
                        &args.values,
                        &args.positions,
                    );
                }
                Stmt::Block(b, _) | Stmt::For(b) | Stmt::Labeled(_, _, b) => self.block(b),
                Stmt::Locals(b) => self.statements(b),
                Stmt::Synchronized(e, b, _) => {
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
                Stmt::Try(b, catches, _) => {
                    self.block(b);
                    for c in catches {
                        self.frame.locals.push((&c.name, NONE));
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
                Stmt::DoWhile(body, cond, _) => self.looped(|a| {
                    a.block(body);
                    a.expr(cond);
                }),
                Stmt::ForEach(d, e, b, _) => self.looped(|a| {
                    let array = a.expr(&e.expr);
                    let element = if a
                        .calls
                        .iterables
                        .get(&a.class.name)
                        .is_some_and(|vars| vars.contains(&d.name_offset))
                    {
                        let site = e.offset.unwrap_or(d.name_offset);
                        let iterator =
                            a.iterator_call(site, array, "java/lang/Iterable", "iterator");
                        a.iterator_call(site, iterator, "java/util/Iterator", "hasNext");
                        a.iterator_call(site, iterator, "java/util/Iterator", "next")
                    } else if array.flags & INDIRECT != 0 {
                        Refs {
                            flags: DIRECT | INDIRECT,
                            class: None,
                        }
                    } else {
                        NONE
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
