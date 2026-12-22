use super::*;
use crate::hash::HashMap;
use std::cell::RefCell;

pub(crate) struct FormatterOptions {
    pub simple_names: bool,
    pub where_clauses: bool,
    pub disambiguate_tvars: bool,
}

impl FormatterOptions {
    /// javac's rich formatter starts with every feature on, or off in raw diagnostics.
    pub fn new(raw: bool) -> Self {
        Self {
            simple_names: !raw,
            where_clauses: !raw,
            disambiguate_tvars: !raw,
        }
    }
}

#[derive(Clone, Default)]
pub(crate) struct SimpleNames {
    simplify: bool,
    abbreviate_captures: bool,
    pub variables: Vec<(String, Type, String)>,
    pub scoped_variables: Vec<(String, String)>,
    /// Labels of the type parameters of classes, by class and name.
    pub class_variables: Vec<(String, String, String)>,
    /// Labels of the type variables that the caller of an inapplicable method sees.
    pub caller_variables: Vec<(String, String)>,
    symbols: HashMap<String, Option<String>>,
    captures: Vec<CapturedType>,
}

impl SimpleNames {
    pub fn new(simplify: bool) -> Self {
        Self {
            simplify,
            ..Self::default()
        }
    }

    fn record(&mut self, simple: &str, symbol: &str) {
        self.symbols
            .entry(simple.into())
            .and_modify(|current| {
                if current.as_deref() != Some(symbol) {
                    *current = None;
                }
            })
            .or_insert_with(|| Some(symbol.into()));
    }

    pub fn add(&mut self, classes: &Classes<'_>, ty: &Type) {
        match ty {
            Type::Object(name) | Type::Parameterized(name, _) => {
                if self.simplify {
                    self.add_class(classes, name);
                }
                if let Type::Parameterized(_, arguments) = ty {
                    for argument in arguments {
                        self.add(classes, argument);
                    }
                }
            }
            // javac's RichDiagnosticFormatter visits a type's arguments before its enclosing type.
            Type::Member(outer, inner) => {
                self.add(classes, inner);
                self.add(classes, outer);
            }
            Type::Variable(name, bound) => {
                if self.simplify {
                    self.record(name, "");
                }
                self.add(classes, bound);
            }
            Type::Array(t, _) | Type::Extends(t) | Type::Super(t) => self.add(classes, t),
            Type::Intersection(bounds) => {
                for t in bounds {
                    self.add(classes, t);
                }
            }
            Type::Capture(c) => {
                let c = &c.unfolded();
                if !self.captures.contains(c) {
                    self.captures.push(c.as_ref().clone());
                } else if c.linked() {
                    return;
                }
                self.add(classes, &c.wildcard);
                if self.simplify {
                    self.add(classes, &c.upper);
                } else {
                    // javac's capture bounds hold only captures from the same conversion.
                    self.add_sibling_captures(classes, &c.upper, c.site);
                }
            }
            _ => {}
        }
    }

    fn add_sibling_captures(
        &mut self,
        classes: &Classes<'_>,
        ty: &Type,
        site: crate::syntax::CaptureSite,
    ) {
        match ty {
            Type::Capture(c) if c.site == site => self.add(classes, ty),
            Type::Parameterized(_, arguments) => {
                for argument in arguments {
                    self.add_sibling_captures(classes, argument, site);
                }
            }
            Type::Member(outer, inner) => {
                self.add_sibling_captures(classes, outer, site);
                self.add_sibling_captures(classes, inner, site);
            }
            Type::Array(t, _) | Type::Extends(t) | Type::Super(t) => {
                self.add_sibling_captures(classes, t, site);
            }
            Type::Intersection(bounds) => {
                for t in bounds {
                    self.add_sibling_captures(classes, t, site);
                }
            }
            _ => {}
        }
    }

    pub fn where_captures(&mut self, captures: &[CapturedType]) {
        self.abbreviate_captures = true;
        self.use_captures(captures);
    }

    pub fn has_captures(&self) -> bool {
        !self.captures.is_empty()
    }

