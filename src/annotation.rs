use crate::messages::{diag, frag};
use crate::hash::{HashMap, HashSet};
mod display;
mod repeatable;
mod targets;
mod values;
pub use repeatable::check_containers;
pub use targets::declaration_sites;
pub use values::{ConstantUse, DefaultSite, ValueSite};
pub(crate) use values::{DeferredValue, Problem as ValueError};

#[derive(Clone)]
pub struct Annotation {
    pub offset: Option<usize>,
    pub type_use: Option<TypeUse>,
    pub from_component: bool,
    /// An element value is written `{...}`, javac's `JCNewArray` without an element type.
    pub bare_array: bool,
    /// Implicit enclosing instances before the first written type name.
    pub inner_depth: u16,
    pub name: String,
    pub values: Vec<(String, Value)>,
}

impl Annotation {
    pub fn is_deprecated(&self) -> bool {
        self.type_use.is_none() && self.name == "java/lang/Deprecated"
    }
}

/// A declared type with its type annotations, placed as javac's `TypeAnnotations` places them.
/// With `leading`, an annotation before the type goes on the innermost element type. javac puts
/// those on a local's type only after attributing the body.
pub(crate) fn annotate_type(
    classes: &crate::classpath::Classes<'_>,
    ty: &crate::syntax::Type,
    annotations: &[Annotation],
    leading: bool,
) -> crate::syntax::Type {
    let mut ty = ty.clone();
    for a in annotations {
        if a.type_use.is_none() && !leading {
            continue;
        }
        // Inside a type only type annotations can stand, so javac keeps an unresolved one there.
        let type_use = match classes.find(&a.name).ok().flatten() {
            Some(class) => class
                .definition
                .as_ref()
                .and_then(|d| d.targets.as_ref())
                .is_some_and(|t| t.contains("TYPE_USE")),
            None => a.type_use.is_some(),
        };
        if !type_use {
            continue;
        }
        let text: std::rc::Rc<str> = a.display(classes, None).into();
        match &a.type_use {
            Some(position) if position.target == TypeTarget::Declared => {
                place_annotation(&mut ty, &position.path, text);
            }
            Some(_) => {}
            None => {
                let mut element = &mut ty;
                while let crate::syntax::Type::Array(inner, _) = element {
                    element = inner;
                }
                place_annotation(element, &[], text);
            }
        }
    }
    ty
}

/// Follows a class file type path (JVMS 4.7.20.2). javac prints a wildcard's annotations before
/// its bound.
fn place_annotation(ty: &mut crate::syntax::Type, path: &[[u32; 2]], text: std::rc::Rc<str>) {
    use crate::syntax::Type;
    match (path.split_first(), ty) {
        (None, Type::Object(class) | Type::Parameterized(class, _)) => class.annotate(text),
        (None, Type::Array(_, annotations)) => annotations.annotate(text),
        (None, Type::Extends(bound) | Type::Super(bound)) => {
            if let Type::Object(class) | Type::Parameterized(class, _) = &mut **bound {
                class.annotate_wildcard(text);
            }
        }
        (Some(([0, _], rest)), Type::Array(element, _)) => place_annotation(element, rest, text),
        (Some(([1, _], rest)), Type::Member(_, inner)) => place_annotation(inner, rest, text),
        (Some(([2, _], rest)), Type::Extends(bound) | Type::Super(bound)) => {
            place_annotation(bound, rest, text);
        }
        (Some(([3, index], rest)), Type::Parameterized(_, args)) => {
            if let Some(arg) = args.get_mut(*index as usize) {
                place_annotation(arg, rest, text);
            }
        }
        _ => {}
    }
}

pub enum ScopingType {
    Resolved(crate::syntax::Type),
    Unresolved(String),
}

pub struct ScopingAnnotations {
    pub ty: ScopingType,
    pub offset: usize,
    pub annotations: Vec<Annotation>,
    pub modifiers: bool,
    /// Offsets of the type's annotations, which javac leaves off the type after this error.
    pub dropped: Vec<usize>,
}

/// A group in attribution order, with its queue position if it belongs to a body.
pub struct RepeatedGroup {
    pub offset: usize,
    pub body_anchor: Option<usize>,
}

