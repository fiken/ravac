use super::*;

/// Where javac needs a missing class to check what `class` inherits from class files.
pub(super) fn inherited_class(
    class: &Class,
    inherited: &[&Class],
    classes: &Classes<'_>,
) -> Result<Option<(usize, String)>> {
    let Some(sites) = &class.hierarchy_sites else { return Ok(None) };
    let named = |name: String| classes.missing_class_name(&name).to_owned();
    let binary = || inherited.iter().filter(|c| c.binary_on_class_path);
    // javac's `checkClassBounds` completes the type arguments of all supertypes.
    for owner in binary() {
        let Some(signature) = owner.signature.as_deref() else { continue };
        let mut rest = crate::signature::formals(signature).map_or(signature, |(_, rest)| rest);
        while !rest.is_empty()
            && let Some(parent) = crate::signature::read_placeholders(&mut rest)
        {
            for argument in parent.direct_arguments() {
                if let Some(name) = classes.missing_class_of(argument)? {
                    return Ok(Some((sites.declaration, named(name))));
                }
            }
        }
    }
    let mut overridden: Option<(usize, String)> = None;
    for owner in binary() {
        for prior in &owner.methods {
            if prior.flags & (STATIC | PRIVATE) != 0 || prior.name.starts_with('<') {
                continue;
            }
            let result = classes.missing_class_of(&prior.ret.erased())?;
            let mut exception = None;
            for name in &prior.exceptions {
                exception = exception.or(classes.missing_supertype_of(name)?);
            }
            if result.is_none() && exception.is_none() {
                continue;
            }
            let same = |m: &&Method| {
                m.name == prior.name
                    && m.params.len() == prior.params.len()
                    && (m.params.iter().zip(&prior.params)).all(|(a, b)| a.1.erased() == b.1.erased())
            };
            let Some(method) = class.methods.iter().find(same) else { continue };
            let Some(span) = method.source_span.as_deref() else { continue };
            let covariant = method.ret.reference() && method.ret.erased() != prior.ret.erased();
            let (site, name) = match (result.filter(|_| covariant), exception) {
                // `checkAllDefined` looks for the implementation of an abstract method.
                (Some(name), _)
                    if prior.flags & ABSTRACT != 0 && class.flags & (ABSTRACT | INTERFACE) == 0 =>
                {
                    return Ok(Some((sites.declaration, named(name))));
                }
                (Some(name), _) | (None, Some(name)) => (span.name, name),
                _ => continue,
            };
            if overridden.as_ref().is_none_or(|(first, _)| site < *first) {
                overridden = Some((site, named(name)));
            }
        }
    }
    Ok(overridden)
}