    pub(crate) fn extend_captures(&mut self, captures: &[CapturedType]) {
        for capture in captures {
            if !self.captures.contains(capture) {
                self.captures.push(capture.clone());
            }
        }
    }

    pub fn capture_count(&self) -> usize {
        self.captures.len()
    }

    pub fn truncate_captures(&mut self, count: usize) {
        self.captures.truncate(count);
    }

    pub fn use_captures(&mut self, captures: &[CapturedType]) {
        self.captures.clear();
        self.captures.extend_from_slice(captures);
    }

    pub fn abbreviated_capture(&self, capture: &CapturedType) -> Option<usize> {
        self.abbreviate_captures
            .then(|| self.capture_index(capture))
            .flatten()
    }

    pub fn capture_index(&self, capture: &CapturedType) -> Option<usize> {
        self.captures.iter().position(|c| c == capture)
    }

    pub fn class_variable(&self, class: &str, name: &str) -> Option<&str> {
        self.class_variables
            .iter()
            .find(|(c, v, _)| c == class && v == name)
            .map(|(_, _, label)| label.as_str())
    }

    pub fn variable(&self, name: &str, bound: &Type) -> Option<&str> {
        self.scoped_variables
            .iter()
            .find(|(v, _)| v == name)
            .map(|(_, label)| label.as_str())
            .or_else(|| {
                self.variables
                    .iter()
                    .find(|(v, b, _)| v == name && b == bound)
                    .map(|(_, _, label)| label.as_str())
            })
    }

    /// The classes javac collects from a method symbol: its owner and those of its type.
    pub fn add_method(
        &mut self,
        classes: &Classes<'_>,
        owner: &crate::syntax::Class,
        method: &crate::syntax::Method,
    ) {
        self.add_symbol(classes, &owner.name);
        for ty in method.params.iter().map(|(_, t)| t).chain([&method.ret]) {
            self.add(classes, ty);
        }
        let signature = method.binary_signature.as_deref();
        for ty in signature.map(crate::signature::mentioned_types).unwrap_or_default() {
            self.add(classes, &ty);
        }
    }

    /// A class type, which also counts the classes it is an inner class of.
    pub fn add_class(&mut self, classes: &Classes<'_>, binary: &str) {
        self.add_symbol(classes, binary);
        if let Some((owner, _)) = enclosing_instance(classes, binary) {
            self.add_class(classes, owner);
        }
    }

    /// A class symbol, of which javac counts only its own name.
    pub fn add_symbol(&mut self, classes: &Classes<'_>, binary: &str) {
        let short = classes.display_name(binary, false);
        self.record(short.rsplit('.').next().unwrap(), binary);
    }

    /// The qualified and the simple name of a class, for `plain::render` to choose from.
    pub fn marked(&self, classes: &Classes<'_>, binary: &str, qualified: &str) -> String {
        if !self.simplify {
            return qualified.to_owned();
        }
        format!("\u{1}{qualified}\u{2}{}\u{3}", self.short(classes, binary))
    }

    fn short(&self, classes: &Classes<'_>, binary: &str) -> String {
        let short = classes.display_name(binary, false);
        let mut name = short.rsplit('.').next().unwrap().to_owned();
        let mut class = binary;
        while let Some((owner, _)) = enclosing_instance(classes, class) {
            let short = classes.display_name(owner, false);
            name = format!("{}.{name}", short.rsplit('.').next().unwrap());
            class = owner;
        }
        name
    }

    /// A class symbol as javac prints it: qualified when the message has another class of its
    /// name, else by its simple name after those of the classes it is an inner class of.
    pub fn display_symbol(&self, classes: &Classes<'_>, binary: &str) -> String {
        let short = classes.display_name(binary, false);
        let simple = short.rsplit('.').next().unwrap();
        let clash = |symbol: &Option<String>| symbol.as_deref() != Some(binary);
        if self.simplify && self.symbols.get(simple).is_some_and(clash) {
            return classes.display_name(binary, true);
        }
        if !self.simplify || classes.plain_from_raw() {
            return classes.qualified_name(binary);
        }
        self.short(classes, binary)
    }

