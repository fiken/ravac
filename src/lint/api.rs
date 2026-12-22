use super::{Category, SourceWarnings, Warning, WarningKind};
use crate::annotation::{Annotation, TypeTarget, Value};
use crate::classpath::Classes;
use crate::hash::{HashMap, HashSet};
use crate::syntax::{Class, ENUM, Field, INTERFACE, Method, PROTECTED, PUBLIC};
use std::ops::Range;
use std::path::{Path, PathBuf};

#[derive(Clone)]
pub struct Deprecation {
    pub processing_order: Option<usize>,
    pub order: Option<(usize, usize, usize)>,
    pub annotation_scan: bool,
    /// From an override of a deprecated method. Not sent between processes.
    pub overriding: bool,
    /// The missing annotation class that javac needs to print the symbol, and the class
    /// declaration where it reports that for an override. Not sent between processes.
    pub missing: Option<(String, Option<usize>)>,
    symbol: Symbol,
    pub removal: bool,
}

/// What a deprecation warning names. javac prints it when it formats the message.
#[derive(Clone)]
enum Symbol {
    Class(String),
    /// Owner and field name.
    Field(String, String),
    /// Owner, index among its methods and whether javac's synthetic diamond constructor is meant.
    Method(String, usize, bool),
    /// A method outside its owner's list, with its location, as raw diagnostics print them.
    Printed(String, String),
}

impl Symbol {
    /// The symbol and its location.
    fn print(&self, classes: &Classes<'_>, raw: bool) -> Option<(String, String)> {
        let simplify = crate::diagnostics::names::simplified(classes, raw);
        let mut names = crate::diagnostics::names::SimpleNames::new(simplify);
        Some(match self {
            Self::Printed(symbol, owner) => (symbol.clone(), owner.clone()),
            Self::Class(name) => {
                let class = classes.find(name).ok().flatten();
                let owner = match class.and_then(|c| c.enclosing.as_deref()) {
                    Some(outer) => names.display_symbol(classes, outer),
                    None => name
                        .rsplit_once('/')
                        .map_or(String::new(), |(p, _)| p.replace('/', ".")),
                };
                (names.display_symbol(classes, name), owner)
            }
            Self::Field(owner, name) => (name.clone(), names.display_symbol(classes, owner)),
            Self::Method(owner, index, diamond) => {
                let owner = classes.find(owner).ok()??;
                let method = owner.methods.get(*index)?;
                if raw {
                    printed_method(classes, owner, method, *diamond)
                } else {
                    names.add_method(classes, owner, method);
                    let symbol = crate::diagnostics::simple_method_symbol(
                        classes, owner, method, *diamond, &names,
                    );
                    (symbol, names.display_symbol(classes, &owner.name))
                }
            }
        })
    }
}

fn printed_method(
    classes: &Classes<'_>,
    owner: &Class,
    method: &Method,
    diamond: bool,
) -> (String, String) {
    let owner_name = classes.qualified_name(&owner.name);
    let symbol = if method.name != "<init>" {
        crate::diagnostics::method_symbol(classes, method, &method.name)
    } else if diamond {
        crate::diagnostics::diamond_constructor_symbol(classes, owner, method, &owner_name)
    } else {
        crate::diagnostics::method_symbol(classes, method, &owner_name)
    };
    (symbol, owner_name)
}

impl Deprecation {
    pub(super) fn encode(&self, out: &mut super::events::Writer) {
        out.option(self.processing_order);
        out.option(self.order.map(|o| o.0));
        out.option(self.order.map(|o| o.1));
        out.option(self.order.map(|o| o.2));
        out.flag(self.annotation_scan);
        match &self.symbol {
            Symbol::Class(name) => {
                out.0.push(0);
                out.text(name);
            }
            Symbol::Field(owner, name) => {
                out.0.push(1);
                out.text(owner);
                out.text(name);
            }
            Symbol::Method(owner, index, diamond) => {
                out.0.push(2);
                out.text(owner);
                out.number(*index);
                out.flag(*diamond);
            }
            Symbol::Printed(symbol, owner) => {
                out.0.push(3);
                out.text(symbol);
                out.text(owner);
            }
        }
        out.flag(self.removal);
    }

