use super::*;
use crate::messages::{diag, msg};

pub(crate) fn object_completion_site(
    units: &[Class],
    origins: &[usize],
    classes: &Classes<'_>,
) -> Result<Option<(usize, usize)>> {
    if !classes.no_system && classes.fail_complete.as_deref() != Some("java.lang.Object")
        || classes.find("java/lang/Object")?.is_some()
    {
        return Ok(None);
    }
    let source: HashMap<_, _> = units
        .iter()
        .zip(origins)
        .map(|(c, file)| (c.name.as_str(), (c, *file)))
        .collect();
    let mut visited = HashSet::default();
    for (class, &file) in units.iter().zip(origins) {
        let (mut owner, mut file) = (class, file);
        while visited.insert(&owner.name) {
            let Some(sites) = &owner.hierarchy_sites else {
                break;
            };
            if sites.unresolved_supertype {
                break;
            }
            if let Some(parent) = owner.parent.as_deref().and_then(|p| source.get(p)) {
                (owner, file) = *parent;
            } else {
                return Ok(Some((
                    file,
                    sites
                        .parent
                        .as_ref()
                        .map_or(sites.declaration, |s| s.offset),
                )));
            }
        }
    }
    Ok(None)
}

pub(crate) fn check_inheritance(
    units: &[Class],
    origins: &[usize],
    classes: &Classes<'_>,
    raw: bool,
    incomplete: bool,
    missing_supers: &mut Vec<(usize, usize, BodyError)>,
    recovered: &mut Vec<(usize, usize, String)>,
    local: &mut Vec<(usize, usize, String)>,
    mut fatal_report: impl FnMut(usize, usize, String),
) -> Result<()> {
    // Errors in javac's order; recoverable ones only matter when none is fatal.
    let ordered = std::cell::RefCell::new(Vec::new());
    let mut report = |file, offset, msg| ordered.borrow_mut().push((file, offset, msg, true));
    let mut roots: Vec<_> = units
        .iter()
        .zip(origins)
        .filter_map(|(c, file)| Some((c, *file, c.hierarchy_sites.as_ref()?)))
        .collect();
    // javac completes the member classes of a statically imported class, when it closes the
    // importing file's import scopes, before those of the importing file.
    let mut file_order = HashMap::default();
    struct Index<'u> {
        units: &'u [Class],
        origins: &'u [usize],
        first_unit: HashMap<usize, usize>,
        by_name: HashMap<&'u str, usize>,
    }
    fn visit(
        file: usize,
        index: &Index<'_>,
        order: &mut HashMap<usize, usize>,
        seen: &mut HashSet<usize>,
    ) {
        if !seen.insert(file) {
            return;
        }
        if let Some(&i) = index.first_unit.get(&file) {
            for owner in index.units[i].imports.static_owners() {
                let top = owner.split('$').next().unwrap_or(owner);
                let found = [top, owner].map(|name| index.by_name.get(name).copied());
                if let Some(j) = found.into_iter().flatten().min() {
                    visit(index.origins[j], index, order, seen);
                }
            }
        }
        let rank = order.len();
        order.insert(file, rank);
    }
    let mut index = Index {
        units,
        origins,
        first_unit: HashMap::default(),
        by_name: HashMap::default(),
    };
    for (i, &file) in origins.iter().enumerate() {
        index.first_unit.entry(file).or_insert(i);
    }
    for (j, unit) in units.iter().enumerate() {
        index.by_name.entry(unit.name.as_str()).or_insert(j);
    }
    let mut seen = HashSet::default();
    for &file in origins {
        visit(file, &index, &mut file_order, &mut seen);
    }
    // Top-level classes keep the order of javac's first completion batch.
    roots.sort_by_key(|(c, file, sites)| {
        let rank = if c.name.contains('$') {
            file_order.get(file).copied().unwrap_or(*file)
        } else {
            *file
        };
        (rank, sites.declaration)
    });
    let locations: HashMap<_, _> = roots
        .iter()
        .map(|(c, file, sites)| (c.name.as_str(), (*file, sites.declaration)))
        .collect();
    let mut finished = HashSet::default();
    let mut active = HashSet::default();
    let mut cyclic = HashSet::default();
    let mut pending = Vec::new();
    let mut completed_headers = HashSet::default();
    let mut kinds_checked = HashSet::default();
    let mut check_kinds = |root: &Class, file: usize, sites: &HierarchySites| -> Result<()> {
        // Attr checks local and anonymous classes with their bodies.
        if root.local.is_none() && root.anonymous.is_none() {
            let mut found = vec![];
            check_supertype_kinds(root, sites, classes, raw, |offset, msg| {
                found.push((offset, msg))
            })?;
            // javac's Attr goes on after TypeEnter's supertype errors.
            for (offset, msg) in found {
                ordered.borrow_mut().push((file, offset, msg, false));
            }
        } else {
            check_supertype_kinds(root, sites, classes, raw, |offset, msg| {
                local.push((file, offset, msg))
            })?;
        }
        Ok(())
    };
    // javac completes the classes whose member types a file imports before the file's classes.
    let by_name: HashMap<_, _> = roots
        .iter()
        .map(|&(c, file, sites)| (c.name.as_str(), (c, file, sites)))
        .collect();
    if !incomplete {
        for unit in units.iter().filter(|u| u.enclosing.is_none()) {
            for owner in unit.imports.type_import_owners() {
                if let Some(&(class, file, sites)) = by_name.get(owner)
                    && kinds_checked.insert(class.name.as_str())
                {
                    check_kinds(class, file, sites)?;
                }
            }
        }
    }
    for (root, file, sites) in roots {
        if root
            .enclosing
            .as_deref()
            .is_some_and(|n| cyclic.contains(n))
        {
            cyclic.insert(root.name.as_str());
            continue;
        }
        // All types inherit from java.lang.Object, so a supertype on the root class creates a
        // cycle. javac reports it at the declared supertype.
        if root.name == "java/lang/Object"
            && let Some((site, name)) = sites
                .parent
                .as_ref()
                .zip(root.parent.as_ref())
                .or_else(|| sites.interfaces.first().zip(root.interfaces.first()))
        {
            let label = classes.qualified_name(name);
            let msg = diag!(raw, "compiler.err.cyclic.inheritance", label);
            report(file, site.offset, msg);
            cyclic.insert(root.name.as_str());
            continue;
        }
        if incomplete {
            // With missing types, javac still reports a final superclass or `Record` and attributes the
            // class.
            if root.local.is_none()
                && root.anonymous.is_none()
                && let Some((name, site)) = root.parent.as_ref().zip(sites.parent.as_ref())
                && let Some(base) = classes.find(name)?
            {
                let mut ordered = ordered.borrow_mut();
                if let Some(error @ crate::diagnostics::bounds::SupertypeKind::Final(_)) =
                    crate::diagnostics::bounds::SupertypeKind::check(name, base.flags, false)
                {
                    ordered.push((file, site.offset, error.message(classes, raw), false));
                }
                if name == "java/lang/Record" {
                    ordered.push((file, sites.declaration, record_superclass(classes, raw), false));
                }
            }
        }
        let mut cycles = Vec::new();
        pending.push((root, false, root));
        while let Some((class, leaving, source)) = pending.pop() {
            let name = class.name.as_str();
            if leaving {
                active.remove(name);
                finished.insert(name);
                // javac completes the supertypes of a class before checking its own.
                if !incomplete
                    && let Some(&(member, file, sites)) = by_name.get(name)
                    && kinds_checked.insert(name)
                {
                    check_kinds(member, file, sites)?;
                }
                continue;
            }
            if finished.contains(name) {
                continue;
            }
            if !active.insert(name) {
                let class = cycle_anchor(class, classes)?;
                let name = class.name.as_str();
                if cyclic.insert(name) {
                    let (file, offset) = locations
                        .get(name)
                        .copied()
                        .unwrap_or((file, sites.declaration));
                    let label = class
                        .local
                        .as_ref()
                        .map(|l| l.name.clone())
                        .unwrap_or_else(|| classes.qualified_name(name));
                    let msg = diag!(raw, "compiler.err.cyclic.inheritance", label);
                    cycles.push((name, file, offset, msg));
                }
                continue;
            }
            pending.push((class, true, source));
            for dependency in inheritance_dependencies(class) {
                // javac completes the class that declares a member class first.
                let declaring = class.enclosing.as_ref() == Some(dependency);
                if finished.contains(dependency.as_str()) {
                    if declaring && classes.is_bad_class(dependency) {
                        break;
                    }
                    continue;
                }
                if let Some(base) = classes.find(dependency)? {
                    if class.source.is_none()
                        && classes.is_bad_class(dependency)
                        && source.anonymous.is_none()
                    {
                        let (file, _) = locations[source.name.as_str()];
                        let offset = missing_super_site(source, dependency, classes)?;
                        missing_supers.push((file, offset, BodyError::BadClass(dependency.clone())));
                    }
                    // javac gives a class it cannot load no supertypes.
                    if classes.is_bad_class(dependency) {
                        finished.insert(dependency.as_str());
                        if declaring {
                            break;
                        }
                        continue;
                    }
                    let source = if locations.contains_key(base.name.as_str()) {
                        base
                    } else {
                        source
                    };
                    pending.push((base, false, source));
                } else if class.source.is_none()
                    && source.anonymous.is_none()
                    && (class.parent.as_ref() == Some(dependency)
                        || class.interfaces.contains(dependency))
                    && classes.recover_supertype(dependency, class.interfaces.contains(dependency))
                {
                    let (file, _) = locations[source.name.as_str()];
                    let offset = missing_super_site(source, dependency, classes)?;
                    missing_supers.push((
                        file,
                        offset,
                        BodyError::BadClass(dependency.clone()),
                    ));
                }
            }
        }
        if !cycles.is_empty() {
            check_cyclic_selections(
                root,
                classes,
                &locations,
                raw,
                &mut completed_headers,
                &mut cycles,
                &mut report,
            )?;
            for (_, file, offset, message) in cycles {
                report(file, offset, message);
            }
        }
    }
    let ordered = ordered.into_inner();
    let fatal = ordered.iter().any(|e| e.3);
    for (file, offset, msg, _) in ordered {
        if fatal {
            fatal_report(file, offset, msg);
        } else {
            recovered.push((file, offset, msg));
        }
    }
    Ok(())
}

