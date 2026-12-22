//! The order in which javac's flow analyzers visit the members of nested classes.

use super::schedule::Message;
use crate::hash::HashMap;
use crate::syntax::{Class, STATIC, Stmt};

/// A visit within a class: the round of `visitClassDef`, the start of the member and the position.
type Key = (u8, usize, usize);

struct Visit<'a> {
    classes: HashMap<&'a str, &'a Class>,
    children: HashMap<&'a str, Vec<&'a Class>>,
    level: u8,
}

/// Sorts the flow diagnostics of a top-level class and its nested classes. The errors of one class
/// come in the order that javac reports them.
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
                group.sort_by_key(|m| (m.pos, m.text.attribution_key()));
                sorted.append(&mut group);
            }
        }
    }
    *messages = sorted;
}

fn offset(message: &Message) -> usize {
    message.text.attribution_key().1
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
            let at = offset(&message);
            // An error at the name of a class says that its declaration is unreachable.
            let declares = |child: &&&Class| {
                message.error
                    && analyzer == 1
                    && child.hierarchy_sites.as_ref().is_some_and(|sites| sites.declaration == at)
            };
            let child = children.iter().find(|child| contains(child, at)).filter(|c| !declares(c));
            if let Some(child) = child {
                match nested.iter_mut().find(|(_, c, _)| std::ptr::eq(*c, *child)) {
                    Some((.., group)) => group.push(message),
                    None => nested.push((self.nested(class, child, analyzer), child, vec![message])),
                }
            } else if message.error {
                errors.push(message);
            } else {
                warnings.push((self.key(class, at, analyzer), message));
            }
        }
        nested.sort_by_key(|(key, ..)| *key);
        warnings.sort_by_key(|(key, _)| *key);
        let mut nested = nested.into_iter().peekable();
        let mut warnings = warnings.into_iter().peekable();
        let mut last = (0, 0, 0);
        for error in errors {
            last = last.max(self.error_key(class, &error, analyzer));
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
        let Some(sites) = class.hierarchy_sites.as_ref() else { return (0, 0, 0) };
        if class.member_name.is_none() {
            return self.key(owner, sites.declaration, analyzer);
        }
        let round = match (self.level, analyzer) {
            (..22, _) if sites.declared_static => 1,
            (..22, _) => 2,
            (_, 2) => 4,
            _ => 0,
        };
        (round, sites.start, sites.start)
    }

    /// javac reports the exceptions that nothing catches at the end of the member, and an
    /// initializer that cannot complete at the end of its block.
    fn error_key(&self, class: &Class, error: &Message, analyzer: usize) -> Key {
        let offset = offset(error);
        let key = self.key(class, offset, analyzer);
        let text = &error.text.text;
        let is = |raw: &str, name: &str| {
            text.contains(&format!("compiler.err.{raw}"))
                || crate::diagnostics::plain::error_argument(text, name).is_some()
        };
        let spans = class.methods.iter().filter_map(|m| m.source_span.as_deref());
        let blocks = class.initializer_blocks.iter().map(|b| (b.offset, b.end));
        let statics = class.methods.iter().filter(|m| m.name == "<clinit>").flat_map(|m| &m.body);
        let statics = statics.filter_map(|s| match s.kind {
            Stmt::StaticBlock(offset, end, _) => Some((offset, end)),
            _ => None,
        });
        let within = |(start, end): &(usize, usize)| (*start..=*end).contains(&offset);
        let mut blocks = blocks.chain(statics);
        let end = if analyzer == 3 && is("unreported.exception", "unreported.exception.need.to.catch.or.throw") {
            blocks.chain(spans.map(|span| (span.start, span.end))).find(within)
        } else if analyzer == 1 && is("initializer.must", "initializer.must.be.able.to.complete.normally") {
            blocks.find(within)
        } else {
            None
        };
        let start = |end| if key.1 == offset { end } else { key.1 };
        end.map_or(key, |(_, end)| (key.0, start(end), key.2.max(end)))
    }

    /// Visits static initializers, then instance initializers and then methods. Since JDK 22,
    /// the first constructor that calls `super` runs the instance initializers. An error at the
    /// name of a field says that it is not assigned after them, or that it is unreachable.
    fn key(&self, class: &Class, offset: usize, analyzer: usize) -> Key {
        if let Some(field) = class.fields.iter().find(|f| f.offset == Some(offset)) {
            if analyzer == 1 {
                return (if field.flags & STATIC != 0 { 1 } else { 2 }, offset, offset);
            }
            return if field.flags & STATIC != 0 { (1, usize::MAX, offset) } else { (3, 0, offset) };
        }
        let spans = || class.methods.iter().filter_map(|m| Some((m, m.source_span.as_deref()?)));
        if let Some((_, span)) = spans().find(|(_, span)| (span.start..=span.end).contains(&offset)) {
            return (3, span.start, offset);
        }
        let block = class.initializer_blocks.iter().any(|b| (b.offset..=b.end).contains(&offset));
        let sites = class.hierarchy_sites.as_ref();
        let field = || {
            let starts = &sites?.initialized_fields;
            let (_, start) = starts[..starts.partition_point(|f| f.1 <= offset)].last()?;
            let between = |at: usize| (*start..=offset).contains(&at);
            let left = spans().any(|(_, span)| between(span.start))
                || class.initializer_blocks.iter().any(|b| between(b.offset))
                || class.fields.iter().any(|f| f.flags & STATIC != 0 && f.offset.is_some_and(between));
            (!left).then_some(())
        };
        if !block && field().is_none() {
            return (1, offset, offset);
        }
        if self.level < 22 {
            return (2, offset, offset);
        }
        let constructor = spans().find(|(m, _)| m.name == "<init>");
        (3, constructor.map_or(0, |(_, span)| span.start), offset)
    }
}
