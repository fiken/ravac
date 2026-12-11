use super::*;

impl<'a> Context<'a, '_> {
    pub(in crate::compile) fn functional_throws(
        &self,
        target: &Type,
        sam: &Method,
    ) -> Option<Vec<Type>> {
        self.descriptor_throws(target, sam).map(|(types, _)| types)
    }

    fn descriptor_throws(
        &self,
        target: &Type,
        sam: &Method,
    ) -> Option<(Vec<Type>, Vec<SamCandidate<'a>>)> {
        if sam.exceptions.is_empty() {
            return None;
        }
        // The function type of a wildcard-parameterized target uses its non-wildcard
        // parameterization (JLS 9.9), so `? extends Throwable` throws `Throwable`.
        let ground = self.non_wildcard_target(target);
        let target = ground.as_ref();
        let interfaces = match target {
            Type::Intersection(bounds) => self.intersection_interfaces(bounds).ok()?,
            _ => {
                let interface = self.object(target.clone()).ok()?;
                if interface.methods.iter().any(|m| std::ptr::eq(m, sam)) {
                    return Some((
                        generics::declared_throws(self.classes, interface, Some(target), sam),
                        vec![],
                    ));
                }
                vec![interface]
            }
        };
        let closure = functional_closure(self.classes, &interfaces).ok()?;
        let candidates = functional_candidates(self.classes, &closure, false).ok()??;
        if let [(owner, method, _)] = candidates.as_slice() {
            return Some((
                generics::declared_throws(self.classes, owner, Some(target), method),
                vec![],
            ));
        }
        // javac merges throws clauses at declaration time before instantiating the function type.
        let receiver = if let [interface] = interfaces.as_slice() {
            let declared = types::instance_type(self.classes, interface).ok()?;
            let caller = crate::diagnostics::where_clauses::Declaration(
                self.class,
                Some(self.lexical_method),
            );
            map_variables(&declared, &|name, bound| {
                (!caller.class_parameter(self.classes, name, interface)).then(|| {
                    Type::Variable(format!("{}:{name}", interface.name).into(), bound.clone().into())
                })
            })
        } else {
            target.clone()
        };
        let selected = candidates.iter().find(|(_, m, _)| std::ptr::eq(*m, sam))?;
        let erase = !sam.generic() && candidates.iter().any(|(_, m, _)| m.generic());
        let mut common = generics::declared_throws(self.classes, selected.0, Some(&receiver), sam);
        for (owner, method, _) in &candidates {
            if common.is_empty() {
                break;
            }
            if std::ptr::eq(*method, sam) {
                continue;
            }
            let mut types = generics::declared_throws(self.classes, owner, Some(&receiver), method);
            if erase {
                for ty in &mut types {
                    *ty = ty.erased();
                }
            } else {
                align_method_variables(&mut types, method, sam);
            }
            common = calls::intersect_throws(&common, &types, |a, b| {
                types::assignable(self.classes, a, b)
            })
            .ok()?;
        }
        Some((common, candidates))
    }

    pub(super) fn checked_functional_throws(
        &mut self,
        target: &Type,
        sam: &Method,
        offset: usize,
    ) -> Result<Option<Vec<Type>>> {
        let Some((types, candidates)) = self.descriptor_throws(target, sam) else {
            return Ok(None);
        };
        if self.pool.emitting && !types.is_empty() {
            for (owner, method, _) in candidates {
                let mut bounds =
                    generics::declared_throws(self.classes, owner, Some(target), method);
                align_method_variables(&mut bounds, method, sam);
                let Some((exception, unchecked)) =
                    clashes::incompatible_throws(self.classes, &types, &bounds)
                else {
                    continue;
                };
                let params = generics::method_types(self.classes, owner, Some(target), method)?
                    .map_or_else(
                        || method.params.iter().map(|(_, t)| t.clone()).collect(),
                        |(params, _)| params,
                    );
                let name = format!(
                    "{}({})",
                    method.name,
                    crate::diagnostics::print_types(self.classes, &params)
                );
                let parent = crate::diagnostics::method_symbol(self.classes, method, &method.name);
                let interface = self.classes.qualified_name(&owner.name);
                let class = self.classes.nest_host(self.class)?.name.replace('/', ".");
                let relation = format!(
                    "(compiler.misc.cant.implement: {name}, compiler.misc.anonymous.class: {class}$, {parent}, {interface})"
                );
                let printed = crate::diagnostics::TypePrinter::new(self.classes).print(exception);
                let exception = printed.rsplit(':').next().unwrap();
                let anonymous = msg!("compiler.misc.anonymous.class", format!("{class}$"));
                let plain_relation =
                    msg!("compiler.misc.cant.implement", name, anonymous, parent, interface);
                if unchecked {
                    self.classes.warnings.borrow_mut().push(crate::lint::Warning {
                        offset,
                        kind: crate::lint::WarningKind::FunctionalThrows {
                            diagnostic: format!("compiler.warn.override.unchecked.thrown: {relation}, {exception}"),
                            description: crate::lint::warn(
                                false,
                                None,
                                "compiler.warn.override.unchecked.thrown",
                                &[&plain_relation, &exception],
                            ),
                        },
                    });
                } else {
                    if self.diagnostics.is_none() && !self.probing_types {
                        let key = "compiler.err.override.meth.doesnt.throw";
                        let message = msg!(key, plain_relation, exception);
                        return Err(self.classes.plain_error(offset, message, || {
                            "compiler.err.override.meth.doesnt.throw".into()
                        }));
                    }
                    self.case_error(
                        offset,
                        BodyError::Invocation(format!(
                            "compiler.err.override.meth.doesnt.throw: {relation}, {exception}"
                        )),
                    )?;
                }
            }
        }
        Ok(Some(types))
    }
}

fn align_method_variables(types: &mut [Type], from: &Method, to: &Method) {
    if !from.generic() || !to.generic() || std::ptr::eq(from, to) {
        return;
    }
    fn parameters(m: &Method) -> Option<Vec<(&str, Vec<&str>)>> {
        m.binary_signature
            .as_deref()
            .and_then(crate::signature::formals)
            .map(|(params, _)| params)
    }
    if let Some((from, to)) = parameters(from).zip(parameters(to)) {
        for ty in types {
            if let Type::Variable(name, _) = ty
                && let Some((_, (to, _))) = from.iter().zip(&to).find(|((n, _), _)| **n == **name)
            {
                *name = (*to).to_owned().into();
            }
        }
    }
}
