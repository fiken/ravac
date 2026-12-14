use super::*;

/// javac's `areDisjoint`: sealed hierarchies prove that no class is a subtype of both.
pub(crate) fn disjoint_classes(classes: &Classes<'_>, a: &Class, b: &Class) -> Result<bool> {
    disjoint_unseen(classes, a, b, &mut HashSet::default())
}

fn disjoint_unseen<'a>(
    classes: &'a Classes<'_>,
    a: &'a Class,
    b: &'a Class,
    seen: &mut HashSet<(&'a str, &'a str)>,
) -> Result<bool> {
    let interface = |c: &Class| c.flags & INTERFACE != 0;
    // javac 24 takes a pair that it meets again as not disjoint. An earlier javac compares it again,
    // and every answer before was that it is.
    if !seen.insert((&a.name, &b.name)) {
        return Ok(classes.compiler_level < 24);
    }
    // The class comes first.
    let (a, b) = match interface(a) && !interface(b) {
        true => (b, a),
        false => (a, b),
    };
    if classes.is_subtype(&a.name, &b.name)?
        || interface(a) == interface(b) && classes.is_subtype(&b.name, &a.name)?
    {
        return Ok(false);
    }
    if !interface(a) && !interface(b) && classes.compiler_level >= 23 {
        return Ok(true);
    }
    if !interface(a) && a.flags & FINAL != 0 {
        return Ok(true);
    }
    // Before Java 17 an enum with constant bodies is not sealed.
    if classes.source_level < 17 {
        return Ok(false);
    }
    let (children, other) = match (&a.sealing, &b.sealing) {
        (Sealing::Sealed(children), _) => (children, b),
        (_, Sealing::Sealed(children)) => (children, a),
        _ => return Ok(false),
    };
    for child in children {
        let child = classes.get(child)?;
        let (a, b) = match classes.compiler_level < 24 {
            true => (child, other),
            false => (other, child),
        };
        if !disjoint_unseen(classes, a, b, seen)? {
            return Ok(false);
        }
    }
    Ok(true)
}
