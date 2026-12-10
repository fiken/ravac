use super::*;

pub(crate) fn interfaces<'a>(
    class: &'a Class,
    supers: &[&'a Class],
    classes: &'a Classes<'_>,
) -> crate::classpath::HierarchyResult<Vec<&'a Class>> {
    Ok(interface_closure(class, supers, classes)?.0)
}

pub(crate) fn interface_closure<'a>(
    class: &'a Class,
    supers: &[&'a Class],
    classes: &'a Classes<'_>,
) -> crate::classpath::HierarchyResult<(Vec<&'a Class>, Option<usize>)> {
    fn visit<'a>(
        owner: &Class,
        name: &str,
        classes: &'a Classes<'_>,
        active: &mut HashSet<String>,
        result: &mut Vec<&'a Class>,
    ) -> crate::classpath::HierarchyResult<()> {
        if active.contains(name) {
            return Err(format!("cyclic interface {name}").into());
        }
        if result.iter().any(|c| c.name == name) {
            return Ok(());
        }
        let interface = classes.supertype(owner, name, true)?;
        // javac's TypeEnter drops a class named as an interface.
        if interface.flags & INTERFACE == 0 {
            return Ok(());
        }
        result.push(interface);
        active.insert(name.to_owned());
        for parent in &interface.interfaces {
            visit(interface, parent, classes, active, result)?;
        }
        active.remove(name);
        Ok(())
    }

    let mut result = vec![];
    let mut active = HashSet::default();
    let mut default_only = None;
    for owner in std::iter::once(class).chain(supers.iter().copied()) {
        if owner.flags & (ABSTRACT | INTERFACE | ENUM) == 0 {
            default_only.get_or_insert(result.len());
        }
        for name in &owner.interfaces {
            visit(owner, name, classes, &mut active, &mut result)?;
        }
    }
    Ok((result, default_only))
}

/// The classes of javac's `membersClosure`: the class, its superclass's closure (`Object`'s for an
/// interface), then its interfaces' closures from last to first. Shared supertypes repeat.
pub(crate) fn members_closure<'a>(classes: &'a Classes<'_>, class: &'a Class) -> Vec<&'a Class> {
    fn visit<'a>(
        classes: &'a Classes<'_>,
        c: &'a Class,
        active: &mut Vec<&'a str>,
        out: &mut Vec<&'a Class>,
    ) {
        if active.contains(&c.name.as_str()) || active.len() > 64 {
            return;
        }
        active.push(&c.name);
        out.push(c);
        let find = |name: &str| classes.find(name).ok().flatten();
        if let Some(parent) = c.parent.as_deref().and_then(find) {
            visit(classes, parent, active, out);
        } else if c.flags & INTERFACE != 0
            && let Some(object) = find("java/lang/Object")
        {
            visit(classes, object, active, out);
        }
        for interface in c.interfaces.iter().rev().filter_map(|i| find(i)) {
            visit(classes, interface, active, out);
        }
        active.pop();
    }
    let mut out = vec![];
    visit(classes, class, &mut vec![], &mut out);
    out
}
