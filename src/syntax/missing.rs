use crate::messages::{self, diag, frag};
use super::*;
use crate::classpath::Classes;
use crate::diagnostics::{TypePrinter, bounds::TypeArity};

pub(super) enum Location {
    Enclosing(Option<Type>),
    /// Type variable in an enclosing class hidden by a static context.
    StaticVariable,
    BadSource {
        binary: String,
        repeat: Option<Box<Location>>,
    },
    Record(String),
    Class(String),
    Package(String),
    /// Package of a class that its module hides from the sources, and where javac would report
    /// the class if it were missing. The last value is the class within the package, `Outer/Inner`,
    /// or empty for an import on demand.
    InvisiblePackage(String, usize, String),
    BinaryName {
        binary: String,
        from: String,
        through: Option<String>,
    },
}

#[derive(Clone, Copy, PartialEq)]
pub enum Phase {
    Enter,
    Declaration,
    /// Annotation name in javac's `Annotate` queue (members and type parameters), reported during
    /// annotation attribution.
    Annotation,
    /// Type of a class literal in a declaration annotation's value, reported as `Annotate`
    /// attributes the value.
    AnnotationValue,
    Body,
}

/// HierarchyPhase completes direct bases before looking up annotations.
/// HeaderPhase then completes base type arguments before type bounds.
#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum HeaderStage {
    Base,
    Annotation,
    Argument,
    Bound,
}

/// Errors reported by javac in Enter and MemberEnter in encounter order.
pub struct EnterIssue {
    pub offset: usize,
    pub phase: Phase,
    /// Where javac attributes an annotation in a body: its `TypeAnnotate` scan of the member or
    /// the attribution of a variable declaration.
    pub anchor: Option<usize>,
    /// For a member signature of a local or anonymous class: its body, where javac's MemberEnter
    /// checks the signatures before attributing the member bodies.
    pub member_enter: Option<usize>,
    class: usize,
    /// Name of an annotation rather than a type in the declaration.
    annotation: bool,
    pub(super) header_stage: HeaderStage,
    pub from_import: bool,
    recoverable: bool,
    invalid_qualifier: bool,
    problem: Problem,
}

enum Problem {
    NonReferenceArgument(String),
    TypeArity(TypeArity),
    InvalidTypeUse(DeclarationError),
    SupertypeKind(crate::diagnostics::bounds::SupertypeKind),
    Ambiguous(String, [String; 2]),
    /// A member type of a generic class named in a static context.
    NonStaticMember(String),
    BadClass(String),
    /// For a simple name, `context` holds the lexically enclosing classes where javac can find an
    /// inaccessible inherited member type.
    Missing {
        name: String,
        location: Location,
        context: Vec<String>,
    },
    DuplicateVariable {
        name: String,
        owner: String,
        method: Option<(String, Type)>,
    },
    DuplicateTypeParameter {
        name: String,
        owner: String,
        method: bool,
    },
    /// A record component or, with `accessor`, its accessor.
    DuplicateRecordMember {
        name: String,
        owner: String,
        accessor: bool,
    },
    Receiver(Receiver),
    /// Classes in a qualified type name and their preceding dot positions. javac reports the first
    /// class inaccessible from the lexically enclosing classes in `context`.
    Access {
        classes: Vec<(usize, String)>,
        context: Vec<String>,
        package: String,
    },
    /// `unresolved` means Enter missed the type and a later lookup found it as an inherited member.
    Inaccessible {
        class: String,
        unresolved: bool,
    },
    /// Package declaration. javac's `checkClassPackageClash` reports if this package or an
    /// enclosing package is also a class.
    PackageClash(String),
    /// Top-level class. javac's `HeaderPhase` reports if a package has the same name.
    ClassClash {
        class: String,
        kind: &'static str,
    },
    /// A class with a restricted type name (`var`, `yield`) receives javac's error type.
    RestrictedReference {
        name: String,
        missing_type: bool,
    },
    YieldWarning,
}

pub(super) enum Receiver {
    Type {
        constructor: bool,
        expected: Type,
        found: Type,
    },
    Name {
        constructor: bool,
        expected: Type,
        found: Type,
    },
    StaticOuter,
    TopLevelConstructor,
}

pub(crate) fn package_message(
    classes: &Classes,
    package: &str,
    absent: &str,
    raw: bool,
) -> Result<String> {
    let name = package.replace('/', ".");
    // Implicit java.lang and source classes enter enclosing packages.
    // Platform subpackages in other modules do not establish their parents.
    let exists = classes.has_source_package(package)
        || classes.legacy_subpackage_seen(package)
        || classes.has_package(package, package == "java")?;
    Ok(match (exists, raw) {
        (true, true) => format!(
            "compiler.err.cant.resolve.location: kindname.class, {absent}, , , (compiler.misc.location: kindname.package, {name}, null)"
        ),
        (true, false) => {
            crate::diagnostics::missing_symbol("class", absent, Some(("package", &name)))
        }
        (false, _) => diag!(raw, "compiler.err.doesnt.exist", name),
    })
}

/// What javac has loaded from packages that their modules hide: the first class it looks up in each.
/// That lists the package. A nested class then keeps its flat name unless a loaded class refers to
/// it, and javac does not find it by its real name.
#[derive(Default)]
pub struct HiddenClasses {
    packages: HashSet<String>,
    loaded: Vec<String>,
}

impl HiddenClasses {
    pub fn resolve(&mut self, issue: &mut EnterIssue, classes: &Classes) -> Result<()> {
        let Problem::Missing { location, .. } = &mut issue.problem else { return Ok(()) };
        let Location::InvisiblePackage(package, last, class) = location else { return Ok(()) };
        let listed = !self.packages.insert(package.clone());
        if class.is_empty() {
            return Ok(());
        }
        let binary = format!("{package}/{}", class.replace('/', "$"));
        // javac also loads the classes around a nested class that it finds.
        let nested = binary.match_indices('$').take(class.matches('/').count());
        let owners: Vec<_> = nested.map(|(i, _)| binary[..i].to_owned()).collect();
        if !listed {
            self.loaded.extend(owners);
            self.loaded.push(binary);
        } else if let Some((outer, _)) = class.rsplit_once('/') {
            for loaded in &self.loaded {
                if *loaded == binary || classes.refers_to(loaded, &binary)? {
                    self.loaded.extend(owners);
                    return Ok(());
                }
            }
            issue.offset = *last;
            *location = Location::Package(format!("{package}/{outer}"));
        }
        Ok(())
    }
}

/// Resolves qualified type access now that all classes are known, like javac's
/// `Resolve.isAccessible`. Removes accessible names.
pub fn resolve_access(issues: &mut Vec<EnterIssue>, classes: &Classes) -> Result<()> {
    let mut resolved = Vec::with_capacity(issues.len());
    for mut issue in issues.drain(..) {
        if let Problem::Missing {
            name,
            location,
            context,
        } = &issue.problem
            && !matches!(location, Location::BinaryName { .. })
            && !context.is_empty()
        {
            // javac's findMemberType finds an inherited private member type of a qualifier too.
            let owners: Vec<String> = match location {
                Location::Enclosing(Some(qualifier)) => qualifier
                    .class_name()
                    .map(|n| n.into_owned())
                    .into_iter()
                    .collect(),
                Location::Class(owner) => vec![owner.clone()],
                _ => context.iter().rev().cloned().collect(),
            };
            for owner in &owners {
                if let Some(owner) = classes.find(owner)?
                    && let Some(bad) = classes.bad_member_owner(owner)?
                {
                    issue.problem = Problem::BadClass(bad);
                    break;
                }
                if let Some(member) = inherited_member(classes, owner, name)? {
                    let class = classes.get(&member)?;
                    if !accessible(classes, class, context, package_of(&context[0]))? {
                        issue.problem = Problem::Inaccessible {
                            class: member,
                            unresolved: true,
                        };
                    }
                    break;
                }
            }
        }
        if let Problem::ClassClash { class, .. } = &issue.problem
            && !classes.has_source_package(class)
        {
            continue;
        }
        if let Problem::PackageClash(package) = &mut issue.problem {
            let mut prefix = package.as_str();
            loop {
                let Some((outer, _)) = prefix.rsplit_once('/') else {
                    break;
                };
                if classes.find(prefix)?.is_some() {
                    break;
                }
                prefix = outer;
            }
            if !prefix.contains('/') {
                continue;
            }
            *package = prefix.to_owned();
        }
        if let Problem::Access {
            classes: candidates,
            context,
            package,
        } = &issue.problem
        {
            let mut found = None;
            for (offset, binary) in candidates {
                let Some(class) = classes.find(binary)? else {
                    break;
                };
                if !accessible(classes, class, context, package)? {
                    found = Some((*offset, binary.clone()));
                    break;
                }
            }
            let Some((offset, binary)) = found else {
                continue;
            };
            issue.offset = offset;
            issue.problem = Problem::Inaccessible {
                class: binary,
                unresolved: false,
            };
        }
        resolved.push(issue);
    }
    *issues = resolved;
    Ok(())
}

