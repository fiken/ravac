//! The `Type` model: variables, captures and the operations on types.

use super::*;

#[derive(Clone, PartialEq, Eq)]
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
    Array(Box<Type>, ArrayAnnotations),
    Object(ClassRef),
    Variable(Rc<str>, VariableBound),
    /// An inference variable (JLS 18.1.1), by index in its inference context. Behaves as a type
    /// variable bounded by `Object` outside inference.
    Inference(u32),
    Capture(Rc<CapturedType>),
    Intersection(Vec<Type>),
    Parameterized(ClassRef, Vec<Type>),
    Member(Box<Type>, Box<Type>),
    Wildcard,
    Extends(Box<Type>),
    Super(Box<Type>),
    Null,
    /// javac's error type: related to every reference type. It stands for the original type
    /// where there is one, which code and messages use.
    Error(Option<Box<Type>>),
    /// javac's `noType`, given to some bindings of erroneous patterns. Related like the error
    /// type.
    None,
}

/// The type annotations of an array type, as javac prints them. Equality and hashing ignore them.
#[derive(Clone, Default)]
pub struct ArrayAnnotations(Option<Rc<Vec<Rc<str>>>>);

impl ArrayAnnotations {
    pub fn list(&self) -> &[Rc<str>] {
        self.0.as_deref().map_or(&[], Vec::as_slice)
    }

    pub fn annotate(&mut self, annotation: Rc<str>) {
        Rc::make_mut(self.0.get_or_insert_default()).push(annotation);
    }
}

impl PartialEq for ArrayAnnotations {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for ArrayAnnotations {}

impl std::fmt::Debug for Type {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Float => f.write_str("Float"),
            Self::Double => f.write_str("Double"),
            Self::Char => f.write_str("Char"),
            Self::Byte => f.write_str("Byte"),
            Self::Short => f.write_str("Short"),
            Self::Long => f.write_str("Long"),
            Self::Boolean => f.write_str("Boolean"),
            Self::Int => f.write_str("Int"),
            Self::Void => f.write_str("Void"),
            Self::Array(element, _) => f.debug_tuple("Array").field(element).finish(),
            Self::Object(class) => f.debug_tuple("Object").field(class).finish(),
            Self::Variable(name, bound) => f.debug_tuple("Variable").field(name).field(bound).finish(),
            Self::Inference(index) => f.debug_tuple("Inference").field(index).finish(),
            Self::Capture(c) => f.debug_tuple("Capture").field(c).finish(),
            Self::Intersection(bounds) => f.debug_tuple("Intersection").field(bounds).finish(),
            Self::Parameterized(class, args) => {
                f.debug_tuple("Parameterized").field(class).field(args).finish()
            }
            Self::Member(outer, inner) => f.debug_tuple("Member").field(outer).field(inner).finish(),
            Self::Wildcard => f.write_str("Wildcard"),
            Self::Extends(bound) => f.debug_tuple("Extends").field(bound).finish(),
            Self::Super(bound) => f.debug_tuple("Super").field(bound).finish(),
            Self::Null => f.write_str("Null"),
            Self::Error(original) => f.debug_tuple("Error").field(original).finish(),
            Self::None => f.write_str("None"),
        }
    }
}

/// A class name in a type, with the type annotations of that use. Equality, order and hashing
/// see only the name, like javac's `isSameType`.
#[derive(Clone, Default)]
pub struct ClassRef {
    name: Rc<str>,
    meta: Option<Rc<TypeAnnotations>>,
}

/// Type annotations as javac prints them. The first `wildcard` belong to an enclosing wildcard,
/// which javac prints before its bound.
#[derive(Clone, Default)]
struct TypeAnnotations {
    wildcard: usize,
    list: Vec<Rc<str>>,
}

impl ClassRef {
    /// The type annotations, each printed as javac prints it.
    pub fn annotations(&self) -> &[Rc<str>] {
        self.meta.as_deref().map_or(&[], |m| m.list.as_slice())
    }

