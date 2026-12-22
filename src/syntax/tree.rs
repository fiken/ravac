//! The syntax tree: classes, members, statements and expressions.

use super::*;

/// The name javac's parser gives a missing identifier (`names.error`), unique per token.
pub fn error_name(pos: usize) -> String {
    format!("<error:{pos}>")
}

/// The name of an unnamed variable `_`, unique per token.
pub fn unnamed_name(pos: usize) -> String {
    format!("<unnamed:{pos}>")
}

pub fn is_error_name(name: &str) -> bool {
    name.starts_with("<error:")
}

pub fn is_unnamed_name(name: &str) -> bool {
    name.starts_with("<unnamed:")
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
pub(super) const SYNCHRONIZED: u16 = 0x0020;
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
    pub omitted: std::cell::Cell<bool>,
    pub first_argument: Option<usize>,
    pub qualified: bool,
    pub diamond: bool,
    pub generic_parent: std::cell::OnceCell<Type>,
    pub(crate) probed_parent: std::cell::RefCell<Option<Type>>,
    pub diamond_outer: Option<Box<Type>>,
    pub super_constructor: std::cell::OnceCell<SuperConstructor>,
    pub enclosing_method: Option<(String, String)>,
    /// Offset of the innermost lambda in the enclosing class that declares the class.
    pub lambda: Option<usize>,
    /// Whether the class was compiled where it is created, with its member classes.
    pub compiled: std::cell::Cell<bool>,
    /// The variables in scope where creating the class failed, for its member classes.
    pub failed_bindings: std::cell::Cell<Option<Vec<Capture>>>,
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
    /// Created in a guard, which javac's `FlowAnalyzer` does not scan.
    pub in_guard: std::cell::Cell<bool>,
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
    pub uninitialized: std::cell::RefCell<Vec<UninitializedUse>>,
    /// The variable's name, or `variable` if the name means another variable in the class.
    pub local: String,
    /// The variable's name and the class whose method declares it, `name@Class`.
    pub variable: String,
    pub field: Field,
    pub used: std::cell::Cell<bool>,
}

/// A read of a captured variable before its assignment.
#[derive(Clone)]
pub struct UninitializedUse {
    pub offset: usize,
    /// The class containing it.
    pub class: String,
    /// Whether it is in a field initializer or initializer block.
    pub initializer: bool,
}

impl Capture {
    /// A capture of the same variable in an inner class.
    pub fn inner(&self) -> Self {
        Self {
            erroneous: self.erroneous,
            resource_use: self.resource_use.clone(),
            initially_unassigned: self.initially_unassigned,
            readonly: self.readonly,
            reads: Default::default(),
            writes: Default::default(),
            uninitialized: Default::default(),
            local: self.local.clone(),
            variable: self.variable.clone(),
            field: Field {
                offset: None,
                binary_signature: None,
                initializer: None,
                annotations: Default::default(),
                deprecated: false,
                constant: self.field.constant.clone(),
                name: self.field.name.clone(),
                ty: self.field.ty.clone(),
                flags: self.field.flags,
            },
            used: Default::default(),
        }
    }

