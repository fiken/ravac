use super::*;
use crate::classpath::Classes;
use crate::diagnostics::TypePrinter;

pub(super) enum Location {
    Enclosing(Option<Type>),
    /// En typevariabel i en omsluttende klasse, skjult av en statisk kontekst.
    StaticVariable,
    Record(String),
    Class(String),
    Package(String),
}

#[derive(Clone, Copy, PartialEq)]
pub enum Phase {
    Declaration,
    /// Navnet på en annotasjon i javacs `Annotate`-kø (medlemmer og typeparametre);
    /// meldes når annotasjonen attribueres.
    Annotation,
    Body,
}

/// Feil javac melder i Enter og MemberEnter, i den rekkefølgen den møter dem.
pub struct EnterIssue {
    pub offset: usize,
    pub phase: Phase,
    class: usize,
    /// Navnet på en annotasjon, ikke en type i deklarasjonen.
    annotation: bool,
    problem: Problem,
}

enum Problem {
    Missing { name: String, location: Location },
    Receiver(Receiver),
}

pub(super) enum Receiver {
    Type {
        constructor: bool,
        expected: Type,
        found: Type,
    },
    Name {
        constructor: bool,
        expected: Type,
        found: Type,
    },
    StaticOuter,
    TopLevelConstructor,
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

/// Feilene i `phase` i den rekkefølgen javac melder dem: en klasses medlemmer før nøstede klassers.
pub fn in_order(issues: &[EnterIssue], phase: Phase) -> Vec<&EnterIssue> {
    let mut ordered: Vec<_> = issues.iter().filter(|i| i.phase == phase).collect();
    if phase == Phase::Declaration {
        ordered.sort_by_key(|i| i.class);
    }
    ordered
}

impl EnterIssue {
    pub(super) fn record_owner(&mut self, name: &str) {
        if let Problem::Missing { location, .. } = &mut self.problem
            && matches!(location, Location::Enclosing(_))
        {
            *location = Location::Record(name.to_owned());
        }
    }

    /// Typen finnes ikke; javac kan ikke attribuere videre.
    pub fn unresolved(&self) -> bool {
        matches!(self.problem, Problem::Missing { .. })
    }

    /// En type i deklarasjonen mangler, ikke bare en annotasjon på den.
    pub(super) fn erroneous_type(&self) -> bool {
        self.unresolved() && !self.annotation
    }

    /// javac slår opp deklarasjonsannotasjoner i `Annotate`, typeannotasjoner i signaturer med typen.
    pub(super) fn mark_annotation(&mut self, declaration: bool) {
        self.annotation = true;
        if declaration && self.phase == Phase::Declaration {
            self.phase = Phase::Annotation;
        }
    }

    /// Klassens egne annotasjoner slås opp i klassens header.
    pub(super) fn enter_header(&mut self, class: usize) {
        if self.phase == Phase::Annotation {
            self.phase = Phase::Declaration;
        }
        self.class = class;
    }

    pub fn message(&self, classes: &Classes, raw: bool) -> Result<String> {
        let (absent, location) = match &self.problem {
            Problem::Missing { name, location } => (name, location),
            Problem::Receiver(receiver) => return Ok(receiver.message(classes, raw)),
        };
        let (kind, owner) = match location {
            Location::Package(package) => return package_message(classes, package, absent, raw),
            Location::StaticVariable if raw => {
                return Ok(format!(
                    "compiler.err.non-static.cant.be.ref: kindname.type.variable, {absent}"
                ));
            }
            Location::StaticVariable => {
                return Ok(format!(
                    "non-static type variable {absent} cannot be referenced from a static context"
                ));
            }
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
        fn declares(owner: &Type, name: &str) -> bool {
            match owner {
                Type::Parameterized(_, args) => args
                    .iter()
                    .any(|a| matches!(a, Type::Variable(n, _) if n == name)),
                Type::Member(outer, inner) => declares(outer, name) || declares(inner, name),
                _ => false,
            }
        }
        let mut location = Location::Enclosing(self.generic_owners.last().cloned());
        if !import && self.generic_owners.iter().any(|o| declares(o, name)) {
            location = Location::StaticVariable;
        } else if let Some((package, last)) = name.rsplit_once('/') {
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
        let name = simple.into();
        self.record_enter_issue(offset, Problem::Missing { name, location });
    }

    pub(super) fn receiver_issue(&mut self, offset: usize, receiver: Receiver) {
        self.record_enter_issue(offset, Problem::Receiver(receiver));
    }

    fn record_enter_issue(&mut self, offset: usize, problem: Problem) {
        let phase = if self.enclosing_method.is_some() || self.attribution_depth() > 0 {
            Phase::Body
        } else {
            Phase::Declaration
        };
        let class = self.class_order.last().copied().unwrap_or(0);
        self.checks.enter_issues.push(EnterIssue {
            offset,
            phase,
            class,
            annotation: false,
            problem,
        });
    }
}

impl Receiver {
    fn message(&self, classes: &Classes, raw: bool) -> String {
        let print = |ty: &Type| {
            let class = match ty {
                Type::Object(name) => classes.find(name).ok().flatten(),
                _ => None,
            };
            match class {
                Some(class) if class.anonymous.is_some() => {
                    let parent = classes.qualified_name(class.anonymous_parent());
                    if raw {
                        format!("compiler.misc.anonymous.class: {parent}")
                    } else {
                        format!("<anonymous {parent}>")
                    }
                }
                Some(class) if class.local.is_some() => class.local.as_ref().unwrap().name.clone(),
                _ => TypePrinter::new(classes).print(ty),
            }
        };
        match (self, raw) {
            (
                Self::Type {
                    constructor,
                    expected,
                    found,
                }
                | Self::Name {
                    constructor,
                    expected,
                    found,
                },
                true,
            ) => {
                let key = match (self, constructor) {
                    (Self::Type { .. }, false) => "incorrect.receiver.type",
                    (Self::Type { .. }, true) => "incorrect.constructor.receiver.type",
                    (_, false) => "incorrect.receiver.name",
                    (_, true) => "incorrect.constructor.receiver.name",
                };
                format!("compiler.err.{key}: {}, {}", print(expected), print(found))
            }
            (
                Self::Type {
                    constructor,
                    expected,
                    found,
                }
                | Self::Name {
                    constructor,
                    expected,
                    found,
                },
                false,
            ) => {
                let what = if matches!(self, Self::Type { .. }) {
                    "type"
                } else {
                    "name"
                };
                let class = if *constructor {
                    "enclosing outer class"
                } else {
                    "enclosing class"
                };
                format!(
                    "the receiver {what} does not match the {class} type (required {}, found {})",
                    print(expected),
                    print(found)
                )
            }
            (Self::StaticOuter, true) => {
                "compiler.err.non-static.cant.be.ref: kindname.variable, this".into()
            }
            (Self::StaticOuter, false) => {
                "non-static variable this cannot be referenced from a static context".into()
            }
            (Self::TopLevelConstructor, true) => {
                "compiler.err.receiver.parameter.not.applicable.constructor.toplevel.class".into()
            }
            (Self::TopLevelConstructor, false) => {
                "receiver parameters not applicable for constructors of top-level classes".into()
            }
        }
    }
}