    pub(super) fn decode(input: &mut super::events::Reader<'_>) -> Option<Self> {
        let processing_order = input.option()?;
        let order = (input.option()?, input.option()?, input.option()?);
        Some(Self {
            processing_order,
            order: match order {
                (Some(a), Some(b), Some(c)) => Some((a, b, c)),
                _ => None,
            },
            annotation_scan: input.flag()?,
            overriding: false,
            missing: None,
            symbol: match input.byte()? {
                0 => Symbol::Class(input.text()?),
                1 => Symbol::Field(input.text()?, input.text()?),
                2 => Symbol::Method(input.text()?, input.number()?, input.flag()?),
                3 => Symbol::Printed(input.text()?, input.text()?),
                _ => return None,
            },
            removal: input.flag()?,
        })
    }

    pub(crate) fn for_removal(
        annotations: &[Annotation],
        context: &Class,
        classes: &Classes<'_>,
    ) -> bool {
        annotations.iter().any(|a| {
            a.is_deprecated()
                && a.values.iter().any(|(k, v)| {
                    k == "forRemoval"
                        && match v {
                            Value::Bool(flag) => *flag,
                            _ => matches!(
                                crate::classfile::AnnotationScope::new(context, 0)
                                    .constant(v, classes),
                                Some(crate::constant::Constant::Bool(true))
                            ),
                        }
                })
        })
    }

    fn new(
        symbol: Symbol,
        annotations: &[Annotation],
        context: &Class,
        classes: &Classes<'_>,
    ) -> Self {
        let removal = Self::for_removal(annotations, context, classes);
        Self {
            annotation_scan: false,
            overriding: false,
            missing: None,
            processing_order: None,
            order: None,
            symbol,
            removal,
        }
    }

    pub fn message(&self, classes: &Classes<'_>, raw: bool) -> Option<String> {
        let (symbol, owner) = self.symbol.print(classes, raw)?;
        let owner = if owner.is_empty() {
            crate::messages::diag!(raw, "compiler.misc.unnamed.package")
        } else {
            owner
        };
        Some(if raw {
            let suffix = if self.removal { ".for.removal" } else { "" };
            format!("compiler.warn.has.been.deprecated{suffix}: {symbol}, {owner}")
        } else {
            let (category, suffix) = if self.removal {
                ("removal", ".for.removal")
            } else {
                ("deprecation", "")
            };
            let key = format!("compiler.warn.has.been.deprecated{suffix}");
            crate::lint::warn(false, Some(category), &key, &[&symbol, &owner]) + &self.where_clauses(classes)
        })
    }

    fn where_clauses(&self, classes: &Classes<'_>) -> String {
        use crate::diagnostics::where_clauses::{Declaration, WhereClauses};
        let Symbol::Method(owner, index, false) = &self.symbol else { return String::new() };
        let Some(owner) = classes.find(owner).ok().flatten() else { return String::new() };
        let Some(method) = owner.methods.get(*index) else { return String::new() };
        let mut clauses = WhereClauses::default();
        clauses.simple_names = crate::diagnostics::names::simplified(classes, false);
        let scope = Declaration(owner, Some(method));
        clauses.formals(classes, scope);
        clauses.signature(classes, method, scope);
        clauses.render_plain(classes)
    }
}

/// A reference to a proprietary class.
pub struct Proprietary {
    pub name: String,
    pub order: Option<(usize, usize, usize)>,
    /// javac 22 and older report an inferred variable type without a position.
    pub positioned: bool,
}

impl Proprietary {
    pub(super) fn encode(&self, out: &mut super::events::Writer) {
        out.text(&self.name);
        out.option(self.order.map(|o| o.0));
        out.option(self.order.map(|o| o.1));
        out.option(self.order.map(|o| o.2));
        out.flag(self.positioned);
    }

    pub(super) fn decode(input: &mut super::events::Reader<'_>) -> Option<Self> {
        let name = input.text()?;
        let order = (input.option()?, input.option()?, input.option()?);
        Some(Self {
            name,
            order: match order {
                (Some(a), Some(b), Some(c)) => Some((a, b, c)),
                _ => None,
            },
            positioned: input.flag()?,
        })
    }
}

#[derive(Default)]
pub(crate) struct RoundDeprecations(HashMap<PathBuf, Vec<(usize, Deprecation)>>);

