//! The order in which javac's flow analyzers visit the members of nested classes.

use super::schedule::Message;
use crate::hash::HashMap;
use crate::syntax::{Class, INTERFACE, Method, MethodSpan, STATIC, Stmt};

/// Where an analyzer is in a class, from the outermost visit to the innermost.
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
struct Key {
    /// The round of `visitClassDef`.
    round: u8,
    /// The start of the visited member.
    member: usize,
    /// A constructor runs the instance initializers since JDK 22, between its other parts.
    part: Part,
    /// The start of an initializer that a constructor runs.
    initializer: usize,
    end: End,
    offset: usize,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
enum Part {
    #[default]
    BeforeSuper,
    Initializers,
    AfterSuper,
}

/// What javac reports when it leaves the member or the initializer.
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
enum End {
    #[default]
    Within,
    /// Exceptions of the superclass constructor call. The first initializer reports them.
    Super,
    Own,
}

impl Key {
    fn at(round: u8, member: usize, offset: usize) -> Self {
        Self { round, member, offset, ..Self::default() }
    }
}

struct Visit<'a> {
    classes: HashMap<&'a str, &'a Class>,
    children: HashMap<&'a str, Vec<&'a Class>>,
    level: u8,
}

/// Sorts the flow diagnostics of a top-level class and its nested classes. The errors within one
/// member come in the order that javac reports them.
pub(super) fn sort(messages: &mut Vec<Message>, members: &[Class], level: u8) {
    if messages.len() < 2 {
        return;
    }
    messages.sort_by_key(|m| m.text.attribution_key().0);
    let mut visit = Visit { classes: HashMap::default(), children: HashMap::default(), level };
    for class in members {
        visit.classes.insert(&class.name, class);
        if let Some(owner) = class.enclosing.as_deref() {
            visit.children.entry(owner).or_default().push(class);
        }
    }
    let Some(top) = members.iter().find(|c| c.enclosing.is_none()) else { return };
    let mut sorted = Vec::with_capacity(messages.len());
    let mut rest = std::mem::take(messages).into_iter().peekable();
    while let Some(first) = rest.next() {
        let analyzer = first.text.attribution_key().0;
        let mut group = vec![first];
        while let Some(next) = rest.next_if(|m| m.text.attribution_key().0 == analyzer) {
            group.push(next);
        }
        match analyzer {
            1..=3 => visit.class(top, group, analyzer, &mut sorted),
            _ => {
                group.sort_by_key(|m| (m.text.attribution_key(), m.pos));
                sorted.append(&mut group);
            }
        }
    }
    *messages = sorted;
}

/// Where the analyzer is in `class` when it reports the message.
fn offset(class: &Class, message: &Message) -> usize {
    let order = message.text.attribution_key().1;
    // An outer lambda can find the exception of an anonymous class, which javac reports there.
    if contains(class, order) { order } else { message.pos }
}

fn contains(class: &Class, offset: usize) -> bool {
    class.hierarchy_sites.as_ref().is_some_and(|sites| {
        let start = if class.anonymous.is_some() { sites.declaration } else { sites.start };
        (start..=sites.end).contains(&offset)
    })
}

