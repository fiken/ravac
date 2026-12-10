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
    if !unchecked {
        return signature_subtype(classes, result, required);
    }
    Ok(types::assignable(classes, result, required)?
        || types::unchecked_conversion(classes, result, required)?)
}

impl<'a> Candidate<'a> {
    pub(super) fn erasure_alternative(&self, other: &Self) -> bool {
        if self.flags & other.flags & ABSTRACT == 0 {
            return false;
        }
        fn parameterized(t: &Type) -> bool {
            match t {
                Type::Parameterized(..) | Type::Member(..) => true,
                Type::Array(element) => parameterized(element),
                Type::Variable(_, bound) => {
                    matches!(
                        *bound.resolved(),
                        Type::Parameterized(..) | Type::Member(..)
                    )
                }
                _ => false,
            }
        }
        let alternative = |a: &[Type], b: &[Type]| {
            a != b
                && (a.iter().any(parameterized) && erased_parameters(b, a)
                    || b.iter().any(parameterized) && erased_parameters(a, b))
        };
        if self.params != other.params {
            return alternative(&self.params, &other.params);
        }
        let (generic, raw) = match (self.generic(), other.generic()) {
            (true, false) => (self, other),
            (false, true) => (other, self),
            _ => return false,
        };
        generic
            .binary_signature
            .as_deref()
            .and_then(crate::signature::warning_parameters)
            .is_some_and(|(_, declared)| alternative(&declared, &raw.params))
    }

    pub(super) fn same_abstract_signature(&self, other: &Self) -> bool {
        self.flags & other.flags & ABSTRACT != 0
            && (self.flags ^ other.flags) & BRIDGE == 0
            && (!self.generic() && !other.generic() && self.params == other.params
                // javac's overrideEquivalent: generic methods need the same type parameters.
                || self.generic()
                    && other.generic()
                    && self.params.len() == other.params.len()
                    && self.params.iter().zip(&other.params).all(|(a, b)| a.erased() == b.erased())
                    && renamed_signature(self.binary_signature.as_deref()).is_some_and(|s| {
                        Some(s) == renamed_signature(other.binary_signature.as_deref())
                    }))
            && self
                .method
                .params
                .iter()
                .zip(&other.method.params)
                .all(|((_, a), (_, b))| a == b || a.erased() == b.erased())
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
                    // Generic methods of the same signature return the same type.
                    if candidate.generic()
                        && renamed_signature(candidate.binary_signature.as_deref())
                            == renamed_signature(other.binary_signature.as_deref())
                    {
                        continue;
                    }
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
                    let current = selected.throws();
                    let inherited = other.throws();
                    if current != inherited {
                        selected.inferred_exceptions =
                            Some(intersect_throws(&current, &inherited, |a, b| {
                                types::assignable(classes, a, b)
                            })?);
                    }
                }
                return Ok(Some(selected));
            }
        }
        Ok(None)
    }
}

/// A generic method signature with its type parameters numbered in declaration order.
fn renamed_signature(signature: Option<&str>) -> Option<String> {
    let signature = signature.filter(|s| crate::signature::uses_only_formals(s))?;
    let (formals, rest) = crate::signature::formals(signature)?;
    let rename = |text: &str| {
        formals
            .iter()
            .enumerate()
            .fold(text.to_owned(), |text, (index, (name, _))| {
                text.replace(&format!("T{name};"), &format!("T#{index};"))
            })
    };
    let mut out = String::new();
    for (_, bounds) in &formals {
        out.push('<');
        for bound in bounds {
            out.push_str(&rename(bound));
        }
    }
    out.push_str(&rename(rest));
    Some(out)
}