    /// Adds the uses of the variable in an inner class.
    pub fn add_uses(&self, inner: &Capture) {
        let mut reads = self.reads.borrow_mut();
        reads.extend(inner.reads.borrow().iter().copied());
        reads.sort_by_key(|(offset, _)| *offset);
        let mut writes = self.writes.borrow_mut();
        writes.extend(inner.writes.borrow().iter().copied());
        writes.sort_by_key(|(offset, _)| *offset);
        let mut uninitialized = self.uninitialized.borrow_mut();
        uninitialized.extend(inner.uninitialized.borrow().iter().cloned());
    }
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
pub(super) struct InitializerContext {
    pub(super) is_static: bool,
    /// Whether an interface field has the modifier `static`, which is implied.
    pub(super) written_static: bool,
    pub(super) outer_lambdas: usize,
    pub(super) field: Option<usize>,
}

pub(super) struct RecordConstructor {
    pub(super) class_depth: usize,
    pub(super) lambda_depth: usize,
    pub(super) first_is_this: Option<bool>,
}

#[derive(Default)]
pub struct LocalClass {
    /// Declared in a guard, like `Anonymous::in_guard`.
    pub in_guard: std::cell::Cell<bool>,
    pub omitted: std::cell::Cell<bool>,
    pub name_conflict: Option<LocalNameConflict>,
    pub initializer: Option<LocalInitializer>,
    pub bindings: std::cell::OnceCell<Vec<Capture>>,
    /// Constant variables of the enclosing method in scope, which annotations may name.
    pub constants: std::cell::OnceCell<Vec<Field>>,
    pub has_outer: std::cell::Cell<bool>,
    pub name: String,
    pub enclosing_method: Option<(String, String)>,
    /// The declaration type when a bound names a type variable of the enclosing scope, which
    /// the signature alone cannot resolve.
    pub declaration: std::cell::OnceCell<Type>,
    /// As for `Anonymous`.
    pub lambda: Option<usize>,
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
    /// The position of `<`.
    pub application: Option<usize>,
    pub offset: usize,
    pub qualifiers: Vec<(String, usize)>,
}

#[derive(Default)]
pub struct HierarchySites {
    pub(super) implicit_class: bool,
    pub start: usize,
    pub(super) static_boundary: usize,
    pub inner_depth: usize,
    /// Names of the interface fields with the modifier `static`, which is implied.
    pub static_fields: Vec<usize>,
    /// Names of the instance fields with an initializer, and where their declarations start.
    pub initialized_fields: Vec<(usize, usize)>,
    /// Whether the initializer of such a field declares the class.
    pub in_static_field: bool,
    pub unresolved_supertype: bool,
    pub invalid_parent: bool,
    pub duplicate_fields: bool,
    pub implicit_enum_abstract: std::cell::Cell<bool>,
    pub parameterized: bool,
    pub(super) strict_context: bool,
    /// Whether the declaration has the modifier `static` or is a member of an interface.
    pub declared_static: bool,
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
    /// Enclosing variables visible to a local class, or named by the
    /// bounds of its member classes. Signatures alone cannot resolve them.
    pub enclosing_variables: Vec<(String, Type)>,
    /// For a member of a generic local class with `enclosing_variables`, the formals of the
    /// types enclosing an instance, outermost first.
    pub outer_parameters: Vec<Type>,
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
    /// Binary members refer to classes visible to their declaring module.
    pub binary_on_class_path: bool,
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
    /// The classes in a local or anonymous class whose members copy captures, in the order javac
    /// 25's `Lower` finds their free variables.
    pub free_variable_order: std::cell::OnceCell<indexmap::IndexSet<String>>,
    pub sealing: Sealing,
    pub anonymous: Option<Box<Anonymous>>,
    pub components: Option<Vec<RecordComponent>>,
    pub enclosing: Option<String>,
    pub member_name: Option<String>,
    pub nested: Vec<String>,
    pub signature: Option<String>,
    /// `declaration_type` for the signature it was computed from.
    pub declaration_type_cache: std::cell::RefCell<Option<(Option<String>, Type)>>,
    /// The first visible field of each name, with the field count it was built for.
    pub field_index: std::cell::OnceCell<(usize, crate::hash::HashMap<Box<str>, usize>)>,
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
    /// The superclass and the interfaces as the header names them.
    pub(crate) fn declared_parents(&self) -> Vec<Type> {
        let sites = self.hierarchy_sites.as_deref();
        let parent = self.parent.iter().map(|name| (name, sites.and_then(|s| s.parent.as_ref())));
        let interfaces = self.interfaces.iter().enumerate();
        let interfaces = interfaces.map(|(i, name)| (name, sites.and_then(|s| s.interfaces.get(i))));
        parent
            .chain(interfaces)
            .map(|(name, site)| {
                site.and_then(|s| s.declared_type.as_deref())
                    .cloned()
                    .unwrap_or_else(|| Type::Object(name.clone().into()))
            })
            .collect()
    }

    /// The first field named `name` that is not a hidden synthetic one.
    pub fn visible_field(&self, name: &str) -> Option<&Field> {
        let scan = || {
            self.fields
                .iter()
                .find(|f| f.name == name && !f.hidden_synthetic())
        };
        if self.fields.len() < 32 {
            return scan();
        }
        let (count, index) = self.field_index.get_or_init(|| {
            let mut index = crate::hash::HashMap::default();
            for (i, field) in self.fields.iter().enumerate() {
                if !field.hidden_synthetic() {
                    index.entry(field.name.as_str().into()).or_insert(i);
                }
            }
            (self.fields.len(), index)
        });
        if *count != self.fields.len() {
            return scan();
        }
        index.get(name).map(|&i| &self.fields[i])
    }

