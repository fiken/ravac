use super::*;
use std::cell::RefCell;
use std::collections::HashMap;

#[derive(Clone, Default)]
pub(crate) struct SimpleNames {
    symbols: HashMap<String, Option<String>>,
    captures: Vec<CapturedType>,
}

impl SimpleNames {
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
                self.add_class(classes, name);
                if let Type::Parameterized(_, arguments) = ty {
                    for argument in arguments {
                        self.add(classes, argument);
                    }
                }
            }
            Type::Member(outer, inner) => {
                self.add(classes, outer);
                self.add(classes, inner);
            }
            Type::Variable(name, bound) => {
                self.record(name, "");
                self.add(classes, bound);
            }
            Type::Array(t) | Type::Extends(t) | Type::Super(t) => self.add(classes, t),
            Type::Intersection(bounds) => {
                for t in bounds {
                    self.add(classes, t);
                }
            }
            Type::Capture(c) => {
                if !self.captures.contains(c) {
                    self.captures.push(c.as_ref().clone());
                }
                self.add(classes, &c.wildcard);
                self.add(classes, &c.upper);
            }
            _ => {}
        }
    }

    pub fn capture_index(&self, capture: &CapturedType) -> Option<usize> {
        self.captures.iter().position(|c| c == capture)
    }

    fn add_class(&mut self, classes: &Classes<'_>, binary: &str) {
        let short = classes.display_name(binary, false);
        self.record(short.rsplit('.').next().unwrap(), binary);
        if let Some((owner, _)) = enclosing_instance(classes, binary) {
            self.add_class(classes, owner);
        }
    }

    pub fn display(&self, classes: &Classes<'_>, binary: &str) -> String {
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
            classes.qualified_name(binary)
        } else {
            simple.into()
        }
    }
}

fn enclosing_instance<'a>(classes: &'a Classes<'_>, binary: &str) -> Option<(&'a str, &'a str)> {
    let class = classes.find(binary).ok()??;
    if class.flags & crate::syntax::STATIC != 0 {
        return None;
    }
    Some((class.enclosing.as_deref()?, class.member_name.as_deref()?))
}

pub(crate) struct NameScope<'a> {
    active: &'a RefCell<SimpleNames>,
    previous: SimpleNames,
}

impl<'a> NameScope<'a> {
    pub fn enter(classes: &'a Classes<'_>, collect: impl FnOnce(&mut SimpleNames)) -> Option<Self> {
        let active = classes.simple_names.as_deref()?;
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