pub struct UseSite {
    pub offset: usize,
    pub name_offset: usize,
    pub group: usize,
    pub type_position: bool,
    pub erroneous_qualifier: bool,
    pub nested: bool,
    /// Class whose body encloses the annotation. Top-level class annotations have no enclosing
    /// class.
    pub scope: Option<std::rc::Rc<str>>,
    /// The annotation occurs in a method body, where local variables are also visible.
    pub in_body: bool,
    /// The annotation is on a static field, where javac checks forward references.
    pub static_field: bool,
    /// Parameters of the annotated method, which javac's `Annotate` sees in the method's scope.
    pub parameters: Option<std::rc::Rc<[String]>>,
    /// The name resolves to a type variable rather than an annotation type.
    pub type_variable: bool,
    /// Enclosing bodies and initializers. Zero denotes annotations validated by javac's Enter
    /// phase.
    pub depth: usize,
    /// Class that queues the annotation in javac's `Annotate`, in completion order.
    pub class: usize,
    /// Position in javac's `Annotate` queue within the class: a member's start and its part.
    pub queue: (usize, u8),
    /// For type annotations in bodies, the point where javac finishes attributing their class.
    pub validated: Option<usize>,
    /// For annotations in bodies, where javac's `organizeTypeAnnotationsBodies` checks their
    /// scoping after attributing the class.
    pub body_scoping: Option<usize>,
    pub name: std::rc::Rc<str>,
    pub repeated: bool,
    pub arguments: Vec<ArgumentSite>,
}

pub struct ArgumentSite {
    pub offset: usize,
    pub name: Option<String>,
    pub value: ValueSite,
}

impl UseSite {
    /// Enter validates signatures class by class before Attr validates the bodies.
    fn validation_order(&self) -> (bool, usize, bool, usize) {
        match self.validated {
            Some(at) if self.depth > 0 => (true, 0, false, at),
            _ if self.depth > 0 => (true, 0, false, self.offset),
            _ => (false, self.class, self.type_position, self.offset),
        }
    }

    fn key<'a>(&self, arg: &'a ArgumentSite) -> Option<&'a str> {
        arg.name
            .as_deref()
            .or_else(|| (self.arguments.len() == 1).then_some("value"))
    }
}