    pub fn display(&self, classes: &Classes<'_>, binary: &str) -> String {
        if !self.simplify {
            return classes.display_name(binary, true);
        }
        if let Some((owner, member)) = enclosing_instance(classes, binary) {
            return format!("{}.{member}", self.display(classes, owner));
        }
        let short = classes.display_name(binary, false);
        let simple = short.rsplit('.').next().unwrap();
        if self
            .symbols
            .get(simple)
            .is_some_and(|symbol| symbol.as_deref() != Some(binary))
        {
            classes.display_name(binary, true)
        } else if classes.plain_from_raw() {
            classes.qualified_name(binary)
        } else {
            simple.into()
        }
    }
}

/// A class symbol in raw diagnostics. The name of an anonymous class is empty, so those of its
/// members are not qualified.
pub(crate) fn raw_symbol(classes: &Classes<'_>, binary: &str) -> String {
    let name = classes.display_name(binary, true);
    let mut class = binary;
    while let Some(owner) = classes.find(class).ok().flatten().and_then(|c| c.enclosing.as_deref()) {
        if classes.find(owner).ok().flatten().is_some_and(|c| c.anonymous.is_some())
            && let Some(member) = name.strip_prefix(&*classes.display_name(owner, true))
        {
            return member[1..].to_owned();
        }
        class = owner;
    }
    classes.qualified_name(binary)
}

/// The simple name in a name from `Classes::qualified_name`.
pub(crate) fn simple(name: &str) -> &str {
    let name = name.trim_end_matches('\u{3}');
    name.rsplit(['.', '\u{1}', '\u{2}']).next().unwrap()
}

fn enclosing_instance<'a>(classes: &'a Classes<'_>, binary: &str) -> Option<(&'a str, &'a str)> {
    let class = classes.find(binary).ok()??;
    if class.flags & crate::syntax::STATIC != 0 {
        return None;
    }
    Some((class.enclosing.as_deref()?, class.member_name.as_deref()?))
}

/// Whether a warning names classes by simple name: javac's rich formatter does outside raw
/// diagnostics unless `formatterOptions` says otherwise.
pub(crate) fn simplified(classes: &Classes<'_>, raw: bool) -> bool {
    let formatter = classes.simple_names();
    !raw && formatter.is_none_or(|names| names.borrow().simplify)
}

pub(crate) struct NameScope<'a> {
    active: &'a RefCell<SimpleNames>,
    previous: SimpleNames,
}

impl<'a> NameScope<'a> {
    pub fn enter(classes: &'a Classes<'_>, collect: impl FnOnce(&mut SimpleNames)) -> Option<Self> {
        let active = classes.simple_names()?;
        let mut names = active.borrow().clone();
        collect(&mut names);
        Some(Self {
            active,
            previous: active.replace(names),
        })
    }
}

impl Drop for NameScope<'_> {
    fn drop(&mut self) {
        self.active.replace(std::mem::take(&mut self.previous));
    }
}

pub fn type_parameters(classes: &Classes<'_>, vars: &str) -> String {
    if !classes.disambiguate_tvars.get() || vars.is_empty() {
        return vars.into();
    }
    let names = classes.simple_names().unwrap().borrow();
    vars.split(',')
        .map(|v| {
            let label = names
                .scoped_variables
                .iter()
                .find(|(n, _)| n == v)
                .map_or(v, |(_, label)| label);
            match classes.plain_from_raw() {
                true => super::notes::parameter(v, label),
                false => label.to_owned(),
            }
        })
        .collect::<Vec<_>>()
        .join(",")
}

pub fn mentions_variable(ty: &Type, name: &str) -> bool {
    match ty {
        Type::Variable(v, _) => **v == *name,
        Type::Array(t, _) | Type::Extends(t) | Type::Super(t) => mentions_variable(t, name),
        Type::Parameterized(_, args) | Type::Intersection(args) => {
            args.iter().any(|t| mentions_variable(t, name))
        }
        Type::Member(outer, inner) => {
            mentions_variable(outer, name) || mentions_variable(inner, name)
        }
        _ => false,
    }
}
