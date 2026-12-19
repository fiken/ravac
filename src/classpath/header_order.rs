use super::*;
use crate::syntax::{HeaderPart, HeaderReads, Source, SourceChecks};

pub(super) fn type_dependencies<'a>(ty: &'a Type, out: &mut Vec<&'a str>) {
    match ty {
        Type::Object(name) => out.push(name),
        Type::Parameterized(name, args) => {
            out.push(name);
            for arg in args {
                type_dependencies(arg, out);
            }
        }
        Type::Member(outer, inner) => {
            type_dependencies(outer, out);
            type_dependencies(inner, out);
        }
        Type::Array(t, _) | Type::Extends(t) | Type::Super(t) => type_dependencies(t, out),
        _ => {}
    }
}

#[derive(Default)]
pub(crate) struct HeaderUses {
    imports: Vec<String>,
    hierarchy: Vec<String>,
    superclass: Vec<String>,
    interfaces: Vec<String>,
    bounds: Vec<String>,
    components: Vec<String>,
    members: Vec<String>,
}

pub(crate) fn header_uses(
    source: &Source<'_>,
    lookup: &Lookup<'_>,
    target: &mut HashMap<String, HeaderUses>,
) {
    let mut checks = SourceChecks {
        header_reads: Some(HeaderReads::default()),
        ..Default::default()
    };
    let Ok(units) = source.parse(
        lookup,
        &|_, _, _| Ok(()),
        &Default::default(),
        &mut checks,
        false,
        &mut Default::default(),
        None,
        |_, _, _, _| {},
    ) else {
        return;
    };
    let reads = checks.header_reads.unwrap();
    for class in units {
        let Some(sites) = &class.hierarchy_sites else {
            continue;
        };
        let mut uses = HeaderUses::default();
        if let Some(enclosing) = &class.enclosing {
            uses.imports.push(enclosing.clone());
        } else {
            uses.imports.extend(reads.imports.iter().cloned());
        }
        for (name, site) in class
            .parent
            .iter()
            .zip(&sites.parent)
            .chain(class.interfaces.iter().zip(&sites.interfaces))
        {
            uses.hierarchy
                .extend(site.qualifiers.iter().map(|(q, _)| q.clone()));
            uses.hierarchy.push(name.clone());
        }
        let extend = |out: &mut Vec<String>, range: std::ops::Range<usize>| {
            out.extend(
                reads
                    .types
                    .range(range)
                    .flat_map(|(_, ns)| ns.iter().cloned()),
            );
        };
        for (i, range) in reads.bases.get(&class.name).into_iter().flatten() {
            extend(
                if *i == u16::MAX {
                    &mut uses.superclass
                } else {
                    &mut uses.interfaces
                },
                range.clone(),
            );
        }
        if let Some(permits) = reads.permits.get(&class.name) {
            uses.bounds.extend(permits.iter().cloned());
        }
        extend(&mut uses.bounds, sites.formals.clone());
        for range in reads.components.get(&class.name).into_iter().flatten() {
            extend(&mut uses.components, range.clone());
        }
        for range in reads.members.get(&class.name).into_iter().flatten() {
            extend(&mut uses.members, range.clone());
        }
        target.insert(class.name, uses);
    }
}