impl RoundDeprecations {
    pub fn read(&mut self, manifest: &Path) -> crate::syntax::Result<()> {
        let contents = match std::fs::read_to_string(manifest) {
            Ok(contents) => contents,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.to_string()),
        };
        let mut fields = contents.split_terminator('\0');
        let mut paths = HashMap::default();
        let mut order = 0;
        while let Some(file) = fields.next() {
            let invalid = "invalid annotation processing lint record";
            let position = fields.next().and_then(|s| s.parse().ok()).ok_or(invalid)?;
            let (kind, symbol) = fields
                .next()
                .and_then(|s| s.split_at_checked(1))
                .ok_or(invalid)?;
            let removal = match kind {
                "d" => false,
                "r" => true,
                _ => return Err(invalid.into()),
            };
            let path = paths
                .entry(file)
                .or_insert_with(|| std::fs::canonicalize(file).unwrap_or_else(|_| file.into()));
            self.0.entry(path.clone()).or_default().push((
                position,
                Deprecation {
                    order: None,
                    annotation_scan: false,
                    overriding: false,
                    missing: None,
                    processing_order: Some(order),
                    removal,
                    symbol: Symbol::Class(symbol.replace('.', "/")),
                },
            ));
            order += 1;
        }
        for uses in self.0.values_mut() {
            uses.sort_by_key(|(position, _)| *position);
        }
        Ok(())
    }

    pub fn apply(
        &self,
        path: &Path,
        text: &crate::syntax::unicode::Translated,
        source: &mut SourceWarnings,
    ) {
        if self.0.is_empty() {
            return;
        }
        let path = path.canonicalize().unwrap_or_else(|_| path.to_owned());
        let Some(uses) = self.0.get(&path) else {
            return;
        };
        let mut positions = text.translated_offsets();
        for (position, usage) in uses {
            let Some(offset) = positions(*position) else {
                break;
            };
            if let Some(header) = source
                .deferred_type_uses
                .iter()
                .find(|d| d.contains(offset))
            {
                let mut usage = usage.clone();
                usage.order = Some(header.order(offset));
                source.events.push(Warning {
                    offset,
                    kind: WarningKind::Deprecated(usage),
                });
            }
        }
    }
}

pub(super) struct ExpressionAnnotation {
    scan: (usize, usize, usize),
    attribution: Option<(usize, usize, usize)>,
}

// An innermost member's annotation wraps its qualifier, but its type arguments follow the qualifier.
fn type_tree_order(mut left: &[[u32; 2]], mut right: &[[u32; 2]]) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    loop {
        let l = left.iter().take_while(|step| **step == [1, 0]).count();
        let r = right.iter().take_while(|step| **step == [1, 0]).count();
        match (left[l..].split_first(), right[r..].split_first()) {
            (None, None) => return r.cmp(&l),
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some((a, rest_a)), Some((b, rest_b))) => match (l, a).cmp(&(r, b)) {
                Ordering::Equal => (left, right) = (rest_a, rest_b),
                other => return other,
            },
        }
    }
}

impl SourceWarnings {
    pub fn check_deprecated_annotation(
        &mut self,
        annotations: &[Annotation],
        offset: usize,
        kind: &'static str,
    ) {
        if annotations.iter().any(Annotation::is_deprecated) {
            self.events.push(Warning {
                offset,
                kind: WarningKind::IneffectiveDeprecated(kind),
            });
        }
    }

    pub fn deprecated_scope(&mut self, span: Range<usize>) {
        self.suppressed.push((span, Category::Deprecation));
    }

    pub fn use_type(&mut self, name: &str, offset: usize) {
        if let Some(sites) = self.used_types.get_mut(name) {
            sites.push(offset);
        } else {
            self.used_types
                .insert(crate::syntax::shared_name(name), vec![offset]);
        }
    }