/// javac's `checkClassBounds`: one parameterized interface inherited with two argument lists.
pub(super) fn class_bound_conflict(
    classes: &Classes<'_>,
    class: &Class,
    raw: bool,
) -> Result<Option<String>> {
    let actual = types::instance_type(classes, class)?;
    let mut parents = types::direct_parents(classes, class, &actual)?;
    if class.parent.is_some() {
        parents.rotate_left(1);
    }
    let mut conflict = None;
    check_interface_bounds(classes, &parents, raw, |msg| conflict = Some(msg))?;
    Ok(conflict)
}

pub(crate) fn check_interface_bounds(
    classes: &Classes<'_>,
    bounds: &[Type],
    raw: bool,
    mut report: impl FnMut(String),
) -> Result<()> {
    // `bindings` gives a supertype the formal's bound for `?`, while javac substitutes a `?` that
    // knows its bound. `written` keeps the `?`.
    let mut pending: Vec<_> = bounds.iter().rev().map(|ty| (ty.clone(), ty.clone(), false)).collect();
    // An intersection's class bound is its superclass, which comes after the interfaces.
    if let Some(name) = bounds.first().and_then(Type::class_name)
        && classes.find(&name)?.is_some_and(|class| class.flags & INTERFACE == 0)
    {
        pending.rotate_right(1);
    }
    let mut seen = HashMap::<String, (Type, Type, bool)>::default();
    while let Some((ty, written, erased)) = pending.pop() {
        let Some(name) = ty.class_name() else {
            continue;
        };
        let Some(class) = classes.find(&name)? else {
            continue;
        };
        if let Some((previous, left, was_erased)) = seen.get(name.as_ref()) {
            if class.flags & INTERFACE != 0
                && !types::same_instantiation(classes, previous, &ty)?
                && !same_written(classes, (previous, left), (&ty, &written))?
            {
                let args = |t: &Type| match t {
                    Type::Parameterized(_, args) => crate::diagnostics::print_types(classes, args),
                    _ => String::new(),
                };
                let left = args(left);
                let right = args(&written);
                let name = classes.qualified_name(&name);
                report(crate::messages::diag!(raw, "compiler.err.cant.inherit.diff.arg", name, left, right));
                // javac's log keeps only the first error at a position.
                return Ok(());
            }
            if *was_erased == erased {
                seen.insert(name.into_owned(), (ty, written, erased));
                continue;
            }
        }
        // Every supertype of a raw type is erased, also above a class without parameters.
        if erased || types::has_erased_supertypes(classes, class, &ty)? {
            let parents = class.interfaces.iter().chain(&class.parent);
            let parents: Vec<_> = parents.map(|name| Type::Object(name.as_str().into())).collect();
            pending.extend(parents.into_iter().rev().map(|ty| (ty.clone(), ty, true)));
            seen.insert(name.into_owned(), (ty, written, erased));
            continue;
        }
        let parents = class_bounds(classes, class, &ty)?;
        let written_parents = match wildcards_as_variables(&written) {
            Some(marked) => class_bounds(classes, class, &marked)?
                .iter()
                .map(|parent| {
                    crate::syntax::map_variables(parent, &|name, _| {
                        (name == WILDCARD_VARIABLE).then_some(Type::Wildcard)
                    })
                })
                .collect(),
            None if ty == written => parents.clone(),
            None => class_bounds(classes, class, &written)?,
        };
        seen.insert(name.into_owned(), (ty, written, erased));
        pending.extend(parents.into_iter().zip(written_parents).map(|(ty, w)| (ty, w, false)).rev());
    }
    Ok(())
}

/// Compares the written types, where `?` is equivalent to `? extends T` if its bound is below `T`.
fn same_written(classes: &Classes<'_>, left: (&Type, &Type), right: (&Type, &Type)) -> Result<bool> {
    let (mut a, mut b) = (left.1.clone(), right.1.clone());
    if let (Type::Parameterized(_, xs), Type::Parameterized(_, ys)) = (&mut a, &mut b)
        && let (Type::Parameterized(_, left), Type::Parameterized(_, right)) = (left.0, right.0)
    {
        for (index, (x, y)) in xs.iter_mut().zip(ys).enumerate() {
            let (Type::Extends(bound), limit) = (match (&*x, &*y) {
                (Type::Wildcard, Type::Extends(limit)) => (&left[index], limit),
                (Type::Extends(limit), Type::Wildcard) => (&right[index], limit),
                _ => continue,
            }) else {
                continue;
            };
            if types::assignable(classes, bound, limit)? {
                *x = Type::Wildcard;
                *y = Type::Wildcard;
            }
        }
    }
    types::same_instantiation(classes, &a, &b)
}

const WILDCARD_VARIABLE: &str = "?";

fn wildcards_as_variables(ty: &Type) -> Option<Type> {
    let Type::Parameterized(name, args) = ty else {
        return None;
    };
    args.contains(&Type::Wildcard).then(|| {
        let args = args.iter().map(|arg| match arg {
            Type::Wildcard => Type::Variable(
                WILDCARD_VARIABLE.into(),
                Type::Object("java/lang/Object".into()).into(),
            ),
            _ => arg.clone(),
        });
        Type::Parameterized(name.clone(), args.collect())
    })
}

/// Supertypes in the order of `checkClassBounds`, interfaces first.
fn class_bounds(classes: &Classes<'_>, class: &Class, ty: &Type) -> Result<Vec<Type>> {
    let mut parents = types::direct_parents(classes, class, ty)?;
    if class.parent.is_some() && !parents.is_empty() {
        parents.rotate_left(1);
    }
    if let Type::Parameterized(..) = ty
        && let Some(sites) = &class.hierarchy_sites
        && !sites.wildcard_interfaces.is_empty()
        && !types::has_erased_supertypes(classes, class, ty)?
    {
        let vars = types::bindings(classes, class, ty)?;
        for (index, interface) in sites.wildcard_interfaces.iter().rev() {
            let interface =
                crate::syntax::map_variables(interface, &|name, _| vars.get(name).cloned());
            parents.insert((*index).min(parents.len()), interface);
        }
    }
    Ok(parents)
}