/// Attributes declaration annotations and default values across files in javac's `Annotate` order.
/// With `body`, attributes annotations in bodies as in Attr. Tracks error positions per file in
/// `reported`.
#[allow(clippy::too_many_arguments)]
pub fn attribute(
    checks: &[crate::syntax::SourceChecks],
    units: &[crate::syntax::Class],
    origins: &[usize],
    classes: &crate::classpath::Classes<'_>,
    raw: bool,
    body: bool,
    reported: &mut [HashSet<usize>],
    mut warn: impl FnMut(usize, usize, ConstantUse),
    mut report: impl FnMut(usize, usize, String),
) -> crate::syntax::Result<Vec<(usize, usize, usize)>> {
    let hosts = hosts(checks, units, origins);
    // javac annotates packages of files without classes once all classes are complete.
    let mut has_class = vec![false; checks.len()];
    for (unit, &origin) in units.iter().zip(origins) {
        if !unit.name.ends_with("package-info")
            && let Some(has) = has_class.get_mut(origin)
        {
            *has = true;
        }
    }
    let classless = |file: usize| !has_class[file];
    let mut order: Vec<_> = if body {
        (0..checks.len()).collect()
    } else {
        crate::syntax::missing::file_completion_order(checks)
    };
    if !body {
        order.sort_by_key(|&file| classless(file));
    }
    // A local's modifiers are attributed after its type, see `local_variable_issues`.
    let anchor = std::cell::Cell::new(None);
    let mut anchored = vec![];
    // The file's `@Deprecated` annotations attributed so far.
    let deprecations = std::cell::RefCell::new(HashSet::default());
    let files = std::cell::OnceCell::new();
    let known = |usage: usize, owner: &crate::syntax::Class, at: usize, first: bool| {
        type Files<'a> = (HashMap<&'a str, usize>, crate::syntax::missing::ImportOrder);
        let (files, order): &Files<'_> = files.get_or_init(|| {
            let files = units.iter().zip(origins).map(|(u, &file)| (u.name.as_str(), file));
            let order = crate::syntax::missing::ImportOrder::new(checks, units, origins);
            (files.collect(), order)
        });
        let host = classes.nest_host(owner).map_or(owner.name.as_str(), |c| c.name.as_str());
        files.get(host).is_none_or(|&file| match file == usage {
            true => deprecations.borrow().contains(&at),
            false => {
                order.precedes(file, usage, first)
                    || !first && checks[usage].signature_refs.iter().any(|(.., name)| name == host)
            }
        })
    };
    for file in order {
        deprecations.borrow_mut().clear();
        let checks = &checks[file];
        let seen = &mut reported[file];
        let mut emit = |offset, message| {
            if seen.insert(offset) {
                report(file, offset, message);
                if let Some(at) = anchor.get() {
                    anchored.push((file, offset, at));
                }
            }
        };
        let uses = &checks.annotations;
        let mut warn = |offset, constant| warn(file, offset, constant);
        let known = |owner: &crate::syntax::Class, at, first| known(file, owner, at, first);
        let mut attribution = values::Attribution::new(
            uses,
            &checks.enter_issues,
            classes,
            hosts[file],
            raw,
            &known,
            &mut emit,
            &mut warn,
        );
        if body {
            let locals: HashMap<_, _> = checks
                .variables
                .iter()
                .filter(|v| v.kind == "LOCAL_VARIABLE")
                .map(|v| (v.offset, v.name_offset))
                .collect();
            let names: HashMap<_, _> = checks
                .variables
                .iter()
                .map(|v| (v.offset, v.name.as_str()))
                .collect();
            for (index, site) in uses.iter().enumerate() {
                if !site.nested && site.in_body {
                    attribution.local_declaration = locals.get(&site.offset).copied();
                    attribution.declared = names.get(&site.offset).copied();
                    anchor.set(attribution.local_declaration.map(|name| name - 1));
                    attribution.annotation(index, None)?;
                }
            }
            continue;
        }
        // Classes populate the Annotate queue in javac's completion order.
        let completion = crate::syntax::missing::member_completion_order(checks);
        let rank = |class: usize| {
            completion.as_ref().map_or(class, |c| {
                c.ranks.get(&class).copied().unwrap_or(usize::MAX)
            })
        };
        // A class completed from another class's member signature queues its header annotations
        // there.
        let key = |site: &UseSite| {
            let (member, part) = site.queue;
            let own = (
                rank(site.class),
                site.class,
                member,
                part,
                site.offset,
                0,
                site.offset,
            );
            let Some(completion) = &completion else {
                return own;
            };
            match completion.triggers.get(&site.class) {
                Some(&(class, offset))
                    if completion
                        .bodies
                        .get(&site.class)
                        .is_some_and(|&body| site.offset < body) =>
                {
                    let (member, part) = checks
                        .ref_slots
                        .get(&offset)
                        .copied()
                        .unwrap_or((offset, 2));
                    let header = completion.headers.get(&site.class).copied().unwrap_or(0);
                    (
                        rank(class),
                        class,
                        member,
                        part,
                        offset,
                        header,
                        site.offset,
                    )
                }
                _ => own,
            }
        };
        let mut queue: Vec<_> = uses
            .iter()
            .enumerate()
            .filter(|(_, site)| !site.nested && !site.in_body)
            .map(|(index, site)| (key(site), Ok(index)))
            .chain(checks.annotation_defaults.iter().map(|d| {
                let offset = d.offset(uses);
                (
                    (rank(d.class), d.class, offset, 2, offset, 0, offset),
                    Err(d),
                )
            }))
            .collect();
        queue.sort_by_key(|(key, _)| *key);
        let first = checks.class_bodies.iter().map(|(class, ..)| *class).min();
        for (_, item) in queue {
            let class = item.as_ref().map_or_else(|d| d.class, |&index| uses[index].class);
            attribution.first_class = Some(class) == first;
            match item {
                Ok(index) => {
                    attribution.annotation(index, None)?;
                    if &*uses[index].name == "java/lang/Deprecated" {
                        deprecations.borrow_mut().insert(uses[index].offset);
                    }
                }
                Err(default) => attribution.default(default)?,
            }
        }
    }
    Ok(anchored)
}

#[derive(Default)]
pub struct Validation {
    pub stops: bool,
    pub body_anchors: HashMap<(usize, usize), usize>,
}

/// Attributes body annotations and any pending declaration annotations, then validates both.
#[allow(clippy::too_many_arguments)]
/// Validates annotation uses like javac's `Check.validateAnnotation`. Returns whether an error must
/// stop attribution. Signature errors allow attribution to continue.
pub fn check(
    checks: &[crate::syntax::SourceChecks],
    units: &[crate::syntax::Class],
    origins: &[usize],
    classes: &crate::classpath::Classes<'_>,
    raw: bool,
    reported: &mut [HashSet<usize>],
    mut report: impl FnMut(usize, usize, String),
) -> crate::syntax::Result<Validation> {
    let sites = declaration_sites(units, origins, checks);
    let mut result = Validation::default();
    let hosts = hosts(checks, units, origins);
    for (file, checks) in checks.iter().enumerate() {
        result.stops |= check_uses(
            checks,
            &sites[file],
            hosts[file],
            classes,
            raw,
            &mut reported[file],
            |offset, anchor| {
                result.body_anchors.insert((file, offset), anchor);
            },
            |offset, msg| report(file, offset, msg),
        )?;
    }
    Ok(result)
}

