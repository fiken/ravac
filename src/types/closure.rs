use super::*;

pub(crate) fn interfaces<'a>(
    class: &'a Class,
    supers: &[&'a Class],
    classes: &'a Classes<'_>,
) -> crate::classpath::HierarchyResult<Vec<&'a Class>> {
    Ok(interface_closure(class, supers, classes)?.0)
}

/// Preserve traversal order while indexing long hierarchies by binary name.
/// Most classes have only a handful of ancestors and need no extra allocation.
#[derive(Default)]
pub(crate) struct ClassOrder<'a> {
    classes: Vec<&'a Class>,
    names: HashSet<&'a str>,
}

impl<'a> ClassOrder<'a> {
    const INDEX_AT: usize = 12;

    pub(crate) fn contains(&self, name: &str) -> bool {
        if self.classes.len() < Self::INDEX_AT {
            self.classes.iter().any(|c| c.name == name)
        } else {
            self.names.contains(name)
        }
    }

    pub(crate) fn push(&mut self, class: &'a Class) {
        self.classes.push(class);
        if self.classes.len() == Self::INDEX_AT {
            self.names.extend(self.classes.iter().map(|c| c.name.as_str()));
        } else if self.classes.len() > Self::INDEX_AT {
            self.names.insert(&class.name);
        }
    }

    pub(crate) fn into_classes(self) -> Vec<&'a Class> {
        self.classes
    }
}

pub(crate) fn interface_closure<'a>(
    class: &'a Class,
    supers: &[&'a Class],
    classes: &'a Classes<'_>,
) -> crate::classpath::HierarchyResult<(Vec<&'a Class>, Option<usize>)> {
    fn visit<'a>(
        owner: &Class,
        name: &'a str,
        classes: &'a Classes<'_>,
        active: &mut HashSet<&'a str>,
        result: &mut ClassOrder<'a>,
    ) -> crate::classpath::HierarchyResult<()> {
        if active.contains(name) {
            return Err(format!("cyclic interface {name}").into());
        }
        if result.contains(name) {
            return Ok(());
        }
        let interface = classes.supertype(owner, name, true)?;
        // javac's TypeEnter drops a class named as an interface.
        if interface.flags & INTERFACE == 0 {
            return Ok(());
        }
        result.push(interface);
        active.insert(name);
        for parent in &interface.interfaces {
            visit(interface, parent, classes, active, result)?;
        }
        active.remove(name);
        Ok(())
    }

    let mut result = ClassOrder::default();
    let mut active = HashSet::default();
    let mut default_only = None;
    for owner in std::iter::once(class).chain(supers.iter().copied()) {
        if owner.flags & (ABSTRACT | INTERFACE | ENUM) == 0 {
            default_only.get_or_insert(result.classes.len());
        }
        for name in &owner.interfaces {
            visit(owner, name, classes, &mut active, &mut result)?;
        }
    }
    Ok((result.classes, default_only))
}

/// First occurrence of each class in javac's membersClosure order.
pub(crate) fn members_closure<'a>(classes: &'a Classes<'_>, class: &'a Class) -> Vec<&'a Class> {
    let mut out = vec![];
    let mut seen = HashSet::default();
    let mut pending = vec![class];
    let find = |name: &str| classes.find(name).ok().flatten();
    while let Some(c) = pending.pop() {
        if !seen.insert(c.name.as_str()) {
            continue;
        }
        out.push(c);
        pending.extend(c.interfaces.iter().filter_map(|i| find(i)));
        if let Some(parent) = c.parent.as_deref().and_then(find) {
            pending.push(parent);
        } else if c.flags & INTERFACE != 0
            && let Some(object) = find("java/lang/Object")
        {
            pending.push(object);
        }
    }
    out
}
