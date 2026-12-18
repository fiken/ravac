use super::{ClassGen, ConstantPool, attribute, count, u2};
use crate::annotation::{Annotation, ElementDefault, Retention, TypeTarget, TypeUse, Value};
use crate::classformat::{ElementVisitor, Reader, TargetSite, type_target, walk_annotation};
use crate::classpath::Classes;
use crate::syntax::Result;

use crate::syntax::{Class, ENUM, FINAL, Field, Method, STATIC, Type};

#[derive(Clone, Copy)]
pub(crate) struct AnnotationScope<'a> {
    caller: &'a Class,
    has_instance: bool,
    package_only: bool,
    /// The constant variables in scope of a local class's header.
    locals: Option<(&'a Class, &'a [Field])>,
}

impl<'a> AnnotationScope<'a> {
    pub(crate) fn new(caller: &'a Class, flags: u16) -> Self {
        Self {
            caller,
            has_instance: flags & STATIC == 0,
            package_only: false,
            locals: None,
        }
    }
    /// The scope of a class's header: its enclosing class, and the enclosing method's constant
    /// variables for a local class.
    pub(crate) fn header(class: &'a Class, classes: &'a Classes<'_>) -> Result<Self> {
        Ok(match class.enclosing.as_deref() {
            Some(outer) => Self {
                locals: class
                    .local
                    .as_ref()
                    .and_then(|l| l.constants.get())
                    .map(|c| (class, c.as_slice())),
                ..Self::new(classes.get(outer)?, 0)
            },
            None => Self::package(class),
        })
    }
    pub(crate) fn package(caller: &'a Class) -> Self {
        Self {
            caller,
            has_instance: false,
            package_only: true,
            locals: None,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Site<'a> {
    Class,
    Module,
    Instruction(u16),
    Catch(u16),
    Local(Option<&'a Type>, [u16; 3], LocalTarget),
    Component(&'a Type),
    Field(&'a Field),
    Method(&'a Method),
    /// Index, type and whether to write declaration annotations. javac omits them for lambda
    /// parameters.
    Parameter(u8, &'a Type, bool),
}

const DECLARATIONS: [&str; 2] = ["RuntimeVisibleAnnotations", "RuntimeInvisibleAnnotations"];
const TYPES: [&str; 2] = [
    "RuntimeVisibleTypeAnnotations",
    "RuntimeInvisibleTypeAnnotations",
];
const PARAMETERS: [&str; 2] = [
    "RuntimeVisibleParameterAnnotations",
    "RuntimeInvisibleParameterAnnotations",
];

pub(super) const METHOD_ATTRIBUTES: [[&str; 2]; 3] = [DECLARATIONS, TYPES, PARAMETERS];

#[derive(Default)]
struct Group {
    declarations: Vec<Vec<u8>>,
    types: Vec<Vec<u8>>,
    parameters: Vec<Vec<Vec<u8>>>,
}

fn list(out: &mut Vec<u8>, entries: Vec<Vec<u8>>) -> Result<()> {
    count(out, entries.len())?;
    for entry in entries {
        out.extend(entry);
    }
    Ok(())
}

#[derive(Clone, Copy)]
pub(crate) enum LocalTarget {
    Variable = 0x40,
    Resource = 0x41,
}

fn local_location(range: [u16; 3], target: LocalTarget) -> Vec<u8> {
    let mut bytes = vec![target as u8, 0, 1];
    for n in range {
        u2(&mut bytes, n);
    }
    bytes
}

fn catch_location(index: u16) -> Vec<u8> {
    let [hi, lo] = index.to_be_bytes();
    vec![0x42, hi, lo]
}

fn type_location(position: &TypeUse, site: Site<'_>) -> Result<Vec<u8>> {
    let mut out = match position.target {
        TypeTarget::Receiver => vec![0x15],
        TypeTarget::Declared => match site {
            Site::Local(_, range, target) => local_location(range, target),
            Site::Catch(index) => catch_location(index),
            Site::Field(_) | Site::Component(_) => vec![0x13],
            Site::Method(_) => vec![0x14],
            Site::Parameter(i, ..) => vec![0x16, i],
            Site::Instruction(_) | Site::Class | Site::Module => {
                return Err("missing supertype annotation index".into());
            }
        },
        TypeTarget::Supertype(index) | TypeTarget::Throws(index) => {
            let tag = if matches!(position.target, TypeTarget::Throws(_)) {
                0x17
            } else {
                0x10
            };
            let [hi, lo] = index.to_be_bytes();
            vec![tag, hi, lo]
        }
        TypeTarget::New
        | TypeTarget::InstanceOf
        | TypeTarget::Reference { .. }
        | TypeTarget::Invocation(_)
        | TypeTarget::ConstructorInvocation(_)
        | TypeTarget::ReferenceArgument { .. }
        | TypeTarget::Cast(_) => {
            let Site::Instruction(offset) = site else {
                return Err("missing instruction offset".into());
            };
            let [hi, lo] = offset.to_be_bytes();
            let (tag, index) = match position.target {
                TypeTarget::InstanceOf => (0x43, None),
                TypeTarget::New => (0x44, None),
                TypeTarget::Reference { constructor } => {
                    (if constructor { 0x45 } else { 0x46 }, None)
                }
                TypeTarget::Cast(index) => (0x47, Some(index)),
                TypeTarget::ConstructorInvocation(index) => (0x48, Some(index)),
                TypeTarget::Invocation(index) => (0x49, Some(index)),
                TypeTarget::ReferenceArgument { constructor, index } => {
                    (if constructor { 0x4a } else { 0x4b }, Some(index))
                }
                _ => unreachable!(),
            };
            let mut location = vec![tag, hi, lo];
            location.extend(index.map(|i| i as u8));
            location
        }
        // javac writes the low byte of type parameter and bound indices
        // in target_info. The generic signature retains all declarations.
        TypeTarget::Parameter { method, index } => vec![u8::from(method), index as u8],
        TypeTarget::Bound {
            method,
            index,
            bound,
        } => vec![if method { 0x12 } else { 0x11 }, index as u8, bound as u8],
    };
    out.push(u8::try_from(position.path.len()).map_err(|_| "type annotation path too deep")?);
    // Like target_info, a type_path encodes each type argument index in one byte.
    out.extend(position.path.iter().flatten().map(|&part| part as u8));
    Ok(out)
}

fn collect(
    annotations: &[Annotation],
    site: Site<'_>,
    groups: &mut [Group; 2],
    pool: &mut ConstantPool,
    scope: AnnotationScope<'_>,
    classes: &Classes<'_>,
) -> Result<()> {
    for (index, item) in annotations.iter().enumerate() {
        if classes.entered_with_errors
            && let Some(source) = &scope.caller.source
            && item
                .offset
                .is_some_and(|pos| source.invalid_repeated_annotations.borrow().contains(&pos))
        {
            continue;
        }
        let same = |a: &Annotation| a.name == item.name && a.type_use == item.type_use;
        if annotations[..index].iter().any(same) {
            continue;
        }
        let container;
        let a = if annotations[index + 1..].iter().any(same) {
            let name = classes
                .get(&item.name)?
                .definition
                .as_ref()
                .and_then(|d| d.container.as_ref())
                .ok_or_else(|| format!("@{} is not repeatable", item.name))?;
            if annotations
                .iter()
                .any(|a| &a.name == name && a.type_use == item.type_use)
            {
                return Err(format!(
                    "repeated @{} and explicit container @{name} at the same site",
                    item.name
                ));
            }
            let values = annotations[index..]
                .iter()
                .filter(|a| same(a))
                .map(|a| Value::Annotation(Box::new(a.clone())))
                .collect();
            container = Annotation {
                offset: item.offset,
                name: name.clone(),
                values: vec![("value".into(), Value::Array(values))],
                type_use: item.type_use.clone(),
                from_component: item.from_component,
                bare_array: false,
                inner_depth: item.inner_depth,
            };
            &container
        } else {
            item
        };
        if (classes.recover_missing || classes.annotation_errors)
            && classes.find(&a.name)?.is_none()
        {
            continue;
        }
        let Some(def) = classes.get(&a.name)?.definition.as_ref() else {
            if classes.annotation_errors {
                continue;
            }
            return Err(format!("{} is not an annotation", a.name));
        };
        let retention = def.retention;
        let targets = def.targets.as_ref();
        // Local variable declaration annotations are absent from class files. Their values can
        // reference local constants visible only during attribution.
        if a.type_use.is_none()
            && matches!(site, Site::Local(..))
            && !targets.is_some_and(|set| set.contains("TYPE_USE"))
        {
            continue;
        }
        let visibility = usize::from(retention == Retention::Class);
        let mut payload = |attribute: Option<&str>| -> Result<Vec<u8>> {
            let mut scratch;
            let output = if retention == Retention::Source {
                scratch = ConstantPool::default();
                &mut scratch
            } else {
                if let Some(name) = attribute
                    && !matches!(
                        site,
                        Site::Instruction(_) | Site::Catch(_) | Site::Local(..)
                    )
                {
                    pool.utf(name);
                }
                &mut *pool
            };
            let mut bytes = vec![];
            encode_one(a, output, scope, classes, &mut bytes)?;
            Ok(bytes)
        };
        if let Some(position) = &a.type_use {
            let bytes = payload(
                groups[visibility]
                    .types
                    .is_empty()
                    .then_some(TYPES[visibility]),
            )?;
            let parameter = matches!(position.target, TypeTarget::Parameter { .. });
            if !targets.map_or(parameter && classes.source_level >= 14, |set| {
                set.contains("TYPE_USE") || (parameter && set.contains("TYPE_PARAMETER"))
            }) {
                if classes.annotation_errors {
                    continue;
                }
                return Err(format!("@{} does not apply at this type position", a.name));
            }
            if retention != Retention::Source {
                let mut encoded = type_location(position, site)?;
                encoded.extend(bytes);
                groups[visibility].types.push(encoded);
            }
            continue;
        }
        if let Site::Catch(index) = site {
            let bytes = payload(None)?;
            if targets.is_some_and(|set| set.contains("TYPE_USE")) {
                if retention != Retention::Source {
                    let mut entry = catch_location(index);
                    entry.push(0);
                    entry.extend(bytes);
                    groups[visibility].types.push(entry);
                }
            } else if targets.is_some_and(|set| !set.contains("PARAMETER")) {
                if classes.annotation_errors {
                    continue;
                }
                return Err(format!(
                    "@{} does not apply to an exception parameter",
                    a.name
                ));
            }
            continue;
        }
        if retention == Retention::Source {
            payload(None)?;
            continue;
        }
        let group = &mut groups[visibility];
        let (declaration, ty, mut path) = match site {
            Site::Instruction(_) | Site::Catch(_) => {
                return Err("missing type annotation target".into());
            }
            Site::Class | Site::Module => {
                group
                    .declarations
                    .push(payload(Some(DECLARATIONS[visibility]))?);
                continue;
            }
            Site::Component(t) => {
                if targets.is_some_and(|set| {
                    ![
                        "TYPE_USE",
                        "FIELD",
                        "METHOD",
                        "PARAMETER",
                        "RECORD_COMPONENT",
                    ]
                    .iter()
                    .any(|k| set.contains(*k))
                }) {
                    if classes.annotation_errors {
                        continue;
                    }
                    return Err(format!("@{} does not apply to a record component", a.name));
                }
                ("RECORD_COMPONENT", t, vec![0x13])
            }
            Site::Local(ty, range, target) => (
                "LOCAL_VARIABLE",
                ty.unwrap_or(&Type::Void),
                local_location(range, target),
            ),
            Site::Field(f) => ("FIELD", &f.ty, vec![0x13]),
            Site::Method(m) => (
                if m.name == "<init>" {
                    "CONSTRUCTOR"
                } else {
                    "METHOD"
                },
                &m.ret,
                vec![0x14],
            ),
            Site::Parameter(i, t, _) => ("PARAMETER", t, vec![0x16, i]),
        };
        let on_type = targets.is_some_and(|set| set.contains("TYPE_USE"))
            && (*ty != Type::Void || declaration == "CONSTRUCTOR");
        // An enum constant has no written field type. javac places even
        // TYPE_USE-only annotations on the constant declaration.
        let constant = matches!(site, Site::Field(f) if f.flags & crate::syntax::ENUM != 0);
        let on_declaration = targets.is_none_or(|set| set.contains(declaration))
            || constant && on_type;
        let on_type = on_type && !constant;
        let declaration_attribute = match site {
            Site::Local(..) | Site::Parameter(_, _, false) => None,
            Site::Parameter(..) => group
                .parameters
                .is_empty()
                .then_some(PARAMETERS[visibility]),
            _ => group
                .declarations
                .is_empty()
                .then_some(DECLARATIONS[visibility]),
        };
        let attribute = declaration_attribute
            .filter(|_| on_declaration)
            .or((on_type && group.types.is_empty()).then_some(TYPES[visibility]));
        let bytes = payload(attribute)?;
        if on_type {
            let (step, depth) = match ty {
                Type::Void => (
                    [1, 0],
                    scope
                        .caller
                        .hierarchy_sites
                        .as_ref()
                        .map_or(0, |s| s.inner_depth),
                ),
                Type::Array(..) => (
                    [0, 0],
                    ty.descriptor().bytes().take_while(|b| *b == b'[').count(),
                ),
                _ => ([0, 0], 0),
            };
            let inner = usize::from(a.inner_depth);
            path.push(u8::try_from(depth + inner).map_err(|_| "type path too deep")?);
            for _ in 0..depth {
                path.extend(step);
            }
            for _ in 0..inner {
                path.extend([1, 0]);
            }
            path.extend(&bytes);
            group.types.push(path);
        }
        if on_declaration {
            if matches!(site, Site::Local(..)) {
                continue;
            }
            if let Site::Parameter(index, _, declared) = site {
                if !declared {
                    continue;
                }
                group
                    .parameters
                    .resize_with(group.parameters.len().max(index as usize + 1), Vec::new);
                group.parameters[index as usize].push(bytes);
            } else {
                group.declarations.push(bytes);
            }
        } else if !on_type && !a.from_component {
            // A `var` for-each variable's synthetic type keeps no type annotations.
            if classes.annotation_errors
                || matches!(site, Site::Local(None, ..))
                    && targets.is_some_and(|set| set.contains("TYPE_USE"))
            {
                continue;
            }
            return Err(format!("@{} does not apply to {declaration}", a.name));
        }
    }
    Ok(())
}

pub(super) struct CodeAnnotation {
    pub bytes: Vec<u8>,
    /// Source order for variables and catch parameters. Instruction
    /// annotations precede them and retain their existing order.
    declaration: usize,
    ordinal: usize,
    initializer: bool,
}

impl super::Code {
    pub fn annotate_instruction(
        &mut self,
        annotations: &[Annotation],
        pool: &mut ClassGen,
        scope: AnnotationScope<'_>,
        classes: &Classes<'_>,
    ) -> Result<()> {
        self.annotate_instruction_at(self.position(), annotations, pool, scope, classes)
    }
    /// Like [`Self::annotate_instruction`], for the expression starting at `position`.
    pub fn annotate_instruction_at(
        &mut self,
        position: usize,
        annotations: &[Annotation],
        pool: &mut ClassGen,
        scope: AnnotationScope<'_>,
        classes: &Classes<'_>,
    ) -> Result<()> {
        if annotations.is_empty() {
            return Ok(());
        }
        let offset = u16::try_from(position).map_err(|_| "instruction exceeds JVM code limit")?;
        self.annotate_code(annotations, Site::Instruction(offset), 0, pool, scope, classes)
    }
    pub fn annotate_catch(
        &mut self,
        alternatives: &[crate::syntax::CatchType],
        pool: &mut ClassGen,
        scope: AnnotationScope<'_>,
        classes: &Classes<'_>,
    ) -> Result<()> {
        for (i, alternative) in alternatives.iter().enumerate() {
            if alternative.annotations.is_empty() {
                continue;
            }
            let index = u16::try_from(self.handlers.len() + i)
                .map_err(|_| "too many exception handlers")?;
            self.annotate_code(
                &alternative.annotations,
                Site::Catch(index),
                alternative.offset,
                pool,
                scope,
                classes,
            )?;
        }
        Ok(())
    }

    /// The synthetic cast inserted by TransTypes shares the invocation's
    /// source position, so javac overwrites its type argument offsets here.
    pub fn reposition_invocation(&mut self, ranges: &[std::ops::Range<usize>; 2]) -> Result<()> {
        let offset = u16::try_from(self.position())
            .map_err(|_| "instruction exceeds JVM code limit")?;
        for (entries, range) in self.type_annotations.iter_mut().zip(ranges) {
            let end = entries.len();
            for entry in &mut entries[end - range.end..end - range.start] {
                debug_assert_eq!(entry.bytes[0], 0x49);
                entry.bytes[1..3].copy_from_slice(&offset.to_be_bytes());
            }
        }
        Ok(())
    }

    pub fn annotation_counts(&self) -> [usize; 2] {
        self.type_annotations.each_ref().map(Vec::len)
    }

    /// Repeated copies of finally share the same type annotations. javac
    /// keeps the last instruction offset and catch index, but all local ranges.
    pub fn discard_finally_copy_sites(&mut self, counts: [usize; 2]) {
        for (annotations, from) in self.type_annotations.iter_mut().zip(counts) {
            annotations
                .extract_if(from.., |a| matches!(a.bytes[0], 0x42..=0x4b))
                .count();
        }
    }

    pub fn truncate_annotations(&mut self, counts: [usize; 2]) {
        for (annotations, count) in self.type_annotations.iter_mut().zip(counts) {
            annotations.truncate(count);
        }
    }

    pub fn move_initializer_annotations_last(&mut self, start: [usize; 2], end: [usize; 2]) {
        for ((annotations, from), to) in self.type_annotations.iter_mut().zip(start).zip(end) {
            for entry in &mut annotations[from..to] {
                entry.initializer = true;
            }
        }
    }

    pub fn annotate_local(
        &mut self,
        local: &crate::syntax::LocalDecl,
        (start, slot): (usize, usize),
        target: LocalTarget,
        pool: &mut ClassGen,
        scope: AnnotationScope<'_>,
        classes: &Classes<'_>,
    ) -> Result<()> {
        let length = self.position() - start;
        let range = [start, length, slot].map(u16::try_from);
        let [Ok(start), Ok(length), Ok(slot)] = range else {
            return Err("local variable range exceeds JVM limit".into());
        };
        self.annotate_code(
            &local.annotations,
            Site::Local(local.ty.as_ref(), [start, length, slot], target),
            local.name_offset,
            pool,
            scope,
            classes,
        )
    }

    fn annotate_code(
        &mut self,
        annotations: &[Annotation],
        site: Site<'_>,
        declaration: usize,
        pool: &mut ClassGen,
        scope: AnnotationScope<'_>,
        classes: &Classes<'_>,
    ) -> Result<()> {
        let mut groups = [Group::default(), Group::default()];
        // Constants for code annotations get their final indices when writing the Code attribute.
        let constants = pool
            .code_annotation_pool
            .get_or_insert_with(Default::default);
        collect(annotations, site, &mut groups, constants, scope, classes)?;
        if !matches!(site, Site::Local(_, [_, 0, _], _)) {
            for (attrs, group) in self.type_annotations.iter_mut().zip(groups) {
                attrs.extend(group.types.into_iter().enumerate().map(|(i, bytes)| {
                    let ordinal = if declaration == 0 { 0 } else { i };
                    CodeAnnotation { bytes, declaration, ordinal, initializer: false }
                }));
            }
        }
        Ok(())
    }
}

/// javac emits one localvar_target per annotation, even when finally is
/// inlined on several exits. Merge after compaction, since each copy can
/// occupy a different slot and its range may itself have been split.
fn order_code_annotations(entries: &mut Vec<CodeAnnotation>) -> Result<()> {
    if entries.len() < 2 || entries.iter().all(|a| !a.initializer && a.declaration == 0) {
        return Ok(());
    }
    let key = |a: &CodeAnnotation| (a.initializer, a.declaration, a.ordinal);
    entries.sort_by_key(key);
    for copies in entries.chunk_by_mut(|a, b| key(a) == key(b)) {
        let [first, rest @ ..] = copies else { continue };
        if rest.is_empty() || first.declaration == 0 || !matches!(first.bytes[0], 0x40 | 0x41) {
            continue;
        }
        let count = |a: &[u8]| usize::from(u16::from_be_bytes([a[1], a[2]]));
        let before = count(&first.bytes);
        let total = before + rest.iter().map(|a| count(&a.bytes)).sum::<usize>();
        let total = u16::try_from(total).map_err(|_| "class file limit exceeded")?;
        let at = 3 + before * 6;
        let more = rest.iter().flat_map(|a| {
            a.bytes[3..3 + 6 * count(&a.bytes)].iter().copied()
        });
        first.bytes.splice(at..at, more);
        first.bytes[1..3].copy_from_slice(&total.to_be_bytes());
        for a in rest {
            a.bytes.clear();
        }
    }
    entries.retain(|a| !a.bytes.is_empty());
    Ok(())
}

pub(super) fn write_code_type_attributes(
    data: &mut Vec<u8>,
    types: [Vec<CodeAnnotation>; 2],
    pool: &mut ConstantPool,
    constants: Option<&ConstantPool>,
) -> Result<()> {
    if types.iter().all(Vec::is_empty) {
        return Ok(());
    }
    let constants = constants.ok_or("missing Code annotation constants")?;
    for (name, mut entries) in TYPES.into_iter().zip(types) {
        if entries.is_empty() {
            continue;
        }
        order_code_annotations(&mut entries)?;
        let attribute_name = pool.utf(name);
        let mut body = vec![];
        super::count(&mut body, entries.len())?;
        for annotation in entries {
            let entry = annotation.bytes;
            let mut r = Reader(&entry);
            let target = r.u1()?;
            type_target(&mut r, target, TargetSite::Code)?;
            body.extend_from_slice(&entry[..entry.len() - r.0.len()]);
            copy_annotation(&mut r, &mut body, &mut |i| {
                let c = constants.items[usize::from(i) - 1].clone();
                let index = pool.add(c);
                if constants.descriptors.contains(i) {
                    pool.descriptors.insert(index);
                }
                Ok(index)
            })?;
        }
        attribute(data, attribute_name, body)?;
    }
    Ok(())
}

pub(super) fn encode(
    annotations: &[Annotation],
    site: Site<'_>,
    pool: &mut ConstantPool,
    scope: AnnotationScope<'_>,
    classes: &Classes<'_>,
) -> Result<(u16, Vec<u8>)> {
    let mut groups = [Group::default(), Group::default()];
    collect(annotations, site, &mut groups, pool, scope, classes)?;
    let mut parameter_count = 0;
    if let Site::Method(method) = site {
        parameter_count = method.parameter_annotations.len();
        // Java reflection numbers declared parameters independently of synthetic enum parameters.
        let offset = method.params.len() - parameter_count;
        let lambda = method.flags & 0x1000 != 0 && method.name.starts_with("lambda$");
        for (index, items) in method.parameter_annotations.iter().enumerate() {
            let i = u8::try_from(index).map_err(|_| "too many method parameters")?;
            collect(
                items,
                Site::Parameter(i, &method.params[offset + index].1, !lambda),
                &mut groups,
                pool,
                scope,
                classes,
            )?;
        }
    }
    let mut result = vec![];
    let mut n = 0;
    let [visible, invisible] = groups;
    for (names, groups) in [
        (DECLARATIONS, [visible.declarations, invisible.declarations]),
        (TYPES, [visible.types, invisible.types]),
    ] {
        for (name, entries) in names.into_iter().zip(groups) {
            if !entries.is_empty() {
                let mut body = vec![];
                list(&mut body, entries)?;
                attribute(&mut result, pool.utf(name), body)?;
                n += 1;
            }
        }
    }
    for (name, mut items) in PARAMETERS
        .into_iter()
        .zip([visible.parameters, invisible.parameters])
    {
        if !items.is_empty() {
            items.resize_with(parameter_count, Vec::new);
            let mut body = vec![parameter_count as u8];
            for entries in items {
                list(&mut body, entries)?;
            }
            attribute(&mut result, pool.utf(name), body)?;
            n += 1;
        }
    }
    Ok((n, result))
}

fn encode_one(
    annotation: &Annotation,
    pool: &mut ConstantPool,
    scope: AnnotationScope<'_>,
    classes: &Classes<'_>,
    out: &mut Vec<u8>,
) -> Result<()> {
    let start = out.len();
    let result = encode_checked(annotation, pool, scope, classes, out);
    if result.is_err() && classes.annotation_errors {
        out.truncate(start);
        u2(out, pool.descriptor(&format!("L{};", annotation.name)));
        u2(out, 0);
        return Ok(());
    }
    result
}

fn encode_checked(
    annotation: &Annotation,
    pool: &mut ConstantPool,
    scope: AnnotationScope<'_>,
    classes: &Classes<'_>,
    out: &mut Vec<u8>,
) -> Result<()> {
    let definition = classes
        .get(&annotation.name)?
        .definition
        .as_ref()
        .ok_or_else(|| format!("{} is not an annotation", annotation.name))?;
    for (key, element) in &definition.elements {
        if matches!(element.default, ElementDefault::Required)
            && !annotation.values.iter().any(|(name, _)| name == key)
        {
            return Err(format!("@{} requires '{key}'", annotation.name));
        }
    }
    u2(out, pool.descriptor(&format!("L{};", annotation.name)));
    count(out, annotation.values.len())?;
    for (name, value) in &annotation.values {
        let element = definition
            .elements
            .get(name)
            .ok_or_else(|| format!("unknown @{} element {name}", annotation.name))?;
        u2(out, pool.utf(name));
        encode_value(value, &element.descriptor, pool, scope, classes, out)?;
    }
    Ok(())
}

fn annotation_field<'a>(
    context: AnnotationScope<'a>,
    classes: &'a Classes<'_>,
    qualifier: Option<&str>,
    name: &str,
) -> Result<(&'a Class, &'a crate::syntax::Field)> {
    let caller = context.caller;
    if qualifier.is_none()
        && let Some((class, locals)) = context.locals
        && let Some(field) = locals.iter().rev().find(|f| f.name == name)
    {
        return Ok((class, field));
    }
    let mut instance = context.has_instance && qualifier.is_none();
    let mut scope = match qualifier {
        Some(class) => classes.get(class)?,
        None => caller,
    };
    let (owner, field) = loop {
        let search = if context.package_only {
            if qualifier.is_none() {
                break classes
                    .imported_field(caller, name)?
                    .ok_or_else(|| format!("unknown annotation constant {name}"))?;
            }
            classes.search_package_field(scope, name, caller)?
        } else {
            classes.search_field_from(scope, name, caller)?
        };
        if let Some(found) = search.unique(name)? {
            break found;
        }
        // A local class sees the constant variables of its enclosing method.
        if qualifier.is_none()
            && let Some(field) = scope
                .local
                .as_ref()
                .and_then(|l| l.constants.get())
                .and_then(|c| c.iter().rev().find(|f| f.name == name))
        {
            break (scope, field);
        }
        if qualifier.is_none()
            && let Some(outer) = &scope.enclosing
        {
            instance &= scope.outer_instance().is_some()
                || scope.anonymous.as_ref().is_some_and(|a| {
                    a.bindings
                        .get()
                        .is_some_and(|bindings| bindings.iter().any(|c| c.local == "this"))
                });
            scope = classes.get(outer)?;
        } else if qualifier.is_none()
            && let Some(found) = classes.imported_field(caller, name)?
        {
            instance = false;
            break found;
        } else {
            return Err(format!("unknown annotation constant {}.{name}", scope.name));
        }
    };
    if field.flags & STATIC == 0 && !instance {
        return Err(format!("{}.{} requires an instance", owner.name, name));
    }
    if field.flags & crate::syntax::PRIVATE != 0 {
        classes.check_access(caller, owner, field.flags, name)?;
    }
    Ok((owner, field))
}

fn field_constant(field: &Field) -> Option<crate::constant::Constant> {
    use crate::constant::Constant;
    Some(Constant::from_field(field.constant.get()?, &field.ty))
}

fn expression_constant(
    expr: &crate::syntax::Expr,
    scope: AnnotationScope<'_>,
    classes: &Classes<'_>,
) -> Result<Option<crate::constant::Constant>> {
    use crate::constant::{evaluate, member};
    evaluate(expr, &|e| {
        let (qualifier, name) = member(e).ok_or("expected annotation constant")?;
        let caller = scope.caller;
        let package = caller.name.rsplit_once('/').map_or("", |p| p.0);
        let owner = qualifier
            .map(|q| classes.resolve_type(&caller.imports, package, &q))
            .transpose()?;
        let (_, field) = annotation_field(scope, classes, owner.as_deref(), name)?;
        if field.flags & FINAL == 0 {
            return Ok(None);
        }
        Ok(field_constant(field))
    })
}

impl AnnotationScope<'_> {
    pub(crate) fn constant(
        self,
        value: &Value,
        classes: &Classes<'_>,
    ) -> Option<crate::constant::Constant> {
        match value {
            Value::Member(q, n) => {
                let (_, field) = annotation_field(self, classes, q.as_deref(), n).ok()?;
                field_constant(field)
            }
            Value::Expression(e) => expression_constant(e, self, classes).ok()?,
            _ => None,
        }
    }
}

pub(super) fn encode_value(
    value: &Value,
    ty: &str,
    pool: &mut ConstantPool,
    scope: AnnotationScope<'_>,
    classes: &Classes<'_>,
    out: &mut Vec<u8>,
) -> Result<()> {
    if let Some(component) = ty.strip_prefix('[') {
        out.push(b'[');
        let elements = if let Value::Array(items) = value {
            items.as_slice()
        } else {
            std::slice::from_ref(value)
        };
        count(out, elements.len())?;
        for item in elements {
            encode_value(item, component, pool, scope, classes, out)?;
        }
        return Ok(());
    }
    match value {
        Value::Bool(v) if ty == "Z" => {
            out.push(b'Z');
            u2(out, pool.int(i32::from(*v)));
        }
        Value::Int(v) => {
            let index = match ty {
                "B" if i8::try_from(*v).is_ok() => pool.int(*v),
                "C" if u16::try_from(*v).is_ok() => pool.int(*v),
                "S" if i16::try_from(*v).is_ok() => pool.int(*v),
                "I" => pool.int(*v),
                "J" => pool.add(super::Constant::Long(i64::from(*v))),
                "F" => pool.add(super::Constant::Float((*v as f32).to_bits())),
                "D" => pool.add(super::Constant::Double(f64::from(*v).to_bits())),
                _ => return Err(format!("annotation value does not match {ty}")),
            };
            out.push(ty.as_bytes()[0]);
            u2(out, index);
        }
        Value::Float(v) if ty == "F" => {
            out.push(b'F');
            u2(out, pool.add(super::Constant::Float(v.to_bits())));
        }
        Value::Float(v) if ty == "D" => {
            out.push(b'D');
            u2(
                out,
                pool.add(super::Constant::Double(f64::from(*v).to_bits())),
            );
        }
        Value::Double(v) if ty == "D" => {
            out.push(b'D');
            u2(out, pool.add(super::Constant::Double(v.to_bits())));
        }
        Value::Long(v) => {
            let index = match ty {
                "J" => pool.add(super::Constant::Long(*v)),
                "F" => pool.add(super::Constant::Float((*v as f32).to_bits())),
                "D" => pool.add(super::Constant::Double((*v as f64).to_bits())),
                _ => return Err(format!("annotation value does not match {ty}")),
            };
            out.push(ty.as_bytes()[0]);
            u2(out, index);
        }
        Value::String(v) if ty == "Ljava/lang/String;" => {
            out.push(b's');
            u2(out, pool.utf(v));
        }
        Value::Class(desc) if ty == "Ljava/lang/Class;" => {
            if let Some(binary) = desc
                .trim_start_matches('[')
                .strip_prefix('L')
                .and_then(|s| s.strip_suffix(';'))
            {
                classes.get(binary)?;
            }
            out.push(b'c');
            u2(out, pool.descriptor(desc));
        }
        Value::Expression(expr) => {
            let value = expression_constant(expr, scope, classes)?
                .ok_or("unsupported annotation constant expression")?;
            encode_value(&value.into(), ty, pool, scope, classes, out)?;
        }
        Value::Member(qualifier, name) => {
            let (owner, field) = annotation_field(scope, classes, qualifier.as_deref(), name)?;
            if field.flags & ENUM != 0 && ty == field.ty.descriptor() {
                out.push(b'e');
                u2(out, pool.descriptor(ty));
                u2(out, pool.utf(name));
            } else {
                if field.flags & FINAL == 0 {
                    return Err(format!("{}.{name} is not a constant", owner.name));
                }
                let value = field_constant(field).ok_or_else(|| {
                    format!("{}.{name} is not a constant of type {ty}", owner.name)
                })?;
                encode_value(&value.into(), ty, pool, scope, classes, out)?;
            }
        }
        Value::Annotation(a) if ty == format!("L{};", a.name) => {
            out.push(b'@');
            encode_one(a, pool, scope, classes, out)?;
        }
        _ => return Err(format!("annotation value does not match {ty}")),
    }
    Ok(())
}

/// Copies an annotation, mapping each constant pool index with `index`.
pub(super) fn copy_annotation(
    r: &mut Reader<'_>,
    out: &mut Vec<u8>,
    index: &mut impl FnMut(u16) -> Result<u16>,
) -> Result<()> {
    walk_annotation(r, &mut Copy { out, index })
}

struct Copy<'a, F> {
    out: &'a mut Vec<u8>,
    index: &'a mut F,
}

impl<F: FnMut(u16) -> Result<u16>> ElementVisitor for Copy<'_, F> {
    fn index(&mut self, index: u16) -> Result<()> {
        u2(self.out, (self.index)(index)?);
        Ok(())
    }
    fn count(&mut self, count: u16) {
        u2(self.out, count);
    }
    fn tag(&mut self, tag: u8) {
        self.out.push(tag);
    }
    fn unknown_tag(&self, tag: u8) -> String {
        format!("invalid annotation value tag {tag}")
    }
}