/// First top-level class in each file.
fn hosts<'u>(
    checks: &[crate::syntax::SourceChecks],
    units: &'u [crate::syntax::Class],
    origins: &[usize],
) -> Vec<Option<&'u crate::syntax::Class>> {
    let mut hosts = vec![None; checks.len()];
    for (unit, &origin) in units.iter().zip(origins).rev() {
        hosts[origin] = Some(unit);
    }
    hosts
}

impl UseSite {
    /// Enter already reported this inaccessible annotation type. javac skips its validation.
    pub(crate) fn inaccessible(
        &self,
        class: &crate::syntax::Class,
        host: Option<&crate::syntax::Class>,
        classes: &crate::classpath::Classes<'_>,
    ) -> crate::syntax::Result<bool> {
        let from = match &self.scope {
            Some(scope) => classes.find(scope)?,
            None => host,
        };
        Ok(match from {
            Some(from) => !classes.type_accessible(class, from)?,
            None => false,
        })
    }
}

fn check_uses(
    checks: &crate::syntax::SourceChecks,
    sites: &HashMap<usize, targets::Site<'_>>,
    host: Option<&crate::syntax::Class>,
    classes: &crate::classpath::Classes<'_>,
    raw: bool,
    reported: &mut HashSet<usize>,
    mut anchor: impl FnMut(usize, usize),
    mut report: impl FnMut(usize, String),
) -> crate::syntax::Result<bool> {
    let uses = &checks.annotations;
    let scoping: HashMap<_, _> = checks
        .scoping_annotations
        .iter()
        .filter_map(|g| Some((g.annotations.first()?.offset?, g)))
        .collect();
    let mut validation = Vec::new();
    let mut scoping_errors = Vec::new();
    let mut scoping_offsets = HashSet::default();
    let mut emit = |offset, message| {
        let new = reported.insert(offset);
        if new {
            report(offset, message);
        }
        new
    };
    for site in uses {
        if let Some(group) = scoping.get(&site.offset)
            && let Some(message) = group.message(site, sites, host, classes, raw)?
        {
            if site.depth == 0 && !site.type_position {
                // javac's MemberEnter checks the scoping of signature types before Annotate.
                scoping_errors.push((group.offset, message));
            } else {
                let order = match site.validated.or(site.body_scoping) {
                    Some(at) if site.depth > 0 => (true, 0, false, at),
                    _ => site.validation_order(),
                };
                // javac's organizeTypeAnnotationsBodies checks declaration annotations before
                // validation; Attr's validateAnnotatedType checks type positions with it.
                if !site.type_position {
                    scoping_offsets.insert(group.offset);
                }
                validation.push((order, false, group.offset, message));
            }
            if let Some(source) = host.and_then(|c| c.source.as_ref()) {
                let dropped = group.dropped.iter().copied();
                source
                    .invalid_repeated_annotations
                    .borrow_mut()
                    .extend(dropped);
            }
            if let Some(at) = site
                .validated
                .or(site.body_scoping)
                .filter(|_| site.depth > 0)
            {
                anchor(group.offset, at);
                for offset in group.annotations.iter().filter_map(|a| a.offset) {
                    anchor(offset, at);
                }
            }
        }
        let Some(class) = classes.find(&site.name)? else {
            continue;
        };
        let Some(def) = &class.definition else {
            continue;
        };
        if site.inaccessible(class, host, classes)? {
            continue;
        }
        let name = || classes.qualified_name(&site.name);
        for (i, arg) in site.arguments.iter().enumerate() {
            if let Some(key) = site.key(arg)
                && def.elements.contains_key(key)
                && site.arguments[..i].iter().any(|a| site.key(a) == Some(key))
            {
                let name = name();
                validation.push((
                    site.validation_order(),
                    true,
                    arg.offset,
                    crate::messages::diag!(raw, "compiler.err.duplicate.annotation.member.value", key, name),
                ));
            }
        }
        let validated = site.validation_order();
        let placement = targets::placement(site, sites);
        if !site.erroneous_qualifier
            && let Some(placement) = placement
            && let Some(error) = placement.check(def, &site.name, false, raw, classes)
        {
            // javac validates type annotations in bodies after attributing their class, and
            // declaration annotations of locals when it attributes the declaration.
            let anchored = site
                .validated
                .or((!site.type_position).then_some(site.offset))
                .filter(|_| site.depth > 0);
            if let Some(at) = anchored {
                anchor(site.offset, at);
            }
            let stop = validated.0 && anchored.is_none();
            validation.push((validated, stop, site.offset, error));
        }
        // Like javac's `validateAnnotation`, checks interfaces after the class body.
        if &*site.name == "java/lang/FunctionalInterface"
            && let Some(target) = placement.and_then(|p| p.class())
            && target.flags & (crate::syntax::INTERFACE | crate::syntax::ANNOTATION)
                != crate::syntax::INTERFACE
        {
            let target = classes.qualified_name(&target.name);
            validation.push((
                validated,
                validated.0,
                site.offset,
                {
                    let reason = frag!(raw, "compiler.misc.not.a.functional.intf", target);
                    diag!(raw, "compiler.err.bad.functional.intf.anno.1", reason)
                },
            ));
        }
        let missing: Vec<_> = class
            .methods
            .iter()
            .map(|m| m.name.as_str())
            .filter(|&key| {
                def.elements
                    .get(key)
                    .is_some_and(|e| matches!(e.default, ElementDefault::Required))
                    && !site.arguments.iter().any(|a| site.key(a) == Some(key))
            })
            .collect();
        if !missing.is_empty() {
            let suffix = if missing.len() > 1 { ".1" } else { "" };
            let keys = missing.join(",");
            let name = name();
            // javac's Annotate errors leave attribution to go on.
            validation.push((
                validated,
                false,
                site.offset,
                if raw {
                    format!("compiler.err.annotation.missing.default.value{suffix}: {name}, {keys}")
                } else {
                    format!("@{name} requires '{keys}'")
                },
            ));
        }
    }
    let mut stops = false;
    for (offset, message) in scoping_errors {
        emit(offset, message);
    }
    repeatable::check_groups(
        uses,
        &checks.repeated_groups,
        sites,
        classes,
        raw,
        |first, body_anchor, offset, message| {
            if let Some(source) = host.and_then(|c| c.source.as_ref()) {
                source
                    .invalid_repeated_annotations
                    .borrow_mut()
                    .extend([first.offset, offset]);
            }
            if emit(offset, message) {
                if let Some(at) = body_anchor {
                    anchor(offset, at);
                } else {
                    stops = true;
                }
            }
        },
    )?;
    // javac organizes type annotations before it validates them.
    validation
        .sort_by_key(|(validated, _, offset, _)| (*validated, !scoping_offsets.contains(offset)));
    for (_, stop, offset, message) in validation {
        stops |= emit(offset, message) && stop;
    }
    Ok(stops)
}