    pub fn annotate(&mut self, annotation: Rc<str>) {
        Rc::make_mut(self.meta.get_or_insert_default())
            .list
            .push(annotation);
    }

    /// Annotates the wildcard whose bound this is.
    pub fn annotate_wildcard(&mut self, annotation: Rc<str>) {
        let meta = Rc::make_mut(self.meta.get_or_insert_default());
        meta.list.insert(meta.wildcard, annotation);
        meta.wildcard += 1;
    }

    /// The bound without the annotations of its wildcard.
    pub fn without_wildcard(&self) -> Self {
        let mut class = self.clone();
        if let Some(meta) = &mut class.meta
            && meta.wildcard > 0
        {
            let list = meta.list[meta.wildcard..].to_vec();
            class.meta = (!list.is_empty()).then(|| Rc::new(TypeAnnotations { wildcard: 0, list }));
        }
        class
    }

    fn copy_annotations(&mut self, other: &Self) {
        self.meta.clone_from(&other.meta);
    }

    /// The same name without type annotations.
    pub fn plain(&self) -> Self {
        Self {
            name: self.name.clone(),
            meta: None,
        }
    }

    pub fn into_string(self) -> String {
        self.name.to_string()
    }

    pub fn as_str(&self) -> &str {
        &self.name
    }
}

impl std::ops::Deref for ClassRef {
    type Target = str;
    fn deref(&self) -> &str {
        &self.name
    }
}

impl std::borrow::Borrow<str> for ClassRef {
    fn borrow(&self) -> &str {
        &self.name
    }
}

impl AsRef<str> for ClassRef {
    fn as_ref(&self) -> &str {
        &self.name
    }
}

impl From<String> for ClassRef {
    fn from(name: String) -> Self {
        Self {
            name: name.into(),
            meta: None,
        }
    }
}

impl From<&str> for ClassRef {
    fn from(name: &str) -> Self {
        Self {
            name: name.into(),
            meta: None,
        }
    }
}

impl From<&String> for ClassRef {
    fn from(name: &String) -> Self {
        name.as_str().into()
    }
}

impl From<ClassRef> for String {
    fn from(class: ClassRef) -> Self {
        class.name.to_string()
    }
}

impl PartialEq for ClassRef {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.name, &other.name) || self.name == other.name
    }
}

impl Eq for ClassRef {}

impl PartialEq<str> for ClassRef {
    fn eq(&self, other: &str) -> bool {
        *self.name == *other
    }
}

impl PartialEq<&str> for ClassRef {
    fn eq(&self, other: &&str) -> bool {
        *self.name == **other
    }
}

impl PartialEq<String> for ClassRef {
    fn eq(&self, other: &String) -> bool {
        *self.name == **other
    }
}

impl PartialEq<ClassRef> for str {
    fn eq(&self, other: &ClassRef) -> bool {
        *self == *other.name
    }
}

impl PartialEq<ClassRef> for &str {
    fn eq(&self, other: &ClassRef) -> bool {
        **self == *other.name
    }
}

impl PartialEq<ClassRef> for String {
    fn eq(&self, other: &ClassRef) -> bool {
        **self == *other.name
    }
}

impl PartialOrd for ClassRef {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for ClassRef {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.name.cmp(&other.name)
    }
}

impl std::hash::Hash for ClassRef {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.name.hash(state);
    }
}

impl std::fmt::Debug for ClassRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.name.fmt(f)
    }
}

impl std::fmt::Display for ClassRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.name.fmt(f)
    }
}

/// `Object`, the bound of an inference variable outside inference.
fn object_bound() -> &'static VariableBound {
    thread_local! {
        static OBJECT: &'static VariableBound =
            Box::leak(Box::new(Type::Object("java/lang/Object".into()).into()));
    }
    OBJECT.with(|object| *object)
}

pub(crate) const FRESH_VARIABLE: &str = "#fresh.";

#[derive(Clone, Default, Debug)]
pub(crate) struct VariableDeclaration {
    resolved: std::cell::OnceCell<std::rc::Weak<Type>>,
    owner: Option<Rc<str>>,
    pub(super) hidden: bool,
    incomplete: bool,
    group: Option<Box<VariableGroup>>,
}