impl Visit<'_> {
    fn class(&self, class: &Class, messages: Vec<Message>, analyzer: usize, out: &mut Vec<Message>) {
        let children = self.children.get(class.name.as_str()).map_or(&[][..], Vec::as_slice);
        let mut nested: Vec<(Key, &Class, Vec<Message>)> = vec![];
        let mut errors = vec![];
        let mut warnings = vec![];
        for message in messages {
            let at = message.pos;
            // An error at the name of a class says that its declaration is unreachable.
            let declares = |child: &&&Class| {
                message.error
                    && analyzer == 1
                    && child.hierarchy_sites.as_ref().is_some_and(|sites| sites.declaration == at)
            };
            let child = children.iter().find(|child| contains(child, at));
            if let Some(child) = child.filter(declares) {
                errors.push((self.nested(class, child, analyzer), message));
            } else if let Some(child) = child {
                match nested.iter_mut().find(|(_, c, _)| std::ptr::eq(*c, *child)) {
                    Some((.., group)) => group.push(message),
                    None => nested.push((self.nested(class, child, analyzer), child, vec![message])),
                }
            } else if message.error {
                errors.push((self.error_key(class, &message, analyzer), message));
            } else {
                warnings.push((self.key(class, offset(class, &message), analyzer), message));
            }
        }
        errors.sort_by_key(|(key, _)| Key { offset: 0, ..*key });
        nested.sort_by_key(|(key, ..)| *key);
        warnings.sort_by_key(|(key, _)| *key);
        let mut nested = nested.into_iter().peekable();
        let mut warnings = warnings.into_iter().peekable();
        let mut last = Key::default();
        for (key, error) in errors {
            last = last.max(key);
            self.until(Some(last), &mut nested, &mut warnings, analyzer, out);
            out.push(error);
        }
        self.until(None, &mut nested, &mut warnings, analyzer, out);
    }

    /// Adds what javac visits before `end`.
    fn until<'c>(
        &self,
        end: Option<Key>,
        nested: &mut std::iter::Peekable<impl Iterator<Item = (Key, &'c Class, Vec<Message>)>>,
        warnings: &mut std::iter::Peekable<impl Iterator<Item = (Key, Message)>>,
        analyzer: usize,
        out: &mut Vec<Message>,
    ) {
        loop {
            let warning = warnings.peek().map(|(key, _)| *key).filter(|key| end.is_none_or(|e| *key < e));
            if let Some((_, child, group)) = nested
                .next_if(|(key, ..)| end.is_none_or(|e| *key < e) && warning.is_none_or(|w| *key < w))
            {
                self.class(child, group, analyzer, out);
            } else if warning.is_some() {
                out.extend(warnings.next().map(|(_, message)| message));
            } else {
                return;
            }
        }
    }

    fn nested(&self, owner: &Class, class: &Class, analyzer: usize) -> Key {
        let Some(sites) = class.hierarchy_sites.as_ref() else { return Key::default() };
        if class.member_name.is_none() {
            return self.key(owner, sites.declaration, analyzer);
        }
        let round = match (self.level, analyzer) {
            (..22, _) if sites.declared_static => 1,
            (..22, _) => 2,
            (_, 2) => 4,
            _ => 0,
        };
        Key::at(round, sites.start, sites.start)
    }

    /// javac reports the exceptions that nothing catches at the end of the lambda or the member,
    /// and an initializer that cannot complete at the end of its block.
    fn error_key(&self, class: &Class, error: &Message, analyzer: usize) -> Key {
        let offset = offset(class, error);
        let text = &error.text.text;
        let is = |names: &[&str]| {
            names.iter().any(|name| {
                text.contains(&format!("compiler.err.{name}"))
                    || crate::diagnostics::plain::error_argument(text, name).is_some()
            })
        };
        if analyzer == 2
            && let Some(field) = class.fields.iter().find(|f| f.offset == Some(offset))
            && is(&["var.might.not.have.been.initialized", "var.not.initialized.in.default.constructor"])
        {
            return if field.flags & STATIC != 0 {
                Key::at(1, usize::MAX, offset)
            } else {
                Key { part: Part::AfterSuper, ..Key::at(3, 0, offset) }
            };
        }
        let end = match analyzer {
            1 => is(&["initializer.must.be.able.to.complete.normally"]),
            // The order of an error in a lambda is already the end of the lambda.
            3 => {
                offset == error.pos
                    && is(&[
                        "unreported.exception.need.to.catch.or.throw",
                        "unreported.exception.implicit.close",
                        "unreported.exception.default.constructor",
                    ])
            }
            _ => false,
        };
        let key = self.key(class, offset, analyzer);
        if !end {
            return key;
        }
        let blocks = class.initializer_blocks.iter().map(|b| b.offset);
        let fields = class.fields.iter().filter(|f| f.flags & STATIC == 0).filter_map(|f| f.offset);
        if self.level >= 22
            && key.round == 3
            && key.part == Part::BeforeSuper
            && self.calls_super(class, offset)
        {
            return match blocks.chain(fields).min() {
                Some(initializer) => Key { part: Part::Initializers, initializer, end: End::Super, ..key },
                None => Key { part: Part::AfterSuper, end: End::Own, ..key },
            };
        }
        Key { end: End::Own, ..key }
    }

    /// Whether `offset` is in a constructor that calls `super`.
    fn calls_super(&self, class: &Class, offset: usize) -> bool {
        let span = |m: &Method| m.source_span.as_deref().map(|span| (span.start..=span.end).contains(&offset));
        class.methods.iter().find(|m| span(m) == Some(true)).is_none_or(|m| {
            m.name == "<init>" && m.source_span.as_deref().is_some_and(|span| super_end(m, span).is_some())
        })
    }

    /// Visits static initializers, then instance initializers and then methods. Since JDK 22, all
    /// but `AliveAnalyzer` visit the instance initializers from the constructors that call `super`.
    fn key(&self, class: &Class, offset: usize, analyzer: usize) -> Key {
        let spans = || class.methods.iter().filter_map(|m| Some((m, m.source_span.as_deref()?)));
        let runs = self.level >= 22 && analyzer != 1;
        if class.hierarchy_sites.as_ref().is_some_and(|sites| sites.declaration == offset) {
            // An error of the default constructor, which is the first member.
            return Key::at(3, 0, offset);
        }
        if let Some((method, span)) = spans().find(|(_, span)| (span.start..=span.end).contains(&offset)) {
            let after = runs && method.name == "<init>" && super_end(method, span).is_some_and(|end| offset >= end);
            let part = if after { Part::AfterSuper } else { Part::BeforeSuper };
            return Key { part, ..Key::at(3, span.start, offset) };
        }
        let statics = class.methods.iter().filter(|m| m.name == "<clinit>").flat_map(|m| &m.body);
        let statics = statics.filter_map(|s| match s.kind {
            Stmt::StaticBlock(start, end, _) => Some((true, start, end)),
            _ => None,
        });
        let blocks = class.initializer_blocks.iter().map(|b| (false, b.offset, b.end));
        let block = blocks.chain(statics).find(|(_, start, end)| (*start..=*end).contains(&offset));
        let field = || {
            let field = class.fields.iter().filter(|f| f.offset.is_some_and(|at| at <= offset));
            let field = field.max_by_key(|f| f.offset)?;
            Some((field.flags & STATIC != 0 || class.flags & INTERFACE != 0, field.offset?))
        };
        let (is_static, start) =
            block.map(|(is_static, start, _)| (is_static, start)).or_else(field).unwrap_or((true, offset));
        if is_static || !runs {
            return Key::at(if is_static { 1 } else { 2 }, start, offset);
        }
        let constructor = spans().find(|(m, span)| m.name == "<init>" && super_end(m, span).is_some());
        let member = constructor.map_or(0, |(_, span)| span.start);
        Key { part: Part::Initializers, initializer: start, ..Key::at(3, member, offset) }
    }
}

/// Where the statements after the call of the superclass constructor start.
fn super_end(constructor: &Method, span: &MethodSpan) -> Option<usize> {
    let mut statements = constructor.body.iter();
    while let Some(statement) = statements.next() {
        match statement.kind {
            Stmt::This(..) => return None,
            Stmt::Super(..) if statement.offset.is_some() => {
                return Some(statements.find_map(|s| s.offset).unwrap_or(span.end));
            }
            _ => {}
        }
    }
    // The position of an implicit call is that of the body.
    Some(span.body + 1)
}