impl Classes<'_> {
    pub fn recursive_projections(&self, projections: &HashMap<String, Vec<String>>) -> bool {
        if projections.is_empty() {
            return false;
        }
        // A projection is recursive when the class and receiver share a strongly connected
        // component.
        let mut seen = HashSet::default();
        let mut reverse: HashMap<&str, Vec<&str>> = HashMap::default();
        let mut order = Vec::new();
        let mut stack = Vec::new();
        let mut deps = Vec::new();
        for root in projections.keys() {
            stack.push((root.as_str(), false));
            while let Some((name, finished)) = stack.pop() {
                if finished {
                    order.push(name);
                    continue;
                }
                if !seen.insert(name) {
                    continue;
                }
                stack.push((name, true));
                if let Some(class) = self.headers.get(name).and_then(|h| h.class.as_ref()) {
                    deps.extend(class.enclosing.as_deref());
                    deps.extend(class.parent.as_deref());
                    deps.extend(class.interfaces.iter().map(String::as_str));
                    if let Some(sites) = &class.hierarchy_sites {
                        for site in sites.parent.iter().chain(&sites.interfaces) {
                            if let Some(ty) = site.declared_type.as_deref() {
                                type_dependencies(ty, &mut deps);
                            }
                        }
                    }
                }
                if let Some(reads) = projections.get(name) {
                    deps.extend(reads.iter().map(String::as_str));
                }
                for dep in deps.drain(..).filter(|n| self.headers.contains_key(*n)) {
                    reverse.entry(dep).or_default().push(name);
                    stack.push((dep, false));
                }
            }
        }
        let mut component = HashMap::default();
        let mut pending = Vec::new();
        for root in order.into_iter().rev() {
            if component.contains_key(root) {
                continue;
            }
            pending.push(root);
            while let Some(name) = pending.pop() {
                if let std::collections::hash_map::Entry::Vacant(entry) = component.entry(name) {
                    entry.insert(root);
                    pending.extend(reverse.get(name).into_iter().flatten().copied());
                }
            }
        }
        projections.iter().any(|(name, reads)| {
            reads
                .iter()
                .any(|r| component.get(name.as_str()) == component.get(r.as_str()))
        })
    }

    pub fn order_headers(
        &mut self,
        files: &[Vec<Declaration>],
        mut uses: HashMap<String, HeaderUses>,
    ) {
        enum Step<'a> {
            Enter(&'a str),
            EndImports,
            Hierarchy(&'a str),
            EndHierarchy,
            Header(&'a str),
            Complete(&'a str, HeaderPart),
            EndHeaders,
            NextRecord,
            NextMembers,
        }
        // Partially parsed source files also need a publication order.
        for decl in files.iter().flatten() {
            if !uses.contains_key(&decl.name) {
                uses.insert(decl.name.clone(), HeaderUses::default());
            }
        }
        // javac completes a group of raw hierarchies before generic headers, followed by member
        // signatures.
        let mut imports = Vec::new();
        let mut active_imports = 0;
        let mut hierarchy = Vec::new();
        let mut records = Vec::new();
        let mut todo_records = Vec::new();
        let mut todo_members = Vec::new();
        let mut members = Vec::new();
        let mut reading_records = false;
        let mut reading_members = false;
        let mut active_hierarchy = 0usize;
        let mut active_headers = 0usize;
        let mut started = HashSet::default();
        let mut steps = Vec::new();
        let mut time = 0;
        for root in files.iter().flatten() {
            steps.push(Step::Enter(&root.name));
            while let Some(step) = steps.pop() {
                match step {
                    Step::Enter(name) => {
                        let Some(h) = uses.get(name) else { continue };
                        if !started.insert(name) {
                            continue;
                        };
                        active_imports += 1;
                        imports.push(name);
                        steps.push(Step::EndImports);
                        steps.extend(h.imports.iter().rev().map(|n| Step::Enter(n)));
                    }
                    Step::EndImports => {
                        active_imports -= 1;
                        if active_imports == 0 {
                            active_hierarchy += 1;
                            steps.push(Step::EndHierarchy);
                            steps.extend(imports.drain(..).rev().map(Step::Hierarchy));
                        }
                    }
                    Step::Hierarchy(name) => {
                        let h = &uses[name];
                        hierarchy.push(name);
                        steps.extend(h.hierarchy.iter().rev().map(|n| Step::Enter(n)));
                    }
                    Step::EndHierarchy => {
                        active_hierarchy -= 1;
                        if active_hierarchy == 0 {
                            active_headers += 1;
                            steps.push(Step::EndHeaders);
                            steps.extend(hierarchy.drain(..).rev().map(Step::Header));
                        }
                    }
                    Step::Header(name) => {
                        let h = &uses[name];
                        records.push(name);
                        steps.push(Step::Complete(name, HeaderPart::Bounds));
                        steps.extend(h.bounds.iter().rev().map(|n| Step::Enter(n)));
                        steps.push(Step::Complete(name, HeaderPart::Interfaces));
                        steps.extend(h.interfaces.iter().rev().map(|n| Step::Enter(n)));
                        steps.push(Step::Complete(name, HeaderPart::Superclass));
                        steps.extend(h.superclass.iter().rev().map(|n| Step::Enter(n)));
                    }
                    Step::Complete(name, part) => {
                        self.header_order.entry(name.into()).or_default()[part as usize] = time;
                        time += 1;
                    }
                    Step::EndHeaders => {
                        active_headers -= 1;
                        if active_headers == 0 {
                            todo_records.extend(records.drain(..).rev());
                            if !reading_records {
                                reading_records = true;
                                steps.push(Step::NextRecord);
                            }
                        }
                    }
                    Step::NextRecord => {
                        if let Some(name) = todo_records.pop() {
                            members.push(name);
                            steps.push(Step::NextRecord);
                            steps
                                .extend(uses[name].components.iter().rev().map(|n| Step::Enter(n)));
                        } else {
                            reading_records = false;
                            todo_members.extend(members.drain(..).rev());
                            if !reading_members {
                                reading_members = true;
                                steps.push(Step::NextMembers);
                            }
                        }
                    }
                    Step::NextMembers => {
                        if let Some(name) = todo_members.pop() {
                            steps.push(Step::NextMembers);
                            steps.extend(uses[name].members.iter().rev().map(|n| Step::Enter(n)));
                        } else {
                            reading_members = false;
                        }
                    }
                }
            }
        }
    }

    pub fn header_pending(&self, (entering, part): (&str, HeaderPart), receiver: &str) -> bool {
        self.header_order
            .get(entering)
            .zip(self.header_order.get(receiver))
            .is_some_and(|(start, done)| {
                done[HeaderPart::Superclass as usize] >= start[part as usize]
            })
    }
}