    /// Where javac positions the members it adds to the class.
    pub(crate) fn generated_start(&self) -> Option<usize> {
        self.hierarchy_sites.as_ref().map(|s| {
            if self.anonymous.is_some() { s.declaration } else { s.start }
        })
    }

    pub fn implicitly_declared(&self) -> bool {
        self.hierarchy_sites
            .as_ref()
            .is_some_and(|s| s.implicit_class)
    }

    pub(crate) fn erroneous_formals(&self, method: Option<&Method>) -> &[usize] {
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

    /// Whether a static member of the enclosing class declares this local or anonymous class.
    pub fn in_static_member(&self) -> bool {
        self.anonymous.is_some() && self.flags & ENUM != 0
            || (self.local.is_some() || self.anonymous.is_some())
                && self.hierarchy_sites.as_ref().is_some_and(|s| {
                s.static_boundary > 0 && s.static_boundary + 1 == self.imports.lexical_owners.len()
            })
    }

    /// Whether the class is enclosed by the one declaring the local class `target`.
    pub fn within_declarer(&self, target: &Class) -> bool {
        let declared = self.imports.local_types.iter().find(|t| t.binary == target.name);
        declared.is_some_and(|t| t.owner_depth < self.imports.lexical_owners.len())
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

    /// The lambda in the enclosing class that declares the class.
    pub fn declaring_lambda(&self) -> Option<usize> {
        let anonymous = self.anonymous.as_ref().and_then(|a| a.lambda);
        anonymous.or_else(|| self.local.as_ref()?.lambda)
    }

    pub fn in_lambda(&self) -> bool {
        self.declaring_lambda().is_some()
    }

    /// Method declaring the class, excluding initializers referenced by `enclosing_method`.
    pub fn declaring_method(&self) -> Option<&(String, String)> {
        self.enclosing_method()
            .filter(|(name, desc)| name != "<clinit>" && !desc.is_empty())
    }

    /// `declaring_method` among the methods of `owner`, the enclosing class.
    pub fn declaring_method_in<'a>(&self, owner: &'a Class) -> Option<&'a Method> {
        let (name, desc) = self.declaring_method()?;
        let mut methods = owner.methods.iter().filter(|m| m.name == *name);
        methods.find(|m| owner.source_descriptor(m) == *desc)
    }

    /// The descriptor of the method as declared, without an enum constructor's name and ordinal.
    pub fn source_descriptor(&self, method: &Method) -> String {
        let desc = method.descriptor();
        match method.name == "<init>" && self.is_enum_declaration() {
            true => desc.replacen("(Ljava/lang/String;I", "(", 1),
            false => desc,
        }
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
        } else if self.is_enum_declaration() || self.anonymous.is_some() && self.flags & ENUM != 0 {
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
        if let Some(declared) = self.local.as_ref().and_then(|l| l.declaration.get()) {
            return declared.clone();
        }
        if let Some((signature, ty)) = &*self.declaration_type_cache.borrow()
            && *signature == self.signature
        {
            return ty.clone();
        }
        let ty = self.declaration_type_uncached();
        *self.declaration_type_cache.borrow_mut() = Some((self.signature.clone(), ty.clone()));
        ty
    }

    fn declaration_type_uncached(&self) -> Type {
        let Some(params) = self
            .signature
            .as_deref()
            .and_then(|s| {
                crate::signature::scoped_parameters(s, &|name| {
                    let known = &self.hierarchy_sites.as_ref()?.enclosing_variables;
                    Some(known.iter().find(|(n, _)| n == name)?.1.clone())
                })
            })
        else {
            return Type::Object(self.name.clone().into());
        };
        Type::Parameterized(
            self.name.clone().into(),
            params.into_iter().map(|(_, ty)| ty).collect(),
        )
    }