fn package_of(binary: &str) -> &str {
    binary.rsplit_once('/').map_or("", |p| p.0)
}

/// Member type `name` in a supertype of `owner`, regardless of access. javac's
/// `findInheritedMemberType` reports an access error for an inaccessible member.
fn inherited_member(classes: &Classes, owner: &str, name: &str) -> Result<Option<String>> {
    fn search(
        classes: &Classes,
        owner: &str,
        name: &str,
        seen: &mut crate::hash::HashSet<String>,
    ) -> Result<Option<String>> {
        if !seen.insert(owner.to_owned()) {
            return Ok(None);
        }
        let Some(class) = classes.find(owner)? else {
            return Ok(None);
        };
        for parent in class.parent.iter().chain(&class.interfaces) {
            let member = format!("{parent}${name}");
            if classes
                .find(&member)?
                .is_some_and(|m| m.enclosing.as_deref() == Some(parent))
            {
                return Ok(Some(member));
            }
            if let Some(found) = search(classes, parent, name, seen)? {
                return Ok(Some(found));
            }
        }
        Ok(None)
    }
    search(classes, owner, name, &mut Default::default())
}

fn accessible(
    classes: &Classes,
    class: &crate::syntax::Class,
    context: &[String],
    package: &str,
) -> Result<bool> {
    for owner in context.iter().rev() {
        if let Some(from) = classes.find(owner)? {
            return classes.type_accessible(class, from);
        }
    }
    Ok(class.flags & PRIVATE == 0
        && (class.flags & PUBLIC != 0 || package_of(&class.name) == package))
}

/// Errors from `phase` in javac order. A class's members precede members of nested classes.
pub fn in_order(issues: &[EnterIssue], phase: Phase) -> Vec<&EnterIssue> {
    let mut ordered: Vec<_> = issues.iter().filter(|i| i.phase == phase).collect();
    if phase == Phase::Declaration {
        ordered.sort_by_key(|i| i.class);
    }
    ordered
}

/// Completion can enter a class in another file before finishing the
/// current header. The import check waits until all classes brought in
/// by the first declaration's completion have entered their members.
pub enum EnterStep<'a> {
    Start(usize),
    Issue(usize, &'a EnterIssue),
    Imports(usize),
}

// MemberEnter completes type parameters and value parameters before
// the return type. The same order applies to missing and resolved types.
#[derive(Clone, Copy, Eq, PartialEq, Ord, PartialOrd)]
struct SignaturePosition {
    stage: HeaderStage,
    slot: (usize, u8),
    offset: usize,
}

impl SignaturePosition {
    fn new(checks: &super::SourceChecks, stage: HeaderStage, offset: usize) -> Self {
        let slot = checks.ref_slots.get(&offset).copied().unwrap_or((offset, 0));
        Self { stage, slot, offset }
    }
}

pub fn declaration_order<'a>(checks: &'a [super::SourceChecks], units: &[Class]) -> Vec<EnterStep<'a>> {
    // Class numbers restart in each file. Give every class a unique
    // index in source order, including a slot for a file with no classes.
    let mut owners = HashMap::default();
    let mut completion = Completion::default();
    let mut files = Vec::new();
    let mut imports = vec![vec![]; checks.len()];
    let mut bases = Vec::new();
    for (file, checks) in checks.iter().enumerate() {
        let base = files.len();
        bases.push(base);
        for &(inner, outer) in &checks.enclosing_classes {
            completion.enclosing.insert(base + inner, base + outer);
        }
        let mut last = base;
        for (i, name, body) in &checks.class_bodies {
            let id = base + *i;
            owners.insert(name.as_str(), id);
            completion.bodies.insert(id, *body);
            last = last.max(id);
        }
        for issue in &checks.enter_issues {
            if issue.phase == Phase::Declaration {
                if issue.from_import {
                    imports[file].push(issue);
                    continue;
                }
                let id = base + issue.class;
                let pos = SignaturePosition::new(checks, issue.header_stage, issue.offset);
                completion.issues.entry(id).or_default().push((pos, issue));
                last = last.max(id);
            }
        }
        files.resize(last + 1, file);
    }
    // A single-type import gives javac a symbol for the nested type
    // before it selects it from its owner. Its place in the members
    // queue is therefore reserved before the enclosing type's.
    let members: HashMap<_, _> = units.iter().filter_map(|c| {
        Some((c.name.as_str(), c.member_name.as_deref()?))
    }).collect();
    for unit in units {
        let Some(&id) = owners.get(unit.name.as_str()) else { continue };
        if bases[files[id]] == id {
            for demand in &unit.imports.file.on_demand {
                if let OnDemand::Type(name) | OnDemand::Static(name) = demand
                    && let Some(&target) = owners.get(name.as_str())
                {
                    completion.wildcard.entry(id).or_default().push(target);
                }
            }
            for name in unit.imports.single_owners(&checks[files[id]]) {
                if let Some(&target) = owners.get(name) {
                    completion.singles.entry(id).or_default().push(target);
                }
            }
        }
        let Some(sites) = &unit.hierarchy_sites else { continue };
        for (name, site) in unit.parent.iter().zip(&sites.parent)
            .chain(unit.interfaces.iter().zip(&sites.interfaces))
        {
            let root = site.qualifiers.first().map_or(name, |(n, _)| n);
            if let Some(&simple) = members.get(root.as_str())
                && let Some(&root_id) = owners.get(root.as_str())
                && let Some(&outer) = completion.enclosing.get(&root_id)
                && let Some(&target) = owners.get(name.as_str())
            {
                let imported = if unit.imports.named_type_import(simple, root) {
                    root_id
                } else {
                    outer
                };
                completion.imported.insert((id, target), imported);
            }
        }
    }
    for (file, checks) in checks.iter().enumerate() {
        let mut late = checks.delayed_refs.iter().peekable();
        for (index, (i, offset, name)) in checks.signature_refs.iter().enumerate() {
            let stage = late.next_if(|&&(at, _)| index == at)
                .map_or(HeaderStage::Base, |&(_, stage)| stage);
            let id = bases[file] + *i;
            if let Some(&target) = owners.get(name.as_str())
                && target != id && completion.bodies.contains_key(&id) && files[id] == file
            {
                let pos = SignaturePosition::new(checks, stage, *offset);
                completion.refs.entry(id).or_default().push((pos, target));
            }
        }
    }
    for refs in completion.refs.values_mut() {
        refs.sort_unstable();
    }
    let mut visited = vec![false; checks.len()];
    let mut steps = Vec::new();
    let mut done = HashSet::default();
    let mut events = vec![];
    let mut started = vec![];
    // A unit with no class (including package-info.java) cannot trigger
    // TypeEnter. Its imports wait until class completion has finished.
    let units = 0..files.len();
    let empty = |&i: &usize| checks[files[i]].class_bodies.is_empty();
    for first in units.clone().filter(|i| !empty(i)).chain(units.filter(empty)) {
        if !done.insert(first) {
            continue;
        }
        completion.complete(first, &mut done, &mut events);
        for (class, event) in events.drain(..) {
            let file = files[class];
            if let Some(issue) = event {
                steps.push(EnterStep::Issue(file, issue));
            } else if !std::mem::replace(&mut visited[file], true) {
                steps.push(EnterStep::Start(file));
                steps.extend(imports[file].drain(..).map(|i| EnterStep::Issue(file, i)));
                started.push(file);
            }
        }
        steps.extend(started.drain(..).map(EnterStep::Imports));
    }
    steps
}

/// Classes in javac's completion order, which also orders the Annotate queue.
pub struct CompletionOrder {
    /// The rank of each class in the members phase.
    pub ranks: HashMap<usize, usize>,
    /// Where a class completes its header within another class's member signatures.
    pub triggers: HashMap<usize, (usize, usize)>,
    /// The order in which classes complete their headers.
    pub headers: HashMap<usize, usize>,
    pub bodies: HashMap<usize, usize>,
}

