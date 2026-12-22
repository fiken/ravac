//! Class-level compilation: members in javac's order, constructors, encoding.

use super::*;
use crate::classpath::completion::{unknown_class, unknown_class_error};

fn lint_equals(class: &Class, supers: &[&Class], classes: &Classes<'_>) {
    let Some(site) = &class.hierarchy_sites else {
        return;
    };
    if class.flags & (ABSTRACT | INTERFACE | ENUM) != 0
        || class.components.is_some()
        || class.name == "java/lang/Object"
        || class.anonymous.is_some()
            && class
                .interfaces
                .first()
                .is_some_and(|i| i == "java/util/Comparator")
        || !class.methods.iter().any(|m| {
            m.name == "equals"
                && m.flags & (PUBLIC | STATIC) == PUBLIC
                && m.descriptor() == "(Ljava/lang/Object;)Z"
        })
        || std::iter::once(class)
            .chain(supers.iter().copied())
            .any(|c| {
                c.methods.iter().any(|m| {
                    m.name == "hashCode"
                        && m.flags & (PUBLIC | STATIC) == PUBLIC
                        && m.params.is_empty()
                        && m.ret == Type::Int
                })
            })
    {
        return;
    }
    classes.warnings.borrow_mut().push(crate::lint::Warning {
        offset: site.declaration,
        kind: crate::lint::WarningKind::EqualsWithoutHash {
            owner: class.name.clone(),
            anonymous: class.anonymous.is_some(),
            end: site.end,
        },
    });
}

pub enum ClassOutput {
    Encoded(Vec<u8>),
    Deferred(Box<Pool>, Vec<Option<Code>>),
    /// Encoding failed. Report the error where the class would normally be encoded.
    Failed(String),
    /// The class file has already been sent to the writer.
    Written,
}

impl ClassOutput {
    pub fn finish(self, class: &Class, classes: &Classes<'_>) -> Result<Vec<u8>> {
        let mut bytes = match self {
            Self::Encoded(bytes) => bytes,
            Self::Failed(error) => return Err(error),
            Self::Written => return Err("class file already written".into()),
            Self::Deferred(mut pool, mut methods) => {
                if !classes.emits_outer_this(class)? {
                    for code in methods.iter_mut().flatten() {
                        code.remove_outer_this_store(classes.null_check_outer_this)?;
                    }
                }
                classfile::synthetic::settle_keys(class, classes, &mut pool, &mut methods)?;
                classfile::synthetic::settle_captures(class, classes, &mut pool, &mut methods)?;
                protected::renumber_accesses(class, classes, &mut pool);
                protected::emit(class, classes, &mut pool)?;
                encode(class, *pool, methods, classes, None)?.ok_or("class file limit exceeded")?
            }
        };
        classfile::mark_preview(class, classes, &mut bytes);
        Ok(bytes)
    }

    /// Encodes the class now to release the pool and code before the build ends.
    pub fn encode_early(&mut self, class: &Class, classes: &Classes<'_>) {
        if matches!(self, Self::Deferred(..)) {
            let output = std::mem::replace(self, Self::Encoded(Vec::new()));
            *self = match output.finish(class, classes) {
                Ok(bytes) => Self::Encoded(bytes),
                Err(error) => Self::Failed(error),
            };
        }
    }
}

fn declaration_error(
    diagnostics: &mut Option<&mut Vec<BodyDiagnostic>>,
    offset: usize,
    error: &DeclarationError,
) -> Result<()> {
    let Some(errors) = diagnostics else {
        return Err(error.message(false));
    };
    errors.push(BodyDiagnostic {
        offset,
        kind: BodyError::MethodDeclaration(error.message(true)),
    });
    Ok(())
}

/// javac attributes members in source order, visiting field initializers at their declarations.
/// Stable-sort method errors by the member containing their position.
fn sort_by_member(class: &Class, errors: &mut [BodyDiagnostic]) {
    if errors.len() < 2 {
        return;
    }
    let mut starts: Vec<usize> = class
        .fields
        .iter()
        .filter_map(|f| f.offset)
        .chain(
            class
                .methods
                .iter()
                .filter_map(|m| Some(m.source_span.as_deref()?.start)),
        )
        .collect();
    starts.extend(class.initializer_blocks.iter().map(|b| b.offset));
    if let Some(method) = class.methods.iter().find(|m| m.name == "<clinit>") {
        starts.extend(method.body.iter().filter_map(|s| match s.kind {
            Stmt::StaticBlock(start, ..) => Some(start),
            _ => None,
        }));
    }
    starts.sort_unstable();
    // javac's Flow visits the static initializers, checks the static finals, then visits the
    // instance initializers and finally the methods.
    let mut flow_groups: Vec<(usize, u8)> = class
        .fields
        .iter()
        .filter_map(|f| Some((f.offset?, u8::from(f.flags & STATIC == 0))))
        .chain(
            class
                .methods
                .iter()
                .filter_map(|m| Some((m.source_span.as_deref()?.start, 2))),
        )
        .chain(class.initializer_blocks.iter().map(|b| (b.offset, 1)))
        .collect();
    if let Some(method) = class.methods.iter().find(|m| m.name == "<clinit>") {
        flow_groups.extend(method.body.iter().filter_map(|s| match s.kind {
            Stmt::StaticBlock(start, ..) => Some((start, 0)),
            _ => None,
        }));
    }
    flow_groups.sort_unstable();
    let static_finals: HashSet<usize> = class
        .fields
        .iter()
        .filter(|f| f.flags & (STATIC | FINAL) == STATIC | FINAL)
        .filter_map(|f| f.offset)
        .collect();
    // Flow runs its analyzers one after another over the class.
    let flow_key = |error: &BodyDiagnostic, member: usize| -> (u8, u8, usize) {
        let analyzer = error.kind.flow_analyzer();
        match error.kind {
            BodyError::Assignment(AssignmentError::DefaultConstructor, _) => (analyzer, 3, 0),
            BodyError::Assignment(AssignmentError::Uninitialized, _)
                if static_finals.contains(&error.offset) =>
            {
                (analyzer, 0, usize::MAX)
            }
            _ => {
                let group = member
                    .checked_sub(1)
                    .and_then(|i| flow_groups.get(i))
                    .map_or(2, |&(_, group)| if group == 0 { 0 } else { group + 1 });
                (analyzer, group, member)
            }
        }
    };
    // Flow checks the default constructor after the initializers.
    let initializers_end = class
        .fields
        .iter()
        .filter_map(|f| f.offset)
        .chain(class.initializer_blocks.iter().map(|b| b.offset))
        .max();
    errors.sort_by_key(|error| {
        let order = match error.kind {
            BodyError::ConstructorPlacement(_, end) => end,
            BodyError::Assignment(AssignmentError::DefaultConstructor, _) => {
                initializers_end.map_or(error.offset, |end| end.max(error.offset))
            }
            _ => error.offset,
        };
        let member = starts.partition_point(|&start| start <= order);
        let (analyzer, group, member) = if error.requires_flow_analysis() {
            flow_key(error, member)
        } else {
            (0, 0, member)
        };
        (
            analyzer,
            group,
            member,
            match error.kind {
                BodyError::ConstructorPlacement(ConstructorPlacement::First(_), _) => (0, 0),
                BodyError::ConstructorPlacement(ConstructorPlacement::Return(method_end), _) => {
                    (1, method_end)
                }
                BodyError::ConstructorPlacement(_, _) => (1, error.offset),
                BodyError::Assignment(AssignmentError::DefaultConstructor, _) => (2, 0),
                _ => (0, 0),
            },
        )
    });
}