    pub fn expression_annotations(
        &mut self,
        annotations: &[Annotation],
        scope: usize,
        expression: usize,
        dimension_expressions: usize,
    ) {
        if annotations.is_empty() {
            return;
        }
        let mut ordered: Vec<_> = annotations
            .iter()
            .filter_map(|a| {
                let ty = a.type_use.as_ref()?;
                let component = match ty.target {
                    TypeTarget::Cast(i) => i,
                    _ => 0,
                };
                Some((component, &ty.path, a.offset?))
            })
            .collect();
        ordered.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| type_tree_order(a.1, b.1))
                .then_with(|| a.2.cmp(&b.2))
        });
        for (i, (_, path, offset)) in ordered.into_iter().enumerate() {
            self.expression_annotations.insert(
                offset,
                ExpressionAnnotation {
                    scan: (scope, expression, i),
                    attribution: (path.len() >= dimension_expressions)
                        .then_some((expression, expression, i)),
                },
            );
        }
    }

    pub fn annotation_members(
        &mut self,
        sites: &[crate::annotation::UseSite],
        classes: &Classes<'_>,
    ) {
        for site in sites.iter().filter(|s| !s.arguments.is_empty()) {
            let Ok(Some(owner)) = classes.find(&site.name) else {
                continue;
            };
            for arg in &site.arguments {
                let key = arg.name.as_deref().unwrap_or("value");
                let Some(method) = owner.methods.iter().find(|m| m.deprecated && m.name == key)
                else {
                    continue;
                };
                let Some(caller) = self
                    .top_levels
                    .iter()
                    .find(|(_, span)| span.contains(&site.offset))
                    .and_then(|(name, _)| classes.find(name).ok().flatten())
                else {
                    continue;
                };
                if let Some(usage) = method_use(classes, caller, owner, method) {
                    self.events.push(Warning {
                        offset: arg.offset,
                        kind: WarningKind::Deprecated(usage),
                    });
                }
            }
        }
    }

    /// Warns about deprecated types and auxiliary classes used outside their source file. For type
    /// uses in deferred bodies (`spans`), `self` comes from parsing the bodies and `file` from the
    /// rest of the file.
    pub fn body_type_events(
        self,
        file: &SourceWarnings,
        classes: &Classes<'_>,
    ) -> Vec<Warning> {
        // A forked child inherits `file`. Borrow lists by copying vector headers to avoid modifying
        // it. A panic leaks `this`.
        let mut this = std::mem::ManuallyDrop::new(self);
        // SAFETY: the copies are read-only and discarded without dropping before `file` can change.
        let own = unsafe {
            (
                std::mem::replace(&mut this.top_levels, std::ptr::read(&file.top_levels)),
                std::mem::replace(
                    &mut this.deferred_type_uses,
                    std::ptr::read(&file.deferred_type_uses),
                ),
            )
        };
        this.check_used_types(classes, &[], None);
        super::identity::resolve(&mut this, classes);
        std::mem::forget(std::mem::replace(&mut this.top_levels, own.0));
        std::mem::forget(std::mem::replace(&mut this.deferred_type_uses, own.1));
        std::mem::ManuallyDrop::into_inner(this).events
    }

    /// Resolves the single-type imports alone, for a round that stops before `check_used_types`.
    pub(super) fn check_imports(&mut self, classes: &Classes<'_>) {
        for (name, offset) in std::mem::take(&mut self.preview_imports) {
            if proprietary(classes, &name) {
                self.events.push(proprietary_use(classes, &name, offset, None));
            }
        }
    }

    pub fn check_used_types(
        &mut self,
        classes: &Classes<'_>,
        annotations: &[crate::annotation::UseSite],
        mut plain: Option<&mut HashSet<String>>,
    ) {
        let mut expression_sites = HashMap::default();
        if !self.expression_annotations.is_empty() {
            for annotation in annotations {
                if let Some(order) = self.expression_annotations.remove(&annotation.offset) {
                    expression_sites.insert(annotation.name_offset, order);
                }
            }
        }
        let preview_type =
            |class: &Class, offset| super::preview::historical_class(classes, class, Some(offset));
        for (name, offset) in std::mem::take(&mut self.preview_imports) {
            if proprietary(classes, &name) {
                self.events.push(proprietary_use(classes, &name, offset, None));
            }
            if classes.preview
                && let Ok(Some(class)) = classes.find(&name)
                && super::preview::api_marker(classes, &class.annotations, &class.name, true) == Some(false)
            {
                let mut marked = classes.preview_uses.borrow_mut();
                for (name, _) in &self.top_levels {
                    marked.insert(name.clone());
                }
            }
            // javac suppresses the preview lint in imports. The error remains.
            if classes.historical_signatures()
                && let Ok(Some(class)) = classes.find(&name)
                && super::preview::reflective(classes, &class.annotations, &class.name)
                    == Some(false)
            {
                preview_type(class, offset);
            }
        }
        for (name, offsets) in std::mem::take(&mut self.used_types) {
            if plain.as_ref().is_some_and(|plain| plain.contains(&*name)) {
                continue;
            }
            let Ok(Some(class)) = classes.find(&name) else {
                continue;
            };
            let internal = proprietary(classes, &name);
            // Most types produce nothing in any file. `plain` caches them.
            if !internal
                && class.annotations.is_empty()
                && class.auxiliary.is_none()
                && !class.deprecated
            {
                if let Some(plain) = &mut plain {
                    plain.insert(name.to_string());
                }
                continue;
            }
            if internal {
                for &offset in &offsets {
                    let order = self
                        .deferred_type_uses
                        .iter()
                        .find(|d| d.contains(offset))
                        .map(|d| d.order(offset));
                    self.events
                        .push(proprietary_use(classes, &name, offset, order));
                }
            }
            if !class.annotations.is_empty() {
                for &offset in &offsets {
                    preview_type(class, offset);
                }
            }
            if classes.lint_auxiliary_class
                && let Some(file) = &class.auxiliary
                && !self.top_levels.iter().any(|(n, _)| n == &class.name)
                && self
                    .top_levels
                    .first()
                    .is_some_and(|(n, _)| same_package(n, &class.name))
            {
                for &offset in &offsets {
                    let enter = self.deferred_type_uses.iter().any(|d| !d.in_body && d.contains(offset));
                    self.events.push(Warning {
                        offset,
                        kind: WarningKind::AuxiliaryClass(class.name.clone(), file.clone(), enter),
                    });
                }
            }
            if !class.deprecated {
                continue;
            }
            let host = classes.nest_host(class).ok();
            for offset in offsets {
                if host.is_some_and(|c| {
                    self.top_levels
                        .iter()
                        .any(|(name, span)| name == &c.name && span.contains(&offset))
                }) {
                    continue;
                }
                let mut usage = class_use(classes, class);
                if let Some(order) = expression_sites.get(&offset) {
                    let mut scan = usage.clone();
                    scan.annotation_scan = true;
                    scan.order = Some(order.scan);
                    self.events.push(Warning {
                        offset,
                        kind: WarningKind::Deprecated(scan),
                    });
                    let Some(attribution) = order.attribution else {
                        continue;
                    };
                    usage.order = Some(attribution);
                } else {
                    usage.order = self
                        .deferred_type_uses
                        .iter()
                        .find(|d| d.contains(offset))
                        .map(|d| d.order(offset));
                }
                self.events.push(Warning {
                    offset,
                    kind: WarningKind::Deprecated(usage),
                });
            }
        }
    }
}

