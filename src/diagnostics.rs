use crate::classpath::Classes;
use crate::syntax::{CapturedType, Type};

pub struct TypeMismatch {
    pub offset: usize,
    pub from: Type,
    pub to: Type,
}

impl TypeMismatch {
    pub fn raw_message(&self, classes: &Classes<'_>) -> String {
        let key = if self.from.numeric() && self.to.numeric() {
            "possible.loss.of.precision"
        } else {
            "inconvertible.types"
        };
        let mut printer = TypePrinter {
            classes,
            captures: Vec::new(),
        };
        format!(
            "compiler.err.prob.found.req: (compiler.misc.{key}: {}, {})",
            printer.print(&self.from),
            printer.print(&self.to)
        )
    }
}

struct TypePrinter<'a> {
    classes: &'a Classes<'a>,
    captures: Vec<&'a CapturedType>,
}

impl<'a> TypePrinter<'a> {
    fn print(&mut self, ty: &'a Type) -> String {
        match ty {
            Type::Object(name) => self.classes.qualified_name(name),
            Type::Parameterized(name, args) => {
                let name = self.classes.qualified_name(name);
                self.parameterized(name, args)
            }
            Type::Member(outer, inner) => {
                let owner = self.print(outer);
                let binary = inner.class_name().unwrap();
                let simple = self
                    .classes
                    .find(&binary)
                    .ok()
                    .flatten()
                    .and_then(|c| c.member_name.as_deref())
                    .unwrap_or_else(|| binary.rsplit('$').next().unwrap());
                let name = format!("{owner}.{simple}");
                if let Type::Parameterized(_, args) = inner.as_ref() {
                    self.parameterized(name, args)
                } else {
                    name
                }
            }
            Type::Variable(name, _) => name.clone(),
            Type::Array(element) => format!("{}[]", self.print(element)),
            Type::Wildcard => "?".into(),
            Type::Extends(bound) => format!("? extends {}", self.print(bound)),
            Type::Super(bound) => format!("? super {}", self.print(bound)),
            Type::Capture(c) => {
                let index = self
                    .captures
                    .iter()
                    .position(|other| *other == c.as_ref())
                    .unwrap_or_else(|| {
                        self.captures.push(c);
                        self.captures.len() - 1
                    });
                format!(
                    "compiler.misc.type.captureof: {}, {}",
                    index + 1,
                    self.print(&c.wildcard)
                )
            }
            Type::Intersection(bounds) => bounds
                .iter()
                .map(|t| self.print(t))
                .collect::<Vec<_>>()
                .join("&"),
            Type::Boolean => "boolean".into(),
            Type::Byte => "byte".into(),
            Type::Char => "char".into(),
            Type::Short => "short".into(),
            Type::Int => "int".into(),
            Type::Long => "long".into(),
            Type::Float => "float".into(),
            Type::Double => "double".into(),
            Type::Void => "void".into(),
            Type::Null => "compiler.misc.type.null".into(),
        }
    }

    fn parameterized(&mut self, name: String, args: &'a [Type]) -> String {
        let args = args
            .iter()
            .map(|t| self.print(t))
            .collect::<Vec<_>>()
            .join(",");
        format!("{name}<{args}>")
    }
}