/// `this(...)` calls in source order: caller, callee and call site.
pub(super) type Delegations = Vec<(String, String, Option<usize>)>;

/// Sites of javac's `recursive.ctor.invocation` errors, as `Check.checkCyclicConstructors` finds
/// them.
fn cyclic_constructor_sites(delegates: &Delegations) -> Vec<Option<usize>> {
    fn check<'a>(
        ctor: Option<&'a str>,
        calls: &mut Vec<(&'a str, &'a str)>,
        acyclic: &mut HashSet<&'a str>,
        locked: &mut Vec<&'a str>,
        found: &mut Vec<&'a str>,
    ) {
        let Some(ctor) = ctor.filter(|c| !acyclic.contains(c)) else {
            return;
        };
        if locked.contains(&ctor) {
            found.push(ctor);
        } else {
            locked.push(ctor);
            let next = calls
                .iter()
                .position(|(caller, _)| *caller == ctor)
                .map(|i| calls.remove(i).1);
            check(next, calls, acyclic, locked, found);
            locked.pop();
        }
        acyclic.insert(ctor);
    }
    let mut calls: Vec<_> = delegates
        .iter()
        .map(|(caller, callee, _)| (caller.as_str(), callee.as_str()))
        .collect();
    let callers: Vec<_> = calls.iter().map(|(caller, _)| *caller).collect();
    let (mut acyclic, mut locked, mut found) = (HashSet::default(), vec![], vec![]);
    for caller in callers {
        check(
            Some(caller),
            &mut calls,
            &mut acyclic,
            &mut locked,
            &mut found,
        );
    }
    found
        .into_iter()
        .filter_map(|ctor| delegates.iter().find(|(_, callee, _)| callee == ctor))
        .map(|(_, _, site)| *site)
        .collect()
}

/// javac's record checks in `Attr.visitMethodDef`, one error per position as `Log` reports them.
fn record_member_errors(class: &Class, method: &Method) -> Vec<(usize, String)> {
    let (Some(components), Some(span)) = (&class.components, method.source_span.as_deref()) else {
        return vec![];
    };
    let record = match (&class.member_name, &class.local) {
        (Some(member), _) => member.as_str(),
        (None, Some(local)) => local.name.as_str(),
        _ => class.name.rsplit('/').next().unwrap(),
    };
    let mut errors = vec![];
    let at_name = |errors: &mut Vec<(usize, String)>, message: String| {
        if !errors.iter().any(|(offset, _)| *offset == span.name) {
            errors.push((span.name, message));
        }
    };
    let generic = method
        .binary_signature
        .as_ref()
        .is_some_and(|s| s.starts_with('<'));
    if let Some(component) = components
        .iter()
        .find(|c| method.params.is_empty() && c.name == method.name)
    {
        let reason = if method.flags & PUBLIC == 0 {
            Some("compiler.misc.method.must.be.public".to_string())
        } else if method.ret != component.ty {
            Some(format!(
                "compiler.misc.accessor.return.type.doesnt.match: {}(), {}",
                method.name, component.name
            ))
        } else if !method.exceptions.is_empty() {
            Some("compiler.misc.accessor.method.cant.throw.exception".into())
        } else if generic {
            Some("compiler.misc.accessor.method.must.not.be.generic".into())
        } else if method.flags & STATIC != 0 {
            Some("compiler.misc.accessor.method.must.not.be.static".into())
        } else {
            None
        };
        if let Some(reason) = reason {
            at_name(
                &mut errors,
                format!("compiler.err.invalid.accessor.method.in.record: {record}, ({reason})"),
            );
        }
        return errors;
    }
    if method.name != "<init>"
        || !method
            .params
            .iter()
            .map(|(_, t)| t.erased())
            .eq(components.iter().map(|c| c.ty.erased()))
    {
        return errors;
    }
    let canonical = |reason: &str| {
        format!(
            "compiler.err.invalid.canonical.constructor.in.record: (compiler.misc.canonical), {record}, ({reason})"
        )
    };
    let protection = |flags: u16| match flags & (PUBLIC | PROTECTED | PRIVATE) {
        PRIVATE => 3,
        PROTECTED => 1,
        0 => 2,
        _ => 0,
    };
    if protection(method.flags) > protection(class.flags) {
        let access = match class.flags & (PUBLIC | PROTECTED | PRIVATE) {
            PUBLIC => "public",
            PROTECTED => "protected",
            PRIVATE => "private",
            _ => "package",
        };
        at_name(
            &mut errors,
            canonical(&format!(
                "compiler.misc.canonical.must.not.have.stronger.access: {access}"
            )),
        );
    }
    if method
        .body
        .as_slice()
        .iter()
        .any(|s| matches!(s.kind, Stmt::This(_) | Stmt::Super(..)))
    {
        at_name(
            &mut errors,
            canonical("compiler.misc.canonical.must.not.contain.explicit.constructor.invocation"),
        );
    }
    if generic {
        at_name(
            &mut errors,
            canonical("compiler.misc.canonical.must.not.declare.type.variables"),
        );
    }
    let varargs = method.flags & VARARGS != 0;
    for (i, ((_, ty), component)) in method.params.iter().zip(components).enumerate() {
        let last = i + 1 == components.len();
        if *ty != component.ty || last && component.varargs != varargs {
            if let Some(&offset) = span.parameters.get(i) {
                errors.push((
                    offset,
                    canonical(
                        "compiler.misc.type.must.be.identical.to.corresponding.record.component.type",
                    ),
                ));
            }
        }
    }
    if !method
        .params
        .iter()
        .map(|(n, _)| n)
        .eq(components.iter().map(|c| &c.name))
    {
        at_name(
            &mut errors,
            canonical("compiler.misc.canonical.with.name.mismatch"),
        );
    }
    if !method.exceptions.is_empty() {
        at_name(
            &mut errors,
            canonical(
                "compiler.misc.throws.clause.not.allowed.for.canonical.constructor: (compiler.misc.canonical)",
            ),
        );
    }
    errors
}