#[derive(Clone, Default, PartialEq, Eq)]
pub struct TypeUse {
    pub target: TypeTarget,
    // Keep type arguments distinct while grouping repeatable annotations.
    pub path: Vec<[u32; 2]>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum TypeTarget {
    #[default]
    Declared,
    Supertype(u16),
    Parameter {
        method: bool,
        index: u16,
    },
    Bound {
        method: bool,
        index: u16,
        bound: u16,
    },
    Throws(u16),
    Invocation(u16),
    ConstructorInvocation(u16),
    /// Type before `::`.
    Reference {
        constructor: bool,
    },
    /// Explicit type argument after `::`.
    ReferenceArgument {
        constructor: bool,
        index: u16,
    },
    Receiver,
    /// Component index in an intersection cast.
    Cast(u16),
    InstanceOf,
    New,
}

#[derive(Clone)]
pub enum Value {
    Float(f32),
    Double(f64),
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
            Constant::Float(v) => Self::Float(v),
            Constant::Double(v) => Self::Double(v),
            Constant::Byte(v) => Self::Int(i32::from(v)),
            Constant::Short(v) => Self::Int(i32::from(v)),
            Constant::Char(v) => Self::Int(i32::from(v)),
            Constant::Text(v) => Self::String(v),
            Constant::Bool(v) => Self::Bool(v),
            Constant::Int(v) => Self::Int(v),
            Constant::Long(v) => Self::Long(v),
        }
    }
}

