use super::*;
use crate::classpath::Classes;
use crate::diagnostics::TypePrinter;

pub(super) enum Location {
    Enclosing(Option<Type>),
    Record(String),
    Class(String),
    Package(String),
}

#[derive(Clone, Copy, PartialEq)]
pub enum Phase {
    Declaration,
    TypeAnnotation,
    Body,
}

pub struct MissingType {
    pub offset: usize,
    pub phase: Phase,
    name: String,
    location: Location,
}

pub(crate) fn package_message(
    classes: &Classes,
    package: &str,
    absent: &str,
    raw: bool,
) -> Result<String> {
    let name = package.replace('/', ".");
    Ok(match (classes.has_package(package, true)?, raw) {
        (true, true) => format!(
            "compiler.err.cant.resolve.location: kindname.class, {absent}, , , (compiler.misc.location: kindname.package, {name}, null)"
        ),
        (true, false) => format!("cannot find symbol: class {absent} in package {name}"),
        (false, true) => format!("compiler.err.doesnt.exist: {name}"),
        (false, false) => format!("package {name} does not exist"),
    })
}

impl MissingType {
    pub(super) fn record_owner(&mut self, name: &str) {
        if matches!(self.location, Location::Enclosing(_)) {
            self.location = Location::Record(name.to_owned());
        }
    }

    pub fn message(&self, classes: &Classes, raw: bool) -> Result<String> {
        let absent = &self.name;
        let (kind, owner) = match &self.location {
            Location::Package(package) => return package_message(classes, package, absent, raw),
            Location::Record(name) => {
                let owner = if let Some(class) = classes.find(name)? {
                    TypePrinter::new(classes).print(&class.declaration_type())
                } else {
                    classes.qualified_name(name)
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
                            || classes.qualified_name(&binary),
                            |t| TypePrinter::new(classes).print(t),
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
            (false, Some(owner)) => format!("cannot find symbol: class {absent} in {kind} {owner}"),
            (false, None) => format!("cannot find symbol: class {absent}"),
        })
    }
}

impl Parser<'_> {
    pub(super) fn named_type(
        &mut self,
        start: usize,
        name: &str,
        qualifiers: Option<&mut Vec<String>>,
    ) -> Result<String> {
        let (binary, found) = self.imports.resolve_qualified(
            self.package.trim_end_matches('/'),
            name,
            self.lookup,
            qualifiers,
        )?;
        self.ambiguous_import(start, name, &binary);
        if found {
            let site = self.pos.saturating_sub(2).max(start);
            self.warnings.use_type(&binary, self.words[site].0);
        } else {
            self.missing_type(start, name, false, &[])?;
        }
        Ok(binary)
    }

    pub(super) fn missing_variable_member(&mut self, offset: usize, name: &str, upper: &Type) {
        self.record_missing_type(offset, name, Location::Enclosing(Some(upper.clone())));
    }

    pub(super) fn missing_type(
        &mut self,
        start: usize,
        name: &str,
        import: bool,
        dots: &[usize],
    ) -> Result<()> {
        let mut offset = self.words[start].0;
        let mut simple = name;
        let mut location = Location::Enclosing(self.generic_owners.last().cloned());
        if let Some((package, last)) = name.rsplit_once('/') {
            simple = last;
            location = Location::Package(package.into());
            for (i, (slash, _)) in name.match_indices('/').enumerate() {
                let dot = dots.get(i).copied().unwrap_or(start + 2 * i + 1);
                offset = self.words[dot].0;
                let prefix = &name[..slash];
                let owner = if import {
                    Imports::binary_name(prefix, self.lookup, None)?.0
                } else {
                    self.qualified(prefix)?
                };
                if (self.lookup.flags)(&owner)?.is_some() {
                    let rest = &name[slash + 1..];
                    let next = rest.split('/').next().unwrap();
                    if (self.lookup.member)(&owner, next)?.is_none() {
                        simple = next;
                        location = Location::Class(owner);
                        break;
                    }
                }
            }
        }
        self.record_missing_type(offset, simple, location);
        Ok(())
    }

    fn record_missing_type(&mut self, offset: usize, simple: &str, location: Location) {
        self.checks.missing_types.push(MissingType {
            offset,
            phase: if self.enclosing_method.is_some() {
                Phase::Body
            } else {
                Phase::Declaration
            },
            name: simple.into(),
            location,
        });
    }
}