pub fn member_completion_order(checks: &super::SourceChecks) -> Option<CompletionOrder> {
    let (bodies, refs) = completion_refs(checks)?;
    let mut classes: Vec<usize> = bodies.keys().copied().collect();
    classes.sort_unstable();
    let completion = Completion { bodies, refs, ..Default::default() };
    completion.run(&classes);
    let ranks = completion
        .members
        .into_inner()
        .into_iter()
        .enumerate()
        .map(|(rank, class)| (class, rank))
        .collect();
    Some(CompletionOrder {
        ranks,
        triggers: completion.triggers.into_inner(),
        headers: completion.headers.into_inner(),
        bodies: completion.bodies,
    })
}

type CompletionRefs = (HashMap<usize, usize>, HashMap<usize, Vec<(SignaturePosition, usize)>>);

fn completion_refs(checks: &super::SourceChecks) -> Option<CompletionRefs> {
    let bodies: HashMap<usize, usize> = checks
        .class_bodies
        .iter()
        .map(|(i, _, body)| (*i, *body))
        .collect();
    let by_name: HashMap<&str, usize> = checks
        .class_bodies
        .iter()
        .map(|(i, name, _)| (name.as_str(), *i))
        .collect();
    let mut refs: HashMap<usize, Vec<(SignaturePosition, usize)>> = HashMap::default();
    for (class, offset, name) in &checks.signature_refs {
        if let Some(&target) = by_name.get(name.as_str())
            && target != *class
            && bodies.contains_key(class)
        {
            let pos = SignaturePosition::new(checks, HeaderStage::Base, *offset);
            refs.entry(*class).or_default().push((pos, target));
        }
    }
    if refs.is_empty() {
        return None;
    }
    for list in refs.values_mut() {
        list.sort_unstable();
    }
    Some((bodies, refs))
}

/// Files in the order javac's TypeEnter first completes one of their classes. A class named in a
/// header completes before the class's members, one named in member signatures before the
/// remaining members.
pub fn file_completion_order(checks: &[super::SourceChecks]) -> Vec<usize> {
    let mut owner = HashMap::default();
    for (file, checks) in checks.iter().enumerate() {
        for (_, name, _) in &checks.class_bodies {
            owner.insert(name.as_str(), file);
        }
    }
    let refs: Vec<Vec<(bool, usize, usize)>> = checks
        .iter()
        .enumerate()
        .map(|(file, checks)| {
            let bodies: HashMap<usize, usize> =
                checks.class_bodies.iter().map(|(i, _, body)| (*i, *body)).collect();
            let mut refs: Vec<_> = checks
                .signature_refs
                .iter()
                .filter_map(|(class, offset, name)| {
                    let target = *owner.get(name.as_str())?;
                    let header = *offset < bodies.get(class).copied().unwrap_or(usize::MAX);
                    (target != file).then_some((header, *offset, target))
                })
                .collect();
            refs.sort_unstable_by_key(|&(_, offset, _)| offset);
            refs
        })
        .collect();
    let mut order = Vec::with_capacity(checks.len());
    if refs.iter().all(Vec::is_empty) {
        order.extend(0..checks.len());
        return order;
    }
    fn header(
        file: usize,
        refs: &[Vec<(bool, usize, usize)>],
        done: &mut [bool],
        order: &mut Vec<usize>,
        todo: &mut std::collections::VecDeque<usize>,
    ) {
        done[file] = true;
        order.push(file);
        for &(is_header, _, target) in &refs[file] {
            if is_header && !done[target] {
                header(target, refs, done, order, todo);
                todo.push_back(target);
            }
        }
    }
    let mut done = vec![false; checks.len()];
    for first in 0..checks.len() {
        if done[first] {
            continue;
        }
        let mut todo = std::collections::VecDeque::new();
        header(first, &refs, &mut done, &mut order, &mut todo);
        todo.push_front(first);
        while let Some(file) = todo.pop_front() {
            for &(is_header, _, target) in &refs[file] {
                if !is_header && !done[target] {
                    let mut nested = std::collections::VecDeque::new();
                    header(target, &refs, &mut done, &mut order, &mut nested);
                    todo.push_front(target);
                    todo.extend(nested);
                }
            }
        }
    }
    order
}

/// When javac completes the first class of each file. An import completes its class in the same
/// batch, after the importing class but before the file's other classes.
pub struct ImportOrder {
    position: Vec<usize>,
    batch: Vec<usize>,
}

impl ImportOrder {
    pub fn new(checks: &[super::SourceChecks], units: &[super::Class], origins: &[usize]) -> Self {
        let file_of: HashMap<&str, usize> =
            units.iter().zip(origins).map(|(unit, &file)| (unit.name.as_str(), file)).collect();
        let mut imports = vec![vec![]; checks.len()];
        for (unit, &file) in units.iter().zip(origins) {
            if imports[file].is_empty() {
                let named = unit.imports.completed_classes(&checks[file].imports);
                imports[file] =
                    named.into_iter().filter_map(|name| file_of.get(name).copied()).collect();
            }
        }
        let mut order = Self {
            position: vec![usize::MAX; checks.len()],
            batch: vec![usize::MAX; checks.len()],
        };
        let mut next = 0;
        for (batch, first) in file_completion_order(checks).into_iter().enumerate() {
            let mut stack = vec![first];
            while let Some(file) = stack.pop() {
                if order.batch[file] == usize::MAX {
                    order.batch[file] = batch;
                    order.position[file] = next;
                    next += 1;
                    stack.extend(imports[file].iter().rev());
                }
            }
        }
        order
    }