// A header publishes its superclass before its interfaces. A recursive completion
// can only inherit member types through bases published at the point of lookup.
fn check_cyclic_selections<'a>(
    root: &'a Class,
    classes: &'a Classes<'_>,
    locations: &HashMap<&str, (usize, usize)>,
    raw: bool,
    seen: &mut HashSet<&'a str>,
    cycles: &mut Vec<(&str, usize, usize, String)>,
    report: &mut impl FnMut(usize, usize, String),
) -> Result<()> {
    enum Step<'a> {
        Enter(&'a str),
        Base(&'a Class, &'a str, &'a SupertypeSite, usize),
        Cycle(&'a str),
        Select(&'a Class, &'a [(String, usize)], &'a str, usize),
        PublishParent(&'a str),
        Finish(&'a str),
    }
    let mut steps = vec![Step::Enter(&root.name)];
    let mut active = HashMap::default();
    let mut erroneous = HashSet::default();
    'steps: while let Some(step) = steps.pop() {
        match step {
            Step::Enter(name) => {
                let Some(class) = classes.source_class(name) else {
                    continue;
                };
                let Some(sites) = &class.hierarchy_sites else {
                    continue;
                };
                if !seen.insert(name) {
                    continue;
                }
                active.insert(name, false);
                let file = locations[name].0;
                steps.push(Step::Finish(name));
                steps.push(Step::Cycle(name));
                for (base, site) in class.interfaces.iter().zip(&sites.interfaces).rev() {
                    steps.push(Step::Base(class, base, site, file));
                }
                steps.push(Step::PublishParent(name));
                if let Some((base, site)) = class.parent.as_ref().zip(sites.parent.as_ref()) {
                    steps.push(Step::Base(class, base, site, file));
                }
            }
            Step::Base(class, base, site, file) => {
                steps.push(Step::Enter(base));
                let mut member = base;
                for (i, (owner, _)) in site.qualifiers.iter().enumerate().rev() {
                    steps.push(Step::Select(class, &site.qualifiers[..=i], member, file));
                    if owner == &class.name {
                        // Looking up the class's own member forces its header immediately.
                        steps.push(Step::Cycle(owner));
                    }
                    steps.push(Step::Enter(owner));
                    member = owner;
                }
            }
            Step::Select(class, qualifiers, binary, file) => {
                let Some((owner, offset)) = qualifiers.last() else {
                    continue;
                };
                let Some(member) = classes.find(binary)? else {
                    continue;
                };
                let Some((declaring, simple)) = member
                    .enclosing
                    .as_deref()
                    .zip(member.member_name.as_deref())
                else {
                    continue;
                };
                if owner != declaring && !visible_header_base(classes, owner, declaring, &active)? {
                    report(
                        file,
                        *offset,
                        crate::syntax::missing::member_type_message(classes, owner, simple, raw)?,
                    );
                } else if owner == declaring
                    && member.flags & PRIVATE != 0
                    && !classes.type_accessible(member, class)?
                {
                    // Attribute only the first inaccessible member of an independent
                    // qualifier. A cyclic or unpublished base can invalidate the
                    // selection before the member itself is resolved.
                    for (name, _) in qualifiers {
                        let Some(qualifier) = classes.find(name)? else {
                            continue 'steps;
                        };
                        if depends_on(qualifier, name, classes, &HashSet::default())?
                            || visible_header_base(classes, &class.name, name, &active)?
                            || visible_header_base(classes, name, &class.name, &active)?
                            || !classes.type_accessible(qualifier, class)?
                        {
                            continue 'steps;
                        }
                    }
                    let owner = classes.qualified_name(owner);
                    let name = classes.qualified_name(binary);
                    let (name, owner) = if raw {
                        (name.as_str(), owner.as_str())
                    } else {
                        (simple, crate::diagnostics::names::simple(&owner))
                    };
                    report(
                        file,
                        *offset,
                        crate::diagnostics::member_access_message(name, owner, member.flags, raw),
                    );
                }
            }
            Step::PublishParent(name) => {
                active.insert(name, true);
            }
            Step::Finish(name) => {
                active.remove(name);
            }
            Step::Cycle(name) => {
                if let Some(index) = cycles.iter().position(|c| c.0 == name) {
                    let (_, file, offset, message) = cycles.remove(index);
                    if erroneous.is_empty()
                        || depends_on(classes.get(name)?, name, classes, &erroneous)?
                    {
                        report(file, offset, message);
                        erroneous.insert(name);
                    }
                }
            }
        }
    }
    Ok(())
}

fn visible_header_base(
    classes: &Classes<'_>,
    owner: &str,
    declaring: &str,
    active: &HashMap<&str, bool>,
) -> Result<bool> {
    let mut pending = vec![owner];
    let mut visited = HashSet::default();
    while let Some(name) = pending.pop() {
        if name == declaring {
            return Ok(true);
        }
        if !visited.insert(name) {
            continue;
        }
        let Some(class) = classes.find(name)? else {
            continue;
        };
        let completion = active.get(name);
        if completion != Some(&false) {
            pending.extend(class.parent.as_deref());
        }
        if completion.is_none() {
            pending.extend(class.interfaces.iter().map(String::as_str));
        }
    }
    Ok(false)
}

fn cycle_anchor<'a>(class: &'a Class, classes: &'a Classes<'_>) -> Result<&'a Class> {
    let Some(sites) = &class.hierarchy_sites else {
        return Ok(class);
    };
    for (base, site) in class
        .parent
        .iter()
        .zip(&sites.parent)
        .chain(class.interfaces.iter().zip(&sites.interfaces))
    {
        let Some(member) = classes.find(base)? else {
            continue;
        };
        let Some(owner) = member.enclosing.as_deref() else {
            continue;
        };
        if !(site.qualifiers.last().is_some_and(|(q, _)| q == owner)
            || site.qualifiers.is_empty()
                && member
                    .member_name
                    .as_ref()
                    .is_some_and(|simple| class.imports.named_type_import(simple, base)))
        {
            continue;
        }
        if let Some(owner) = classes.source_class(owner)
            && depends_on(owner, &class.name, classes, &HashSet::default())?
        {
            return Ok(owner);
        }
        break;
    }
    Ok(class)
}

fn depends_on<'a>(
    start: &'a Class,
    target: &str,
    classes: &'a Classes<'_>,
    erroneous: &HashSet<&str>,
) -> Result<bool> {
    let mut pending = vec![start];
    let mut visited = HashSet::default();
    while let Some(current) = pending.pop() {
        if erroneous.contains(current.name.as_str()) || !visited.insert(current.name.as_str()) {
            continue;
        }
        for dependency in inheritance_dependencies(current) {
            if dependency == target {
                return Ok(true);
            }
            if let Some(base) = classes.find(dependency)? {
                pending.push(base);
            }
        }
    }
    Ok(false)
}

fn inheritance_dependencies(class: &Class) -> impl Iterator<Item = &String> {
    let qualifiers = class.hierarchy_sites.iter().flat_map(|sites| {
        sites
            .parent
            .iter()
            .chain(&sites.interfaces)
            .flat_map(|s| s.qualifiers.iter().map(|(name, _)| name))
    });
    let owner = class
        .enclosing
        .iter()
        .filter(|_| class.member_name.is_some());
    let parent = class.parent.iter().filter(|p| {
        !(class.name == "java/lang/Object"
            && *p == &class.name
            && class
                .hierarchy_sites
                .as_ref()
                .is_some_and(|s| s.parent.is_none()))
    });
    owner
        .chain(parent)
        .chain(&class.interfaces)
        .chain(qualifiers)
}

pub(super) fn check_supertype_kinds(
    root: &Class,
    sites: &HierarchySites,
    classes: &Classes<'_>,
    raw: bool,
    mut report: impl FnMut(usize, String),
) -> Result<()> {
    for (name, site, interface) in root
        .parent
        .iter()
        .zip(&sites.parent)
        .map(|(n, s)| (n, s, false))
        .chain(
            root.interfaces
                .iter()
                .zip(&sites.interfaces)
                .map(|(n, s)| (n, s, true)),
        )
    {
        let Some(base) = classes.find(name)? else {
            continue;
        };
        if let Some(error) =
            crate::diagnostics::bounds::SupertypeKind::check(name, base.flags, interface)
        {
            report(site.offset, error.message(classes, raw));
        }
        if !interface {
            if base.name == "java/lang/Record" {
                report(sites.declaration, record_superclass(classes, raw));
            }
        }
    }
    for &offset in &sites.repeated_interfaces {
        report(offset, diag!(raw, "compiler.err.repeated.interface"));
    }
    Ok(())
}

fn record_superclass(classes: &Classes<'_>, raw: bool) -> String {
    diag!(raw, "compiler.err.invalid.supertype.record", classes.qualified_name("java/lang/Record"))
}

/// An enum as the superclass of `class`, which javac's Attr reports, after `TypeEnter` checked all
/// supertypes: the offset and the key.
pub(super) fn enum_superclass(
    class: &Class,
    classes: &Classes<'_>,
) -> Result<Option<(usize, &'static str)>> {
    let Some((sites, name)) = class.hierarchy_sites.as_ref().zip(class.parent.as_ref()) else {
        return Ok(None);
    };
    Ok((class.flags & ENUM == 0 && sites.parent.is_some() && classes.find(name)?.is_some_and(|base| base.flags & ENUM != 0))
        .then_some((sites.declaration, "compiler.err.enum.types.not.extensible")))
}

/// A generic subclass of `Throwable`, which javac's Attr reports after it checked that `class`
/// implements all abstract methods.
pub(super) fn generic_throwable(
    class: &Class,
    classes: &Classes<'_>,
) -> Result<Option<(usize, &'static str)>> {
    let sites = class.hierarchy_sites.as_ref().filter(|sites| sites.parameterized);
    let Some((site, name)) = sites.and_then(|s| s.parent.as_ref()).zip(class.parent.as_ref()) else {
        return Ok(None);
    };
    Ok((classes.find(name)?.is_some() && classes.is_subtype(name, "java/lang/Throwable")?)
        .then_some((site.application.unwrap_or(site.offset), "compiler.err.generic.throwable")))
}

pub(super) fn inheritable_method(method: &Method, declaring: &Class) -> bool {
    method.flags & PRIVATE == 0 && !(declaring.flags & INTERFACE != 0 && method.flags & STATIC != 0)
}

pub(super) fn method_in_scope(
    method: &Method,
    declaring: &Class,
    receiver: &Class,
    supers: &[&Class],
) -> bool {
    visible_method(method, declaring, receiver, || {
        inherits_package_member(receiver, declaring, supers)
    })
}

pub(super) fn visible_method(
    method: &Method,
    declaring: &Class,
    receiver: &Class,
    package_visible: impl FnOnce() -> bool,
) -> bool {
    declaring.name == receiver.name
        || (inheritable_method(method, declaring)
            && !(receiver.flags & INTERFACE != 0 && method.flags & PROTECTED != 0)
            && (method.flags & (PUBLIC | PROTECTED) != 0 || package_visible()))
}

fn inherits_package_member(receiver: &Class, declaring: &Class, supers: &[&Class]) -> bool {
    let pkg = package(&receiver.name);
    package(&declaring.name) == pkg
        && supers
            .iter()
            .take_while(|s| s.name != declaring.name)
            .all(|s| package(&s.name) == pkg)
}

fn missing_super_site(class: &Class, name: &str, classes: &Classes<'_>) -> Result<usize> {
    let sites = class.hierarchy_sites.as_ref().unwrap();
    for (base, site) in class
        .parent
        .iter()
        .zip(&sites.parent)
        .chain(class.interfaces.iter().zip(&sites.interfaces))
    {
        if let Some(base) = classes.find(base)?
            && depends_on(base, name, classes, &HashSet::default())?
        {
            return Ok(site.offset);
        }
    }
    Ok(sites.declaration)
}

pub(super) fn method_interfaces<'a>(
    class: &'a Class,
    supers: &[&'a Class],
    classes: &'a Classes<'_>,
) -> crate::classpath::HierarchyResult<Vec<&'a Class>> {
    let (mut interfaces, default_only) = types::interface_closure(class, supers, classes)?;
    // javac merges the closures in `TypeSymbol.precedes` order: higher rank first, then by name.
    let split = default_only.unwrap_or(interfaces.len());
    let mut ranks = HashMap::default();
    let mut key = |c: &&'a Class| {
        (
            std::cmp::Reverse(types::hierarchy_rank(classes, &c.name, &mut ranks)),
            classes.qualified_name(&c.name),
        )
    };
    interfaces[..split].sort_by_cached_key(&mut key);
    interfaces[split..].sort_by_cached_key(&mut key);
    // After the first concrete class, javac searches only interfaces declaring default methods.
    if let Some(start) = default_only {
        interfaces
            .extract_if(start.., |i| {
                !i.methods
                    .iter()
                    .any(|m| m.flags & (ABSTRACT | PRIVATE | STATIC) == 0)
            })
            .for_each(drop);
    }
    Ok(interfaces)
}