    pub(super) fn declaration_type_in(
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
                |args| Type::Parameterized(self.name.clone().into(), args),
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

    /// The variables a local or anonymous class can capture, with their uses.
    pub fn bindings(&self) -> Option<&Vec<Capture>> {
        match &self.anonymous {
            Some(anonymous) => anonymous.bindings.get(),
            None => self.local.as_ref()?.bindings.get(),
        }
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

    pub(super) fn module_info(annotations: Vec<Annotation>, imports: Imports) -> Self {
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
            declaration_type_cache: Default::default(),
            field_index: Default::default(),
            binary_on_class_path: false,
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
            free_variable_order: Default::default(),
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
    pub body_end: usize,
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
    /// A copy where `_` labels have the selector's type, if there are any.
    pub fn type_unnamed_labels(&self, selector: &Type) -> Option<Self> {
        let untyped = |label: &CaseLabel| {
            matches!(label, CaseLabel::Pattern(Pattern::Bind(local, _), _) if local.ty.is_none())
        };
        if !self.groups.iter().any(|g| g.labels.iter().any(untyped)) {
            return None;
        }
        let mut typed = self.clone();
        for label in typed.groups.iter_mut().flat_map(|g| &mut g.labels) {
            if let CaseLabel::Pattern(Pattern::Bind(local, _), _) = label {
                local.ty.get_or_insert_with(|| selector.clone());
            }
        }
        Some(typed)
    }

    /// javac's `Gen.hasTry`: a switch expression containing a `try` that `Lower.visitTry` keeps
    /// stashes the operand stack. The scan includes nested switch expressions and stops at lambdas
    /// and classes.
    pub fn has_try(&self) -> bool {
        fn nested(expr: &Expr) -> bool {
            expr.contains_switch()
        }
        fn head(switch: &Switch) -> bool {
            nested(&switch.selector)
                || switch
                    .groups
                    .iter()
                    .any(|g| g.guard.as_ref().is_some_and(|(guard, _)| nested(guard)))
        }
        fn operands(statement: &Statement) -> bool {
            match &statement.kind {
                Stmt::Assert(test, detail) => nested(test) || detail.as_ref().is_some_and(nested),
                Stmt::Yield { value, .. }
                | Stmt::Local(_, Some(value))
                | Stmt::ForEach(_, value, _, _) => nested(&value.expr),
                Stmt::Synchronized(value, _, _)
                | Stmt::Resource(_, value, ..)
                | Stmt::Throw(value)
                | Stmt::Eval(value)
                | Stmt::DoWhile(_, value, _)
                | Stmt::If(value, ..)
                | Stmt::Loop(Some(value), ..) => nested(value),
                Stmt::Assign(target, value) => nested(target) || nested(&value.expr),
                Stmt::Switch(switch) => head(switch),
                _ => false,
            }
        }
        fn any(body: &[Statement]) -> bool {
            body.iter().any(|statement| operands(statement) || match &statement.kind {
                // Lower drops the `try` of a resource without a body, keeping only the close.
                Stmt::Resource(_, _, body, _) => !body.is_empty(),
                Stmt::Try(body, _, _) => !body.is_empty(),
                Stmt::Finally(body, cleanup, _) => match body.as_slice() {
                    _ if cleanup.is_empty() => any(body),
                    [
                        Statement {
                            kind: Stmt::Try(inner, _, _),
                            ..
                        },
                    ] if inner.is_empty() => any(cleanup),
                    [] => any(cleanup),
                    _ => true,
                },
                Stmt::Block(body, _)
                | Stmt::Locals(body)
                | Stmt::For(body)
                | Stmt::Labeled(_, _, body)
                | Stmt::ForEach(_, _, body, _)
                | Stmt::Synchronized(_, body, _)
                | Stmt::DoWhile(body, _, _) => any(body),
                Stmt::Loop(_, body, update, _) => any(body) || any(update),
                Stmt::If(_, yes, no, _) => any(yes) || any(no),
                Stmt::Switch(switch) => switch.groups.iter().any(|g| any(&g.body)),
                _ => false,
            })
        }
        head(self) || self.groups.iter().any(|g| any(&g.body))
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

impl SwitchGroup {
    /// Where the first pattern label starts.
    pub fn pattern_start(&self) -> Option<usize> {
        self.labels.iter().find_map(|label| match label {
            CaseLabel::Pattern(Pattern::Record(record), _) => Some(record.span.start),
            CaseLabel::Pattern(Pattern::Bind(local, _), _) => Some(local.type_offset),
            _ => None,
        })
    }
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
pub struct FinallySite {
    pub body: usize,
    pub body_end: usize,
    pub start: usize,
    pub end: usize,
}

#[derive(Clone, Copy)]
pub struct LoopSite {
    pub body: usize,
    /// javac's position of the condition.
    pub condition: usize,
}

#[derive(Clone, Copy)]
pub struct ForEachSite {
    /// Where the iterated expression starts.
    pub iterable: usize,
    /// javac's `TreeInfo.endPos` of the body.
    pub body_end: usize,
}

#[derive(Clone, Copy)]
pub struct ResourceSite {
    pub variable: usize,
    pub statement: usize,
    pub body_end: usize,
}

#[derive(Clone, Copy)]
pub struct ConditionalSite {
    pub grouped: bool,
    pub start: usize,
    /// javac's position of the condition.
    pub condition: usize,
    pub question: usize,
    pub arms: [ConditionalArmSite; 2],
}

#[derive(Clone, Copy)]
pub struct ConditionalArmSite {
    pub may_have_switch: bool,
    pub start: usize,
    pub value: usize,
    pub grouped: bool,
}

#[derive(Clone)]
pub struct LocatedExpr {
    pub expr: Expr,
    pub offset: Option<usize>,
}

impl ConditionalArmSite {
    /// javac's position of the arm.
    pub fn position(&self) -> usize {
        if self.grouped { self.start } else { self.value }
    }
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
    pub(super) fn at(self, offset: usize) -> Statement {
        Statement {
            offset: Some(offset),
            kind: self,
        }
    }
}

impl Statement {
    /// The statements that javac has for it: one for each declared local.
    pub fn each(&self) -> &[Statement] {
        match &self.kind {
            Stmt::Locals(items) => items,
            _ => std::slice::from_ref(self),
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
    /// The offsets of the block and its closing brace are last.
    Synchronized(Expr, Vec<Statement>, (usize, usize)),
    Switch(Switch),
    Yield {
        value: LocatedExpr,
        parenthesized: Option<usize>,
    },
    /// The end of the body is last.
    Try(Vec<Statement>, Vec<Catch>, usize),
    Finally(Vec<Statement>, Vec<Statement>, FinallySite),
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
    ForEach(Box<LocalDecl>, LocatedExpr, Vec<Statement>, ForEachSite),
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
    Loop(Option<Expr>, Vec<Statement>, Vec<Statement>, LoopSite),
    /// javac's position of the condition is last.
    DoWhile(Vec<Statement>, Expr, usize),
    Locals(Vec<Statement>),
    If(Expr, Vec<Statement>, Vec<Statement>, bool),
    /// The closing brace is last, unless the block only holds a `try` statement.
    Block(Vec<Statement>, Option<usize>),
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
    /// The body is an expression in parentheses.
    pub grouped_body: bool,
    pub body_offset: usize,
    /// End of the body (the closing `}` for a block).
    pub body_end: usize,
    pub parameter_annotations: Vec<Vec<Annotation>>,
    pub explicit_types: Vec<Type>,
    /// Explicit parameters whose type javac attributes as erroneous.
    pub erroneous_parameters: Vec<usize>,
    pub params: Vec<String>,
    /// Unqualified calls in the body, with their argument counts for receiver capture.
    pub unqualified_calls: Box<[(String, usize)]>,
    /// Names and their first offsets in the body in source order, with `<new>X` after `new X` and
    /// `<super>X` before the body of an anonymous class.
    pub names: indexmap::IndexMap<String, usize>,
    pub body: LambdaBody,
}

pub(super) struct CreationSite {
    pub(super) name: usize,
    pub(super) arguments: Option<usize>,
    pub(super) diamond: bool,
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

    pub(super) fn from_symbol(symbol: &str) -> Option<Self> {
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
pub struct InvalidWrite {
    /// The operator of a compound assignment, `++` or `--`.
    pub op: Option<&'static str>,
    pub site: OperatorSite,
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
    /// The type arguments of a call, by the first one.
    Arguments(usize),
    /// The qualifier type of a method reference.
    Qualifier(usize),
}

pub type TypeApplications = HashMap<TypeUseSite, std::rc::Rc<[TypeApplication]>>;

pub struct TypeApplication {
    pub ty: Type,
    /// The position of `<`.
    pub open: usize,
    pub arguments: Vec<usize>,
}

impl TypeApplication {
    /// The position of an argument with javac's error type, which is within all bounds.
    pub const ERRONEOUS: usize = usize::MAX;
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
    /// javac's preferred positions of the elements and that of the closing brace follow.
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
    /// the error type. The flag preserves diamond for argument deferral.
    Erroneous(usize, Box<[Expr]>, bool),
    /// A value at this position whose type the context can never accept, as in `if (1)`.
    Misplaced(Box<Expr>, usize),
    InvalidWrite(Box<Expr>, Option<Box<Expr>>, InvalidWrite),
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
    pub(super) fn erroneous(site: usize) -> Self {
        Self::Erroneous(site, Box::default(), false)
    }

    fn misplaced(self, at: usize, invalid: impl FnOnce(&Self) -> bool) -> Self {
        let unpositioned = matches!(
            self,
            Self::Long(_)
                | Self::Float(_)
                | Self::Double(_)
                | Self::String(_)
                | Self::Null
                | Self::This(_)
                | Self::EnclosingThis(..)
                | Self::NewArray(..)
                | Self::ArrayInit(..)
        );
        if unpositioned || invalid(&self) {
            Self::Misplaced(Box::new(self), at)
        } else {
            self
        }
    }

    pub(super) fn as_condition(self, at: usize) -> Self {
        self.misplaced(at, |e| matches!(e, Self::Int(_) | Self::Char(_)))
    }

    pub(super) fn as_index(self, at: usize) -> Self {
        self.misplaced(at, |e| {
            matches!(e, Self::Boolean(_) | Self::InstanceOf(..) | Self::Matches(..))
        })
    }

    pub fn qualifier_variable(&self) -> Option<&Type> {
        match self {
            Self::ScopedName(_, ty @ Type::Variable(..), _) => Some(ty),
            _ => None,
        }
    }

    /// The type of a literal guard that is not `boolean`.
    pub fn invalid_guard(&self) -> Option<Type> {
        Some(match self {
            Self::Int(_) => Type::Int,
            Self::Long(_) => Type::Long,
            Self::Float(_) => Type::Float,
            Self::Double(_) => Type::Double,
            Self::Char(_) => Type::Char,
            Self::String(_) => Type::Object("java/lang/String".into()),
            Self::Null => Type::Null,
            _ => return None,
        })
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

    pub(super) fn statement_expression(&self) -> bool {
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

    /// javac's `TreeInfo.getStartPos`, for an expression at `at` or a later position. The
    /// parser keeps no position for a literal.
    pub fn start(&self, at: Option<usize>) -> Option<usize> {
        let first = match self {
            Self::Binary(left, _, _, site)
            | Self::Compound(left, _, _, site)
            | Self::Compare(left, _, _, site)
            | Self::And(left, _, site)
            | Self::Or(left, _, site) => left.start(Some(site.left)),
            Self::InstanceOf(value, _, _, site) | Self::Matches(value, _, site) => {
                value.start(Some(site.value))
            }
            Self::Conditional(_, _, _, site) => Some(site.start),
            Self::Assign(place, ..) | Self::Index(place, ..) => place.start(None),
            Self::Increment(_, _, true, operator) => Some(*operator),
            Self::Increment(place, ..) => place.start(None),
            Self::Field(base, _, site) => base.start(site.map(|s| s.receiver)),
            Self::Call(Some(receiver), _, _, _, _) => receiver.start(None),
            Self::Call(None, _, _, _, site) => site.map(|s| s.selector),
            Self::MemberNew(outer, new) => outer.start(Some(new.base_site)),
            Self::Unary(_, _, site) => Some(site.operator),
            Self::ReferenceCast(_, _, site, _) => Some(site.cast),
            Self::This(at) => Some(*at),
            Self::New(_, args, ..) | Self::Anonymous(_, args) => Some(args.offset),
            _ => self.member_offset(),
        };
        first.into_iter().chain(at).min()
    }

    /// Identifies the expression, whose value is at `at`, in `CoverageSites`.
    pub fn coverage_key(&self, at: usize) -> usize {
        match self {
            Self::InstanceOf(.., site) | Self::Matches(.., site) => site.operator,
            _ => crate::compile::value_site(self).unwrap_or(at),
        }
    }

    /// The operand that `TreeInfo.getStartPos` descends to.
    pub fn first_operand(&self) -> Option<&Expr> {
        match self {
            Self::Binary(first, ..)
            | Self::Compound(first, ..)
            | Self::Compare(first, ..)
            | Self::And(first, ..)
            | Self::Or(first, ..)
            | Self::InstanceOf(first, ..)
            | Self::Matches(first, ..)
            | Self::Conditional(first, ..)
            | Self::Assign(first, ..)
            | Self::Index(first, ..)
            | Self::Increment(first, _, false, _)
            | Self::Field(first, ..)
            | Self::Call(Some(first), ..) => Some(first),
            _ => None,
        }
    }

    pub fn leftmost_name(&self) -> Option<usize> {
        match self {
            Self::Name(_, offset) => *offset,
            Self::Field(owner, ..) => owner.leftmost_name(),
            _ => None,
        }
    }

    pub(super) fn qualified_name(&self) -> bool {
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

    pub(super) fn check_write(self, at: usize) -> Self {
        let value = |target: &Expr| !target.variable() && !matches!(target, Self::Erroneous(..));
        let site = |operator, right| OperatorSite {
            operator,
            left: at,
            right,
        };
        let (target, rhs, op, site) = match self {
            Self::Assign(target, rhs, op) if value(&target) => {
                let site = site(op, rhs.offset.unwrap_or(op));
                (target, Some(Box::new(rhs.expr)), None, site)
            }
            Self::Compound(target, op, rhs, site) if value(&target) => {
                (target, Some(rhs), Some(op.symbol()), site)
            }
            Self::Increment(target, up, _, op) if value(&target) => {
                (target, None, Some(if up { "++" } else { "--" }), site(op, at))
            }
            write => return write,
        };
        Self::InvalidWrite(target, rhs, InvalidWrite { op, site })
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

    /// Whether the condition has pattern variables for one of its outcomes.
    pub fn declares_bindings(&self) -> bool {
        [true, false].into_iter().any(|outcome| {
            let mut bindings = vec![];
            self.collect_bindings(outcome, true, &mut bindings);
            !bindings.is_empty() || self.tests_record(outcome)
        })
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

    /// The position that identifies an operation.
    pub fn operation_site(&self) -> Option<usize> {
        match self {
            Self::Unary(_, _, site)
            | Self::Binary(_, _, _, site)
            | Self::Compare(_, _, _, site)
            | Self::And(_, _, site)
            | Self::Or(_, _, site) => Some(site.operator),
            Self::ReferenceCast(_, _, site, _) => Some(site.cast),
            Self::Conditional(_, _, _, site) => Some(site.question),
            _ => None,
        }
    }

    /// The site of an operation or assignment with an operand that is not a name or a literal.
    pub fn nested_operation_site(&self) -> Option<usize> {
        let (nested, site) = match self {
            Self::Assign(_, a, site) => (a.expr.computed(), Some(*site)),
            Self::Compound(_, _, a, site) => (a.computed(), Some(site.operator)),
            Self::Unary(_, a, _) | Self::ReferenceCast(_, a, ..) => {
                (a.computed(), self.operation_site())
            }
            Self::Binary(a, _, b, _)
            | Self::Compare(a, _, b, _)
            | Self::And(a, b, _)
            | Self::Or(a, b, _) => (a.computed() || b.computed(), self.operation_site()),
            Self::Conditional(a, b, c, _) => (
                a.computed() || b.computed() || c.computed(),
                self.operation_site(),
            ),
            _ => return None,
        };
        site.filter(|_| nested)
    }

    /// Whether the value depends on operands.
    fn computed(&self) -> bool {
        !matches!(
            self,
            Self::Int(_)
                | Self::Long(_)
                | Self::Float(_)
                | Self::Double(_)
                | Self::Char(_)
                | Self::Boolean(_)
                | Self::String(_)
                | Self::Null
                | Self::Name(..)
                | Self::This(_)
                | Self::Field(..)
                | Self::ClassLiteral(..)
        )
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
            | Self::Misplaced(value, _)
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
            Self::Erroneous(_, args, _) => any(&mut args.iter()),
            Self::TemplateProcessor { receiver, .. } => receiver.any_operand(f),
            Self::ReferenceCast(_, value, ..)
            | Self::Field(value, _, _)
            | Self::Unary(_, value, _)
            | Self::Increment(value, ..)
            | Self::MethodReference(value, ..)
            | Self::InstanceOf(value, ..)
            | Self::Misplaced(value, _)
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
            Self::Erroneous(_, args, _) => args.iter().any(Self::contains_switch),
            Self::TemplateProcessor { receiver, .. } => receiver.contains_switch(),
            Self::ReferenceCast(_, value, ..)
            | Self::Field(value, _, _)
            | Self::Unary(_, value, _)
            | Self::Increment(value, ..)
            | Self::MethodReference(value, ..)
            | Self::InstanceOf(value, ..)
            | Self::Misplaced(value, _)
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
