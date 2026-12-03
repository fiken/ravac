use std::collections::HashMap;

#[derive(Clone)]
pub struct Annotation {
    pub type_use: Option<TypeUse>,
    pub from_component: bool,
    pub name: String,
    pub values: Vec<(String, Value)>,
}

#[derive(Clone, Default, PartialEq, Eq)]
pub struct TypeUse {
    pub target: TypeTarget,
    pub path: Vec<[u8; 2]>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum TypeTarget {
    #[default]
    Declared,
    Supertype(u16),
    Parameter {
        method: bool,
        index: u8,
    },
    Bound {
        method: bool,
        index: u8,
        bound: u8,
    },
    Throws(u16),
    Invocation(u8),
    New,
}

#[derive(Clone)]
pub enum Value {
    Expression(std::rc::Rc<crate::syntax::Expr>),
    String(String),
    Bool(bool),
    Int(i32),
    Long(i64),
    Member(Option<String>, String),
    Class(String),
    Array(Vec<Value>),
    Annotation(Box<Annotation>),
}

impl From<crate::constant::Constant> for Value {
    fn from(value: crate::constant::Constant) -> Self {
        use crate::constant::Constant;
        match value {
            Constant::Text(v) => Self::String(v),
            Constant::Bool(v) => Self::Bool(v),
            Constant::Int(v) => Self::Int(v),
            Constant::Long(v) => Self::Long(v),
        }
    }
}

#[derive(Default, PartialEq, Eq, Clone, Copy)]
pub enum Retention {
    Source,
    #[default]
    Class,
    Runtime,
}

#[derive(Default)]
pub struct Definition {
    pub retention: Retention,
    pub container: Option<String>,
    pub targets: Option<std::collections::HashSet<String>>,
    pub elements: HashMap<String, Element>,
}

pub struct Element {
    pub offset: Option<usize>,
    pub descriptor: String,
    pub default: ElementDefault,
}

pub enum ElementDefault {
    Required,
    Binary,
    Source(Value),
}

impl Definition {
    pub fn from_annotations(items: &[Annotation]) -> crate::syntax::Result<Self> {
        let mut def = Self::default();
        for a in items {
            let Some((_, value)) = a.values.iter().find(|(name, _)| name == "value") else {
                continue;
            };
            match a.name.as_str() {
                "java/lang/annotation/Repeatable" => {
                    let Value::Class(descriptor) = value else {
                        return Err("invalid @Repeatable container".into());
                    };
                    def.set_container(descriptor)?;
                }
                "java/lang/annotation/Retention" => {
                    let Value::Member(_, policy) = value else {
                        return Err("invalid @Retention".into());
                    };
                    def.retention = match policy.as_str() {
                        "RUNTIME" => Retention::Runtime,
                        "CLASS" => Retention::Class,
                        "SOURCE" => Retention::Source,
                        _ => return Err("invalid retention policy".into()),
                    };
                }
                "java/lang/annotation/Target" => {
                    let values = match value {
                        Value::Array(values) => values.as_slice(),
                        single => std::slice::from_ref(single),
                    };
                    let mut targets = std::collections::HashSet::new();
                    for target in values {
                        let Value::Member(_, kind) = target else {
                            return Err("invalid @Target".into());
                        };
                        if !targets.insert(kind.clone()) {
                            return Err(format!("duplicate @Target {kind}"));
                        }
                    }
                    def.targets = Some(targets);
                }
                _ => {}
            }
        }
        Ok(def)
    }

    pub fn set_container(&mut self, descriptor: &str) -> crate::syntax::Result<()> {
        let name = descriptor
            .strip_prefix('L')
            .and_then(|s| s.strip_suffix(';'))
            .ok_or("expected annotation type as @Repeatable container")?;
        self.container = Some(name.into());
        Ok(())
    }
}

pub fn check_cycles(
    units: &[crate::syntax::Class],
    classes: &crate::classpath::Classes<'_>,
    mut report: impl FnMut(usize, usize, String),
) -> crate::syntax::Result<()> {
    use crate::syntax::Class;
    use std::collections::HashSet;

    fn elements(class: &Class) -> impl DoubleEndedIterator<Item = &Element> {
        class
            .methods
            .iter()
            .filter_map(|method| class.definition.as_ref()?.elements.get(&method.name))
    }

    enum Visit<'a> {
        Element(&'a Element, usize),
        Finish(&'a str),
    }

    let mut complete = HashSet::new();
    for (unit, root) in units
        .iter()
        .enumerate()
        .filter(|(_, class)| class.definition.is_some())
    {
        let mut active = HashSet::from([root.name.as_str()]);
        let mut stack: Vec<_> = elements(root)
            .rev()
            .filter_map(|e| Some(Visit::Element(e, e.offset?)))
            .collect();
        while let Some(visit) = stack.pop() {
            let (element, offset) = match visit {
                Visit::Element(element, offset) => (element, offset),
                Visit::Finish(name) => {
                    active.remove(name);
                    complete.insert(name);
                    continue;
                }
            };
            let descriptor = element.descriptor.trim_start_matches('[');
            let Some(name) = descriptor
                .strip_prefix('L')
                .and_then(|ty| ty.strip_suffix(';'))
            else {
                continue;
            };
            if matches!(name, "java/lang/Class" | "java/lang/String") || complete.contains(name) {
                continue;
            }
            let Some(class) = classes.find(name)?.filter(|c| c.definition.is_some()) else {
                continue;
            };
            if !active.insert(name) {
                let mut owner = class;
                let mut members = Vec::new();
                while let (Some(enclosing), Some(member)) = (&owner.enclosing, &owner.member_name) {
                    let Some(parent) = classes.find(enclosing)? else {
                        break;
                    };
                    members.push(member.as_str());
                    owner = parent;
                }
                let mut qualified = owner.name.replace('/', ".");
                for member in members.into_iter().rev() {
                    qualified.push('.');
                    qualified.push_str(member);
                }
                report(unit, offset, qualified);
                continue;
            }
            stack.push(Visit::Finish(name));
            stack.extend(elements(class).map(|e| Visit::Element(e, offset)));
        }
        complete.insert(root.name.as_str());
    }
    Ok(())
}