pub(crate) fn resolve_enum_modifiers(units: &[Class], classes: &Classes<'_>) -> Result<()> {
    for class in units {
        if !class.is_enum_declaration()
            || class.flags & ABSTRACT != 0
            || class.interfaces.is_empty()
            || !matches!(class.sealing, Sealing::Sealed(_))
        {
            continue;
        }
        let supers = classes.superclasses(&class.name)?;
        let interfaces = types::interfaces(class, &supers, classes)?;
        let inherited: Vec<_> = supers.iter().chain(&interfaces).copied().collect();
        let mut pool = Pool::default();
        let mut bridges = Bridges::default();
        for method in &class.methods {
            overrides(
                class,
                method,
                &inherited,
                classes,
                &mut pool,
                &mut bridges,
                &[],
            )?;
        }
        let outcome = check_implementations(
            class,
            &supers,
            &interfaces,
            &mut bridges,
            classes,
            &mut pool,
            false,
        )?;
        let flags = match outcome {
            Implementations::Complete(flags) => flags,
            Implementations::Invalid(message) | Implementations::Missing(message) => {
                return Err(message);
            }
        };
        if let Some(sites) = &class.hierarchy_sites {
            sites.implicit_enum_abstract.set(flags & ABSTRACT != 0);
        }
    }
    Ok(())
}

pub(super) enum Implementations {
    Complete(u16),
    Invalid(String),
    /// javac's `checkAllDefined`.
    Missing(String),
}

#[derive(Default)]
pub(super) struct Bridges<'a> {
    pub(super) generated: HashSet<(String, String)>,
    implemented_without_bridge: Vec<&'a Method>,
}