/// Fresh variables made together, whose own bounds only link each other.
#[derive(Clone, Debug)]
struct VariableGroup {
    declaration: Option<Rc<VariableDeclaration>>,
    /// Keeps the linked bounds alive.
    _bounds: Rc<[Rc<Type>]>,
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
    pub(super) declaration: Option<Rc<VariableDeclaration>>,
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

    /// Makes each of `bounds` keep the others alive.
    pub(crate) fn group<'a>(bounds: impl Iterator<Item = &'a mut Self>) {
        let bounds: Vec<_> = bounds.collect();
        let group: Rc<[Rc<Type>]> = bounds.iter().map(|b| b.upper.clone()).collect();
        for bound in bounds {
            let declaration = bound.declaration.take();
            bound.declaration = Some(Rc::new(VariableDeclaration {
                group: Some(Box::new(VariableGroup {
                    declaration: declaration.clone(),
                    _bounds: group.clone(),
                })),
                ..declaration.as_deref().cloned().unwrap_or_default()
            }));
        }
    }

    /// The declaration shared by the links to this variable.
    fn linked(&self) -> Option<&Rc<VariableDeclaration>> {
        let declaration = self.declaration.as_ref()?;
        match &declaration.group {
            Some(group) => group.declaration.as_ref(),
            None => Some(declaration),
        }
    }

    pub(crate) fn same_declaration(&self, other: &Self) -> bool {
        matches!((self.linked(), other.linked()), (Some(a), Some(b)) if Rc::ptr_eq(a, b))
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

/// Where capture conversion happened. Capturing again at the same site gives the same variables.
#[derive(Clone, Copy, Eq, Hash, PartialEq)]
pub enum CaptureSite {
    /// A conversion check outside any expression.
    None,
    /// An expression or type, by address.
    Node(usize),
    /// Part `n` of a node: a method reference's parameters and result, or a chain of captures.
    Part(usize, usize),
    /// A call's arguments, by source offset.
    Offset(usize),
    /// A bound of an intersection-typed receiver, by the receiver's address.
    Receiver(usize),
}

impl CaptureSite {
    pub fn of<T>(node: &T) -> Self {
        Self::Node(std::ptr::from_ref(node) as usize)
    }

    pub fn part<T>(node: &T, n: usize) -> Self {
        Self::Part(std::ptr::from_ref(node) as usize, n)
    }
}

#[derive(Clone)]
pub struct CapturedType {
    pub pass: CapturePass,
    pub owner: String,
    pub site: CaptureSite,
    pub index: usize,
    pub wildcard: Type,
    /// The bound. Captured variables inside it may carry a shorter bound than their own, see
    /// `unfolded`.
    pub upper: Type,
    pub(crate) link: CaptureLink,
}

/// The variable as its capture conversion made it, for the occurrences inside the bounds of
/// variables that refer to each other. `Classes::linked_captures` keeps it alive.
#[derive(Clone, Default)]
pub(crate) struct CaptureLink(Option<Rc<std::cell::OnceCell<std::rc::Weak<CapturedType>>>>);

impl CaptureLink {
    pub(crate) fn pending() -> Self {
        Self(Some(Rc::default()))
    }
}

impl CapturedType {
    /// The same variable with its whole bound. The bounds lead to each other without end.
    pub(crate) fn unfolded(self: &Rc<Self>) -> Rc<Self> {
        let link = self.link.0.as_ref().and_then(|link| link.get()?.upgrade());
        link.unwrap_or_else(|| self.clone())
    }

    /// Whether `unfolded` can lead back to a variable that it came from.
    pub(crate) fn linked(&self) -> bool {
        self.link.0.is_some()
    }

    pub(crate) fn link(self: &Rc<Self>) {
        if let Some(link) = &self.link.0 {
            let _ = link.set(Rc::downgrade(self));
        }
    }

    /// The whole bound, to give this occurrence another one.
    pub(crate) fn own_upper(this: &mut Rc<Self>) -> &mut Type {
        *this = this.unfolded();
        let this = Rc::make_mut(this);
        this.link = CaptureLink::default();
        &mut this.upper
    }
}

// `site` can hold an address, left out for the same reason.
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
            Self::Array(t, _) | Self::Extends(t) | Self::Super(t) => t.hash(state),
            Self::Object(name) => name.hash(state),
            Self::Variable(name, _) => name.hash(state),
            Self::Inference(index) => index.hash(state),
            Self::Capture(c) => (&c.owner, c.site, c.index, c.pass).hash(state),
            Self::Intersection(ts) => ts.hash(state),
            Self::Parameterized(name, args) => (name, args).hash(state),
            Self::Member(outer, inner) => (outer, inner).hash(state),
            _ => {}
        }
    }
}

