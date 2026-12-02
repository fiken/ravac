use super::*;

pub(super) fn interfaces<'a>(
    class: &'a Class,
    supers: &[&'a Class],
    classes: &'a Classes<'_>,
) -> Result<Vec<&'a Class>> {
    fn visit<'a>(
        name: &str,
        classes: &'a Classes<'_>,
        active: &mut HashSet<String>,
        result: &mut Vec<&'a Class>,
    ) -> Result<()> {
        if active.contains(name) {
            return Err(format!("cyclic interface {name}"));
        }
        if result.iter().any(|c| c.name == name) {
            return Ok(());
        }
        let interface = classes.get(name)?;
        if interface.flags & INTERFACE == 0 {
            return Err(format!("{name} is not an interface"));
        }
        result.push(interface);
        active.insert(name.to_owned());
        for parent in &interface.interfaces {
            visit(parent, classes, active, result)?;
        }
        active.remove(name);
        Ok(())
    }

    let mut result = vec![];
    let mut active = HashSet::new();
    for owner in std::iter::once(class).chain(supers.iter().copied()) {
        for name in &owner.interfaces {
            visit(name, classes, &mut active, &mut result)?;
        }
    }
    Ok(result)
}

pub(super) fn check_implementations(
    class: &Class,
    supers: &[&Class],
    interfaces: &[&Class],
) -> Result<()> {
    if class.flags & ABSTRACT != 0 {
        return Ok(());
    }
    for owner in supers.iter().chain(interfaces) {
        for required in owner.methods.iter().filter(|m| m.flags & ABSTRACT != 0) {
            let signature = required.descriptor();
            let matches = |m: &&Method| m.name == required.name && m.descriptor() == signature;
            let declared = std::iter::once(class)
                .chain(supers.iter().copied())
                .flat_map(|c| &c.methods)
                .find(matches);
            let implemented = match declared {
                Some(m) => {
                    m.flags & (STATIC | PRIVATE | ABSTRACT) == 0
                        && (required.flags & PUBLIC == 0 || m.flags & PUBLIC != 0)
                }
                None => interfaces
                    .iter()
                    .flat_map(|i| &i.methods)
                    .filter(matches)
                    .any(|m| m.flags & (STATIC | PRIVATE | ABSTRACT) == 0),
            };
            if !implemented {
                return Err(format!(
                    "{} must implement {}.{}{}",
                    class.name, owner.name, required.name, signature
                ));
            }
        }
    }
    Ok(())
}