pub(super) fn check_implementations<'a>(
    class: &'a Class,
    supers: &[&'a Class],
    interfaces: &[&'a Class],
    bridges: &mut Bridges<'_>,
    classes: &Classes<'_>,
    pool: &mut Pool,
    raw: bool,
) -> Result<Implementations> {
    let mut flags = class.flags;
    if class.flags & INTERFACE != 0 {
        return Ok(Implementations::Complete(flags));
    }
    if flags & ABSTRACT == 0
        && let Some(own) = class
            .methods
            .iter()
            .rfind(|m| m.flags & (ABSTRACT | PRIVATE) == ABSTRACT)
    {
        return Ok(Implementations::Missing(
            clashes::first_unimplemented_abstract(classes, class, raw)
                .unwrap_or_else(|| clashes::missing_method(classes, class, class, own, raw)),
        ));
    }
    // javac's `firstUnimplementedAbstract` does not search above a concrete superclass.
    let concrete = supers
        .iter()
        .position(|c| c.flags & (ABSTRACT | INTERFACE | ENUM) == 0);
    let searched = |owner: &Class| -> Result<bool> {
        let Some(cut) = concrete else {
            return Ok(true);
        };
        if supers[..cut].iter().any(|c| c.name == owner.name) {
            return Ok(true);
        }
        if owner.flags & INTERFACE == 0 {
            return Ok(false);
        }
        let reachable = types::interfaces(class, &supers[..cut], classes)?;
        Ok(reachable.iter().any(|c| c.name == owner.name))
    };
    let object = classes.find("java/lang/Object")?;
    let receiver = types::instance_type(classes, class)?;
    let pending = pending_superclasses(class, supers);
    let unimplemented = std::cell::OnceCell::new();
    // An enum can leave inherited abstract methods to the constant bodies.
    let constant_bodies = class.is_enum_declaration()
        && matches!(&class.sealing, Sealing::Sealed(children)
            if children.len() == class.fields.iter().filter(|f| f.flags & ENUM != 0).count());
    let first_unimplemented = || {
        unimplemented
            .get_or_init(|| clashes::first_unimplemented_abstract(classes, class, raw))
            .clone()
    };
    let emitting = pool.emitting;
    for owner in supers.iter().chain(interfaces) {
        for required in owner
            .methods
            .iter()
            .rev()
            .filter(|m| {
                m.flags & (ABSTRACT | PRIVATE) == ABSTRACT
                    || emitting && owner.flags & INTERFACE != 0
                        && m.flags & (PRIVATE | STATIC | 0x0040) == 0
                        && !m.name.starts_with('<')
            })
        {
            // A concrete superclass method wins over a default even when the
            // descriptors differ after erasure (e.g. Nodes.ConcNode.OfPrimitive).
            let default = required.flags & ABSTRACT == 0;
            if !default && flags & ABSTRACT == 0
                && !constant_bodies
                && required.generic()
                && matches!(required.ret, Type::Variable(..))
                && let Some(message) = first_unimplemented()
            {
                return Ok(Implementations::Missing(message));
            }
            let signature = required.descriptor();
            if bridges
                .generated
                .contains(&(required.name.clone(), signature.clone()))
                || bridges
                    .implemented_without_bridge
                    .iter()
                    .any(|&m| std::ptr::eq(m, required))
            {
                continue;
            }
            let declared = std::iter::once(class)
                .chain(supers.iter().copied())
                .chain(object)
                // Only a method in the same package can override a package-private method.
                .filter(|c| {
                    required.flags & (PUBLIC | PROTECTED) != 0
                        || package(&c.name) == package(&owner.name)
                })
                .find_map(|c| {
                    c.methods
                        .iter()
                        .find(|m| m.name == required.name && m.descriptor() == signature)
                        .map(|m| (c, m))
                });
            let implemented = match declared {
                // Like javac's `firstUnimplementedAbstract`, check an abstract override in a
                // subclass as a separate requirement.
                Some((declaring, m))
                    if m.flags & ABSTRACT != 0
                        && owner.flags & INTERFACE == 0
                        && declaring.name != owner.name =>
                {
                    true
                }
                Some((declaring, m))
                    if declaring.name == class.name
                        && m.flags & (PUBLIC | STATIC | ABSTRACT) == 0
                        && required.flags & PUBLIC != 0 =>
                {
                    true
                }
                Some((declaring, m)) => {
                    m.flags & (STATIC | PRIVATE | ABSTRACT) == 0
                        && (required.flags & PUBLIC == 0 || m.flags & PUBLIC != 0)
                        && (m.flags & 0x0040 != 0
                            || m.binary_signature.is_none() && required.binary_signature.is_none()
                            || clashes::adapted_return(
                                classes, &receiver, declaring, m, owner, required,
                            ))
                }
                None if default => false,
                None => {
                    inherited_default(owner, required, interfaces, classes)?
                        && interface_candidate(class, owner, required, pending, classes)?
                }
            };
            if implemented {
                continue;
            }
            let before_declaration = supers
                .iter()
                .copied()
                .take_while(|p| declared.is_none_or(|(declaring, _)| declaring.name != p.name));
            if declared.is_none_or(|(c, m)| c.name != class.name && m.flags & ABSTRACT != 0)
                && inherited_bridge(pending, owner, required, before_declaration, classes)?
            {
                continue;
            }
            // A concrete covariant override below an abstract superclass declaration
            // implements the interface method through that override's bridge.
            let bridged = declared.is_some_and(|(c, method)| {
                !std::ptr::eq(method, required)
                    && c.name != class.name
                    && method.flags & ABSTRACT != 0
            });
            if (bridged || declared.is_none_or(|(_, method)| std::ptr::eq(method, required)))
                && visible_method(required, owner, class, || {
                    package(&class.name) == package(&owner.name)
                })
                && let Some((declaring, target)) =
                    inherited_implementation(class, &receiver, owner, required, supers, classes)?
            {
                if target.flags & ABSTRACT == 0
                    && let Some(problem) = clashes::inherited_override_problem(
                        classes,
                        &receiver,
                        class.hierarchy_sites.as_ref().map(|s| s.declaration),
                        (declaring, target),
                        (owner, required),
                        raw,
                    )
                {
                    return Ok(Implementations::Invalid(problem));
                }
                let parent = supers[0];
                let inherited = required.flags & (PUBLIC | PROTECTED) != 0
                    || inherits_package_member(class, owner, supers);
                if inherited
                    && !bridged
                    && (pending_bridge(pending, declaring, target, required)
                        // An enclosing superclass can introduce the interface
                        // while inheriting the implementation from outside.
                        || !pending.is_empty() && owner.flags & INTERFACE != 0
                            && target.descriptor() != signature
                            && pending.len() < supers.len()
                            && !classes.is_subtype(&supers[pending.len()].name, &owner.name)?
                        || !classes.is_subtype(&parent.name, &owner.name)?
                        || !clashes::adapted_return(
                            classes,
                            &types::instance_type(classes, parent)?,
                            declaring,
                            target,
                            owner,
                            required,
                        ))
                    && !has_sibling_bridge(
                        class, (declaring, target), owner, required, supers, interfaces, classes,
                    )?
                {
                    bridge(class, declaring, target, required, classes, pool)?;
                }
                bridges.generated.insert((required.name.clone(), signature));
                continue;
            }
            if default {
                continue;
            }
            if required.flags & (PUBLIC | PROTECTED) == 0
                && declared.is_some_and(|(_, m)| std::ptr::eq(m, required))
                && supers.iter().take_while(|c| c.name != owner.name).any(|c| {
                    package(&c.name) == package(&owner.name)
                        && c.methods.iter().any(|m| {
                            m.name == required.name
                                && m.flags & (PRIVATE | STATIC | ABSTRACT) == ABSTRACT
                                && types::instance_type(classes, c).is_ok_and(|site| {
                                    clashes::adapted_return(classes, &site, c, m, owner, required)
                                })
                        })
                })
            {
                continue;
            }
            if constant_bodies {
                flags |= ABSTRACT;
            } else if flags & ABSTRACT == 0 && searched(owner)? {
                // javac's error types match any parameter type.
                let mut erroneous = false;
                for m in &class.methods {
                    erroneous |= m.name == required.name
                        && m.params.len() == required.params.len()
                        && erroneous_signature(classes, m)?;
                }
                // javac's `implementation` also takes a static or weaker member; the override
                // checks report it.
                let overrides = |c: &Class, m: &Method| {
                    (m.flags & PRIVATE == 0 || c.name == class.name)
                        && (m.flags & 0x0040 != 0
                            || m.binary_signature.is_none()
                                && required.binary_signature.is_none()
                                && m.descriptor() == signature
                            || clashes::adapted_return(classes, &receiver, c, m, owner, required))
                };
                // javac's `implementation` takes the first class with an overriding member, which
                // may be the abstract method itself.
                let implementation = std::iter::once(class)
                    .chain(supers.iter().copied())
                    .filter(|c| {
                        required.flags & (PUBLIC | PROTECTED) != 0
                            || package(&c.name) == package(&owner.name)
                    })
                    .find_map(|c| {
                        // `MethodSymbol.overrides`: a direct override is checked as a member of
                        // its own class, and only a concrete method is inherited as an override.
                        let own = classes
                            .is_subtype(&c.name, &owner.name)
                            .unwrap_or(false)
                            .then(|| types::instance_type(classes, c).ok())
                            .flatten();
                        let mut found = c.methods.iter().filter(|m| {
                            std::ptr::eq(*m, required)
                                || m.name == required.name
                                    && m.params.len() == required.params.len()
                                    && m.flags & STATIC == 0
                                    && m.flags & (0x0040 | 0x1000) == 0
                                    && (m.flags & PRIVATE == 0 || c.name == class.name)
                                    && (own.as_ref().is_some_and(|own| {
                                        m.binary_signature.is_none()
                                            && required.binary_signature.is_none()
                                            && m.descriptor() == signature
                                            || clashes::adapted_return(
                                                classes, own, c, m, owner, required,
                                            )
                                    }) || m.flags & ABSTRACT == 0 && overrides(c, m))
                        });
                        let first = found.next()?;
                        Some(if first.flags & ABSTRACT == 0 {
                            first
                        } else {
                            found.find(|m| m.flags & ABSTRACT == 0).unwrap_or(first)
                        })
                    });
                if erroneous
                    || interface_candidate(class, owner, required, pending, classes)?
                    || declared.is_some_and(|(c, m)| m.flags & ABSTRACT == 0 && overrides(c, m))
                    || implementation.is_some_and(|m| !std::ptr::eq(m, required))
                {
                    continue;
                }
                // javac's `firstUnimplementedAbstract` decides; an invalid override in this
                // class can leave the requirement without a bridge.
                match first_unimplemented() {
                    Some(message) => return Ok(Implementations::Missing(message)),
                    None => continue,
                }
            }
        }
    }
    if emitting {
        // Translate nearest overrides first. A more distant enclosing
        // superclass may still owe a bridge for an inherited descriptor.
        for (index, &parent) in pending.iter().enumerate() {
            enclosing_override_bridges(
                class, parent, &supers[index + 1..], &mut bridges.generated, classes, pool,
            )?;
        }
    }
    if class.flags & PUBLIC != 0 && pool.emitting {
        visibility_bridges(class, supers, &mut bridges.generated, classes, pool)?;
    }
    Ok(Implementations::Complete(flags))
}

// A concrete method in an ancestor can satisfy the descriptor check above
// while the enclosing superclass still owes a bridge for its own override.
fn enclosing_override_bridges(
    class: &Class,
    parent: &Class,
    ancestors: &[&Class],
    generated: &mut HashSet<(String, String)>,
    classes: &Classes<'_>,
    pool: &mut Pool,
) -> Result<()> {
    let receiver = types::instance_type(classes, parent)?;
    // superclasses() omits Object, whose protected clone() can also
    // require a covariant bridge in a nested subclass.
    for owner in ancestors.iter().copied().chain(classes.find("java/lang/Object")?) {
        for prior in owner.methods.iter().filter(|m| {
            m.flags & (PRIVATE | STATIC | ABSTRACT | FINAL | 0x0040) == 0
                && !m.name.starts_with('<')
        }) {
            if prior.flags & (PUBLIC | PROTECTED) == 0
                && !inherits_package_member(parent, owner, ancestors)
            {
                continue;
            }
            let key = (prior.name.clone(), prior.descriptor());
            if !generated.contains(&key)
                && !class.methods.iter().any(|m| m.name == prior.name && m.descriptor() == key.1)
                && let Some(target) = parent.methods.iter().find(|m| {
                    m.name == prior.name
                        && m.flags & (PRIVATE | STATIC | 0x0040) == 0
                        && m.params.len() == prior.params.len()
                        && m.descriptor() != key.1
                        && clashes::adapted_return(classes, &receiver, parent, m, owner, prior)
                })
            {
                bridge(class, parent, target, prior, classes, pool)?;
                generated.insert(key);
            }
        }
    }
    Ok(())
}

fn visibility_bridges(
    class: &Class,
    supers: &[&Class],
    bridges: &mut HashSet<(String, String)>,
    classes: &Classes<'_>,
    pool: &mut Pool,
) -> Result<()> {
    for (index, &owner) in supers.iter().enumerate() {
        if owner.flags & PUBLIC != 0 {
            // Source superclasses provide their own bridges after their nested classes are lowered.
            if owner.hierarchy_sites.is_some() && !class.lexically_within(owner) {
                break;
            }
            continue;
        }
        for method in owner.methods.iter().rev().filter(|m| {
            m.flags & (PUBLIC | FINAL | STATIC | ABSTRACT | 0x1000) == PUBLIC
                && !m.name.starts_with('<')
        }) {
            let key = (method.name.clone(), method.descriptor());
            if bridges.contains(&key) {
                continue;
            }
            let overridden = std::iter::once(class)
                .chain(supers[..index].iter().copied())
                .any(|nearer| {
                    nearer.methods.iter().any(|m| {
                        m.name == method.name
                            && m.params.len() == method.params.len()
                            && m.flags & (STATIC | PRIVATE) == 0
                            && (m.descriptor() == key.1
                                || clashes::adapted_return(
                                    classes,
                                    &nearer.declaration_type(),
                                    nearer,
                                    m,
                                    owner,
                                    method,
                                ))
                    })
                });
            if !overridden {
                bridge(class, owner, method, method, classes, pool)?;
                bridges.insert(key);
            }
        }
    }
    Ok(())
}

fn inherited_default(
    owner: &Class,
    required: &Method,
    interfaces: &[&Class],
    classes: &Classes<'_>,
) -> Result<bool> {
    let mut declarations: Vec<(&Class, bool)> = Vec::new();
    for &interface in interfaces {
        if !classes.is_subtype(&interface.name, &owner.name)? {
            continue;
        }
        let receiver = interface.declaration_type();
        if let Some(method) = interface.methods.iter().find(|m| {
            m.name == required.name
                && m.flags & (STATIC | PRIVATE | 0x0040) == 0
                && m.params.len() == required.params.len()
                && (std::ptr::eq(*m, required)
                    || clashes::adapted_return(classes, &receiver, interface, m, owner, required))
        }) {
            declarations.push((interface, method.flags & ABSTRACT == 0));
        }
    }
    let mut count = 0;
    'declaration: for (interface, concrete) in &declarations {
        for (other, _) in &declarations {
            if other.name != interface.name && classes.is_subtype(&other.name, &interface.name)? {
                continue 'declaration;
            }
        }
        if !concrete {
            return Ok(false);
        }
        count += 1;
    }
    Ok(count == 1)
}
/// javac's `interfaceCandidates(site, required).head` overriding `required`.
fn interface_candidate(
    class: &Class,
    owner: &Class,
    required: &Method,
    pending: &[&Class],
    classes: &Classes<'_>,
) -> Result<bool> {
    // `isOverridableIn`: a package-private method only in its package.
    if required.flags & (PUBLIC | PROTECTED) == 0 && package(&class.name) != package(&owner.name) {
        return Ok(false);
    }
    // `membersClosure` visits the members, the superclass, then the interfaces from the last.
    fn visit<'c>(
        class: &'c Class,
        classes: &'c Classes<'_>,
        path: &mut Vec<String>,
        out: &mut Vec<&'c Class>,
    ) -> Result<()> {
        if path.contains(&class.name) {
            return Ok(());
        }
        path.push(class.name.clone());
        out.push(class);
        for name in class.parent.iter().chain(class.interfaces.iter().rev()) {
            if let Some(base) = classes.find(name)? {
                visit(base, classes, path, out)?;
            }
        }
        path.pop();
        Ok(())
    }
    let mut order = vec![];
    visit(class, classes, &mut vec![], &mut order)?;
    let receiver = types::instance_type(classes, class)?;
    let params = |c: &Class, m: &Method| -> Result<Vec<String>> {
        let types = match generics::method_types(classes, c, Some(&receiver), m)? {
            Some((params, _)) => params,
            None => m.params.iter().map(|(_, t)| t.clone()).collect(),
        };
        Ok(types.iter().map(Type::descriptor).collect())
    };
    let wanted = params(owner, required)?;
    let mut candidates: Vec<(&Class, &Method)> = vec![];
    for c in order {
        for m in &c.methods {
            if m.name == required.name
                && m.flags & (STATIC | PRIVATE | 0x0040 | 0x1000) == 0
                && m.params.len() == required.params.len()
                && !candidates.iter().any(|(_, k)| std::ptr::eq(*k, m))
                && params(c, m)? == wanted
            {
                candidates.push((c, m));
            }
        }
    }
    if let Some(&(c, m)) = candidates.iter().find(|(c, _)| c.flags & INTERFACE == 0) {
        return Ok(m.flags & ABSTRACT == 0
            && !pending_bridge(pending, c, m, required)
            && clashes::adapted_return(classes, &receiver, c, m, owner, required));
    }
    candidates.reverse();
    for &(c, m) in &candidates {
        let minimal = !candidates.iter().any(|(other, _)| {
            other.name != c.name && classes.is_subtype(&other.name, &c.name).unwrap_or(false)
        });
        if !minimal {
            continue;
        }
        // A default must override the abstract method in its own
        // interface. Matching only after specialization at the concrete
        // class does not supply an implementation.
        return Ok(!std::ptr::eq(m, required)
            && classes.is_subtype(&c.name, &owner.name)?
            && clashes::adapted_return(
                classes, &types::instance_type(classes, c)?, c, m, owner, required,
            ));
    }
    Ok(false)
}