impl Eq for CapturedType {}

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
    /// Equal types whose variables also share declarations. Captures and inference variables never
    /// match.
    pub(crate) fn same_links(&self, other: &Type) -> bool {
        match (self, other) {
            (Self::Variable(_, a), Self::Variable(_, b)) => match (a.linked(), b.linked()) {
                (Some(x), Some(y)) => Rc::ptr_eq(x, y),
                (None, None) => true,
                _ => false,
            },
            (Self::Array(a, _), Self::Array(b, _))
            | (Self::Extends(a), Self::Extends(b))
            | (Self::Super(a), Self::Super(b)) => a.same_links(b),
            (Self::Parameterized(_, a), Self::Parameterized(_, b))
            | (Self::Intersection(a), Self::Intersection(b)) => {
                a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.same_links(b))
            }
            (Self::Member(a, x), Self::Member(b, y)) => a.same_links(b) && x.same_links(y),
            (Self::Capture(_), _) | (Self::Inference(_), _) => false,
            _ => true,
        }
    }

    /// javac's error type for `original`.
    pub fn erroneous_type(original: Type) -> Self {
        match original {
            Self::Error(_) | Self::None => original,
            other => Self::Error(Some(Box::new(other))),
        }
    }

    /// javac's error type or `noType`, or a variable or capture bounded by one.
    pub fn is_error(&self) -> bool {
        matches!(self.member_lookup_bound(), Self::Error(_) | Self::None)
    }

    /// The type an error type stands for.
    pub fn original(&self) -> &Self {
        match self {
            Self::Error(Some(original)) => original,
            other => other,
        }
    }

    /// `None` for the error type.
    pub fn non_error(self) -> Option<Self> {
        (!matches!(self, Self::Error(_))).then_some(self)
    }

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

    /// Whether the type is an intersection that javac's `makeIntersectionType` gives the erasure
    /// `Object`, because a variable comes first.
    pub(crate) fn variable_first(&self) -> bool {
        let first = self.intersection_bounds().and_then(<[Type]>::first);
        matches!(first, Some(Self::Variable(..) | Self::Capture(_)))
    }

    pub fn width(&self) -> i32 {
        match self {
            Self::Error(Some(original)) => original.width(),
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
            Self::Array(ty, _) => ty.erroneous(missing),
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
            Self::Inference(_) => Some("java/lang/Object".into()),
            Self::Capture(c) => c.upper.class_name(),
            Self::Intersection(bounds) => bounds[0].class_name(),
            Self::Array(..) => Some(self.descriptor().into()),
            Self::Error(Some(original)) => original.class_name(),
            _ => self.declared_name().map(Into::into),
        }
    }
    pub fn unbounded_wildcard(&self) -> bool {
        matches!(self, Self::Wildcard)
            || matches!(self, Self::Extends(bound) if bound.unbounded_wildcard()
                || matches!(&**bound, Self::Object(name) if name == "java/lang/Object"))
    }

    /// A declared or captured type variable.
    pub(crate) fn type_variable(&self) -> bool {
        matches!(self, Self::Variable(..) | Self::Capture(_))
    }

    /// A type that can enclose an inner class type: one with type arguments, or a type variable.
    pub(crate) fn encloses(&self) -> bool {
        matches!(self, Self::Parameterized(..) | Self::Member(..)) || self.type_variable()
    }

    /// The class of a type without type arguments that a type variable encloses. Raw to javac.
    pub(crate) fn raw_in_variable(&self) -> Option<&ClassRef> {
        match self {
            Self::Member(outer, inner) if outer.type_variable() || outer.raw_in_variable().is_some() => match &**inner {
                Self::Object(name) => Some(name),
                _ => None,
            },
            _ => None,
        }
    }

    /// Whether a type variable encloses a class named in the type, or with `generic` a class
    /// with type arguments. Source code has no such type.
    pub(crate) fn enclosed_by_variable(&self, generic: bool) -> bool {
        match self {
            Self::Array(t, _) | Self::Extends(t) | Self::Super(t) => t.enclosed_by_variable(generic),
            Self::Parameterized(_, args) => args.iter().any(|t| t.enclosed_by_variable(generic)),
            Self::Member(outer, inner) => {
                outer.type_variable() && (!generic || matches!(**inner, Self::Parameterized(..)))
                    || outer.enclosed_by_variable(generic)
                    || inner.enclosed_by_variable(generic)
            }
            _ => false,
        }
    }

    /// The wildcard `? extends self`, where `self` can be a wildcard substituted for a variable.
    pub(crate) fn upper_wildcard(self) -> Self {
        match self {
            Self::Wildcard | Self::Extends(_) => self,
            bound => Self::Extends(Box::new(bound)),
        }
    }

    /// The wildcard `? super self`. Every type contains the lower bound of `? extends X`.
    pub(crate) fn lower_wildcard(self) -> Self {
        match self {
            Self::Wildcard | Self::Extends(_) => Self::Wildcard,
            Self::Super(_) => self,
            bound => Self::Super(Box::new(bound)),
        }
    }

    /// javac's null type is no subtype of a wildcard without a lower bound.
    pub(crate) fn accepts_null(&self) -> bool {
        self.reference() && !matches!(self, Self::Wildcard | Self::Extends(_))
    }

    pub fn reifiable(&self) -> bool {
        match self {
            Self::Variable(..) | Self::Inference(_) | Self::Intersection(_) | Self::Capture(_) => {
                false
            }
            Self::Array(element, _) => element.reifiable(),
            Self::Member(outer, inner) => outer.reifiable() && inner.reifiable(),
            Self::Parameterized(_, args) => args.iter().all(Self::unbounded_wildcard),
            _ => true,
        }
    }
    /// A type variable's bound; an inference variable's is `Object`.
    pub(crate) fn variable_bound(&self) -> Option<&VariableBound> {
        match self {
            Self::Variable(_, bound) => Some(bound),
            Self::Inference(_) => Some(object_bound()),
            _ => None,
        }
    }

    pub fn member_lookup_bound(&self) -> &Self {
        match self {
            Self::Variable(_, bound) => bound.member_lookup_bound(),
            Self::Inference(_) => object_bound().member_lookup_bound(),
            Self::Capture(c) => c.upper.member_lookup_bound(),
            ty => ty,
        }
    }

    pub fn capture_upper_bound(&self) -> Self {
        match self {
            Self::Capture(c) => c.unfolded().upper.capture_upper_bound(),
            t => t.clone(),
        }
    }

    pub fn read_type(self) -> Self {
        match self {
            Self::Extends(bound) => *bound,
            Self::Super(_) | Self::Wildcard => Self::Object("java/lang/Object".into()),
            other => other,
        }
    }
    pub(super) fn with_dimensions(self, n: usize) -> Result<Type> {
        if n > 255 {
            return Err("array exceeds JVM dimension limit".into());
        }
        Ok(self.array_of(n))
    }
    pub fn array_of(self, dimensions: usize) -> Self {
        (0..dimensions).fold(self, |t, _| Self::Array(Box::new(t), ArrayAnnotations::default()))
    }
    pub(crate) fn denotable(&self) -> bool {
        match self {
            Self::Variable(name, _) if name.starts_with(FRESH_VARIABLE) => false,
            Self::Intersection(_) | Self::Capture(_) => false,
            Self::Array(t, _) | Self::Super(t) | Self::Extends(t) => t.denotable(),
            Self::Member(owner, member) => owner.denotable() && member.denotable(),
            Self::Parameterized(_, args) => args.iter().all(Self::denotable),
            _ => true,
        }
    }

    pub(crate) fn contains_variable(&self, check: &impl Fn(&Type) -> bool) -> bool {
        match self {
            Self::Variable(..) | Self::Inference(_) => check(self),
            Self::Array(t, _) | Self::Super(t) | Self::Extends(t) => t.contains_variable(check),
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

    pub(crate) fn mentions_member(&self) -> bool {
        match self {
            Self::Member(..) => true,
            Self::Capture(c) => c.upper.mentions_member(),
            Self::Array(t, _) | Self::Super(t) | Self::Extends(t) => t.mentions_member(),
            Self::Intersection(ts) | Self::Parameterized(_, ts) => ts.iter().any(Self::mentions_member),
            _ => false,
        }
    }

    pub(crate) fn contains_capture(&self) -> bool {
        match self {
            Self::Capture(_) => true,
            Self::Variable(_, t) => t.contains_capture(),
            Self::Array(t, _) | Self::Super(t) | Self::Extends(t) => t.contains_capture(),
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
            Self::Capture(c) => c.site == CaptureSite::of(expr),
            Self::Parameterized(_, args) | Self::Intersection(args) => {
                args.iter().any(|t| t.captures_from(expr))
            }
            Self::Array(t, _) | Self::Super(t) | Self::Extends(t) => t.captures_from(expr),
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
            Self::Array(element, _) => {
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
            Self::Error(Some(original)) => original.push_descriptor(out),
            Self::Error(None) | Self::None => out.push_str("Ljava/lang/Object;"),
            Self::Member(_, t) | Self::Extends(t) => t.push_descriptor(out),
            Self::Variable(_, bound) => bound.push_descriptor(out),
            Self::Inference(_) => out.push_str("Ljava/lang/Object;"),
            Self::Capture(c) => c.upper.push_descriptor(out),
            Self::Intersection(_) if self.variable_first() => {
                out.push_str("Ljava/lang/Object;");
            }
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
    /// A wildcard bound without the annotations of its wildcard.
    pub fn without_wildcard_annotations(&self) -> Self {
        match self {
            Self::Object(class) => Self::Object(class.without_wildcard()),
            Self::Parameterized(class, args) => {
                Self::Parameterized(class.without_wildcard(), args.clone())
            }
            other => other.clone(),
        }
    }

    pub fn erased(&self) -> Self {
        match self {
            Self::Array(element, _) => element.erased().array_of(1),
            Self::Variable(_, bound) => bound.erased(),
            Self::Inference(_) => Self::Object("java/lang/Object".into()),
            Self::Extends(bound) => bound.erased(),
            Self::Capture(c) => c.upper.erased(),
            Self::Intersection(_) if self.variable_first() => {
                Self::Object("java/lang/Object".into())
            }
            Self::Intersection(bounds) => bounds[0].erased(),
            Self::Member(_, inner) => inner.erased(),
            Self::Parameterized(name, _) | Self::Object(name) => Self::Object(name.plain()),
            Self::Super(_) | Self::Wildcard => Self::Object("java/lang/Object".into()),
            Self::Error(Some(original)) => original.erased(),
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
            Self::Member(outer, inner) if outer.type_variable() => inner.push_signature(out),
            Self::Member(outer, inner) => {
                outer.push_signature(out);
                out.pop();
                out.push('.');
                let start = out.len();
                inner.push_signature(out);
                let prefix = outer.class_name().unwrap().len() + 2;
                out.replace_range(start..start + prefix, "");
            }
            Self::Array(element, _) => {
                out.push('[');
                element.push_signature(out);
            }
            Self::Variable(name, _) => {
                out.push('T');
                out.push_str(name);
                out.push(';');
            }
            Self::Inference(index) => {
                use std::fmt::Write;
                let _ = write!(out, "T\u{1}{index};");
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
            Self::Array(element, _) => element.signature_is_descriptor(),
            Self::Member(..)
            | Self::Variable(..)
            | Self::Inference(_)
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
                | Self::Inference(_)
                | Self::Capture(_)
                | Self::Intersection(_)
                | Self::Object(_)
                | Self::Member(..)
                | Self::Parameterized(..)
                | Self::Array(..)
                | Self::Null
                | Self::Error(_)
                | Self::None
                | Self::Extends(_)
                | Self::Super(_)
                | Self::Wildcard
        )
    }
}

/// Copies the type annotations of `from` onto `to` where the two have the same shape.
pub(crate) fn copy_type_annotations(to: &mut Type, from: &Type) {
    match (to, from) {
        (Type::Object(a), Type::Object(b)) if a == b => a.copy_annotations(b),
        (Type::Parameterized(a, xs), Type::Parameterized(b, ys)) if a == b => {
            a.copy_annotations(b);
            for (x, y) in xs.iter_mut().zip(ys) {
                copy_type_annotations(x, y);
            }
        }
        (Type::Array(x, a), Type::Array(y, b)) => {
            a.clone_from(b);
            copy_type_annotations(x, y);
        }
        (Type::Extends(x), Type::Extends(y)) | (Type::Super(x), Type::Super(y)) => {
            copy_type_annotations(x, y);
        }
        (Type::Member(o, x), Type::Member(p, y)) => {
            copy_type_annotations(o, p);
            copy_type_annotations(x, y);
        }
        _ => {}
    }
}

pub(crate) fn map_variables(t: &Type, replace: &impl Fn(&str, &Type) -> Option<Type>) -> Type {
    map_variable_bounds(t, &mut |name, bound| replace(name, bound))
}

pub(crate) fn map_variable_bounds(
    t: &Type,
    replace: &mut impl FnMut(&str, &VariableBound) -> Option<Type>,
) -> Type {
    map_leaves(t, &mut |t| match t {
        Type::Variable(n, bound) => replace(n, bound),
        _ => None,
    })
}

/// Replaces inference variables; `replace` gets the index.
pub(crate) fn map_inference(t: &Type, replace: &mut impl FnMut(u32) -> Option<Type>) -> Type {
    map_leaves(t, &mut |t| match t {
        Type::Inference(index) => replace(*index),
        _ => None,
    })
}

/// Map intersection components before their enclosing intersections.
pub(crate) fn map_intersections(t: &Type, replace: &mut impl FnMut(&[Type]) -> Type) -> Type {
    map_leaves(t, &mut |t| match t {
        Type::Intersection(parts) => Some(replace(parts)),
        _ => None,
    })
}

fn map_leaves(t: &Type, replace: &mut impl FnMut(&Type) -> Option<Type>) -> Type {
    match t {
        Type::Variable(..) | Type::Inference(_) => replace(t).unwrap_or_else(|| t.clone()),
        Type::Parameterized(n, args) => Type::Parameterized(
            n.clone(),
            args.iter().map(|t| map_leaves(t, replace)).collect(),
        ),
        Type::Intersection(bounds) => {
            let ty = Type::Intersection(bounds.iter().map(|t| map_leaves(t, replace)).collect());
            replace(&ty).unwrap_or(ty)
        }
        Type::Member(outer, inner) => Type::Member(
            Box::new(map_leaves(outer, replace)),
            Box::new(map_leaves(inner, replace)),
        ),
        Type::Array(t, _) => map_leaves(t, replace).array_of(1),
        Type::Extends(t) => Type::Extends(Box::new(map_leaves(t, replace))),
        Type::Super(t) => Type::Super(Box::new(map_leaves(t, replace))),
        _ => t.clone(),
    }
}