#[derive(Default, PartialEq, Eq, PartialOrd, Ord, Clone, Copy)]
pub enum Retention {
    Source,
    #[default]
    Class,
    Runtime,
}

#[derive(Default)]
pub struct Definition {
    pub repeatable_offset: Option<usize>,
    pub documented: bool,
    pub inherited: bool,
    pub retention: Retention,
    pub container: Option<String>,
    pub targets: Option<crate::hash::HashSet<String>>,
    pub binary_target_checks: Vec<String>,
    pub elements: HashMap<String, Element>,
    pub type_parameters: Option<usize>,
    pub supertype: Option<usize>,
    /// The first type after `extends`, which javac's `TypeEnter` attributes as an interface.
    pub extended: Option<String>,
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

pub(crate) fn target_since(name: &str) -> Option<u8> {
    match name {
        "TYPE" | "FIELD" | "METHOD" | "PARAMETER" | "CONSTRUCTOR" | "LOCAL_VARIABLE"
        | "ANNOTATION_TYPE" | "PACKAGE" => Some(5),
        "TYPE_PARAMETER" | "TYPE_USE" => Some(8),
        "MODULE" => Some(9),
        "RECORD_COMPONENT" => Some(16),
        _ => None,
    }
}

impl Definition {
    pub fn from_annotations(items: &[Annotation]) -> crate::syntax::Result<Self> {
        let mut def = Self::default();
        for a in items {
            match a.name.as_str() {
                "java/lang/annotation/Repeatable" => def.repeatable_offset = a.offset,
                "java/lang/annotation/Documented" => def.documented = true,
                "java/lang/annotation/Inherited" => def.inherited = true,
                _ => {}
            }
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
                    // Value attribution reports an invalid value.
                    let Value::Member(_, policy) = value else {
                        continue;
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
                    let mut targets = crate::hash::HashSet::default();
                    for target in values {
                        let Value::Member(_, kind) = target else {
                            return Err("invalid @Target".into());
                        };
                        targets.insert(kind.clone());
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
    use crate::hash::HashSet;
    use crate::syntax::Class;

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

    let mut complete = HashSet::default();
    for (unit, root) in units
        .iter()
        .enumerate()
        .filter(|(_, class)| class.definition.is_some())
    {
        let mut active = HashSet::from_iter([root.name.as_str()]);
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
                report(unit, offset, classes.qualified_name(&class.name));
                continue;
            }
            stack.push(Visit::Finish(name));
            stack.extend(elements(class).map(|e| Visit::Element(e, offset)));
        }
        complete.insert(root.name.as_str());
    }
    Ok(())
}

pub fn check_element_clashes(
    units: &[crate::syntax::Class],
    classes: &crate::classpath::Classes<'_>,
    raw: bool,
    mut report: impl FnMut(usize, usize, String),
) -> crate::syntax::Result<()> {
    use crate::syntax::{FINAL, PROTECTED, PUBLIC};
    for (unit, class) in units.iter().enumerate() {
        let Some(def) = &class.definition else {
            continue;
        };
        for method in &class.methods {
            let Some(offset) = def.elements.get(&method.name).and_then(|e| e.offset) else {
                continue;
            };
            for owner in ["java/lang/annotation/Annotation", "java/lang/Object"] {
                let Some(parent) = classes.find(owner)? else {
                    continue;
                };
                let Some(inherited) = parent.methods.iter().find(|m| {
                    m.name == method.name
                        && m.flags & (PUBLIC | PROTECTED) != 0
                        && m.params
                            .iter()
                            .map(|(_, t)| t.descriptor())
                            .eq(method.params.iter().map(|(_, t)| t.descriptor()))
                }) else {
                    continue;
                };
                let types = inherited
                    .params
                    .iter()
                    .map(|(_, ty)| ty.clone())
                    .collect::<Vec<_>>();
                let signature = format!(
                    "{}({})",
                    method.name,
                    crate::diagnostics::print_types(classes, &types)
                );
                let owner = classes.qualified_name(owner);
                let message = if !raw {
                    format!("annotation element {signature} conflicts with {owner}")
                } else if inherited.flags & FINAL != 0 {
                    let name = classes.qualified_name(&class.name);
                    format!(
                        "compiler.err.override.meth: (compiler.misc.cant.override: {signature}, {name}, {signature}, {owner}), final"
                    )
                } else {
                    format!("compiler.err.intf.annotation.member.clash: {signature}, {owner}")
                };
                report(unit, offset, message);
                break;
            }
        }
    }
    Ok(())
}
