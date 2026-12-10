use crate::diagnostics::{DeclarationError, LexicalError, RestrictedUse};
mod annotations;
mod declared_types;
use declared_types::{DimensionMode, prepend};
mod doc_comments;
mod enums;
mod identifiers;
pub(crate) mod imports;
pub(crate) mod missing;
mod modifiers;
pub mod module;
mod numbers;
mod patterns;
pub(crate) mod records;
mod sealed;
mod unnamed;
mod words;
pub use imports::ImportPrelude;
pub use sealed::Sealing;
pub use words::release_pending as release_token_pages;
mod pretty;
mod strings;
mod switches;
pub(crate) mod unicode;
use crate::annotation::{
    Annotation, Definition, Element, ElementDefault, TypeTarget, TypeUse, Value,
};
use crate::hash::{HashMap, HashSet};
use crate::lint::Deferral;
use std::ops::Range;
use std::rc::Rc;

pub type Result<T> = std::result::Result<T, String>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Type {
    Float,
    Double,
    Char,
    Byte,
    Short,
    Long,
    Boolean,
    Int,
    Void,
    Array(Box<Type>),
    Object(String),
    Variable(String, VariableBound),
    Capture(Box<CapturedType>),
    Intersection(Vec<Type>),
    Parameterized(String, Vec<Type>),
    Member(Box<Type>, Box<Type>),
    Wildcard,
    Extends(Box<Type>),
    Super(Box<Type>),
    Null,
}

pub(crate) const FRESH_VARIABLE: &str = "#fresh.";

#[derive(Clone, Default, Debug)]
pub(crate) struct VariableDeclaration {
    resolved: std::cell::OnceCell<std::rc::Weak<Type>>,
    owner: Option<Rc<str>>,
    hidden: bool,
    incomplete: bool,
}

impl VariableDeclaration {
    pub(crate) fn incomplete(owner: Option<Rc<str>>) -> Rc<Self> {
        Rc::new(Self {
            owner,
            incomplete: true,
            ..Self::default()
        })
    }

    pub(crate) fn lexical(owner: Rc<str>, hidden: bool) -> Rc<Self> {
        Rc::new(Self {
            owner: Some(owner),
            hidden,
            ..Self::default()
        })
    }
}

#[derive(Clone, Debug)]
pub struct VariableBound {
    upper: Rc<Type>,
    declaration: Option<Rc<VariableDeclaration>>,
}

impl From<Type> for VariableBound {
    fn from(upper: Type) -> Self {
        Self {
            upper: Rc::new(upper),
            declaration: None,
        }
    }
}

impl VariableBound {
    pub(crate) fn incomplete(&self) -> bool {
        self.declaration.as_ref().is_some_and(|d| d.incomplete)
    }

    pub(crate) fn recursive(upper: Type, link: Rc<VariableDeclaration>) -> Self {
        Self {
            upper: Rc::new(upper),
            declaration: Some(link),
        }
    }

    pub(crate) fn complete(upper: Type, link: Option<Rc<VariableDeclaration>>) -> Self {
        let bound = Self {
            upper: Rc::new(upper),
            declaration: link,
        };
        if let Some(link) = &bound.declaration {
            let _ = link.resolved.set(Rc::downgrade(&bound.upper));
        }
        bound
    }

    pub(crate) fn same_declaration(&self, other: &Self) -> bool {
        matches!((&self.declaration, &other.declaration), (Some(a), Some(b)) if Rc::ptr_eq(a,b))
    }

    pub(crate) fn lexical_owner(&self) -> Option<&str> {
        self.declaration.as_ref()?.owner.as_deref()
    }

    pub(crate) fn same_lexical_owner(&self, other: &Self) -> Option<bool> {
        Some(
            self.declaration.as_ref()?.owner.as_ref()?
                == other.declaration.as_ref()?.owner.as_ref()?,
        )
    }

    pub(crate) fn hidden_owner(&self) -> Option<&str> {
        self.declaration
            .as_ref()
            .filter(|d| d.hidden)?
            .owner
            .as_deref()
    }

    pub(crate) fn same_scope(&self, other: &Self) -> bool {
        self.hidden_owner() == other.hidden_owner()
    }

    pub fn resolved(&self) -> Rc<Type> {
        self.declaration
            .as_ref()
            .and_then(|link| link.resolved.get()?.upgrade())
            .unwrap_or_else(|| self.upper.clone())
    }
}

impl PartialEq for VariableBound {
    fn eq(&self, other: &Self) -> bool {
        self.upper == other.upper && self.same_scope(other)
    }
}

impl Eq for VariableBound {}

impl std::ops::Deref for VariableBound {
    type Target = Type;
    fn deref(&self) -> &Type {
        &self.upper
    }
}

impl std::ops::DerefMut for VariableBound {
    fn deref_mut(&mut self) -> &mut Type {
        Rc::make_mut(&mut self.upper)
    }
}

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
pub enum CapturePass {
    Checked,
    Speculative,
    Applicability(usize),
}

// The address in `Applicability` differs between runs, and messages must not.
impl std::fmt::Debug for CapturePass {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Checked => "Checked",
            Self::Speculative => "Speculative",
            Self::Applicability(_) => "Applicability",
        })
    }
}

#[derive(Clone, Eq)]
pub struct CapturedType {
    pub pass: CapturePass,
    pub owner: String,
    pub site: usize,
    pub index: usize,
    pub wildcard: Type,
    pub upper: Type,
}

// `site` is an address, left out for the same reason.
impl std::fmt::Debug for CapturedType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CapturedType")
            .field("pass", &self.pass)
            .field("owner", &self.owner)
            .field("index", &self.index)
            .field("wildcard", &self.wildcard)
            .field("upper", &self.upper)
            .finish_non_exhaustive()
    }
}

impl std::hash::Hash for Type {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        std::mem::discriminant(self).hash(state);
        match self {
            Self::Array(t) | Self::Extends(t) | Self::Super(t) => t.hash(state),
            Self::Object(name) | Self::Variable(name, _) => name.hash(state),
            Self::Capture(c) => (&c.owner, c.site, c.index, c.pass).hash(state),
            Self::Intersection(ts) => ts.hash(state),
            Self::Parameterized(name, args) => (name, args).hash(state),
            Self::Member(outer, inner) => (outer, inner).hash(state),
            _ => {}
        }
    }
}

impl PartialEq for CapturedType {
    fn eq(&self, other: &Self) -> bool {
        self.pass == other.pass
            && self.site == other.site
            && self.index == other.index
            && self.owner == other.owner
            && self.wildcard == other.wildcard
    }
}

impl Type {
    pub fn from_bounds(mut bounds: Vec<Type>) -> Self {
        match bounds.len() {
            0 => Self::Object("java/lang/Object".into()),
            1 => bounds.pop().unwrap(),
            _ => Self::Intersection(bounds),
        }
    }

    pub fn intersection_bounds(&self) -> Option<&[Type]> {
        match self {
            Self::Intersection(bounds) => Some(bounds),
            Self::Variable(_, bound) => bound.intersection_bounds(),
            Self::Capture(c) => c.upper.intersection_bounds(),
            _ => None,
        }
    }

    pub fn width(&self) -> i32 {
        match self {
            Self::Long | Self::Double => 2,
            Self::Void => 0,
            _ => 1,
        }
    }
    pub fn numeric_kind(&self) -> u8 {
        match self {
            Self::Double => 3,
            Self::Float => 2,
            Self::Long => 1,
            _ => 0,
        }
    }
    /// `byte`, `short`, `char` or `int`.
    pub fn int_subrange(&self) -> bool {
        matches!(self, Self::Char | Self::Byte | Self::Short | Self::Int)
    }
    pub fn numeric(&self) -> bool {
        matches!(
            self,
            Self::Char
                | Self::Byte
                | Self::Short
                | Self::Int
                | Self::Long
                | Self::Float
                | Self::Double
        )
    }

    pub(crate) fn erroneous(&self, missing: &impl Fn(&str) -> Result<bool>) -> Result<bool> {
        match self {
            Self::Object(name) => missing(name),
            Self::Parameterized(name, args) => {
                if missing(name)? {
                    return Ok(true);
                }
                for arg in args {
                    if arg.erroneous(missing)? {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            Self::Member(owner, member) => {
                Ok(owner.erroneous(missing)? || member.erroneous(missing)?)
            }
            Self::Array(ty) => ty.erroneous(missing),
            _ => Ok(false),
        }
    }

    pub(crate) fn direct_arguments(&self) -> &[Type] {
        match self {
            Self::Member(_, leaf) => leaf.direct_arguments(),
            Self::Parameterized(_, args) => args,
            _ => &[],
        }
    }

    pub(crate) fn direct_wildcard(&self) -> Option<&Type> {
        self.direct_arguments()
            .iter()
            .find(|arg| matches!(arg, Self::Wildcard | Self::Extends(_) | Self::Super(_)))
    }

    pub fn declared_name(&self) -> Option<&str> {
        match self {
            Self::Member(_, inner) => inner.declared_name(),
            Self::Object(name) | Self::Parameterized(name, _) => Some(name),
            _ => None,
        }
    }

    pub fn class_name(&self) -> Option<std::borrow::Cow<'_, str>> {
        match self {
            Self::Variable(_, bound) => bound.class_name(),
            Self::Capture(c) => c.upper.class_name(),
            Self::Intersection(bounds) => bounds[0].class_name(),
            Self::Array(_) => Some(self.descriptor().into()),
            _ => self.declared_name().map(Into::into),
        }
    }
    pub fn unbounded_wildcard(&self) -> bool {
        matches!(self, Self::Wildcard)
            || matches!(self, Self::Extends(bound) if matches!(&**bound, Self::Object(name) if name == "java/lang/Object"))
    }

    pub fn reifiable(&self) -> bool {
        match self {
            Self::Variable(..) | Self::Intersection(_) | Self::Capture(_) => false,
            Self::Array(element) => element.reifiable(),
            Self::Member(outer, inner) => outer.reifiable() && inner.reifiable(),
            Self::Parameterized(_, args) => args.iter().all(Self::unbounded_wildcard),
            _ => true,
        }
    }
    pub fn member_lookup_bound(&self) -> &Self {
        match self {
            Self::Variable(_, bound) => bound.member_lookup_bound(),
            Self::Capture(c) => c.upper.member_lookup_bound(),
            ty => ty,
        }
    }

    pub fn capture_upper_bound(&self) -> &Self {
        match self {
            Self::Capture(c) => c.upper.capture_upper_bound(),
            t => t,
        }
    }

    pub fn read_type(self) -> Self {
        match self {
            Self::Extends(bound) => *bound,
            Self::Super(_) | Self::Wildcard => Self::Object("java/lang/Object".into()),
            other => other,
        }
    }
    fn with_dimensions(self, n: usize) -> Result<Type> {
        if n > 255 {
            return Err("array exceeds JVM dimension limit".into());
        }
        Ok(self.array_of(n))
    }
    pub fn array_of(self, dimensions: usize) -> Self {
        (0..dimensions).fold(self, |t, _| Self::Array(Box::new(t)))
    }
    pub(crate) fn denotable(&self) -> bool {
        match self {
            Self::Variable(name, _) if name.starts_with(FRESH_VARIABLE) => false,
            Self::Intersection(_) | Self::Capture(_) => false,
            Self::Array(t) | Self::Super(t) | Self::Extends(t) => t.denotable(),
            Self::Member(owner, member) => owner.denotable() && member.denotable(),
            Self::Parameterized(_, args) => args.iter().all(Self::denotable),
            _ => true,
        }
    }

    pub fn upward_projection(&self) -> Option<Type> {
        self.project(true, &mut Vec::new()).ok().flatten()
    }

    // An unchanged projection is None; a downward projection can also be undefined.
    fn project(
        &self,
        upwards: bool,
        visiting: &mut Vec<String>,
    ) -> std::result::Result<Option<Type>, ()> {
        let projected = match self {
            Self::Variable(name, bound) if name.starts_with(FRESH_VARIABLE) => {
                if !upwards {
                    return Err(());
                }
                if visiting.contains(name) {
                    return Ok(Some(Self::Object("java/lang/Object".into())));
                }
                visiting.push(name.clone());
                let upper = bound.resolved();
                let result = upper.project(true, visiting);
                visiting.pop();
                Some(result?.unwrap_or_else(|| (*upper).clone()))
            }
            Self::Capture(c) => {
                let bound = if upwards {
                    &c.upper
                } else if let Self::Super(lower) = &c.wildcard {
                    lower
                } else {
                    return Err(());
                };
                Some(
                    bound
                        .project(upwards, visiting)?
                        .unwrap_or_else(|| bound.clone()),
                )
            }
            Self::Member(outer, inner) => {
                let owner = outer.project(upwards, visiting)?;
                let local = inner.project(upwards, visiting)?;
                (owner.is_some() || local.is_some()).then(|| {
                    Self::Member(
                        Box::new(owner.unwrap_or_else(|| (**outer).clone())),
                        Box::new(local.unwrap_or_else(|| (**inner).clone())),
                    )
                })
            }
            Self::Intersection(bounds) => {
                let mut projected = None;
                for (i, bound) in bounds.iter().enumerate() {
                    if let Some(value) = bound.project(upwards, visiting)? {
                        projected.get_or_insert_with(|| bounds.clone())[i] = value;
                    }
                }
                projected.map(Self::Intersection)
            }
            Self::Array(t) => t
                .project(upwards, visiting)?
                .map(|element| element.array_of(1)),
            Self::Parameterized(name, args) => {
                let mut projected = None;
                for (i, arg) in args.iter().enumerate() {
                    let replacement = match arg {
                        Self::Variable(name, _) if visiting.contains(name) => Some(Self::Wildcard),
                        Self::Extends(t) => t
                            .project(upwards, visiting)?
                            .map(|ty| Self::Extends(ty.into())),
                        Self::Super(t) => match t.project(!upwards, visiting) {
                            Ok(t) => t.map(|ty| Self::Super(ty.into())),
                            Err(()) => Some(Self::Wildcard),
                        },
                        Self::Capture(c) if upwards => Some(c.wildcard.clone()),
                        t => match t.project(upwards, visiting)? {
                            None => None,
                            Some(t) if upwards => Some(Self::Extends(t.into())),
                            Some(_) => return Err(()),
                        },
                    };
                    if let Some(ty) = replacement {
                        projected.get_or_insert_with(|| args.clone())[i] = ty;
                    }
                }
                projected.map(|args| Self::Parameterized(name.clone(), args))
            }
            _ => None,
        };
        Ok(projected)
    }
    pub(crate) fn contains_variable(&self, check: &impl Fn(&Type) -> bool) -> bool {
        match self {
            Self::Variable(..) => check(self),
            Self::Array(t) | Self::Super(t) | Self::Extends(t) => t.contains_variable(check),
            Self::Parameterized(_, args) | Self::Intersection(args) => {
                args.iter().any(|t| t.contains_variable(check))
            }
            Self::Member(owner, inner) => {
                owner.contains_variable(check) || inner.contains_variable(check)
            }
            _ => false,
        }
    }

    pub(crate) fn has_hidden_owner(&self) -> bool {
        self.contains_variable(&|v| matches!(v, Self::Variable(_, b) if b.hidden_owner().is_some()))
    }

    pub(crate) fn contains_capture(&self) -> bool {
        match self {
            Self::Capture(_) => true,
            Self::Variable(_, t) => t.contains_capture(),
            Self::Array(t) | Self::Super(t) | Self::Extends(t) => t.contains_capture(),
            Self::Member(owner, t) => owner.contains_capture() || t.contains_capture(),
            Self::Intersection(ts) | Self::Parameterized(_, ts) => {
                ts.iter().any(Self::contains_capture)
            }
            _ => false,
        }
    }
    pub fn captures_from(&self, expr: &Expr) -> bool {
        match self {
            Self::Member(outer, inner) => outer.captures_from(expr) || inner.captures_from(expr),
            Self::Capture(c) => c.site == std::ptr::from_ref(expr) as usize,
            Self::Parameterized(_, args) | Self::Intersection(args) => {
                args.iter().any(|t| t.captures_from(expr))
            }
            Self::Array(t) | Self::Super(t) | Self::Extends(t) => t.captures_from(expr),
            _ => false,
        }
    }
    pub fn descriptor(&self) -> String {
        let mut out = String::new();
        self.push_descriptor(&mut out);
        out
    }

    pub fn push_descriptor(&self, out: &mut String) {
        match self {
            Self::Boolean => out.push('Z'),
            Self::Char => out.push('C'),
            Self::Byte => out.push('B'),
            Self::Short => out.push('S'),
            Self::Int => out.push('I'),
            Self::Long => out.push('J'),
            Self::Float => out.push('F'),
            Self::Double => out.push('D'),
            Self::Void => out.push('V'),
            Self::Array(element) => {
                out.push('[');
                element.push_descriptor(out);
            }
            Self::Object(name) | Self::Parameterized(name, _) => {
                out.reserve(name.len() + 2);
                out.push('L');
                out.push_str(name);
                out.push(';');
            }
            Self::Null => out.push_str("null"),
            Self::Member(_, t) | Self::Extends(t) => t.push_descriptor(out),
            Self::Variable(_, bound) => bound.push_descriptor(out),
            Self::Capture(c) => c.upper.push_descriptor(out),
            Self::Intersection(bounds) => bounds[0].push_descriptor(out),
            Self::Super(_) | Self::Wildcard => out.push_str("Ljava/lang/Object;"),
        }
    }

    pub fn runtime_class_type(&self) -> Self {
        Self::Parameterized(
            "java/lang/Class".into(),
            vec![Self::Extends(Box::new(self.erased()))],
        )
    }
    pub fn erased(&self) -> Self {
        match self {
            Self::Array(element) => Self::Array(Box::new(element.erased())),
            Self::Variable(_, bound) => bound.erased(),
            Self::Extends(bound) => bound.erased(),
            Self::Capture(c) => c.upper.erased(),
            Self::Intersection(bounds) => bounds[0].erased(),
            Self::Member(_, inner) => inner.erased(),
            Self::Parameterized(name, _) => Self::Object(name.clone()),
            Self::Super(_) | Self::Wildcard => Self::Object("java/lang/Object".into()),
            other => other.clone(),
        }
    }
    pub fn signature(&self) -> String {
        let mut out = String::new();
        self.push_signature(&mut out);
        out
    }

    pub fn push_signature(&self, out: &mut String) {
        match self {
            Self::Member(outer, inner) => {
                outer.push_signature(out);
                out.pop();
                out.push('.');
                let start = out.len();
                inner.push_signature(out);
                let prefix = outer.class_name().unwrap().len() + 2;
                out.replace_range(start..start + prefix, "");
            }
            Self::Array(element) => {
                out.push('[');
                element.push_signature(out);
            }
            Self::Variable(name, _) => {
                out.push('T');
                out.push_str(name);
                out.push(';');
            }
            Self::Wildcard => out.push('*'),
            Self::Extends(t) => {
                out.push('+');
                t.push_signature(out);
            }
            Self::Super(t) => {
                out.push('-');
                t.push_signature(out);
            }
            Self::Parameterized(name, args) => {
                out.push('L');
                out.push_str(name);
                out.push('<');
                for arg in args {
                    arg.push_signature(out);
                }
                out.push_str(">;");
            }
            _ => self.push_descriptor(out),
        }
    }
    /// Whether `signature` equals `descriptor`.
    pub fn signature_is_descriptor(&self) -> bool {
        match self {
            Self::Array(element) => element.signature_is_descriptor(),
            Self::Member(..)
            | Self::Variable(..)
            | Self::Parameterized(..)
            | Self::Wildcard
            | Self::Extends(_)
            | Self::Super(_) => false,
            _ => true,
        }
    }
    pub fn reference(&self) -> bool {
        matches!(
            self,
            Self::Variable(..)
                | Self::Capture(_)
                | Self::Intersection(_)
                | Self::Object(_)
                | Self::Member(..)
                | Self::Parameterized(..)
                | Self::Array(_)
                | Self::Null
                | Self::Extends(_)
                | Self::Super(_)
                | Self::Wildcard
        )
    }
}

pub const PUBLIC: u16 = 1;
pub const PRIVATE: u16 = 2;
pub const PROTECTED: u16 = 4;
pub const STATIC: u16 = 8;
pub const FINAL: u16 = 16;
pub const INTERFACE: u16 = 0x0200;
pub const NATIVE: u16 = 0x0100;
pub const ABSTRACT: u16 = 0x0400;
pub const STRICTFP: u16 = 0x0800;
pub const SYNTHETIC: u16 = 0x1000;
pub const VOLATILE: u16 = 0x0040;
pub(crate) const BRIDGE: u16 = 0x0040;
const SYNCHRONIZED: u16 = 0x0020;
pub const TRANSIENT: u16 = 0x0080;
pub const VARARGS: u16 = 0x0080;
pub const ANNOTATION: u16 = 0x2000;
pub const ENUM: u16 = 0x4000;
pub const ASSERTIONS_DISABLED: &str = "$assertionsDisabled";

pub struct RecordComponent {
    pub name: String,
    /// Name position in a source record.
    pub offset: Option<usize>,
    pub type_offset: usize,
    pub ty: Type,
    pub annotations: Vec<Annotation>,
    pub(crate) varargs: bool,
}

#[derive(Default)]
pub struct Anonymous {
    pub first_argument: Option<usize>,
    pub qualified: bool,
    pub diamond: bool,
    pub generic_parent: std::cell::OnceCell<Type>,
    pub(crate) probed_parent: std::cell::RefCell<Option<Type>>,
    pub diamond_outer: Option<Box<Type>>,
    pub super_constructor: std::cell::OnceCell<SuperConstructor>,
    pub enclosing_method: Option<(String, String)>,
    /// Annotations on the superclass's leaf type. javac places them on the enclosing method's `new`
    /// instruction with the anonymous class's inner-type path.
    pub new_annotations: Vec<Annotation>,
    pub bindings: std::cell::OnceCell<Vec<Capture>>,
    /// Created in a non-static context outside `this(...)`/`super(...)`, so the constructor takes
    /// the enclosing instance as its first parameter, as for inner classes.
    pub has_outer: std::cell::Cell<bool>,
    pub created_before_super: std::cell::Cell<bool>,
    pub constructor: std::cell::OnceCell<Method>,
    /// Final fields of the class creating the anonymous class that remain unassigned at that point.
    /// javac reports reads in the anonymous class's initializers.
    pub unassigned_fields: std::cell::OnceCell<(String, std::cell::RefCell<HashSet<String>>)>,
    /// First reads of the creator's fields in the anonymous class's initializers, and whether
    /// they were reported. javac's `Flow` checks them again for each constructor.
    pub outer_reads: std::cell::RefCell<Vec<(String, usize, bool)>>,
    pub enclosing_handlers: std::cell::OnceCell<Vec<Type>>,
    pub(crate) initializer_thrown: std::cell::RefCell<Vec<crate::compile::Thrown>>,
    /// Constructor `throws` as set by javac's `Flow`. Prepend initializer exceptions, then
    /// superclass constructor exceptions.
    pub exceptions: std::cell::OnceCell<Vec<String>>,
    pub bytecode: std::cell::OnceCell<std::cell::RefCell<Option<crate::compile::ClassOutput>>>,
}

/// Superclass constructor invoked by an anonymous class. The anonymous constructor inherits
/// parameter names and modifiers and supplies the superclass's enclosing instance and captures from
/// its own.
pub struct SuperConstructor {
    pub qualifier: Option<Type>,
    pub bridge: Option<(String, usize)>,
    pub descriptor: String,
    pub params: Vec<(String, Type)>,
    pub final_params: Names,
    pub varargs: bool,
    pub outer: Option<String>,
    pub captures: Vec<String>,
    pub exceptions: Vec<Type>,
    pub thrown: Vec<Type>,
}

pub struct Capture {
    pub erroneous: bool,
    pub resource_use: Option<Rc<std::cell::Cell<bool>>>,
    pub initially_unassigned: bool,
    pub readonly: bool,
    pub reads: std::cell::RefCell<crate::diagnostics::CaptureSites>,
    pub writes: std::cell::RefCell<crate::diagnostics::CaptureSites>,
    pub uninitialized: std::cell::RefCell<Vec<usize>>,
    pub local: String,
    pub field: Field,
    pub used: std::cell::Cell<bool>,
}

pub enum LocalNameConflict {
    Duplicate,
    Shadowed(String),
}

pub enum LocalInitializer {
    Block { is_static: bool },
    Lambda { is_static: bool },
    Field(usize),
}

#[derive(Clone, Copy)]
struct InitializerContext {
    is_static: bool,
    outer_lambdas: usize,
    field: Option<usize>,
}

struct RecordConstructor {
    class_depth: usize,
    lambda_depth: usize,
    first_is_this: Option<bool>,
}

#[derive(Default)]
pub struct LocalClass {
    pub name_conflict: Option<LocalNameConflict>,
    pub initializer: Option<LocalInitializer>,
    pub bindings: std::cell::OnceCell<Vec<Capture>>,
    /// Constant variables of the enclosing method in scope, which annotations may name.
    pub constants: std::cell::OnceCell<Vec<Field>>,
    pub has_outer: std::cell::Cell<bool>,
    pub name: String,
    pub enclosing_method: Option<(String, String)>,
}

impl LocalClass {
    pub fn is_duplicate(&self) -> bool {
        matches!(self.name_conflict, Some(LocalNameConflict::Duplicate))
    }
}

/// Allocate on the first bridge so reading an empty list avoids writing to the class inherited by a
/// forked child.
#[derive(Default)]
pub struct ProtectedCalls(std::cell::OnceCell<std::cell::RefCell<Vec<ProtectedCall>>>);

impl ProtectedCalls {
    pub fn borrow_mut(&self) -> std::cell::RefMut<'_, Vec<ProtectedCall>> {
        self.0.get_or_init(Default::default).borrow_mut()
    }

    pub fn take(&self) -> Vec<ProtectedCall> {
        self.0
            .get()
            .map(std::cell::RefCell::take)
            .unwrap_or_default()
    }
}

pub struct ProtectedCall {
    pub used: bool,
    /// javac's access number and access code, which order the access methods.
    pub order: (usize, usize),
    pub owner: String,
    pub name: String,
    pub descriptor: String,
    pub opcode: u8,
    pub bridge: Method,
    /// An update of the field, whose access method returns the result.
    pub update: Option<FieldUpdate>,
    /// When `Lower` creates the access method, which orders the class's methods.
    pub sequence: usize,
}

/// javac's access codes from `PREINC` on: an update in the access method.
#[derive(Clone)]
pub enum FieldUpdate {
    /// `++` or `--` with `iadd` or `isub`, returning the old value when `post`.
    Increment { opcode: u8, post: bool },
    /// `op=` with the operator's opcode and operand types.
    Assign { opcode: u8, left: Type, right: Type },
    /// `+=` on a `String` with an `Object`.
    Concat,
}

impl FieldUpdate {
    /// javac's `AccessCode`.
    pub fn access_code(&self) -> usize {
        match *self {
            Self::Increment { opcode, post } => {
                usize::from(opcode != 0x60) * 2 + if post { 8 } else { 4 }
            }
            // javac's `ishll` and the like shift by a `long`.
            Self::Assign {
                opcode,
                right: Type::Long,
                ..
            } if (0x78..=0x7d).contains(&opcode) => usize::from(opcode - 0x78 + 37) * 2 + 12,
            Self::Assign { opcode, .. } => usize::from(opcode - 0x60) * 2 + 12,
            // javac's `string_add`, after `lxor`.
            Self::Concat => (0x83 + 1 - 0x60) * 2 + 12,
        }
    }
}

#[derive(Default)]
pub struct SupertypeSite {
    pub declared_type: Option<Box<Type>>,
    application: Option<usize>,
    pub offset: usize,
    pub qualifiers: Vec<(String, usize)>,
}

#[derive(Default)]
pub struct HierarchySites {
    implicit_class: bool,
    pub start: usize,
    static_boundary: usize,
    pub inner_depth: usize,
    pub unresolved_supertype: bool,
    pub invalid_parent: bool,
    pub duplicate_fields: bool,
    pub implicit_enum_abstract: std::cell::Cell<bool>,
    pub parameterized: bool,
    strict_context: bool,
    pub declaration: usize,
    /// Type parameters with their bounds.
    pub formals: Range<usize>,
    pub end: usize,
    pub parent: Option<SupertypeSite>,
    pub interfaces: Vec<SupertypeSite>,
    pub permits: Vec<usize>,
    /// Repeated interfaces of a class in a body, which javac reports in Attr.
    pub repeated_interfaces: Vec<usize>,
    /// Interfaces with wildcard arguments and their index among the interfaces. javac's header
    /// check drops them after its hierarchy phase cached them in parameterized references.
    pub wildcard_interfaces: Vec<(usize, Type)>,
}

pub struct InitializerBlock {
    pub before_field: usize,
    pub offset: usize,
    /// Closing `}`.
    pub end: usize,
    pub body: Vec<Statement>,
}

/// Enclosing instance field (`this$N`) named as in javac's Lower.
#[derive(Default)]
pub struct OuterThis {
    pub early_enclosing: std::cell::OnceCell<Option<String>>,
    pub name: std::cell::OnceCell<String>,
    /// Field is read outside the constructor parameter (javac's `NOOUTERTHIS` cleared).
    pub used: std::cell::Cell<bool>,
}

pub struct Class {
    pub binary_throws_parameters: Vec<String>,
    pub source: Option<std::rc::Rc<unicode::SourceInfo>>,
    pub outer_this: OuterThis,
    pub deprecated: bool,
    /// Source file of a top-level class with a different name from the file (javac's `AUXILIARY`).
    pub auxiliary: Option<String>,
    pub hierarchy_sites: Option<Box<HierarchySites>>,
    pub initializer_blocks: Vec<InitializerBlock>,
    pub protected_calls: ProtectedCalls,
    pub local: Option<Box<LocalClass>>,
    /// Like javac's `Lower.ownerToCopyFreeVarsFrom`, a member class that extends its enclosing
    /// local class copies that class's captured variables.
    pub copied_captures: std::cell::OnceCell<Vec<Capture>>,
    pub sealing: Sealing,
    pub anonymous: Option<Box<Anonymous>>,
    pub components: Option<Vec<RecordComponent>>,
    pub enclosing: Option<String>,
    pub member_name: Option<String>,
    pub nested: Vec<String>,
    pub signature: Option<String>,
    pub annotations: Vec<Annotation>,
    pub definition: Option<Box<Definition>>,
    pub parent: Option<String>,
    pub interfaces: Vec<String>,
    pub name: String,
    pub flags: u16,
    pub imports: Imports,
    pub fields: Vec<Field>,
    pub methods: Vec<Method>,
}

impl Class {
    pub fn implicitly_declared(&self) -> bool {
        self.hierarchy_sites
            .as_ref()
            .is_some_and(|s| s.implicit_class)
    }

    pub(crate) fn erroneous_formals(&self, method: Option<&Method>) -> &[u8] {
        let Some(source) = self
            .source
            .as_ref()
            .filter(|s| !s.erroneous_formals.is_empty())
        else {
            return &[];
        };
        let declaration = if let Some(method) = method {
            method.source_span.as_deref().map(|s| s.start..s.name)
        } else {
            self.hierarchy_sites.as_ref().map(|s| s.formals.clone())
        };
        declaration
            .and_then(|range| source.erroneous_formals.range(range).next())
            .map_or(&[], |(_, indices)| indices)
    }

    pub fn local_crosses_static(&self, target: &Class, static_method: bool) -> bool {
        if target.local.is_none() || target.flags & STATIC != 0 {
            return false;
        }
        let boundary = if static_method {
            self.imports.lexical_owners.len()
        } else {
            self.hierarchy_sites
                .as_ref()
                .map_or(0, |s| s.static_boundary)
        };
        self.imports
            .local_types
            .iter()
            .any(|t| t.binary == target.name && t.owner_depth < boundary)
    }

    pub fn lexically_within(&self, owner: &Class) -> bool {
        self.imports.lexical_owners.contains(&owner.name)
    }

    pub fn enclosing_method(&self) -> Option<&(String, String)> {
        self.anonymous
            .as_ref()
            .and_then(|a| a.enclosing_method.as_ref())
            .or_else(|| {
                self.local
                    .as_ref()
                    .and_then(|l| l.enclosing_method.as_ref())
            })
    }

    /// Method declaring the class, excluding initializers referenced by `enclosing_method`.
    pub fn declaring_method(&self) -> Option<&(String, String)> {
        self.enclosing_method()
            .filter(|(name, desc)| name != "<clinit>" && !desc.is_empty())
    }

    pub fn classfile_flags(&self) -> u16 {
        if self
            .hierarchy_sites
            .as_ref()
            .is_some_and(|sites| sites.implicit_enum_abstract.get())
        {
            self.flags | ABSTRACT
        } else {
            self.flags
        }
    }

    pub fn diagnostic_kind(&self) -> &'static str {
        if self.components.is_some() {
            "record"
        } else if self.flags & ANNOTATION != 0 {
            "annotation"
        } else if self.flags & INTERFACE != 0 {
            "interface"
        } else if self.is_enum_declaration() {
            "enum"
        } else {
            "class"
        }
    }

    /// Type javac displays for the class in `compiler.misc.location`.
    pub fn location_kind(&self) -> &'static str {
        if self.flags & INTERFACE != 0 {
            self.diagnostic_kind()
        } else {
            "class"
        }
    }

    pub fn is_enum_declaration(&self) -> bool {
        self.flags & ENUM != 0 && self.parent.as_deref() == Some("java/lang/Enum")
    }

    pub fn arity(&self) -> usize {
        self.signature
            .as_deref()
            .and_then(crate::signature::formals)
            .map_or(0, |(params, _)| params.len())
    }

    pub fn declaration_type(&self) -> Type {
        let Some(params) = self
            .signature
            .as_deref()
            .and_then(crate::signature::declaration_parameters)
        else {
            return Type::Object(self.name.clone());
        };
        Type::Parameterized(
            self.name.clone(),
            params.into_iter().map(|(_, ty)| ty).collect(),
        )
    }

    fn declaration_type_in(
        &self,
        enclosing: Option<&Type>,
        variables: &HashMap<String, TypeVariable>,
    ) -> Type {
        let declared = self
            .signature
            .as_deref()
            .and_then(crate::signature::formals)
            .and_then(|(formals, _)| {
                formals
                    .into_iter()
                    .map(|(name, _)| {
                        Some(Type::Variable(
                            name.into(),
                            variables.get(name)?.bound.clone(),
                        ))
                    })
                    .collect::<Option<Vec<_>>>()
            })
            .map_or_else(
                || self.declaration_type(),
                |args| Type::Parameterized(self.name.clone(), args),
            );
        if let Some(parent @ (Type::Parameterized(..) | Type::Member(..))) = enclosing
            && self
                .outer_instance()
                .is_some_and(|o| parent.class_name().as_deref() == Some(o))
        {
            Type::Member(Box::new(parent.clone()), Box::new(declared))
        } else {
            declared
        }
    }

    pub fn field_initializer<'a>(&'a self, field: &'a Field) -> Option<&'a LocatedExpr> {
        if field.flags & STATIC == 0 {
            return field.initializer.as_deref();
        }
        let init = self.methods.iter().find(|m| m.name == "<clinit>")?;
        init.body.iter().find_map(|s| match &s.kind {
            Stmt::InitStatic(index, value) if std::ptr::eq(&self.fields[*index], field) => {
                Some(value)
            }
            _ => None,
        })
    }

    pub fn has_instance_initializers(&self) -> bool {
        !self.initializer_blocks.is_empty() || self.fields.iter().any(|f| f.initializer.is_some())
    }
    pub fn enclosing_member_type(&self) -> Option<&str> {
        self.member_name.as_ref()?;
        self.outer_instance()
    }

    pub fn outer_instance(&self) -> Option<&str> {
        if self.flags & STATIC == 0
            && (self.member_name.is_some()
                || self.local.as_ref().is_some_and(|l| l.has_outer.get())
                || self.anonymous.as_ref().is_some_and(|a| a.has_outer.get()))
        {
            self.outer_this
                .early_enclosing
                .get()
                .map_or(self.enclosing.as_deref(), Option::as_deref)
        } else {
            None
        }
    }

    pub fn binary_descriptor(&self, method: &Method) -> String {
        let mut desc = method.descriptor();
        if method.name == "<init>"
            && let Some(outer) = self.outer_instance()
        {
            desc.insert_str(1, &format!("L{outer};"));
        }
        if method.name == "<init>" && method.flags & SYNTHETIC == 0 {
            let end = desc.find(')').unwrap();
            for c in self.local_captures().rev() {
                desc.insert_str(end, &c.field.ty.descriptor());
            }
        }
        desc
    }

    /// Captured variables that become `val$x` fields and extra constructor parameters.
    pub fn local_captures(&self) -> impl DoubleEndedIterator<Item = &Capture> {
        self.local
            .as_ref()
            .and_then(|l| l.bindings.get())
            .into_iter()
            .flatten()
            .filter(|c| c.field.constant.get().is_none())
            .chain(
                self.anonymous
                    .as_ref()
                    .and_then(|a| a.bindings.get())
                    .into_iter()
                    .flatten()
                    .filter(|c| c.used.get() && c.field.constant.get().is_none()),
            )
            .chain(
                self.copied_captures
                    .get()
                    .into_iter()
                    .flatten()
                    .filter(|c| c.field.constant.get().is_none()),
            )
    }

    /// `package` ends in `/` and is empty for the unnamed package.
    pub fn package_info(package: &str, annotations: Vec<Annotation>, imports: Imports) -> Self {
        Self::descriptor(
            format!("{package}package-info"),
            Some("java/lang/Object".into()),
            0x1600,
            annotations,
            imports,
        )
    }

    fn module_info(annotations: Vec<Annotation>, imports: Imports) -> Self {
        Self::descriptor("module-info".into(), None, 0x8000, annotations, imports)
    }

    pub(crate) fn descriptor(
        name: String,
        parent: Option<String>,
        flags: u16,
        annotations: Vec<Annotation>,
        imports: Imports,
    ) -> Self {
        Class {
            binary_throws_parameters: vec![],
            source: None,
            outer_this: Default::default(),
            auxiliary: None,
            deprecated: false,
            hierarchy_sites: None,
            initializer_blocks: vec![],
            protected_calls: Default::default(),
            local: None,
            copied_captures: Default::default(),
            sealing: Sealing::Open,
            anonymous: None,
            components: None,
            member_name: None,
            enclosing: None,
            nested: vec![],
            name,
            parent,
            flags,
            interfaces: vec![],
            annotations,
            signature: None,
            definition: None,
            imports,
            fields: vec![],
            methods: vec![],
        }
    }

    pub fn anonymous_parent(&self) -> &str {
        self.interfaces.first().or(self.parent.as_ref()).unwrap()
    }
}

pub struct Declaration {
    pub name: String,
    pub flags: u16,
    pos: usize,
    pub owner: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ClassParameters {
    None,
    Enclosing,
    Declared,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PackageLookup {
    Simple,
    Qualified,
}

#[derive(Copy, Clone, PartialEq, Eq)]
pub enum HeaderPart {
    Superclass,
    Interfaces,
    Bounds,
}

/// Package root of an imported name, keyed by `on_demand`. Cache only answers independent of the
/// requesting package and the source packages.
pub type ImportRoots = std::cell::RefCell<HashMap<String, [Option<Option<u32>>; 2]>>;

pub struct Lookup<'a> {
    pub import_roots: &'a ImportRoots,
    pub historical_signatures: bool,
    pub verify_builtins: bool,
    pub bad_class: &'a dyn Fn(&str) -> bool,
    pub bad_sources: &'a HashMap<String, crate::classpath::BadSource>,
    pub print_type: &'a dyn Fn(&Type) -> String,
    pub arity: &'a dyn Fn(&str) -> Result<Option<usize>>,
    pub parameters: &'a dyn Fn(&str) -> Result<ClassParameters>,
    pub package_type: &'a dyn Fn(&str, PackageLookup) -> Result<Option<u16>>,
    pub has_package: &'a dyn Fn(&str) -> Result<bool>,
    pub check_package: &'a dyn Fn(&str) -> Result<()>,
    pub project: &'a dyn Fn(&Type, &str, Option<(&str, HeaderPart)>) -> Result<Option<Type>>,
    pub flags: &'a dyn Fn(&str) -> Result<Option<u16>>,
    pub superclass: &'a dyn Fn(&str) -> Result<Option<String>>,
    pub inner_depth: &'a dyn Fn(&str) -> Result<usize>,
    pub member: &'a dyn Fn(&str, &str) -> Result<Option<String>>,
    /// `member` for import names, resolved before the source classes' hierarchies.
    pub import_member: Option<&'a dyn Fn(&str, &str) -> Result<Option<String>>>,
    pub static_import_types: &'a dyn Fn(&str, &str, &str) -> Result<Vec<String>>,
}

impl Lookup<'_> {
    fn import_member(&self) -> &dyn Fn(&str, &str) -> Result<Option<String>> {
        self.import_member.unwrap_or(self.member)
    }

    fn qualified_type_flags(
        &self,
        from: &str,
        name: &str,
        path: &str,
        on_demand: bool,
    ) -> Result<Option<u16>> {
        self.qualified_type_flags_from(from, name, path, on_demand, &Default::default())
    }

    /// Set `varies` if the answer may depend on `from` or the source packages.
    fn qualified_type_flags_from(
        &self,
        from: &str,
        name: &str,
        path: &str,
        on_demand: bool,
        varies: &std::cell::Cell<bool>,
    ) -> Result<Option<u16>> {
        let Some(flags) = (self.package_type)(name, PackageLookup::Qualified)? else {
            return Ok(None);
        };
        let access = (self.check_package)(name.rsplit_once('/').unwrap().0);
        if flags & PUBLIC == 0 || access.is_err() {
            varies.set(true);
        }
        // An inaccessible class does not shadow a visible package of the same name.
        if (name != path || on_demand) && (access.is_err() || !import_accessible(flags, name, from))
        {
            if (self.has_package)(name)? {
                return Ok(None);
            }
            for prefix in Imports::package_prefixes(path).filter(|p| p.len() > name.len()) {
                if (self.package_type)(prefix, PackageLookup::Qualified)?.is_some() {
                    return Ok(None);
                }
            }
        }
        access?;
        Ok(Some(flags))
    }
}

#[derive(Clone, Default)]
pub struct Imports {
    file: crate::parallel::Inherited<FileImports>,
    lexical_owners: Vec<String>,
    local_types: Vec<LocalType>,
    local_scope: usize,
}

#[derive(Clone)]
struct LocalType {
    simple: String,
    binary: String,
    owner_depth: usize,
    /// A class with an enclosing instance of a generic class, which javac's isReifiable sees
    /// through allparams unless the type is raw.
    generic_outer: Option<bool>,
}

#[derive(Clone)]
struct TypeVariable {
    bound: VariableBound,
    owner_depth: usize,
    local_count: usize,
    class_parameter: bool,
    bounds_known: bool,
}

impl TypeVariable {
    fn behind_static_boundary(&self, boundary: usize) -> bool {
        self.class_parameter && self.owner_depth < boundary
    }
}

#[derive(Default, PartialEq)]
struct FileImports {
    base_imports: Option<std::sync::Arc<[String]>>,
    /// Sorted by name hash, then name.
    singles: Vec<imports::Single>,
    static_members: HashMap<String, Vec<String>>,
    static_wildcards: Vec<String>,
    on_demand: Vec<OnDemand>,
    /// Top-level classes of the file, when it has single static imports.
    top_level: Vec<String>,
}

#[derive(PartialEq)]
enum OnDemand {
    Package(String),
    Type(String),
    Static(String),
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum ImportPhase {
    Enter,
    Attr,
}

pub(crate) enum TypeLookupError {
    Ambiguous(String, [String; 2]),
    Other(String),
}

impl From<String> for TypeLookupError {
    fn from(error: String) -> Self {
        Self::Other(error)
    }
}

impl From<TypeLookupError> for String {
    fn from(error: TypeLookupError) -> Self {
        match error {
            TypeLookupError::Ambiguous(name, _) => format!("reference to {name} is ambiguous"),
            TypeLookupError::Other(text) => text,
        }
    }
}

pub fn statically_importable(flags: u16, declaring: &str, package: &str) -> bool {
    flags & STATIC != 0 && import_accessible(flags, declaring, package)
}

fn import_accessible(flags: u16, declaring: &str, package: &str) -> bool {
    flags & PRIVATE == 0
        && (flags & PUBLIC != 0 || declaring.rsplit_once('/').map_or("", |p| p.0) == package)
}

impl Imports {
    fn contains_local(&self, binary: &str) -> bool {
        self.local_types.iter().any(|local| local.binary == binary)
    }

    /// Whether an array of `ty` is a generic array creation, like javac's `isReifiable`.
    fn generic_array(&self, ty: &Type) -> bool {
        if !ty.reifiable() {
            return true;
        }
        let mut element = ty;
        while let Type::Array(inner) = element {
            element = inner;
        }
        let (binary, parameterized) = match element {
            Type::Object(binary) => (binary, false),
            Type::Parameterized(binary, _) => (binary, true),
            _ => return false,
        };
        self.local_types.iter().any(|local| {
            local.binary == *binary
                && local
                    .generic_outer
                    .is_some_and(|generic| parameterized || !generic)
        })
    }

    /// Classes whose member types the file imports, which javac completes with the imports.
    pub fn type_import_owners(&self) -> Vec<&str> {
        let mut owners: Vec<_> = self
            .file
            .on_demand
            .iter()
            .filter_map(|d| match d {
                OnDemand::Type(name) => Some(name.as_str()),
                _ => None,
            })
            .collect();
        let mut singles: Vec<_> = self
            .file
            .singles
            .iter()
            .filter_map(|s| s.member_owner())
            .collect();
        singles.sort_unstable();
        for (_, owner) in singles {
            if !owners.contains(&owner) {
                owners.push(owner);
            }
        }
        owners
    }

    /// Classes whose members the file imports statically, in a stable order.
    pub fn static_owners(&self) -> Vec<&str> {
        let mut members: Vec<_> = self
            .file
            .static_members
            .values()
            .flatten()
            .map(String::as_str)
            .collect();
        members.sort_unstable();
        let mut owners: Vec<_> = self
            .file
            .static_wildcards
            .iter()
            .map(String::as_str)
            .collect();
        for member in members {
            if !owners.contains(&member) {
                owners.push(member);
            }
        }
        owners
    }

    pub fn static_sources(&self, name: &str) -> [&[String]; 2] {
        [
            self.file
                .static_members
                .get(name)
                .map_or(&[], Vec::as_slice),
            &self.file.static_wildcards,
        ]
    }

    pub fn resolve(&self, package: &str, name: &str, lookup: &Lookup<'_>) -> Result<String> {
        Ok(self
            .resolve_qualified(package, name, lookup, None, ImportPhase::Enter)?
            .0)
    }

    fn lexical_type(
        &self,
        name: &str,
        lookup: &Lookup<'_>,
        variable: Option<&TypeVariable>,
    ) -> Result<Option<String>> {
        let first = variable.map_or(0, |v| v.owner_depth);
        let locals = self
            .local_types
            .iter()
            .skip(variable.map_or(0, |v| v.local_count));
        let local = locals.rev().find(|t| t.simple == name);
        for (index, owner) in self.lexical_owners.iter().enumerate().skip(first).rev() {
            if let Some(t) = local
                && t.owner_depth > index
            {
                return Ok(Some(t.binary.clone()));
            }
            if index == first && variable.is_some_and(|v| v.class_parameter) {
                let direct = format!("{owner}${name}");
                if (lookup.flags)(&direct)?.is_some() {
                    return Ok(Some(direct));
                }
            } else if let Some(member) = (lookup.member)(owner, name)? {
                return Ok(Some(member));
            }
        }
        Ok(local.map(|t| t.binary.clone()))
    }

    pub(crate) fn resolve_qualified(
        &self,
        package: &str,
        name: &str,
        lookup: &Lookup<'_>,
        qualifiers: Option<&mut Vec<String>>,
        phase: ImportPhase,
    ) -> std::result::Result<(String, bool), TypeLookupError> {
        if let Some((first, rest)) = name.split_once('/') {
            let (owner, visible) = self.resolve_qualified(package, first, lookup, None, phase)?;
            if visible {
                return Ok(
                    match Self::member_path(owner, rest, lookup.member, qualifiers)? {
                        Some(binary) => (binary, true),
                        None => (name.into(), false),
                    },
                );
            }
            return Ok(Self::binary_name(package, name, lookup, qualifiers)?);
        }
        if let Some(binary) = self.lexical_type(name, lookup, None)? {
            let top_level = binary
                .strip_prefix(package)
                .map(|b| b.trim_start_matches('/'))
                == Some(name);
            if phase == ImportPhase::Attr
                && top_level
                && let Some(imported) = self.file.static_type_clash(name, &binary)
            {
                return Err(TypeLookupError::Ambiguous(name.into(), [imported, binary]));
            }
            return Ok((binary, true));
        }
        let local = if package.is_empty() {
            name.to_owned()
        } else {
            [package, "/", name].concat()
        };
        if let Some(binary) = self.file.resolve_single(name, phase)? {
            if phase == ImportPhase::Attr
                && self.file.top_level.contains(&local)
                && let Some(imported) = self.file.static_type_clash(name, &local)
            {
                return Err(TypeLookupError::Ambiguous(name.into(), [imported, local]));
            }
            return Ok((binary, true));
        }
        let builtin = matches!(
            name,
            "String"
                | "System"
                | "Object"
                | "Class"
                | "Override"
                | "SuppressWarnings"
                | "Boolean"
                | "Integer"
                | "Long"
                | "IllegalArgumentException"
                | "Exception"
                | "IllegalStateException"
                | "RuntimeException"
                | "Throwable"
        );
        if (lookup.package_type)(&local, PackageLookup::Simple)?.is_some() {
            return Ok((local, true));
        }
        let mut found = None;
        let mut consider = |candidate: String| {
            if let Some(first) = found.take()
                && first != candidate
            {
                return Err(TypeLookupError::Ambiguous(name.into(), [first, candidate]));
            }
            found = Some(candidate);
            Ok(())
        };
        for import in self.file.on_demand.iter().rev() {
            match import {
                OnDemand::Package(prefix) => {
                    let binary = [prefix, "/", name].concat();
                    if (lookup.package_type)(&binary, PackageLookup::Simple)?
                        .is_some_and(|flags| flags & PUBLIC != 0)
                    {
                        consider(binary)?;
                    }
                }
                OnDemand::Type(owner) => {
                    let member = format!("{owner}${name}");
                    if (lookup.flags)(&member)?
                        .is_some_and(|flags| import_accessible(flags, &member, package))
                        && (lookup.member)(owner, name)?.as_deref() == Some(&member)
                    {
                        consider(member)?;
                    }
                }
                OnDemand::Static(owner) => {
                    let mut members = (lookup.static_import_types)(owner, name, package)?;
                    // javac reverses the group's lookup order when sealing the import scope after
                    // Enter.
                    if phase == ImportPhase::Enter {
                        members.reverse();
                    }
                    for member in members {
                        consider(member)?;
                    }
                }
            }
        }
        let platform = ["java/lang/", name].concat();
        if builtin && !lookup.verify_builtins
            || (lookup.package_type)(&platform, PackageLookup::Simple)?
                .is_some_and(|flags| flags & PUBLIC != 0)
        {
            consider(platform)?;
        }
        if let Some(binary) = found {
            return Ok((binary, true));
        }
        let mut found = None;
        for prefix in self.file.base_imports.as_deref().unwrap_or_default() {
            let binary = [prefix, "/", name].concat();
            if (lookup.package_type)(&binary, PackageLookup::Simple)?
                .is_some_and(|flags| flags & PUBLIC != 0)
            {
                if let Some(previous) = found {
                    return Err(TypeLookupError::Ambiguous(name.into(), [previous, binary]));
                }
                found = Some(binary);
            }
        }
        Ok(match found {
            Some(binary) => (binary, true),
            None => (local, false),
        })
    }
    fn member_path(
        mut owner: String,
        rest: &str,
        member: &dyn Fn(&str, &str) -> Result<Option<String>>,
        mut qualifiers: Option<&mut Vec<String>>,
    ) -> Result<Option<String>> {
        let start = qualifiers.as_ref().map_or(0, |q| q.len());
        for part in rest.split('/') {
            let Some(member) = member(&owner, part)? else {
                if let Some(qualifiers) = qualifiers {
                    qualifiers.truncate(start);
                }
                return Ok(None);
            };
            if let Some(qualifiers) = qualifiers.as_deref_mut() {
                qualifiers.push(owner);
            }
            owner = member;
        }
        Ok(Some(owner))
    }

    fn binary_name(
        package: &str,
        name: &str,
        lookup: &Lookup<'_>,
        qualifiers: Option<&mut Vec<String>>,
    ) -> Result<(String, bool)> {
        let found = Self::package_path(name, lookup.member, qualifiers, |prefix| {
            Ok(lookup
                .qualified_type_flags(package, prefix, name, false)?
                .is_some())
        })?;
        Ok(match found {
            Some(binary) => (binary, true),
            None => (name.into(), false),
        })
    }

    fn package_prefixes(name: &str) -> impl Iterator<Item = &str> {
        name.match_indices('/')
            .map(|(pos, _)| &name[..pos])
            .chain([name])
            .skip(1)
    }

    /// `package_root` for the imported `path`, cached in `lookup.import_roots` when possible.
    fn import_root<'p>(
        path: &'p str,
        from: &str,
        on_demand: bool,
        lookup: &Lookup<'_>,
    ) -> Result<Option<&'p str>> {
        let slot = usize::from(on_demand);
        if let Some(known) = lookup.import_roots.borrow().get(path).and_then(|r| r[slot]) {
            return Ok(known.map(|len| &path[..len as usize]));
        }
        let varies = std::cell::Cell::new(false);
        let root = Self::package_root(path, |candidate| {
            Ok(lookup
                .qualified_type_flags_from(from, candidate, path, on_demand, &varies)?
                .is_some())
        })?;
        if !varies.get() {
            let mut roots = lookup.import_roots.borrow_mut();
            roots.entry(path.to_owned()).or_default()[slot] = Some(root.map(|r| r.len() as u32));
        }
        Ok(root)
    }

    fn package_root(name: &str, root: impl Fn(&str) -> Result<bool>) -> Result<Option<&str>> {
        for prefix in Self::package_prefixes(name) {
            if root(prefix)? {
                return Ok(Some(prefix));
            }
        }
        Ok(None)
    }

    fn package_path(
        name: &str,
        member: &dyn Fn(&str, &str) -> Result<Option<String>>,
        qualifiers: Option<&mut Vec<String>>,
        root: impl Fn(&str) -> Result<bool>,
    ) -> Result<Option<String>> {
        let Some(prefix) = Self::package_root(name, root)? else {
            return Ok(None);
        };
        match name.get(prefix.len() + 1..) {
            Some(rest) => Self::member_path(prefix.into(), rest, member, qualifiers),
            None => Ok(Some(prefix.into())),
        }
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
pub enum Literal {
    Float(u32),
    Double(u64),
    Long(i64),
    Int(i32),
    String(String),
}

pub struct Field {
    pub offset: Option<usize>,
    pub binary_signature: Option<Box<str>>,
    pub initializer: Option<Box<LocatedExpr>>,
    pub annotations: Sparse<Annotation>,
    pub deprecated: bool,
    pub constant: std::cell::OnceCell<Literal>,
    pub name: String,
    pub ty: Type,
    pub flags: u16,
}

impl Type {
    /// Stands for javac's error type: a class that lookups never find, named by the type's class.
    pub(crate) fn erroneous_class(ty: &Type) -> Type {
        let simple = ty
            .class_name()
            .map(|name| {
                name.rsplit(['/', '$'])
                    .next()
                    .unwrap_or_default()
                    .to_owned()
            })
            .unwrap_or_default();
        Type::Object(format!("<erroneous>/{simple}"))
    }
}

impl Field {
    /// javac's Lower-generated fields (`$VALUES`, `$assertionsDisabled`), invisible to lookup.
    pub fn hidden_synthetic(&self) -> bool {
        self.flags & 0x1000 != 0 && self.offset.is_none() && self.name.starts_with('$')
    }
}

#[derive(Clone)]
pub struct MethodSpan {
    pub compact_constructor: bool,
    pub record_delegates: bool,
    pub start: usize,
    pub first_parameter: Option<usize>,
    /// Offsets of parameter names.
    pub parameters: Box<[usize]>,
    pub name: usize,
    pub body: usize,
    pub end: usize,
    /// `default` value outside an annotation interface, rejected by javac in Attr.
    pub default_value: bool,
    /// javac's position of each thrown type.
    pub throws: Box<[usize]>,
}

#[derive(Clone)]
pub struct Method {
    pub deprecated: bool,
    pub binary_metadata: Option<std::num::NonZeroUsize>,
    pub source_span: Option<Box<MethodSpan>>,
    pub parameter_annotations: Sparse<Vec<Annotation>>,
    pub annotations: Sparse<Annotation>,
    /// Position of `@Override` plus one.
    pub override_site: Option<std::num::NonZeroU32>,
    pub binary_signature: Option<Box<str>>,
    pub exceptions: Sparse<String>,
    pub name: String,
    pub flags: u16,
    pub params: Vec<(String, Type)>,
    pub final_params: Names,
    pub ret: Type,
    pub body: Body,
}

/// A name set that is usually empty and then occupies just one pointer.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Names(Option<Box<HashSet<String>>>);

impl Names {
    pub fn contains(&self, name: &str) -> bool {
        self.0.as_ref().is_some_and(|names| names.contains(name))
    }

    pub fn insert(&mut self, name: String) {
        self.0.get_or_insert_default().insert(name);
    }
}

thread_local! {
    static NAMES: std::cell::RefCell<HashSet<Rc<str>>> = Default::default();
}

/// Shared copy of a class name repeated across files. A forked child gets its own copy to avoid
/// writing reference counts on inherited pages.
pub fn shared_name(name: &str) -> Rc<str> {
    if crate::parallel::in_child() {
        return name.into();
    }
    NAMES.with_borrow_mut(|names| match names.get(name) {
        Some(shared) => shared.clone(),
        None => {
            let shared: Rc<str> = name.into();
            names.insert(shared.clone());
            shared
        }
    })
}

/// A list that is usually empty and then occupies just one pointer.
#[allow(clippy::box_collection)]
pub struct Sparse<T>(Option<Box<Vec<T>>>);

impl<T> Sparse<T> {
    pub fn push(&mut self, item: T) {
        self.0.get_or_insert_default().push(item);
    }

    pub fn clear(&mut self) {
        self.0 = None;
    }
}

impl<T> Default for Sparse<T> {
    fn default() -> Self {
        Self(None)
    }
}

impl<T: Clone> Clone for Sparse<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T> std::ops::Deref for Sparse<T> {
    type Target = [T];

    fn deref(&self) -> &[T] {
        self.0.as_ref().map_or(&[], |list| list)
    }
}

impl<T> std::ops::DerefMut for Sparse<T> {
    fn deref_mut(&mut self) -> &mut [T] {
        self.0.as_mut().map_or(&mut [], |list| list)
    }
}

impl<T> From<Vec<T>> for Sparse<T> {
    fn from(list: Vec<T>) -> Self {
        Self((!list.is_empty()).then(|| Box::new(list)))
    }
}

impl<T> FromIterator<T> for Sparse<T> {
    fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Self {
        Vec::from_iter(iter).into()
    }
}

impl<'a, T> IntoIterator for &'a Sparse<T> {
    type Item = &'a T;
    type IntoIter = std::slice::Iter<'a, T>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

/// Statements in a method. The parser skips a deferred body and fills it by reparsing the file
/// immediately before compiling the class. Reading it earlier is an error.
pub enum Body {
    Parsed(Vec<Statement>),
    Deferred(crate::late::Late<Vec<Statement>>),
    /// Body of a synthetic record member. Generate the statements on first access.
    Record(crate::late::Late<RecordBody>),
}

pub struct RecordBody {
    statements: crate::late::Lazy<Vec<Statement>>,
    kind: RecordMember,
}

#[derive(Clone)]
pub enum RecordMember {
    /// Accessor for the component with this name.
    Accessor(String),
    /// Canonical constructor with component names.
    Constructor(Vec<String>),
    /// `equals`, `hashCode` or `toString`.
    ObjectMethod,
}

impl RecordBody {
    fn statements(&self) -> &Vec<Statement> {
        self.statements.get_or_init(|| match &self.kind {
            RecordMember::Accessor(name) => vec![
                Stmt::Return {
                    value: Some(LocatedExpr::synthetic(Expr::Field(
                        Box::new(Expr::This(0)),
                        name.clone(),
                        None,
                    ))),
                    parenthesized: None,
                }
                .into(),
            ],
            RecordMember::Constructor(names) => records::assignments(names),
            RecordMember::ObjectMethod => vec![Stmt::RecordObjectMethod.into()],
        })
    }
}

impl Body {
    pub fn deferred() -> Self {
        Self::Deferred(Default::default())
    }

    pub fn record(kind: RecordMember) -> Self {
        let late = crate::late::Late::new();
        let _ = late.set(RecordBody {
            statements: Default::default(),
            kind,
        });
        Self::Record(late)
    }

    fn record_body(late: &crate::late::Late<RecordBody>) -> &RecordBody {
        late.get().expect("record body is set when created")
    }

    pub fn is_deferred(&self) -> bool {
        matches!(self, Self::Deferred(late) if late.get().is_none())
    }

    /// Defers a filled body again and releases its statements.
    ///
    /// # Safety
    /// No borrows of the statements may remain.
    pub unsafe fn release(&self) {
        match self {
            Self::Parsed(_) => {}
            // SAFETY: see above.
            Self::Deferred(late) => unsafe { late.clear() },
            // SAFETY: see above.
            Self::Record(late) => unsafe { late.update(|body| body.statements.clear()) },
        }
    }

    pub fn fill(&self, statements: Vec<Statement>) {
        if let Self::Deferred(late) = self {
            let _ = late.set(statements);
        }
    }
}

impl Clone for Body {
    fn clone(&self) -> Self {
        match self {
            Self::Parsed(statements) => Self::Parsed(statements.clone()),
            Self::Deferred(late) => late
                .get()
                .map_or_else(Self::deferred, |statements| statements.clone().into()),
            Self::Record(late) => Self::record(Self::record_body(late).kind.clone()),
        }
    }
}

impl Default for Body {
    fn default() -> Self {
        Self::Parsed(Vec::new())
    }
}

impl From<Vec<Statement>> for Body {
    fn from(statements: Vec<Statement>) -> Self {
        Self::Parsed(statements)
    }
}

/// Panic raised when reading an unfilled deferred body. Restart compilation without deferral.
pub struct UnfilledBody;

impl std::ops::Deref for Body {
    type Target = Vec<Statement>;

    fn deref(&self) -> &Vec<Statement> {
        match self {
            Self::Parsed(statements) => statements,
            Self::Deferred(late) => late
                .get()
                .unwrap_or_else(|| std::panic::panic_any(UnfilledBody)),
            Self::Record(late) => Self::record_body(late).statements(),
        }
    }
}

impl std::ops::DerefMut for Body {
    fn deref_mut(&mut self) -> &mut Vec<Statement> {
        match self {
            Self::Parsed(statements) => statements,
            Self::Deferred(late) => late
                .get_mut()
                .unwrap_or_else(|| std::panic::panic_any(UnfilledBody)),
            Self::Record(late) => {
                let body = late.get_mut().expect("record body is set when created");
                body.statements();
                body.statements.get_mut().unwrap()
            }
        }
    }
}

impl<'a> IntoIterator for &'a Body {
    type Item = &'a Statement;
    type IntoIter = std::slice::Iter<'a, Statement>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl Method {
    pub(crate) fn generic(&self) -> bool {
        self.binary_signature
            .as_ref()
            .is_some_and(|s| s.starts_with('<'))
    }

    pub fn parameter_slots(&self) -> i32 {
        self.params.iter().map(|(_, t)| t.width()).sum()
    }

    pub fn signature_from_types(&self) -> String {
        let mut out = String::with_capacity(64);
        out.push('(');
        for (_, ty) in &self.params {
            ty.push_signature(&mut out);
        }
        out.push(')');
        self.ret.push_signature(&mut out);
        out
    }

    pub fn same_erased_parameters(&self, other: &Self) -> bool {
        self.params.len() == other.params.len()
            && self
                .params
                .iter()
                .zip(&other.params)
                .all(|((_, a), (_, b))| a == b || a.descriptor() == b.descriptor())
    }
    pub fn descriptor(&self) -> String {
        method_descriptor(self.params.iter().map(|(_, ty)| ty), &self.ret)
    }
}

pub(crate) fn method_descriptor<'a>(
    params: impl Iterator<Item = &'a Type>,
    result: &Type,
) -> String {
    let mut out = String::with_capacity(64);
    out.push('(');
    for ty in params {
        ty.push_descriptor(&mut out);
    }
    out.push(')');
    result.push_descriptor(&mut out);
    out
}

pub struct ScopedTypeBound {
    pub parameter: String,
    pub index: usize,
    pub ty: Type,
}

#[derive(Clone)]
pub struct CatchType {
    pub offset: usize,
    pub name: String,
    /// Not a class type; javac's `checkClassType` already reported it.
    pub erroneous: bool,
    pub annotations: Vec<Annotation>,
}

#[derive(Clone)]
pub struct Catch {
    pub name_offset: usize,
    pub offset: usize,
    pub effectively_final: bool,
    pub alternatives: Vec<CatchType>,
    pub readonly: bool,
    pub name: String,
    pub body: Vec<Statement>,
}

#[derive(Clone)]
pub enum CaseLabel {
    Default(usize),
    Value {
        expr: Expr,
        start: usize,
        offset: usize,
    },
    Pattern(Pattern, usize),
}

#[derive(Clone)]
pub struct Switch {
    pub offset: usize,
    pub selector_offset: usize,
    pub end: usize,
    pub selector: Box<Expr>,
    pub groups: Vec<SwitchGroup>,
}

impl Switch {
    /// javac's `Gen.hasTry`: a switch expression containing a `try` that `Lower.visitTry` keeps
    /// stashes the operand stack.
    pub fn has_try(&self) -> bool {
        fn any(body: &[Statement]) -> bool {
            body.iter().any(|statement| match &statement.kind {
                // Lower drops the `try` of a resource without a body, keeping only the close.
                Stmt::Resource(_, _, body, _) => !body.is_empty(),
                Stmt::Try(body, _) => !body.is_empty(),
                Stmt::Finally(body, cleanup, _) => match body.as_slice() {
                    _ if cleanup.is_empty() => any(body),
                    [
                        Statement {
                            kind: Stmt::Try(inner, _),
                            ..
                        },
                    ] if inner.is_empty() => any(cleanup),
                    [] => any(cleanup),
                    _ => true,
                },
                Stmt::Block(body)
                | Stmt::Locals(body)
                | Stmt::For(body)
                | Stmt::Labeled(_, _, body)
                | Stmt::ForEach(_, _, body)
                | Stmt::Synchronized(_, body)
                | Stmt::DoWhile(body, _) => any(body),
                Stmt::Loop(_, body, update, _) => any(body) || any(update),
                Stmt::If(_, yes, no, _) => any(yes) || any(no),
                Stmt::Switch(switch) => switch.groups.iter().any(|g| any(&g.body)),
                _ => false,
            })
        }
        self.groups.iter().any(|g| any(&g.body))
    }
}

#[derive(Clone)]
pub struct SwitchGroup {
    pub offset: usize,
    pub end: usize,
    pub labels: Vec<CaseLabel>,
    pub guard: Option<(Expr, usize)>,
    pub body: Vec<Statement>,
    pub arrow: bool,
    /// The arrow body was a block.
    pub block: bool,
}

#[derive(Clone)]
pub struct LocalDecl {
    pub type_offset: usize,
    pub erroneous_type: bool,
    pub name_in_initializer: bool,
    pub identity_span: Option<Range<usize>>,
    pub name_offset: usize,
    pub annotations: Vec<Annotation>,
    pub name: String,
    pub ty: Option<Type>,
    pub readonly: bool,
}

#[derive(Clone, Copy)]
pub struct ResourceSite {
    pub variable: usize,
    pub statement: usize,
    pub body_end: usize,
}

#[derive(Clone, Copy)]
pub struct ConditionalSite {
    pub start: usize,
    pub question: usize,
    pub arms: [ConditionalArmSite; 2],
}

#[derive(Clone, Copy)]
pub struct ConditionalArmSite {
    pub start: usize,
    pub value: usize,
    pub grouped: bool,
}

#[derive(Clone)]
pub struct LocatedExpr {
    pub expr: Expr,
    pub offset: Option<usize>,
}

impl LocatedExpr {
    pub fn synthetic(expr: Expr) -> Self {
        Self { expr, offset: None }
    }
}

#[derive(Clone)]
pub struct Statement {
    pub offset: Option<usize>,
    pub kind: Stmt,
}

impl Stmt {
    fn at(self, offset: usize) -> Statement {
        Statement {
            offset: Some(offset),
            kind: self,
        }
    }
}

impl From<Stmt> for Statement {
    fn from(kind: Stmt) -> Self {
        Self { offset: None, kind }
    }
}

#[derive(Clone)]
pub enum Stmt {
    Empty,
    LocalClass(String),
    Assert(Expr, Option<Expr>),
    Synchronized(Expr, Vec<Statement>),
    Switch(Switch),
    Yield {
        value: LocatedExpr,
        parenthesized: Option<usize>,
    },
    Try(Vec<Statement>, Vec<Catch>),
    Finally(Vec<Statement>, Vec<Statement>, usize),
    Resource(Option<Box<LocalDecl>>, Expr, Vec<Statement>, ResourceSite),
    Super(Option<Expr>, InvocationArgs),
    This(InvocationArgs),
    EnumArray(Vec<String>),
    EnumValues(String),
    EnumValueOf,
    RecordObjectMethod,
    /// javac's `if ($assertionsDisabled) ;` that loads an interface's assertion status, held
    /// in a synthetic class, as the interface initializes.
    AssertionStatus,
    ForEach(Box<LocalDecl>, LocatedExpr, Vec<Statement>),
    Throw(Expr),
    Labeled(String, bool, Vec<Statement>),
    Break(Option<String>),
    Local(Box<LocalDecl>, Option<LocatedExpr>),
    Continue(Option<String>),
    Assign(Expr, LocatedExpr),
    Eval(Expr),
    InitStatic(usize, LocatedExpr),
    /// Start, closing `}` and body.
    StaticBlock(usize, usize, Vec<Statement>),
    Return {
        value: Option<LocatedExpr>,
        parenthesized: Option<usize>,
    },
    Loop(Option<Expr>, Vec<Statement>, Vec<Statement>, usize),
    DoWhile(Vec<Statement>, Expr),
    Locals(Vec<Statement>),
    If(Expr, Vec<Statement>, Vec<Statement>, bool),
    Block(Vec<Statement>),
    /// A `for` loop with initialization, represented by the initializer statements followed by the
    /// loop.
    For(Vec<Statement>),
}

#[derive(Clone)]
pub enum LambdaBody {
    Value(Box<LocatedExpr>),
    Block(Vec<Statement>),
}

#[derive(Clone)]
pub struct Lambda {
    pub parameter_offsets: Vec<usize>,
    pub parameter_type_offsets: Vec<usize>,
    pub offset: usize,
    pub statement_error: Option<usize>,
    pub body_offset: usize,
    /// End of the body (the closing `}` for a block).
    pub body_end: usize,
    pub parameter_annotations: Vec<Vec<Annotation>>,
    pub explicit_types: Vec<Type>,
    /// Explicit parameters whose type javac attributes as erroneous.
    pub erroneous_parameters: Vec<usize>,
    pub params: Vec<String>,
    /// Names used in the body in source order, with `<new>X` for `new X` and `<call>m` for an
    /// unqualified call.
    pub names: indexmap::IndexSet<String>,
    pub body: LambdaBody,
}

struct CreationSite {
    name: usize,
    arguments: Option<usize>,
    diamond: bool,
}

#[derive(Clone)]
pub struct InvocationArgs {
    pub diamond: Option<usize>,
    /// Position of `<` for a constructor call with explicit type arguments.
    pub type_arguments: Option<usize>,
    /// Explicit type arguments to a generic constructor, as in `new <T>C()`.
    pub constructor_types: Option<Box<InvocationTypes>>,
    /// Start of an explicit constructor call or the dot in a qualified super call.
    pub explicit_selector: Option<usize>,
    pub end: usize,
    pub last: usize,
    /// javac's position for each argument, as used in argument diagnostics.
    pub positions: std::rc::Rc<[usize]>,
    pub offset: usize,
    pub values: Vec<Expr>,
}

#[derive(Clone, Copy)]
pub struct FieldSite {
    pub selector: usize,
    pub receiver: usize,
}

#[derive(Clone, Copy)]
pub struct CallSite {
    pub end: usize,
    pub selector: usize,
    pub arguments: usize,
    pub last: usize,
}

#[derive(Clone, Default)]
pub struct InvocationTypes {
    pub sites: Vec<usize>,
    pub args: Vec<Type>,
    pub annotations: Vec<Annotation>,
}

impl InvocationTypes {
    /// Explicit type arguments. A method reference can have only annotations.
    pub fn explicit(&self) -> Option<&[Type]> {
        (!self.args.is_empty()).then_some(self.args.as_slice())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Shift {
    Left,
    Right,
    UnsignedRight,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum BinaryOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    BitAnd,
    BitOr,
    BitXor,
    Shift(Shift),
}

impl BinaryOp {
    pub fn symbol(self) -> &'static str {
        match self {
            Self::Add => "+",
            Self::Sub => "-",
            Self::Mul => "*",
            Self::Div => "/",
            Self::Rem => "%",
            Self::BitAnd => "&",
            Self::BitOr => "|",
            Self::BitXor => "^",
            Self::Shift(Shift::Left) => "<<",
            Self::Shift(Shift::Right) => ">>",
            Self::Shift(Shift::UnsignedRight) => ">>>",
        }
    }

    fn from_symbol(symbol: &str) -> Option<Self> {
        Some(match symbol {
            "+" => Self::Add,
            "-" => Self::Sub,
            "*" => Self::Mul,
            "/" => Self::Div,
            "%" => Self::Rem,
            "&" => Self::BitAnd,
            "|" => Self::BitOr,
            "^" => Self::BitXor,
            "<<" => Self::Shift(Shift::Left),
            ">>" => Self::Shift(Shift::Right),
            ">>>" => Self::Shift(Shift::UnsignedRight),
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum UnaryOp {
    Not,
    Neg,
    Plus,
    Complement,
}

impl UnaryOp {
    pub fn symbol(self) -> &'static str {
        match self {
            Self::Not => "!",
            Self::Neg => "-",
            Self::Plus => "+",
            Self::Complement => "~",
        }
    }
}

/// Diagnostic positions used by javac for the operator and each operand's preferred position.
#[derive(Clone, Copy, Default)]
pub struct OperatorSite {
    pub operator: usize,
    pub left: usize,
    pub right: usize,
}

#[derive(Clone)]
pub enum Pattern {
    /// Binding and type position (name for `_`).
    Bind(Box<LocalDecl>, usize),
    Record(Box<RecordPattern>),
}

#[derive(Clone)]
pub struct RecordPattern {
    pub ty: RecordPatternType,
    pub components: Vec<Pattern>,
    pub span: Range<usize>,
    /// Offset of the `(` after the type.
    pub open: usize,
}

#[derive(Clone)]
pub enum RecordPatternType {
    Named(Type),
    Var,
    Erroneous(&'static str),
}

impl RecordPatternType {
    pub fn declared(&self) -> Option<&Type> {
        match self {
            Self::Named(ty) => Some(ty),
            _ => None,
        }
    }
}

impl Pattern {
    pub fn any_binding(&self, matches: &impl Fn(&str) -> bool) -> bool {
        let mut bindings = vec![];
        self.collect_bindings(&mut bindings, false);
        bindings.into_iter().any(|local| matches(&local.name))
    }

    pub(crate) fn collect_bindings<'a>(
        &'a self,
        out: &mut Vec<&'a LocalDecl>,
        include_unnamed: bool,
    ) {
        match self {
            Self::Bind(local, _) if include_unnamed || local.name != "_" => out.push(local),
            Self::Bind(..) => {}
            Self::Record(record) => record
                .components
                .iter()
                .for_each(|p| p.collect_bindings(out, include_unnamed)),
        }
    }
}

#[derive(Hash, Eq, PartialEq, Clone, Copy)]
pub enum TypeUseSite {
    At(usize),
    Parameter(usize, usize),
}

pub type TypeApplications = HashMap<TypeUseSite, std::rc::Rc<[TypeApplication]>>;

pub struct TypeApplication {
    pub ty: Type,
    pub arguments: Vec<usize>,
}

#[derive(Clone, Copy)]
pub struct TypeTestSite {
    pub value: usize,
    pub target: usize,
    pub operator: usize,
}

/// `outer.new Inner(..)`.
#[derive(Clone)]
pub struct QualifiedNew {
    pub anonymous: Option<String>,
    /// javac's position for the qualifier before `.new`.
    pub base_site: usize,
    /// The qualifier is parenthesized.
    pub grouped: bool,
    pub member: String,
    pub name_site: usize,
    pub type_site: usize,
    pub types: Option<Vec<Type>>,
    /// javac's position of each type argument.
    pub type_positions: Vec<usize>,
    pub args: InvocationArgs,
    pub annotations: Vec<Annotation>,
}

#[derive(Clone)]
pub enum ConstructorReceiver {
    This,
    Super(Option<Box<Expr>>),
}

#[derive(Clone)]
pub enum Expr {
    Switch(Switch),
    Float(f32),
    Double(f64),
    Char(u16),
    Lambda(Box<Lambda>),
    /// The last field is true for `new T[] {...}` and false for a plain `{...}` initializer.
    /// javac's preferred positions of the elements follow.
    ArrayInit(
        Type,
        Box<[Expr]>,
        Box<[Annotation]>,
        usize,
        bool,
        Box<[usize]>,
    ),
    NewArray(Type, Vec<LocatedExpr>, Vec<Annotation>),
    Anonymous(String, Box<InvocationArgs>),
    /// `C.this` with the dot position.
    EnclosingThis(String, usize),
    Index(Box<Expr>, Box<Expr>, usize),
    MemberNew(Box<Expr>, Box<QualifiedNew>),
    /// The last field holds explicit type arguments and type annotations (`@A T::<@B U>m`).
    MethodReference(Box<Expr>, String, usize, Option<Box<InvocationTypes>>),
    ArrayConstructor(Type, usize, Box<[Annotation]>),
    /// Start, branch starts, `?` and javac's preferred position for each branch.
    Conditional(Box<Expr>, Box<Expr>, Box<Expr>, ConditionalSite),
    InstanceOf(Box<Expr>, Type, Box<[Annotation]>, TypeTestSite),
    Matches(Box<Expr>, Pattern, TypeTestSite),
    Increment(Box<Expr>, bool, bool, usize),
    Compound(Box<Expr>, BinaryOp, Box<Expr>, OperatorSite),
    Assign(Box<Expr>, Box<LocatedExpr>, usize),
    And(Box<Expr>, Box<Expr>, OperatorSite),
    Or(Box<Expr>, Box<Expr>, OperatorSite),
    Compare(Box<Expr>, Compare, Box<Expr>, OperatorSite),
    Long(i64),
    EnumNew(Box<InvocationArgs>),
    ClassLiteral(Type, Option<usize>),
    ScopedName(String, Type, usize),
    StaticTypeVariable(String, usize),
    TypeQualifier(Type, usize),
    ReferenceCast(Type, Box<Expr>, CastSite, Box<[Annotation]>),
    Boolean(bool),
    Int(i32),
    String(String),
    TemplateLiteral(Vec<String>, Vec<Expr>),
    TemplateProcessor {
        receiver: Box<Expr>,
        bare_name: bool,
    },
    Name(String, Option<usize>),
    This(usize),
    /// Qualified `T.super` includes the dot position.
    Super(Option<String>, usize),
    ConstructorInvocation(ConstructorReceiver, Box<InvocationArgs>),
    Null,
    /// javac's `JCErroneous` at this position. The parser reported an error and the expression has
    /// the error type.
    Erroneous(usize, Box<[Expr]>),
    InvalidWrite(Box<Expr>, Option<Box<Expr>>, OperatorSite),
    New(Type, Box<InvocationArgs>, bool, Vec<Annotation>),
    Field(Box<Expr>, String, Option<FieldSite>),
    Call(
        Option<Box<Expr>>,
        String,
        Vec<Expr>,
        Option<Box<InvocationTypes>>,
        Option<CallSite>,
    ),
    Unary(UnaryOp, Box<Expr>, OperatorSite),
    Binary(Box<Expr>, BinaryOp, Box<Expr>, OperatorSite),
}

#[derive(Clone, Copy)]
pub struct CastSite {
    pub end: usize,
    pub cast: usize,
    pub operand: usize,
    /// The operand is a parenthesized expression, which resets javac's `Gen.pt`.
    pub grouped: bool,
}

impl Expr {
    fn erroneous(site: usize) -> Self {
        Self::Erroneous(site, Box::default())
    }

    pub fn qualifier_variable(&self) -> Option<&Type> {
        match self {
            Self::ScopedName(_, ty @ Type::Variable(..), _) => Some(ty),
            _ => None,
        }
    }

    pub fn uses_diamond(&self) -> bool {
        match self {
            Self::New(_, _, diamond, _) => *diamond,
            Self::Anonymous(_, args) => args.diamond.is_some(),
            Self::MemberNew(_, member) => member.args.diamond.is_some(),
            _ => false,
        }
    }

    pub fn anonymous_allocation(&self) -> Option<(&str, &InvocationArgs)> {
        match self {
            Self::Anonymous(name, args) => Some((name, args)),
            Self::MemberNew(_, new) => Some((new.anonymous.as_deref()?, &new.args)),
            _ => None,
        }
    }

    fn statement_expression(&self) -> bool {
        matches!(
            self,
            Self::Assign(..)
                | Self::Compound(..)
                | Self::Increment(..)
                | Self::Call(..)
                | Self::ConstructorInvocation(..)
                | Self::New(..)
                | Self::Anonymous(..)
                | Self::MemberNew(..)
                | Self::Erroneous(..)
                | Self::InvalidWrite(..)
        )
    }

    pub fn leftmost_name(&self) -> Option<usize> {
        match self {
            Self::Name(_, offset) => *offset,
            Self::Field(owner, ..) => owner.leftmost_name(),
            _ => None,
        }
    }

    fn qualified_name(&self) -> bool {
        match self {
            Self::Name(..) | Self::ScopedName(..) | Self::StaticTypeVariable(..) => true,
            Self::Field(owner, ..) => owner.qualified_name(),
            _ => false,
        }
    }

    pub fn constructor_value_kind(&self) -> Option<&'static str> {
        match self {
            Self::TypeQualifier(..)
            | Self::ScopedName(..)
            | Self::Name(..)
            | Self::Field(..)
            | Self::This(..)
            | Self::Super(..)
            | Self::EnclosingThis(..) => None,
            Self::ClassLiteral(..) | Self::Index(..) => Some("variable"),
            _ => Some("value"),
        }
    }

    fn check_write(self, at: usize) -> Self {
        let value = |target: &Expr| !target.variable() && !matches!(target, Self::Erroneous(..));
        let site = |operator, right| OperatorSite {
            operator,
            left: at,
            right,
        };
        let (target, rhs, site) = match self {
            Self::Assign(target, rhs, op) if value(&target) => {
                let site = site(op, rhs.offset.unwrap_or(op));
                (target, Some(Box::new(rhs.expr)), site)
            }
            Self::Compound(target, _, rhs, site) if value(&target) => (target, Some(rhs), site),
            Self::Increment(target, _, _, op) if value(&target) => (target, None, site(op, at)),
            write => return write,
        };
        Self::InvalidWrite(target, rhs, site)
    }

    fn variable(&self) -> bool {
        matches!(
            self,
            Self::Name(..)
                | Self::ScopedName(..)
                | Self::Field(..)
                | Self::Index(..)
                | Self::ClassLiteral(..)
        )
    }

    pub fn functional_site(&self) -> Option<usize> {
        match self {
            Self::Lambda(lambda) => Some(lambda.offset),
            Self::MethodReference(_, _, site, _) | Self::ArrayConstructor(_, site, ..) => {
                Some(*site)
            }
            _ => None,
        }
    }

    pub fn member_offset(&self) -> Option<usize> {
        match self {
            Self::ScopedName(_, _, offset)
            | Self::TypeQualifier(_, offset)
            | Self::StaticTypeVariable(_, offset) => Some(*offset),
            Self::Name(_, offset) | Self::ClassLiteral(_, offset) => *offset,
            Self::Field(_, _, site) => site.map(|s| s.selector),
            _ => None,
        }
    }

    /// Whether the expression introduces a matching pattern variable for `outcome`.
    pub fn any_binding(&self, outcome: bool, matches: &impl Fn(&str) -> bool) -> bool {
        let mut bindings = vec![];
        self.collect_bindings(outcome, true, &mut bindings);
        bindings.into_iter().any(|local| matches(&local.name))
    }

    /// Pattern variables the expression introduces for `outcome` (JLS 6.3.1).
    pub fn bindings(&self, outcome: bool) -> Vec<&LocalDecl> {
        let mut bindings = vec![];
        self.collect_bindings(outcome, false, &mut bindings);
        bindings
    }

    /// Whether a record pattern matches for `outcome`, which TransPatterns binds to synthetic
    /// variables.
    pub fn tests_record(&self, outcome: bool) -> bool {
        match self {
            Self::Matches(_, Pattern::Record(..), _) => outcome,
            Self::Unary(UnaryOp::Not, value, _) => value.tests_record(!outcome),
            Self::And(a, b, _) if outcome => a.tests_record(true) || b.tests_record(true),
            Self::Or(a, b, _) if !outcome => a.tests_record(false) || b.tests_record(false),
            _ => false,
        }
    }

    /// The operand under any `!` operators.
    pub fn without_negations(&self) -> &Expr {
        match self {
            Self::Unary(UnaryOp::Not, operand, _) => operand.without_negations(),
            _ => self,
        }
    }

    /// `bindings` with those javac leaves in scope after a `match.binding.exists` error.
    pub fn recovered_bindings(&self, outcome: bool) -> Vec<&LocalDecl> {
        let mut bindings = vec![];
        self.collect_bindings(outcome, true, &mut bindings);
        bindings
    }

    /// With `recovery`, include bindings javac leaves in scope after a `match.binding.exists` error
    /// to suppress cascading errors.
    pub fn collect_bindings<'a>(
        &'a self,
        outcome: bool,
        recovery: bool,
        out: &mut Vec<&'a LocalDecl>,
    ) {
        let clashing = |left: Vec<&LocalDecl>, right: Vec<&'a LocalDecl>, out: &mut Vec<_>| {
            out.extend(
                right
                    .into_iter()
                    .filter(|r| left.iter().any(|l| l.name == r.name)),
            );
        };
        match self {
            Self::Matches(_, pattern, _) if outcome => pattern.collect_bindings(out, false),
            Self::Unary(UnaryOp::Not, value, _) => value.collect_bindings(!outcome, recovery, out),
            Self::And(a, b, _) if outcome => {
                a.collect_bindings(true, recovery, out);
                b.collect_bindings(true, recovery, out);
            }
            Self::Or(a, b, _) if !outcome => {
                a.collect_bindings(false, recovery, out);
                b.collect_bindings(false, recovery, out);
            }
            Self::And(a, b, _) | Self::Or(a, b, _) if recovery => {
                clashing(a.bindings(outcome), b.bindings(outcome), out);
            }
            Self::Conditional(c, y, z, _) if recovery => {
                clashing(c.bindings(true), z.bindings(outcome), out);
                clashing(c.bindings(false), y.bindings(outcome), out);
                clashing(y.bindings(outcome), z.bindings(outcome), out);
            }
            _ => {}
        }
    }

    pub fn branches(&self) -> bool {
        match self {
            Self::InstanceOf(_, ty, ..) if !ty.reference() => true,
            // javac assigns a named binding even where only the test's value is used.
            Self::Matches(_, Pattern::Bind(local, _), _)
                if local.name != "_" || local.ty.as_ref().is_some_and(|ty| !ty.reference()) =>
            {
                true
            }
            Self::Matches(_, Pattern::Record(..), _)
            | Self::Unary(UnaryOp::Not, ..)
            | Self::Switch(_)
            | Self::Conditional(..)
            | Self::Compare(..)
            | Self::And(..)
            | Self::Or(..) => true,
            Self::Call(receiver, _, args, ..) => {
                receiver.as_deref().is_some_and(Self::branches) || args.iter().any(Self::branches)
            }
            Self::MemberNew(base, new) => {
                base.branches() || new.args.values.iter().any(Self::branches)
            }
            Self::New(_, args, _, _) | Self::Anonymous(_, args) | Self::EnumNew(args) => {
                args.values.iter().any(Self::branches)
            }
            Self::ArrayInit(_, args, ..) => args.iter().any(Self::branches),
            Self::TemplateLiteral(_, args) => args.iter().any(Self::branches),
            Self::TemplateProcessor { receiver, .. } => receiver.branches(),
            Self::ReferenceCast(_, value, ..)
            | Self::Field(value, _, _)
            | Self::Unary(_, value, _)
            | Self::Increment(value, ..)
            | Self::MethodReference(value, ..)
            | Self::InstanceOf(value, ..)
            | Self::Matches(value, Pattern::Bind(..), _) => value.branches(),
            Self::NewArray(_, lengths, _) => lengths.iter().any(|n| n.expr.branches()),
            Self::InvalidWrite(lhs, rhs, _) => {
                lhs.branches() || rhs.as_ref().is_some_and(|r| r.branches())
            }
            Self::Assign(lhs, rhs, _) => lhs.branches() || rhs.expr.branches(),
            Self::Binary(lhs, _, rhs, ..)
            | Self::Compound(lhs, _, rhs, _)
            | Self::Index(lhs, rhs, _) => lhs.branches() || rhs.branches(),
            _ => false,
        }
    }

    /// Branches that keep the operands below them on the stack, as javac's Gen does. A switch
    /// expression with `try` stashes them itself.
    pub fn branches_on_stack(&self) -> bool {
        self.branches()
    }

    /// Contains an update that javac's `Lower` gives temporaries: a postfix update, or an update
    /// of a field or array element, if boxed.
    pub fn has_update_temporaries(&self) -> bool {
        self.any_operand(&|e| match e {
            Self::Increment(_, _, false, _) => true,
            Self::Increment(place, ..) | Self::Compound(place, ..) => {
                matches!(**place, Self::Field(..) | Self::Index(..))
            }
            _ => false,
        })
    }

    /// Whether `f` holds for this expression or an operand, outside lambda and class bodies.
    pub fn any_operand(&self, f: &dyn Fn(&Self) -> bool) -> bool {
        if f(self) {
            return true;
        }
        let any = |values: &mut dyn Iterator<Item = &Self>| {
            for value in values {
                if value.any_operand(f) {
                    return true;
                }
            }
            false
        };
        match self {
            Self::Switch(switch) => switch.selector.any_operand(f),
            Self::Conditional(c, y, n, _) => any(&mut [c, y, n].into_iter().map(|e| &**e)),
            Self::Call(receiver, _, args, ..) => {
                any(&mut receiver.as_deref().into_iter().chain(args.iter()))
            }
            Self::MemberNew(base, new) => base.any_operand(f) || any(&mut new.args.values.iter()),
            Self::New(_, args, _, _)
            | Self::Anonymous(_, args)
            | Self::EnumNew(args)
            | Self::ConstructorInvocation(_, args) => any(&mut args.values.iter()),
            Self::ArrayInit(_, args, ..) => any(&mut args.iter()),
            Self::TemplateLiteral(_, args) => any(&mut args.iter()),
            Self::Erroneous(_, args) => any(&mut args.iter()),
            Self::TemplateProcessor { receiver, .. } => receiver.any_operand(f),
            Self::ReferenceCast(_, value, ..)
            | Self::Field(value, _, _)
            | Self::Unary(_, value, _)
            | Self::Increment(value, ..)
            | Self::MethodReference(value, ..)
            | Self::InstanceOf(value, ..)
            | Self::Matches(value, ..) => value.any_operand(f),
            Self::NewArray(_, lengths, _) => any(&mut lengths.iter().map(|n| &n.expr)),
            Self::InvalidWrite(lhs, rhs, _) => {
                lhs.any_operand(f) || rhs.as_ref().is_some_and(|r| r.any_operand(f))
            }
            Self::Assign(lhs, rhs, _) => lhs.any_operand(f) || rhs.expr.any_operand(f),
            Self::Binary(lhs, _, rhs, ..)
            | Self::Compound(lhs, _, rhs, _)
            | Self::Index(lhs, rhs, _)
            | Self::And(lhs, rhs, _)
            | Self::Or(lhs, rhs, _)
            | Self::Compare(lhs, _, rhs, _) => lhs.any_operand(f) || rhs.any_operand(f),
            _ => false,
        }
    }

    /// Contains a switch expression with `try`, which stashes the operand stack below it.
    pub fn contains_switch(&self) -> bool {
        match self {
            Self::Switch(switch) => switch.has_try(),
            Self::Conditional(c, y, n, _) => {
                c.contains_switch() || y.contains_switch() || n.contains_switch()
            }
            Self::Call(receiver, _, args, ..) => {
                receiver.as_deref().is_some_and(Self::contains_switch)
                    || args.iter().any(Self::contains_switch)
            }
            Self::MemberNew(base, new) => {
                base.contains_switch() || new.args.values.iter().any(Self::contains_switch)
            }
            Self::New(_, args, _, _)
            | Self::Anonymous(_, args)
            | Self::EnumNew(args)
            | Self::ConstructorInvocation(_, args) => args.values.iter().any(Self::contains_switch),
            Self::ArrayInit(_, args, ..) => args.iter().any(Self::contains_switch),
            Self::TemplateLiteral(_, args) => args.iter().any(Self::contains_switch),
            Self::Erroneous(_, args) => args.iter().any(Self::contains_switch),
            Self::TemplateProcessor { receiver, .. } => receiver.contains_switch(),
            Self::ReferenceCast(_, value, ..)
            | Self::Field(value, _, _)
            | Self::Unary(_, value, _)
            | Self::Increment(value, ..)
            | Self::MethodReference(value, ..)
            | Self::InstanceOf(value, ..)
            | Self::Matches(value, ..) => value.contains_switch(),
            Self::NewArray(_, lengths, _) => lengths.iter().any(|n| n.expr.contains_switch()),
            Self::InvalidWrite(lhs, rhs, _) => {
                lhs.contains_switch() || rhs.as_ref().is_some_and(|r| r.contains_switch())
            }
            Self::Assign(lhs, rhs, _) => lhs.contains_switch() || rhs.expr.contains_switch(),
            Self::Binary(lhs, _, rhs, ..)
            | Self::Compound(lhs, _, rhs, _)
            | Self::Index(lhs, rhs, _)
            | Self::And(lhs, rhs, _)
            | Self::Or(lhs, rhs, _)
            | Self::Compare(lhs, _, rhs, _) => lhs.contains_switch() || rhs.contains_switch(),
            _ => false,
        }
    }
}

#[derive(Clone, Copy)]
pub enum Compare {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

impl Compare {
    pub fn symbol(self) -> &'static str {
        match self {
            Self::Eq => "==",
            Self::Ne => "!=",
            Self::Lt => "<",
            Self::Le => "<=",
            Self::Gt => ">",
            Self::Ge => ">=",
        }
    }
}

fn identifier(word: &str) -> bool {
    if word.as_bytes().first().is_some_and(u8::is_ascii_uppercase) {
        return true;
    }
    let Some(first) = word.chars().next() else {
        return false;
    };
    if !identifiers::start(first) {
        return false;
    }
    !matches!(
        word,
        "abstract"
            | "assert"
            | "boolean"
            | "break"
            | "byte"
            | "case"
            | "catch"
            | "char"
            | "class"
            | "const"
            | "continue"
            | "default"
            | "do"
            | "double"
            | "else"
            | "enum"
            | "extends"
            | "final"
            | "finally"
            | "float"
            | "for"
            | "goto"
            | "if"
            | "implements"
            | "import"
            | "instanceof"
            | "int"
            | "interface"
            | "long"
            | "native"
            | "new"
            | "package"
            | "private"
            | "protected"
            | "public"
            | "return"
            | "short"
            | "static"
            | "strictfp"
            | "super"
            | "switch"
            | "synchronized"
            | "this"
            | "throw"
            | "throws"
            | "transient"
            | "try"
            | "void"
            | "volatile"
            | "while"
            | "true"
            | "false"
            | "null"
    )
}

pub(crate) fn valid_qualified_name(name: &str) -> bool {
    name.split('.')
        .all(|word| word != "_" && identifier(word) && word.chars().skip(1).all(identifiers::part))
}

fn type_identifier(word: &str, release: u8) -> bool {
    identifier(word)
        && (release < 14 || word != "yield")
        && (word != "var" || release < 10)
        && (word != "record" || release < 16)
        && (release < 17 || !matches!(word, "sealed" | "permits"))
}

fn identifier_token(word: &str) -> bool {
    word == "yield" || identifier(word)
}

/// Type names javac prohibits referencing in `release` (`illegal.ref.to.restricted.type`).
pub(crate) fn restricted_reference(word: &str, release: u8) -> bool {
    matches!(word, "var" | "yield") && restricted_type(word, release).is_some()
}

/// Release javac reports when `word` is a restricted type name in `release`.
fn restricted_type(word: &str, release: u8) -> Option<u8> {
    match word {
        "var" if release >= 10 => Some(10),
        "yield" if release >= 14 => Some(14),
        "record" if release >= 16 => Some(14),
        "sealed" | "permits" if release >= 17 => Some(15),
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq, Default)]
enum RestrictedNames {
    /// At the type tree, `[` for an array type.
    #[default]
    Tree,
    /// At the name, as javac's `variableDeclaratorRest` for a local.
    Name,
    /// Not checked (`new`, `throws`, class literals, method reference qualifiers).
    Unchecked,
}

#[derive(Clone, Copy, PartialEq)]
enum LambdaParameterKind {
    Implicit,
    Explicit,
    Var,
}

/// javac's `LambdaClassifier` requires all lambda parameters to be implicit, explicit or `var`.
#[derive(Default)]
struct LambdaParameterKinds {
    first: Option<LambdaParameterKind>,
    mixed: bool,
    fragment: Option<&'static str>,
    var_names: Vec<usize>,
}

impl LambdaParameterKinds {
    fn add(&mut self, kind: LambdaParameterKind, name: usize, release: u8) {
        use LambdaParameterKind::*;
        if kind == Var {
            self.var_names.push(name);
        }
        let Some(first) = self.first else {
            self.first = Some(kind);
            return;
        };
        if first == kind || self.mixed {
            return;
        }
        self.mixed = true;
        self.fragment = match (first, kind) {
            (Var, _) | (_, Var) if release < 11 => None,
            (Var, Implicit) | (Implicit, Var) => Some("var.and.implicit.not.allowed"),
            (Var, Explicit) | (Explicit, Var) => Some("var.and.explicit.not.allowed"),
            _ => Some("implicit.and.explicit.not.allowed"),
        };
    }
}

const ILLEGAL_TOKEN: &str = "<illegal character>";

fn deprecated_doc(comment: &str) -> bool {
    let Some(doc) = comment.strip_prefix('*') else {
        return false;
    };
    let whitespace = [' ', '\t', '\x0c'];
    doc.contains("@deprecated")
        && doc.trim_matches('*').split(['\r', '\n']).any(|line| {
            line.trim_start_matches(whitespace)
                .trim_start_matches('*')
                .trim_start_matches(whitespace)
                .strip_prefix("@deprecated")
                .is_some_and(|rest| {
                    rest.is_empty() || rest.starts_with(whitespace) || rest.starts_with('\x1a')
                })
        })
}

impl<'a> Source<'a> {
    fn tokenize(
        &mut self,
        names: &'a elsa::sync::FrozenVec<Box<str>>,
        doc_comments: Option<bool>,
    ) -> Result<()> {
        let end = self.tokenize_range(names, doc_comments, 0..self.text.len())?;
        self.words.push((end, ""));
        Ok(())
    }

    /// Tokenizes `range`, which must start outside comments and literals. Returns the stop
    /// position.
    fn tokenize_range(
        &mut self,
        names: &'a elsa::sync::FrozenVec<Box<str>>,
        doc_comments: Option<bool>,
        range: std::ops::Range<usize>,
    ) -> Result<usize> {
        let source = &self.text[..range.end];
        let mut i = range.start;
        let mut pending = self.doc_comments.len();
        let mut deprecated = false;
        let mut templates: Vec<(bool, usize)> = Vec::new();
        while i < source.len() {
            let tail = &source[i..];
            let byte = tail.as_bytes()[0];
            if byte.is_ascii_whitespace() {
                i += 1;
                continue;
            }
            if tail.starts_with("//") {
                let mut length = tail.find(['\r', '\n']).unwrap_or(tail.len());
                if doc_comments == Some(true) && tail.starts_with("///") {
                    let first_line = length;
                    length = doc_comments::line_group_end(tail, length);
                    if i != 0 || length > first_line {
                        self.doc_comments.push(doc_comments::Comment::at(i));
                    }
                }
                i += length;
                continue;
            }
            if let Some(comment) = tail.strip_prefix("/*") {
                let end = comment.find("*/").ok_or("unterminated comment")?;
                if doc_comments.is_some() && comment.starts_with('*') {
                    self.doc_comments.push(doc_comments::Comment::at(i));
                }
                deprecated |= deprecated_doc(&comment[..end]);
                i += 4 + end;
                continue;
            }
            if pending < self.doc_comments.len() {
                let group = &mut self.doc_comments[pending..];
                group.reverse();
                for comment in group {
                    comment.token = i;
                }
                pending = self.doc_comments.len();
            }
            if std::mem::take(&mut deprecated) {
                self.deprecated_docs.push(i);
            }
            if byte == 0x1a {
                break;
            }
            let mut continuation = None;
            if let Some((_, depth)) = templates.last_mut() {
                match byte {
                    b'{' => *depth += 1,
                    b'}' if *depth == 0 => continuation = templates.pop().map(|(block, _)| block),
                    b'}' => *depth -= 1,
                    _ => {}
                }
            }
            let len = if matches!(byte, b'"' | 39) || continuation.is_some() {
                let before = self.lexical_errors.len();
                let template = continuation.is_some()
                    || byte == b'"'
                        && matches!(self.release, 21 | 22)
                        && self.words.last().is_some_and(|&(_, t)| t == ".");
                let previous_error = self.words.last().is_some_and(|w| w.1 == ILLEGAL_TOKEN);
                let len = strings::length(
                    tail,
                    template,
                    continuation,
                    self.compiler_release >= 23,
                    previous_error,
                    |offset, error| {
                        self.lexical_errors.push((i, i + offset, error));
                    },
                );
                if template && tail[..len].ends_with(r"\{") {
                    templates.push((
                        continuation.unwrap_or_else(|| tail.starts_with("\"\"\"")),
                        0,
                    ));
                }
                if self.lexical_errors.len() != before {
                    self.words.push((i, ILLEGAL_TOKEN));
                    i += len;
                    continue;
                }
                len
            } else if numbers::is_literal(tail) {
                let len = numbers::length(tail, self.compiler_release);
                let token = &tail[..len];
                if !token.is_ascii() {
                    for (offset, ch) in token.char_indices() {
                        if !ch.is_ascii() {
                            self.lexical_errors.push((
                                i + offset,
                                i + offset,
                                LexicalError::NonasciiDigit,
                            ));
                        }
                    }
                }
                len
            } else if identifiers::start(tail.chars().next().unwrap()) {
                let (len, word) = identifiers::scan(tail, names);
                if len != word.len() {
                    self.token_ends.insert(i, i + len);
                }
                self.words.push((i, word));
                i += len;
                continue;
            } else if tail.starts_with(">>>=") {
                4
            } else if ["...", "<<=", ">>="].iter().any(|op| tail.starts_with(op)) {
                3
            } else if tail.starts_with("..") {
                self.lexical_errors
                    .push((i, i + 1, LexicalError::IllegalDot));
                2
            } else if [
                "==", "!=", "<=", ">=", "++", "--", "&&", "||", "::", "->", "+=", "-=", "*=", "/=",
                "%=", "&=", "|=", "^=",
            ]
            .iter()
            .any(|s| tail.starts_with(s))
            {
                2
            } else if b"(){}[];:.,=+-*/%<>@!?|&^~".contains(&byte) {
                1
            } else {
                let ch = tail.chars().next().unwrap();
                let label = if let Some(unit) = self.surrogates.get(&i) {
                    format!("\\u{unit:04x}")
                } else if ch.is_ascii_graphic() {
                    ch.to_string()
                } else {
                    ch.encode_utf16(&mut [0; 2])
                        .iter()
                        .map(|u| format!("\\u{u:04x}"))
                        .collect()
                };
                self.lexical_errors
                    .push((i, i, LexicalError::IllegalChar(label)));
                self.words.push((i, ILLEGAL_TOKEN));
                i += ch.len_utf8();
                continue;
            };
            self.words.push((i, &tail[..len]));
            i += len;
        }
        Ok(i)
    }
}

pub enum InvalidTypeBound {
    Type {
        ty: Type,
        annotations: Vec<Annotation>,
        scope: Option<String>,
    },
    Declaration(DeclarationError),
}

pub struct HeaderType {
    pub ty: Type,
    pub offset: usize,
    /// javac validates class type parameters and supertypes when it starts attributing their
    /// class.
    pub anchor: usize,
    pub applications: Vec<TypeApplication>,
}

#[derive(Default)]
pub struct HeaderReads {
    pub imports: Vec<String>,
    pub permits: HashMap<String, Vec<String>>,
    pub types: std::collections::BTreeMap<usize, Vec<String>>,
    pub bases: HashMap<String, Vec<(u16, Range<usize>)>>,
    pub members: HashMap<String, Vec<Range<usize>>>,
    pub components: HashMap<String, Vec<Range<usize>>>,
}

impl HeaderReads {
    pub fn record(&mut self, pos: usize, name: &str) {
        self.types.entry(pos).or_default().push(name.to_string());
    }
}

#[derive(Default)]
pub struct SourceChecks {
    /// Member types replaced by `Type::erroneous_class`.
    pub erroneous_declarations: bool,
    /// Classes in entering order with the start of their body.
    pub class_bodies: Vec<(usize, String, usize)>,
    /// Types named outside bodies, by entering index of the class, offset and binary name.
    pub signature_refs: Vec<(usize, usize, String)>,
    /// The Annotate queue slot of a member signature's type reference, by its offset. See
    /// `queue_method_annotations`.
    pub ref_slots: HashMap<usize, (usize, u8)>,
    pub header_reads: Option<HeaderReads>,
    pub scoped_bounds: std::collections::BTreeMap<usize, Vec<ScopedTypeBound>>,
    pub erroneous_formals: std::collections::BTreeMap<usize, Vec<u8>>,
    pub coverage_sites: Option<HashMap<usize, unicode::CoverageSite>>,
    pub header_types: Vec<HeaderType>,
    pub invalid_bounds: Vec<(usize, InvalidTypeBound)>,
    pub type_applications: TypeApplications,
    pub unnamed_variables: Vec<usize>,
    pub string_templates: Vec<usize>,
    pub imports: Vec<(usize, imports::Check)>,
    pub inner_statics: Vec<InnerStaticSite>,
    pub member_type_errors: Vec<(usize, DeclarationError, Option<String>)>,
    pub enter_issues: Vec<missing::EnterIssue>,
    pub parse_warnings: Vec<(usize, crate::lint::ParseWarning)>,
    pub name_parens: std::collections::BTreeMap<usize, unicode::NameParens>,
    /// javac's position for each method call argument, keyed by the opening `(` position.
    pub call_arguments: crate::hash::HashMap<usize, std::rc::Rc<[usize]>>,
    pub grouped_arguments: std::collections::BTreeMap<usize, usize>,
    pub intersections: Vec<(std::ops::Range<usize>, Vec<Type>, String)>,
    pub annotations: Vec<crate::annotation::UseSite>,
    pub repeated_groups: Vec<crate::annotation::RepeatedGroup>,
    pub scoping_annotations: Vec<crate::annotation::ScopingAnnotations>,
    pub annotation_defaults: Vec<crate::annotation::DefaultSite>,
    pub variables: Vec<AnnotatedVariable>,
    /// Method bodies skipped by the parser (`Source::defer_bodies`).
    pub deferred_bodies: Vec<DeferredBody>,
}

/// Parser state at a skipped method body, used to parse it later.
pub struct DeferredBody {
    scope: Rc<BodyScope>,
    /// Position of the word before `{`.
    before: usize,
    /// Position of `{`, as in `MethodSpan::body`.
    pub offset: usize,
    /// Position after `}`.
    end: usize,
    tokens: usize,
    type_variables: HashMap<String, TypeVariable>,
    static_boundary: usize,
    strict_context: bool,
    parameterized_context: bool,
    classes_entered: usize,
}

/// State shared by methods of a class.
struct BodyScope {
    package: String,
    imports: Imports,
    generic_owners: Vec<Type>,
    inner_depths: Vec<usize>,
    class_order: Vec<usize>,
}

impl SourceChecks {
    /// Whether parsing deferred bodies produced only call and type argument positions. Anything
    /// else should have been available before body compilation.
    pub fn only_body_sites(&self) -> bool {
        self.header_reads.is_none()
            && self.coverage_sites.is_none()
            && self.deferred_bodies.is_empty()
            && [
                self.scoped_bounds.len(),
                self.erroneous_formals.len(),
                self.header_types.len(),
                self.invalid_bounds.len(),
                self.unnamed_variables.len(),
                self.string_templates.len(),
                self.imports.len(),
                self.inner_statics.len(),
                self.member_type_errors.len(),
                self.enter_issues.len(),
                self.parse_warnings.len(),
                self.name_parens.len(),
                self.intersections.len(),
                self.annotations.len(),
                self.repeated_groups.len(),
                self.scoping_annotations.len(),
                self.annotation_defaults.len(),
                self.variables.len(),
            ]
            .iter()
            .all(|&len| len == 0)
    }
}

pub type InnerStaticSite = (String, usize, InnerStatic);

pub enum InnerStatic {
    Enum,
    ExplicitType,
    Annotation { explicit_static: bool },
    Member,
    Field(usize),
}

pub struct AnnotatedVariable {
    pub name_offset: usize,
    pub offset: usize,
    pub name: String,
    pub kind: &'static str,
    pub typed: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RecoveryTarget {
    Statement,
    Member,
    MethodBody,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ExpressionMode {
    Assignment,
    ArrayDimension,
    Conditional,
    SwitchLabel,
}

impl ExpressionMode {
    fn allows_assignment(self) -> bool {
        matches!(self, Self::Assignment | Self::ArrayDimension)
    }
}

/// Moves the contents to an exactly sized list, retaining `list`'s capacity for reuse.
fn exact<T>(list: &mut Vec<T>) -> Vec<T> {
    let mut out = Vec::with_capacity(list.len());
    out.append(list);
    out
}

fn fit<T>(list: &mut Vec<T>) {
    if list.capacity() > list.len() {
        *list = exact(list);
    }
}

struct Parser<'a> {
    source: &'a Source<'a>,
    pending_docs: &'a [doc_comments::Comment],
    unattached_docs: &'a [doc_comments::Comment],
    last_group: Option<(usize, usize)>,
    /// Start of the current expression statement. javac reads it in `EXPR | TYPE` mode, allowing
    /// type annotations in qualified names (`a.@A B.m()`).
    statement_start: Option<usize>,
    warnings: crate::lint::SourceWarnings,
    raw_argument_depth: usize,
    /// First issue of the leading type annotations of the type being parsed. javac attributes them
    /// after the annotations on the qualifiers and dimensions.
    leading_issues: Option<usize>,
    /// First issue of the last element type and the word after it. javac attributes the array
    /// dimensions that follow before it.
    prefix_end: Option<(usize, usize)>,
    /// First issue of the local variable declaration being parsed.
    local_issues: Option<usize>,
    /// Where javac attributes the annotations being parsed in a body, see `EnterIssue::anchor`.
    annotation_anchor: Option<usize>,
    raw_validations: Vec<usize>,
    locate_bounds: bool,
    header_context: Option<(String, HeaderPart)>,
    /// Supertype with wildcard arguments that `supertype` rejected.
    wildcard_supertype: Option<Type>,
    supertype_anchor: usize,
    /// Validator errors of one type share its first error's position, so they keep their order.
    validator_anchors: HashMap<usize, usize>,
    /// javac accepts `var` in a nested record pattern during parsing and rejects it during
    /// attribution.
    allow_restricted_type: bool,
    /// Where javac's `unannotatedType` check reports `record`, `sealed` and `permits` as the
    /// next type's name.
    restricted_names: RestrictedNames,
    allow_yield_statement: bool,
    type_applications: Option<Vec<TypeApplication>>,
    release: u8,
    strict_context: bool,
    parameterized_context: bool,
    checks: SourceChecks,
    header_errors: Vec<(usize, DeclarationError)>,
    declaration_errors: Vec<(usize, DeclarationError)>,
    /// Syntax error that stopped the parser, with its position.
    syntax_error: Option<(usize, usize, DeclarationError)>,
    /// Position of the last syntax error reported (javac's `S.errPos()`).
    syntax_error_end: Option<usize>,
    /// End of the furthest syntax error (javac's `errorEndPos`). Block statements skip ahead
    /// after a statement that ends before it.
    error_end: Option<usize>,
    /// Token where an erroneous primary ends after javac's in-place recovery, like `?` in
    /// `m.<?>f()`. The expression continues there.
    resume_expression: Option<usize>,
    /// javac's parser mode after modifier annotations with arguments, which leave it in
    /// expression mode. `illegal()` outside expressions reports by this mode.
    expression_mode: bool,
    /// Parse one member of a class without braces: a top-level method or field.
    single_member: bool,
    /// Whether a top-level method or field made javac 21 parse an unnamed class.
    unnamed_member: bool,
    /// Errors javac discovers only during class attribution.
    generic_owners: Vec<Type>,
    static_boundary: usize,
    /// Type variables hidden by an enclosing local record, enum or interface.
    static_type_variables: Vec<String>,
    /// Number of enclosing classes with an instance for each class in `generic_owners`.
    pub(super) inner_depths: Vec<usize>,
    /// Classes in preorder, matching javac's member completion order.
    class_order: Vec<usize>,
    classes_entered: usize,
    has_assertion: bool,
    generated: Vec<Class>,
    enclosing_method: Option<(String, String)>,
    initializer_lambda: Option<InitializerContext>,
    record_constructor: Option<RecordConstructor>,
    /// Both `sealed` and `non-sealed` on the type being declared.
    sealing_conflict: bool,
    /// Lambdas outside the current class body.
    class_lambdas: usize,
    /// Whether the current class is local, anonymous or nested inside either.
    in_local_class: bool,
    /// Parameters and locals declared so far in the enclosing bodies, which may hide fields named
    /// in a body annotation's value.
    body_names: Vec<String>,
    /// For members of a local or anonymous class: their attribution depth and the class body.
    local_signatures: Option<(usize, usize)>,
    /// Duplicate record components by record, with the first component's type position.
    record_duplicates: HashMap<String, Vec<(usize, RecordComponent)>>,
    /// Number of enclosing blocks where local variables may be visible.
    block_depth: usize,
    /// Reusable working lists allow finished lists to have exact capacity.
    statement_pool: Vec<Vec<Statement>>,
    argument_pool: Vec<(Vec<Expr>, Vec<usize>)>,
    no_sites: std::rc::Rc<[usize]>,
    annotation_scan: Option<usize>,
    /// Enclosing field initializers. javac attributes them with the bodies.
    initializer_depth: usize,
    annotation_literal_errors: Option<Vec<usize>>,
    type_variables: HashMap<String, TypeVariable>,
    lambda_names: Vec<indexmap::IndexSet<String>>,
    local_initializers: Vec<(String, bool)>,
    catch_writes: Vec<(String, bool)>,
    lookup: &'a Lookup<'a>,
    qualified_parents: Option<&'a HashMap<String, Option<Type>>>,
    scope_name: Option<Rc<str>>,
    index_local: &'a dyn Fn(&Class, Vec<Declaration>) -> Result<()>,
    words: &'a [(usize, &'a str)],
    pos: usize,
    package: String,
    imports: Imports,
}

pub struct Source<'a> {
    pub base_imports: Option<std::sync::Arc<[String]>>,
    /// What each `import module` declaration names, filled in by `module_import_names`' caller.
    pub module_imports: HashMap<String, crate::classpath::ModuleImport>,
    pub implicit_str: bool,
    pub compiler_release: u8,
    pub preview: bool,
    /// Skip method bodies without classes or annotations and fill them in by reparsing.
    pub defer_bodies: bool,
    doc_comments: Vec<doc_comments::Comment>,
    deprecated_docs: Vec<usize>,
    pub lexical_errors: Vec<(usize, usize, LexicalError)>,
    token_ends: std::collections::BTreeMap<usize, usize>,
    surrogates: &'a std::collections::BTreeMap<usize, u16>,
    release: u8,
    text: &'a str,
    pub unnamed_sites: Vec<usize>,
    pub invalid_unnamed_items: Vec<usize>,
    words: words::Words<'a>,
}

impl<'a> Source<'a> {
    pub fn new(
        translated: &'a unicode::Translated,
        release: u8,
        names: &'a elsa::sync::FrozenVec<Box<str>>,
    ) -> Result<Self> {
        Self::with_doc_comments(translated, release, release, names, None)
    }

    pub fn with_doc_comments(
        translated: &'a unicode::Translated,
        release: u8,
        compiler_release: u8,
        names: &'a elsa::sync::FrozenVec<Box<str>>,
        doc_comments: Option<bool>,
    ) -> Result<Self> {
        let mut source = Self::untokenized(translated, release, compiler_release);
        source.tokenize(names, doc_comments)?;
        if !translated.broken_escapes.is_empty() {
            source.lexical_errors.extend(
                translated
                    .broken_escapes
                    .iter()
                    .map(|&at| (at, at, LexicalError::IllegalUnicodeEscape)),
            );
            source.lexical_errors.sort_by_key(|e| e.0);
        }
        Ok(source)
    }

    /// Called when the token list becomes immutable.
    pub fn seal(&mut self) {
        self.words.seal();
        if self.defer_bodies {
            self.words.index_blocks();
        }
    }

    fn untokenized(translated: &'a unicode::Translated, release: u8, compiler_release: u8) -> Self {
        Self {
            release,
            base_imports: None,
            module_imports: HashMap::default(),
            implicit_str: false,
            compiler_release,
            preview: false,
            defer_bodies: false,
            text: &translated.text,
            unnamed_sites: Vec::new(),
            invalid_unnamed_items: Vec::new(),
            doc_comments: Vec::new(),
            deprecated_docs: Vec::new(),
            words: words::Words::new(),
            lexical_errors: Vec::new(),
            token_ends: Default::default(),
            surrogates: &translated.surrogates,
        }
    }

    /// Only the words in deferred bodies plus the word before each, for `parse_bodies`.
    pub fn for_bodies(
        translated: &'a unicode::Translated,
        release: u8,
        compiler_release: u8,
        names: &'a elsa::sync::FrozenVec<Box<str>>,
        bodies: &[DeferredBody],
    ) -> Result<Self> {
        let mut source = Self::untokenized(translated, release, compiler_release);
        for body in bodies {
            let end = source.tokenize_range(names, None, body.before..body.end)?;
            if end != body.end {
                return Err("deferred body ends inside a token".into());
            }
        }
        source.words.push((source.text.len(), ""));
        Ok(source)
    }

    fn lexical_error_before(&self, lookahead: usize) -> Option<&(usize, usize, LexicalError)> {
        let end = self
            .lexical_errors
            .partition_point(|(token, _, _)| *token <= lookahead);
        self.lexical_errors[..end].last()
    }

    /// javac's lexer moves `errPos` to each lexical error it scans.
    fn lexer_suppresses(&self, offset: usize, lookahead: usize) -> bool {
        let end = self
            .lexical_errors
            .partition_point(|(token, _, _)| *token <= lookahead);
        self.lexical_errors[..end].iter().any(|(_, pos, error)| {
            !matches!(
                error,
                LexicalError::NonasciiDigit | LexicalError::IllegalUnicodeEscape
            ) && offset <= *pos
        })
    }

    fn diagnostic_anchor(&self, offset: usize, issue: &DeclarationError) -> usize {
        if let DeclarationError::NotStatement(lookahead) = issue
            && let Some((anchor, _, _)) = self.lexical_error_before(*lookahead)
        {
            return offset.max(*anchor);
        }
        if let DeclarationError::Number(error) = issue
            && !matches!(error, crate::diagnostics::NumberError::Underscore)
        {
            // javac diagnoses the whole literal after scanning its digits and separators.
            let end = self.words.partition_point(|w| w.0 <= offset);
            if let Some(&(start, token)) = self.words[..end].last() {
                return start + token.len().saturating_sub(1);
            }
        }
        offset
    }

    /// Names in import declarations, without `*` and with `/` separators.
    pub fn import_names(&self, names: &mut Vec<String>) {
        let mut i = 0;
        while let Some(&(_, word)) = self.words.get(i) {
            i += 1;
            match word {
                "import" => {
                    let mut name = String::new();
                    while let Some(&(_, word)) = self.words.get(i) {
                        match word {
                            ";" | "*" | "" => break,
                            "static" => {}
                            "." => name.push('/'),
                            _ => name.push_str(word),
                        }
                        i += 1;
                    }
                    name.truncate(name.trim_end_matches('/').len());
                    names.push(name);
                }
                "class" | "interface" | "enum" | "record" | "{" => break,
                _ => {}
            }
        }
    }

    pub fn omit_types(&mut self, spans: &[&std::ops::RangeInclusive<usize>]) {
        self.words
            .list()
            .retain(|(offset, _)| !spans.iter().any(|r| r.contains(offset)));
    }

    fn scan_declarations(&self, start_item: impl FnMut(usize)) -> Vec<Declaration> {
        Self::scan_types(&self.words, self.release, None, start_item)
    }

    fn scan_types(
        words: &[(usize, &str)],
        release: u8,
        owner: Option<(String, bool)>,
        mut start_item: impl FnMut(usize),
    ) -> Vec<Declaration> {
        let mut declarations = Vec::new();
        let owner_body = owner.is_some();
        let mut scopes: Vec<Option<(String, bool)>> = owner.map(Some).into_iter().collect();
        let mut pending = None;
        let mut parens = 0usize;
        let mut flags = 0;
        let mut package = String::new();
        let mut start = true;
        for (i, &(_, word)) in words.iter().enumerate() {
            if start && !word.is_empty() && word != ";" {
                start_item(i);
                start = false;
            }
            match word {
                "(" => parens += 1,
                ")" => parens = parens.saturating_sub(1),
                _ if parens != 0 => continue,
                "package" if scopes.is_empty() => {
                    for &(_, part) in words[i + 1..].iter().take_while(|t| t.1 != ";") {
                        package.push_str(if part == "." { "/" } else { part });
                    }
                    package.push('/');
                }
                "public" => flags |= PUBLIC,
                "static" => flags |= STATIC,
                "private" => flags |= PRIVATE,
                "protected" => flags |= PROTECTED,
                "{" => {
                    scopes.push(pending.take());
                    flags = 0;
                }
                "}" => {
                    scopes.pop();
                    if owner_body && scopes.is_empty() {
                        break;
                    }
                    start = scopes.is_empty();
                    flags = 0;
                }
                ";" => {
                    flags = 0;
                    start = scopes.is_empty();
                }
                "class" | "record" | "enum" | "interface"
                    if scopes.last().is_none_or(Option::is_some) =>
                {
                    if let Some(&(pos, simple)) = words.get(i + 1)
                        && (type_identifier(simple, release)
                            || simple == "yield"
                            || word == "class" && pos == words[i].0)
                    {
                        let binary = match scopes.last() {
                            Some(Some((owner, interface))) => {
                                if word != "class" || *interface {
                                    flags |= STATIC;
                                }
                                if *interface {
                                    flags |= PUBLIC;
                                }
                                format!("{owner}${simple}")
                            }
                            _ => format!("{package}{simple}"),
                        };
                        declarations.push(Declaration {
                            name: binary.clone(),
                            flags: flags
                                | match word {
                                    "interface" if i > 0 && words[i - 1].1 == "@" => {
                                        INTERFACE | ANNOTATION
                                    }
                                    "interface" => INTERFACE,
                                    "enum" => ENUM,
                                    _ => 0,
                                },
                            pos: if i > 0 && words[i - 1].1 == "@" {
                                i - 1
                            } else {
                                i
                            },
                            owner: scopes
                                .last()
                                .and_then(|s| s.as_ref())
                                .map(|(n, _)| n.clone()),
                        });
                        pending = Some((binary, word == "interface"));
                    }
                }
                _ => {}
            }
        }
        declarations
    }

    fn parser<'b>(
        &'b self,
        lookup: &'b Lookup<'b>,
        index_local: &'b dyn Fn(&Class, Vec<Declaration>) -> Result<()>,
    ) -> Parser<'b> {
        Parser {
            source: self,
            pending_docs: &[],
            unattached_docs: &[],
            last_group: None,
            statement_start: None,
            warnings: Default::default(),
            raw_argument_depth: 0,
            leading_issues: None,
            prefix_end: None,
            local_issues: None,
            annotation_anchor: None,
            raw_validations: Vec::new(),
            locate_bounds: false,
            header_context: None,
            wildcard_supertype: None,
            supertype_anchor: 0,
            validator_anchors: HashMap::default(),
            allow_restricted_type: false,
            restricted_names: RestrictedNames::Tree,
            allow_yield_statement: self.release >= 14,
            type_applications: None,
            release: self.release,
            strict_context: false,
            parameterized_context: false,
            checks: SourceChecks::default(),
            header_errors: vec![],
            declaration_errors: vec![],
            syntax_error: None,
            syntax_error_end: None,
            error_end: None,
            resume_expression: None,
            expression_mode: false,
            single_member: false,
            unnamed_member: false,
            generic_owners: vec![],
            static_boundary: 0,
            static_type_variables: vec![],
            inner_depths: vec![],
            class_order: vec![],
            classes_entered: 0,
            has_assertion: false,
            generated: vec![],
            enclosing_method: None,
            scope_name: None,
            initializer_lambda: None,
            record_constructor: None,
            sealing_conflict: false,
            class_lambdas: 0,
            in_local_class: false,
            body_names: vec![],
            local_signatures: None,
            record_duplicates: HashMap::default(),
            block_depth: 0,
            statement_pool: vec![],
            argument_pool: vec![],
            no_sites: std::rc::Rc::new([]),
            annotation_scan: None,
            initializer_depth: 0,
            annotation_literal_errors: None,
            type_variables: HashMap::default(),
            lambda_names: vec![],
            local_initializers: vec![],
            catch_writes: vec![],
            qualified_parents: None,
            index_local,
            words: &self.words,
            lookup,
            pos: 0,
            package: String::new(),
            imports: Imports::default(),
        }
    }

    pub fn hierarchy(
        &self,
        decls: &[Declaration],
        lookup: &Lookup<'_>,
        headers: &mut HashMap<String, Box<Class>>,
        prelude: &mut Option<ImportPrelude>,
    ) {
        let mut parser = self.parser(lookup, &|_, _| Ok(()));
        *prelude = None;
        match parser.import_declarations() {
            Ok(None) => *prelude = parser.take_import_prelude(),
            Ok(Some(_)) => {}
            Err(_) => return,
        }
        let mut scopes = Vec::new();
        let mut decls = decls.iter().peekable();
        while let Some(decl) = decls.next() {
            let owner = decl.owner.as_deref();
            while parser.imports.lexical_owners.last().map(String::as_str) != owner {
                if scopes.pop().is_none() {
                    break;
                }
                parser.imports.lexical_owners.pop();
                parser.generic_owners.pop();
            }
            parser.pos = decl.pos;
            parser.type_variables.clear();
            parser.static_boundary = 0;
            if decl.flags & STATIC != 0 {
                parser.static_boundary = scopes.len();
            } else if let Some((variables, boundary)) = scopes.last() {
                parser.type_variables.clone_from(variables);
                parser.static_boundary = *boundary;
            }
            parser.parameterized_context = decl.flags & STATIC == 0
                && parser
                    .generic_owners
                    .last()
                    .is_some_and(|t| !matches!(t, Type::Object(_)));
            let header = parser
                .type_header(owner, None, decl.flags, Default::default())
                .ok();
            parser.imports.lexical_owners.truncate(scopes.len());
            if decls
                .peek()
                .is_some_and(|d| d.owner.as_ref() == Some(&decl.name))
            {
                let ty = header.as_ref().map_or_else(
                    || Type::Object(decl.name.clone()),
                    |c| c.declaration_type_in(parser.generic_owners.last(), &parser.type_variables),
                );
                parser.generic_owners.push(ty);
                parser.imports.lexical_owners.push(decl.name.clone());
                scopes.push((
                    std::mem::take(&mut parser.type_variables),
                    parser.static_boundary,
                ));
            }
            if let Some(header) = header {
                headers.insert(decl.name.clone(), Box::new(header));
            }
        }
    }

    pub fn parse(
        &self,
        lookup: &Lookup<'_>,
        index_local: &dyn Fn(&Class, Vec<Declaration>) -> Result<()>,
        qualified_parents: &HashMap<String, Option<Type>>,
        checks: &mut SourceChecks,
        locate_bounds: bool,
        warnings: &mut crate::lint::SourceWarnings,
        prelude: Option<ImportPrelude>,
        mut report: impl FnMut(usize, usize, DeclarationError, bool),
    ) -> std::result::Result<Vec<Class>, ParseFailure> {
        let source = self.text;
        let mut parser = self.parser(lookup, index_local);
        parser.qualified_parents = Some(qualified_parents);
        parser.locate_bounds = locate_bounds;
        parser.checks.coverage_sites = checks.coverage_sites.take();
        parser.checks.header_reads = checks.header_reads.take();
        parser.pending_docs = &self.doc_comments;
        parser.warnings = std::mem::take(warnings);
        let mut result = parser.compilation_unit(prelude);
        for class in result.iter_mut().flatten() {
            if class.methods.capacity() > class.methods.len() {
                class.methods = exact(&mut class.methods);
            }
            if class.fields.capacity() > class.fields.len() {
                class.fields = exact(&mut class.fields);
            }
        }
        *checks = parser.checks;
        *warnings = parser.warnings;
        fit(&mut checks.annotations);
        fit(&mut checks.deferred_bodies);
        fit(&mut checks.variables);
        fit(&mut checks.header_types);
        fit(&mut checks.imports);
        fit(&mut checks.enter_issues);
        fit(&mut checks.scoping_annotations);
        fit(&mut checks.annotation_defaults);
        fit(&mut warnings.deferred_type_uses);
        fit(&mut warnings.events);
        fit(&mut warnings.identity_types);
        fit(&mut warnings.top_levels);
        let validator_anchors = std::mem::take(&mut parser.validator_anchors);
        for (offset, error) in parser
            .header_errors
            .into_iter()
            .chain(parser.declaration_errors)
        {
            let member_enter = matches!(
                error,
                DeclarationError::CyclicBound(_)
                    | DeclarationError::RepeatedInterface
                    | DeclarationError::ConflictingModifiers(..)
                    | DeclarationError::IllegalModifier(_)
                    | DeclarationError::StaticReceiver
            ) && result.as_ref().is_ok_and(|classes| {
                !classes.iter().any(|c| {
                    (c.local.is_some() || c.anonymous.is_some())
                        && c.hierarchy_sites
                            .as_ref()
                            .is_some_and(|s| (s.declaration..=s.end).contains(&offset))
                })
            });
            let anchor = match error {
                DeclarationError::RawEnclosingType
                | DeclarationError::MissingMemberArguments
                | DeclarationError::StaticMemberOfParameterizedType => {
                    // javac validates a class header before attributing its members.
                    let header = result.as_ref().ok().and_then(|classes| {
                        classes
                            .iter()
                            .filter_map(|c| c.hierarchy_sites.as_deref())
                            .filter(|s| {
                                s.declaration <= offset
                                    && source[s.declaration..]
                                        .find('{')
                                        .is_some_and(|open| offset < s.declaration + open)
                            })
                            .map(|s| s.start)
                            .max()
                    });
                    header.unwrap_or_else(|| {
                        // With raw type warnings, `raw_order` places both in the Validator's order.
                        validator_anchors
                            .get(&offset)
                            .filter(|_| !warnings.rawtypes)
                            .copied()
                            .unwrap_or_else(|| {
                                warnings.raw_order.get(&offset).copied().unwrap_or(offset)
                            })
                    })
                }
                _ => self.diagnostic_anchor(offset, &error),
            };
            report(offset, anchor, error, member_enter);
        }
        result.map_err(|msg| {
            if let Some((offset, lookahead, error)) = parser.syntax_error {
                if parser.syntax_error_end.is_none_or(|end| offset > end)
                    && !self.lexer_suppresses(offset, lookahead)
                {
                    report(offset, self.diagnostic_anchor(offset, &error), error, false);
                }
                return ParseFailure::Reported;
            }
            let offset = parser.words[parser.pos].0;
            let line = source[..offset].bytes().filter(|&b| b == b'\n').count() + 1;
            ParseFailure::Message(format!("line {line}: {msg}"))
        })
    }
}

impl Source<'_> {
    /// Parses the bodies skipped by `parse` in the same order, using `Source::for_bodies`. Returns
    /// `None` if a body produces more than statements, such as an error, a class or an `assert`.
    pub fn parse_bodies(
        &self,
        lookup: &Lookup<'_>,
        qualified_parents: &HashMap<String, Option<Type>>,
        bodies: &[DeferredBody],
        checks: &mut SourceChecks,
        locate_bounds: bool,
        warnings: &mut crate::lint::SourceWarnings,
    ) -> Option<Vec<Vec<Statement>>> {
        let mut parser = self.parser(lookup, &|_, _| Err("class in deferred body".into()));
        parser.qualified_parents = Some(qualified_parents);
        parser.locate_bounds = locate_bounds;
        parser.warnings = std::mem::take(warnings);
        let mut parsed = Vec::with_capacity(bodies.len());
        let mut scope = None;
        let mut start = 0;
        for body in bodies {
            if !scope.is_some_and(|scope| Rc::ptr_eq(scope, &body.scope)) {
                parser.package.clone_from(&body.scope.package);
                parser.generic_owners.clone_from(&body.scope.generic_owners);
                parser.inner_depths.clone_from(&body.scope.inner_depths);
                parser.class_order.clone_from(&body.scope.class_order);
                scope = Some(&body.scope);
            }
            parser.imports = body.scope.imports.clone();
            parser.type_variables.clone_from(&body.type_variables);
            parser.static_boundary = body.static_boundary;
            parser.strict_context = body.strict_context;
            parser.parameterized_context = body.parameterized_context;
            parser.classes_entered = body.classes_entered;
            parser.pos = start + 1;
            let end = parser.pos + body.tokens;
            if self.words.get(parser.pos).map(|w| w.0) != Some(body.offset)
                || self.words.get(end - 1).map(|w| w.0 + 1) != Some(body.end)
            {
                return None;
            }
            let statements = parser.member_block().ok()?;
            if parser.pos != end {
                return None;
            }
            start = end;
            parsed.push(statements);
        }
        *checks = std::mem::take(&mut parser.checks);
        *warnings = std::mem::take(&mut parser.warnings);
        let clean = parser.header_errors.is_empty()
            && parser.declaration_errors.is_empty()
            && parser.syntax_error.is_none()
            && parser.syntax_error_end.is_none()
            && parser.generated.is_empty()
            && parser.raw_validations.is_empty()
            && !parser.has_assertion;
        clean.then_some(parsed)
    }
}

/// Why a source file could not be loaded.
pub enum ParseFailure {
    /// The syntax error was reported with its position. Like javac, stop after parsing.
    Reported,
    Message(String),
}

impl From<String> for ParseFailure {
    fn from(message: String) -> Self {
        Self::Message(message)
    }
}

pub(crate) fn primitive_keyword(word: &str) -> bool {
    matches!(
        word,
        "void" | "boolean" | "byte" | "char" | "short" | "int" | "long" | "float" | "double"
    )
}

pub(crate) fn map_variables(t: &Type, replace: &impl Fn(&str, &Type) -> Option<Type>) -> Type {
    map_variable_bounds(t, &mut |name, bound| replace(name, bound))
}

pub(crate) fn map_variable_bounds(
    t: &Type,
    replace: &mut impl FnMut(&str, &VariableBound) -> Option<Type>,
) -> Type {
    match t {
        Type::Variable(n, bound) => replace(n, bound).unwrap_or_else(|| t.clone()),
        Type::Parameterized(n, args) => Type::Parameterized(
            n.clone(),
            args.iter()
                .map(|t| map_variable_bounds(t, replace))
                .collect(),
        ),
        Type::Intersection(bounds) => Type::Intersection(
            bounds
                .iter()
                .map(|t| map_variable_bounds(t, replace))
                .collect(),
        ),
        Type::Member(outer, inner) => Type::Member(
            Box::new(map_variable_bounds(outer, replace)),
            Box::new(map_variable_bounds(inner, replace)),
        ),
        Type::Array(t) => map_variable_bounds(t, replace).array_of(1),
        Type::Extends(t) => Type::Extends(Box::new(map_variable_bounds(t, replace))),
        Type::Super(t) => Type::Super(Box::new(map_variable_bounds(t, replace))),
        _ => t.clone(),
    }
}

fn finish_type(
    base: String,
    args: Vec<Type>,
    dimensions: usize,
    vars: &HashMap<String, TypeVariable>,
) -> Result<Type> {
    if dimensions > 255 {
        return Err("array exceeds JVM dimension limit".into());
    }
    let element = if let Some(name) = base.strip_prefix('T').and_then(|s| s.strip_suffix(';')) {
        Type::Variable(
            name.into(),
            vars.get(name).ok_or("unknown type variable")?.bound.clone(),
        )
    } else if !args.is_empty() {
        Type::Parameterized(base[1..base.len() - 1].into(), args)
    } else {
        crate::classpath::value_type(&mut base.as_str())
            .ok_or_else(|| format!("unsupported scalar type {base}"))?
    };
    Ok(element.array_of(dimensions))
}

impl<'a> Parser<'a> {
    /// The value of the string literal just taken, with its unpaired surrogates restored.
    fn string_with_surrogates(&self, token: &str, value: String) -> Result<String> {
        if let Some(ch) = value.chars().find(|&ch| unicode::is_reserved(ch)) {
            return Err(format!(
                "character U+{:X} in a string literal is unsupported",
                u32::from(ch)
            ));
        }
        let start = self.words[self.pos - 1].0;
        let mut surrogates = self
            .source
            .surrogates
            .range(start..start + token.len())
            .peekable();
        if surrogates.peek().is_none() {
            return Ok(value);
        }
        let mut text = token.to_string();
        for (&at, &unit) in surrogates.rev() {
            let at = at - start;
            let len = text[at..].chars().next().map_or(0, char::len_utf8);
            text.replace_range(
                at..at + len,
                unicode::surrogate_char(unit).encode_utf8(&mut [0; 4]),
            );
        }
        strings::decode(&text)
    }

    fn require_feature(&mut self, feature: &'static str, pos: usize, since: u8) {
        if self.release < since
            && !self.declaration_errors.iter().any(
                |(_, e)| matches!(e, DeclarationError::Feature(name, _, _) if *name == feature),
            )
        {
            self.declaration_errors.push((
                self.words[pos].0,
                DeclarationError::Feature(feature, self.release, since),
            ));
        }
    }

    fn record_declaration_start(&mut self) -> bool {
        if self.peek() != "record" {
            return false;
        }
        let name = self.words[self.pos + 1].1;
        if name == "_" || !identifier_token(name) {
            return false;
        }
        self.require_feature("records", self.pos, 16);
        self.release >= 16
    }

    fn peek(&self) -> &'a str {
        self.words[self.pos].1
    }
    fn take(&mut self, s: &str) -> bool {
        if self.peek() != s {
            return false;
        }
        self.pos += 1;
        true
    }
    fn skip_empty_list_comma(&mut self, terminators: &[&str]) {
        if self.peek() == ","
            && self
                .words
                .get(self.pos + 1)
                .is_some_and(|t| terminators.contains(&t.1))
        {
            self.pos += 1;
        }
    }
    fn need(&mut self, s: &str) -> Result<()> {
        if self.take(s) {
            Ok(())
        } else {
            Err(self.expected(&[s]))
        }
    }
    fn name(&mut self) -> Result<String> {
        self.name_word().map(Into::into)
    }
    fn name_word(&mut self) -> Result<std::borrow::Cow<'a, str>> {
        let name = self.peek();
        // javac recovers everywhere. Here recovery is limited to names ending a declarator.
        if let Some(keyword) = ["enum", "assert"].into_iter().find(|k| *k == name)
            && matches!(self.words[self.pos + 1].1, "=" | ";" | "," | ")" | "[")
        {
            self.declaration_errors.push((
                self.words[self.pos].0,
                DeclarationError::KeywordAsIdentifier(keyword),
            ));
            self.pos += 1;
            return Ok(format!("<error:{}>", self.pos).into());
        }
        if !identifier(name) {
            return Err(self.expected(&["<identifier>"]));
        }
        self.check_underscore_identifier();
        self.pos += 1;
        Ok(name.into())
    }
    fn check_underscore_identifier(&mut self) -> bool {
        if self.peek() != "_" {
            return false;
        }
        let offset = self.words[self.pos].0;
        if self.release == 8 {
            self.checks
                .parse_warnings
                .push((offset, crate::lint::ParseWarning::Underscore));
            false
        } else {
            let error = if self.release >= 22 {
                DeclarationError::UnderscoreNotVariable
            } else {
                DeclarationError::UnderscoreAsIdentifier(self.source.preview && self.release == 21)
            };
            self.declaration_errors.push((offset, error));
            true
        }
    }
    /// Reports a missing token from `tokens` at the previous token's end, like javac. Returns the
    /// message used to abort parsing.
    fn expected(&mut self, tokens: &[&str]) -> String {
        self.expected_at(self.previous_end(), tokens)
    }
    /// Like [`Self::expected`], at the upcoming token as in javac's `syntaxError(token.pos, ..)`.
    fn expected_here(&mut self, tokens: &[&str]) -> String {
        self.expected_at(self.words[self.pos].0, tokens)
    }
    fn expected_at(&mut self, offset: usize, tokens: &[&str]) -> String {
        let error = if self.peek().is_empty() {
            DeclarationError::PrematureEof
        } else {
            DeclarationError::Expected(tokens.iter().map(|t| t.to_string()).collect())
        };
        self.syntax_failure(offset, error)
    }
    fn syntax_failure(&mut self, offset: usize, error: DeclarationError) -> String {
        let message = format!("{}, found '{}'", error.message(false), self.peek());
        self.syntax_error = Some((offset, self.words[self.pos].0, error));
        message
    }
    /// javac's `illegal()` when a token cannot start an expression or type.
    fn illegal_start(&mut self, expression: bool) -> String {
        let error = if self.peek().is_empty() {
            DeclarationError::PrematureEof
        } else if expression {
            DeclarationError::MissingExpression
        } else {
            DeclarationError::IllegalStartOfType
        };
        self.syntax_failure(self.words[self.pos].0, error)
    }
    fn previous_end(&self) -> usize {
        let (start, token) = self.words[self.pos.saturating_sub(1)];
        self.source
            .token_ends
            .get(&start)
            .copied()
            .unwrap_or(start + token.len())
    }
    fn take_unnamed(&mut self, feature_site: usize) -> bool {
        if self.release == 8 || self.source.compiler_release < 21 || !self.take("_") {
            return false;
        }
        let offset = self.words[feature_site].0;
        if self.source.compiler_release >= 22 {
            self.require_feature("unnamed.variables", feature_site, 22);
        } else if !self.source.preview && self.checks.unnamed_variables.is_empty() {
            self.declaration_errors
                .push((offset, DeclarationError::UnnamedPreviewDisabled));
        }
        self.checks.unnamed_variables.push(offset);
        true
    }

    fn binding_name(&mut self) -> Result<String> {
        if self.take_unnamed(self.pos) {
            if (self.release >= 22 || self.source.preview) && self.peek() == "[" {
                self.declaration_errors.push((
                    self.words[self.pos - 1].0,
                    DeclarationError::UnderscoreBrackets,
                ));
            }
            Ok(format!("<unnamed:{}>", self.pos))
        } else {
            let name = self.name()?;
            self.note_initializer_name(&name);
            if self.block_depth > 0 || self.initializer_depth > 0 {
                self.body_names.push(name.clone());
            }
            Ok(name)
        }
    }
    fn restricted_type_warning(&mut self, pos: usize) {
        let (offset, name) = self.words[pos];
        if name == "yield" && self.release < 14 {
            self.checks
                .parse_warnings
                .push((offset, crate::lint::ParseWarning::YieldTypeName));
        } else if self.release < 17 && matches!(name, "sealed" | "permits")
            || self.release < 16 && name == "record"
            || self.release < 10 && name == "var"
        {
            self.warnings.events.push(crate::lint::Warning {
                offset,
                kind: crate::lint::WarningKind::RestrictedType(name.into()),
            });
        }
    }
    /// Name of a type or type parameter being declared. javac reports restricted type names and
    /// continues parsing.
    fn declared_type_name(&mut self) -> Result<String> {
        let (offset, name) = self.words[self.pos];
        let Some(since) = restricted_type(name, self.release) else {
            return self.type_identifier();
        };
        self.declaration_errors.push((
            offset,
            DeclarationError::RestrictedType(name.into(), RestrictedUse::Declaration(since)),
        ));
        self.pos += 1;
        Ok(name.into())
    }
    /// javac's error for `var` where the type cannot be inferred, at the word at `pos`.
    fn var_type_error(&mut self, pos: usize, usage: RestrictedUse) {
        self.declaration_errors.push((
            self.words[pos].0,
            DeclarationError::RestrictedType("var".into(), usage),
        ));
    }
    fn type_identifier(&mut self) -> Result<String> {
        self.restricted_type_warning(self.pos);
        if let Some(keyword) = ["enum", "assert"].into_iter().find(|k| *k == self.peek()) {
            let offset = self.words[self.pos].0;
            return Err(self.syntax_failure(offset, DeclarationError::KeywordAsIdentifier(keyword)));
        }
        if !identifier(self.peek()) {
            return Err(self.expected(&["<identifier>"]));
        }
        if !type_identifier(self.peek(), self.release) {
            return Err(format!("expected type identifier, found '{}'", self.peek()));
        }
        self.name()
    }
    fn type_base(&mut self) -> Result<String> {
        let primitive = match self.peek() {
            "int" => "I",
            "byte" => "B",
            "char" => "C",
            "boolean" => "Z",
            "short" => "S",
            "long" => "J",
            "double" => "D",
            "float" => "F",
            _ => "",
        };
        if !primitive.is_empty() {
            self.pos += 1;
            return Ok(primitive.into());
        }
        Ok(["L", &self.type_name()?, ";"].concat())
    }
    fn type_prefix(&mut self) -> Result<Type> {
        let mut annotations = vec![];
        let ty = self.declared_prefix_at(&mut annotations, None, false)?;
        if !annotations.is_empty() {
            return Err("type annotations in this expression are unsupported".into());
        }
        Ok(ty)
    }
    fn dimensions(&mut self) -> Result<usize> {
        let mut n = 0;
        while self.take("[") {
            self.need("]")?;
            n += 1;
        }
        Ok(n)
    }
    fn ty(&mut self) -> Result<Type> {
        let ty = self.type_prefix()?;
        ty.with_dimensions(self.dimensions()?)
    }
    fn end_of_name(&self) -> usize {
        self.end_of_name_at(self.pos)
    }
    fn end_of_name_at(&self, start: usize) -> usize {
        let mut end = start + 1;
        while matches!(self.words.get(end..end+2), Some([(_, "."), (_, next)]) if identifier(next))
        {
            end += 2;
        }
        end
    }
    /// Parse `(A & B) x` as an intersection cast when `&` follows the type and an operand follows
    /// `)`.
    fn array_cast_bound(&mut self, start: usize, ty: &Type) -> bool {
        if !matches!(ty, Type::Array(_)) {
            return false;
        }
        let Some(bracket) = (start..self.pos).find(|&i| self.words[i].1 == "[") else {
            return false;
        };
        let found = (self.lookup.print_type)(ty);
        self.invalid_type_use(
            self.words[bracket].0,
            DeclarationError::InvalidSupertype(found),
        );
        true
    }

    /// javac's `checkIntersection`: bounds after the first must be distinct interfaces.
    /// Returns whether the bound made the cast erroneous.
    /// Position of a type tree without its last type arguments, like javac's `checkBase`.
    pub(crate) fn type_clazz_position(&self, start: usize, end: usize) -> usize {
        let mut depth = 0usize;
        let mut position = self.words[start].0;
        for &(offset, token) in &self.words[start..end] {
            match token {
                "<" => depth += 1,
                ">" => depth = depth.saturating_sub(1),
                ">>" => depth = depth.saturating_sub(2),
                ">>>" => depth = depth.saturating_sub(3),
                "." if depth == 0 => position = offset,
                _ => {}
            }
        }
        position
    }

    fn interface_cast_bound(&mut self, start: usize, bound: &Type, prior: &[Type]) -> Result<bool> {
        let (Type::Object(name) | Type::Parameterized(name, _)) = bound else {
            return Ok(false);
        };
        let Some(flags) = (self.lookup.flags)(name)? else {
            return Ok(false);
        };
        // The position of the outermost type tree: its last type arguments or member select.
        let mut depth = 0usize;
        let mut position = self.words[start].0;
        for &(offset, token) in &self.words[start..self.pos] {
            match token {
                "<" => {
                    if depth == 0 {
                        position = offset;
                    }
                    depth += 1;
                }
                ">" => depth = depth.saturating_sub(1),
                ">>" => depth = depth.saturating_sub(2),
                ">>>" => depth = depth.saturating_sub(3),
                "." if depth == 0 => position = offset,
                _ => {}
            }
        }
        if flags & INTERFACE == 0 {
            let position = self.type_clazz_position(start, self.pos);
            self.invalid_type_use(position, DeclarationError::InterfaceExpected);
            return Ok(true);
        }
        if prior
            .iter()
            .any(|t| t.class_name().as_deref() == Some(name.as_str()))
        {
            self.invalid_type_use(position, DeclarationError::RepeatedInterface);
        }
        Ok(false)
    }

    fn intersection_cast(&self, end: usize) -> bool {
        let after = self.type_arguments_end(end).unwrap_or(end);
        if self.words.get(after).map(|t| t.1) != Some("&") {
            return false;
        }
        let mut depth = 0;
        for (i, &(_, token)) in self.words.iter().enumerate().skip(after) {
            match token {
                "(" => depth += 1,
                ")" if depth > 0 => depth -= 1,
                ")" => {
                    return self.words.get(i + 1).is_some_and(|&(_, next)| {
                        identifier(next)
                            || matches!(
                                next,
                                "(" | "!"
                                    | "~"
                                    | "new"
                                    | "this"
                                    | "super"
                                    | "switch"
                                    | "null"
                                    | "true"
                                    | "false"
                                    | "void"
                                    | "boolean"
                                    | "byte"
                                    | "short"
                                    | "char"
                                    | "int"
                                    | "long"
                                    | "float"
                                    | "double"
                            )
                            || next.starts_with(['"', '\''])
                            || numbers::is_literal(next)
                    });
                }
                ";" | "{" | "}" => return false,
                _ => {}
            }
        }
        false
    }
    fn after_type_arguments(&self, start: usize) -> Option<&str> {
        self.words.get(self.type_arguments_end(start)?).map(|t| t.1)
    }
    /// javac's position for the type starting at `start`. Use the last `.` of a qualified name or
    /// the `<` or `[` following the name.
    fn first_type_argument_site(&self, mut start: usize) -> usize {
        let word = |i: usize| self.words.get(i).map_or("", |t| t.1);
        let mut site = self.words[start].0;
        start += 1;
        while word(start) == "." && identifier(word(start + 1)) {
            site = self.words[start].0;
            start += 2;
        }
        if matches!(word(start), "<" | "[") {
            site = self.words[start].0;
        }
        site
    }

    /// Whether `[` follows the type starting at `start`, as in array creation.
    fn array_after_type(&self, mut start: usize) -> bool {
        loop {
            start = self.after_annotations(start);
            match self.words.get(start).map(|t| t.1) {
                Some(word) if identifier(word) => start += 1,
                _ => return false,
            }
            if let Some(end) = self.type_arguments_end(start) {
                start = end;
            }
            match self.words.get(start).map(|t| t.1) {
                Some(".") => start += 1,
                Some("[" | "@") => return true,
                _ => return false,
            }
        }
    }
    fn type_arguments_end(&self, start: usize) -> Option<usize> {
        if self.words.get(start)?.1 != "<" {
            return None;
        }
        let mut depth = 1;
        let mut parens = 0;
        for (i, &(_, token)) in self.words.iter().enumerate().skip(start + 1) {
            match token {
                "(" => parens += 1,
                ")" if parens > 0 => parens -= 1,
                _ if parens > 0 => {}
                "?" if !matches!(
                    self.words.get(i + 1).map(|t| t.1),
                    Some("extends" | "super" | "," | ">")
                ) =>
                {
                    break;
                }
                "<" => depth += 1,
                ">" => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(i + 1);
                    }
                }
                ":" | "->" | ")" | ";" | "{" | "}" => break,
                _ => {}
            }
        }
        None
    }
    fn type_expression_end(&self, name_end: usize) -> (usize, usize) {
        let mut type_end = name_end;
        let mut array_annotations = true;
        while let Some(after) = self.type_arguments_end(type_end) {
            if type_end == name_end {
                // These suffixes distinguish the first type argument list from a comparison.
                array_annotations = matches!(self.words[after].1, "." | "[" | "::");
            }
            type_end = after;
            while matches!(self.words.get(type_end..type_end+2), Some([(_, "."), (_, member)]) if identifier(member))
            {
                type_end += 2;
            }
        }
        let mut end = type_end;
        loop {
            let dimension = if self.words[end].1 == "@" && array_annotations {
                self.after_annotations(end)
            } else {
                end
            };
            if !matches!(
                self.words.get(dimension..dimension + 2),
                Some([(_, "["), (_, "]")])
            ) {
                return (type_end, end);
            }
            end = dimension + 2;
        }
    }

    fn type_expression(
        &mut self,
        reference_annotations: &mut Vec<Annotation>,
    ) -> Result<Option<Expr>> {
        if !identifier(self.peek()) && !primitive_keyword(self.peek()) {
            return Ok(None);
        }
        let start = self.words[self.pos].0;
        let name_end = self.end_of_name();
        if matches!(
            self.words.get(name_end..name_end + 2),
            Some([(_, "."), (_, "super")])
        ) && self.words.get(name_end + 2).is_none_or(|w| w.1 != "(")
        {
            let dot = self.words[name_end].0;
            let owner = self.type_name()?;
            self.pos += 2;
            self.variable_use("this");
            return Ok(Some(Expr::Super(Some(owner), dot)));
        }
        // `X.@A Y.super.m()`: javac's `term3` reads the annotated qualifier as a type.
        let mut qualifier_end = name_end;
        while matches!(
            self.words.get(qualifier_end..qualifier_end + 2),
            Some([(_, "."), (_, "@")])
        ) {
            let next = self.after_annotations(qualifier_end + 1);
            if !identifier(self.words[next].1) {
                break;
            }
            qualifier_end = self.end_of_name_at(next);
        }
        if qualifier_end != name_end
            && self.statement_start == Some(start)
            && matches!(
                self.words.get(qualifier_end..qualifier_end + 2),
                Some([(_, "."), (_, "super")])
            )
            && self.words.get(qualifier_end + 2).is_none_or(|w| w.1 != "(")
        {
            let dot = self.words[qualifier_end].0;
            let first = self.pos;
            let mut name = String::new();
            let mut dots = vec![];
            loop {
                name.push_str(&self.name()?);
                if self.pos >= qualifier_end {
                    break;
                }
                dots.push(self.pos);
                self.pos += 1;
                // javac resolves these annotations but never checks where they apply.
                self.annotations()?;
                name.push('/');
            }
            let owner = self.named_type(first, &name, &dots, None)?;
            self.pos += 2;
            self.variable_use("this");
            return Ok(Some(Expr::Super(Some(owner), dot)));
        }
        let (type_end, end) = self.type_expression_end(name_end);
        if self.peek() == "void" && end != name_end {
            // javac's `term3` takes only `void.class`.
            return Ok(None);
        }
        let reference = self.words.get(end).is_some_and(|t| t.1 == "::");
        if reference
            && end == name_end
            && self.words[self.pos..name_end]
                .iter()
                .any(|t| t.1 == "yield")
            && self
                .words
                .get(self.type_arguments_end(end + 1).unwrap_or(end + 1))
                .is_some_and(|t| t.1 == "new")
        {
            let pos = self.pos;
            let name = self.dotted_name()?;
            if name == "yield"
                && !self.type_variables.contains_key(&name)
                && !self
                    .imports
                    .resolve_qualified(
                        self.package.trim_end_matches('/'),
                        &name,
                        self.lookup,
                        None,
                        ImportPhase::Attr,
                    )?
                    .1
            {
                self.restricted_yield_reference(start, true);
                if self.release < 14 {
                    self.missing_type(pos, &name, false, &[])?;
                }
                return Ok(Some(Expr::erroneous(start)));
            }
            self.qualified_access(pos, &name, &[], None, false)?;
            self.pos = pos;
        }
        let primitive = self.peek() != "void" && primitive_keyword(self.peek());
        if reference && (end != name_end || primitive) {
            self.allow_restricted_type = self.peek() == "yield";
            self.restricted_names = RestrictedNames::Unchecked;
            let ty = self.positioned_type(
                reference_annotations,
                TypeTarget::Reference { constructor: false },
                false,
            )?;
            let site = if matches!(ty, Type::Array(_)) && !ty.reifiable() {
                self.words[type_end].0
            } else {
                start
            };
            return Ok(Some(Expr::TypeQualifier(ty, site)));
        }
        if type_end != name_end
            && end == type_end
            && matches!(self.words.get(end..end + 2), Some([(_, "."), (_, "class")]))
        {
            // javac's `isUnboundMemberRef` takes `A<T>.` as a type, so `ident()` rejects `class`
            // and `illegal()` follows at the same token.
            self.pos = end + 1;
            let here = self.words[self.pos].0;
            self.set_error_end(here);
            self.report_syntax_error_at(
                self.previous_end(),
                here,
                DeclarationError::Expected(vec!["<identifier>".into()]),
            );
            self.report_syntax_error(here, DeclarationError::MissingExpression);
            return Ok(Some(Expr::erroneous(start)));
        }
        if type_end != name_end
            || !matches!(self.words.get(end..end + 2), Some([(_, "."), (_, "class")]))
        {
            return Ok(None);
        }
        let ty = if self.take("void") {
            Type::Void
        } else {
            self.allow_restricted_type = self.peek() == "yield";
            self.restricted_names = RestrictedNames::Unchecked;
            let ty = self.ty();
            self.restricted_names = RestrictedNames::Tree;
            ty?
        };
        let mut element = &ty;
        while let Type::Array(inner) = element {
            element = inner;
        }
        if matches!(element, Type::Variable(..)) {
            let dot = self.words[self.pos].0;
            if let Some(errors) = &mut self.annotation_literal_errors {
                errors.push(dot);
            } else {
                self.invalid_type_use(dot, DeclarationError::TypeVariableDereference);
                // javac gives the literal an erroneous type.
                self.pos += 2;
                return Ok(Some(Expr::erroneous(dot)));
            }
        }
        // Erase an implicitly parameterized enclosing type (`Inner.class` in a generic class).
        let ty = if ty.reifiable() { ty } else { ty.erased() };
        self.pos += 2;
        Ok(Some(Expr::ClassLiteral(
            ty,
            Some(self.words[self.pos - 2].0),
        )))
    }
    /// javac rejects the annotations in `@A int.class` and `String @A [].class` but reads the
    /// literal.
    fn annotated_class_literal(&mut self) -> Result<Option<Expr>> {
        let words = self.words;
        let word = |i: usize| words.get(i).map_or("", |w| w.1);
        let mut annotated = false;
        let mut skip_annotations = |i: &mut usize| {
            let end = self.after_annotations(*i);
            annotated |= end != *i;
            *i = end;
        };
        let mut i = self.pos;
        skip_annotations(&mut i);
        let base = i;
        let primitive = primitive_keyword(word(i));
        if !identifier(word(i)) && !primitive {
            return Ok(None);
        }
        i += 1;
        while word(i) == "." && identifier(word(i + 1)) {
            i += 2;
        }
        let mut dimensions = 0;
        loop {
            skip_annotations(&mut i);
            if word(i) == "[" && word(i + 1) == "]" {
                dimensions += 1;
                i += 2;
            } else {
                break;
            }
        }
        if !annotated || word(i) != "." || word(i + 1) != "class" {
            return Ok(None);
        }
        // javac accepts only `.class` as the final selector after type annotations.
        let error = if word(i + 2) == "." {
            (words[self.pos].0, DeclarationError::MissingExpression)
        } else {
            (words[i + 2].0, DeclarationError::AnnotatedClassLiteral)
        };
        self.declaration_errors.push(error);
        self.pos = base;
        let ty = if self.take("void") {
            Type::Void
        } else {
            let base = self.type_base()?;
            finish_type(base, vec![], dimensions, &self.type_variables)?
        };
        self.pos = i + 2;
        Ok(Some(Expr::ClassLiteral(
            ty,
            Some(self.words[self.pos - 2].0),
        )))
    }
    fn lexical_type_variable(&self, name: &str) -> Result<Option<&TypeVariable>> {
        let Some(variable) = self.type_variables.get(name) else {
            return Ok(None);
        };
        Ok(self
            .imports
            .lexical_type(name, self.lookup, Some(variable))?
            .is_none()
            .then_some(variable))
    }

    fn type_name(&mut self) -> Result<String> {
        let start = self.pos;
        let name = self.dotted_name()?;
        self.named_type(start, &name, &[], None)
    }
    fn dotted_name(&mut self) -> Result<String> {
        let end = self.end_of_name();
        let mut name = self.name()?;
        while self.pos < end {
            self.need(".")?;
            name.push('/');
            name.push_str(&self.name()?);
        }
        Ok(name)
    }
    fn qualified(&self, name: &str) -> Result<String> {
        self.imports
            .resolve(self.package.trim_end_matches('/'), name, self.lookup)
    }
    fn compilation_unit(&mut self, mut prelude: Option<ImportPrelude>) -> Result<Vec<Class>> {
        let mut result = vec![];
        let annotated_package = loop {
            match self.imports_or_prelude(prelude.take()) {
                Ok(package) => break package,
                Err(_) if self.recover_syntax_error() => {
                    self.skip_top_level(true);
                    if !matches!(self.peek(), "import" | ";") {
                        break None;
                    }
                }
                Err(error) => return Err(error),
            }
        };
        if let Some(start) = annotated_package {
            let after_imports = self.pos;
            self.warnings.deferred_type_uses.push(Deferral::new(
                0..self.words[start].0,
                self.words[after_imports].0,
                0,
            ));
            self.pos = 0;
            let annotations = self.annotations()?;
            if self.pos != start {
                return Err("invalid package declaration".into());
            }
            self.warnings.check_deprecated_annotation(
                &annotations,
                self.words[start + 1].0,
                "package",
            );
            self.pos = after_imports;
            result.push(Class::package_info(
                &self.package,
                annotations,
                self.imports.clone(),
            ));
        }
        let imports = self.imports.clone();
        while !self.peek().is_empty() {
            if self.take(";") {
                continue;
            }
            if self
                .error_end
                .is_some_and(|end| self.words[self.pos].0 <= end)
            {
                // javac's `parseCompilationUnit` skips ahead after an error.
                self.skip_top_level(false);
                if self.peek().is_empty() {
                    break;
                }
            }
            self.imports.clone_from(&imports);
            self.type_variables.clear();
            let Some(mut class) = self.top_level_type()? else {
                continue;
            };
            class.nested = self.generated.iter().map(|c| c.name.clone()).collect();
            result.append(&mut self.generated);
            result.push(class);
        }
        if self.unnamed_member
            && let Some(offset) = self.source.package_offset()
        {
            self.declaration_errors
                .push((offset, DeclarationError::UnnamedClassPackage));
        }
        imports
            .file
            .check_singles(&result, &mut self.checks.imports);
        sealed::infer_permits(&mut result)?;
        Ok(result)
    }

    /// javac 21's speculative `topLevelMethodOrFieldDeclaration`: `[<..>] [@A] (void | Type) name`
    /// followed by `(`, or by `=` or `;` for a field.
    fn top_level_member_start(&self) -> bool {
        let word = |i: usize| self.words.get(i).map_or("", |w| w.1);
        let mut i = self.pos;
        let generic = word(i) == "<";
        if generic {
            let Some(end) = self.type_arguments_end(i) else {
                return false;
            };
            i = end;
        }
        i = self.after_annotations(i);
        let void = word(i) == "void";
        if void || primitive_keyword(word(i)) {
            i += 1;
        } else if identifier(word(i)) {
            i = self.end_of_name_at(i);
        } else {
            return false;
        }
        if !void {
            i = self.type_expression_end(i).1;
        }
        identifier(word(i))
            && (word(i + 1) == "(" || !void && !generic && matches!(word(i + 1), "=" | ";"))
    }

    fn skip_top_level(&mut self, before_types: bool) {
        loop {
            match self.peek() {
                ";" => {
                    self.pos += 1;
                    return;
                }
                "" | "@" | "class" | "enum" | "interface" | "public" | "final" | "abstract" => {
                    return;
                }
                // The closing brace of an unnamed class.
                "}" if self.pos + 2 == self.words.len()
                    && !self.source.unnamed_sites.is_empty() =>
                {
                    return;
                }
                "import" if before_types => return,
                _ => self.pos += 1,
            }
        }
    }
    fn unexpected_top_level(&self) -> DeclarationError {
        if self.release >= 25 && self.source.package_offset().is_none() {
            DeclarationError::ExpectedTypeOrMember
        } else {
            DeclarationError::ExpectedTopLevel(self.release)
        }
    }
    fn strictfp_warning(&mut self, offset: usize) {
        if self.release < 17 {
            return;
        }
        self.warnings.events.push(crate::lint::Warning {
            offset,
            kind: crate::lint::WarningKind::Strictfp,
        });
    }

    fn deprecated(
        &mut self,
        start: usize,
        annotations: &[Annotation],
        offset: usize,
        end: usize,
    ) -> bool {
        if annotations.iter().any(Annotation::is_deprecated) {
            self.warnings
                .deprecated_scope(start..self.words[self.pos].0);
            return true;
        }
        if self.source.deprecated_docs.binary_search(&start).is_err() {
            return false;
        }
        self.warnings
            .deprecated_scope(start..self.words[self.pos].0);
        self.warnings.events.push(crate::lint::Warning {
            offset,
            kind: crate::lint::WarningKind::MissingDeprecatedAnnotation(end),
        });
        true
    }

    fn top_level_type(&mut self) -> Result<Option<Class>> {
        let first = self.pos;
        let start = self.words[self.pos].0;
        let mut annotations = annotations::ModifierAnnotations::default();
        let mut flags = 0;
        let mut sealing = Sealing::Open;
        loop {
            self.declaration_annotations(&mut annotations)?;
            if self.sealing_modifier(&mut sealing)? {
                continue;
            }
            let flag = match self.peek() {
                "abstract" => ABSTRACT,
                "strictfp" => STRICTFP,
                "public" => PUBLIC,
                "final" => FINAL,
                "private" => PRIVATE,
                "protected" => PROTECTED,
                "static" => STATIC,
                "synchronized" => SYNCHRONIZED,
                "volatile" => VOLATILE,
                "transient" => TRANSIENT,
                "native" => NATIVE,
                _ => break,
            };
            if flags & flag != 0 {
                self.declaration_errors
                    .push((self.words[self.pos].0, DeclarationError::RepeatedModifier));
            }
            self.pos += 1;
            flags |= flag;
        }
        let word = self.peek();
        if self.release == 21
            && self.source.compiler_release < 25
            && self.source.unnamed_sites.is_empty()
            && !matches!(word, "class" | "interface" | "enum")
            && !(word == "record" && identifier_token(self.words[self.pos + 1].1))
            && self.top_level_member_start()
        {
            // javac 21 parses the member into an unnamed class. Without one from the start, an
            // earlier syntax error has ended the class early, so the member is only checked.
            if !self.source.preview && !self.unnamed_member {
                self.declaration_errors.push((
                    self.words[self.pos].0,
                    DeclarationError::UnnamedClassPreview,
                ));
            }
            self.unnamed_member = true;
            self.pos = first;
            let mut member = Class::descriptor(
                "<unnamed>".into(),
                Some("java/lang/Object".into()),
                FINAL,
                vec![],
                self.imports.clone(),
            );
            member.local = None;
            self.single_member = true;
            self.class_members(member, "<unnamed>")?;
            return Ok(None);
        }
        if !matches!(word, "class" | "interface" | "enum" | "@")
            && !(word == "record" && identifier_token(self.words[self.pos + 1].1))
        {
            let offset = self.words[self.pos].0;
            if identifier_token(word) {
                self.pos += 1;
            }
            if self.peek().is_empty() {
                return Err(self.syntax_failure(offset, DeclarationError::PrematureEof));
            }
            self.report_syntax_error(offset, self.unexpected_top_level());
            self.skip_top_level(false);
            return Ok(None);
        }
        // javac's `checkFlags` reports every modifier the declaration kind rejects at once.
        let kind_flags = match word {
            "enum" => ABSTRACT | FINAL,
            "record" => ABSTRACT,
            _ => 0,
        };
        let illegal = flags & (!(ABSTRACT | STRICTFP | PUBLIC | FINAL) | kind_flags);
        if illegal != 0 {
            let names: Vec<_> = [
                (PRIVATE, "private"),
                (PROTECTED, "protected"),
                (STATIC, "static"),
                (FINAL, "final"),
                (SYNCHRONIZED, "synchronized"),
                (VOLATILE, "volatile"),
                (TRANSIENT, "transient"),
                (NATIVE, "native"),
                (ABSTRACT, "abstract"),
            ]
            .into_iter()
            .filter(|(flag, _)| illegal & flag != 0)
            .map(|(_, name)| name)
            .collect();
            // javac's class tree starts at `interface` in `@interface`.
            let at = self.pos + usize::from(self.peek() == "@");
            self.declaration_errors.push((
                self.words[at].0,
                DeclarationError::IllegalModifier(names.join(",")),
            ));
            flags &= !illegal;
        }
        self.type_declaration(start, None, flags, annotations, sealing)
            .map(Some)
    }

    fn type_declaration(
        &mut self,
        start: usize,
        owner: Option<&str>,
        flags: u16,
        annotations: annotations::ModifierAnnotations,
        sealing: Sealing,
    ) -> Result<Class> {
        let offset = self.words[self.pos + usize::from(self.annotation_declaration())].0;
        let mut class = self.type_header(owner, None, flags, annotations)?;
        self.permits_clause(&mut class, sealing)?;
        if owner.is_none() && class.name.contains('/') {
            let kind = if class.flags & (ANNOTATION | INTERFACE) == INTERFACE {
                "interface"
            } else if class.flags & (ANNOTATION | ENUM) == ENUM {
                "enum"
            } else if class.flags & ANNOTATION == 0 && class.components.is_some() {
                "record"
            } else {
                "class"
            };
            self.class_clash_issue(offset, class.name.clone(), kind);
        }
        self.defer_header_uses(start, offset, &class);
        let simple = class
            .member_name
            .as_deref()
            .unwrap_or_else(|| class.name.rsplit('/').next().unwrap())
            .to_owned();
        let docs = if class.implicitly_declared() {
            None
        } else {
            self.save_doc_comments(Some(start), self.words[self.pos].0)
        };
        let mut class = self.members(class, &simple)?;
        self.attach_doc_comments(docs, class.hierarchy_sites.as_ref().unwrap().declaration);
        class.hierarchy_sites.as_mut().unwrap().start = start;
        if class.enclosing.is_none() {
            self.warnings
                .top_levels
                .push((class.name.clone(), start..self.words[self.pos].0));
        }
        class.deprecated = self.deprecated(
            start,
            &class.annotations,
            offset,
            self.words[self.pos - 1].0,
        );
        Ok(class)
    }

    /// Follow javac's order: raw supertype names immediately, then annotation names, supertype
    /// arguments, bounds and finally annotation arguments.
    fn defer_header_uses(&mut self, start: usize, keyword: usize, class: &Class) {
        let index = |offset: usize| self.words.partition_point(|w| w.0 < offset);
        let body = self.pos;
        let formals = class
            .hierarchy_sites
            .as_ref()
            .map_or(0..0, |s| s.formals.clone());
        let span = |i: usize| self.words[i].0..self.words[i].0 + self.words[i].1.len();
        let mut deferrals = vec![];
        let mut depth = 0usize;
        let mut i = index(formals.end.max(keyword));
        while i < body {
            match self.words[i].1 {
                "<" => depth += 1,
                word if word.bytes().all(|b| b == b'>') => depth = depth.saturating_sub(word.len()),
                "extends" | "implements" | "permits" => {}
                word if depth == 0 && identifier(word) => {
                    deferrals.push(Deferral::new(span(i), start, 0))
                }
                _ => {}
            }
            i += 1;
        }
        for annotation in class.annotations.iter().filter_map(|a| a.offset) {
            let mut i = index(annotation) + 1;
            while identifier(self.words[i].1) || self.words[i].1 == "." {
                i += 1;
            }
            if self.words[i].1 != "(" {
                continue;
            }
            let open = i;
            let mut depth = 0usize;
            while i < body {
                match self.words[i].1 {
                    "(" => depth += 1,
                    ")" => depth -= 1,
                    _ => {}
                }
                if depth == 0 {
                    break;
                }
                i += 1;
            }
            deferrals.push(Deferral::new(
                self.words[open].0..self.words[i].0 + 1,
                start,
                4,
            ));
        }
        let anchor_body = self.words[body].0;
        deferrals.extend([
            Deferral::new(start..keyword, start, 1),
            Deferral::new(formals.clone(), start, 3),
            Deferral::new(formals.end.max(keyword)..anchor_body, start, 2),
        ]);
        self.warnings.deferred_type_uses.extend(deferrals);
    }

    fn in_supertype(&self) -> bool {
        self.header_context
            .as_ref()
            .is_some_and(|(_, p)| *p != HeaderPart::Bounds)
    }

    fn type_header(
        &mut self,
        owner: Option<&str>,
        binary: Option<String>,
        mut flags: u16,
        modifiers: annotations::ModifierAnnotations,
    ) -> Result<Class> {
        // The header enters the class in javac's ordering. `members` completes it.
        let deferred = modifiers.deferred;
        let mut annotations = modifiers.parsed;
        self.enter_class_order();
        let mut definition = if self.annotation_declaration() {
            self.pos += 1;
            flags |= ANNOTATION;
            Some(Definition::from_annotations(&annotations)?)
        } else {
            None
        };
        let mut sites = HierarchySites {
            implicit_class: self.release >= 25
                && owner.is_none()
                && !self.source.unnamed_sites.is_empty(),
            strict_context: self.strict_context || (self.release < 17 && flags & STRICTFP != 0),
            declaration: self.words[self.pos].0,
            start: self.words[self.pos].0,
            ..Default::default()
        };
        self.supertype_anchor = sites.declaration;
        if flags & STRICTFP != 0 {
            self.strictfp_warning(self.words[self.pos].0);
            flags &= !STRICTFP;
        }
        let is_interface = self.take("interface");
        let is_enum = !is_interface && self.take("enum");
        let is_record = !is_interface && !is_enum && self.take("record");
        if is_record {
            self.require_feature("records", self.pos - 1, 16);
            if flags & ABSTRACT != 0 {
                self.declaration_errors.push((
                    self.words[self.pos - 1].0,
                    DeclarationError::IllegalModifier("abstract".into()),
                ));
                flags &= !ABSTRACT;
            }
            flags |= FINAL;
        } else if is_enum {
            let invalid = flags & !(PUBLIC | PRIVATE | PROTECTED | STATIC);
            if invalid & !(ABSTRACT | FINAL) != 0 {
                return Err("invalid enum modifiers".into());
            }
            if invalid != 0 {
                let modifier = if invalid & ABSTRACT != 0 {
                    "abstract"
                } else {
                    "final"
                };
                self.declaration_errors.push((
                    self.words[self.pos - 1].0,
                    DeclarationError::IllegalModifier(modifier.into()),
                ));
                flags &= !invalid;
            }
            flags |= ENUM | FINAL;
        } else if is_interface {
            if flags & FINAL != 0 {
                self.declaration_errors.push((
                    self.words[self.pos - 1].0,
                    DeclarationError::ConflictingModifiers("interface", "final"),
                ));
                flags &= !FINAL;
            }
            flags |= INTERFACE | ABSTRACT;
        } else {
            self.need("class")?;
            if flags & (ABSTRACT | FINAL) == ABSTRACT | FINAL {
                self.declaration_errors.push((
                    self.words[self.pos - 1].0,
                    DeclarationError::ConflictingModifiers("abstract", "final"),
                ));
            }
        }
        let simple = if owner.is_none()
            && self.source.compiler_release >= 25
            && !self.source.unnamed_sites.is_empty()
        {
            let (offset, name) = self.words[self.pos];
            self.pos += 1;
            if !identifier(name) || name == "_" || !name.chars().skip(1).all(identifiers::part) {
                self.declaration_errors
                    .push((offset, DeclarationError::BadFileName(name.into())));
            }
            name.into()
        } else {
            self.declared_type_name()?
        };
        let name = binary.unwrap_or_else(|| match owner {
            Some(owner) => format!("{owner}${simple}"),
            None => format!("{}{simple}", self.package),
        });
        if let Some(definition) = &mut definition
            && self.peek() == "<"
        {
            definition.type_parameters = Some(self.words[self.pos + 1].0);
        }
        if flags & ENUM != 0 && self.peek() == "<" {
            // Like javac, report `<` for `<>` or the first type parameter otherwise.
            let (offset, first) = (self.words[self.pos].0, self.words[self.pos + 1]);
            let offset = if first.1 == ">" { offset } else { first.0 };
            let mut depth = 0usize;
            loop {
                match self.peek() {
                    "<" => depth += 1,
                    "" | "{" => return Err(self.expected(&[">"])),
                    token if token.bytes().all(|b| b == b'>') => {
                        depth = depth.saturating_sub(token.len())
                    }
                    _ => {}
                }
                self.pos += 1;
                if depth == 0 {
                    break;
                }
            }
            self.declaration_errors
                .push((offset, DeclarationError::EnumGeneric));
        }
        let header_start = self.header_errors.len();
        let missing_start = self.checks.enter_issues.len();
        // javac looks up the class's own annotations after supertypes and before bounds.
        let modifiers = annotations.iter().filter_map(|a| a.offset).min();
        let mut annotation_start = missing_start;
        while let Some(first) = modifiers
            && annotation_start > 0
            && (first..sites.declaration)
                .contains(&self.checks.enter_issues[annotation_start - 1].offset)
        {
            annotation_start -= 1;
            let class = self.class_order.last().copied().unwrap_or(0);
            self.checks.enter_issues[annotation_start].enter_header(class);
        }
        if let Some(first) = modifiers {
            let class = self.class_order.last().copied().unwrap_or(0);
            for site in self.checks.annotations.iter_mut().rev() {
                if site.offset < first {
                    break;
                }
                if site.offset < sites.declaration {
                    site.class = class;
                }
            }
        }
        let formals_start = self.words[self.pos].0;
        if self.peek() == "<" {
            self.header_context = Some((name.clone(), HeaderPart::Bounds));
        }
        let class_formals = self.type_parameters(&name, false, &mut annotations)?;
        self.header_context = None;
        let bounds_end = self.checks.enter_issues.len();
        self.resolve_modifier_annotations(&deferred, &mut annotations)?;
        let issues = &mut self.checks.enter_issues;
        for issue in &mut issues[bounds_end..] {
            issue.enter_header(*self.class_order.last().unwrap());
        }
        let deferred_count = issues.len() - bounds_end;
        issues[missing_start..].rotate_right(deferred_count);
        let missing_start = missing_start + deferred_count;
        sites.formals = formals_start..self.words[self.pos].0;
        let bound_errors = self.header_errors.len() - header_start;
        sites.parameterized =
            !class_formals.is_empty() || (flags & STATIC == 0 && self.parameterized_context);
        let components = if is_record {
            self.imports.lexical_owners.push(name.clone());
            let component_start = self.checks.enter_issues.len();
            let start = self.words[self.pos].0;
            let components = self.record_components(&name)?;
            if let Some(reads) = &mut self.checks.header_reads {
                reads
                    .components
                    .entry(name.clone())
                    .or_default()
                    .push(start..self.words[self.pos].0);
            }
            for issue in &mut self.checks.enter_issues[component_start..] {
                issue.record_owner(&name);
            }
            self.imports.lexical_owners.pop();
            Some(components)
        } else {
            None
        };
        let supertypes_start = self.checks.enter_issues.len();
        let supertype_words = self.pos;
        let parent_type = if is_record {
            Type::Object("java/lang/Record".into())
        } else if is_enum {
            Type::Parameterized("java/lang/Enum".into(), vec![Type::Object(name.clone())])
        } else if !is_interface && self.take("extends") {
            if let Some((ty, site)) = self.supertype(&name, &mut annotations, u16::MAX)? {
                sites.parent = Some(site);
                ty
            } else {
                sites.invalid_parent = true;
                Type::Object("java/lang/Object".into())
            }
        } else {
            Type::Object("java/lang/Object".into())
        };
        let class_name = |t: &Type| match t {
            Type::Object(_) | Type::Parameterized(..) | Type::Member(..) => {
                Ok(t.class_name().unwrap().into_owned())
            }
            _ => Err("expected a class or interface type".to_owned()),
        };
        let parent = class_name(&parent_type)?;
        let mut signature = class_formals + &parent_type.signature();
        let mut generic = signature != parent_type.descriptor();
        let mut interfaces = vec![];
        if let Some(definition) = &mut definition {
            if self.take("extends") {
                let extended = self.supertype(&name, &mut annotations, 0)?;
                definition.supertype = extended
                    .as_ref()
                    .map(|(_, site)| site.application.unwrap_or(site.offset));
                definition.extended =
                    extended.and_then(|(ty, _)| ty.declared_name().map(Into::into));
                while self.take(",") {
                    self.supertype(&name, &mut annotations, 0)?;
                }
            }
            interfaces.push("java/lang/annotation/Annotation".into());
        } else if self.take(if is_interface {
            "extends"
        } else {
            "implements"
        }) {
            loop {
                let index = u16::try_from(interfaces.len()).map_err(|_| "too many interfaces")?;
                let Some((ty, site)) = self.supertype(&name, &mut annotations, index)? else {
                    if let Some(ty) = self.wildcard_supertype.take() {
                        sites.wildcard_interfaces.push((interfaces.len(), ty));
                    }
                    if !self.take(",") {
                        break;
                    }
                    continue;
                };
                let name = class_name(&ty)?;
                if interfaces.contains(&name) {
                    let offset = site.application.unwrap_or(site.offset);
                    if self.block_depth > 0 {
                        sites.repeated_interfaces.push(offset);
                    } else {
                        self.header_errors
                            .push((offset, DeclarationError::RepeatedInterface));
                    }
                }
                sites.interfaces.push(site);
                generic |= ty.signature() != ty.descriptor();
                signature.push_str(&ty.signature());
                interfaces.push(name);
                if !self.take(",") {
                    break;
                }
            }
        }
        sites.unresolved_supertype = self.checks.enter_issues[supertypes_start..]
            .iter()
            .any(|i| i.erroneous_type());
        self.header_errors[header_start..].rotate_left(bound_errors);
        // javac's HierarchyPhase resolves supertypes without their type arguments, then the
        // class's annotations, then HeaderPhase the type arguments and the bounds.
        let mut arguments = vec![];
        let mut depth = 0usize;
        for &(offset, word) in &self.words[supertype_words..self.pos] {
            match word {
                "<" => {
                    if depth == 0 {
                        arguments.push(offset..offset);
                    }
                    depth += 1;
                }
                ">" | ">>" | ">>>" => {
                    depth = depth.saturating_sub(word.len());
                    if depth == 0
                        && let Some(range) = arguments.last_mut()
                    {
                        range.end = offset;
                    }
                }
                _ => {}
            }
        }
        let issues = &mut self.checks.enter_issues;
        let supertypes: Vec<_> = issues.drain(supertypes_start..).collect();
        let (in_arguments, bases): (Vec<_>, Vec<_>) = supertypes
            .into_iter()
            .partition(|issue| arguments.iter().any(|r| r.contains(&issue.offset)));
        let annotations_end = missing_start;
        let after: Vec<_> = issues.drain(annotations_end..).collect();
        issues.extend(in_arguments);
        issues.extend(after);
        let tail: Vec<_> = issues.drain(annotation_start..).collect();
        issues.extend(bases);
        issues.extend(tail);
        self.imports.lexical_owners.push(name.clone());
        Ok(Class {
            binary_throws_parameters: vec![],
            source: None,
            outer_this: Default::default(),
            auxiliary: None,
            deprecated: false,
            hierarchy_sites: Some(Box::new(sites)),
            initializer_blocks: vec![],
            protected_calls: Default::default(),
            local: None,
            copied_captures: Default::default(),
            sealing: Sealing::Open,
            anonymous: None,
            components,
            member_name: owner.map(|_| simple.clone()),
            enclosing: owner.map(str::to_owned),
            nested: vec![],
            annotations,
            signature: generic.then_some(signature),
            definition: definition.map(Box::new),
            parent: Some(parent),
            interfaces,
            name,
            flags,
            imports: self.imports.clone(),
            fields: vec![],
            methods: vec![],
        })
    }

    fn anonymous_class(
        &mut self,
        ty: Option<Type>,
        diamond: bool,
        enum_constant: bool,
        class_offset: usize,
        first_argument: Option<usize>,
        mut annotations: Vec<Annotation>,
    ) -> Result<String> {
        let host = self
            .imports
            .lexical_owners
            .last()
            .ok_or("missing enclosing class")?
            .clone();
        let ordinal = self
            .generated
            .iter()
            .filter(|c| c.enclosing.as_ref() == Some(&host) && c.anonymous.is_some())
            .count()
            + 1;
        let nested = format!("{host}${ordinal}");
        let qualified = ty.is_none();
        let ty = ty
            .or_else(|| self.qualified_parents?.get(&nested)?.clone())
            .unwrap_or_else(|| Type::Object("java/lang/Object".into()));
        let name = ty
            .class_name()
            .ok_or("expected anonymous superclass")?
            .into_owned();
        let interface =
            !enum_constant && (self.lookup.flags)(&name)?.is_some_and(|f| f & INTERFACE != 0);
        let leaf = vec![
            [1, 0];
            if enum_constant {
                0
            } else {
                self.inner_type_depth(&name)?
            }
        ];
        let depth = 1 + self.inner_depths.last().copied().unwrap_or(0);
        let new_annotations = annotations
            .iter()
            .filter(|a| {
                a.type_use.as_ref().is_some_and(|t| {
                    if qualified {
                        t.path.is_empty()
                    } else {
                        t.path == leaf
                    }
                })
            })
            .map(|a| {
                let mut a = a.clone();
                a.type_use = Some(TypeUse {
                    target: TypeTarget::New,
                    path: vec![[1, 0]; depth],
                });
                a
            })
            .collect();
        for annotation in &mut annotations {
            if let Some(type_use) = &mut annotation.type_use {
                if qualified {
                    type_use.path.splice(0..0, leaf.iter().copied());
                }
                type_use.target = TypeTarget::Supertype(if interface { 0 } else { u16::MAX });
            }
        }
        let (generic_parent, diamond_outer) = match ty {
            Type::Member(outer, _) if diamond && !qualified => (Default::default(), Some(outer)),
            Type::Parameterized(..) | Type::Member(..) => (ty.into(), None),
            _ => Default::default(),
        };
        // javac validates supertype annotations when entering the anonymous class.
        let body = self.words[self.pos].0;
        let header: HashSet<_> = annotations.iter().filter_map(|a| a.offset).collect();
        for site in &mut self.checks.annotations {
            if site.type_position && site.validated.is_none() && header.contains(&site.offset) {
                site.validated = Some(body);
            }
        }
        let enclosing_member = self.enclosing_member();
        let enclosing_method = self.enclosing_method.take();
        let initializer_lambda = self.initializer_lambda.take();
        let variables = self.type_variables.clone();
        let imports = self.imports.clone();
        self.imports.lexical_owners.push(nested.clone());
        let site = SupertypeSite {
            offset: class_offset,
            ..Default::default()
        };
        let mut sites = HierarchySites {
            strict_context: self.strict_context,
            parameterized: self.parameterized_context,
            // javac positions a constant body at the constant name.
            start: class_offset,
            declaration: if enum_constant {
                class_offset
            } else {
                self.words[self.pos].0
            },
            ..Default::default()
        };
        if interface {
            sites.interfaces.push(site);
        } else if !enum_constant {
            sites.parent = Some(site);
        }
        let class = Class {
            binary_throws_parameters: vec![],
            source: None,
            outer_this: Default::default(),
            auxiliary: None,
            deprecated: false,
            hierarchy_sites: Some(Box::new(sites)),
            initializer_blocks: vec![],
            protected_calls: Default::default(),
            local: None,
            copied_captures: Default::default(),
            sealing: Sealing::Open,
            anonymous: Some(Box::new(Anonymous {
                first_argument,
                qualified,
                diamond,
                generic_parent,
                probed_parent: Default::default(),
                diamond_outer,
                enclosing_method: if enum_constant {
                    None
                } else {
                    enclosing_member
                },
                new_annotations,
                ..Default::default()
            })),
            components: None,
            member_name: None,
            enclosing: Some(host.clone()),
            nested: vec![],
            name: nested.clone(),
            parent: Some(if interface {
                "java/lang/Object".into()
            } else {
                name.clone()
            }),
            interfaces: if interface { vec![name] } else { vec![] },
            signature: None,
            flags: if enum_constant { ENUM | FINAL } else { 0 },
            imports: self.imports.clone(),
            annotations,
            definition: None,
            fields: vec![],
            methods: vec![],
        };
        self.enter_class_order();
        self.discard_doc_comments();
        let class = self.members(class, "<anonymous>")?;
        self.imports = imports;
        self.type_variables = variables;
        self.generated.push(class);
        self.enclosing_method = enclosing_method;
        self.initializer_lambda = initializer_lambda;
        Ok(nested)
    }

    /// Type annotations validated during Attr. Check local and anonymous class signatures on class
    /// entry, and bodies after class attribution.
    fn validate_type_annotations(
        &mut self,
        first: usize,
        class_depth: usize,
        start: usize,
        end: usize,
    ) {
        for site in &mut self.checks.annotations[first..] {
            let at = if site.depth > class_depth { end } else { start };
            if site.depth > 0 && site.type_position && site.validated.is_none() {
                site.validated = Some(at);
            }
            if site.depth > 0 && site.body_scoping.is_none() {
                site.body_scoping = Some(at);
            }
        }
    }

    /// Enclosing bodies and field initializers. javac attributes their contents in Attr.
    pub(super) fn attribution_depth(&self) -> usize {
        self.block_depth + self.initializer_depth
    }

    fn enter_class_order(&mut self) {
        self.class_order.push(self.classes_entered);
        self.classes_entered += 1;
    }

    fn members(&mut self, class: Class, simple: &str) -> Result<Class> {
        if let Some(&index) = self.class_order.last() {
            self.checks
                .class_bodies
                .push((index, class.name.clone(), self.words[self.pos].0));
        }
        let outer = (
            self.class_lambdas,
            self.in_local_class,
            self.local_signatures,
        );
        self.class_lambdas = self.lambda_names.len();
        self.in_local_class |= class.local.is_some() || class.anonymous.is_some();
        if class.local.is_some() || class.anonymous.is_some() {
            self.local_signatures = Some((self.attribution_depth(), self.words[self.pos].0));
        }
        let class = self.with_annotation_anchor(None, |p| p.class_members(class, simple));
        (
            self.class_lambdas,
            self.in_local_class,
            self.local_signatures,
        ) = outer;
        class
    }

    fn class_members(&mut self, mut class: Class, simple: &str) -> Result<Class> {
        let first_use = self.checks.annotations.len();
        let class_depth = self.attribution_depth();
        let legacy_inner =
            self.release < 16 && class.enclosing.is_some() && class.flags & STATIC == 0;
        let class_start = class
            .hierarchy_sites
            .as_ref()
            .map_or(self.words[self.pos].0, |sites| sites.declaration);
        if class.local.is_some() || class.anonymous.is_some() {
            let members = Source::scan_types(
                &self.words[self.pos + 1..],
                self.release,
                Some((class.name.clone(), class.flags & INTERFACE != 0)),
                |_| {},
            );
            (self.index_local)(&class, members)?;
        }
        let declared = class.declaration_type_in(self.generic_owners.last(), &self.type_variables);
        let inner = if class.local.is_some() || class.anonymous.is_some() {
            class.flags & (ENUM | INTERFACE) == 0
                && class.components.is_none()
                && self.static_boundary < self.generic_owners.len()
        } else {
            class.enclosing.is_some() && class.flags & STATIC == 0
        };
        let depth = if inner {
            1 + self.inner_depths.last().copied().unwrap_or(0)
        } else {
            0
        };
        self.inner_depths.push(depth);
        if let Some(sites) = &mut class.hierarchy_sites {
            sites.inner_depth = depth;
            sites.static_boundary = self.static_boundary;
        }
        let enclosing_boundary = self.static_boundary;
        self.generic_owners.push(declared);
        let parameterized = class
            .hierarchy_sites
            .as_ref()
            .is_some_and(|s| s.parameterized);
        let class_strict = class
            .hierarchy_sites
            .as_ref()
            .is_some_and(|s| s.strict_context);
        let enclosing_strict = std::mem::replace(&mut self.strict_context, class_strict);
        let enclosing_context = std::mem::replace(&mut self.parameterized_context, parameterized);
        let enclosing_assertion = std::mem::take(&mut self.has_assertion);
        let is_interface = class.flags & INTERFACE != 0;
        let is_enum = class.is_enum_declaration();
        let class_variables = self.type_variables.clone();
        let mut fields = HashSet::default();
        let mut static_init = vec![];
        let single = std::mem::take(&mut self.single_member);
        let mut parsed_member = false;
        // javac's `classInterfaceOrRecordBody` skips to the body after a header error and leaves
        // the class empty without one.
        let mut no_body = false;
        if self.peek().is_empty() {
            return Err(self.expected(&["{"]));
        }
        if single {
        } else if is_enum {
            // javac's `enumBody` goes on with the members after a missing `{`.
            self.accept("{");
        } else if !self.accept("{")
            || self
                .error_end
                .is_some_and(|end| self.words[self.pos].0 <= end)
        {
            self.skip_to(RecoveryTarget::MethodBody);
            no_body = !self.take("{");
        }
        let mut enum_body = enums::Body::default();
        if is_enum && self.take(",") && !matches!(self.peek(), ";" | "}") {
            let error = self.expected(&["}", ";"]);
            if !self.recover_syntax_error() {
                return Err(error);
            }
            enum_body.bad_separator = true;
        }
        let mut compact_member_docs = None;
        let mut body_scope: Option<Rc<BodyScope>> = None;
        'members: loop {
            if let Some(docs) = compact_member_docs.take() {
                self.pending_docs = docs;
                self.discard_doc_comments();
            }
            if single {
                if parsed_member {
                    break;
                }
                parsed_member = true;
            }
            if self.peek() == "}"
                && self.pos + 2 != self.words.len()
                && class.enclosing.is_none()
                && class.local.is_none()
                && class.anonymous.is_none()
                && !self.source.unnamed_sites.is_empty()
            {
                // A `}` that closes nothing in a file with an unnamed class, reported with the
                // other invalid top-level items.
                self.pos += 1;
                continue;
            }
            if no_body || self.take("}") {
                break;
            }
            if self.peek().is_empty() {
                // Like javac's `accept(RBRACE)`, at the previous token's end.
                return Err(self.expected(&["}"]));
            }
            if is_enum && self.enum_item(&mut enum_body, &mut class, simple, &mut fields)? {
                continue;
            }
            if self.take(";") {
                continue;
            }
            if self.source.compiler_release >= 24
                && matches!(
                    self.peek(),
                    "switch"
                        | "if"
                        | "while"
                        | "do"
                        | "for"
                        | "try"
                        | "return"
                        | "throw"
                        | "break"
                        | "continue"
                        | "assert"
                )
            {
                self.report_syntax_error(
                    self.words[self.pos].0,
                    DeclarationError::StatementNotExpected,
                );
                let start = self.words[self.pos].0;
                let first = self.checks.enter_issues.len();
                let statement = self.statement()?;
                for issue in &mut self.checks.enter_issues[first..] {
                    issue.phase = missing::Phase::Body;
                }
                class.initializer_blocks.push(InitializerBlock {
                    before_field: class.fields.len(),
                    offset: start,
                    end: self.words[self.pos - 1].0,
                    body: vec![statement],
                });
                continue;
            }
            if self.peek() == "import"
                && class.enclosing.is_none()
                && !self.source.unnamed_sites.is_empty()
            {
                self.report_syntax_error(self.words[self.pos].0, self.unexpected_top_level());
                self.skip_top_level(false);
                continue;
            }
            self.type_variables.clone_from(&class_variables);
            let declaration_start = self.words[self.pos].0;
            let mut annotations = annotations::ModifierAnnotations::default();
            let mut flags = 0;
            let mut default_method = false;
            let mut sealing = Sealing::Open;
            loop {
                self.declaration_annotations(&mut annotations)?;
                if self.peek() == ILLEGAL_TOKEN {
                    // javac's `modifiersOpt` takes an error token and the token after it.
                    self.pos = (self.pos + 2).min(self.words.len() - 1);
                    continue;
                }
                if self.sealing_modifier(&mut sealing)? {
                    continue;
                }
                if self.take("default") {
                    if !is_interface {
                        return Err("invalid default modifier".into());
                    }
                    if default_method {
                        self.declaration_errors.push((
                            self.words[self.pos - 1].0,
                            DeclarationError::RepeatedModifier,
                        ));
                    }
                    default_method = true;
                    continue;
                }
                let flag = match self.peek() {
                    "public" => PUBLIC,
                    "private" => PRIVATE,
                    "protected" => PROTECTED,
                    "abstract" => ABSTRACT,
                    "static" => STATIC,
                    "synchronized" => SYNCHRONIZED,
                    "native" => NATIVE,
                    "strictfp" => STRICTFP,
                    "transient" => TRANSIENT,
                    "volatile" => VOLATILE,
                    "final" => FINAL,
                    _ => break,
                };
                if flags & flag != 0 {
                    self.declaration_errors
                        .push((self.words[self.pos].0, DeclarationError::RepeatedModifier));
                }
                flags |= flag;
                self.pos += 1;
            }
            // javac reports uses in declaration annotations after the signature
            // (`deferredLintHandler`).
            let modifiers = declaration_start..self.words[self.pos].0;
            let interface_field = is_interface
                && !class_variables.is_empty()
                && self.skip_type(self.pos).is_some_and(|name| {
                    self.words
                        .get(name + 1)
                        .is_some_and(|&(_, token)| matches!(token, "=" | "," | "[" | "@" | ";"))
                });
            if interface_field {
                flags |= STATIC;
            }
            self.static_boundary = if flags & STATIC != 0 {
                self.generic_owners.len()
            } else {
                enclosing_boundary
            };
            self.parameterized_context = parameterized && flags & STATIC == 0;
            if self.peek() == "{"
                && matches!(flags, 0 | STATIC)
                && !is_interface
                && annotations.parsed.is_empty()
                && annotations.deferred.is_empty()
                && matches!(sealing, Sealing::Open)
            {
                let missing_start = self.checks.enter_issues.len();
                if flags == STATIC {
                    if legacy_inner {
                        self.checks.inner_statics.push((
                            class.name.clone(),
                            declaration_start,
                            InnerStatic::Member,
                        ));
                    }
                    let body = self.initializer_block(true)?;
                    let end = self.words[self.pos - 1].0;
                    static_init.push(Stmt::StaticBlock(declaration_start, end, body).into());
                } else if class.components.is_some() {
                    self.report_syntax_error(
                        self.words[self.pos].0,
                        DeclarationError::RecordInstanceInitializer,
                    );
                    self.initializer_block(false)?;
                } else {
                    let body = self.initializer_block(false)?;
                    class.initializer_blocks.push(InitializerBlock {
                        before_field: class.fields.len(),
                        offset: declaration_start,
                        end: self.words[self.pos - 1].0,
                        body,
                    });
                }
                for issue in &mut self.checks.enter_issues[missing_start..] {
                    issue.phase = missing::Phase::Body;
                }
                continue;
            }
            if self.annotation_declaration()
                || matches!(self.peek(), "class" | "interface" | "enum")
                || self.record_declaration_start()
            {
                let annotation = self.annotation_declaration();
                let (offset, keyword) = self.words[self.pos + usize::from(annotation)];
                if legacy_inner || annotation && class.enclosing.is_some() {
                    let kind = match self.peek() {
                        "enum" => Some(InnerStatic::Enum),
                        "record" => None,
                        _ if annotation => Some(InnerStatic::Annotation {
                            explicit_static: flags & STATIC != 0,
                        }),
                        _ if flags & STATIC != 0 => Some(InnerStatic::ExplicitType),
                        "interface" | "@" if legacy_inner => Some(InnerStatic::Member),
                        _ => None,
                    };
                    if let Some(kind) = kind {
                        self.checks
                            .inner_statics
                            .push((class.name.clone(), offset, kind));
                    }
                }
                if is_interface {
                    flags |= PUBLIC | STATIC;
                }
                if let Some(error) = modifiers::member_type(&mut flags, keyword, default_method)
                    && !(annotation && self.in_local_class)
                {
                    let owner = self.in_local_class.then(|| class.name.clone());
                    self.checks.member_type_errors.push((offset, error, owner));
                }
                if self.peek() != "class" {
                    flags |= STATIC;
                }
                let imports = self.imports.clone();
                if flags & STATIC != 0 {
                    self.static_boundary = self.generic_owners.len();
                    self.type_variables.clear();
                }
                let member = self.type_declaration(
                    declaration_start,
                    Some(&class.name),
                    flags,
                    annotations,
                    sealing,
                )?;
                self.generated.push(member);
                self.imports = imports;
                continue;
            }
            if !matches!(sealing, Sealing::Open) {
                return Err("sealed modifier requires a class or interface".into());
            }
            if flags & STATIC != 0 && !interface_field {
                self.type_variables.clear();
            }
            // javac speculatively reads the entire top-level member before parsing the declaration.
            if class.implicitly_declared() && !self.pending_docs.is_empty() {
                compact_member_docs = Some(std::mem::take(&mut self.pending_docs));
            }
            let formals_start = self.pos;
            let deferred = annotations.deferred;
            let mut annotations = annotations.parsed;
            let formals = self.type_parameters(&class.name, true, &mut annotations)?;
            self.resolve_modifier_annotations(&deferred, &mut annotations)?;
            let override_site = annotations
                .iter()
                .find(|a| a.name == "java/lang/Override")
                .and_then(|a| a.offset)
                .and_then(|offset| std::num::NonZeroU32::new((offset as u32).wrapping_add(1)));
            if !formals.is_empty() {
                if class.definition.is_some() {
                    self.declaration_errors.push((
                        self.words[formals_start + 1].0,
                        DeclarationError::AnnotationTypeParameters,
                    ));
                }
            }
            let annotated_after_formals =
                (!formals.is_empty() && self.peek() == "@").then(|| self.words[self.pos].0);
            if annotated_after_formals.is_some() {
                annotations.extend(self.annotations()?);
            }
            let compact = class.components.is_some()
                && identifier(self.peek())
                && match self.words[self.pos + 1].1 {
                    "{" => true,
                    "throws" => self.peek() == simple,
                    _ => false,
                };
            let constructor = compact
                || !is_interface && identifier(self.peek()) && self.words[self.pos + 1].1 == "(";
            let mut return_offset = self.words[self.pos].0;
            let return_start = self.pos;
            let mut identity_site = None;
            let return_validations = self.raw_validations.len();
            let return_annotations_start = annotations.len();
            let return_missing_start = self.checks.enter_issues.len();
            let (ty, name, name_offset) = if constructor {
                if !self.check_underscore_identifier() {
                    if self.peek() != simple || class.implicitly_declared() {
                        self.report_syntax_error(
                            return_offset,
                            DeclarationError::MissingReturnType,
                        );
                    } else if let Some(offset) = annotated_after_formals {
                        // javac's `illegal(annosAfterParams.head.pos)`.
                        self.set_error_end(offset);
                        let error = if self.expression_mode {
                            DeclarationError::MissingExpression
                        } else {
                            DeclarationError::IllegalStartOfType
                        };
                        self.report_syntax_error(offset, error);
                    }
                }
                self.pos += 1;
                (Type::Void, "<init>".into(), return_offset)
            } else {
                let type_issues = self.checks.enter_issues.len();
                let ty = if self.take("void") {
                    Type::Void
                } else if class.definition.is_some() {
                    let mut positioned = vec![];
                    let (ty, site) = self.located_bound(&mut positioned, TypeTarget::Declared)?;
                    let dim_start = self.words[self.pos].0;
                    let (dims, _) =
                        self.declared_dimensions(&mut positioned, DimensionMode::Type)?;
                    annotations.extend(positioned);
                    return_offset = if dims == 0 {
                        site.application.unwrap_or(site.offset)
                    } else {
                        dim_start
                    };
                    self.array_type(ty, dims, return_offset)
                } else {
                    let start = self.pos;
                    match self.locate_type_arguments(None, |p| {
                        p.declared_type(&mut annotations, TypeTarget::Declared)
                    }) {
                        Err(err)
                            if self.pos == start
                                && matches!(
                                    self.syntax_error,
                                    Some((_, _, DeclarationError::IllegalStartOfType))
                                ) =>
                        {
                            self.skip_to(RecoveryTarget::Member);
                            if self.words[self.pos].0 != declaration_start
                                && self.recover_syntax_error()
                            {
                                continue;
                            }
                            return Err(err);
                        }
                        parsed => parsed?,
                    }
                };
                // javac takes the `.` of `T.class` into the type; `term3Rest` selects `class`
                // from a primitive or array type with `ident(true)`.
                if self.peek() == "." && self.words[self.pos + 1].1 == "class" {
                    self.pos += 1;
                    let here = self.words[self.pos].0;
                    self.set_error_end(here);
                    let error = DeclarationError::Expected(vec!["<identifier>".into()]);
                    self.report_syntax_error_at(self.previous_end(), here, error);
                    if self.words[self.pos - 2].1 == "]"
                        || primitive_keyword(self.words[self.pos - 2].1)
                    {
                        self.pos += 1;
                    }
                }
                if self.warnings.check_identity && crate::lint::identity::may_require_identity(&ty)
                {
                    identity_site = Some(self.type_tree_position(return_start, self.pos, true));
                }
                self.scoping_annotations(
                    return_start,
                    &ty,
                    &annotations[..return_annotations_start],
                    true,
                )?;
                self.annotate_raw_type(
                    return_start,
                    &ty,
                    &annotations[..return_annotations_start],
                    true,
                )?;
                if self.skip_illegal_member() {
                    continue;
                }
                if self.peek() == ";" && ty != Type::Void && formals.is_empty() {
                    self.expected_after_token(DeclarationError::MissingIdentifier);
                    self.pos += 1;
                    continue;
                }
                let name_offset = self.words[self.pos].0;
                let name = match self.name() {
                    Ok(name) => name,
                    Err(err) if !self.recover_syntax_error() => return Err(err),
                    // javac's `ident()` reports the name and continues.
                    Err(_) => format!("<error:{}>", self.pos),
                };
                let issues = &self.checks.enter_issues[type_issues..];
                let ty = if issues
                    .iter()
                    .any(missing::EnterIssue::erroneous_resolved_type)
                    && !issues.iter().any(missing::EnterIssue::unresolved)
                {
                    self.checks.erroneous_declarations = true;
                    Type::erroneous_class(&ty)
                } else {
                    ty
                };
                (ty, name, name_offset)
            };
            if self.skip_illegal_member() {
                continue;
            }
            if !constructor && ty == Type::Void && self.peek() != "(" {
                let error = self.expected_here(&["("]);
                if !self.recover_syntax_error() {
                    return Err(error);
                }
                self.skip_to(RecoveryTarget::Member);
                continue;
            }
            // javac's `constructorOrMethodOrFieldDeclaration` takes anything but `(` as a field.
            let field =
                !constructor && self.peek() != "(" && ty != Type::Void && formals.is_empty();
            let modifier_error = if field {
                modifiers::field(&mut flags, is_interface)
            } else if constructor {
                modifiers::constructor(&mut flags, class.flags & ENUM != 0)
            } else {
                None
            };
            if let Some(error) = modifier_error {
                self.declaration_errors.push((name_offset, error));
            }
            if field {
                self.warnings.deferred_type_uses.extend([
                    Deferral::new(modifiers.end..name_offset, declaration_start, 0),
                    Deferral::new(modifiers.clone(), declaration_start, 1),
                ]);
            }
            if is_interface && flags & PRIVATE != 0 && !field {
                self.require_feature("private.intf.methods", self.pos, 9);
            }
            let explicit_strict = self.release < 17 && flags & STRICTFP != 0;
            if flags & STRICTFP != 0 && !field {
                self.strictfp_warning(name_offset);
            }
            if !field
                && class.definition.is_some()
                && (flags & !(PUBLIC | ABSTRACT) != 0 || default_method)
            {
                self.annotation_element_modifiers(name_offset, flags, default_method);
                flags &= PUBLIC | ABSTRACT;
                default_method = false;
            } else if !field && !constructor && class.definition.is_none() {
                if let Some(error) = modifiers::method(
                    &mut flags,
                    is_interface,
                    default_method,
                    class.components.is_some(),
                ) {
                    self.declaration_errors.push((name_offset, error));
                }
            } else if flags & NATIVE != 0 && (field || constructor) {
                self.declaration_errors.push((
                    name_offset,
                    DeclarationError::IllegalModifier("native".into()),
                ));
                flags &= !NATIVE;
            }
            if flags & STRICTFP != 0 {
                flags &= !STRICTFP;
                let error = if flags & ABSTRACT != 0 {
                    Some(DeclarationError::ConflictingModifiers(
                        "abstract", "strictfp",
                    ))
                } else if flags & NATIVE != 0 {
                    Some(DeclarationError::ConflictingModifiers("native", "strictfp"))
                } else if field
                    || constructor
                    || (is_interface && !default_method && flags & (STATIC | PRIVATE) == 0)
                {
                    Some(DeclarationError::IllegalModifier("strictfp".into()))
                } else {
                    None
                };
                if let Some(error) = error {
                    self.declaration_errors.push((name_offset, error));
                }
            }
            if field {
                if default_method {
                    return Err("invalid field modifier".into());
                }
                if is_interface {
                    flags |= PUBLIC | STATIC | FINAL;
                    self.static_boundary = self.generic_owners.len();
                    self.parameterized_context = false;
                }
                if !formals.is_empty() {
                    return Err("expected field with a value type".into());
                }
                let invalid_record_field = class.components.is_some() && flags & STATIC == 0;
                let field_start = class.fields.len();
                let mut name = name;
                let type_issues = return_missing_start..self.checks.enter_issues.len();
                let first_name = name_offset;
                if let Some(reads) = &mut self.checks.header_reads {
                    reads
                        .members
                        .entry(class.name.clone())
                        .or_default()
                        .push(declaration_start..name_offset);
                }
                let mut name_offset = name_offset;
                loop {
                    let mut field_annotations = annotations.clone();
                    let dimension_issues = self.checks.enter_issues.len();
                    let (dims, _) = self.declared_dimensions(
                        &mut field_annotations,
                        if name_offset == first_name {
                            DimensionMode::Type
                        } else {
                            DimensionMode::LaterDeclarator
                        },
                    )?;
                    if name_offset == first_name {
                        self.issues_first(type_issues.start, dimension_issues);
                    }
                    let docs =
                        self.save_doc_comments(Some(declaration_start), self.words[self.pos].0);
                    let field_type = self.array_type(ty.clone(), dims, name_offset);
                    if is_interface && self.peek() != "=" {
                        let here = self.words[self.pos].0;
                        self.set_error_end(here);
                        let error = if self.peek().is_empty() {
                            DeclarationError::PrematureEof
                        } else {
                            DeclarationError::Expected(vec!["=".into()])
                        };
                        self.report_syntax_error_at(here, here, error);
                    }
                    let mut initializer = None;
                    if self.take("=") {
                        let first = self.peek();
                        let missing_start = self.checks.enter_issues.len();
                        self.initializer_depth += 1;
                        let outer = self.initializer_lambda.replace(InitializerContext {
                            is_static: is_interface || flags & STATIC != 0,
                            outer_lambdas: self.lambda_names.len(),
                            field: Some(name_offset),
                        });
                        let first_group = self.checks.repeated_groups.len();
                        let anchor = Some(self.words[self.pos].0);
                        let expr = self.with_annotation_anchor(anchor, |p| {
                            p.with_annotation_scan(Some(name_offset), |p| {
                                p.located_initializer(&field_type)
                            })
                        });
                        self.anchor_repeated_groups(first_group, name_offset);
                        self.initializer_lambda = outer;
                        self.initializer_depth -= 1;
                        let mut expr = expr?;
                        if matches!(
                            expr.expr,
                            Expr::MethodReference(..) | Expr::ArrayConstructor(..)
                        ) && self.checks.enter_issues[type_issues.clone()]
                            .iter()
                            .any(|i| i.erroneous_type())
                        {
                            self.checks.enter_issues.truncate(missing_start);
                            expr.expr = Expr::erroneous(name_offset);
                        }
                        for issue in &mut self.checks.enter_issues[missing_start..] {
                            issue.phase = missing::Phase::Body;
                        }
                        if self.warnings.serial
                            && name == "serialPersistentFields"
                            && first == "null"
                            && matches!(expr.expr, Expr::Null)
                        {
                            self.warnings
                                .serial_fields
                                .push(crate::lint::serial::FieldSite {
                                    field: name_offset,
                                    null: expr.offset.unwrap(),
                                });
                        }
                        if flags & STATIC == 0 {
                            initializer = Some(Box::new(expr));
                        } else {
                            static_init
                                .push(Stmt::InitStatic(class.fields.len(), expr).at(name_offset));
                        }
                    }
                    self.attach_doc_comments(docs, name_offset);
                    if let Some(offset) = identity_site {
                        self.warnings.identity_declaration(
                            &field_type,
                            offset,
                            self.words[self.pos].0,
                            declaration_start,
                        );
                    }
                    if !invalid_record_field && !fields.insert(name.clone()) {
                        self.duplicate_field(name_offset, &name, &mut class);
                    }
                    self.warnings.scope(
                        &field_annotations,
                        declaration_start..self.words[self.pos].0,
                    );
                    if flags & STATIC != 0 {
                        for site in self.checks.annotations.iter_mut().rev() {
                            if site.offset < declaration_start {
                                break;
                            }
                            if !site.nested && !site.in_body && site.offset < name_offset {
                                site.static_field = true;
                            }
                        }
                    }
                    self.slot_signature_refs(declaration_start, |offset| {
                        (offset < name_offset).then_some(1)
                    });
                    if legacy_inner && flags & STATIC != 0 {
                        self.checks.inner_statics.push((
                            class.name.clone(),
                            name_offset,
                            InnerStatic::Field(class.fields.len()),
                        ));
                    }
                    class.fields.push(Field {
                        deprecated: self.deprecated(
                            declaration_start,
                            &field_annotations,
                            name_offset,
                            name_offset,
                        ),
                        offset: Some(name_offset),
                        binary_signature: None,
                        initializer,
                        annotations: field_annotations.into(),
                        name,
                        ty: field_type,
                        flags,
                        constant: Default::default(),
                    });
                    if !self.take(",") {
                        if !self.take(";") {
                            if self.peek().is_empty() {
                                return Err(self.expected(&[";"]));
                            }
                            self.set_error_end(self.words[self.pos].0);
                            self.report_syntax_error(
                                self.previous_end(),
                                DeclarationError::MissingSemicolon,
                            );
                            self.skip_to(RecoveryTarget::Member);
                        }
                        break;
                    }
                    name_offset = self.words[self.pos].0;
                    self.copy_type_arguments(first_name, name_offset);
                    name = if self.release >= 22 && self.take("_") {
                        self.declaration_errors
                            .push((name_offset, DeclarationError::UnderscoreAsIdentifier(true)));
                        "_".into()
                    } else {
                        match self.name() {
                            Ok(name) => name,
                            Err(_) if self.recover_syntax_error() => {
                                format!("<error:{}>", self.pos)
                            }
                            Err(err) => return Err(err),
                        }
                    };
                }
                if invalid_record_field {
                    class.fields.truncate(field_start);
                    self.report_syntax_error(first_name, DeclarationError::RecordInstanceField);
                }
                continue;
            }
            if legacy_inner && flags & STATIC != 0 {
                self.checks.inner_statics.push((
                    class.name.clone(),
                    name_offset,
                    InnerStatic::Member,
                ));
            }
            if flags & (TRANSIENT | VOLATILE) != 0 {
                return Err("field modifier on method".into());
            }
            let return_missing = self.checks.enter_issues.len() - return_missing_start;
            let mut vararg_site = None;
            if compact {
                self.duplicate_compact_parameters(&class.name);
            }
            let mut params = if compact {
                let components = class.components.as_ref().unwrap();
                if components.last().is_some_and(|c| c.varargs) {
                    flags |= VARARGS;
                    vararg_site = components.first().map(|c| c.type_offset);
                }
                records::parameters(components)
            } else {
                if self.peek() != "(" {
                    // javac's `constructorOrMethodOrFieldDeclaration` expects `(` after a void or
                    // generic member and skips ahead.
                    if self.peek().is_empty() {
                        return Err(self.expected_here(&["("]));
                    }
                    let here = self.words[self.pos].0;
                    self.set_error_end(here);
                    self.report_syntax_error_at(
                        here,
                        here,
                        DeclarationError::Expected(vec!["(".into()]),
                    );
                    self.skip_to(RecoveryTarget::Member);
                    continue;
                }
                self.pos += 1;
                vec![]
            };
            let mut final_params = Names::default();
            let mut parameter_annotations = if compact {
                records::parameter_annotations(class.components.as_ref().unwrap())
            } else {
                vec![]
            };
            let mut receiver_annotations = None;
            let mut parameter_semicolon = None;
            let mut receiver_range = None;
            let mut annotation_param_site = None;
            let mut first_parameter = None;
            let mut parameter_names = Vec::new();
            let parameter_validations = self.raw_validations.len();
            let parameter_deferrals = self.warnings.deferred_type_uses.len();
            let parameters_open = self.words[self.pos - 1].0;
            if !compact && !self.take(")") {
                loop {
                    let parameter_start = self.words[self.pos].0;
                    let (mut modifiers, is_final) = self.optional_final()?;
                    let mut positioned = vec![];
                    let type_start = self.pos;
                    // Report the type before parameter annotations. Set the anchor after `throws`.
                    self.warnings.deferred_type_uses.push(Deferral::new(
                        parameter_start..self.words[type_start].0,
                        0,
                        2 * parameter_start + 1,
                    ));
                    let issues_before = self.checks.enter_issues.len();
                    let parameter_issues = self.declaration_errors.len();
                    let void_parameter = self.take_void_parameter(name_offset);
                    let parameter = if void_parameter {
                        Type::Void
                    } else {
                        match self.locate_type_arguments(
                            Some(TypeUseSite::Parameter(name_offset, params.len())),
                            |p| p.declared_prefix(&mut positioned),
                        ) {
                            Ok(ty) => ty,
                            // javac's `methodDeclaratorRest` skips to the body after an illegal
                            // parameter type.
                            Err(_)
                                if self.pos == type_start
                                    && matches!(
                                        self.syntax_error,
                                        Some((_, _, DeclarationError::IllegalStartOfType))
                                    )
                                    && self.recover_syntax_error() =>
                            {
                                self.skip_to(RecoveryTarget::MethodBody);
                                if self.peek() != "{" {
                                    continue 'members;
                                }
                                break;
                            }
                            Err(error) => return Err(error),
                        }
                    };
                    self.scoping_annotations(type_start, &parameter, &modifiers, true)?;
                    self.annotate_raw_type(type_start, &parameter, &modifiers, true)?;
                    let issues = &self.checks.enter_issues[issues_before..];
                    let parameter = if issues
                        .iter()
                        .any(missing::EnterIssue::erroneous_resolved_type)
                        && !issues.iter().any(missing::EnterIssue::unresolved)
                    {
                        self.checks.erroneous_declarations = true;
                        Type::erroneous_class(&parameter)
                    } else {
                        parameter
                    };
                    let (dims, varargs) = if void_parameter && self.peek() != "..." {
                        (0, false)
                    } else {
                        self.declared_dimensions(&mut positioned, DimensionMode::Varargs)?
                    };
                    let param_site = self.words[self.pos].0;
                    if self.warnings.check_identity
                        && crate::lint::identity::may_require_identity(&parameter)
                    {
                        let site = self.type_tree_position(type_start, self.pos, true);
                        self.warnings
                            .identity_declaration(&parameter, site, site, parameter_start);
                    }
                    self.warnings.deferred_type_uses.push(Deferral::new(
                        self.words[type_start].0..param_site,
                        0,
                        2 * parameter_start,
                    ));
                    if class.definition.is_some() && params.is_empty() {
                        annotation_param_site = Some(param_site);
                    }
                    let this_at = self.receiver_this(self.pos);
                    let qualified = this_at.is_some_and(|at| at > self.pos);
                    if (qualified || self.peek() == "this")
                        && (!params.is_empty() || receiver_annotations.is_some())
                    {
                        if !params.is_empty() {
                            receiver_range = Some(parameter_start..param_site);
                        }
                        // javac accepts a receiver only as the first parameter. Elsewhere it treats
                        // `this` as a name.
                        self.pos = this_at.unwrap_or(self.pos);
                        self.declaration_errors
                            .push((self.words[self.pos].0, DeclarationError::ThisAsIdentifier));
                        self.pos += 1;
                        while self.peek() == "[" && self.words[self.pos + 1].1 == "]" {
                            self.pos += 2;
                        }
                        if self.take(")") {
                            break;
                        }
                        self.need(",")?;
                        continue;
                    }
                    if qualified || self.peek() == "this" {
                        if receiver_annotations.is_some() || dims != 0 {
                            return Err("invalid receiver parameter".into());
                        }
                        if is_final {
                            self.declaration_errors.push((
                                param_site,
                                DeclarationError::IllegalModifier("final".into()),
                            ));
                        }
                        if flags & STATIC != 0 {
                            self.declaration_errors
                                .push((param_site, DeclarationError::StaticReceiver));
                        }
                        let resolved = !self.checks.enter_issues[issues_before..]
                            .iter()
                            .any(|i| i.erroneous_type());
                        self.check_receiver(
                            &class,
                            constructor,
                            &parameter,
                            &formals,
                            type_start,
                            resolved,
                        )?;
                        if !modifiers.is_empty() {
                            let first = self.words[type_start].1;
                            let binary = self.qualified(first)?;
                            let depth = self.inner_type_depth(&binary)?;
                            for annotation in &mut modifiers {
                                annotation.type_use = Some(TypeUse {
                                    target: TypeTarget::Receiver,
                                    path: vec![[1, 0]; depth],
                                });
                            }
                        }
                        for a in &mut positioned {
                            a.type_use.as_mut().unwrap().target = TypeTarget::Receiver;
                        }
                        modifiers.extend(positioned);
                        receiver_annotations = Some(modifiers);
                        if self.take(")") {
                            break;
                        }
                        self.need(",")?;
                        continue;
                    }
                    first_parameter.get_or_insert(param_site);
                    let method_name = &name;
                    parameter_names.push(self.words[self.pos].0);
                    let missing_name = void_parameter && matches!(self.peek(), "[" | "@");
                    let mut recovered_name = false;
                    let mut name = if missing_name {
                        self.report_syntax_error(
                            self.previous_end(),
                            DeclarationError::MissingIdentifier,
                        );
                        format!("<error:{}>", self.pos)
                    } else {
                        match self.name() {
                            Ok(name) => name,
                            // javac's `ident()` reports the name and continues.
                            Err(_) if self.recover_syntax_error() => {
                                recovered_name = true;
                                format!("<error:{}>", self.pos)
                            }
                            Err(err) => return Err(err),
                        }
                    };
                    // The first parameter can be a receiver. A qualified name without `this` is an
                    // error.
                    let dotted = params.is_empty() && self.peek() == ".";
                    while params.is_empty()
                        && self.peek() == "."
                        && identifier(self.words[self.pos + 1].1)
                    {
                        self.pos += 1;
                        name = self.name()?;
                    }
                    if dotted {
                        let error = if varargs {
                            DeclarationError::VarargsAndReceiver
                        } else if self.peek() == "[" {
                            DeclarationError::ArrayAndReceiver
                        } else {
                            DeclarationError::WrongReceiver
                        };
                        self.declaration_errors
                            .push((self.words[self.pos].0, error));
                        while self.peek() == "[" && self.words[self.pos + 1].1 == "]" {
                            self.pos += 2;
                        }
                    }
                    self.warnings.check_deprecated_annotation(
                        &modifiers,
                        self.words[self.pos - 1].0,
                        "variable",
                    );
                    if let Some((_, previous)) =
                        params.iter().rev().find(|(prior, _)| prior == &name)
                    {
                        self.duplicate_variable(
                            param_site,
                            &name,
                            &class.name,
                            Some((method_name, previous)),
                        );
                    }
                    if is_final {
                        final_params.insert(name.clone());
                    }
                    let dimension_issues = self.declaration_errors.len();
                    let declarator_issues = self.checks.enter_issues.len();
                    let after_name = self.parameter_dimensions(&mut positioned, varargs, false)?;
                    self.issues_first(issues_before, declarator_issues);
                    if void_parameter
                        && self.declaration_errors[dimension_issues..]
                            .iter()
                            .any(|(_, e)| matches!(e, DeclarationError::IllegalStartOfType))
                    {
                        self.declaration_errors.remove(parameter_issues);
                    }
                    modifiers.extend(positioned);
                    self.warnings
                        .scope(&modifiers, parameter_start..self.words[self.pos].0);
                    parameter_annotations.push(modifiers);
                    params.push((
                        name,
                        self.array_type(parameter, dims + after_name, param_site),
                    ));
                    if varargs {
                        if self.peek() == "," {
                            self.declaration_errors
                                .push((param_site, DeclarationError::VarargsNotLast));
                        } else {
                            flags |= VARARGS;
                            vararg_site = first_parameter;
                        }
                    }
                    if (missing_name || recovered_name) && !matches!(self.peek(), "," | ")") {
                        self.report_syntax_error(
                            self.previous_end(),
                            DeclarationError::ParameterDelimiter,
                        );
                        self.skip_to(RecoveryTarget::MethodBody);
                        if self.peek() != "{" {
                            continue 'members;
                        }
                        break;
                    }
                    if !matches!(self.peek(), "," | ")")
                        && self.words.get(self.pos + 1).is_some_and(|w| w.1 == ")")
                    {
                        self.expected_after_token(DeclarationError::ParameterDelimiter);
                        parameter_semicolon = (self.peek() == ";").then(|| self.words[self.pos].0);
                        self.pos += 1;
                        if parameter_semicolon.is_some() {
                            self.report_syntax_error(
                                self.words[self.pos].0,
                                DeclarationError::MissingType,
                            );
                        }
                    }
                    if self.take(")") {
                        break;
                    }
                    self.need(",")?;
                    if self.peek() == ")" {
                        self.declaration_errors
                            .push((self.words[self.pos].0, DeclarationError::MissingType));
                        self.pos += 1;
                        break;
                    }
                }
            }
            self.checks.enter_issues[return_missing_start..].rotate_left(return_missing);
            if let Some(site) = annotation_param_site {
                self.declaration_errors
                    .push((site, DeclarationError::AnnotationParameters));
            }
            if ty == Type::Void && matches!(self.peek(), "[" | "@") {
                let expected = if self.source.compiler_release >= 24 {
                    vec!["{".into(), ";".into()]
                } else {
                    vec![";".into()]
                };
                self.report_syntax_error(self.previous_end(), DeclarationError::Expected(expected));
                self.skip_to(RecoveryTarget::MethodBody);
                if self.peek() != "{" {
                    continue;
                }
            }
            let ty = if matches!(self.peek(), "[" | "@") && ty != Type::Void {
                return_offset = self.words[self.pos].0;
                let mut positioned = annotations.split_off(return_annotations_start);
                let (dims, _) = self.declared_dimensions(&mut positioned, DimensionMode::Type)?;
                annotations.extend(positioned);
                self.array_type(ty, dims, name_offset)
            } else {
                ty
            };
            if let Some(offset) = identity_site {
                self.warnings.identity_declaration(
                    &ty,
                    offset,
                    self.words[self.pos].0,
                    declaration_start,
                );
            }
            if let Some(receiver) = receiver_annotations {
                annotations.extend(receiver);
            }
            let mut exceptions = vec![];
            let mut throws = vec![];
            let mut thrown_signature = String::new();
            let mut generic_throws = false;
            let parameter_count = self.raw_validations.len() - parameter_validations;
            if return_validations < parameter_validations && parameter_count != 0 {
                self.raw_validations[return_validations..].rotate_right(parameter_count);
                self.order_raw_validations(return_validations);
            }
            let mut depth = 0usize;
            let formals_end = (formals_start..return_start)
                .find(|&i| {
                    match self.words[i].1 {
                        "<" => depth += 1,
                        ">" => depth = depth.saturating_sub(1),
                        ">>" => depth = depth.saturating_sub(2),
                        ">>>" => depth = depth.saturating_sub(3),
                        _ => return false,
                    }
                    depth == 0
                })
                .map_or(self.words[formals_start].0, |i| self.words[i].0);
            self.queue_method_annotations(
                declaration_start,
                self.words[formals_start].0..formals_end,
                parameters_open..self.words[self.pos - 1].0,
            );
            let mut parameters_end = None;
            if compact && self.peek() == "throws" {
                self.report_syntax_error(
                    self.words[self.pos].0,
                    DeclarationError::CompactConstructorThrows(simple.to_string()),
                );
            }
            if self.take("throws") {
                let before_throws = self.words[self.pos - 1].0;
                parameters_end = Some(before_throws);
                loop {
                    let index = u16::try_from(exceptions.len())
                        .map_err(|_| "too many declared exceptions")?;
                    let target = TypeTarget::Throws(index);
                    let name_end = self.annotated_name_end(self.end_of_name());
                    if identifier(self.peek()) && self.words[name_end].1 == "<" {
                        // javac's `qualidentList` takes no type arguments.
                        self.pos = name_end;
                        break;
                    }
                    self.allow_restricted_type = self.peek() == "yield";
                    self.restricted_names = RestrictedNames::Unchecked;
                    let type_start = self.pos;
                    let exception = if index == 0 && class.definition.is_some() {
                        let (exception, site) = self.located_bound(&mut annotations, target)?;
                        self.declaration_errors
                            .push((site.offset, DeclarationError::AnnotationThrows));
                        exception
                    } else {
                        self.declared_type(&mut annotations, target)?
                    };
                    throws.push(self.type_tree_position(type_start, self.pos, false));
                    thrown_signature.push('^');
                    thrown_signature.push_str(&exception.signature());
                    match exception {
                        Type::Variable(_, bound) => {
                            generic_throws = true;
                            exceptions.push(
                                bound
                                    .class_name()
                                    .ok_or("invalid exception bound")?
                                    .into_owned(),
                            );
                        }
                        Type::Object(name) => exceptions.push(name),
                        _ => return Err("invalid exception type".into()),
                    }
                    if !self.take(",") {
                        break;
                    }
                }
            }
            let docs = self.save_doc_comments(Some(declaration_start), self.words[self.pos].0);
            let header_end = self.words[self.pos].0;
            for deferral in &mut self.warnings.deferred_type_uses[parameter_deferrals..] {
                deferral.set_anchor(header_end);
            }
            // Report method signature and annotations before checking overrides at the name, then
            // report parameters.
            let parameters_end = parameters_end.unwrap_or(header_end);
            if let Some(reads) = &mut self.checks.header_reads {
                let return_start = self.words[return_start].0;
                let members = if constructor && class.components.is_some() {
                    &mut reads.components
                } else {
                    &mut reads.members
                };
                let parts = members.entry(class.name.clone()).or_default();
                parts.push(declaration_start..return_start);
                let param_start = receiver_range.as_ref().map_or(name_offset, |r| r.end);
                parts.push(param_start..parameters_end);
                parts.push(return_start..name_offset);
                parts.extend(receiver_range);
                parts.push(parameters_end..header_end);
            }
            self.warnings.deferred_type_uses.extend([
                Deferral::new(name_offset..parameters_end, header_end, 0),
                Deferral::new(modifiers.end..name_offset, declaration_start, 0),
                Deferral::new(parameters_end..header_end, declaration_start, 0),
                Deferral::new(modifiers, declaration_start, 1),
            ]);
            if is_interface {
                if flags & PRIVATE == 0 {
                    flags |= PUBLIC;
                }
                if !default_method && flags & (STATIC | PRIVATE) == 0 {
                    flags |= ABSTRACT;
                }
            }
            if let Some(def) = &mut class.definition {
                if default_method || flags & !VARARGS != (PUBLIC | ABSTRACT) {
                    return Err(format!("invalid annotation element {name}"));
                }
                def.elements.insert(
                    name.clone(),
                    self.annotation_element(&ty, return_offset, name_offset)?,
                );
            }
            let default_value = class.definition.is_none() && self.take("default");
            if default_value {
                self.annotation_value_at(&mut 0, false)?;
                if self.peek() != ";" {
                    self.need(";")?;
                }
            }
            let body_start = parameter_semicolon.unwrap_or(self.words[self.pos].0);
            let conflicting_abstract = flags & ABSTRACT != 0
                && (flags & PRIVATE != 0
                    || default_method
                    || !is_interface && flags & (STATIC | FINAL | NATIVE | SYNCHRONIZED) != 0);
            if conflicting_abstract && self.peek() == "{" {
                flags &= !ABSTRACT;
            }
            let mut record_delegates = false;
            let mut deferred = false;
            // javac's `methodDeclaratorRest` without a body: `accept(SEMI)`, then a body after
            // skipping ahead.
            let mut missing_body = false;
            if parameter_semicolon.is_none()
                && flags & (NATIVE | ABSTRACT) == 0
                && !matches!(self.peek(), "{" | ";" | "")
                && !(compact && class.components.is_some())
            {
                let here = self.words[self.pos].0;
                self.set_error_end(here);
                self.report_syntax_error_at(
                    self.previous_end(),
                    here,
                    DeclarationError::MissingSemicolon,
                );
                self.skip_to(RecoveryTarget::MethodBody);
                missing_body = self.peek() != "{";
            }
            if !params.is_empty() {
                let names: std::rc::Rc<[String]> =
                    params.iter().map(|(name, _)| name.clone()).collect();
                for site in self.checks.annotations.iter_mut().rev() {
                    if site.offset < declaration_start {
                        break;
                    }
                    if !site.nested && !site.in_body {
                        site.parameters = Some(names.clone());
                    }
                }
            }
            let mut body = if parameter_semicolon.is_some() {
                vec![]
            } else if flags & NATIVE != 0 {
                if self.peek() == "{" {
                    self.declaration_errors
                        .push((name_offset, DeclarationError::NativeBody));
                    self.block()?;
                } else {
                    self.need(";")?;
                }
                vec![]
            } else if flags & ABSTRACT != 0 {
                if is_interface && self.peek() == "{" {
                    self.block()?;
                } else {
                    self.need(";")?;
                }
                vec![]
            } else if missing_body || self.take(";") {
                vec![]
            } else {
                let descriptor = format!(
                    "({}){}",
                    params
                        .iter()
                        .map(|(_, t)| t.descriptor())
                        .collect::<String>(),
                    ty.descriptor()
                );
                let mut descriptor = descriptor;
                if name == "<init>"
                    && let Some(outer) = class.outer_instance()
                {
                    descriptor.insert_str(1, &format!("L{outer};"));
                }
                let previous = self.enclosing_method.replace((name.clone(), descriptor));
                let outer_names = self.body_names.len();
                self.body_names
                    .extend(params.iter().map(|(name, _)| name.clone()));
                let initializer = self.initializer_lambda.take();
                self.strict_context = class_strict || explicit_strict;
                let body = if constructor && class.components.is_some() {
                    let (body, delegates) = self.record_constructor_body()?;
                    record_delegates = delegates;
                    body
                } else if let Some(end) = self.deferrable_body(constructor && is_enum) {
                    let scope = body_scope.get_or_insert_with(|| {
                        Rc::new(BodyScope {
                            package: self.package.clone(),
                            imports: self.imports.clone(),
                            generic_owners: self.generic_owners.clone(),
                            inner_depths: self.inner_depths.clone(),
                            class_order: self.class_order.clone(),
                        })
                    });
                    self.checks.deferred_bodies.push(DeferredBody {
                        scope: scope.clone(),
                        before: self.words[self.pos - 1].0,
                        offset: self.words[self.pos].0,
                        end: self.words[end - 1].0 + 1,
                        tokens: end - self.pos,
                        type_variables: self.type_variables.clone(),
                        static_boundary: self.static_boundary,
                        strict_context: self.strict_context,
                        parameterized_context: self.parameterized_context,
                        classes_entered: self.classes_entered,
                    });
                    self.pos = end;
                    deferred = true;
                    vec![]
                } else {
                    self.member_block()?
                };
                self.strict_context = class_strict;
                self.enclosing_method = previous;
                self.body_names.truncate(outer_names);
                self.initializer_lambda = initializer;
                body
            };
            self.attach_doc_comments(docs, name_offset);
            if explicit_strict && flags & ABSTRACT == 0 {
                flags |= STRICTFP;
            }
            if compact {
                body.extend(records::assignments(params.iter().map(|(name, _)| name)));
            }
            let generic = generic_throws
                || !formals.is_empty()
                || !ty.signature_is_descriptor()
                || params.iter().any(|(_, t)| !t.signature_is_descriptor());
            let binary_signature = generic.then(|| {
                let mut sig = formals;
                sig.push('(');
                for (_, t) in &params {
                    t.push_signature(&mut sig);
                }
                sig.push(')');
                ty.push_signature(&mut sig);
                if generic_throws {
                    sig.push_str(&thrown_signature);
                }
                sig
            });
            self.warnings
                .scope(&annotations, declaration_start..self.words[self.pos].0);
            if let Some(offset) = vararg_site
                && let Some((_, Type::Array(element))) = params.last()
                && !element.reifiable()
                && !annotations
                    .iter()
                    .any(|a| a.name == "java/lang/SafeVarargs")
            {
                self.warnings.events.push(crate::lint::Warning {
                    offset,
                    kind: crate::lint::WarningKind::Varargs((**element).clone(), name_offset),
                });
            }
            params.shrink_to_fit();
            parameter_annotations.shrink_to_fit();
            class.methods.push(Method {
                deprecated: self.deprecated(
                    declaration_start,
                    &annotations,
                    name_offset,
                    name_offset,
                ),
                binary_metadata: None,
                source_span: Some(Box::new(MethodSpan {
                    compact_constructor: compact,
                    record_delegates,
                    start: declaration_start,
                    first_parameter,
                    parameters: parameter_names.into(),
                    name: name_offset,
                    body: body_start,
                    end: parameter_semicolon.unwrap_or(self.words[self.pos - 1].0),
                    default_value,
                    throws: throws.into(),
                })),
                parameter_annotations: parameter_annotations.into(),
                annotations: annotations.into(),
                binary_signature: binary_signature.map(Into::into),
                override_site,
                exceptions: exceptions.into(),
                name,
                flags,
                params,
                final_params,
                ret: ty,
                body: if deferred {
                    Body::deferred()
                } else {
                    body.into()
                },
            });
        }
        if class.components.is_some() {
            self.duplicate_accessors(&class);
            if records::lower(&mut class, &mut static_init)?
                && let Some(component) = class.components.as_ref().unwrap().last()
                && component.varargs
                && let Type::Array(element) = &component.ty
                && !element.reifiable()
                && let Some(sites) = &class.hierarchy_sites
            {
                // javac's Check.checkVarargsMethodDecl for the implicit canonical constructor.
                self.warnings.events.push(crate::lint::Warning {
                    offset: sites.declaration,
                    kind: crate::lint::WarningKind::Varargs((**element).clone(), sites.declaration),
                });
            }
        } else if !is_interface && !class.methods.iter().any(|m| m.name == "<init>") {
            class.methods.insert(
                0,
                Method {
                    deprecated: false,
                    binary_metadata: None,
                    source_span: None,
                    parameter_annotations: Default::default(),
                    annotations: Default::default(),
                    binary_signature: None,
                    override_site: None,
                    exceptions: Default::default(),
                    name: "<init>".into(),
                    flags: if is_enum || class.flags & ENUM != 0 {
                        PRIVATE
                    } else {
                        class.flags & (PUBLIC | PROTECTED | PRIVATE)
                    },
                    final_params: Names::default(),
                    params: vec![],
                    ret: Type::Void,
                    body: vec![].into(),
                },
            );
        }
        if is_enum {
            for m in class.methods.iter_mut().filter(|m| m.name == "<init>") {
                let visible = m.flags & (PUBLIC | PROTECTED);
                if visible != 0
                    && let Some(span) = m.source_span.as_deref()
                {
                    let modifier = if visible & PUBLIC != 0 {
                        "public"
                    } else {
                        "protected"
                    };
                    self.declaration_errors.push((
                        span.name,
                        DeclarationError::IllegalModifier(modifier.into()),
                    ));
                    m.flags &= !visible;
                }
            }
            enums::lower(&mut class, enum_body.constants, &mut static_init)?;
        }
        let asserts = std::mem::replace(&mut self.has_assertion, enclosing_assertion);
        if asserts && is_interface {
            static_init.insert(0, Stmt::AssertionStatus.at(class_start));
        } else if asserts {
            let top = self
                .imports
                .lexical_owners
                .first()
                .ok_or("missing assertion host")?;
            let enabled = Expr::Call(
                Some(Box::new(Expr::ClassLiteral(
                    Type::Object(top.clone()),
                    None,
                ))),
                "desiredAssertionStatus".into(),
                vec![],
                None,
                None,
            );
            class.fields.push(Field {
                offset: None,
                binary_signature: None,
                name: ASSERTIONS_DISABLED.into(),
                ty: Type::Boolean,
                flags: STATIC | FINAL | 0x1000,
                initializer: None,
                annotations: Default::default(),
                deprecated: false,
                constant: Default::default(),
            });
            static_init.insert(
                0,
                Stmt::InitStatic(
                    class.fields.len() - 1,
                    LocatedExpr::synthetic(Expr::Unary(
                        UnaryOp::Not,
                        Box::new(enabled),
                        OperatorSite::default(),
                    )),
                )
                .into(),
            );
        }
        if !static_init.is_empty()
            || class
                .fields
                .iter()
                .any(|f| f.flags & (STATIC | FINAL) == STATIC | FINAL)
        {
            class.methods.push(Method {
                deprecated: false,
                binary_metadata: None,
                source_span: None,
                parameter_annotations: Default::default(),
                annotations: Default::default(),
                binary_signature: None,
                override_site: None,
                exceptions: Default::default(),
                name: "<clinit>".into(),
                flags: STATIC,
                final_params: Names::default(),
                params: vec![],
                ret: Type::Void,
                body: static_init.into(),
            });
        }
        if class_strict {
            for method in &mut class.methods {
                // javac's Lower adds `$values` after MemberEnter set the class's strictfp.
                let lowered = method.flags & 0x1000 != 0 && method.name.starts_with("$values");
                if method.flags & ABSTRACT == 0 && !lowered {
                    method.flags |= STRICTFP;
                }
            }
        }
        self.strict_context = enclosing_strict;
        self.parameterized_context = enclosing_context;
        if let Some(sites) = &mut class.hierarchy_sites {
            sites.end = self.words[self.pos - 1].0;
        }
        let end = self.words[self.pos - 1].0;
        self.validate_type_annotations(first_use, class_depth, class_start, end);
        self.warnings
            .scope(&class.annotations, class_start..self.words[self.pos].0);
        self.generic_owners.pop();
        self.inner_depths.pop();
        self.class_order.pop();
        self.static_boundary = enclosing_boundary;
        Ok(class)
    }
    fn anchor_repeated_groups(&mut self, first: usize, pos: usize) {
        for group in &mut self.checks.repeated_groups[first..] {
            group.body_anchor.get_or_insert(pos);
        }
    }

    /// End of the current method body if it can be parsed later without affecting anything outside
    /// it. Classes affect naming and numbering, and annotations and `assert` also prevent deferral.
    /// This token-based estimate is checked by `Source::parse_bodies`.
    fn deferrable_body(&self, enum_constructor: bool) -> Option<usize> {
        if !self.source.defer_bodies
            || enum_constructor
            || self.in_local_class
            || self.block_depth != 0
            || self.initializer_depth != 0
            || !self.lambda_names.is_empty()
            || self.peek() != "{"
        {
            return None;
        }
        if let Some(end) = self.source.words.deferrable_block(self.pos) {
            return end;
        }
        let words = self.words;
        let mut depth = 0usize;
        let mut i = self.pos;
        loop {
            match words[i].1 {
                "{" => depth += 1,
                "}" => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(i + 1);
                    }
                }
                // `&` may introduce an intersection cast checked with the declarations.
                "" | "@" | "_" | "&" | "assert" | "interface" | "enum" | "record" => return None,
                "class" if words[i - 1].1 != "." => return None,
                "new" if words::anonymous_class(words, i) => return None,
                _ => {}
            }
            i += 1;
        }
    }

    fn member_block(&mut self) -> Result<Vec<Statement>> {
        let start = self.words[self.pos].0;
        let first = self.checks.repeated_groups.len();
        // javac's `TypeAnnotate` scans the body before attributing it.
        let body = self.with_annotation_anchor(Some(start), |p| {
            p.with_annotation_scan(Some(start + 1), Self::block)
        })?;
        self.anchor_repeated_groups(first, start);
        Ok(body)
    }

    fn record_constructor_body(&mut self) -> Result<(Vec<Statement>, bool)> {
        let outer = self.record_constructor.replace(RecordConstructor {
            class_depth: self.class_order.len(),
            lambda_depth: self.lambda_names.len(),
            first_is_this: None,
        });
        let body = self.member_block();
        let record = std::mem::replace(&mut self.record_constructor, outer).unwrap();
        let body = body?;
        let delegates = if self.source.compiler_release >= 22 {
            record.first_is_this == Some(true)
        } else {
            matches!(body.first().map(|s| &s.kind), Some(Stmt::This(_)))
        };
        Ok((body, delegates))
    }

    fn initializer_block(&mut self, is_static: bool) -> Result<Vec<Statement>> {
        let outer = self.initializer_lambda.replace(InitializerContext {
            is_static,
            outer_lambdas: self.lambda_names.len(),
            field: None,
        });
        let body = self.member_block()?;
        self.initializer_lambda = outer;
        Ok(body)
    }

    /// Before javac 24, classes in initializer lambdas were associated with `<clinit>` or the last
    /// constructor.
    fn enclosing_member(&self) -> Option<(String, String)> {
        self.enclosing_method.clone().or_else(|| {
            let init = self.initializer_lambda?;
            if self.source.compiler_release >= 24 || (self.in_local_class && init.field.is_some()) {
                return None;
            }
            (self.lambda_names.len() > init.outer_lambdas).then(|| {
                if init.is_static {
                    ("<clinit>".into(), "()V".into())
                } else {
                    ("<init>".into(), String::new())
                }
            })
        })
    }

    fn with_annotation_anchor<T>(
        &mut self,
        anchor: Option<usize>,
        parse: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        let previous = std::mem::replace(&mut self.annotation_anchor, anchor);
        let result = parse(self);
        self.annotation_anchor = previous;
        result
    }

    fn with_annotation_scan<T>(
        &mut self,
        anchor: Option<usize>,
        parse: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        let previous = std::mem::replace(&mut self.annotation_scan, anchor);
        let result = parse(self);
        self.annotation_scan = previous;
        result
    }

    fn expression_annotations(
        &mut self,
        annotations: &[Annotation],
        site: usize,
        dimensions: usize,
    ) {
        if let Some(scope) = self.annotation_scan {
            self.warnings
                .expression_annotations(annotations, scope, site, dimensions);
        }
    }

    fn block(&mut self) -> Result<Vec<Statement>> {
        self.block_depth += 1;
        let block = self.block_statements();
        self.block_depth -= 1;
        block
    }
    fn block_statements(&mut self) -> Result<Vec<Statement>> {
        if !self.take("{") {
            // javac's `block` goes on with the statements after `accept(LBRACE)`.
            if self.peek().is_empty() {
                return Err(self.expected(&["{"]));
            }
            let here = self.words[self.pos].0;
            self.set_error_end(here);
            self.report_syntax_error_at(
                self.previous_end(),
                here,
                DeclarationError::Expected(vec!["{".into()]),
            );
        }
        self.discard_doc_comments();
        self.with_local_type_scope(|parser| {
            let mut statements = parser.statement_pool.pop().unwrap_or_default();
            let mut last_error = None;
            while !parser.take("}") {
                if parser.peek().is_empty() {
                    return Err(parser.expected(&["}"]));
                }
                let more = parser.recovering_block_statement(&mut statements, &mut last_error)?;
                parser.discard_doc_comments();
                if !more {
                    break;
                }
            }
            let exact = exact(&mut statements);
            parser.statement_pool.push(statements);
            Ok(exact)
        })
    }

    fn with_local_type_scope<T>(
        &mut self,
        parse: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        let start = self.imports.local_types.len();
        let outer = std::mem::replace(&mut self.imports.local_scope, start);
        let result = parse(self);
        self.imports.local_types.truncate(start);
        self.imports.local_scope = outer;
        result
    }

    /// Parses a block statement with syntax recovery like javac's `blockStatements`. Returns
    /// `false` if parsing stalls where the previous error stopped. End the block there without
    /// reporting a missing `}`.
    pub(super) fn recovering_block_statement(
        &mut self,
        statements: &mut Vec<Statement>,
        last_error: &mut Option<usize>,
    ) -> Result<bool> {
        let start = self.pos;
        let Err(err) = self.block_statement(statements) else {
            // javac's `blockStatements` skips ahead after a statement that recovered in place.
            if *last_error == Some(self.pos) {
                return Ok(false);
            }
            if self
                .error_end
                .is_some_and(|end| self.words[self.pos].0 <= end)
            {
                self.skip_to_statement();
                *last_error = Some(self.pos);
            }
            return Ok(true);
        };
        if !self.recover_syntax_error() {
            return Err(err);
        }
        if self.pos > start {
            // javac recovers inside the statement and finishes reading it.
            self.skip_statement();
            return Ok(true);
        }
        if *last_error == Some(self.pos) {
            return Ok(false);
        }
        self.skip_to_statement();
        *last_error = Some(self.pos);
        Ok(true)
    }
    /// Reports a recoverable syntax error only past the previous error, like javac's
    /// `reportSyntaxError`. Recovery cannot proceed at EOF.
    fn recover_syntax_error(&mut self) -> bool {
        match self.syntax_error.take() {
            Some(error @ (_, _, DeclarationError::PrematureEof)) => {
                self.syntax_error = Some(error);
                false
            }
            Some((offset, lookahead, error)) => {
                self.set_error_end(lookahead);
                self.report_syntax_error_at(offset, lookahead, error);
                true
            }
            None => false,
        }
    }
    pub(super) fn report_syntax_error(&mut self, offset: usize, error: DeclarationError) {
        self.report_syntax_error_at(offset, self.words[self.pos].0, error);
    }
    fn report_syntax_error_at(&mut self, offset: usize, lookahead: usize, error: DeclarationError) {
        if self.syntax_error_end.is_none_or(|end| offset > end)
            && !self.source.lexer_suppresses(offset, lookahead)
        {
            self.syntax_error_end = Some(offset);
            self.declaration_errors.push((offset, error));
        }
    }
    /// javac's `setErrorEndPos`.
    fn set_error_end(&mut self, offset: usize) {
        if self.error_end.is_none_or(|end| offset > end) {
            self.error_end = Some(offset);
        }
    }
    fn resuming(&self) -> bool {
        self.resume_expression == Some(self.pos)
    }
    /// javac's `accept`: reports a missing token at the previous token's end and continues.
    fn accept(&mut self, token: &str) -> bool {
        if self.take(token) {
            return true;
        }
        let here = self.words[self.pos].0;
        self.set_error_end(here);
        let error = if self.peek().is_empty() {
            DeclarationError::PrematureEof
        } else {
            DeclarationError::Expected(vec![token.into()])
        };
        self.report_syntax_error_at(self.previous_end(), here, error);
        false
    }
    /// javac's `illegal()` in an expression: reports the token and yields an erroneous tree
    /// without consuming it.
    fn illegal_expression(&mut self) -> Expr {
        let start = self.words[self.pos].0;
        self.set_error_end(start);
        let error = if self.peek().is_empty() {
            DeclarationError::PrematureEof
        } else {
            DeclarationError::MissingExpression
        };
        self.report_syntax_error(start, error);
        Expr::erroneous(start)
    }
    fn skip_statement(&mut self) {
        let mut depth = 0usize;
        loop {
            match self.peek() {
                "" => return,
                "}" | "case" | "default" if depth == 0 => return,
                ";" if depth == 0 => {
                    self.pos += 1;
                    return;
                }
                "{" => depth += 1,
                "}" => depth -= 1,
                _ => {}
            }
            self.pos += 1;
        }
    }
    fn skip_to_statement(&mut self) {
        self.skip_to(RecoveryTarget::Statement);
    }
    fn skip_to(&mut self, target: RecoveryTarget) {
        loop {
            let token = self.peek();
            if token == ";" {
                self.pos += 1;
                return;
            }
            if token.is_empty()
                || target != RecoveryTarget::MethodBody && identifier(token)
                || primitive_keyword(token)
                || matches!(
                    token,
                    "public"
                        | "final"
                        | "abstract"
                        | "@"
                        | "class"
                        | "interface"
                        | "enum"
                        | "{"
                        | "}"
                        | "private"
                        | "protected"
                        | "static"
                        | "transient"
                        | "native"
                        | "volatile"
                        | "synchronized"
                        | "strictfp"
                        | "<"
                        | "void"
                        | "_"
                )
                || target == RecoveryTarget::Statement
                    && matches!(
                        token,
                        "case"
                            | "default"
                            | "if"
                            | "for"
                            | "while"
                            | "do"
                            | "try"
                            | "switch"
                            | "return"
                            | "throw"
                            | "break"
                            | "continue"
                            | "else"
                            | "finally"
                            | "catch"
                            | "this"
                            | "super"
                            | "new"
                            | "assert"
                    )
            {
                return;
            }
            self.pos += 1;
        }
    }
    fn statement_modifiers(
        &mut self,
        annotations: &mut annotations::ModifierAnnotations,
    ) -> Result<u16> {
        self.declaration_annotations(annotations)?;
        let mut flags = 0;
        loop {
            let flag = match self.peek() {
                "final" => FINAL,
                "abstract" => ABSTRACT,
                "strictfp" => STRICTFP,
                _ => break,
            };
            if flags & flag != 0
                || flag & (ABSTRACT | FINAL) != 0 && flags & (ABSTRACT | FINAL) != 0
            {
                return Err("conflicting local modifiers".into());
            }
            flags |= flag;
            self.pos += 1;
            self.declaration_annotations(annotations)?;
        }
        Ok(flags)
    }
    pub(super) fn block_statement(&mut self, statements: &mut Vec<Statement>) -> Result<()> {
        if self.release >= 17 {
            self.skip_local_sealing();
        }
        let offset = self.words[self.pos].0;
        let mut annotations = annotations::ModifierAnnotations::default();
        let anchor = self.annotation_anchor.map(|_| offset);
        let outer = std::mem::replace(&mut self.annotation_anchor, anchor);
        let modifiers = self.statement_modifiers(&mut annotations);
        self.annotation_anchor = outer;
        let flags = modifiers?;
        if matches!(self.peek(), "class" | "enum" | "interface")
            || self.record_declaration_start()
            || self.annotation_declaration()
        {
            if let Some(name) = self.local_class(offset, flags, annotations)? {
                statements.push(Stmt::LocalClass(name).at(offset));
            }
        } else if !annotations.parsed.is_empty() || flags != 0 {
            if flags & (ABSTRACT | STRICTFP) != 0 {
                return Err("invalid local variable modifier".into());
            }
            let local = self
                .local_after_modifiers(annotations.parsed, flags == FINAL, false)?
                .ok_or("expected local variable")?;
            let kind = self.local_declarations(local, false, offset)?;
            if self.peek().is_empty() {
                return Err(self.expected(&[";"]));
            }
            self.end_statement();
            self.cover_statement(offset, &kind, 1);
            statements.push(kind.at(offset));
        } else {
            statements.push(self.statement()?);
        }
        Ok(())
    }
    fn local_class(
        &mut self,
        start: usize,
        mut flags: u16,
        annotations: annotations::ModifierAnnotations,
    ) -> Result<Option<String>> {
        if self.release < 16 {
            let error = match self.peek() {
                "interface" => Some(DeclarationError::LocalInterface),
                // javac's `blockStatement` checks only an `enum` without modifiers.
                "enum" if self.words[self.pos].0 == start => Some(DeclarationError::LocalEnum),
                _ => None,
            };
            if let Some(error) = error {
                self.declaration_errors
                    .push((self.words[self.pos].0, error));
            }
        }
        let annotation = self.annotation_declaration();
        if annotation {
            self.declaration_errors.push((
                self.words[self.pos + 1].0,
                DeclarationError::LocalAnnotation,
            ));
        }
        let simple = self.words[self.pos + 1 + usize::from(annotation)]
            .1
            .to_owned();
        let host = self
            .imports
            .lexical_owners
            .last()
            .ok_or("missing enclosing class")?
            .clone();
        let owner_depth = self.imports.lexical_owners.len();
        let previous = self
            .imports
            .local_types
            .iter()
            .enumerate()
            .rev()
            .take_while(|(_, t)| t.owner_depth == owner_depth)
            .find(|(_, t)| t.simple == simple);
        let duplicate = previous.filter(|(i, _)| *i >= self.imports.local_scope);
        let binary = if let Some((_, previous)) = duplicate {
            previous.binary.clone()
        } else {
            let ordinal = 1 + self
                .generated
                .iter()
                .filter(|c| {
                    c.enclosing.as_ref() == Some(&host)
                        && c.local
                            .as_ref()
                            .is_some_and(|l| !l.is_duplicate() && l.name == simple)
                })
                .count();
            format!("{host}${ordinal}{simple}")
        };
        let name_conflict = previous.map(|(_, t)| {
            if duplicate.is_some() {
                LocalNameConflict::Duplicate
            } else {
                LocalNameConflict::Shadowed(t.binary.clone())
            }
        });
        let static_local = annotation || matches!(self.peek(), "record" | "enum" | "interface");
        let generic_outer = (!static_local
            && self.type_variables.values().any(|v| v.class_parameter))
        .then(|| self.words[self.pos + 2 + usize::from(annotation)].1 == "<");
        self.imports.local_types.push(LocalType {
            simple: simple.clone(),
            binary: binary.clone(),
            owner_depth,
            generic_outer,
        });
        let imports = self.imports.clone();
        let variables = self.type_variables.clone();
        let hidden = self.static_type_variables.len();
        if annotation || matches!(self.peek(), "record" | "enum" | "interface") {
            flags |= STATIC;
            self.static_type_variables
                .extend(self.type_variables.drain().map(|(name, _)| name));
        } else {
            // javac 22 and earlier make lambdas declaring a local class instance lambdas.
            for names in &mut self.lambda_names[self.class_lambdas..] {
                names.insert("<local class>".into());
            }
        }
        let enclosing_member = self.enclosing_member();
        let enclosing_method = self.enclosing_method.take();
        let initializer_lambda = self.initializer_lambda.take();
        let offset = self.words[self.pos + usize::from(annotation)].0;
        let mut class = self.type_header(Some(&host), Some(binary), flags, annotations)?;
        class.hierarchy_sites.as_mut().unwrap().start = start;
        class.member_name = None;
        class.local = Some(Box::new(LocalClass {
            name_conflict,
            initializer: initializer_lambda.map(|init| {
                if init.field.is_some() && self.lambda_names.len() > init.outer_lambdas {
                    LocalInitializer::Lambda {
                        is_static: init.is_static,
                    }
                } else if let Some(field) = init.field {
                    LocalInitializer::Field(field)
                } else {
                    LocalInitializer::Block {
                        is_static: init.is_static,
                    }
                }
            }),
            bindings: Default::default(),
            constants: Default::default(),
            has_outer: Default::default(),
            name: simple.clone(),
            enclosing_method: enclosing_member,
        }));
        let docs = self.save_doc_comments(Some(start), self.words[self.pos].0);
        let mut class = self.members(class, &simple)?;
        self.attach_doc_comments(docs, class.hierarchy_sites.as_ref().unwrap().declaration);
        class.deprecated = self.deprecated(
            start,
            &class.annotations,
            offset,
            self.words[self.pos - 1].0,
        );
        let deferred = (class.flags & STATIC == 0).then(|| class.name.clone());
        self.generated.push(class);
        self.enclosing_method = enclosing_method;
        self.initializer_lambda = initializer_lambda;
        self.type_variables = variables;
        self.static_type_variables.truncate(hidden);
        self.imports = imports;
        Ok(deferred)
    }

    pub(super) fn arm(&mut self) -> Result<Vec<Statement>> {
        if self.peek() == "{" {
            let offset = self.words[self.pos].0;
            let body = self.block()?;
            if body.is_empty() {
                return Ok(vec![]);
            }
            let block = Stmt::Block(body);
            self.cover_statement(offset, &block, 3);
            return Ok(vec![block.at(offset)]);
        }
        let stmt = self.statement()?;
        let first = match &stmt.kind {
            Stmt::Locals(locals) => locals.first().map(|s| &s.kind),
            kind => Some(kind),
        };
        if let Some(Stmt::Local(local, _)) = first {
            self.declaration_errors
                .push((local.name_offset, DeclarationError::VariableNotAllowed));
        }
        Ok(vec![stmt])
    }

    /// Parses a `catch` block after consuming `catch`.
    /// The least class the valid alternatives of a union type all extend.
    fn alternatives_lub(&self, alternatives: &[CatchType]) -> Result<Option<String>> {
        let mut chains = vec![];
        for alternative in alternatives.iter().filter(|a| !a.erroneous) {
            let mut chain = vec![alternative.name.clone()];
            while let Some(parent) = (self.lookup.superclass)(chain.last().unwrap())? {
                chain.push(parent);
            }
            chains.push(chain);
        }
        let Some((first, rest)) = chains.split_first() else {
            return Ok(None);
        };
        Ok(first
            .iter()
            .find(|class| rest.iter().all(|chain| chain.contains(class)))
            .cloned())
    }

    fn catch_clause(&mut self) -> Result<Catch> {
        let catch_offset = self.words[self.pos - 1].0;
        self.need("(")?;
        let modifier_issues = self.checks.enter_issues.len();
        let mut annotations = self.annotations()?;
        let explicit_final = self.take("final");
        self.extend_annotations(&mut annotations)?;
        let first_issue = self.checks.enter_issues.len();
        let catch_type = self.words[self.pos].0;
        let mut alternatives = vec![];
        // The single alternative's type and its deferred `checkClassType` error, since brackets
        // after the name make javac check the array type instead.
        let mut single = None;
        loop {
            let mut site = SupertypeSite::default();
            let start = self.pos;
            // javac's `term3` takes `void` as a type without dimensions; attribution rejects it.
            if self.take_void_parameter(self.words[start].0) {
                single = None;
                alternatives.push(CatchType {
                    name: "java/lang/Throwable".into(),
                    erroneous: true,
                    annotations: std::mem::take(&mut annotations),
                    offset: self.words[start].0,
                });
                if !self.take("|") {
                    break;
                }
                annotations = self.type_annotations(TypeTarget::Declared)?;
                continue;
            }
            let mut ty = match self.declared_prefix_at(&mut annotations, Some(&mut site), true) {
                Ok(ty) => ty,
                // javac's `parseType` leaves an illegal alternative to the parameter name.
                Err(_)
                    if !alternatives.is_empty()
                        && self.pos == start
                        && matches!(
                            self.syntax_error,
                            Some((_, _, DeclarationError::IllegalStartOfType))
                        )
                        && self.recover_syntax_error() =>
                {
                    break;
                }
                Err(error) => return Err(error),
            };
            if self.peek() == "[" {
                let (dimensions, _) = self.declared_dimensions(&mut vec![], DimensionMode::Type)?;
                ty = self.array_type(ty, dimensions, self.words[start].0);
            }
            self.scoping_annotations(start, &ty, &annotations, true)?;
            single = Some((ty.clone(), None));
            let mut erroneous = false;
            let name = match ty {
                Type::Object(name) => name,
                Type::Variable(variable, _) => {
                    self.invalid_type_use(site.offset, DeclarationError::ClassRequired(variable));
                    erroneous = self.peek() == "|" || !alternatives.is_empty();
                    "java/lang/Throwable".into()
                }
                Type::Parameterized(name, _) => name,
                ty => {
                    // javac's `checkClassType`, at `[` for an array type.
                    let tree = (start..self.pos)
                        .find(|&i| matches!(ty, Type::Array(_)) && self.words[i].1 == "[")
                        .unwrap_or(start);
                    let found = (self.lookup.print_type)(&ty);
                    let error = DeclarationError::InvalidSupertype(found);
                    if self.peek() == "|" || !alternatives.is_empty() {
                        self.invalid_type_use(self.words[tree].0, error);
                    } else if let Some((_, pending)) = &mut single {
                        *pending = Some((self.words[tree].0, error));
                    }
                    erroneous = true;
                    "java/lang/Throwable".into()
                }
            };
            alternatives.push(CatchType {
                name,
                erroneous,
                annotations,
                offset: site.offset,
            });
            if !self.take("|") {
                break;
            }
            annotations = self.type_annotations(TypeTarget::Declared)?;
        }
        if alternatives.len() > 1 {
            for issue in &mut self.checks.enter_issues[first_issue..] {
                issue.recover_union_alternative();
            }
            // javac's union type is the lub of its valid alternatives, the null type for none.
            if alternatives.iter().all(|a| a.erroneous) {
                let found = (self.lookup.print_type)(&Type::Null);
                self.invalid_type_use(catch_type, DeclarationError::InvalidSupertype(found));
            }
        }
        let readonly = explicit_final || alternatives.len() > 1;
        let name_offset = self.words[self.pos].0;
        let name = if self.peek() == ")" {
            self.expected_after_token(DeclarationError::MissingBindingName);
            format!("<error:{}>", self.pos)
        } else if !identifier(self.peek()) && self.peek() != "_" && !self.peek().is_empty() {
            let here = self.words[self.pos].0;
            self.set_error_end(here);
            let error = DeclarationError::Expected(vec!["<identifier>".into()]);
            self.report_syntax_error_at(self.previous_end(), here, error);
            format!("<error:{}>", self.pos)
        } else {
            self.binding_name()?
        };
        if alternatives.len() > 1
            && self.peek() == "["
            && !name.starts_with("<unnamed:")
            && !name.starts_with("<error:")
            && let Some(lub) = self.alternatives_lub(&alternatives)?
        {
            // javac checks the array of the union's lub as the parameter type.
            let bracket = self.words[self.pos].0;
            let (dimensions, _) = self.declared_dimensions(&mut vec![], DimensionMode::Type)?;
            let ty = self.array_type(Type::Object(lub), dimensions, bracket);
            let found = (self.lookup.print_type)(&ty);
            self.invalid_type_use(bracket, DeclarationError::InvalidSupertype(found));
            for alternative in &mut alternatives {
                alternative.erroneous = true;
                alternative.name = "java/lang/Throwable".into();
            }
        }
        if let Some((ty, mut pending)) = single.take().filter(|_| alternatives.len() == 1) {
            if self.peek() == "["
                && !name.starts_with("<unnamed:")
                && matches!(
                    ty,
                    Type::Object(_) | Type::Parameterized(..) | Type::Array(_)
                )
            {
                let bracket = self.words[self.pos].0;
                let (dimensions, _) = self.declared_dimensions(&mut vec![], DimensionMode::Type)?;
                let ty = self.array_type(ty, dimensions, bracket);
                let found = (self.lookup.print_type)(&ty);
                pending = Some((bracket, DeclarationError::InvalidSupertype(found)));
                alternatives[0].erroneous = true;
                alternatives[0].name = "java/lang/Throwable".into();
            }
            if let Some((offset, error)) = pending {
                self.invalid_type_use(offset, error);
            }
        }
        self.variable_annotations(&alternatives[0].annotations, &name, "PARAMETER", true);
        let type_offset = catch_type;
        self.local_variable_issues(modifier_issues, first_issue, type_offset, name_offset);
        if (name.starts_with("<unnamed:") || name.starts_with("<error:")) && self.peek() == "[" {
            self.declared_dimensions(&mut vec![], DimensionMode::Type)?;
        }
        if !self.take(")") {
            self.missing_list_separator(&[")"])?;
        }
        self.catch_writes.push((name.clone(), false));
        let body = self.block()?;
        let (_, reassigned) = self.catch_writes.pop().unwrap();
        Ok(Catch {
            name_offset,
            offset: catch_offset,
            alternatives,
            readonly,
            name,
            body,
            effectively_final: !reassigned,
        })
    }
    fn statement(&mut self) -> Result<Statement> {
        let offset = self.words[self.pos].0;
        let block = self.peek() == "{";
        let kind = self.statement_kind()?;
        self.cover_statement(offset, &kind, if block { 3 } else { 1 });
        Ok(kind.at(offset))
    }

    fn cover_statement(&mut self, start: usize, kind: &Stmt, flags: u16) {
        if self.checks.coverage_sites.is_none() {
            return;
        }
        let end = self.previous_end();
        let sites = self.checks.coverage_sites.as_mut().unwrap();
        if let Stmt::Locals(locals) = kind {
            for local in locals {
                if let Stmt::Local(local, _) = &local.kind
                    && let Some(site) = sites.get_mut(&local.name_offset)
                {
                    site.start = start;
                }
            }
        } else {
            sites.insert(start, unicode::CoverageSite { start, end, flags });
        }
    }

    fn flow_arm(&mut self) -> Result<Vec<Statement>> {
        let start = self.words[self.pos].0;
        let body = self.arm()?;
        if let Some(site) = self
            .checks
            .coverage_sites
            .as_mut()
            .and_then(|s| s.get_mut(&start))
        {
            site.flags |= 0x10;
        }
        Ok(body)
    }
    fn statement_kind(&mut self) -> Result<Stmt> {
        let orphan = match self.peek() {
            "else" => Some(DeclarationError::ElseWithoutIf),
            "finally" => Some(DeclarationError::FinallyWithoutTry),
            "catch" => Some(DeclarationError::CatchWithoutTry),
            _ => None,
        };
        if let Some(error) = orphan {
            // Like javac's `doRecover`, parse the rest and report this error after any nested
            // errors.
            let offset = self.words[self.pos].0;
            let error_end = self.syntax_error_end;
            let body = if self.take("catch") {
                self.catch_clause().map(|c| c.body)
            } else {
                self.pos += 1;
                self.arm()
            };
            let body = match body {
                Ok(body) => body,
                Err(err) if !self.recover_syntax_error() => return Err(err),
                Err(_) => {
                    self.skip_statement();
                    vec![]
                }
            };
            self.syntax_error_end = error_end;
            self.report_syntax_error(offset, error);
            return Ok(Stmt::Block(body));
        }
        if identifier(self.peek()) && self.words.get(self.pos + 1).is_some_and(|t| t.1 == ":") {
            let label = self.name()?;
            self.need(":")?;
            let loop_label = matches!(self.peek(), "for" | "while" | "do");
            return Ok(Stmt::Labeled(label, loop_label, self.arm()?));
        }
        if self.take("assert") {
            self.has_assertion = true;
            let condition = self.expr(0)?;
            let detail = if self.take(":") {
                Some(self.expr(0)?)
            } else {
                None
            };
            self.accept_semicolon()?;
            return Ok(Stmt::Assert(condition, detail));
        }
        if self.take(";") {
            return Ok(Stmt::Empty);
        }
        if self.take("synchronized") {
            self.need("(")?;
            let monitor = self.expr(0)?;
            self.need(")")?;
            return Ok(Stmt::Synchronized(monitor, self.block()?));
        }
        if self.peek() == "{" {
            return Ok(Stmt::Block(self.block()?));
        }
        let selector = self.words[self.pos].0;
        let constructor_types = if let Some(end) = self.type_arguments_end(self.pos)
            && matches!(self.words.get(end).map(|t| t.1), Some("super" | "this"))
            && self.words.get(end + 1).map(|t| t.1) == Some("(")
        {
            self.pos += 1;
            match self.invocation_types(TypeTarget::ConstructorInvocation) {
                Ok(types) => Some(Box::new(types)),
                // javac parses the rest as an expression statement.
                Err(_) if self.resuming() => None,
                Err(e) => return Err(e),
            }
        } else {
            None
        };
        if matches!(self.peek(), "super" | "this") && self.words[self.pos + 1].1 == "(" {
            let own = self.peek() == "this";
            self.pos += 1;
            let mut args = self.explicit_constructor_args(own, selector)?;
            args.constructor_types = constructor_types;
            self.accept_semicolon()?;
            return Ok(if own {
                Stmt::This(args)
            } else {
                Stmt::Super(None, args)
            });
        }
        if self.take("switch") {
            return Ok(Stmt::Switch(self.switch(false)?));
        }
        if self.peek() == "yield" && self.starts_yield_statement() {
            self.pos += 1;
            let start = self.words[self.pos].0;
            let value = if self.peek() == ";" {
                // Like javac, report the error and use an erroneous expression as the value.
                let offset = self.words[self.pos].0;
                self.declaration_errors
                    .push((offset, DeclarationError::ErroneousExpression));
                LocatedExpr {
                    expr: Expr::erroneous(offset),
                    offset: Some(offset),
                }
            } else {
                self.located_expr()?
            };
            let parenthesized = (self.last_group == Some((start, self.pos))).then_some(start);
            self.end_statement();
            return Ok(Stmt::Yield {
                value,
                parenthesized,
            });
        }
        if self.take("try") {
            let try_offset = self.words[self.pos - 1].0;
            let mut resources = vec![];
            let has_resource = self.take("(");
            if has_resource {
                loop {
                    let start = self.pos;
                    let mut local = self.local_declaration(true)?;
                    if let Some(decl) = &mut local
                        && self.peek() == "["
                        && let Some(ty) = decl.ty.take()
                    {
                        let (dims, _) =
                            self.declared_dimensions(&mut decl.annotations, DimensionMode::Type)?;
                        decl.ty = Some(self.array_type(ty, dims, decl.name_offset));
                    }
                    if local.is_none() && matches!(self.peek(), ";" | ")") {
                        if self.pos == start {
                            self.declaration_errors
                                .push((self.words[start].0, DeclarationError::MissingExpression));
                        }
                    } else {
                        let docs = if local.is_some() {
                            let docs = self.save_doc_comments(None, self.words[self.pos].0);
                            if self.peek() != "=" && !self.peek().is_empty() {
                                // javac's `variableDeclaratorRest` reports the missing
                                // initializer at the token and leaves the resource without one.
                                let here = self.words[self.pos].0;
                                self.set_error_end(here);
                                self.report_syntax_error(
                                    here,
                                    DeclarationError::Expected(vec!["=".into()]),
                                );
                            }
                            docs
                        } else {
                            None
                        };
                        let init_start = self.words[self.pos].0;
                        let (init, offset) = match &local {
                            Some(_) if !self.take("=") && !self.peek().is_empty() => {
                                (Expr::erroneous(init_start), init_start)
                            }
                            Some(decl) if self.peek() == "{" => {
                                let any = Type::Object("java/lang/Object".into()).array_of(1);
                                let ty = decl.ty.clone().unwrap_or(any);
                                (self.initializer(&ty)?, init_start)
                            }
                            _ => self.operand(0, ExpressionMode::Assignment)?,
                        };
                        if let Some(decl) = local {
                            self.attach_doc_comments(docs, decl.name_offset);
                            self.warnings
                                .scope(&decl.annotations, init_start..self.words[self.pos].0);
                            let offset = decl.name_offset;
                            resources.push((Some(decl), init, offset));
                        } else if matches!(init, Expr::Name(..) | Expr::Field(..))
                            && identifier(self.words[self.pos - 1].1)
                            || matches!(init, Expr::This(_) | Expr::EnclosingThis(..))
                        {
                            self.require_feature("var.in.try.with.resources", self.pos, 9);
                            resources.push((None, init, offset));
                        } else {
                            self.declaration_errors
                                .push((offset, DeclarationError::ResourceVariableExpected));
                        }
                    }
                    if !self.take(";") || self.peek() == ")" {
                        break;
                    }
                }
                if self.peek().is_empty() {
                    self.need(")")?;
                }
                self.accept(")");
            }
            let mut body = self.block()?;
            for (local, init, offset) in resources.into_iter().rev() {
                let site = ResourceSite {
                    variable: offset,
                    statement: try_offset,
                    body_end: self.words[self.pos - 1].0,
                };
                body = vec![Stmt::Resource(local.map(Box::new), init, body, site).into()];
            }
            let mut catches = vec![];
            while self.take("catch") {
                catches.push(self.catch_clause()?);
            }
            if !catches.is_empty() {
                body = vec![Stmt::Try(body, catches).into()];
            } else if !has_resource && self.peek() != "finally" {
                self.declaration_errors
                    .push((try_offset, DeclarationError::PlainTry));
            }
            return if self.take("finally") {
                let cleanup = self.block()?;
                Ok(Stmt::Finally(body, cleanup, self.words[self.pos - 1].0))
            } else {
                Ok(Stmt::Block(body))
            };
        }
        if self.take("throw") {
            let exception = self.expr(0)?;
            self.accept_semicolon()?;
            return Ok(Stmt::Throw(exception));
        }
        if self.take("for") {
            self.need("(")?;
            let mut scoped = vec![];
            let start = self.words[self.pos].0;
            if let Some(local) = self.local_declaration(false)? {
                let declaration = self.local_declarations(local, true, start)?;
                if matches!(declaration, Stmt::ForEach(..)) {
                    return Ok(declaration);
                }
                scoped.push(declaration.into());
            } else if self.peek() != ";" {
                scoped.extend(self.statement_expressions()?);
            }
            self.need(";")?;
            let condition = if self.peek() == ";" {
                None
            } else {
                Some(self.expr(0)?)
            };
            self.need(";")?;
            let updates = if self.peek() == ")" {
                vec![]
            } else {
                self.statement_expressions()?
            };
            self.need(")")?;
            let body_offset = self.words[self.pos].0;
            let lp = Stmt::Loop(condition, self.flow_arm()?, updates, body_offset);
            scoped.push(lp.into());
            return Ok(Stmt::For(scoped));
        }
        if self.take("do") {
            let body = self.flow_arm()?;
            self.need("while")?;
            self.need("(")?;
            let condition = self.expr(0)?;
            self.need(")")?;
            self.accept_semicolon()?;
            return Ok(Stmt::DoWhile(body, condition));
        }
        if matches!(self.peek(), "if" | "while") {
            let is_loop = self.peek() == "while";
            self.pos += 1;
            self.need("(")?;
            let condition = self.expr(0)?;
            let closed = self.take(")");
            if !closed {
                self.report_syntax_error(self.previous_end(), DeclarationError::ConditionEnd);
            }
            let body_offset = self.words[self.pos].0;
            let empty = self.peek() == ";";
            let yes = match self.flow_arm() {
                Ok(body) => body,
                Err(_) if !closed && self.recover_syntax_error() => {
                    self.skip_to_statement();
                    vec![]
                }
                Err(error) => return Err(error),
            };
            if is_loop {
                return Ok(Stmt::Loop(Some(condition), yes, vec![], body_offset));
            }
            if empty && self.peek() != "else" {
                self.warnings.events.push(crate::lint::Warning {
                    offset: body_offset,
                    kind: crate::lint::WarningKind::EmptyIf,
                });
            }
            let has_else = self.take("else");
            let no = if has_else { self.flow_arm()? } else { vec![] };
            return Ok(Stmt::If(condition, yes, no, has_else));
        }
        if matches!(self.peek(), "continue" | "break") {
            let is_break = self.peek() == "break";
            self.pos += 1;
            // javac takes a label only from an identifier, then `accept(SEMI)`.
            let label = if identifier(self.peek()) || matches!(self.peek(), "_" | "assert" | "enum")
            {
                Some(self.name()?)
            } else {
                None
            };
            if self.peek().is_empty() {
                self.need(";")?;
            }
            self.end_statement();
            return Ok(if is_break {
                Stmt::Break(label)
            } else {
                Stmt::Continue(label)
            });
        }
        if self.take("return") {
            let start = self.words[self.pos].0;
            let value = if self.peek() == ";" {
                None
            } else {
                Some(self.located_expr()?)
            };
            let parenthesized = (self.last_group == Some((start, self.pos))).then_some(start);
            self.end_statement();
            return Ok(Stmt::Return {
                value,
                parenthesized,
            });
        }
        if self.peek() == "void" && identifier(self.words[self.pos + 1].1) {
            // javac parses `void` as an erroneous expression, then as the type of a local
            // variable declaration.
            let at = self.words[self.pos].0;
            self.set_error_end(at);
            self.report_syntax_error(at, DeclarationError::MissingExpression);
            self.pos += 1;
            loop {
                self.pos += 1;
                while self.peek() == "[" && self.words[self.pos + 1].1 == "]" {
                    self.pos += 2;
                }
                if self.take("=") {
                    self.located_expr()?;
                }
                if !(self.peek() == "," && identifier(self.words[self.pos + 1].1)) {
                    break;
                }
                self.pos += 1;
            }
            self.end_statement();
            return Ok(Stmt::Eval(Expr::erroneous(at)));
        }
        if let Some((tree, end)) = self.generic_type_statement() {
            self.pos = end;
            self.declaration_errors
                .push((tree, DeclarationError::NotStatement(self.words[end].0)));
            self.end_statement();
            return Ok(Stmt::Eval(Expr::erroneous(tree)));
        }
        let start = self.pos;
        let stmt = match self.local_declaration(false) {
            Ok(Some(local)) => self.local_declarations(local, false, self.words[start].0)?,
            Ok(None) => self.parse_statement_expression()?,
            Err(_)
                if self.recover_primitive_type_statement(start)
                    || self.recover_reference_type_statement(start) =>
            {
                return Ok(Stmt::Eval(Expr::erroneous(self.words[start].0)));
            }
            Err(err) => return Err(err),
        };
        if matches!(stmt, Stmt::Local(..) | Stmt::Locals(_)) && self.peek() != ";" {
            self.report_syntax_error(self.previous_end(), DeclarationError::MissingSemicolon);
            self.skip_to_statement();
        } else {
            self.end_statement();
        }
        Ok(stmt)
    }
    fn recover_primitive_type_statement(&mut self, start: usize) -> bool {
        if !primitive_keyword(self.words[start].1)
            || !matches!(&self.syntax_error, Some((_, _, DeclarationError::Expected(tokens))) if tokens == &["<identifier>"])
        {
            return false;
        }
        let Some(end) = self.skip_type(start) else {
            return false;
        };
        let bracket = self.after_annotations(end);
        let unclosed = self.words[bracket].1 == "[" && self.pos == bracket + 1;
        if self.pos != end && !unclosed {
            return false;
        }
        self.syntax_error = None;
        let first = self.after_annotations(start + 1);
        let site = if self.words[first].1 == "[" {
            first
        } else {
            start
        };
        self.declaration_errors.push((
            self.words[site].0,
            DeclarationError::NotStatement(self.words[self.pos].0),
        ));
        if unclosed {
            self.skip_to_statement();
        } else {
            self.end_statement();
        }
        true
    }
    /// javac's `blockStatement` takes a type without a declarator name after it as an
    /// expression statement, which is not a statement. javac's log drops that error at the
    /// position of an earlier one inside the type.
    fn recover_reference_type_statement(&mut self, start: usize) -> bool {
        let here = self.words[self.pos].0;
        if !identifier(self.words[start].1) || self.peek().is_empty() {
            return false;
        }
        let name_end = self.end_of_name_at(start);
        // javac's `typeArguments` leaves an illegal argument for `blockStatement` to skip.
        let type_arguments = self.words[name_end].1 == "<"
            && matches!(&self.syntax_error, Some((_, lookahead, error))
            if *lookahead == here && match error {
                DeclarationError::IllegalStartOfType => true,
                DeclarationError::Expected(tokens) => tokens == &[">", ","],
                _ => false,
            });
        if !type_arguments
            && !matches!(&self.syntax_error, Some((_, lookahead, DeclarationError::Expected(tokens)))
                if tokens == &["<identifier>"] && *lookahead == here)
        {
            return false;
        }
        if type_arguments {
            let error = self.syntax_error.as_ref().map_or(here, |e| e.0);
            self.recover_syntax_error();
            // `a<b[]` continues as an array type at `[`.
            let bracket = self.words.binary_search_by_key(&error, |w| w.0).ok();
            let tree =
                if bracket.is_some_and(|i| self.words[i].1 == "[" && self.words[i + 1].1 == "]") {
                    error
                } else {
                    self.words[name_end].0
                };
            if !self.declaration_errors.iter().any(|e| e.0 == tree) {
                self.declaration_errors
                    .push((tree, DeclarationError::NotStatement(here)));
            }
        } else {
            self.syntax_error = None;
            // An annotated array type starts at its first annotation.
            let annotated = (start..self.pos).find(|&i| {
                self.words[i].1 == "@" && self.words[self.after_annotations(i)].1 == "["
            });
            let tree = match annotated {
                Some(i) if self.type_tree_position(start, self.pos, true) > self.words[i].0 => {
                    self.words[i].0
                }
                _ => self.type_tree_position(start, self.pos, true),
            };
            // An array type after an error in its type arguments is at the `[`.
            let error_at = |offset: usize| self.declaration_errors.iter().any(|e| e.0 == offset);
            let array_error =
                (start..self.pos).any(|i| self.words[i].1 == "[" && error_at(self.words[i].0));
            if !error_at(tree) && !array_error {
                self.declaration_errors
                    .push((tree, DeclarationError::NotStatement(here)));
            }
        }
        self.end_statement();
        true
    }
    fn starts_yield_statement(&self) -> bool {
        if !self.allow_yield_statement {
            return false;
        }
        let tail = &self.words[self.pos + 1..];
        let next = tail[0].1;
        match next {
            "(" => {
                if self
                    .skip_type(self.pos + 2)
                    .is_some_and(|end| self.words[end].1 == ")")
                {
                    return true;
                }
                let mut depth = 0;
                let mut comma = false;
                for (i, (_, token)) in tail.iter().enumerate() {
                    match *token {
                        "(" => depth += 1,
                        ")" => {
                            depth -= 1;
                            if depth == 0 {
                                return (!comma && i != 1)
                                    || tail.get(i + 1).is_some_and(|t| t.1 == "->");
                            }
                        }
                        "," if depth == 1 => comma = true,
                        _ => {}
                    }
                }
                true
            }
            "++" | "--" => tail.get(1).is_none_or(|t| t.1 != ";"),
            ";" | "+" | "-" | "!" | "~" | "new" | "switch" | "this" | "super" | "true"
            | "false" | "null" => true,
            _ => {
                identifier(next)
                    || primitive_keyword(next) && self.class_literal_suffix(self.pos + 2)
                    || numbers::is_literal(next)
                    || next.starts_with(['"', char::from(39)])
            }
        }
    }

    fn class_literal_suffix(&self, mut i: usize) -> bool {
        while matches!(self.words.get(i..), Some([(_, "["), (_, "]"), ..])) {
            i += 2;
        }
        matches!(self.words.get(i..), Some([(_, "."), (_, "class"), ..]))
    }

    fn local_declaration_start(&self) -> bool {
        let end = self.annotated_name_end(self.end_of_name());
        if self.class_literal_suffix(end) {
            return false;
        }
        let after = &self.words[end..];
        if after[0].1 == "@" && self.annotated_index(end) {
            return false;
        }
        matches!(
            self.peek(),
            "int" | "byte" | "short" | "char" | "boolean" | "long" | "double" | "float"
        ) || identifier(self.peek())
            && (matches!(after, [(_, "["), (_, "]"), ..] | [(_, "@"), ..])
                || matches!(after, [(at, "<"), (next, second), ..] if !(*second == "<" && *next == at + 1))
                || after[0].1 == "_"
                || identifier(after[0].1))
    }
    /// A parameterized type that javac's `term(EXPR | TYPE)` parses as a statement without a
    /// declarator name after it: its tree position and end.
    fn generic_type_statement(&self) -> Option<(usize, usize)> {
        let word = |i: usize| self.words.get(i).map_or("", |w| w.1);
        if !identifier(self.peek()) {
            return None;
        }
        let name_end = self.end_of_name();
        let mut tree = None;
        let mut i = name_end;
        while let Some(after) = self.type_arguments_end(i) {
            tree = Some(self.words[i].0);
            i = after;
            while word(i) == "." && identifier(word(i + 1)) {
                tree = Some(self.words[i].0);
                i += 2;
            }
        }
        let tree = tree?;
        let (type_end, end) = self.type_expression_end(name_end);
        if type_end != i || identifier(word(end)) || matches!(word(end), "_" | "." | "@") {
            return None;
        }
        Some((
            if end > type_end {
                self.words[type_end].0
            } else {
                tree
            },
            end,
        ))
    }
    /// End of a qualified name with type annotations (`a.@A B.C`) starting at `i`.
    fn annotated_name_end(&self, mut i: usize) -> usize {
        let word = |i: usize| self.words.get(i).map_or("", |w| w.1);
        while word(i) == "." && word(i + 1) == "@" {
            let mut j = self.after_annotations(i + 1);
            if !identifier(word(j)) {
                return i;
            }
            j += 1;
            while word(j) == "." && identifier(word(j + 1)) {
                j += 2;
            }
            i = j;
        }
        i
    }
    fn annotated_index(&self, start: usize) -> bool {
        matches!(self.words.get(self.after_annotations(start)..), Some([(_, "["), (_, next), ..]) if *next != "]")
    }
    /// First word after the annotations starting at `i`.
    fn after_annotations(&self, mut i: usize) -> usize {
        let word = |i: usize| self.words.get(i).map_or("", |w| w.1);
        while word(i) == "@" && word(i + 1) != "interface" {
            i += 2;
            while word(i) == "." && identifier(word(i + 1)) {
                i += 2;
            }
            if word(i) == "(" {
                let mut depth = 0usize;
                while !word(i).is_empty() {
                    match word(i) {
                        "(" => depth += 1,
                        ")" => depth -= 1,
                        _ => {}
                    }
                    i += 1;
                    if depth == 0 {
                        break;
                    }
                }
            }
        }
        i
    }
    fn local_declaration(&mut self, resource: bool) -> Result<Option<LocalDecl>> {
        let anchor = self.annotation_anchor.map(|_| self.words[self.pos].0);
        self.with_annotation_anchor(anchor, |p| {
            let mut annotations = p.annotations()?;
            let readonly = p.take("final");
            if readonly {
                p.extend_annotations(&mut annotations)?;
            }
            p.local_after_modifiers(annotations, readonly, resource)
        })
    }
    fn local_after_modifiers(
        &mut self,
        annotations: Vec<Annotation>,
        readonly: bool,
        resource: bool,
    ) -> Result<Option<LocalDecl>> {
        let issues = self.checks.enter_issues.len();
        let local = self.local_variable(annotations, readonly, resource)?;
        if let Some(decl) = &local
            && let Some(modifiers) = self.local_issues
        {
            self.local_variable_issues(modifiers, issues, decl.type_offset, decl.name_offset);
        }
        Ok(local)
    }
    /// javac attributes a variable declaration in a body when it reaches it, the type before the
    /// modifiers, after the `TypeAnnotate` scan of the member.
    pub(super) fn local_variable_issues(
        &mut self,
        modifiers: usize,
        type_issues: usize,
        type_offset: usize,
        name_offset: usize,
    ) {
        if self.annotation_anchor.is_some() {
            for (i, issue) in self
                .checks
                .enter_issues
                .iter_mut()
                .enumerate()
                .skip(modifiers)
            {
                if issue.phase == missing::Phase::Body && issue.is_annotation() {
                    issue.anchor = Some(if i < type_issues {
                        name_offset - 1
                    } else {
                        type_offset
                    });
                }
            }
        }
        self.issues_first(modifiers, type_issues);
    }
    /// Anchors the body annotation issues from `start` on, see `EnterIssue::anchor`.
    fn anchor_issues(&mut self, start: usize, anchor: Option<usize>) {
        if let Some(anchor) = anchor {
            for issue in self.checks.enter_issues.iter_mut().skip(start) {
                if issue.phase == missing::Phase::Body && issue.is_annotation() {
                    issue.anchor = Some(anchor);
                }
            }
        }
    }
    fn local_variable(
        &mut self,
        mut annotations: Vec<Annotation>,
        readonly: bool,
        resource: bool,
    ) -> Result<Option<LocalDecl>> {
        let type_start = self.words[self.pos].0;
        let type_token = self.pos;
        let issues = self.checks.enter_issues.len();
        let warnings = self.warnings.events.len();
        let yield_warnings = self.checks.parse_warnings.len();
        let var = self.release >= 10 && self.peek() == "var";
        let ty = if var
            && self
                .words
                .get(self.pos + 1)
                .is_some_and(|t| identifier(t.1) || t.1 == "_")
        {
            self.pos += 1;
            None
        } else if var
            && matches!(self.words[self.pos + 1].1, "[" | "@")
            && (!annotations.is_empty() || readonly || self.local_declaration_start())
        {
            let var = self.pos;
            self.pos += 1;
            self.var_dimensions(var, &mut annotations)?;
            None
        } else if !annotations.is_empty() || readonly || self.local_declaration_start() {
            self.restricted_names = RestrictedNames::Name;
            let ty = self.locate_type_arguments(None, |p| {
                if annotations.is_empty() && !readonly {
                    p.declared_value_type(&mut annotations, true, None, DimensionMode::ExprOrType)
                } else {
                    p.declared_type(&mut annotations, TypeTarget::Declared)
                }
            });
            self.restricted_names = RestrictedNames::Tree;
            Some(ty?)
        } else {
            return Ok(None);
        };
        if let Some(ty) = &ty {
            self.scoping_annotations(type_token, ty, &annotations, true)?;
        }
        if resource && matches!(self.peek(), ";" | ")") {
            self.expected_after_token(DeclarationError::MissingIdentifier);
            return Ok(None);
        }
        // javac attributes a local variable's type before its modifiers.
        let modifier_issues = annotations
            .iter()
            .filter_map(|a| a.offset)
            .min()
            .filter(|&first| first < type_start)
            .map_or(issues, |first| {
                issues
                    - self.checks.enter_issues[..issues]
                        .iter()
                        .rev()
                        .take_while(|i| i.offset >= first)
                        .count()
            });
        self.local_issues = Some(modifier_issues);
        let modified = !resource && (readonly || !annotations.is_empty());
        if modified && ty.is_some() && self.peek() == "." && !identifier(self.words[self.pos + 1].1)
        {
            // javac's `term3` in type mode takes the `.` before looking for the name.
            self.pos += 1;
        }
        let name = match self.binding_name() {
            Ok(name) => name,
            // With modifiers javac declares a variable and continues after `ident()`.
            Err(_) if modified && !self.peek().is_empty() && self.recover_syntax_error() => {
                format!("<error:{}>", self.pos)
            }
            Err(err) => return Err(err),
        };
        let name_offset = self.words[self.pos - 1].0;
        if let Some(first) = annotations.iter().filter_map(|a| a.offset).min()
            && first < type_start
        {
            self.warnings.deferred_type_uses.extend([
                Deferral::new(type_start..name_offset, first, 0),
                Deferral::new(first..type_start, first, 1),
            ]);
        }
        // Before Java 10, javac warns about the type `var` at the local variable's name.
        for warning in &mut self.warnings.events[warnings..] {
            if warning.offset == type_start
                && matches!(&warning.kind, crate::lint::WarningKind::RestrictedType(n) if n == "var")
            {
                warning.offset = name_offset;
            }
        }
        for (offset, warning) in &mut self.checks.parse_warnings[yield_warnings..] {
            if *offset == type_start && matches!(warning, crate::lint::ParseWarning::YieldTypeName)
            {
                *offset = name_offset;
            }
        }
        self.warnings
            .scope(&annotations, type_start..self.words[self.pos].0);
        // Attr gives a `var` for-each variable a synthetic type tree before its annotations.
        let typed = ty.is_some() || self.peek() == ":";
        self.variable_annotations(&annotations, &name, "LOCAL_VARIABLE", typed);
        let erroneous_type = !resource && self.recover_local_type(type_token, modifier_issues);
        let identity_span = (self.warnings.check_identity
            && ty
                .as_ref()
                .is_none_or(crate::lint::identity::may_require_identity))
        .then(|| {
            let offset = if ty.is_some() {
                self.type_tree_position(type_token, self.pos - 1, true)
            } else {
                type_start
            };
            offset..self.words[self.pos].0
        });
        Ok(Some(LocalDecl {
            type_offset: type_start,
            identity_span,
            erroneous_type,
            name_in_initializer: false,
            name_offset,
            annotations,
            name,
            ty: if erroneous_type {
                Some(Type::Object("java/lang/Object".into()))
            } else {
                ty
            },
            readonly,
        }))
    }
    fn recover_local_type(&mut self, type_token: usize, first_issue: usize) -> bool {
        if self.checks.enter_issues.len() == first_issue {
            return false;
        }
        // Any missing type up to the variable's name, type arguments included.
        let end = self.words[self.end_of_name_at(type_token)]
            .0
            .max(self.words[self.pos - 1].0);
        let mut erroneous = false;
        for issue in &mut self.checks.enter_issues[first_issue..] {
            erroneous |= issue.recover_local_type(end);
        }
        erroneous
    }
    /// Dimensions on a `var` local. javac rejects them only when they lack type annotations.
    fn var_dimensions(&mut self, var: usize, annotations: &mut Vec<Annotation>) -> Result<()> {
        let before = annotations.len();
        self.declared_dimensions(annotations, DimensionMode::Type)?;
        if annotations.len() == before {
            self.var_type_error(var, RestrictedUse::Array);
        }
        Ok(())
    }
    fn local_declarations(
        &mut self,
        base: LocalDecl,
        for_loop: bool,
        start: usize,
    ) -> Result<Stmt> {
        let mut locals = Vec::with_capacity(1);
        if !for_loop {
            self.local_type_doc_comments(start, base.name_offset);
        }
        let mut local = base.clone();
        let local_issues = self.local_issues.take();
        let var = base.ty.is_none().then(|| {
            self.words
                .partition_point(|&(offset, _)| offset < base.name_offset)
                - 1
        });
        loop {
            if matches!(self.peek(), "[" | "@") {
                if let Some(ty) = local.ty.take() {
                    let site = self.words[self.pos - 1].0;
                    let dimension_issues = self.checks.enter_issues.len();
                    let mode = if locals.is_empty() {
                        DimensionMode::Type
                    } else {
                        DimensionMode::LaterDeclarator
                    };
                    let anchor = self.annotation_anchor.map(|_| local.type_offset);
                    let (dims, _) = self.with_annotation_anchor(anchor, |p| {
                        p.declared_dimensions(&mut local.annotations, mode)
                    })?;
                    self.anchor_issues(dimension_issues, anchor);
                    if let Some(start) = local_issues.filter(|_| locals.is_empty()) {
                        self.issues_first(start, dimension_issues);
                    }
                    local.ty = Some(self.array_type(ty, dims, site));
                } else {
                    self.var_dimensions(var.unwrap(), &mut local.annotations)?;
                }
            }
            let docs = self.save_doc_comments(None, self.words[self.pos].0);
            self.anchor_variable_groups(&local.annotations, local.name_offset);
            if for_loop && locals.is_empty() && self.take(":") {
                self.attach_doc_comments(docs, local.name_offset);
                let declared = self.checks.enter_issues.len();
                let iterable = self.located_expr()?;
                self.need(")")?;
                // javac's `visitForeachLoop` attributes the expression before the variable.
                let anchor = self.words[self.pos - 1].0;
                for issue in &mut self.checks.enter_issues[..declared] {
                    if issue.phase == missing::Phase::Body
                        && issue.anchor.is_none()
                        && (local.type_offset..local.name_offset).contains(&issue.offset)
                    {
                        issue.anchor = Some(anchor);
                    }
                }
                return Ok(Stmt::ForEach(local.into(), iterable, self.flow_arm()?));
            }
            let begin = self.words[self.pos].0;
            if self.peek() != "="
                && local.name.starts_with("<unnamed:")
                && self.release >= self.source.compiler_release.min(22)
            {
                self.report_syntax_error(
                    self.words[self.pos].0,
                    DeclarationError::MissingUnnamedInitializer,
                );
            }
            let anchor = if locals.is_empty() {
                start
            } else {
                local.name_offset
            };
            let init_issues = self.checks.enter_issues.len();
            let init =
                self.with_annotation_scan(Some(anchor), |p| p.local_initializer(&mut local))?;
            // Attr skips a method reference whose target type is erroneous.
            if local.erroneous_type
                && init.as_ref().is_some_and(|i| {
                    matches!(
                        i.expr,
                        Expr::ArrayConstructor(..) | Expr::MethodReference(..)
                    )
                })
            {
                let mut index = 0;
                self.checks.enter_issues.retain(|issue| {
                    index += 1;
                    index <= init_issues || issue.phase != missing::Phase::Body
                });
            }
            self.attach_doc_comments(docs, local.name_offset);
            if let Some(span) = &mut local.identity_span {
                span.end = self.words[self.pos].0;
            }
            if local.ty.is_none() {
                if locals.is_empty() && self.peek() != "," {
                    self.warnings
                        .scope(&local.annotations, begin..self.words[self.pos].0);
                    return Ok(Stmt::Local(local.into(), init));
                }
                if let Some(var) = var.filter(|_| locals.is_empty()) {
                    self.var_type_error(var, RestrictedUse::Compound);
                }
            }
            self.warnings
                .scope(&local.annotations, begin..self.words[self.pos].0);
            if let Some(sites) = self.checks.coverage_sites.as_mut() {
                let (pos, token) = self.words[self.pos];
                let start = local.name_offset;
                sites.insert(
                    start,
                    unicode::CoverageSite {
                        start,
                        end: pos + token.len(),
                        flags: 1,
                    },
                );
            }
            locals.push(Stmt::Local(local.into(), init).into());
            if !self.take(",") {
                return Ok(Stmt::Locals(locals));
            }
            self.copy_type_arguments(base.name_offset, self.words[self.pos].0);
            let name_offset = self.words[self.pos].0;
            let name = match self.binding_name() {
                Ok(name) => name,
                // javac's `ident()` reports the name and the declarator goes on.
                Err(_) if self.recover_syntax_error() => format!("<error:{}>", self.pos),
                Err(error) => return Err(error),
            };
            local = LocalDecl {
                name_offset,
                name,
                ..base.clone()
            };
        }
    }
    fn local_initializer(&mut self, local: &mut LocalDecl) -> Result<Option<LocatedExpr>> {
        if !self.take("=") {
            return Ok(None);
        }
        if let Some(ty) = &local.ty {
            self.local_initializers
                .push((std::mem::take(&mut local.name), false));
            let value = if local.erroneous_type && self.peek() == "{" {
                self.located_initializer(&ty.clone().array_of(1))
            } else {
                self.located_initializer(ty)
            };
            (local.name, local.name_in_initializer) = self.local_initializers.pop().unwrap();
            value.map(Some)
        } else if self.peek() == "{" {
            let any = Type::Object("java/lang/Object".into()).array_of(1);
            self.located_initializer(&any).map(Some)
        } else {
            self.located_expr().map(Some)
        }
    }

    fn located_initializer(&mut self, ty: &Type) -> Result<LocatedExpr> {
        if self.peek() == "{" {
            let offset = Some(self.words[self.pos].0);
            Ok(LocatedExpr {
                expr: self.initializer(ty)?,
                offset,
            })
        } else {
            self.located_expr()
        }
    }
    fn initializer(&mut self, ty: &Type) -> Result<Expr> {
        if self.peek() == "{" {
            self.array_initializer(ty.clone(), vec![], self.words[self.pos].0, false)
        } else {
            self.expr(0)
        }
    }
    fn statement_expressions(&mut self) -> Result<Vec<Statement>> {
        let mut exprs = vec![];
        loop {
            let pos = self.words[self.pos].0;
            exprs.push(self.parse_statement_expression()?.at(pos));
            if !self.take(",") {
                return Ok(exprs);
            }
        }
    }
    /// javac's `accept(SEMI)`, which cannot recover at the end of input.
    fn accept_semicolon(&mut self) -> Result<()> {
        if self.peek().is_empty() {
            return self.need(";");
        }
        self.end_statement();
        Ok(())
    }
    fn end_statement(&mut self) {
        if !self.take(";") {
            let here = self.words[self.pos].0;
            self.set_error_end(here);
            self.report_syntax_error_at(
                self.previous_end(),
                here,
                DeclarationError::MissingSemicolon,
            );
            self.take(":");
        }
    }

    fn parse_statement_expression(&mut self) -> Result<Stmt> {
        let start = self.words[self.pos].0;
        let mut offset = start;
        let enclosing = self.statement_start.replace(start);
        let expr = self.expr_at(0, &mut offset);
        self.statement_start = enclosing;
        let expr = expr?;
        let grouped = self.last_group == Some((start, self.pos));
        if grouped || !expr.statement_expression() {
            self.declaration_errors.push((
                if grouped { start } else { offset },
                DeclarationError::NotStatement(self.words[self.pos].0),
            ));
            return Ok(Stmt::Eval(Expr::erroneous(offset)));
        }
        Ok(match expr {
            Expr::Assign(lhs, rhs, _) => Stmt::Assign(*lhs, *rhs),
            Expr::ConstructorInvocation(ConstructorReceiver::Super(base), args) => {
                Stmt::Super(base.map(|e| *e), *args)
            }
            Expr::ConstructorInvocation(ConstructorReceiver::This, args) => Stmt::This(*args),
            other => Stmt::Eval(other),
        })
    }
    /// javac's `accept` for a list's closing token.
    fn missing_list_separator(&mut self, expected: &[&str]) -> Result<()> {
        if self.peek().is_empty() {
            return Err(self.expected(expected));
        }
        let here = self.words[self.pos].0;
        self.set_error_end(here);
        let error = DeclarationError::Expected(expected.iter().map(|t| t.to_string()).collect());
        self.report_syntax_error_at(self.previous_end(), here, error);
        Ok(())
    }

    fn array_initializer(
        &mut self,
        ty: Type,
        annotations: Vec<Annotation>,
        offset: usize,
        explicit: bool,
    ) -> Result<Expr> {
        // javac reports a non-array type during attribution.
        let element = match &ty {
            Type::Array(element) => (**element).clone(),
            other => other.clone(),
        };
        self.need("{")?;
        self.skip_empty_list_comma(&["}"]);
        let mut values = vec![];
        let mut starts = vec![];
        while !self.take("}") {
            let mut at = self.words[self.pos].0;
            let value = if self.peek() == "{" {
                self.array_initializer(element.clone(), vec![], at, false)?
            } else {
                self.expr_at(0, &mut at)?
            };
            starts.push(at);
            values.push(value);
            if self.take("}") {
                break;
            }
            if !self.take(",") {
                self.missing_list_separator(&["}"])?;
                break;
            }
        }
        if matches!(ty, Type::Array(_)) && self.imports.generic_array(&ty) {
            self.invalid_type_use(offset, DeclarationError::GenericArray);
        }
        Ok(Expr::ArrayInit(
            ty,
            values.into(),
            annotations.into(),
            offset,
            explicit,
            starts.into(),
        ))
    }
    fn explicit_constructor_args(&mut self, own: bool, selector: usize) -> Result<InvocationArgs> {
        if let Some(record) = &mut self.record_constructor
            && record.class_depth == self.class_order.len()
            && record.lambda_depth == self.lambda_names.len()
        {
            record.first_is_this.get_or_insert(own);
        }
        let mut args = self.args(self.words[self.pos].0)?;
        args.explicit_selector = Some(selector);
        Ok(args)
    }

    fn args(&mut self, offset: usize) -> Result<InvocationArgs> {
        Ok(self.arguments_with_site(offset)?.0)
    }
    fn arguments_with_site(&mut self, offset: usize) -> Result<(InvocationArgs, Option<usize>)> {
        self.need("(")?;
        let mut first = None;
        let (mut args, mut positions) = self.argument_pool.pop().unwrap_or_default();
        let mut last = offset;
        if !self.take(")") {
            loop {
                let start = self.words[self.pos].0;
                args.push(self.expr_at(0, &mut last)?);
                positions.push(last);
                if self.last_group == Some((start, self.pos)) {
                    self.checks.grouped_arguments.insert(last, start);
                    last = start;
                }
                first.get_or_insert(last);
                if self.take(")") {
                    break;
                }
                if !self.take(",") {
                    self.missing_list_separator(&[")", ","])?;
                    break;
                }
            }
        }
        let values = exact(&mut args);
        let sites = if positions.is_empty() {
            self.no_sites.clone()
        } else {
            positions.as_slice().into()
        };
        positions.clear();
        self.argument_pool.push((args, positions));
        Ok((
            InvocationArgs {
                diamond: None,
                type_arguments: None,
                constructor_types: None,
                explicit_selector: None,
                values,
                offset,
                end: self.previous_end(),
                last,
                positions: sites,
            },
            first,
        ))
    }
    fn take_void_parameter(&mut self, declaration: usize) -> bool {
        let offset = self.words[self.pos].0;
        if self.take("void") {
            self.declaration_errors
                .push((offset, DeclarationError::VoidParameter(declaration)));
            return true;
        }
        false
    }

    fn lambda_head(&self) -> bool {
        let tokens = &self.words[self.pos..];
        if !self.peek().eq("(") {
            return (self.peek() == "_" || identifier(self.peek()))
                && tokens.get(1).is_some_and(|t| t.1 == "->");
        }
        // javac's analyzeParens reads `(name this` as a parenthesized expression.
        if tokens.get(1).is_some_and(|t| identifier(t.1))
            && tokens.get(2).is_some_and(|t| t.1 == "this")
        {
            return false;
        }
        // javac's analyzeParens takes only `final` among the modifiers as a lambda parameter.
        if matches!(
            self.words[self.after_annotations(self.pos + 1)].1,
            "public"
                | "private"
                | "protected"
                | "static"
                | "abstract"
                | "native"
                | "synchronized"
                | "transient"
                | "volatile"
                | "strictfp"
        ) {
            return false;
        }
        let mut depth = 1;
        for (i, (_, token)) in tokens.iter().enumerate().skip(1) {
            match *token {
                "(" => depth += 1,
                ")" => {
                    depth -= 1;
                    if depth == 0 {
                        return tokens.get(i + 1).is_some_and(|t| t.1 == "->");
                    }
                }
                ";" | "{" | "}" => break,
                _ => {}
            }
        }
        false
    }

    fn lambda_name_end(&self, mut name: usize) -> usize {
        while self.words[name + 1].1 == "."
            && self.words.get(name + 2).is_some_and(|t| identifier(t.1))
        {
            name += 2;
        }
        name + 1
    }

    fn lambda_binding_name(&mut self, explicit: bool) -> Result<Option<String>> {
        let start = self.pos;
        if !explicit && self.words[start + 1].1 == "." {
            self.report_syntax_error(self.words[start].0, DeclarationError::MissingBindingName);
            self.declared_prefix(&mut vec![])?;
            return Ok(Some(format!("<error:{start}>")));
        }
        let name = self.binding_name()?;
        if self.peek() == "." {
            let end = self.lambda_name_end(start);
            if matches!(self.words.get(end..end + 2), Some([(_, "."), (_, "this")])) {
                self.declaration_errors
                    .push((self.words[end + 1].0, DeclarationError::ThisAsIdentifier));
                self.pos = end + 2;
                return Ok(None);
            }
        }
        Ok(Some(name))
    }

    fn lambda(&mut self) -> Result<Expr> {
        let outer = self.annotation_anchor;
        let lambda = self.lambda_expression();
        self.annotation_anchor = outer;
        lambda
    }

    fn lambda_expression(&mut self) -> Result<Expr> {
        let offset = self.words[self.pos].0;
        // javac attributes explicit parameter types with the lambda, after its `TypeAnnotate` scan.
        let outer_anchor = self.annotation_anchor;
        let parameter_issues = self.checks.enter_issues.len();
        self.annotation_anchor = outer_anchor.map(|_| offset);
        let mut params = vec![];
        let mut parameter_offsets = vec![];
        let mut parameter_type_offsets = vec![];
        let mut explicit_types = vec![];
        let mut erroneous_parameters = vec![];
        let mut parameter_annotations = vec![];
        if self.take("(") {
            if !self.take(")") {
                let mut next = self.pos;
                let explicit = loop {
                    let name = self.words[next].1;
                    let end = self.lambda_name_end(next);
                    match self.words[end].1 {
                        _ if name != "_" && !identifier(name) => break true,
                        "," => next = end + 1,
                        ")" => break false,
                        _ => break true,
                    }
                };
                let mut kinds = LambdaParameterKinds::default();
                let mut stray_this = false;
                let first = self.pos;
                let enter = self.checks.enter_issues.len();
                loop {
                    let start = self.pos;
                    let parameter_enter = self.checks.enter_issues.len();
                    let mut kind = LambdaParameterKind::Implicit;
                    let mut varargs = false;
                    let mut missing_name = false;
                    let mut var_array = false;
                    if explicit {
                        let (mut annotations, is_final) = self.optional_final()?;
                        let plain = annotations.is_empty() && !is_final;
                        if matches!(self.words[self.pos + 1].1, "," | ")") {
                        } else if self.release >= 10
                            && self.peek() == "var"
                            && !matches!(self.words[self.pos + 1].1, "." | "<")
                        {
                            kind = LambdaParameterKind::Var;
                            self.pos += 1;
                            // javac parses `var[] x` and `var... x` as an array of `var`.
                            if matches!(self.peek(), "[" | "...") {
                                var_array = true;
                                varargs = self
                                    .declared_dimensions(&mut vec![], DimensionMode::Varargs)?
                                    .1;
                            }
                        } else {
                            kind = LambdaParameterKind::Explicit;
                            let mut positioned = Vec::new();
                            let type_start = self.pos;
                            let void = self.take_void_parameter(offset);
                            let ty = if void {
                                Type::Void
                            } else {
                                self.declared_prefix(&mut positioned)?
                            };
                            self.scoping_annotations(type_start, &ty, &annotations, true)?;
                            let (dims, spread) = if void && self.peek() != "..." {
                                (0, false)
                            } else {
                                self.declared_dimensions(&mut positioned, DimensionMode::Varargs)?
                            };
                            annotations.extend(positioned);
                            varargs = spread;
                            missing_name = start == type_start
                                && self.pos > start + 1
                                && self.lambda_name_end(start) == self.pos
                                && matches!(self.peek(), "," | ")");
                            // javac's `variableDeclaratorId` names a plain lambda parameter
                            // before `this` erroneous without reporting it.
                            if !missing_name && plain && self.peek() == "this" {
                                missing_name = true;
                                stray_this = true;
                            }
                            if missing_name {
                                kind = LambdaParameterKind::Implicit;
                            } else {
                                // javac attributes the lambda with an erroneous parameter type.
                                let end = self.words[self.pos].0;
                                let mut erroneous = false;
                                for issue in &mut self.checks.enter_issues[parameter_enter..] {
                                    erroneous |= issue.recover_local_type(end);
                                }
                                if erroneous {
                                    erroneous_parameters.push(explicit_types.len());
                                }
                                explicit_types.push(self.array_type(ty, dims, end));
                            }
                        }
                        parameter_annotations.push(annotations);
                    }
                    let name = self.pos;
                    let parameter = if missing_name {
                        Some(format!("<error:{name}>"))
                    } else {
                        self.lambda_binding_name(explicit)?
                    };
                    if parameter.is_none() {
                        if kind == LambdaParameterKind::Explicit {
                            explicit_types.pop();
                        }
                        if start == first {
                            self.checks.enter_issues.truncate(enter);
                            parameter_annotations.pop();
                            if self.take(")") {
                                break;
                            }
                            self.need(",")?;
                            continue;
                        }
                        kind = LambdaParameterKind::Implicit;
                    }
                    let parameter = parameter.unwrap_or_else(|| format!("<error:{name}>"));
                    parameter_offsets.push(self.words[name].0);
                    parameter_type_offsets.push(
                        self.words[if kind == LambdaParameterKind::Var {
                            name - 1
                        } else {
                            name
                        }]
                        .0,
                    );
                    if explicit {
                        self.variable_annotations(
                            parameter_annotations.last().unwrap(),
                            &parameter,
                            "PARAMETER",
                            true,
                        );
                    }
                    params.push(parameter);
                    let dimensions = matches!(self.peek(), "[" | "@");
                    if kind == LambdaParameterKind::Explicit && dimensions {
                        let dims = self.parameter_dimensions(
                            parameter_annotations.last_mut().unwrap(),
                            varargs,
                            false,
                        )?;
                        let ty = explicit_types.pop().unwrap();
                        explicit_types.push(self.array_type(ty, dims, self.words[name].0));
                    }
                    if kind == LambdaParameterKind::Var && (dimensions || var_array) {
                        if dimensions {
                            self.declared_dimensions(&mut vec![], DimensionMode::Type)?;
                        }
                        if !kinds.mixed {
                            let usage = if self.release >= 11 {
                                RestrictedUse::Array
                            } else {
                                RestrictedUse::Here
                            };
                            self.var_type_error(name, usage);
                        }
                    }
                    if varargs && self.peek() == "," {
                        self.declaration_errors
                            .push((self.words[name].0, DeclarationError::VarargsNotLast));
                    }
                    kinds.add(kind, name, self.release);
                    if kind == LambdaParameterKind::Var && (dimensions || var_array) {
                        kinds.var_names.pop();
                    }
                    if self.take(")") {
                        break;
                    }
                    if stray_this {
                        let here = self.words[self.pos].0;
                        self.set_error_end(here);
                        self.report_syntax_error_at(
                            self.previous_end(),
                            here,
                            DeclarationError::Expected(vec![",".into(), ")".into(), "[".into()]),
                        );
                        break;
                    }
                    self.need(",")?;
                }
                if let Some(fragment) = kinds.fragment {
                    self.declaration_errors
                        .push((offset, DeclarationError::LambdaParameters(fragment)));
                }
                for name in kinds.var_names {
                    self.require_feature("var.syntax.in.implicit.lambda", name, 11);
                }
            }
        } else {
            parameter_type_offsets.push(self.words[self.pos].0);
            parameter_offsets.push(self.words[self.pos].0);
            params.push(self.binding_name()?);
        }
        self.anchor_issues(parameter_issues, self.annotation_anchor);
        self.annotation_anchor = outer_anchor;
        self.accept("->");
        self.lambda_names.push(Default::default());
        let body_offset = self.words[self.pos].0;
        let mut statement_error = None;
        let body = if self.peek() == "{" {
            LambdaBody::Block(self.block()?)
        } else {
            let mut offset = body_offset;
            let value = self.expr_at(0, &mut offset)?;
            if !value.statement_expression() || self.last_group == Some((body_offset, self.pos)) {
                statement_error = Some(offset);
            }
            LambdaBody::Value(Box::new(LocatedExpr {
                expr: value,
                offset: Some(offset),
            }))
        };
        // An erroneous type matches any descriptor parameter, so the lambda takes the
        // descriptor's types.
        if !erroneous_parameters.is_empty() {
            explicit_types.clear();
        }
        let names = self.lambda_names.pop().unwrap();
        Ok(Expr::Lambda(Box::new(Lambda {
            offset,
            statement_error,
            body_offset,
            body_end: self.words[self.pos - 1].0,
            parameter_annotations,
            parameter_offsets,
            parameter_type_offsets,
            explicit_types,
            erroneous_parameters,
            params,
            names,
            body,
        })))
    }

    fn note_initializer_name(&mut self, name: &str) {
        for (declared, used) in &mut self.local_initializers {
            if declared == name {
                *used = true;
            }
        }
    }

    fn note_constructor(&mut self, name: &str) {
        if self.imports.contains_local(name) {
            self.variable_use("this");
        }
        for names in &mut self.lambda_names {
            names.insert(format!("<new>{name}"));
        }
    }
    fn variable_use(&mut self, name: &str) {
        self.note_initializer_name(name);
        for names in &mut self.lambda_names {
            names.insert(name.into());
        }
    }
    fn shift_operator(&self) -> Option<(&'static str, usize)> {
        let (offset, first) = self.words[self.pos];
        if !matches!(first, "<" | ">") || self.words.get(self.pos + 1) != Some(&(offset + 1, first))
        {
            return None;
        }
        Some(if first == "<" {
            ("<<", 2)
        } else if self.words.get(self.pos + 2) == Some(&(offset + 2, ">")) {
            (">>>", 3)
        } else {
            (">>", 2)
        })
    }

    /// Whether the `>` at `index` starts a longer javac token, such as the rest of `>>` after
    /// type arguments took its first character. javac lexes a run of `>` greedily in pieces of up
    /// to three and splits only in type arguments.
    fn in_shift_token(&self, index: usize) -> bool {
        let adjacent = |i: usize| {
            i > 0 && self.words[i].1 == ">" && self.words[i - 1] == (self.words[i].0 - 1, ">")
        };
        let mut start = index;
        while adjacent(start) {
            start -= 1;
        }
        let piece_end = start + ((index - start) / 3 + 1) * 3;
        index + 1 < piece_end && adjacent(index + 1)
    }

    /// javac's member loop skips past an error token like any other error.
    fn skip_illegal_member(&mut self) -> bool {
        if self.peek() != ILLEGAL_TOKEN {
            return false;
        }
        self.set_error_end(self.words[self.pos].0);
        self.skip_to(RecoveryTarget::Member);
        true
    }

    fn expected_after_token(&mut self, error: DeclarationError) {
        let end = self.previous_end();
        let here = self.words[self.pos].0;
        self.set_error_end(here);
        if !self.source.lexer_suppresses(end, here) {
            self.declaration_errors.push((end, error));
        }
    }

    fn number(&mut self, negative: bool) -> Expr {
        let (start, text) = self.words[self.pos];
        self.pos += 1;
        numbers::literal(
            text,
            negative,
            self.source.compiler_release,
            |offset, err| {
                self.declaration_errors
                    .push((start + offset, DeclarationError::Number(err)));
            },
        )
    }

    fn expr(&mut self, min: u8) -> Result<Expr> {
        self.expr_at(min, &mut 0)
    }

    fn located_expr(&mut self) -> Result<LocatedExpr> {
        self.located_expr_in(ExpressionMode::Assignment)
    }

    fn located_expr_in(&mut self, mode: ExpressionMode) -> Result<LocatedExpr> {
        let mut offset = 0;
        let expr = self.expression(0, &mut offset, mode)?;
        Ok(LocatedExpr {
            expr,
            offset: Some(offset),
        })
    }

    fn unary_operator(&mut self) -> Option<UnaryOp> {
        let op = match self.peek() {
            "!" => UnaryOp::Not,
            "~" => UnaryOp::Complement,
            "+" => UnaryOp::Plus,
            "-" if !numbers::decimal_integer(self.words[self.pos + 1].1) => UnaryOp::Neg,
            _ => return None,
        };
        self.pos += 1;
        Some(op)
    }

    fn operand(&mut self, min: u8, mode: ExpressionMode) -> Result<(Expr, usize)> {
        let start = self.words[self.pos].0;
        let mut offset = start;
        let expr = self.expression(min, &mut offset, mode)?;
        if self.last_group == Some((start, self.pos)) {
            offset = start;
        }
        Ok((expr, offset))
    }
    fn expr_at(&mut self, min: u8, offset: &mut usize) -> Result<Expr> {
        self.expression(min, offset, ExpressionMode::Assignment)
    }

    fn expression(&mut self, min: u8, offset: &mut usize, mode: ExpressionMode) -> Result<Expr> {
        let first = self.pos;
        let start = self.words[first].0;
        *offset = start;
        if self.peek() == ";" {
            self.report_syntax_error(start, DeclarationError::ErroneousExpression);
            return Ok(Expr::erroneous(start));
        }
        // Like javac, a lambda is a primary that operators may follow; only a
        // block body leaves anything for them.
        let mut reference_annotations = vec![];
        let primary_issues = self.checks.enter_issues.len();
        // javac's `term3` returns `illegal()` without parsing selectors or suffixes.
        let mut illegal = false;
        let mut expr = if self.resume_expression.take() == Some(self.pos) {
            illegal = true;
            Expr::erroneous(start)
        } else if mode != ExpressionMode::SwitchLabel && self.lambda_head() {
            self.lambda()?
        } else if self.take("switch") {
            Expr::Switch(self.switch(true)?)
        } else if matches!(self.peek(), "++" | "--") {
            let up = self.take("++");
            if !up {
                self.need("--")?;
            }
            let mut operand_site = 0;
            let operand = self.expression(11, &mut operand_site, mode)?;
            Expr::Increment(Box::new(operand), up, true, start).check_write(operand_site)
        } else if let Some(op) = self.unary_operator() {
            let (operand, site) = self.operand(11, mode)?;
            Expr::Unary(
                op,
                Box::new(operand),
                OperatorSite {
                    operator: start,
                    left: site,
                    right: site,
                },
            )
        } else if self.take("-") {
            self.number(true)
        } else if self.peek() == "("
            && self.words[self.pos + 1].1 == "void"
            && matches!(
                self.words.get(self.pos + 2..self.pos + 5),
                Some([(_, "["), (_, "]"), (_, ")" | "&")])
            )
        {
            // javac's `analyzeParens` sees a cast, but its type is a bare `void`, so `[` is left
            // for `accept(RPAREN)` and the operand.
            self.pos += 2;
            self.accept(")");
            let here = self.words[self.pos].0;
            self.set_error_end(here);
            self.report_syntax_error(here, DeclarationError::MissingExpression);
            illegal = true;
            Expr::erroneous(start)
        } else if self.take("(") {
            let end = self.end_of_name();
            let tail = self.words.get(end..).unwrap_or_default();
            let primitive = matches!(
                self.peek(),
                "long" | "int" | "byte" | "short" | "char" | "float" | "double" | "boolean"
            );
            let cast_follows = |next: &str| {
                identifier(next)
                    || matches!(
                        next,
                        "(" | "new"
                            | "switch"
                            | "this"
                            | "super"
                            | "null"
                            | "true"
                            | "false"
                            | "!"
                            | "~"
                    )
                    || next.starts_with(['"', char::from(39)])
                    || numbers::is_literal(next)
            };
            // javac's `analyzeParens` forgets a type after a plain identifier, so `(a.@A b)` is a
            // cast only by the token after `)`.
            let annotated_name_cast = || {
                let mut j = self.after_annotations(end + 1);
                if !identifier(self.words[j].1) {
                    return true;
                }
                j = self.end_of_name_at(j);
                match self.words[j].1 {
                    ")" => cast_follows(self.words[j + 1].1),
                    "<" => self.type_arguments_end(j).is_some(),
                    "[" => self.words[j + 1].1 == "]",
                    "&" => identifier(self.words[j + 1].1),
                    "@" => true,
                    _ => false,
                }
            };
            let is_cast = primitive
                || self.peek() == "@"
                || identifier(self.peek()) && self.intersection_cast(end)
                || identifier(self.peek())
                    && (matches!(self.after_type_arguments(end), Some(")" | "[" | "@"))
                        || self.after_type_arguments(end) == Some(".")
                            && !matches!(tail, [(_, "."), (_, "@"), ..])
                        || matches!(tail, [(_, "."), (_, "@"), ..]) && annotated_name_cast()
                        || matches!(tail, [(_, "@"), ..] | [(_, "["), (_, "]"), ..])
                        || matches!(tail, [(_, ")"), (_, next), ..] if cast_follows(next)));
            if is_cast
                && !self.class_literal_suffix(end)
                && !self
                    .skip_type(self.pos)
                    .is_some_and(|end| self.words[end].1 == "::")
            {
                let mut annotations = vec![];
                let cast_type_start = self.pos;
                let declaration_errors = self.declaration_errors.len();
                let mut ty = self.locate_type_arguments(Some(TypeUseSite::At(start)), |p| {
                    p.positioned_type(&mut annotations, TypeTarget::Cast(0), false)
                })?;
                if self.peek() == "&" {
                    // javac's `Attr.checkIntersection` requires class bounds and stops after an
                    // invalid first bound.
                    // Attr attributes every bound before `checkIntersection`.
                    let first = self.checks.enter_issues.len();
                    let mut checks = vec![];
                    let mut invalid_head = self.array_cast_bound(cast_type_start, &ty);
                    if !ty.reference() && ty != Type::Void {
                        let found = (self.lookup.print_type)(&ty);
                        self.invalid_type_use(
                            self.words[cast_type_start].0,
                            DeclarationError::ReferenceBoundRequired(found),
                        );
                        invalid_head = true;
                    }
                    checks.extend(first..self.checks.enter_issues.len());
                    let mut bounds = vec![ty];
                    while self.take("&") {
                        let index = u8::try_from(bounds.len()).map_err(|_| "too many bounds")?;
                        let bound_start = self.pos;
                        let bound = self.locate_type_arguments(None, |p| {
                            p.positioned_type(&mut annotations, TypeTarget::Cast(index), false)
                        })?;
                        let before = self.checks.enter_issues.len();
                        if !invalid_head && !self.array_cast_bound(bound_start, &bound) {
                            invalid_head =
                                self.interface_cast_bound(bound_start, &bound, &bounds)?;
                        }
                        checks.extend(before..self.checks.enter_issues.len());
                        bounds.push(bound);
                    }
                    let issues = self.checks.enter_issues.split_off(first);
                    let (checked, attributed): (Vec<_>, Vec<_>) = issues
                        .into_iter()
                        .enumerate()
                        .partition(|(i, _)| checks.contains(&(first + i)));
                    self.checks.enter_issues.extend(
                        attributed
                            .into_iter()
                            .chain(checked)
                            .map(|(_, issue)| issue),
                    );
                    ty = Type::Intersection(bounds);
                    // javac's Check.Validator does not visit the bounds of an intersection.
                    let mut index = 0;
                    self.declaration_errors.retain(|(_, error)| {
                        index += 1;
                        index <= declaration_errors
                            || !matches!(error, DeclarationError::StaticMemberOfParameterizedType)
                    });
                }
                self.record_identity_type(&ty, cast_type_start);
                self.need(")")?;
                self.expression_annotations(&annotations, start, 0);
                let mut invalid_target = false;
                for issue in &mut self.checks.enter_issues[primary_issues..] {
                    // javac attributes the operand of a cast to a missing type.
                    invalid_target |= issue.invalid_type_tree()
                        || issue.phase == missing::Phase::Body && issue.recover_missing_type();
                }
                let mut operand_offset = self.words[self.pos].0;
                let operand_start = operand_offset;
                let value = if ty.reference()
                    && mode != ExpressionMode::SwitchLabel
                    && self.lambda_head()
                {
                    self.lambda()?
                } else {
                    self.expression(11, &mut operand_offset, mode)?
                };
                if invalid_target {
                    Expr::Erroneous(start, Box::new([value]))
                } else {
                    // javac's position of a parenthesized operand is its `(`.
                    let grouped = self.last_group == Some((operand_start, self.pos));
                    Expr::ReferenceCast(
                        ty,
                        Box::new(value),
                        CastSite {
                            end: self.previous_end(),
                            cast: start,
                            operand: if grouped {
                                operand_start
                            } else {
                                operand_offset
                            },
                            grouped,
                        },
                        annotations.into_boxed_slice(),
                    )
                }
            } else {
                let inside = self.expr_at(0, offset)?;
                if !self.take(")") {
                    let error = self.expected(&[")"]);
                    if !self.recover_syntax_error() {
                        return Err(error);
                    }
                }
                self.last_group = Some((start, self.pos));
                if matches!(
                    inside,
                    Expr::Name(..) | Expr::ScopedName(..) | Expr::Field(..)
                ) && self.words[self.pos..]
                    .iter()
                    .find(|(_, t)| *t != ")")
                    .is_some_and(|(_, t)| matches!(*t, "." | "::"))
                {
                    self.checks
                        .name_parens
                        .entry(*offset)
                        .or_default()
                        .openings
                        .push(start);
                }
                inside
            }
        } else if self.peek().starts_with(['"', char::from(39)]) {
            let token = self.peek();
            if token.starts_with("\"\"\"") {
                self.require_feature("text.blocks", self.pos, 15);
            }
            let value = strings::decode(token)?;
            self.pos += 1;
            if token.starts_with(char::from(39)) {
                let ch = value
                    .encode_utf16()
                    .next()
                    .ok_or("empty character literal")?;
                let raw = self.words[self.pos - 1].0 + 1;
                Expr::Char(self.source.surrogates.get(&raw).copied().unwrap_or(ch))
            } else {
                Expr::String(self.string_with_surrogates(token, value)?)
            }
        } else if self.take("true") {
            Expr::Boolean(true)
        } else if self.take("false") {
            Expr::Boolean(false)
        } else if self.take("null") {
            Expr::Null
        } else if self.take("new") {
            'creator: {
                let validations = self.declaration_errors.len();
                let mut array_argument_site = None;
                let constructor_issues = self.checks.enter_issues.len();
                let constructor_types = match self.type_arguments_end(self.pos) {
                    // javac rejects type arguments to array creation while parsing,
                    // without resolving them.
                    Some(end) if self.array_after_type(end) => {
                        array_argument_site = Some(self.first_type_argument_site(self.pos + 1));
                        self.pos = end;
                        None
                    }
                    Some(_) => {
                        self.pos += 1;
                        match self.invocation_types(TypeTarget::ConstructorInvocation) {
                            Ok(types) => Some(Box::new(types)),
                            Err(_) if self.resuming() => {
                                illegal = true;
                                break 'creator Expr::erroneous(start);
                            }
                            Err(e) => return Err(e),
                        }
                    }
                    None => None,
                };
                let element_issues = self.checks.enter_issues.len();
                let mut annotations = self.type_annotations(TypeTarget::New)?;
                if constructor_types.is_some() && primitive_keyword(self.peek()) {
                    self.report_syntax_error(
                        self.previous_end(),
                        DeclarationError::Expected(vec!["<identifier>".into()]),
                    );
                    self.report_syntax_error(
                        self.words[self.pos].0,
                        DeclarationError::Expected(vec!["(".into(), "[".into()]),
                    );
                    return Ok(Expr::erroneous(start));
                }
                if (self.peek() == "void"
                    || !identifier(self.peek()) && !primitive_keyword(self.peek()))
                    && !matches!(self.peek(), "(" | "[" | "<" | "@" | "")
                {
                    // javac's `qualident` in `creator` fails without taking the token, and the
                    // creator ends without `(` or `[`.
                    let here = self.words[self.pos].0;
                    self.set_error_end(here);
                    self.report_syntax_error_at(
                        self.previous_end(),
                        here,
                        DeclarationError::Expected(vec!["<identifier>".into()]),
                    );
                    self.report_syntax_error(
                        here,
                        DeclarationError::Expected(vec!["(".into(), "[".into()]),
                    );
                    return Ok(Expr::erroneous(start));
                }
                let leading = annotations.len();
                let type_start = self.pos;
                let end = self.end_of_name();
                let simple = end == self.pos + 1;
                let class_offset = self.words[if simple { self.pos } else { end - 2 }].0;
                let mut checks = self.type_checks();
                checks.leading = element_issues;
                let mut annotated_names = vec![];
                // javac skips restricted type name checks in `new`.
                self.allow_restricted_type = true;
                self.restricted_names = RestrictedNames::Unchecked;
                let mut base = self.annotated_base_at(
                    &mut annotations,
                    None,
                    &mut annotated_names,
                    Some(element_issues),
                )?;
                let base_issues = &self.checks.enter_issues[checks.enter..];
                let ambiguous = base_issues.iter().any(|issue| issue.ambiguous_type());
                let unresolved = base_issues.iter().any(|i| i.erroneous_type());
                let variable_creation = !matches!(self.peek(), "[" | "@")
                    && self.invalid_variable_application(class_offset, &base);
                if variable_creation {
                    base = "Ljava/lang/Object;".into();
                }
                let angle_offset = self.words[self.pos].0;
                let angle = self.take("<");
                if angle && !base.starts_with('L') {
                    return Err("type arguments require a class or interface".into());
                }
                let diamond = angle && self.take(">");
                let arguments_start = annotations.len();
                let mut positions = vec![];
                let (arguments, mut applications) = if angle && !diamond {
                    let class_owner = base == "Ljava/lang/Class;";
                    self.with_type_applications(self.locate_bounds, |p| {
                        p.declared_arguments_at(&mut annotations, class_owner, true, &mut positions)
                    })?
                } else {
                    (vec![], vec![])
                };
                let depth = match base.strip_prefix('L').and_then(|b| b.strip_suffix(';')) {
                    Some(class) => self.inner_type_depth(class)?,
                    None => 0,
                };
                prepend(&mut annotations[arguments_start..], [1, 0], depth);
                if self.words[type_start + 1].1 == "." {
                    let first = self.qualified(self.words[type_start].1).ok();
                    let depth = first.map(|n| self.inner_type_depth(&n)).transpose()?;
                    prepend(&mut annotations[..leading], [1, 0], depth.unwrap_or(0));
                } else {
                    prepend(&mut annotations[..leading], [1, 0], depth);
                }
                let mut ty = finish_type(
                    base,
                    if ambiguous || variable_creation {
                        vec![]
                    } else {
                        arguments
                    },
                    0,
                    &self.type_variables,
                )?;
                let invalid = unresolved
                    || variable_creation
                    || self.check_arity(&mut ty, angle.then_some(angle_offset))?;
                let ty = self.named_member(
                    type_start,
                    end,
                    &annotated_names,
                    ty,
                    angle.then_some(angle_offset),
                )?;
                if self.locate_bounds && !positions.is_empty() && !invalid {
                    applications.push(TypeApplication {
                        ty: ty.clone(),
                        arguments: positions,
                    });
                    self.checks
                        .type_applications
                        .insert(TypeUseSite::At(angle_offset), applications.into());
                }
                let mut creation = CreationSite {
                    name: class_offset,
                    arguments: angle.then_some(angle_offset),
                    diamond,
                };
                let ty = self.member_type_suffix(
                    ty,
                    &mut annotations,
                    None,
                    Some(&mut creation),
                    &checks,
                    invalid,
                )?;
                // javac validates the created type before reporting the creation's errors.
                for &(offset, ref error) in &self.declaration_errors[validations..] {
                    if error.validator() {
                        self.validator_anchors
                            .insert(offset, start.saturating_sub(1));
                    }
                }
                if !invalid || unresolved {
                    self.scoping_annotations(type_start, &ty, &annotations, false)?;
                }
                let diamond = creation.diamond;
                if !diamond {
                    self.raw_type_use(type_start, &ty, &annotations)?;
                }
                self.order_raw_validations(checks.validations);
                if matches!(self.peek(), "[" | "@") {
                    let array = self.new_array(ty, annotations, start, element_issues)?;
                    if let Some(site) = creation.arguments.filter(|_| diamond) {
                        self.report_syntax_error(site, DeclarationError::ArrayDiamond);
                        Expr::erroneous(start)
                    } else if let Some(site) = array_argument_site {
                        self.report_syntax_error(site, DeclarationError::ArrayTypeArguments);
                        Expr::erroneous(start)
                    } else {
                        array
                    }
                } else {
                    if !matches!(
                        ty,
                        Type::Object(_) | Type::Parameterized(..) | Type::Member(..)
                    ) {
                        return Err("expected a class to instantiate".into());
                    }
                    self.record_identity_type(&ty, type_start);
                    match ty.declared_name() {
                        Some(name) => self.note_constructor(name),
                        None => self.variable_use("this"),
                    }
                    let mut erroneous_type = false;
                    let mut invalid_type = false;
                    for issue in &mut self.checks.enter_issues[constructor_issues..] {
                        let missing = issue.recover_missing_type();
                        invalid_type |= !missing && issue.erroneous_type();
                        erroneous_type |= missing || issue.erroneous_type();
                    }
                    let class_issues = self.checks.enter_issues.len();
                    let (mut args, first_argument) = self.arguments_with_site(start)?;
                    args.diamond = creation.arguments.filter(|_| diamond);
                    args.type_arguments = creation.arguments.filter(|_| !diamond);
                    args.constructor_types = constructor_types;
                    if self.peek() == "{" {
                        // javac attributes an anonymous class's supertype with the class, outside
                        // the `TypeAnnotate` scan.
                        for issue in &mut self.checks.enter_issues[element_issues..class_issues] {
                            issue.anchor = None;
                        }
                        self.variable_use("this");
                        let nested = self.anonymous_class(
                            Some(ty),
                            diamond,
                            false,
                            creation.name,
                            first_argument,
                            annotations,
                        )?;
                        // javac attributes the body of an anonymous class of a missing type, and of
                        // a type variable after its arguments, as an erroneous expression.
                        if invalid_type && variable_creation {
                            let mut values = std::mem::take(&mut args.values);
                            args.positions = std::rc::Rc::from(Vec::new());
                            values.push(Expr::Anonymous(nested, args.into()));
                            Expr::Erroneous(start, values.into())
                        } else if invalid_type {
                            Expr::Erroneous(start, args.values.into())
                        } else {
                            Expr::Anonymous(nested, args.into())
                        }
                    } else if erroneous_type {
                        Expr::Erroneous(start, args.values.into())
                    } else {
                        for annotation in &mut annotations {
                            annotation.type_use.as_mut().unwrap().target = TypeTarget::New;
                        }
                        self.expression_annotations(&annotations, start, 0);
                        Expr::New(ty, args.into(), diamond, annotations)
                    }
                }
            }
        } else if let Some(expr) = match self.annotated_class_literal()? {
            None => self.type_expression(&mut reference_annotations)?,
            literal => literal,
        } {
            if let Expr::ClassLiteral(_, Some(site)) = expr {
                *offset = site;
            }
            expr
        } else if self.peek() == "@" {
            // Otherwise only a method reference can start with a type annotation.
            let target = TypeTarget::Reference { constructor: false };
            let mut leading = self.type_annotations(target)?;
            if (identifier(self.peek()) || primitive_keyword(self.peek()))
                && self.words[self.type_expression_end(self.end_of_name()).1].1 == "::"
            {
                let ty = self.positioned_type(&mut reference_annotations, target, false)?;
                // javac annotates the whole qualified name, corresponding to the innermost class.
                let depth = match ty.class_name() {
                    Some(binary) => self.inner_type_depth(&binary)?,
                    None => 0,
                };
                prepend(&mut leading, [1, 0], depth);
                reference_annotations.splice(0..0, leading);
                Expr::TypeQualifier(ty, start)
            } else {
                let expr = self.expression(11, offset, mode)?;
                if matches!(expr, Expr::MethodReference(..)) {
                    // javac annotates the qualifier, such as `X.super`, and reports nothing here.
                    return Ok(expr);
                }
                let site = if matches!(expr, Expr::Field(..)) {
                    self.words[self.pos].0
                } else {
                    start
                };
                self.report_syntax_error(site, DeclarationError::MissingExpression);
                Expr::erroneous(site)
            }
        } else if matches!(self.peek(), "this" | "super") && self.words[self.pos + 1].1 == "(" {
            let target = if self.peek() == "this" {
                ConstructorReceiver::This
            } else {
                ConstructorReceiver::Super(None)
            };
            self.pos += 1;
            *offset = self.words[self.pos].0;
            let args =
                self.explicit_constructor_args(matches!(target, ConstructorReceiver::This), start)?;
            Expr::ConstructorInvocation(target, args.into())
        } else if self.take("super") {
            self.variable_use("this");
            Expr::Super(None, self.words[self.pos - 1].0)
        } else if self.take("this") {
            self.variable_use("this");
            Expr::This(self.words[self.pos - 1].0)
        } else if matches!(self.peek(), "0x." | "0X.") {
            // javac's lexer makes a hexadecimal fraction without digits an error token, which
            // `term3` rejects without taking it.
            self.declaration_errors.push((
                start,
                DeclarationError::Number(crate::diagnostics::NumberError::InvalidHex),
            ));
            if self.syntax_error_end.is_none_or(|end| end < start) {
                self.syntax_error_end = Some(start);
            }
            illegal = true;
            Expr::erroneous(start)
        } else if numbers::is_literal(self.peek()) {
            self.number(false)
        } else if !identifier(self.peek()) {
            // A postfix suffix needs a primary to extend.
            if mode != ExpressionMode::ArrayDimension
                || matches!(self.peek(), "" | "[" | "." | "::")
            {
                illegal = true;
                let void = self.peek() == "void";
                let expr = self.illegal_expression();
                // javac's `term3` consumes `void` before rejecting it.
                self.pos += usize::from(void);
                expr
            } else {
                self.report_syntax_error(start, DeclarationError::MissingExpression);
                Expr::erroneous(start)
            }
        } else {
            let name = self.name()?;
            if self.peek() == "(" {
                *offset = self.words[self.pos].0;
                for names in &mut self.lambda_names {
                    names.insert(format!("<call>{name}"));
                }
                let selector = self.words[self.pos - 1].0;
                if name == "yield" {
                    if self.allow_yield_statement {
                        self.declaration_errors
                            .push((selector, DeclarationError::InvalidYield));
                    } else {
                        self.checks
                            .parse_warnings
                            .push((selector, crate::lint::ParseWarning::YieldInvocation));
                    }
                }
                let args = self.args(*offset)?;
                let site = CallSite {
                    selector,
                    end: args.end,
                    last: args.last,
                    arguments: *offset,
                };
                self.checks.call_arguments.insert(*offset, args.positions);
                Expr::Call(None, name, args.values, None, Some(site))
            } else if name == "_" && self.release >= 22 {
                Expr::erroneous(start)
            } else {
                self.variable_use(&name);
                if matches!(self.peek(), "." | "::")
                    && let Some(variable) = self.lexical_type_variable(&name)?
                {
                    let site = self.words[self.pos - 1].0;
                    if variable.behind_static_boundary(self.static_boundary) {
                        Expr::StaticTypeVariable(name, site)
                    } else if self.peek() == "::" {
                        Expr::TypeQualifier(Type::Variable(name, variable.bound.clone()), site)
                    } else {
                        let ty = Type::Variable(name.clone(), variable.bound.clone());
                        Expr::ScopedName(name, ty, site)
                    }
                } else if matches!(self.peek(), "." | "::")
                    && let Some(local) = self
                        .imports
                        .local_types
                        .iter()
                        .rev()
                        .find(|t| t.simple == name)
                    && self
                        .imports
                        .lexical_type(&name, self.lookup, self.type_variables.get(&name))?
                        .as_ref()
                        == Some(&local.binary)
                {
                    let binary = local.binary.clone();
                    Expr::ScopedName(name, Type::Object(binary), self.words[self.pos - 1].0)
                } else {
                    Expr::Name(name, Some(self.words[self.pos - 1].0))
                }
            }
        };
        // Issues of javac's annotated qualifier type: where they start and whether the type is
        // missing.
        let mut annotated_qualifier: Option<(usize, bool)> = None;
        let mut qualifier_dots = vec![];
        while !illegal {
            if self.peek() == "@" && self.annotated_index(self.pos) {
                let annotation = self.words[self.pos].0;
                self.discard_index_annotations()?;
                if identifier(self.words[first].1) && expr.qualified_name() {
                    self.report_syntax_error(annotation, DeclarationError::MissingExpression);
                }
            }
            if self.peek() == "@"
                && self.words[self.pos + 1].1 != "interface"
                && !matches!(self.words[self.after_annotations(self.pos)].1, "[" | "...")
            {
                // javac's `term3Rest` takes the annotations and rejects them.
                let annotation = self.words[self.pos].0;
                self.pos = self.after_annotations(self.pos);
                self.set_error_end(annotation);
                self.report_syntax_error(annotation, DeclarationError::MissingExpression);
                expr = Expr::erroneous(annotation);
                break;
            }
            if self.take("[") {
                *offset = self.words[self.pos - 1].0;
                let index = self.expr(0)?;
                self.need("]")?;
                expr = Expr::Index(Box::new(expr), Box::new(index), *offset);
                continue;
            }
            if !self.take(".") {
                break;
            }
            qualifier_dots.push(self.pos - 1);
            let grouped = self.last_group == Some((start, self.pos - 1));
            let base_site = if grouped { start } else { *offset };
            *offset = self.words[self.pos - 1].0;
            if matches!(self.release, 21 | 22) && self.peek().starts_with('"') {
                let site = self.words[self.pos].0;
                self.checks.string_templates.push(site);
                let bare_name = matches!(expr, Expr::Name(..)) && self.words[self.pos - 2].1 != ")";
                let mut parts = vec![self.peek()];
                let mut values = Vec::new();
                self.pos += 1;
                while parts.last().unwrap().ends_with(r"\{") {
                    values.push(if self.peek().starts_with('}') {
                        Expr::Null
                    } else {
                        self.expr(0)?
                    });
                    let tail = self.peek();
                    if !tail.starts_with('}') || tail.len() < 2 {
                        return Err(self.illegal_start(true));
                    }
                    parts.push(tail);
                    self.pos += 1;
                }
                let fragments = strings::template(&parts)?;
                expr = Expr::Call(
                    Some(Box::new(Expr::TemplateProcessor {
                        receiver: Box::new(expr),
                        bare_name,
                    })),
                    "process".into(),
                    vec![Expr::TemplateLiteral(fragments, values)],
                    None,
                    Some(CallSite {
                        selector: site,
                        end: self.previous_end(),
                        arguments: site,
                        last: self.previous_end(),
                    }),
                );
                continue;
            }
            if self.take("super") {
                let args = self.explicit_constructor_args(false, *offset)?;
                expr = Expr::ConstructorInvocation(
                    ConstructorReceiver::Super(Some(Box::new(expr))),
                    args.into(),
                );
                continue;
            }
            if self.take("new") {
                *offset = self.words[self.pos - 1].0;
                let constructor_types = if self.take("<") {
                    match self.invocation_types(TypeTarget::ConstructorInvocation) {
                        Ok(types) => Some(Box::new(types)),
                        Err(_) if self.resuming() => {
                            illegal = true;
                            expr = Expr::erroneous(start);
                            break;
                        }
                        Err(e) => return Err(e),
                    }
                } else {
                    None
                };
                let type_start = self.words[self.pos].0;
                let uses = self.checks.annotations.len();
                let mut annotations = self.type_annotations(TypeTarget::New)?;
                let name_site = self.words[self.pos].0;
                let member = self.name()?;
                // javac's Attr validates no annotations on a missing member class.
                if !annotations.is_empty()
                    && let Expr::New(Type::Object(class), ..) = &expr
                    && matches!((self.lookup.member)(class, &member), Ok(None))
                {
                    for site in &mut self.checks.annotations[uses..] {
                        site.erroneous_qualifier = true;
                    }
                }
                let angle = self.words[self.pos].0;
                let mut type_positions = vec![];
                let types = if self.take("<") {
                    Some(if self.take(">") {
                        vec![]
                    } else {
                        self.with_type_applications(self.locate_bounds, |p| {
                            p.declared_arguments_at(
                                &mut annotations,
                                false,
                                false,
                                &mut type_positions,
                            )
                        })?
                        .0
                    })
                } else {
                    None
                };
                for annotation in &mut annotations {
                    if let Some(type_use) = &mut annotation.type_use {
                        type_use.target = TypeTarget::New;
                    }
                }
                for names in &mut self.lambda_names {
                    names.insert(format!("<qnew>{member}"));
                }
                let (mut args, first_argument) = self.arguments_with_site(*offset)?;
                args.diamond = (types.as_deref() == Some(&[])).then_some(angle);
                args.constructor_types = constructor_types;
                let anonymous = if self.peek() == "{" {
                    self.variable_use("this");
                    Some(self.anonymous_class(
                        None,
                        args.diamond.is_some(),
                        false,
                        name_site,
                        first_argument,
                        std::mem::take(&mut annotations),
                    )?)
                } else {
                    None
                };
                expr = Expr::MemberNew(
                    Box::new(expr),
                    Box::new(QualifiedNew {
                        anonymous,
                        base_site,
                        grouped,
                        member,
                        name_site,
                        type_site: if types.is_some() { angle } else { type_start },
                        types,
                        type_positions,
                        args,
                        annotations,
                    }),
                );
                continue;
            }
            if self.take("this") {
                fn path(expr: &Expr) -> Option<String> {
                    match expr {
                        Expr::Name(name, _) => Some(name.clone()),
                        Expr::Field(owner, name, _) => Some(format!("{}/{name}", path(owner)?)),
                        _ => None,
                    }
                }
                let name = match &expr {
                    Expr::ScopedName(name, ..) => name.clone(),
                    expr => path(expr).ok_or("expected an enclosing type name before .this")?,
                };
                self.variable_use("this");
                expr = Expr::EnclosingThis(self.named_type(first, &name, &[], None)?, *offset);
                continue;
            }
            let after = self.after_annotations(self.pos);
            if self.peek() == "@"
                && self.statement_start == Some(start)
                && (expr.qualified_name()
                    || annotated_qualifier.is_some_and(|(_, missing)| missing))
                && identifier(self.words.get(after).map_or("", |w| w.1))
                && self.words.get(after + 1).is_some_and(|w| w.1 == ".")
            {
                // Validate the type annotations. A type name used as a qualifier has no class file
                // location.
                let issues = self.checks.enter_issues.len();
                self.type_annotations(TypeTarget::Declared)?;
                // javac's Attr.visitAnnotatedType attributes the annotations of the outer type
                // before the annotated type it selects from, and then that type.
                let group: Vec<_> = self.checks.enter_issues.drain(issues..).collect();
                let chain = *annotated_qualifier.get_or_insert((issues, false));
                let at = chain.0.min(self.checks.enter_issues.len());
                self.checks.enter_issues.splice(
                    at..at,
                    group.into_iter().map(|mut issue| {
                        issue.anchor = Some(start);
                        issue
                    }),
                );
                fn path(expr: &Expr) -> Option<String> {
                    match expr {
                        Expr::Name(name, _) => Some(name.clone()),
                        Expr::Field(owner, name, _) => Some(format!("{}/{name}", path(owner)?)),
                        _ => None,
                    }
                }
                if !chain.1
                    && let Some(path) = path(&expr)
                {
                    let name = format!("{path}/{}", self.peek());
                    let before = self.checks.enter_issues.len();
                    self.named_type(first, &name, &qualifier_dots, None)?;
                    if self.checks.enter_issues.len() > before {
                        for issue in &mut self.checks.enter_issues[before..] {
                            issue.anchor = Some(start);
                        }
                        annotated_qualifier = Some((chain.0, true));
                    }
                }
            }
            let types = if self.take("<") {
                match self.invocation_types(TypeTarget::Invocation) {
                    Ok(types) => Some(Box::new(types)),
                    Err(_) if self.resuming() => {
                        illegal = true;
                        expr = Expr::erroneous(start);
                        break;
                    }
                    Err(e) => return Err(e),
                }
            } else {
                None
            };
            if types.is_some() && self.peek() == "super" && self.words[self.pos + 1].1 == "(" {
                self.pos += 1;
                let mut args = self.explicit_constructor_args(false, *offset)?;
                args.constructor_types = types;
                expr = Expr::ConstructorInvocation(
                    ConstructorReceiver::Super(Some(Box::new(expr))),
                    args.into(),
                );
                continue;
            }
            if self.peek() == "@" {
                // javac's `ident()` fails before a type annotation that only a type may have, and
                // `term3` returns the selection.
                let here = self.words[self.pos].0;
                self.set_error_end(here);
                self.report_syntax_error_at(
                    self.previous_end(),
                    here,
                    DeclarationError::MissingIdentifier,
                );
                if types.is_some() {
                    self.illegal_expression();
                }
                illegal = true;
                expr = Expr::erroneous(start);
                break;
            }
            if types.is_some() && matches!(self.peek(), "this" | "new") {
                // javac's `term3` rejects type arguments before `this` and `new` with `illegal()`.
                self.illegal_expression();
                illegal = true;
                expr = Expr::erroneous(start);
                break;
            }
            let name = self.name()?;
            let types = match types {
                // javac moves type arguments to the next component, where new type arguments
                // replace them.
                Some(_) if self.peek() == "." && self.words[self.pos + 1].1 == "<" => None,
                Some(_) if self.peek() != "(" => {
                    self.take(".");
                    return Err(self.illegal_start(true));
                }
                types => types,
            };
            expr = if self.peek() == "(" || types.is_some() {
                let selector = *offset;
                *offset = self.words[self.pos].0;
                let args = self.args(*offset)?;
                self.checks
                    .call_arguments
                    .insert(*offset, args.positions.clone());
                Expr::Call(
                    Some(Box::new(expr)),
                    name,
                    args.values,
                    types,
                    Some(CallSite {
                        last: args.last,
                        end: args.end,
                        selector,
                        arguments: *offset,
                    }),
                )
            } else {
                Expr::Field(
                    Box::new(expr),
                    name,
                    Some(FieldSite {
                        selector: *offset,
                        receiver: base_site,
                    }),
                )
            };
        }
        if !illegal && self.take("::") {
            'reference: {
                let invalid_qualifier = matches!(expr, Expr::TypeQualifier(..))
                    && self.checks.enter_issues[primary_issues..]
                        .iter()
                        .any(|i| i.invalid_type_tree());
                if invalid_qualifier {
                    expr = Expr::erroneous(start);
                }
                let qualifier_end = self.pos - 1;
                let qualifier_site = *offset;
                *offset = start;
                let mut types = if self.take("<") {
                    let before = self.checks.enter_issues.len();
                    let types = match self.invocation_types(|index| TypeTarget::ReferenceArgument {
                        constructor: false,
                        index,
                    }) {
                        Ok(types) => types,
                        Err(_) if self.resuming() => {
                            illegal = true;
                            expr = Expr::erroneous(start);
                            break 'reference;
                        }
                        Err(e) => return Err(e),
                    };
                    if invalid_qualifier {
                        self.checks.enter_issues.truncate(before);
                    }
                    types
                } else {
                    InvocationTypes::default()
                };
                let name = if self.take("new") {
                    if let Expr::TypeQualifier(ty, site) = &mut expr
                        && !ty.direct_arguments().is_empty()
                    {
                        *site = self.type_position(first, qualifier_end);
                    }
                    if let Expr::ScopedName(_, Type::Object(name), _) | Expr::Name(name, _) = &expr
                    {
                        self.note_constructor(name);
                    } else if !matches!(expr, Expr::TypeQualifier(Type::Array(_), _)) {
                        self.variable_use("this");
                    }
                    "<init>".into()
                } else {
                    if let Expr::TypeQualifier(ty, site) = &mut expr
                        && self.words[first].1 != "@"
                        && !ty.direct_arguments().is_empty()
                    {
                        *site = self.type_position(first, qualifier_end);
                    }
                    self.name()?
                };
                types.annotations.splice(0..0, reference_annotations);
                for annotation in &mut types.annotations {
                    if let Some(
                        TypeTarget::Reference { constructor }
                        | TypeTarget::ReferenceArgument { constructor, .. },
                    ) = annotation.type_use.as_mut().map(|t| &mut t.target)
                    {
                        *constructor = name == "<init>";
                    }
                }
                if name == "<init>"
                    && let Expr::TypeQualifier(array @ Type::Array(_), site) = expr
                {
                    // javac attributes the rest of the body with an erroneous array type.
                    for issue in &mut self.checks.enter_issues[primary_issues..] {
                        if issue.phase == missing::Phase::Body {
                            issue.recover_missing_type();
                        }
                    }
                    expr =
                        Expr::ArrayConstructor(array, site, types.annotations.into_boxed_slice());
                } else if !matches!(expr, Expr::Erroneous(..)) {
                    let types = (!types.args.is_empty() || !types.annotations.is_empty())
                        .then(|| Box::new(types));
                    let site = if name == "<init>" && expr.constructor_value_kind().is_some() {
                        qualifier_site
                    } else {
                        start
                    };
                    expr = Expr::MethodReference(Box::new(expr), name, site, types);
                }
            }
        }
        if !illegal && matches!(self.peek(), "++" | "--") {
            let target_site = *offset;
            *offset = self.words[self.pos].0;
            let operator = *offset;
            let up = self.take("++");
            if !up {
                self.need("--")?;
            }
            expr = Expr::Increment(Box::new(expr), up, false, operator).check_write(target_site);
        }
        loop {
            let (op, width) = self.shift_operator().unwrap_or((self.peek(), 1));
            let precedence = match op {
                "<<" | ">>" | ">>>" => 8,
                "||" => 1,
                "&&" => 2,
                "|" => 3,
                "^" => 4,
                "&" => 5,
                "==" | "!=" => 6,
                "<" | ">" | "<=" | ">=" | "instanceof" => 7,
                "+" | "-" => 9,
                "*" | "/" | "%" => 10,
                _ => break,
            };
            if precedence < min {
                break;
            }
            let left_offset = *offset;
            let left_grouped = self.last_group == Some((start, self.pos));
            *offset = self.words[self.pos].0;
            self.pos += width;
            if op == "instanceof" {
                let site = TypeTestSite {
                    value: if left_grouped { start } else { left_offset },
                    target: self.words[self.pos].0,
                    operator: *offset,
                };
                expr = self.instanceof_operand(Box::new(expr), site)?;
                continue;
            }
            let right_start = self.words[self.pos].0;
            let (right, right_offset) = self.operand(precedence + 1, mode)?;
            if op == "+"
                && !left_grouped
                && self.last_group != Some((right_start, self.pos))
                && let (Expr::String(prefix), Expr::String(suffix)) = (&mut expr, &right)
            {
                prefix.push_str(suffix);
                *offset = left_offset;
                continue;
            }
            let site = OperatorSite {
                operator: *offset,
                left: left_offset,
                right: right_offset,
            };
            let left = Box::new(expr);
            let right = Box::new(right);
            expr = match op {
                "||" => Expr::Or(left, right, site),
                "&&" => Expr::And(left, right, site),
                "==" => Expr::Compare(left, Compare::Eq, right, site),
                "!=" => Expr::Compare(left, Compare::Ne, right, site),
                "<" => Expr::Compare(left, Compare::Lt, right, site),
                "<=" => Expr::Compare(left, Compare::Le, right, site),
                ">" => Expr::Compare(left, Compare::Gt, right, site),
                ">=" => Expr::Compare(left, Compare::Ge, right, site),
                _ => Expr::Binary(left, BinaryOp::from_symbol(op).unwrap(), right, site),
            };
        }
        if min == 0 && self.take("?") {
            let question = self.words[self.pos - 1].0;
            *offset = question;
            let yes_start = self.words[self.pos].0;
            let mut yes_pos = yes_start;
            let yes = self.expr_at(0, &mut yes_pos)?;
            let yes_grouped = self.last_group == Some((yes_start, self.pos));
            self.accept(":");
            let no_start = self.words[self.pos].0;
            let arm_mode = match mode {
                ExpressionMode::SwitchLabel => mode,
                _ => ExpressionMode::Conditional,
            };
            let mut no_pos = no_start;
            let no = self.expression(0, &mut no_pos, arm_mode)?;
            expr = Expr::Conditional(
                Box::new(expr),
                Box::new(yes),
                Box::new(no),
                ConditionalSite {
                    start,
                    question,
                    arms: [
                        ConditionalArmSite {
                            start: yes_start,
                            value: yes_pos,
                            grouped: yes_grouped,
                        },
                        ConditionalArmSite {
                            start: no_start,
                            value: no_pos,
                            grouped: self.last_group == Some((no_start, self.pos)),
                        },
                    ],
                },
            );
        }
        if min == 0
            && mode.allows_assignment()
            && let Some(op) = self
                .peek()
                .strip_suffix('=')
                .and_then(BinaryOp::from_symbol)
        {
            let left = *offset;
            *offset = self.words[self.pos].0;
            self.pos += 1;
            let (rhs, right) = self.operand(0, mode)?;
            let site = OperatorSite {
                operator: *offset,
                left,
                right,
            };
            return Ok(Expr::Compound(Box::new(expr), op, Box::new(rhs), site).check_write(left));
        }
        if min == 0 && mode.allows_assignment() && self.take("=") {
            let target_site = *offset;
            *offset = self.words[self.pos - 1].0;
            if let Expr::Name(name, _) = &expr
                && let Some((_, written)) =
                    self.catch_writes.iter_mut().rev().find(|(n, _)| n == name)
            {
                *written = true;
            }
            expr = Expr::Assign(
                Box::new(expr),
                Box::new(self.located_expr_in(mode)?),
                *offset,
            )
            .check_write(target_site);
        }
        Ok(expr)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captures_print_without_addresses() {
        let capture = |site, pass| {
            Type::Capture(Box::new(CapturedType {
                pass,
                owner: "java/util/List".into(),
                site,
                index: 0,
                wildcard: Type::Wildcard,
                upper: Type::Object("java/lang/Object".into()),
            }))
        };
        let first = format!("{:?}", capture(0x1234_5678, CapturePass::Applicability(0x1111)));
        let second = format!("{:?}", capture(0x8765_4321, CapturePass::Applicability(0x2222)));
        assert_eq!(first, second);
    }
}