/// Whether javac flags the class `PROPRIETARY` (`ClassFinder.getSupplementaryFlags`).
fn proprietary(classes: &Classes<'_>, name: &str) -> bool {
    classes.lint_proprietary
        && maybe_proprietary(name)
        && classes.source_class(name).is_none()
        && name.rsplit_once('/').is_some_and(|(package, _)| {
            classes
                .system_modules()
                .ok()
                .and_then(|m| m.package_owner(package))
                == Some("jdk.unsupported")
        })
}

/// A cheap test on the name that holds for every proprietary class.
pub fn maybe_proprietary(name: &str) -> bool {
    name.starts_with("sun/") || name.starts_with("com/sun/")
}

fn proprietary_use(
    classes: &Classes<'_>,
    name: &str,
    offset: usize,
    order: Option<(usize, usize, usize)>,
) -> Warning {
    Warning {
        offset,
        kind: WarningKind::Proprietary(Proprietary {
            name: classes.qualified_name(name),
            order,
            positioned: true,
        }),
    }
}

fn same_package(a: &str, b: &str) -> bool {
    a.rsplit_once('/').map(|(p, _)| p) == b.rsplit_once('/').map(|(p, _)| p)
}

fn class_use(classes: &Classes<'_>, class: &Class) -> Deprecation {
    let symbol = Symbol::Class(class.name.clone());
    Deprecation::new(symbol, &class.annotations, class, classes)
}