/// javac's error types match any type, so a signature with a missing class may override anything.
pub(super) fn erroneous_signature(classes: &Classes<'_>, method: &Method) -> Result<bool> {
    for (_, ty) in &method.params {
        if classes.erroneous_type(ty)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// javac's superclass iteration stops at an erroneous superclass, before `Object`.
pub(super) fn erroneous_superclass(class: &Class, supers: &[&Class]) -> bool {
    std::iter::once(class)
        .chain(supers.iter().copied())
        .any(|c| c.hierarchy_sites.as_ref().is_some_and(|s| s.invalid_parent))
}

pub(super) fn invalid_override(method: &Method, name_site: usize) -> (usize, &'static str) {
    match method.override_site {
        Some(site) if method.flags & STATIC != 0 => (
            site.get() as usize - 1,
            "compiler.err.static.methods.cannot.be.annotated.with.override",
        ),
        Some(site) => (
            site.get() as usize - 1,
            "compiler.err.method.does.not.override.superclass",
        ),
        None => (
            name_site,
            "compiler.err.anonymous.diamond.method.does.not.override.superclass: (compiler.misc.diamond.anonymous.methods.implicitly.override)",
        ),
    }
}

pub fn compile(
    class: &Class,
    classes: &Classes<'_>,
    diagnostics: Option<&mut Vec<BodyDiagnostic>>,
) -> Result<Option<ClassOutput>> {
    compile_shared(class, classes, diagnostics, &SharedLookups::default())
}

/// javac's `AliveAnalyzer` visits the static initializers and then those of instances. One that
/// cannot complete makes the next one unreachable, also a field.
pub fn unreachable_initializers(class: &Class, classes: &Classes<'_>, errors: &mut Vec<BodyDiagnostic>) {
    if !errors.iter().any(|e| matches!(e.kind, BodyError::InitializerCompletion)) {
        return;
    }
    let is_static = |flags: u16| flags & STATIC != 0;
    let mut visits: Vec<(bool, usize, usize)> = class
        .fields
        .iter()
        .filter_map(|f| Some((!is_static(f.flags), f.offset?, 0)))
        .chain(class.initializer_blocks.iter().map(|b| (true, b.offset, b.end)))
        .chain(class.methods.iter().filter(|m| m.name == "<clinit>").flat_map(|m| {
            m.body.iter().filter_map(|s| match s.kind {
                Stmt::StaticBlock(offset, end, _) => Some((false, offset, end)),
                _ => None,
            })
        }))
        .collect();
    if classes.compiler_level < 22 {
        // A member class counts as an initializer too.
        let members = class.nested.iter().filter_map(|name| classes.find(name).ok().flatten());
        let own = |c: &&Class| c.member_name.is_some() && c.enclosing.as_ref() == Some(&class.name);
        let sites = members.filter(own).filter_map(|c| c.hierarchy_sites.as_ref());
        visits.extend(sites.map(|s| (!s.declared_static, s.declaration, 0)));
    }
    visits.sort_unstable();
    let mut at = errors
        .iter()
        .position(|e| matches!(e.kind, BodyError::InitializerCompletion))
        .unwrap();
    let mut dead = HashSet::default();
    errors.retain(|e| {
        let visited = visits.iter().any(|(_, offset, _)| *offset == e.offset);
        let completion = visited && matches!(e.kind, BodyError::InitializerCompletion);
        if completion {
            dead.insert(e.offset);
        }
        !completion && !(visited && matches!(e.kind, BodyError::UnreachableStatement))
    });
    at = at.min(errors.len());
    let mut alive = true;
    for (_, offset, end) in visits {
        let kind = if !alive {
            BodyError::UnreachableStatement
        } else if dead.contains(&offset) {
            BodyError::InitializerCompletion
        } else {
            continue;
        };
        alive = !dead.contains(&offset);
        let within = |e: &BodyDiagnostic| e.kind.flow_analyzer() == 1 && (offset..end).contains(&e.offset);
        // An unreachable block is reported before the errors in it.
        let place = match kind {
            BodyError::UnreachableStatement => errors.iter().position(within),
            _ => errors.iter().rposition(within).map(|last| last + 1),
        };
        at = place.unwrap_or(at).max(at);
        let last = errors.iter().rposition(within).map_or(0, |last| last + 1);
        errors.insert(at, BodyDiagnostic { offset, kind });
        at = at.max(last) + 1;
    }
}

/// Like `compile`, with lookups shared across classes from the same `classes`.
pub fn compile_shared<'a>(
    class: &'a Class,
    classes: &'a Classes<'_>,
    mut diagnostics: Option<&mut Vec<BodyDiagnostic>>,
    lookups: &SharedLookups<'a>,
) -> Result<Option<ClassOutput>> {
    let mut missing_super = false;
    if classes.recover_missing {
        let mut missing = class
            .hierarchy_sites
            .as_ref()
            .is_some_and(|s| s.unresolved_supertype);
        for parent in class.parent.iter().chain(&class.interfaces) {
            missing |= classes.find(parent)?.is_none();
        }
        // javac attributes a class with an erroneous supertype like any other.
        if missing && diagnostics.is_none() {
            return Ok(None);
        }
        missing_super = missing;
        for parent in class.parent.iter() {
            if classes.find(parent)?.is_none() {
                classes.recover_supertype(parent, false);
            }
        }
        for parent in class.interfaces.iter() {
            if classes.find(parent)?.is_none() {
                classes.recover_supertype(parent, true);
            }
        }
    }
    // javac completes a local or anonymous class during Attr and reports its supertypes there.
    let mut local_header = false;
    if (class.local.is_some() || class.anonymous.is_some())
        && let Some(sites) = &class.hierarchy_sites
    {
        let mut found = vec![];
        hierarchy::check_supertype_kinds(class, sites, classes, true, |offset, message| {
            found.push((offset, message))
        })?;
        if let Some(&(offset, _)) = found.first() {
            let Some(errors) = diagnostics.as_deref_mut() else {
                let mut plain = vec![];
                hierarchy::check_supertype_kinds(class, sites, classes, false, |_, message| {
                    plain.push(message)
                })?;
                let raw = found.swap_remove(0).1;
                return Err(classes.plain_error(offset, plain.swap_remove(0), || raw));
            };
            for (offset, message) in found {
                errors.push(BodyDiagnostic {
                    offset,
                    kind: BodyError::MethodDeclaration(message),
                });
            }
            local_header = true;
            // javac drops a class from the interfaces; ravac stops at the reported header.
            for name in &class.interfaces {
                if classes
                    .find(name)?
                    .is_some_and(|c| c.flags & INTERFACE == 0)
                {
                    if let Some((offset, key)) = hierarchy::enum_superclass(class, classes)? {
                        report_key(offset, key, classes, &mut diagnostics)?;
                    }
                    return Ok(None);
                }
            }
        }
    }
    if let Some((offset, key)) = hierarchy::enum_superclass(class, classes)? {
        report_key(offset, key, classes, &mut diagnostics)?;
    }
    for (offset, raw, plain) in hierarchy::check_sealing(class, classes)? {
        let Some(errors) = diagnostics.as_deref_mut() else {
            return Err(classes.plain_error(offset, plain, || raw));
        };
        errors.push(BodyDiagnostic {
            offset,
            kind: BodyError::MethodDeclaration(raw),
        });
    }
    if class.local.is_some() || class.anonymous.is_some() {
        let mut found = vec![];
        let checked = check_duplicate_methods(
            classes,
            class,
            diagnostics.is_some(),
            |offset, _, message| found.push((offset, message)),
        );
        if !classes.recover_missing {
            checked?;
        }
        if let Some(errors) = diagnostics.as_deref_mut() {
            for (offset, message) in found {
                errors.push(BodyDiagnostic {
                    offset,
                    kind: BodyError::MethodDeclaration(message),
                });
            }
        } else if let Some((offset, message)) = found.into_iter().next() {
            return Err(classes.plain_error(offset, message.clone(), || message));
        }
    }
    let supers = classes.superclasses(&class.name)?;
    if let Some(parent) = supers.first()
        && parent.flags & (FINAL | 0x0200) != 0
    {
        if local_header && parent.flags & 0x0200 != 0 {
            return Ok(None);
        }
        // javac reports a final superclass and attributes the class.
        if diagnostics.is_none() && classes.recover_missing {
            return Err(format!("invalid superclass {}", parent.name));
        }
        if diagnostics.is_none() || parent.flags & 0x0200 != 0 {
            return Ok(None);
        }
    }
    let interfaces = types::interfaces(class, &supers, classes)?;
    let mut inherited: Vec<_> = supers.iter().chain(&interfaces).copied().collect();
    if class.parent.is_some() && !erroneous_superclass(class, &supers)
        && let Some(object) = classes.find("java/lang/Object")?
    {
        inherited.push(object);
    }
    let raw = diagnostics.is_some();
    if let Some(definition) = &class.definition {
        let misuses = [
            definition
                .supertype
                .map(|offset| (offset, DeclarationError::AnnotationExtends)),
            definition.type_parameters.map(|offset| {
                let name = classes.qualified_name(&class.name);
                (offset, DeclarationError::GenericAnnotation(name))
            }),
        ];
        for (offset, error) in misuses.into_iter().flatten() {
            // javac's header reports a class after `extends` first, at the same position.
            if matches!(error, DeclarationError::AnnotationExtends)
                && let Some(name) = &definition.extended
                && classes
                    .find(name)?
                    .is_some_and(|c| c.flags & INTERFACE == 0)
            {
                let kind = crate::diagnostics::bounds::SupertypeKind::Interface;
                let Some(errors) = diagnostics.as_deref_mut() else {
                    return Err(kind.message(classes, false));
                };
                errors.push(BodyDiagnostic {
                    offset,
                    kind: BodyError::MethodDeclaration(kind.message(classes, true)),
                });
                continue;
            }
            declaration_error(&mut diagnostics, offset, &error)?;
        }
    }
    while let Some((offset, name)) = missing::inherited_class(class, &inherited, classes)? {
        let Some(errors) = diagnostics.as_deref_mut() else {
            return Err(unknown_class_error(&name));
        };
        classes.recover_supertype(&name, false);
        errors.push(BodyDiagnostic { offset, kind: BodyError::BadClass(name) });
    }
    let header_start = diagnostics.as_deref().map_or(0, |errors| errors.len());
    if let Some((offset, key)) = hierarchy::generic_throwable(class, classes)? {
        report_key(offset, key, classes, &mut diagnostics)?;
    }
    let clashes::ClashDiagnostics {
        mut issues,
        mut recoverable,
        mut class_issue_count,
        mut invalid_overrides,
    } = {
        let _projected = types::ProjectionCache::new();
        clashes::check(class, &inherited, classes, raw)?
    };
    // javac's `checkAllDefined` runs first and hides later errors at the class position.
    if let Some(sites) = &class.hierarchy_sites
        && !issues.is_empty()
        && class.flags & (ABSTRACT | INTERFACE) == 0
        && let Some(message) = clashes::first_unimplemented_abstract(classes, class, raw)
    {
        let site = sites.declaration;
        if let Some(issue) = issues.iter_mut().find(|(pos, _)| *pos == site) {
            issue.1 = message;
        } else {
            let index = issues
                .iter()
                .position(|(pos, _)| *pos > site)
                .unwrap_or(issues.len());
            issues.insert(index, (site, message));
            class_issue_count += 1;
        }
    }
    // javac's `checkClassBounds` follows `checkAllDefined` at the class position while attributing.
    if let Some(sites) = &class.hierarchy_sites
        && !issues.iter().any(|(pos, _)| *pos == sites.declaration)
        && let Some(message) = hierarchy::class_bound_conflict(classes, class, raw)?
        && (class.flags & (ABSTRACT | INTERFACE) != 0
            || clashes::first_unimplemented_abstract(classes, class, raw).is_none())
    {
        let site = sites.declaration;
        let index = issues
            .iter()
            .position(|(pos, _)| *pos > site)
            .unwrap_or(issues.len());
        issues.insert(index, (site, message));
        class_issue_count += 1;
    }
    if class.parent.as_deref() == Some("java/lang/Enum")
        && !class.is_enum_declaration()
        && let Some(sites) = &class.hierarchy_sites
    {
        if !raw {
            let message = "only enum declarations can extend java.lang.Enum".to_owned();
            return Err(classes.plain_error(sites.declaration, message, || {
                "compiler.err.enum.no.subclassing".into()
            }));
        }
        recoverable = false;
        issues.insert(
            0,
            (sites.declaration, "compiler.err.enum.no.subclassing".into()),
        );
    }
    for method in &class.methods {
        if let Some(span) = method.source_span.as_deref()
            && span.body == span.end
            && !span.default_value
            && method.flags & (NATIVE | ABSTRACT) == 0
            && !issues.iter().any(|(pos, _)| *pos == span.name)
        {
            recoverable = false;
            issues.push((
                span.name,
                if raw {
                    "compiler.err.missing.meth.body.or.decl.abstract".into()
                } else {
                    format!("missing body for method {}", method.name)
                },
            ));
        }
    }
    if classes.lint_try
        && interfaces
            .iter()
            .any(|i| i.name == "java/lang/AutoCloseable")
        && let Some(sites) = &class.hierarchy_sites
    {
        resources::warn_interrupted_close(
            classes,
            &class.declaration_type(),
            sites.declaration,
            sites.declaration,
        )?;
    }
    if issues.is_empty() && classes.overrides {
        lint_equals(class, &supers, classes);
    }
    let invalid_declaration = !issues.is_empty();
    if invalid_declaration {
        let Some(errors) = diagnostics.as_deref_mut() else {
            return Err(format!(
                "{}: {}",
                classes.qualified_name(&class.name),
                issues[0].1
            ));
        };
        errors.extend(issues.into_iter().map(|(offset, message)| BodyDiagnostic {
            offset,
            kind: BodyError::MethodDeclaration(message),
        }));
    }
    // javac attributes the bodies after these errors; only the overrides and bridges are unusable.
    let invalid_members = invalid_declaration && !recoverable;
    if invalid_members {
        invalid_overrides.extend(
            class
                .methods
                .iter()
                .filter_map(|m| Some(m.source_span.as_deref()?.name)),
        );
    }
    let mut bridges = hierarchy::Bridges::default();
    let serial_access = crate::lint::serial::AccessScope::for_class(class, classes)?;
    let mut pool = Pool::emitting();
    let mut methods = vec![];
    let mut delegates = vec![];
    let method_owners = lookups.clone();
    for field in &class.fields {
        check_declared_type(
            &field.ty,
            classes,
            class,
            field.offset.map(TypeUseSite::At),
            diagnostics.as_deref_mut(),
        )?;
    }
    for field in &class.fields {
        if let (Some(Literal::String(text)), Some(init)) =
            (field.constant.get(), class.field_initializer(field))
        {
            let offset = match &init.expr {
                Expr::Binary(.., site) => Some(site.operator),
                _ => init.offset,
            };
            strings::check_string_constant(
                classes,
                &mut pool,
                diagnostics.as_deref_mut(),
                text,
                offset,
            )?;
        }
    }
    // javac's Attr.visitVarDef for the component fields.
    for component in class.components.iter().flatten() {
        if let Some(offset) = component.offset
            && crate::syntax::records::object_method_name(&component.name)
        {
            let Some(errors) = diagnostics.as_deref_mut() else {
                return Err(msg!(
                    "compiler.err.illegal.record.component.name",
                    component.name
                ));
            };
            errors.push(BodyDiagnostic {
                offset,
                kind: BodyError::MethodDeclaration(format!(
                    "compiler.err.illegal.record.component.name: {}",
                    component.name
                )),
            });
        }
    }
    let mut anonymous_init = None;
    let mut anonymous_method_uncaught = vec![];
    for method in &class.methods {
        if class.anonymous.is_some() && method.name == "<init>" {
            anonymous_init = Some(methods.len());
            methods.push(None);
            continue;
        }
        for (index, exception) in method.exceptions.iter().enumerate() {
            if classes.recover_missing && classes.find(exception)?.is_none() {
                continue;
            }
            classes.get(exception)?;
            let throwable = classes.is_subtype(exception, "java/lang/Throwable");
            if let Err(error) = &throwable
                && let Some((name, _)) = unknown_class(error)
                && let Some(errors) = diagnostics.as_deref_mut()
                && let Some(span) = method.source_span.as_deref()
            {
                let name = classes.missing_class_name(name).to_owned();
                classes.recover_supertype(&name, false);
                errors.push(BodyDiagnostic { offset: span.name, kind: BodyError::BadClass(name) });
                continue;
            }
            if !throwable? {
                // javac's Attr.visitMethodDef checks each thrown type against Throwable.
                let site = method
                    .source_span
                    .as_ref()
                    .and_then(|s| s.throws.get(index).copied());
                let (Some(errors), Some(offset)) = (diagnostics.as_deref_mut(), site) else {
                    return Err(format!("{exception} is not throwable"));
                };
                let variable = method
                    .binary_signature
                    .as_deref()
                    .and_then(|s| s.split('^').nth(index + 1))
                    .and_then(|t| t.strip_prefix('T')?.strip_suffix(';'));
                let found = variable.map_or_else(|| classes.qualified_name(exception), Into::into);
                errors.push(BodyDiagnostic {
                    offset,
                    kind: BodyError::MethodDeclaration(format!(
                        "compiler.err.prob.found.req: (compiler.misc.inconvertible.types: {found}, {})",
                        classes.qualified_name("java/lang/Throwable")
                    )),
                });
            }
        }
        let object_string = method.name == "toString"
            && method.params.is_empty()
            && method.ret == Type::Object("java/lang/String".into())
            && method.flags & (PUBLIC | STATIC) == PUBLIC;
        let overrides = {
            let _projected = types::ProjectionCache::new();
            hierarchy::overrides(
                class,
                method,
                &inherited,
                classes,
                &mut pool,
                &mut bridges,
                &invalid_overrides,
            )
        }?;
        let requires_override = method.override_site.is_some() && method.name != "<init>"
            || (class.anonymous.as_ref().is_some_and(|a| a.diamond)
                && method.flags & PRIVATE == 0
                && !method.name.starts_with('<'));
        let component = class.components.as_ref().and_then(|components| {
            components
                .iter()
                .find(|c| method.params.is_empty() && c.name == method.name)
        });
        let accessor_error = component.and_then(|_| safe_varargs::check_accessor(classes, method));
        for (offset, message) in record_member_errors(class, method)
            .into_iter()
            .chain(accessor_error)
        {
            let Some(errors) = diagnostics.as_deref_mut() else {
                return Err(format!("invalid record member {}", method.name));
            };
            errors.push(BodyDiagnostic {
                offset,
                kind: BodyError::MethodDeclaration(message),
            });
        }
        let static_override = method.override_site.is_some() && method.flags & STATIC != 0;
        if static_override
            || requires_override
                && !overrides
                && component.is_none()
                && (missing_super || !object_string && !erroneous_signature(classes, method)?)
        {
            if let (Some(errors), Some(span)) =
                (diagnostics.as_deref_mut(), method.source_span.as_deref())
            {
                let (offset, message) = invalid_override(method, span.name);
                errors.push(BodyDiagnostic {
                    offset,
                    kind: BodyError::MethodDeclaration(message.into()),
                });
            } else {
                return Err(format!(
                    "{} does not override a supported superclass method",
                    method.name
                ));
            }
        }
        if let Some(span) = method.source_span.as_deref() {
            if let Some(error) = safe_varargs::check_declaration(classes, class, method, span.name)
            {
                let Some(errors) = diagnostics.as_deref_mut() else {
                    return Err(error);
                };
                errors.push(BodyDiagnostic {
                    offset: span.name,
                    kind: BodyError::MethodDeclaration(error),
                });
            }
            if span.default_value {
                let error = DeclarationError::DefaultOutsideAnnotation;
                declaration_error(&mut diagnostics, span.name, &error)?;
            }
            if method.flags & (ABSTRACT | NATIVE) != 0 && span.body != span.end {
                let (offset, error) = if method.flags & NATIVE != 0 {
                    (span.name, DeclarationError::NativeBody)
                } else if class.flags & INTERFACE != 0 {
                    (span.body, DeclarationError::InterfaceMethodBody)
                } else {
                    (span.name, DeclarationError::AbstractBody)
                };
                let Some(errors) = diagnostics.as_deref_mut() else {
                    return Err(error.message(false));
                };
                errors.push(BodyDiagnostic {
                    offset,
                    kind: BodyError::Invocation(error.message(true)),
                });
            }
        }
        let mut uncaught = vec![];
        let offset = method.source_span.as_deref().map_or(0, |s| s.start);
        let lower = protected::enter_lower_member(classes, class, offset);
        let mut context = Context::new(class, classes, method, &mut pool);
        context.code.use_wide_jumps(wide::contains(class, method));
        context.method_owners = method_owners.clone();
        context.serial_access = serial_access;
        context.uncaught = Some(&mut uncaught);
        context.diagnostics = diagnostics.as_deref_mut();
        let compiled = context.compile_method(&mut delegates);
        drop(lower);
        methods.push(compiled.map_err(|err| format!("{}: {err}", method.name))?);
        if class.anonymous.is_some() && method.source_span.as_deref().is_some() {
            anonymous_method_uncaught.append(&mut uncaught);
        } else if let Some(errors) = diagnostics.as_deref_mut() {
            errors.append(&mut uncaught);
        }
    }
    if let Some(errors) = diagnostics.as_deref_mut() {
        sort_by_member(class, &mut errors[header_start + class_issue_count..]);
    }
    if let Some(index) = anonymous_init {
        let anonymous = class.anonymous.as_ref().unwrap();
        let mut flags = class.methods[index].flags;
        if classes.target_level < 11 && class.flags & ENUM != 0 {
            flags &= !PRIVATE;
        }
        if class.has_instance_initializers() {
            let mut probe = Pool::default();
            let constructor = anonymous.make_constructor(flags);
            let mut context = Context::new(class, classes, &constructor, &mut probe);
            context.method_owners = method_owners.clone();
            context.diagnostics = diagnostics.as_deref_mut();
            context.compile_method(&mut vec![])?;
        }
        let _ = anonymous
            .exceptions
            .set(anonymous.thrown_by_constructor(classes)?);
        let ctor = anonymous
            .constructor
            .get_or_init(|| anonymous.make_constructor(flags));
        let mut context = Context::new(class, classes, ctor, &mut pool);
        context.code.use_wide_jumps(wide::contains(class, &class.methods[index]));
        context.method_owners = method_owners;
        context.serial_access = serial_access;
        context.diagnostics = diagnostics.as_deref_mut();
        context.pool.note_constructor(true);
        let compiled = context.compile_method(&mut delegates);
        pool.note_constructor(false);
        methods[index] = compiled?;
        if let Some(errors) = diagnostics.as_deref_mut() {
            // javac attributes the initializers of the body in member order.
            sort_by_member(class, &mut errors[header_start + class_issue_count..]);
            errors.append(&mut anonymous_method_uncaught);
        }
    }
    if let Some(annotation) = class
        .annotations
        .iter()
        .find(|a| a.type_use.is_none() && a.name == "java/lang/FunctionalInterface")
        && class.flags & (INTERFACE | ANNOTATION) == INTERFACE
        && let Some(problem) = references::functional_problem(classes, class, false)?
    {
        let Some(errors) = diagnostics.as_deref_mut() else {
            return Err(format!(
                "{}: {}",
                classes.qualified_name(&class.name),
                msg!("compiler.err.bad.functional.intf.anno")
            ));
        };
        let offset = annotation
            .offset
            .or(class.hierarchy_sites.as_ref().map(|s| s.declaration));
        errors.push(BodyDiagnostic {
            offset: offset.unwrap_or_default(),
            kind: BodyError::MethodDeclaration(format!(
                "compiler.err.bad.functional.intf.anno.1: {problem}"
            )),
        });
    }
    if invalid_members {
        // javac's checkAllDefined comes first, and Log drops later errors at its position.
        if class.flags & (ABSTRACT | INTERFACE) == 0
            && let (Some(sites), Some(errors)) = (&class.hierarchy_sites, diagnostics)
            && let Ok(
                hierarchy::Implementations::Invalid(message)
                | hierarchy::Implementations::Missing(message),
            ) = {
                let _projected = types::ProjectionCache::new();
                hierarchy::check_implementations(
                    class,
                    &supers,
                    &interfaces,
                    // The erased overrides marked as implementations need not override.
                    &mut hierarchy::Bridges::default(),
                    classes,
                    &mut Pool::default(),
                    raw,
                )
            }
            && message.starts_with("compiler.err.does.not.override.abstract")
        {
            let mut index = 0;
            errors.retain(|e| {
                index += 1;
                index <= header_start || e.offset != sites.declaration
            });
            errors.insert(
                header_start,
                BodyDiagnostic {
                    offset: sites.declaration,
                    kind: BodyError::MethodDeclaration(message),
                },
            );
        }
        return Ok(None);
    }
    if let hierarchy::Implementations::Invalid(message)
    | hierarchy::Implementations::Missing(message) = {
        let _projected = types::ProjectionCache::new();
        hierarchy::check_implementations(
            class,
            &supers,
            &interfaces,
            &mut bridges,
            classes,
            &mut pool,
            raw,
        )
    }? {
        if let (Some(sites), Some(errors)) = (&class.hierarchy_sites, diagnostics) {
            // javac reports one error per position.
            if !errors[header_start..]
                .iter()
                .any(|e| e.offset == sites.declaration)
            {
                errors.insert(
                    header_start,
                    BodyDiagnostic {
                        offset: sites.declaration,
                        kind: BodyError::MethodDeclaration(message),
                    },
                );
            }
            return Ok(None);
        }
        return Err(message);
    }
    if !bridges.generated.is_empty()
        && let Some(output) = &classes.source_output
    {
        output.bridge_owners.borrow_mut().insert(class.name.clone());
    }
    if invalid_declaration {
        return Ok(None);
    }
    let cycles = cyclic_constructor_sites(&delegates);
    if let Some(errors) = diagnostics.as_deref_mut() {
        errors.extend(cycles.into_iter().map(|offset| BodyDiagnostic {
            offset: offset.unwrap_or_default(),
            kind: BodyError::MethodDeclaration("compiler.err.recursive.ctor.invocation".into()),
        }));
    } else if !cycles.is_empty() {
        const KEY: &str = "compiler.err.recursive.ctor.invocation";
        // Check cyclic delegation after attributing all members. Give every
        // cycle the same order so the constructor traversal determines which
        // one is reported first, but keep the position of its closing call.
        for offset in cycles {
            let order = class.hierarchy_sites.as_ref().map_or(offset.unwrap_or_default(), |s| s.end);
            let message = classes.diagnostic_message(msg!(KEY), || KEY.into());
            classes.plain_attr.borrow_mut().push((order, offset, message));
        }
        return Ok(None);
    }
    if pool.invalid_parameters
        || !classes
            .stop
            .allows(crate::phases::Phase::Generate, classes.recover_missing && !classes.preserve_output.get())
    {
        return Ok(None);
    }
    let owners = hierarchy::bridge_search_order(class, classes);
    pool.sort_bridges(|bridge| hierarchy::bridge_rank(&owners, bridge));
    if classes.compiler_level < 24 {
        let lower = protected::enter_lower_member(classes, class, usize::MAX);
        protected::number_lambda_accesses(class, classes, &mut pool);
        drop(lower);
    }
    pool.order_lambdas(class);
    let deserialize = serialization::deserialize_method(&mut pool, class)?;
    pool.finish_lambda_methods(deserialize);
    let pattern_site = pool.pattern_site;
    let mut oversized = false;
    let mut restart = false;
    let bodies = class.methods.iter().zip(&mut methods);
    let bodies = bodies.filter_map(|(method, code)| Some((method, code.as_mut()?)));
    let mut bodies: Vec<_> = bodies.chain(pool.synthetic_bodies()).collect();
    // javac adds `<clinit>` last.
    bodies.sort_by_key(|(method, _)| method.name == "<clinit>");
    let mut missing = false;
    for (_, code) in &mut bodies {
        let mut failures = classes.generate_failures.borrow_mut();
        for failure in code.take_missing_parameters() {
            missing = true;
            failures.push(failure);
        }
    }
    if missing {
        return Ok(None);
    }
    for (method, code) in bodies {
        if code.exceeds_size_limit()? {
            let offset = if code.lambda_site.is_none() {
                let first = method.body.first().map(|stmt| match stmt.kind {
                    Stmt::StaticBlock(start, ..) => start,
                    _ => stmt.offset.unwrap_or_default(),
                });
                first
                    .filter(|_| method.name == "<clinit>")
                    .or_else(|| method.source_span.as_deref().map(|s| s.name))
                    .or_else(|| class.hierarchy_sites.as_ref().map(|s| s.declaration))
            } else if classes.compiler_level >= 24 {
                // `LambdaToMethod` takes the position that the phase before it left.
                let top = protected::top_level(classes, class);
                top.hierarchy_sites.as_ref().map(|s| s.start)
            } else {
                Some(pattern_site)
            };
            let limits = code
                .distant_tries()
                .map(|site| (site, "compiler.err.limit.code.too.large.for.try.stmt"))
                .chain([(offset.unwrap_or_default(), "compiler.err.limit.code")]);
            for (offset, key) in limits {
                match diagnostics.as_deref_mut() {
                    Some(errors) => errors.push(BodyDiagnostic {
                        offset,
                        kind: BodyError::MethodDeclaration(key.into()),
                    }),
                    None => {
                        let message =
                            classes.diagnostic_message(crate::messages::msg!(key), || key.into());
                        let mut errors = classes.plain_attr.borrow_mut();
                        errors.push((0, Some(offset), message));
                    }
                }
            }
            classes.generate_failed.set(true);
            oversized = true;
        } else if code.needs_wide_jumps()? {
            wide::insert(class, method, code.lambda_site);
            restart = true;
        }
    }
    if oversized || restart || pool.long_string_reported {
        return Ok(None);
    }
    pool.retain_helper_uses(&mut methods, class, classes)?;
    // Already over the limit. Report the error with its position before deferred writing.
    if pool.exceeded_limit().is_none()
        && (classes.policy.is_some()
            || pool.enum_map.is_some()
            || classes.debug.coverage && class.enclosing.is_some() && pool.has_captures(&methods)
            || !class.nested.is_empty() && class.enclosing.is_none()
            || (classes.target_level < 11
                && (class.enclosing.is_some() || !class.nested.is_empty()))
            || classes.may_omit_outer_this(class)?)
    {
        return Ok(Some(ClassOutput::Deferred(Box::new(pool), methods)));
    }
    protected::emit(class, classes, &mut pool)?;
    Ok(encode(class, pool, methods, classes, diagnostics)?.map(ClassOutput::Encoded))
}

fn encode(
    class: &Class,
    mut pool: Pool,
    methods: Vec<Option<Code>>,
    classes: &Classes<'_>,
    diagnostics: Option<&mut Vec<BodyDiagnostic>>,
) -> Result<Option<Vec<u8>>> {
    let err = match classfile::encode(class, &mut pool, methods, classes) {
        Ok(bytes) => return Ok(Some(bytes)),
        Err(err) => err,
    };
    let Some(limit) = pool.exceeded_limit() else {
        return Err(err);
    };
    match (diagnostics, &class.hierarchy_sites) {
        (Some(errors), Some(sites)) => {
            errors.push(BodyDiagnostic {
                offset: sites.declaration,
                kind: BodyError::MethodDeclaration(limit.message(true)),
            });
            Ok(None)
        }
        _ => Err(limit.message(false)),
    }
}

fn report_key(
    offset: usize,
    key: &'static str,
    classes: &Classes<'_>,
    diagnostics: &mut Option<&mut Vec<BodyDiagnostic>>,
) -> Result<()> {
    let Some(errors) = diagnostics.as_deref_mut() else {
        return Err(classes.plain_error(offset, crate::messages::msg!(key), || key.into()));
    };
    errors.push(BodyDiagnostic { offset, kind: BodyError::MethodDeclaration(key.into()) });
    Ok(())
}
