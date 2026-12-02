use std::collections::HashMap;

#[derive(Clone)]
pub struct Annotation {
    pub from_component: bool,
    pub name: String,
    pub values: Vec<(String, Value)>,
}

#[derive(Clone)]
pub enum Value {
    String(String),
    Bool(bool),
    Int(i32),
    Enum(String, String),
    Class(String),
    Array(Vec<Value>),
    Annotation(Box<Annotation>),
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
    pub targets: Option<std::collections::HashSet<String>>,
    pub elements: HashMap<String, Element>,
}

pub struct Element {
    pub descriptor: String,
    pub has_default: bool,
}
