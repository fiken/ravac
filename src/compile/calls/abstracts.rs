use super::*;
use std::collections::BTreeMap;

#[derive(Clone, Copy)]
pub(super) enum AbstractArity {
    Both,
    Fixed,
    Variable,
}

#[derive(Default)]
pub(super) struct MethodGroups<'a> {
    pub(super) methods: Vec<Candidate<'a>>,
    pub(super) peers: BTreeMap<usize, Vec<Candidate<'a>>>,
}

impl<'a> MethodGroups<'a> {
    pub(super) fn declarations(self) -> impl Iterator<Item = Candidate<'a>> {
        self.methods
            .into_iter()
            .chain(self.peers.into_values().flatten())
    }

    pub(super) fn merged(mut self, classes: &Classes<'a>) -> Result<Vec<Candidate<'a>>> {
        for (index, peers) in self.peers {
            let first = &self.methods[index];
            let group = std::iter::once(first).chain(&peers);
            let Some(mut fixed) = Candidate::abstract_signature(group.clone(), classes)? else {
                self.methods.extend(peers);
                continue;
            };
            if group
                .clone()
                .any(|m| (m.flags ^ first.flags) & VARARGS != 0)
            {
                let varargs = group.filter(|m| m.flags & VARARGS != 0);
                let alternatives = match Candidate::abstract_signature(varargs.clone(), classes)? {
                    Some(variable)
                        if std::ptr::eq(fixed.method, variable.method)
                            && fixed.throws() == variable.throws() =>
                    {
                        Vec::new()
                    }
                    Some(variable) => vec![variable],
                    None => varargs.cloned().collect(),
                };
                for mut variable in alternatives {
                    fixed.abstract_arity = AbstractArity::Fixed;
                    variable.abstract_arity = AbstractArity::Variable;
                    self.methods.push(variable);
                }
            }
            self.methods[index] = fixed;
        }
        Ok(self.methods)
    }
}

fn abstract_return_subtype(
    classes: &Classes<'_>,
    result: &Type,
    required: &Type,
    unchecked: bool,
) -> Result<bool> {
    if result == required {
        return Ok(true);
    }
    if !result.reference() || !required.reference() {
        return Ok(false);
    }
    if let (Type::Array(from), Type::Array(to)) = (result, required) {
        return abstract_return_subtype(classes, from, to, unchecked);
    }
    if !unchecked
        && matches!(required, Type::Parameterized(..) | Type::Member(..))
        && required.reifiable()
        && let Some(name) = required.class_name()
        && matches!(
            generics::as_super(classes, result, &name)?,
            Some(Type::Object(_))
        )
    {
        return Ok(false);
    }
    Ok(assignable(classes, result, required)?
        || unchecked && conversions::unchecked_conversion(classes, result, required)?)
}

impl<'a> Candidate<'a> {
    pub(super) fn same_abstract_signature(&self, other: &Self) -> bool {
        self.flags & other.flags & ABSTRACT != 0
            && !self.generic()
            && !other.generic()
            && self.params == other.params
            && self
                .method
                .params
                .iter()
                .zip(&other.method.params)
                .all(|((_, a), (_, b))| a == b || a.erased() == b.erased())
    }

    fn throws(&self) -> &[String] {
        self.inferred_exceptions
            .as_deref()
            .unwrap_or(&self.exceptions)
    }

    fn abstract_signature<'m>(
        group: impl Iterator<Item = &'m Self> + Clone,
        classes: &Classes<'a>,
    ) -> Result<Option<Self>>
    where
        'a: 'm,
    {
        // JLS 15.12.2.5: try strict return subtyping before unchecked substitution.
        for unchecked in [false, true] {
            'candidate: for candidate in group.clone() {
                for other in group.clone() {
                    if !abstract_return_subtype(
                        classes,
                        &candidate.result,
                        &other.result,
                        unchecked,
                    )? {
                        continue 'candidate;
                    }
                }
                let mut selected = candidate.clone();
                for other in group {
                    if selected.throws() != other.throws() {
                        selected.inferred_exceptions = Some(intersect_throws(
                            selected.throws(),
                            other.throws(),
                            |a, b| classes.is_subtype(a, b),
                        )?);
                    }
                }
                return Ok(Some(selected));
            }
        }
        Ok(None)
    }
}