pub fn qualifier(classes: &Classes<'_>, caller: &Class, class: &Class, offset: Option<usize>) {
    super::preview::historical_class(classes, class, offset);
    if class.deprecated
        && let Some(offset) = offset
        && !same_nest(classes, caller, class)
    {
        classes.warnings.borrow_mut().push(Warning {
            offset,
            kind: WarningKind::Deprecated(class_use(classes, class)),
        });
    }
    if let Some(offset) = offset
        && proprietary(classes, &class.name)
    {
        let warning = proprietary_use(classes, &class.name, offset, None);
        classes.warnings.borrow_mut().push(warning);
    }
}

/// The inferred type of an implicitly typed lambda parameter or `for` variable.
pub fn inferred(classes: &Classes<'_>, caller: &Class, class: &Class, offset: usize) {
    if classes.compiler_level >= 23 {
        return qualifier(classes, caller, class, Some(offset));
    }
    if proprietary(classes, &class.name) {
        let mut warning = proprietary_use(classes, &class.name, offset, None);
        if let WarningKind::Proprietary(usage) = &mut warning.kind {
            usage.positioned = false;
        }
        classes.warnings.borrow_mut().push(warning);
    }
}

pub fn field(
    classes: &Classes<'_>,
    caller: &Class,
    owner: &Class,
    field: &Field,
    offset: Option<usize>,
) {
    super::preview::historical_api(classes, &field.annotations, &owner.name, offset, || {
        field.name.clone()
    });
    if let Some(offset) = offset
        && let Some(usage) = field_use(classes, caller, owner, field)
    {
        classes.warnings.borrow_mut().push(Warning {
            offset,
            kind: WarningKind::Deprecated(usage),
        });
    }
}

pub(crate) fn field_use(
    classes: &Classes<'_>,
    caller: &Class,
    owner: &Class,
    field: &Field,
) -> Option<Deprecation> {
    (field.deprecated && !same_nest(classes, caller, owner)).then(|| {
        Deprecation::new(
            Symbol::Field(owner.name.clone(), field.name.clone()),
            &field.annotations,
            owner,
            classes,
        )
    })
}

fn same_nest(classes: &Classes<'_>, caller: &Class, owner: &Class) -> bool {
    caller.name == owner.name
        || classes
            .nest_host(caller)
            .ok()
            .zip(classes.nest_host(owner).ok())
            .is_some_and(|(a, b)| a.name == b.name)
}

pub(super) fn restricted_message(
    classes: &Classes<'_>,
    owner: &Class,
    method: &Method,
    raw: bool,
) -> String {
    use crate::diagnostics::where_clauses::{Declaration, WhereClauses};

    let simplify = crate::diagnostics::names::simplified(classes, raw);
    let mut names = crate::diagnostics::names::SimpleNames::new(simplify);
    names.add_method(classes, owner, method);
    let name = names.display_symbol(classes, &owner.name);
    let symbol = if raw {
        crate::diagnostics::method_symbol(classes, method, &method.name)
    } else {
        crate::diagnostics::simple_method_symbol(classes, owner, method, false, &names)
    };
    let mut message = crate::lint::warn(
        raw,
        Some("restricted"),
        "compiler.warn.restricted.method",
        &[&name, &symbol],
    );
    if (!raw || classes.where_clauses.get())
        && let Some((_, params)) = method
            .binary_signature
            .as_deref()
            .and_then(crate::signature::warning_parameters)
    {
        let scope = Declaration(owner, Some(method));
        let mut clauses = WhereClauses::default();
        clauses.formals(classes, scope);
        for param in &params {
            clauses.visit(classes, param, scope);
        }
        message.push_str(&if raw {
            clauses.render(classes)
        } else {
            clauses.render_plain(classes)
        });
    }
    message
}