    /// Whether the annotations in `declaration` precede those of a class in `usage`, which is
    /// the file's first class or not.
    pub fn precedes(&self, declaration: usize, usage: usize, first: bool) -> bool {
        self.position[declaration] < self.position[usage]
            || !first && self.batch[declaration] <= self.batch[usage]
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Discovery {
    Header,
    Imported,
    Member,
}

#[derive(Default)]
struct Completion<'a> {
    wildcard: HashMap<usize, Vec<usize>>,
    singles: HashMap<usize, Vec<usize>>,
    imported: HashMap<(usize, usize), usize>,
    enclosing: HashMap<usize, usize>,
    bodies: HashMap<usize, usize>,
    refs: HashMap<usize, Vec<(SignaturePosition, usize)>>,
    issues: HashMap<usize, Vec<(SignaturePosition, &'a EnterIssue)>>,
    members: std::cell::RefCell<Vec<usize>>,
    triggers: std::cell::RefCell<HashMap<usize, (usize, usize)>>,
    headers: std::cell::RefCell<HashMap<usize, usize>>,
}

impl<'a> Completion<'a> {
    fn run(&self, classes: &[usize]) {
        let mut done = HashSet::default();
        let mut events = vec![];
        for &first in classes {
            if done.insert(first) {
                self.complete(first, &mut done, &mut events);
            }
        }
    }

    fn complete(
        &self,
        first: usize,
        done: &mut HashSet<usize>,
        out: &mut Vec<(usize, Option<&'a EnterIssue>)>,
    ) {
        let mut todo = std::collections::VecDeque::new();
        self.header(first, Discovery::Header, done, out, &mut todo);
        while let Some(class) = todo.pop_front() {
            self.members(class, done, out, &mut todo);
        }
    }

    fn walk(
        &self,
        class: usize,
        header: bool,
        done: &mut HashSet<usize>,
        out: &mut Vec<(usize, Option<&'a EnterIssue>)>,
        todo: &mut std::collections::VecDeque<usize>,
    ) {
        let body = self.bodies.get(&class).copied().unwrap_or(usize::MAX);
        let mut refs = self
            .refs
            .get(&class)
            .into_iter()
            .flatten()
            .filter(|&&(pos, _)| (pos.offset < body) == header)
            .peekable();
        let mut wildcard = self.wildcard.get(&class);
        let mut trigger = |before: Option<SignaturePosition>,
                           done: &mut HashSet<usize>,
                           out: &mut Vec<(usize, Option<&'a EnterIssue>)>,
                           todo: &mut std::collections::VecDeque<usize>| {
            while let Some(&(pos, target)) =
                refs.next_if(|&&(pos, _)| before.is_none_or(|limit| pos < limit))
            {
                if done.insert(target) {
                    let trigger = if header {
                        self.triggers.borrow().get(&class).copied()
                    } else {
                        Some((class, pos.offset))
                    };
                    if let Some(trigger) = trigger {
                        self.triggers.borrow_mut().insert(target, trigger);
                    }
                    if header
                        && let Some(&root) = self.imported.get(&(class, target))
                    {
                        if target == root {
                            self.header(target, Discovery::Imported, done, out, todo);
                            continue;
                        }
                        if done.insert(root) {
                            self.header(root, Discovery::Imported, done, out, todo);
                        }
                    }
                    let via = if header { Discovery::Header } else { Discovery::Member };
                    self.header(target, via, done, out, todo);
                }
            }
            if header && before.is_some() {
                // Unresolved names search on-demand imports from last to first.
                for &target in wildcard.take().into_iter().flatten().rev() {
                    if done.insert(target) {
                        self.header(target, Discovery::Imported, done, out, todo);
                    }
                }
            }
        };
        for &(pos, issue) in self.issues.get(&class).into_iter().flatten() {
            if (issue.offset < body) != header {
                continue;
            }
            trigger(Some(pos), done, out, todo);
            out.push((class, Some(issue)));
        }
        trigger(None, done, out, todo);
        if header {
            let singles = self.singles.get(&class).into_iter().flatten();
            for &target in singles.chain(wildcard.into_iter().flatten()) {
                if done.insert(target) {
                    self.header(target, Discovery::Header, done, out, todo);
                }
            }
        }
    }

    fn header(
        &self,
        class: usize,
        via: Discovery,
        done: &mut HashSet<usize>,
        out: &mut Vec<(usize, Option<&'a EnterIssue>)>,
        todo: &mut std::collections::VecDeque<usize>,
    ) {
        if via == Discovery::Imported {
            todo.push_back(class);
        }
        if let Some(&outer) = self.enclosing.get(&class)
            && done.insert(outer)
        {
            self.header(outer, via, done, out, todo);
        }
        // Mark header entry even when it has no issues of its own.
        out.push((class, None));
        let mut headers = self.headers.borrow_mut();
        let next = headers.len();
        headers.entry(class).or_insert(next);
        drop(headers);
        // A type discovered in a header queues behind earlier supertypes
        // and enclosing classes. A member signature starts a new group
        // ahead of the entire pending queue, including its own supertypes.
        if via == Discovery::Member {
            let mut nested = std::collections::VecDeque::new();
            self.walk(class, true, done, out, &mut nested);
            for id in nested.into_iter().rev() {
                todo.push_front(id);
            }
            todo.push_front(class);
        } else {
            if via != Discovery::Imported {
                todo.push_back(class);
            }
            self.walk(class, true, done, out, todo);
        }
    }

    fn members(
        &self,
        class: usize,
        done: &mut HashSet<usize>,
        out: &mut Vec<(usize, Option<&'a EnterIssue>)>,
        todo: &mut std::collections::VecDeque<usize>,
    ) {
        self.members.borrow_mut().push(class);
        self.walk(class, false, done, out, todo);
    }
}

pub(crate) fn member_type_message(
    classes: &Classes,
    owner: &str,
    simple: &str,
    raw: bool,
) -> Result<String> {
    EnterIssue::missing_message(
        simple,
        &Location::Class(owner.to_owned()),
        &[],
        classes,
        raw,
    )
}

impl EnterIssue {
    pub(super) fn record_owner(&mut self, name: &str) {
        if let Problem::Missing { location, .. } = &mut self.problem
            && matches!(location, Location::Enclosing(_))
        {
            *location = Location::Record(name.to_owned());
        }
    }

    pub fn bad_class(&self) -> Option<&str> {
        match &self.problem {
            Problem::BadClass(name) => Some(name),
            _ => None,
        }
    }
    pub fn yield_warning(&self) -> bool {
        matches!(self.problem, Problem::YieldWarning)
    }
    pub fn blocks_attribution(&self) -> bool {
        // Errors in javac's Annotate don't stop attribution.
        self.unresolved() && !self.recoverable && !self.annotation
    }

    pub(super) fn recover_missing_supertype(&mut self, offset: usize) -> bool {
        let site = match &self.problem {
            Problem::Missing {
                location: Location::InvisiblePackage(_, site, _),
                ..
            } => *site,
            _ => self.offset,
        };
        site == offset && self.recover_missing_type()
    }

    /// A missing member type of a resolved class: its simple name and the class.
    pub(super) fn missing_member(&self) -> Option<(&str, &str)> {
        match &self.problem {
            Problem::Missing {
                name,
                location: Location::Class(owner),
                ..
            } => Some((name, owner)),
            _ => None,
        }
    }

    pub(super) fn arity_at(&self, offset: usize) -> bool {
        self.offset == offset && matches!(self.problem, Problem::TypeArity(_))
    }

    pub(super) fn recover_missing_type(&mut self) -> bool {
        if self.annotation || !matches!(self.problem, Problem::Missing { .. }) {
            return false;
        }
        self.recoverable = true;
        true
    }

    pub(super) fn recover_union_alternative(&mut self) {
        self.recoverable = self.phase == Phase::Body
            && !self.annotation
            && matches!(self.problem, Problem::Missing { .. });
    }

    pub fn unresolved(&self) -> bool {
        matches!(
            self.problem,
            Problem::Missing { .. }
                | Problem::Ambiguous(..)
                | Problem::BadClass(_)
                | Problem::RestrictedReference {
                    missing_type: true,
                    ..
                }
                | Problem::Inaccessible {
                    unresolved: true,
                    ..
                }
        )
    }

    pub(super) fn invalid_type_tree(&self) -> bool {
        self.invalid_qualifier
            || matches!(
                self.problem,
                Problem::TypeArity(_)
                    | Problem::NonStaticMember(_)
                    | Problem::InvalidTypeUse(
                        DeclarationError::ClassRequired(_)
                            | DeclarationError::InvalidSupertype(_)
                            | DeclarationError::ReferenceBoundRequired(_)
                            | DeclarationError::InterfaceExpected
                    )
            )
    }

    pub(super) fn is_annotation(&self) -> bool {
        self.annotation
    }

    pub(crate) fn ambiguous_type(&self) -> bool {
        matches!(self.problem, Problem::Ambiguous(..))
    }

    pub(super) fn recover_local_type(&mut self, end: usize) -> bool {
        if self.phase == Phase::Body
            && !self.annotation
            && (self.invalid_type_tree()
                || self.offset < end
                    && matches!(
                        self.problem,
                        Problem::RestrictedReference { .. } | Problem::Missing { .. }
                    ))
        {
            self.recoverable = true;
            return true;
        }
        false
    }

    /// A resolved type that javac's Attr turns into an error type: invalid type arguments or a
    /// private class. Qualified access is only known after `resolve_access`.
    pub(super) fn erroneous_resolved_type(&self) -> bool {
        !self.annotation
            && (self.invalid_type_tree() || matches!(self.problem, Problem::Inaccessible { .. }))
    }

    pub(super) fn is_primitive_argument(&self, offset: usize) -> bool {
        self.offset == offset && matches!(self.problem, Problem::NonReferenceArgument(_))
    }

    /// A type in the declaration itself is missing, beyond any missing annotation.
    pub(super) fn erroneous_type(&self) -> bool {
        !self.annotation
            && (self.unresolved()
                || self.invalid_type_tree()
                || matches!(self.problem, Problem::NonReferenceArgument(_)))
    }

    /// javac looks up declaration annotations in `Annotate` and signature type annotations with
    /// their type.
    pub(super) fn mark_annotation(&mut self, declaration: bool) {
        self.annotation = true;
        if declaration && self.phase == Phase::Declaration {
            self.phase = Phase::Annotation;
        }
    }

    /// Look up a class's own annotations in its header.
    pub(super) fn enter_header(&mut self, class: usize) {
        if self.phase == Phase::Annotation {
            self.phase = Phase::Declaration;
        }
        self.class = class;
    }

    pub fn diagnostic(&self, classes: &Classes, raw: bool) -> Result<Option<String>> {
        self.render(classes, raw, self.report_bad_source(classes))
    }

    fn report_bad_source(&self, classes: &Classes) -> bool {
        matches!(&self.problem, Problem::Missing { location: Location::BadSource { binary, .. }, .. } if classes.bad_sources[binary].report())
    }

    pub fn keyed_diagnostic(
        &self,
        classes: &Classes,
        raw: bool,
        track: bool,
    ) -> Result<Option<crate::diagnostics::keys::Message>> {
        let bad_source = self.report_bad_source(classes);
        let Some(text) = self.render(classes, raw, bad_source)? else {
            return Ok(None);
        };
        let mut message = crate::diagnostics::keys::Message::from(text);
        if track {
            let raw_message = if raw {
                None
            } else {
                self.render(classes, true, bad_source)?
            };
            message.key = crate::diagnostics::keys::Message::raw_key(
                raw_message.as_deref().unwrap_or(&message.text),
            )
            .map(Into::into);
        }
        Ok(Some(message))
    }

    fn render(&self, classes: &Classes, raw: bool, bad_source: bool) -> Result<Option<String>> {
        let (absent, location, context) = match &self.problem {
            Problem::NonReferenceArgument(ty) => {
                let required = frag!(raw, "compiler.misc.type.req.ref");
                return Ok(Some(diag!(raw, "compiler.err.type.found.req", ty, required)));
            }
            Problem::InvalidTypeUse(error) => return Ok(Some(error.message(raw))),
            Problem::TypeArity(error) => return Ok(Some(error.message(classes, raw))),
            Problem::SupertypeKind(error) => return Ok(Some(error.message(classes, raw))),
            Problem::Missing {
                name,
                location: Location::BadSource { binary, repeat },
                context,
            } => {
                let file = &classes.bad_sources[binary];
                if bad_source {
                    return Ok(Some(file.message(binary, raw)));
                }
                let Some(location) = repeat else {
                    return Ok(None);
                };
                (name, location.as_ref(), context)
            }
            Problem::Missing {
                name,
                location,
                context,
            } => (name, location, context),
            Problem::Ambiguous(name, [first, other]) => {
                return imports::ambiguous_type_message(classes, name, first, other, raw).map(Some);
            }
            Problem::NonStaticMember(class) => {
                use crate::diagnostics::names;
                let name = if raw {
                    names::raw_symbol(classes, class)
                } else {
                    names::SimpleNames::new(true).display_symbol(classes, class)
                };
                let kind = messages::kind(raw, "class");
                return Ok(Some(diag!(raw, "compiler.err.non-static.cant.be.ref", kind, name)));
            }
            Problem::BadClass(name) => {
                return Ok(Some(classes.bad_class_message(name, raw)));
            }
            Problem::DuplicateVariable {
                name,
                owner,
                method,
            } => {
                let class = classes.get(owner)?;
                let class_symbol = || crate::diagnostics::variable_owner(classes, class, raw);
                let (kind, symbol) = match method {
                    Some((m, previous)) => {
                        if !classes.resolved_type(previous)? {
                            return Ok(None);
                        }
                        if m == "<init>" {
                            ("constructor", class_symbol().1)
                        } else {
                            ("method", m.clone())
                        }
                    }
                    None => {
                        let prior = classes.entered_field(class, name, Some(self.offset))?;
                        let current = class.fields.iter().find(|f| f.offset == Some(self.offset));
                        for field in prior.into_iter().chain(current) {
                            if !classes.resolved_type(&field.ty)? {
                                return Ok(None);
                            }
                        }
                        class_symbol()
                    }
                };
                return Ok(Some(crate::diagnostics::duplicate_variable(
                    name, kind, &symbol, None, raw,
                )));
            }
            Problem::DuplicateRecordMember {
                name,
                owner,
                accessor,
            } => {
                let class = classes.get(owner)?;
                let (kind, symbol) = crate::diagnostics::variable_owner(classes, class, raw);
                let (member_kind, member) = if *accessor {
                    ("method", format!("{name}()"))
                } else {
                    ("record.component", name.clone())
                };
                return Ok(Some(diag!(
                    raw,
                    "compiler.err.already.defined",
                    messages::kind(raw, member_kind),
                    member,
                    messages::kind(raw, kind),
                    symbol
                )));
            }
            Problem::DuplicateTypeParameter {
                name,
                owner,
                method,
            } => {
                let class = classes.get(owner)?;
                let class_name = || {
                    if raw {
                        TypePrinter::new(classes).class_name(owner)
                    } else {
                        crate::diagnostics::names::SimpleNames::default().display(classes, owner)
                    }
                };
                let member = if *method {
                    class.methods.iter().find(|m| {
                        m.source_span
                            .as_deref()
                            .is_some_and(|s| s.start <= self.offset && self.offset < s.name)
                    })
                } else {
                    None
                };
                let (kind, owner) = match member {
                    Some(m) if m.name == "<init>" => ("constructor", class_name()),
                    Some(m) => ("method", m.name.clone()),
                    None => (class.diagnostic_kind(), class_name()),
                };
                return Ok(Some(diag!(
                    raw,
                    "compiler.err.already.defined",
                    messages::kind(raw, "type.variable"),
                    name,
                    messages::kind(raw, kind),
                    owner
                )));
            }
            Problem::Receiver(receiver) => return Ok(Some(receiver.message(classes, raw))),
            Problem::YieldWarning => {
                return Ok(Some(
                    crate::lint::ParseWarning::YieldReference
                        .message(raw)
                        .into(),
                ));
            }
            Problem::RestrictedReference { name, .. } => {
                return Ok(Some(diag!(raw, "compiler.err.illegal.ref.to.restricted.type", name)));
            }
            Problem::Inaccessible { class, .. } => {
                return super::imports::access_message(classes, class, raw).map(Some);
            }
            Problem::PackageClash(package) => {
                let name = package.replace('/', ".");
                return Ok(Some(crate::messages::diag!(raw, "compiler.err.pkg.clashes.with.class.of.same.name", name)));
            }
            Problem::ClassClash { class, kind } => {
                let name = class.replace('/', ".");
                let kind = messages::kind(raw, kind);
                return Ok(Some(diag!(raw, "compiler.err.clash.with.pkg.of.same.name", kind, name)));
            }
            Problem::Access { .. } => unreachable!("access is checked in resolve_access"),
        };
        Self::missing_message(absent, location, context, classes, raw).map(Some)
    }

    fn missing_message(
        absent: &str,
        location: &Location,
        context: &[String],
        classes: &Classes,
        raw: bool,
    ) -> Result<String> {
        // Include the owner's type arguments when disambiguating short names.
        let rich = !raw && classes.simple_names().is_none();
        let print = |ty: &Type| {
            let mut printer = TypePrinter::new(classes);
            if rich {
                let mut names = crate::diagnostics::names::SimpleNames::new(true);
                names.add(classes, ty);
                printer.plain().names(&names).print(ty)
            } else {
                printer.print(ty)
            }
        };
        let (kind, owner) = match location {
            Location::BinaryName {
                binary,
                from,
                through,
            } => {
                if let Some(class) = classes.find(binary)?
                    && (through.is_some() && class.flags & PUBLIC == 0
                        || !accessible(classes, class, context, from)?)
                {
                    return super::imports::access_message(classes, binary, raw);
                }
                if let Some(owner) = through {
                    return Ok(super::imports::access_through_message(
                        classes, binary, owner, raw,
                    ));
                }
                return package_message(classes, package_of(binary), absent, raw);
            }
            Location::Package(package) => return package_message(classes, package, absent, raw),
            Location::InvisiblePackage(package, ..) => {
                return match classes.invisible_import(package, raw)? {
                    Some(message) => Ok(message),
                    None => package_message(classes, package, absent, raw),
                };
            }
            Location::StaticVariable => {
                return Ok(crate::diagnostics::static_type_variable(absent, raw));
            }
            Location::Record(name) => {
                let owner = if let Some(class) = classes.find(name)? {
                    match classes.plain_from_raw() {
                        true => crate::diagnostics::declared_type(classes, class),
                        false => print(&class.declaration_type()),
                    }
                } else {
                    classes.display_name(name, raw)
                };
                ("class", Some(owner))
            }
            Location::Enclosing(None) => ("class", None),
            location => {
                let (binary, ty) = match location {
                    Location::Enclosing(Some(ty)) => (ty.class_name().unwrap(), Some(ty)),
                    Location::Class(name) => (std::borrow::Cow::Borrowed(name.as_str()), None),
                    _ => unreachable!(),
                };
                let class = classes.find(&binary)?;
                let flags = class.map_or(0, |c| c.flags);
                let kind = if flags & ANNOTATION != 0 {
                    "annotation"
                } else if flags & INTERFACE != 0 {
                    "interface"
                } else {
                    "class"
                };
                let owner =
                    if flags & SYNTHETIC != 0 && class.is_some_and(|c| c.enclosing.is_none()) {
                        Some(String::new())
                    } else if class.is_some_and(|c| c.anonymous.is_some()) {
                        None
                    } else if let Some(local) = class.and_then(|c| c.local.as_ref()) {
                        Some(local.name.clone())
                    } else {
                        Some(ty.map_or_else(
                            || {
                                let printer = TypePrinter::new(classes);
                                if rich { printer.simple() } else { printer }.class_name(&binary)
                            },
                            |ty| match class.filter(|_| classes.plain_from_raw()) {
                                Some(class) => crate::diagnostics::notes::within(
                                    crate::diagnostics::where_clauses::Declaration(class, None),
                                    || print(ty),
                                ),
                                None => print(ty),
                            },
                        ))
                    };
                (kind, owner)
            }
        };
        Ok(match (raw, owner) {
            (true, Some(owner)) => format!(
                "compiler.err.cant.resolve.location: kindname.class, {absent}, , , (compiler.misc.location: kindname.{kind}, {owner}, null)"
            ),
            (true, None) => format!("compiler.err.cant.resolve: kindname.class, {absent}, , "),
            (false, Some(owner)) => {
                crate::diagnostics::missing_symbol("class", absent, Some((kind, &owner)))
            }
            (false, None) => crate::diagnostics::missing_symbol("class", absent, None),
        })
    }
}

impl Imports {
    pub(crate) fn bad_source<'a>(
        &self,
        files: &'a HashMap<String, crate::classpath::BadSource>,
        package: &str,
        name: &str,
        import: bool,
    ) -> Option<(&'a str, usize, bool)> {
        if files.is_empty() {
            return None;
        }
        let first = name.split('/').next()?;
        if !import {
            let imported_packages = self
                .file
                .on_demand
                .iter()
                .filter_map(|import| match import {
                    OnDemand::Package(p) => Some(p.as_str()),
                    _ => None,
                });
            for prefix in std::iter::once(package)
                .chain(imported_packages)
                .chain(["java/lang"])
            {
                let binary = if prefix.is_empty() {
                    first.into()
                } else {
                    format!("{prefix}/{first}")
                };
                if let Some((key, _)) = files.get_key_value(&binary) {
                    return Some((key, 0, prefix != package));
                }
            }
        }
        for (segment, end) in name
            .match_indices('/')
            .map(|(i, _)| i)
            .chain([name.len()])
            .enumerate()
        {
            if segment > 0
                && let Some((key, _)) = files.get_key_value(&name[..end])
            {
                return Some((key, segment, false));
            }
        }
        None
    }
}

impl Parser<'_> {
    /// `Imports::resolve_qualified`, remembering simple names outside local and anonymous classes.
    fn resolve_type_name(
        &mut self,
        name: &str,
        qualifiers: Option<&mut Vec<String>>,
    ) -> std::result::Result<(String, bool), TypeLookupError> {
        let package = self.package.trim_end_matches('/');
        let phase = self.import_phase();
        let owners = &self.imports.lexical_owners;
        let owner = owners.last().map_or("", String::as_str);
        let (attr, depth) = (phase == ImportPhase::Attr, owners.len());
        let mut slot = None;
        if let Some(memo) = self.type_memo.as_mut()
            && self.imports.local_types.is_empty()
            && !name.contains('/')
        {
            if memo.package != package {
                memo.package = package.to_owned();
                memo.owners.clear();
                memo.names.clear();
            }
            if memo.owners.get(memo.owner).is_none_or(|(o, _)| o != owner) {
                memo.owner = match memo.owners.iter().position(|(o, _)| o == owner) {
                    Some(i) => i,
                    None => {
                        // Classes in local and anonymous classes appear during parsing.
                        let fixed = !owner
                            .as_bytes()
                            .windows(2)
                            .any(|w| w[0] == b'$' && w[1].is_ascii_digit());
                        memo.owners.push((owner.to_owned(), fixed));
                        memo.owners.len() - 1
                    }
                };
            }
            if memo.owners[memo.owner].1 {
                let mut hasher = crate::hash::FxHasher::default();
                std::hash::Hash::hash(&(attr, depth, memo.owner, name), &mut hasher);
                let hash = std::hash::Hasher::finish(&hasher);
                match memo.names.get(&hash) {
                    Some(e)
                        if e.attr == attr
                            && e.depth == depth
                            && e.owner == memo.owner
                            && *e.name == *name =>
                    {
                        return Ok(e.resolved.clone());
                    }
                    Some(_) => {}
                    None => slot = Some((memo, hash)),
                }
            }
        }
        let resolved =
            self.imports
                .resolve_qualified(package, name, self.lookup, qualifiers, phase)?;
        if let Some((memo, hash)) = slot {
            let owner = memo.owner;
            memo.names.insert(
                hash,
                crate::syntax::parser::MemoEntry {
                    attr,
                    depth,
                    owner,
                    name: name.into(),
                    resolved: resolved.clone(),
                },
            );
        }
        Ok(resolved)
    }

    pub(super) fn named_type(
        &mut self,
        start: usize,
        name: &str,
        dots: &[usize],
        qualifiers: Option<&mut Vec<String>>,
    ) -> Result<String> {
        let (binary, found) = match self.resolve_type_name(name, qualifiers) {
            Ok(resolved) => resolved,
            Err(TypeLookupError::Ambiguous(simple, candidates)) => {
                let binary = candidates[0].clone();
                // A selected member type is reported at its dot.
                let site = match name.split('/').position(|part| part == simple) {
                    None | Some(0) => start,
                    Some(i) => dots.get(i - 1).copied().unwrap_or(start + 2 * i - 1),
                };
                self.record_enter_issue(
                    self.words[site].0,
                    Problem::Ambiguous(simple, candidates),
                );
                return Ok(binary);
            }
            Err(TypeLookupError::Other(error)) => return Err(error),
        };
        if found && self.import_phase() == ImportPhase::Enter {
            let class = self.class_order.last().copied().unwrap_or(0);
            self.checks
                .signature_refs
                .push((class, self.words[start].0, binary.clone()));
        }
        if found {
            let site = dots
                .last()
                .copied()
                .unwrap_or_else(|| self.pos.saturating_sub(2).max(start));
            self.warnings.use_type(&binary, self.words[site].0);
            let known = (!name.contains('/')).then_some(binary.as_str());
            self.qualified_access(start, name, dots, known, true)?;
        } else {
            self.missing_type(start, name, false, dots)?;
        }
        Ok(binary)
    }

    /// Records classes in a qualified type name for the access check (`resolve_access`).
    pub(super) fn qualified_access(
        &mut self,
        start: usize,
        name: &str,
        dots: &[usize],
        known: Option<&str>,
        record_uses: bool,
    ) -> Result<()> {
        let mut candidates = vec![];
        let mut restricted = None;
        let last = name.split('/').count() - 1;
        let mut owner: Option<String> = None;
        let mut package = String::new();
        for (i, segment) in name.split('/').enumerate() {
            let binary = match &owner {
                Some(owner) => (self.lookup.member)(owner, segment)?,
                None if i == 0 => Some(match known {
                    Some(binary) => binary.to_owned(),
                    None => self.qualified(segment)?,
                }),
                None => Some(format!("{package}/{segment}")),
            };
            let flags = match &binary {
                Some(binary) if i > 0 && owner.is_none() => self.lookup.qualified_type_flags(
                    self.package.trim_end_matches('/'),
                    binary,
                    name,
                    false,
                )?,
                Some(binary) => (self.lookup.flags)(binary)?.or_else(|| {
                    (i == 0 && self.imports.local_types.iter().any(|t| t.binary == *binary))
                        .then_some(0)
                }),
                None => None,
            };
            let (Some(binary), Some(flags)) = (binary, flags) else {
                if owner.is_some() {
                    break;
                }
                if i > 0 {
                    package.push('/');
                }
                package.push_str(segment);
                continue;
            };
            let site = match i {
                0 => start,
                _ => dots.get(i - 1).copied().unwrap_or(start + 2 * i - 1),
            };
            if self.bad_binary(site, &binary) {
                break;
            }
            if i > 0 && flags & PUBLIC == 0 {
                candidates.push((self.words[site].0, binary.clone()));
            }
            if segment == "yield" && self.release < 14 {
                self.record_enter_issue(self.words[site].0, Problem::YieldWarning);
            }
            if restricted.is_none() && super::restricted_reference(segment, self.release) {
                restricted = Some((self.words[site].0, segment.to_owned()));
            }
            // javac's Attr checks each selected type of a qualified name (deprecation, preview).
            if record_uses && i < last {
                self.warnings.use_type(&binary, self.words[site].0);
            }
            owner = Some(binary);
        }
        self.record_access(self.words[start].0, candidates);
        if let Some((offset, name)) = restricted {
            self.record_enter_issue(
                offset,
                Problem::RestrictedReference {
                    name,
                    missing_type: true,
                },
            );
        }
        Ok(())
    }

    /// Like `qualified_access`, for a member type selected after type arguments (`G<T>.Inner`).
    pub(super) fn member_access(&mut self, dot: usize, binary: &str) -> Result<()> {
        if (self.lookup.flags)(binary)?.is_some_and(|f| f & PUBLIC == 0) {
            self.record_access(dot, vec![(dot, binary.to_owned())]);
        }
        Ok(())
    }

    fn record_access(&mut self, offset: usize, classes: Vec<(usize, String)>) {
        if classes.is_empty() {
            return;
        }
        let problem = Problem::Access {
            classes,
            context: self.imports.lexical_owners.clone(),
            package: self.package.trim_end_matches('/').to_owned(),
        };
        self.record_enter_issue(offset, problem);
    }

    pub(super) fn missing_member_type(&mut self, offset: usize, name: &str, qualifier: &Type) {
        let location = Location::Enclosing(Some(qualifier.clone()));
        let context = self.imports.lexical_owners.clone();
        self.record_missing_type(offset, name, location, context);
    }

    pub(super) fn missing_annotated_qualifier(
        &mut self,
        start: usize,
        name: &str,
        dots: &[usize],
    ) -> Result<()> {
        let from = self.checks.enter_issues.len();
        self.missing_type(start, name, false, dots)?;
        for issue in &mut self.checks.enter_issues[from..] {
            issue.invalid_qualifier = true;
            issue.recover_missing_type();
        }
        Ok(())
    }

    pub(super) fn missing_type(
        &mut self,
        start: usize,
        name: &str,
        import: bool,
        dots: &[usize],
    ) -> Result<()> {
        let mut offset = self.words[start].0;
        // javac's `Resolve.checkRestrictedType`.
        if !import && name == "var" && super::restricted_reference(name, self.release) {
            self.record_enter_issue(
                offset,
                Problem::RestrictedReference {
                    name: name.into(),
                    missing_type: true,
                },
            );
            return Ok(());
        }
        let mut simple = name;
        fn declares(owner: &Type, name: &str) -> bool {
            match owner {
                Type::Parameterized(_, args) => args
                    .iter()
                    .any(|a| matches!(a, Type::Variable(n, _) if **n == *name)),
                Type::Member(outer, inner) => declares(outer, name) || declares(inner, name),
                _ => false,
            }
        }
        let mut location = Location::Enclosing(self.generic_owners.last().cloned());
        if !import
            && (self.generic_owners.iter().any(|o| declares(o, name))
                || self.static_type_variables.iter().any(|v| v == name))
        {
            location = Location::StaticVariable;
        } else if let Some((package, last)) = name.rsplit_once('/') {
            simple = last;
            location = Location::Package(package.into());
            for (i, (slash, _)) in name.match_indices('/').enumerate() {
                let dot = dots.get(i).copied().unwrap_or(start + 2 * i + 1);
                offset = self.words[dot].0;
                let prefix = &name[..slash];
                let (owner, visible) = if import {
                    Imports::binary_name(
                        self.package.trim_end_matches('/'),
                        prefix,
                        self.lookup,
                        None,
                    )?
                } else {
                    self.imports.resolve_qualified(
                        self.package.trim_end_matches('/'),
                        prefix,
                        self.lookup,
                        None,
                        self.import_phase(),
                    )?
                };
                if visible
                    && owner == prefix
                    && prefix.contains('/')
                    && self
                        .lookup
                        .qualified_type_flags(
                            self.package.trim_end_matches('/'),
                            prefix,
                            name,
                            false,
                        )?
                        .is_none()
                {
                    continue;
                }
                if visible || (!import && self.imports.contains_local(&owner)) {
                    let rest = &name[slash + 1..];
                    let next = rest.split('/').next().unwrap();
                    let member = if import {
                        self.lookup.import_member()
                    } else {
                        self.lookup.member
                    };
                    if member(&owner, next)?.is_none() {
                        let site = match i {
                            0 => start,
                            _ => dots.get(i - 1).copied().unwrap_or(start + 2 * i - 1),
                        };
                        if self.bad_binary(site, &owner) {
                            return Ok(());
                        }
                        simple = next;
                        location = Location::Class(owner);
                        break;
                    }
                }
            }
        }
        if matches!(location, Location::Package(_)) {
            let class =
                |n: &str| Ok((self.lookup.package_type)(n, PackageLookup::Simple)?.is_some());
            if let Some(i) = invisible_package(name, self.lookup.check_package, &class)? {
                // javac reports the package, at its last name.
                let site = match i {
                    0 => start,
                    _ => dots.get(i - 1).copied().unwrap_or(start + 2 * i - 1),
                };
                let package = name.match_indices('/').nth(i).map_or(name, |(at, _)| &name[..at]);
                let class = name.get(package.len() + 1..).unwrap_or_default().to_owned();
                let location = Location::InvisiblePackage(package.into(), offset, class);
                self.record_missing_type(self.words[site].0, simple, location, vec![]);
                return Ok(());
            }
        }
        if matches!(location, Location::Package(_)) && name.contains('$') {
            let mut owners = Vec::new();
            let direct_member = |owner: &str, part: &str| {
                Ok((self.lookup.member)(owner, part)?.filter(|member| {
                    member
                        .strip_prefix(owner)
                        .and_then(|tail| tail.strip_prefix('$'))
                        == Some(part)
                }))
            };
            let candidate =
                Imports::package_path(name, &direct_member, Some(&mut owners), |prefix| {
                    Ok(prefix
                        .rsplit_once('/')
                        .is_some_and(|(_, n)| n.contains('$'))
                        && (self.lookup.flags)(prefix)?.is_some()
                        && (self.lookup.package_type)(prefix, PackageLookup::Qualified)?.is_none())
                })?;
            if let Some(binary) = candidate {
                location = Location::BinaryName {
                    binary,
                    from: self.package.trim_end_matches('/').into(),
                    through: owners.pop(),
                };
            }
        }
        if matches!(location, Location::Package(_) | Location::Enclosing(_))
            && let Some((binary, segment, wildcard)) = self.imports.bad_source(
                self.lookup.bad_sources,
                self.package.trim_end_matches('/'),
                name,
                import,
            )
        {
            let site = if segment == 0 {
                start
            } else {
                dots.get(segment - 1)
                    .copied()
                    .unwrap_or(start + 2 * segment - 1)
            };
            offset = self.words[site].0;
            location = Location::BadSource {
                binary: binary.into(),
                repeat: wildcard.then(|| Box::new(location)),
            };
        }
        let context = if matches!(
            location,
            Location::Enclosing(_) | Location::BinaryName { .. } | Location::Class(_)
        ) {
            self.imports.lexical_owners.clone()
        } else {
            vec![]
        };
        // javac's `Resolve.checkRestrictedType` replaces a missing simple type `var` or `yield`.
        if matches!(location, Location::Enclosing(_))
            && super::restricted_reference(name, self.release)
        {
            self.record_enter_issue(
                offset,
                Problem::RestrictedReference {
                    name: name.into(),
                    missing_type: true,
                },
            );
            return Ok(());
        }
        self.record_missing_type(offset, simple, location, context);
        Ok(())
    }

    pub(super) fn record_missing_type(
        &mut self,
        offset: usize,
        simple: &str,
        location: Location,
        context: Vec<String>,
    ) {
        let name = simple.into();
        self.record_enter_issue(
            offset,
            Problem::Missing {
                name,
                location,
                context,
            },
        );
    }

    pub(super) fn bad_binary(&mut self, site: usize, binary: &str) -> bool {
        if !(self.lookup.bad_class)(binary) {
            return false;
        }
        self.record_enter_issue(self.words[site].0, Problem::BadClass(binary.to_owned()));
        true
    }

    pub(super) fn restricted_yield_reference(&mut self, offset: usize, missing_type: bool) {
        if self.release < 14 {
            self.warn_yield_reference(offset);
        } else {
            self.record_enter_issue(
                offset,
                Problem::RestrictedReference {
                    name: "yield".into(),
                    missing_type,
                },
            );
        }
    }

    pub(super) fn warn_yield_reference(&mut self, offset: usize) {
        self.record_enter_issue(offset, Problem::YieldWarning);
    }

    pub(super) fn duplicate_field(&mut self, offset: usize, name: &str, class: &mut Class) {
        if let Some(sites) = &mut class.hierarchy_sites {
            sites.duplicate_fields = true;
        }
        self.duplicate_variable(offset, name, &class.name, None);
    }

    pub(super) fn duplicate_variable(
        &mut self,
        offset: usize,
        name: &str,
        owner: &str,
        method: Option<(&str, &Type)>,
    ) {
        self.record_enter_issue(
            offset,
            Problem::DuplicateVariable {
                name: name.into(),
                owner: owner.into(),
                method: method.map(|(name, previous)| (name.to_owned(), previous.clone())),
            },
        );
    }

    pub(super) fn duplicate_record_member(
        &mut self,
        offset: usize,
        name: &str,
        owner: &str,
        accessor: bool,
    ) {
        self.record_enter_issue(
            offset,
            Problem::DuplicateRecordMember {
                name: name.to_owned(),
                owner: owner.to_owned(),
                accessor,
            },
        );
    }

    pub(super) fn duplicate_type_parameter(
        &mut self,
        offset: usize,
        name: &str,
        owner: &str,
        method: bool,
    ) {
        self.record_enter_issue(
            offset,
            Problem::DuplicateTypeParameter {
                name: name.to_owned(),
                owner: owner.to_owned(),
                method,
            },
        );
    }

    pub(super) fn class_clash_issue(&mut self, offset: usize, class: String, kind: &'static str) {
        self.record_enter_issue(offset, Problem::ClassClash { class, kind });
    }

    pub(super) fn package_issue(&mut self, offset: usize, package: String) {
        self.record_enter_issue(offset, Problem::PackageClash(package));
    }

    pub(super) fn receiver_issue(&mut self, offset: usize, receiver: Receiver) {
        self.record_enter_issue(offset, Problem::Receiver(receiver));
    }

    fn import_phase(&self) -> ImportPhase {
        if self.enclosing_method.is_some() || self.attribution_depth() > 0 {
            ImportPhase::Attr
        } else {
            ImportPhase::Enter
        }
    }

    pub(super) fn private_variable_member(&mut self, offset: usize, class: &str) {
        self.record_enter_issue(
            offset,
            Problem::Inaccessible {
                class: class.to_owned(),
                unresolved: false,
            },
        );
    }

    pub(super) fn reference_argument(&mut self, offset: usize, ty: Type) -> Type {
        if ty.reference() {
            return ty;
        }
        self.record_enter_issue(
            offset,
            Problem::NonReferenceArgument((self.lookup.print_type)(&ty)),
        );
        Type::Object("java/lang/Object".into())
    }

    pub(super) fn invalid_type_use(&mut self, offset: usize, error: DeclarationError) {
        self.record_enter_issue(offset, Problem::InvalidTypeUse(error));
    }

    pub(super) fn non_static_member(&mut self, offset: usize, binary: String) {
        // Its type arguments apply to an error type.
        let issues = &mut self.checks.enter_issues;
        issues.pop_if(|i| i.offset > offset && matches!(i.problem, Problem::TypeArity(_)));
        self.record_enter_issue(offset, Problem::NonStaticMember(binary));
    }

    pub(super) fn invalid_variable_application(&mut self, offset: usize, base: &str) -> bool {
        let Some(name) = base.strip_prefix('T').and_then(|s| s.strip_suffix(';')) else {
            return false;
        };
        self.invalid_type_use(offset, DeclarationError::ClassRequired(name.to_owned()));
        true
    }

    pub(super) fn erroneous_supertype(
        &mut self,
        ty: &Type,
        offset: usize,
        first_issue: usize,
        interface: bool,
    ) -> Result<bool> {
        // A failed selection on a type variable has Object as recovery
        // type. It is not a superclass to check or use in a constructor.
        if matches!(ty, Type::Object(name) if &**name == "java/lang/Object")
            && self.checks.enter_issues[first_issue..].iter().any(|issue| {
                matches!(issue.problem, Problem::InvalidTypeUse(DeclarationError::TypeVariableDereference))
            })
        {
            return Ok(true);
        }
        let issues = &self.checks.enter_issues[first_issue..];
        let invalid = issues.iter().any(EnterIssue::invalid_type_tree);
        if !invalid && !issues.iter().any(|i| i.offset > offset && i.unresolved()) {
            return Ok(false);
        }
        // If the qualifier failed, there is no member type to check.
        if self.checks.enter_issues[first_issue..].iter().any(|issue| {
            issue.offset < offset && matches!(issue.problem, Problem::TypeArity(_))
        }) {
            return Ok(true);
        }
        if let Some(name) = ty.declared_name()
            && let Some(flags) = (self.lookup.flags)(name)?
            && let Some(error) =
                crate::diagnostics::bounds::SupertypeKind::check(name, flags, interface)
        {
            self.record_enter_issue(offset, Problem::SupertypeKind(error));
            self.checks.enter_issues[first_issue..].rotate_right(1);
            return Ok(true);
        }
        Ok(invalid)
    }

    pub(super) fn check_arity(&mut self, ty: &mut Type, offset: Option<usize>) -> Result<bool> {
        if let (Some(offset), Type::Parameterized(name, args)) = (offset, &*ty)
            && let Some(expected) = (self.lookup.arity)(name)?
            && let Some(error) = TypeArity::check(name, expected, args.len())
        {
            self.record_enter_issue(offset, Problem::TypeArity(error));
            *ty = Type::Object(name.clone());
            return Ok(true);
        }
        Ok(false)
    }

    fn record_enter_issue(&mut self, offset: usize, problem: Problem) {
        let phase = if self.import_phase() == ImportPhase::Attr {
            Phase::Body
        } else if matches!(
            problem,
            Problem::DuplicateTypeParameter { method: false, .. }
        ) {
            Phase::Enter
        } else {
            Phase::Declaration
        };
        // javac enters a missing member type as an error type and goes on to attribute bodies.
        let recoverable = matches!(problem, Problem::Ambiguous(..) | Problem::NonStaticMember(_))
            || phase == Phase::Declaration
                && !self.in_supertype()
                && matches!(problem, Problem::Missing { .. })
            || phase == Phase::Body
                && !self.in_supertype()
                && matches!(&problem, Problem::Missing { location, .. } if
                self.in_local_class && self.enclosing_method.is_none()
                    || matches!(location, Location::Class(owner)
                        if self.imports.contains_local(owner)));
        let class = self.class_order.last().copied().unwrap_or(0);
        let member_enter = self
            .local_signatures
            .filter(|&(depth, _)| phase == Phase::Body && self.attribution_depth() == depth)
            .map(|(_, open)| open);
        self.checks.enter_issues.push(EnterIssue {
            offset,
            phase,
            anchor: None,
            member_enter,
            class,
            annotation: false,
            header_stage: HeaderStage::Base,
            from_import: false,
            recoverable,
            invalid_qualifier: false,
            problem,
        });
    }
}

impl Receiver {
    fn message(&self, classes: &Classes, raw: bool) -> String {
        let print = |ty: &Type| {
            let class = match ty {
                Type::Object(name) => classes.find(name).ok().flatten(),
                _ => None,
            };
            match class {
                Some(class) if class.anonymous.is_some() => {
                    let parent = classes.qualified_name(class.anonymous_parent());
                    crate::messages::diag!(raw, "compiler.misc.anonymous.class", parent)
                }
                _ => TypePrinter::new(classes).print(ty),
            }
        };
        match (self, raw) {
            (
                Self::Type {
                    constructor,
                    expected,
                    found,
                }
                | Self::Name {
                    constructor,
                    expected,
                    found,
                },
                _,
            ) => {
                let key = match (self, constructor) {
                    (Self::Type { .. }, false) => "compiler.err.incorrect.receiver.type",
                    (Self::Type { .. }, true) => "compiler.err.incorrect.constructor.receiver.type",
                    (_, false) => "compiler.err.incorrect.receiver.name",
                    (_, true) => "compiler.err.incorrect.constructor.receiver.name",
                };
                diag!(raw, key, print(expected), print(found))
            }
            (Self::StaticOuter, _) => {
                let variable = messages::kind(raw, "variable");
                diag!(raw, "compiler.err.non-static.cant.be.ref", variable, "this")
            }
            (Self::TopLevelConstructor, _) => diag!(raw, "compiler.err.receiver.parameter.not.applicable.constructor.toplevel.class"),
        }
    }
}