fn inherited_implementation<'a>(
    class: &Class,
    receiver: &Type,
    owner: &Class,
    required: &Method,
    supers: &[&'a Class],
    classes: &Classes<'_>,
) -> Result<Option<(&'a Class, &'a Method)>> {
    let mut same_package = true;
    for &parent in supers {
        same_package &= package(&class.name) == package(&parent.name);
        // After specialization a concrete overload can satisfy the requirement in the same class.
        let mut abstract_here = false;
        for candidate in &parent.methods {
            if candidate.name != required.name
                || candidate.params.len() != required.params.len()
                || candidate.flags & (PRIVATE | 0x0040) != 0
                || !same_package && candidate.flags & (PUBLIC | PROTECTED) == 0
                || !clashes::adapted_return(classes, receiver, parent, candidate, owner, required)
            {
                continue;
            }
            // A nested abstract subclass also gets the bridge its enclosing
            // superclass will generate for an abstract override.
            if candidate.flags & ABSTRACT == 0
                || class.flags & ABSTRACT != 0
                    && pending_bridge(pending_superclasses(class, supers), parent, candidate, required)
                    && classes.is_subtype(&parent.name, &owner.name)?
                    && clashes::adapted_return(
                        classes,
                        &types::instance_type(classes, parent)?,
                        parent,
                        candidate,
                        owner,
                        required,
                    )
            {
                return Ok(Some((parent, candidate)));
            }
            abstract_here = true;
        }
        if abstract_here || parent.name == owner.name {
            break;
        }
    }
    Ok(None)
}

// javac translates nested classes before adding the bridges of their
// enclosing classes. A superclass outside this chain already supplies
// its inherited bridges, even if a more distant ancestor is enclosing.
fn pending_superclasses<'a, 'b>(class: &Class, supers: &'a [&'b Class]) -> &'a [&'b Class] {
    let n = supers.iter().take_while(|p| {
        p.hierarchy_sites.is_some() && class.lexically_within(p)
    }).count();
    &supers[..n]
}

fn pending_bridge(pending: &[&Class], declaring: &Class, target: &Method, required: &Method) -> bool {
    pending.iter().any(|p| p.name == declaring.name)
        && target.descriptor() != required.descriptor()
}