/// javac's `Check.checkDefaultConstructor`.
pub(crate) fn missing_constructors(
    units: &[Class],
    origins: &[usize],
    module: &crate::syntax::module::ModuleDeclaration,
    classes: &Classes<'_>,
    sources: &mut [super::SourceWarnings],
) {
    let visible = |class: &Class| class.flags & (PUBLIC | PROTECTED) != 0;
    for (class, &file) in units.iter().zip(origins) {
        let Some(sites) = class.hierarchy_sites.as_deref() else { continue };
        let default = |m: &Method| m.name == "<init>" && m.source_span.is_none();
        if !visible(class)
            || class.flags & (INTERFACE | ENUM) != 0
            || class.components.is_some()
            || class.local.is_some()
            || class.anonymous.is_some()
            || !class.methods.iter().any(default)
        {
            continue;
        }
        let mut owners = std::iter::successors(class.enclosing.as_deref(), |name| {
            classes.source_class(name)?.enclosing.as_deref()
        });
        if !owners.all(|name| classes.source_class(name).is_some_and(visible)) {
            continue;
        }
        let package = class.name.rsplit_once('/').map_or("", |(p, _)| p).replace('/', ".");
        if module.exports.iter().any(|e| e.package.name == package && e.targets.is_empty()) {
            sources[file].events.push(super::Warning {
                offset: sites.declaration,
                kind: super::WarningKind::MissingConstructor {
                    class: class.name.clone(),
                    module: module.name.clone(),
                },
            });
        }
    }
}

pub fn method(
    classes: &Classes<'_>,
    caller: &Class,
    owner: &Class,
    method: &Method,
    offset: Option<usize>,
    end: Option<usize>,
) {
    super::preview::historical_api(classes, &method.annotations, &owner.name, offset, || {
        let name = if method.name == "<init>" {
            owner.name.rsplit(['/', '$']).next().unwrap()
        } else {
            &method.name
        };
        crate::diagnostics::method_symbol(classes, method, name)
    });
    if classes.lint_restricted
        && let Some(offset) = offset
        && method
            .annotations
            .iter()
            .any(|a| a.type_use.is_none() && a.name == "jdk/internal/javac/Restricted")
        && let Some(index) = owner.methods.iter().position(|m| std::ptr::eq(m, method))
    {
        classes.warnings.borrow_mut().push(Warning {
            offset,
            kind: WarningKind::RestrictedMethod {
                owner: owner.name.clone(),
                method: index,
                order: end.unwrap_or(offset),
            },
        });
    }
    if method.deprecated
        && let Some(offset) = offset
        && let Some(mut usage) = method_use(classes, caller, owner, method)
    {
        usage.order = end.map(|end| (end, end, 0));
        classes.warnings.borrow_mut().push(Warning {
            offset,
            kind: WarningKind::Deprecated(usage),
        });
    }
}

/// Diamond uses the constructor javac synthesizes in `Resolve.findDiamond`.
pub fn constructor(
    classes: &Classes<'_>,
    caller: &Class,
    owner: &Class,
    method: &Method,
    offset: Option<usize>,
    diamond: bool,
) {
    if !diamond {
        return self::method(classes, caller, owner, method, offset, None);
    }
    if method.deprecated
        && let Some(offset) = offset
        && let Some(usage) = symbol_use(classes, caller, owner, method, true)
    {
        classes.warnings.borrow_mut().push(Warning {
            offset,
            kind: WarningKind::Deprecated(usage),
        });
    }
}

pub fn method_use(
    classes: &Classes<'_>,
    caller: &Class,
    owner: &Class,
    method: &Method,
) -> Option<Deprecation> {
    symbol_use(classes, caller, owner, method, false)
}

fn symbol_use(
    classes: &Classes<'_>,
    caller: &Class,
    owner: &Class,
    method: &Method,
    diamond: bool,
) -> Option<Deprecation> {
    if !method.deprecated || same_nest(classes, caller, owner) {
        return None;
    }
    let symbol = match owner.methods.iter().position(|m| std::ptr::eq(m, method)) {
        Some(index) => Symbol::Method(owner.name.clone(), index, diamond),
        None => {
            let (symbol, owner) = printed_method(classes, owner, method, diamond);
            Symbol::Printed(symbol, owner)
        }
    };
    let mut usage = Deprecation::new(symbol, &method.annotations, owner, classes);
    if usage.removal {
        let missing = classes.missing_parameter_annotation(owner, method).ok().flatten();
        usage.missing = missing.map(|name| (name, None));
    }
    Some(usage)
}