// A source superclass has no synthetic methods in its declaration yet.
// It can bridge its own or an inherited implementation via another
// interface. Enclosing superclasses may still be awaiting translation.
fn has_sibling_bridge(
    class: &Class,
    implementation: (&Class, &Method),
    owner: &Class,
    required: &Method,
    supers: &[&Class],
    interfaces: &[&Class],
    classes: &Classes<'_>,
) -> Result<bool> {
    let (declaring, target) = implementation;
    if declaring.hierarchy_sites.is_none()
        || owner.flags & INTERFACE == 0
        || target.flags & PUBLIC == 0
        || pending_bridge(pending_superclasses(class, supers), declaring, target, required)
    {
        return Ok(false);
    }
    // A binary intermediate may predate the implementation. In that
    // case rely only on bridges supplied by the declaring class itself.
    let mut intermediate = supers.iter().copied().take_while(|p| p.name != declaring.name);
    let parent = if intermediate.clone().all(|p| p.hierarchy_sites.is_some()) {
        intermediate.find(|p| !class.lexically_within(p)).unwrap_or(declaring)
    } else {
        declaring
    };
    let descriptor = required.descriptor();
    for &interface in interfaces {
        if interface.name == owner.name {
            continue;
        }
        for method in &interface.methods {
            if method.flags & (PRIVATE | STATIC | 0x0040) == 0
                && method.name == required.name
                && method.descriptor() == descriptor
                && classes.is_subtype(&parent.name, &interface.name)?
                && clashes::adapted_return(
                    classes,
                    &types::instance_type(classes, parent)?,
                    declaring,
                    target,
                    interface,
                    method,
                )
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn inherited_bridge<'a>(
    pending: &[&Class],
    owner: &Class,
    required: &Method,
    supers: impl Iterator<Item = &'a Class>,
    classes: &Classes<'_>,
) -> Result<bool> {
    for parent in supers {
        if required.flags & (PUBLIC | PROTECTED) == 0
            && package(&parent.name) != package(&owner.name)
            || !classes.is_subtype(&parent.name, &owner.name)?
        {
            continue;
        }
        let receiver = parent.declaration_type();
        let (params, ret) = generics::method_types(classes, owner, Some(&receiver), required)?
            .unwrap_or_else(|| {
                (
                    required.params.iter().map(|(_, t)| t.clone()).collect(),
                    required.ret.clone(),
                )
            });
        for m in &parent.methods {
            if m.name == required.name
                && m.flags & (PRIVATE | STATIC | 0x0040) == 0
                && m.params.iter().map(|(_, t)| t).eq(&params)
            {
                return Ok(m.flags & ABSTRACT == 0
                    && !pending_bridge(pending, parent, m, required)
                    && (required.flags & PUBLIC == 0 || m.flags & PUBLIC != 0)
                    && types::return_substitutable(classes, &m.ret, &ret)?);
            }
        }
    }
    Ok(false)
}

pub(super) fn overrides<'a>(
    class: &Class,
    method: &Method,
    inherited: &[&'a Class],
    classes: &Classes<'_>,
    pool: &mut Pool,
    bridges: &mut Bridges<'a>,
    invalid_overrides: &[usize],
) -> Result<bool> {
    let invalid = !invalid_overrides.is_empty()
        && method.source_span.as_deref().map_or_else(
            || {
                class.components.is_some()
                    && class
                        .hierarchy_sites
                        .as_ref()
                        .is_some_and(|s| invalid_overrides.contains(&s.declaration))
            },
            |span| invalid_overrides.contains(&span.name),
        );
    if method.flags & STATIC != 0
        || method.flags & PRIVATE != 0 && !invalid
        || method.name.starts_with('<')
    {
        return Ok(false);
    }
    let mut found = false;
    let receiver = types::instance_type(classes, class)?;
    for owner in inherited {
        for prior in owner.methods.iter().filter(|m| {
            !(class.flags & INTERFACE != 0
                && owner.name == "java/lang/Object"
                && m.flags & PUBLIC == 0)
                && m.name == method.name
                && m.params.len() == method.params.len()
                && m.flags & (PRIVATE | STATIC | 0x0040) == 0
                // A generic method's signature is never the erasure of a non-generic one's.
                && (m.generic() || !method.generic())
        }) {
            if prior.flags & (PUBLIC | PROTECTED) == 0
                && owner.name.rsplit_once('/').map(|x| x.0)
                    != class.name.rsplit_once('/').map(|x| x.0)
            {
                continue;
            }
            let (params, ret) = generics::method_types(classes, owner, Some(&receiver), prior)?
                .unwrap_or_else(|| {
                    (
                        prior.params.iter().map(|(_, t)| t.clone()).collect(),
                        prior.ret.clone(),
                    )
                });
            let adapted =
                || clashes::adapted_return(classes, &receiver, class, method, owner, prior);
            if !params
                .iter()
                .zip(&method.params)
                .all(|(a, (_, b))| a.descriptor() == b.descriptor())
                && (prior.binary_signature.is_none() || !adapted())
            {
                continue;
            }
            // X extends CharSequence has the same descriptor as
            // CharSequence. A method taking X need not implement one
            // taking CharSequence, even if their return types agree.
            if !invalid
                && params.iter().zip(&method.params).any(|(a, (_, b))| {
                    a != b && (a.contains_variable(&|_| true) || b.contains_variable(&|_| true))
                })
                && let Some(a) = types::shared_signature(classes, class, method, &receiver)
                && let Some(b) = types::shared_signature(classes, owner, prior, &receiver)
                && !a.subsignature(&b)
            {
                continue;
            }
            let compatible = types::return_substitutable(classes, &method.ret, &ret)? || adapted();
            if invalid {
                // Erased parameters alone may match after a name clash. @Override
                // still requires a subsignature with a substitutable return type.
                found |= adapted();
                if compatible
                    && method.flags & (PRIVATE | ABSTRACT) == 0
                    && prior.flags & ABSTRACT != 0
                {
                    bridges.implemented_without_bridge.push(prior);
                }
                continue;
            }
            if prior.flags & FINAL != 0 {
                return Err(format!("overrides final method {}", prior.name));
            }
            if !compatible {
                return Err(format!(
                    "incompatible override return type for {}",
                    method.name
                ));
            }
            found = true;
            if prior.flags & (PUBLIC | PROTECTED) == 0
                && !inherits_package_member(class, owner, inherited)
            {
                if prior.flags & ABSTRACT != 0 {
                    bridges.implemented_without_bridge.push(prior);
                }
                continue;
            }
            let descriptor = prior.descriptor();
            if method.descriptor() != descriptor
                && bridges.generated.insert((prior.name.clone(), descriptor))
            {
                if let Some(clashing) = class
                    .methods
                    .iter()
                    .find(|m| m.name == prior.name && m.descriptor() == prior.descriptor())
                {
                    // The name clash or a duplicate method is already reported.
                    if clashing
                        .source_span
                        .as_deref()
                        .is_some_and(|span| invalid_overrides.contains(&span.name))
                        || classes.duplicate_method(class, clashing).is_some()
                        || classes.duplicate_method(class, method).is_some()
                    {
                        continue;
                    }
                    return Err(format!("bridge method clashes with {}", prior.name));
                }
                bridge(class, class, method, prior, classes, pool)?;
            }
        }
    }
    Ok(found)
}

/// Supertypes in the order javac's `TransTypes.addBridges` visits them: each superclass followed by
/// its interfaces, depth first, then the class's own interfaces.
pub(super) fn bridge_search_order<'a>(class: &Class, classes: &'a Classes<'_>) -> Vec<&'a Class> {
    fn visit<'a>(class: &'a Class, classes: &'a Classes<'_>, out: &mut types::ClassOrder<'a>) {
        if out.contains(&class.name) {
            return;
        }
        out.push(class);
        for name in &class.interfaces {
            if let Ok(Some(interface)) = classes.find(name) {
                visit(interface, classes, out);
            }
        }
    }
    let mut out = types::ClassOrder::default();
    let mut parent = class.parent.as_deref();
    while let Some(name) = parent
        && !out.contains(name)
        && let Ok(Some(superclass)) = classes.find(name)
    {
        visit(superclass, classes, &mut out);
        parent = superclass.parent.as_deref();
    }
    for name in &class.interfaces {
        if let Ok(Some(interface)) = classes.find(name) {
            visit(interface, classes, &mut out);
        }
    }
    out.into_classes()
}

/// Where javac first meets the method a bridge implements: the supertype's position in
/// `bridge_search_order`, then the member's, latest declared first as javac's scopes list them.
pub(super) fn bridge_rank(owners: &[&Class], bridge: &Method) -> (usize, usize) {
    let descriptor = bridge.descriptor();
    owners
        .iter()
        .enumerate()
        .find_map(|(i, owner)| {
            let position = owner.methods.iter().rposition(|m| {
                m.name == bridge.name
                    && m.flags & (PRIVATE | STATIC | 0x1000) == 0
                    && m.descriptor() == descriptor
            })?;
            Some((i, owner.methods.len() - position))
        })
        .unwrap_or((usize::MAX, 0))
}

fn bridge(
    class: &Class,
    declaring: &Class,
    target: &Method,
    erased: &Method,
    classes: &Classes<'_>,
    pool: &mut Pool,
) -> Result<()> {
    let inherited = declaring.name != class.name;
    let mut code = Code::default();
    code.mark_line(
        class
            .source
            .as_ref()
            .and_then(|source| source.line(class.generated_start()?)),
    );
    code.op(0x2a, 1);
    let mut slot = 1;
    for ((_, from), (_, to)) in erased.params.iter().zip(&target.params) {
        code.load(slot, from)?;
        slot += from.width() as usize;
        if from.descriptor() != to.descriptor()
            && !types::assignable(classes, &from.erased(), &to.erased())?
        {
            let name = to.class_name().ok_or("unsupported bridge conversion")?;
            code.indexed(0xc0, pool.class(&name), 0);
        }
    }
    code.max_locals = slot;
    let delta = target.ret.width() - target.parameter_slots() - 1;
    if class.flags & INTERFACE != 0 {
        let member = pool.interface_method(&class.name, &target.name, &target.descriptor());
        code.invoke_interface(member, target.parameter_slots() as usize, delta)?;
    } else {
        // An abstract target needs virtual dispatch to the concrete subclass.
        let (owner, opcode) = if inherited && target.flags & ABSTRACT == 0 {
            (class.parent.as_deref().unwrap(), 0xb7)
        } else {
            (class.name.as_str(), 0xb6)
        };
        let member = pool.method(owner, &target.name, &target.descriptor());
        code.indexed(opcode, member, delta);
    }
    if erased.ret.reference()
        && erased.ret.descriptor() != target.ret.descriptor()
        && !types::assignable(classes, &target.ret.erased(), &erased.ret.erased())?
    {
        code.indexed(
            0xc0,
            pool.class(
                &erased
                    .ret
                    .class_name()
                    .ok_or("invalid bridge return type")?,
            ),
            0,
        );
    }
    let op = match &erased.ret {
        Type::Void => 0xb1,
        Type::Long => 0xad,
        Type::Float => 0xae,
        Type::Double => 0xaf,
        t if t.reference() => 0xb0,
        _ => 0xac,
    };
    code.op(op, -erased.ret.width());
    let mut bridge = Method {
        deprecated: false,
        binary_metadata: None,
        source_span: None,
        name: target.name.clone(),
        flags: (target.flags & (PUBLIC | PROTECTED)) | 0x1040,
        params: erased
            .params
            .iter()
            .zip(&target.params)
            .enumerate()
            .map(|(i, ((_, ty), (name, _)))| {
                (
                    if name.is_empty() {
                        format!("arg{i}")
                    } else {
                        name.clone()
                    },
                    ty.erased(),
                )
            })
            .collect(),
        ret: erased.ret.erased(),
        exceptions: erased.exceptions.clone(),
        annotations: Default::default(),
        parameter_annotations: Default::default(),
        body: vec![].into(),
        binary_signature: None,
        final_params: target.final_params.clone(),
        override_site: None,
    };
    pool.copy_bridge_attributes(&mut bridge, declaring, target, classes)?;
    pool.add_synthetic(bridge, code);
    Ok(())
}

/// javac's sealing checks in `Attr.attribClass`: raw and plain messages at their positions. Like
/// `Log`, only the first error at a position is kept.
/// TypeEnter adds a local class of the same outermost class to the inferred permits, so one
/// attributed before the sealed class gives it a subclass.
fn earlier_local_subclass(class: &Class, classes: &Classes<'_>) -> Result<bool> {
    let outermost = |name: &str| name.split('$').next().unwrap_or(name).to_owned();
    let Some(declaration) = class.hierarchy_sites.as_ref().map(|s| s.declaration) else {
        return Ok(false);
    };
    for local in classes.local_hosts.keys() {
        if outermost(local) != outermost(&class.name) {
            continue;
        }
        if let Some(child) = classes.find(local)?
            && child.anonymous.is_none()
            && child.directly_extends(&class.name)
            && child
                .hierarchy_sites
                .as_ref()
                .is_some_and(|s| s.declaration < declaration)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether `child` is inaccessible where `sealed` resolves its permits clause, javac's base
/// environment outside the class body. javac reports and leaves out such an entry.
fn permits_hidden(classes: &Classes<'_>, sealed: &Class, child: &Class) -> Result<bool> {
    let explicit = sealed
        .hierarchy_sites
        .as_ref()
        .is_some_and(|sites| !sites.permits.is_empty());
    if child.flags & PRIVATE == 0 || !explicit {
        return Ok(false);
    }
    let Some(outer) = &sealed.enclosing else {
        return Ok(true);
    };
    Ok(!classes.member_accessible(classes.get(outer)?, child, child.flags)?)
}

pub(super) fn check_sealing(
    class: &Class,
    classes: &Classes<'_>,
) -> Result<Vec<(usize, String, String)>> {
    let mut errors: Vec<(usize, String, String)> = vec![];
    let declaration = class.hierarchy_sites.as_ref().map(|s| s.declaration);
    let mut report = |offset: Option<usize>, raw: String, plain: String| -> Result<()> {
        let Some(offset) = offset else {
            return Err(plain);
        };
        if !errors.iter().any(|(o, ..)| *o == offset) {
            errors.push((offset, raw, plain));
        }
        Ok(())
    };
    let invalid_permits = |detail: String, description: String| {
        (
            format!("compiler.err.invalid.permits.clause: (compiler.misc.{detail})"),
            msg!("compiler.err.invalid.permits.clause", description),
        )
    };
    let simple = classes.qualified_name(&class.name);
    let simple = crate::diagnostics::names::simple(&simple).to_string();
    if let Sealing::Sealed(names) = &class.sealing {
        if names.is_empty() && class.flags & ENUM == 0 && !earlier_local_subclass(class, classes)? {
            report(
                declaration,
                "compiler.err.sealed.class.must.have.subclasses".into(),
                msg!("compiler.err.sealed.class.must.have.subclasses"),
            )?;
        }
        let sites = class
            .hierarchy_sites
            .as_ref()
            .map_or(&[][..], |s| &s.permits[..]);
        for (i, name) in names.iter().enumerate() {
            let display = classes.qualified_name(name);
            let site = sites.get(i).copied();
            if names[..i].contains(name) {
                let (raw, plain) = invalid_permits(
                    format!("is.duplicated: {display}"),
                    msg!("compiler.misc.is.duplicated", display),
                );
                report(site, raw, plain)?;
                continue;
            }
            let Some(child) = classes.find(name)? else {
                // An erroneous type is a supertype of everything, reported at the first reference
                // unless its own error took that position.
                if classes.find(&names[0])?.is_some() {
                    let simple = name.rsplit(['/', '$']).next().unwrap_or(name);
                    let (raw, plain) = invalid_permits(
                        format!("must.not.be.supertype: {simple}"),
                        msg!("compiler.misc.must.not.be.supertype", simple),
                    );
                    report(sites.first().copied(), raw, plain)?;
                }
                continue;
            };
            // javac's `diagnosticPositionFor` in the sealed class: a nested declaration, else the
            // first reference.
            let reference = if nested_in(child, &class.name, classes)? {
                child.hierarchy_sites.as_ref().map(|s| s.declaration)
            } else {
                names
                    .iter()
                    .position(|n| n == name)
                    .and_then(|first| sites.get(first).copied())
            };
            if package(name) != package(&class.name)
                && (classes.source_level < 9 || classes.system_modules()?.reader().is_none())
            {
                report(
                    reference,
                    format!(
                        "compiler.err.class.in.unnamed.module.cant.extend.sealed.in.diff.package: {}",
                        classes.qualified_name(&class.name)
                    ),
                    msg!(
                        "compiler.err.class.in.unnamed.module.cant.extend.sealed.in.diff.package",
                        simple
                    ),
                )?;
            }
            if name == &class.name || classes.is_subtype(&class.name, name)? {
                let (raw, plain) = if name == &class.name {
                    invalid_permits(
                        "must.not.be.same.class".into(),
                        msg!("compiler.misc.must.not.be.same.class"),
                    )
                } else {
                    invalid_permits(
                        format!("must.not.be.supertype: {display}"),
                        msg!("compiler.misc.must.not.be.supertype", display),
                    )
                };
                report(sites.first().copied(), raw, plain)?;
            } else if !child.directly_extends(&class.name) {
                let display = crate::diagnostics::declared_type(classes, child);
                let (raw, plain) = if classes.compiler_level >= 25 && class.flags & INTERFACE != 0 {
                    let kind = child.diagnostic_kind();
                    invalid_permits(
                        format!("doesnt.implement.sealed: kindname.{kind}, {display}"),
                        msg!(
                            "compiler.misc.doesnt.implement.sealed",
                            crate::messages::kind(false, kind),
                            display
                        ),
                    )
                } else {
                    invalid_permits(
                        format!("doesnt.extend.sealed: {display}"),
                        msg!("compiler.misc.doesnt.extend.sealed", display),
                    )
                };
                report(reference, raw, plain)?;
            } else if package(name) == package(&class.name)
                && !permits_hidden(classes, class, child)?
            {
                classes.check_access(class, child, child.flags, name)?;
            }
        }
    }
    let mut sealed_supers = vec![];
    for name in class.parent.iter().chain(&class.interfaces) {
        if name == "java/lang/Object" {
            continue;
        }
        let parent = classes.get(name)?;
        if let Sealing::Sealed(names) = &parent.sealing {
            sealed_supers.push((name, parent, names));
        }
    }
    if sealed_supers.is_empty() {
        if matches!(class.sealing, Sealing::NonSealed) {
            report(
                declaration,
                format!(
                    "compiler.err.non.sealed.with.no.sealed.supertype: {}",
                    classes.qualified_name(&class.name)
                ),
                msg!("compiler.err.non.sealed.with.no.sealed.supertype", simple),
            )?;
        }
        return Ok(errors);
    }
    let enum_constant = sealed_supers.iter().any(|(_, p, _)| p.flags & ENUM != 0);
    if !enum_constant && directly_or_indirectly_local(class, classes)? {
        let kind = if class.anonymous.is_some() {
            "anonymous"
        } else {
            "local"
        };
        report(
            declaration,
            format!("compiler.err.local.classes.cant.extend.sealed: (compiler.misc.{kind})"),
            msg!(
                "compiler.err.local.classes.cant.extend.sealed",
                msg!(&format!("compiler.misc.{kind}"))
            ),
        )?;
    }
    for (name, parent, permitted) in &sealed_supers {
        if !permitted.contains(&class.name) || permits_hidden(classes, parent, class)? {
            let display = classes.qualified_name(name);
            report(
                declaration,
                format!("compiler.err.cant.inherit.from.sealed: {display}"),
                msg!("compiler.err.cant.inherit.from.sealed", display),
            )?;
        }
    }
    if matches!(class.sealing, Sealing::Open) && class.flags & FINAL == 0 {
        let key = if class.flags & INTERFACE != 0 {
            "compiler.err.non.sealed.or.sealed.expected"
        } else {
            "compiler.err.non.sealed.sealed.or.final.expected"
        };
        report(declaration, key.into(), msg!(key))?;
    }
    Ok(errors)
}

fn nested_in(class: &Class, outer: &str, classes: &Classes<'_>) -> Result<bool> {
    let mut current = class;
    while let Some(enclosing) = current.enclosing.as_deref() {
        if enclosing == outer {
            return Ok(true);
        }
        current = classes.get(enclosing)?;
    }
    Ok(false)
}

fn directly_or_indirectly_local(class: &Class, classes: &Classes<'_>) -> Result<bool> {
    let mut current = class;
    loop {
        if current.local.is_some() || current.anonymous.is_some() {
            return Ok(true);
        }
        let Some(enclosing) = current.enclosing.as_deref() else {
            return Ok(false);
        };
        current = classes.get(enclosing)?;
    }
}

fn package(binary: &str) -> &str {
    binary.rsplit_once('/').map_or("", |p| p.0)
}
