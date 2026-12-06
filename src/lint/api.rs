use super::{Category, SourceWarnings, Warning, WarningKind};
use crate::annotation::{Annotation, TypeTarget, Value};
use crate::classpath::Classes;
use crate::hash::{HashMap, HashSet};
use crate::syntax::{Class, Field, Method};
use std::ops::Range;
use std::path::{Path, PathBuf};

#[derive(Clone)]
pub struct Deprecation {
    pub processing_order: Option<usize>,
    pub order: Option<(usize, usize, usize)>,
    pub annotation_scan: bool,
    symbol: String,
    owner: String,
    pub removal: bool,
}

impl Deprecation {
    pub(super) fn encode(&self, out: &mut super::events::Writer) {
        out.option(self.processing_order);
        out.option(self.order.map(|o| o.0));
        out.option(self.order.map(|o| o.1));
        out.option(self.order.map(|o| o.2));
        out.flag(self.annotation_scan);
        out.text(&self.symbol);
        out.text(&self.owner);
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
            symbol: input.text()?,
            owner: input.text()?,
            removal: input.flag()?,
        })
    }

    fn new(
        symbol: String,
        owner: String,
        annotations: &[Annotation],
        context: &Class,
        classes: &Classes<'_>,
    ) -> Self {
        let removal = annotations.iter().any(|a| {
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
        });
        Self {
            annotation_scan: false,
            processing_order: None,
            order: None,
            symbol,
            owner,
            removal,
        }
    }

    pub fn message(&self, raw: bool) -> String {
        let owner = if self.owner.is_empty() {
            if raw {
                "compiler.misc.unnamed.package"
            } else {
                "unnamed package"
            }
        } else {
            &self.owner
        };
        if raw {
            let suffix = if self.removal { ".for.removal" } else { "" };
            format!(
                "compiler.warn.has.been.deprecated{suffix}: {}, {owner}",
                self.symbol
            )
        } else {
            let (category, suffix) = if self.removal {
                ("removal", " and marked for removal")
            } else {
                ("deprecation", "")
            };
            format!(
                "warning: [{category}] {} in {owner} has been deprecated{suffix}",
                self.symbol
            )
        }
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
            let owner = fields.next().ok_or(invalid)?;
            let path = paths
                .entry(file)
                .or_insert_with(|| std::fs::canonicalize(file).unwrap_or_else(|_| file.into()));
            self.0.entry(path.clone()).or_default().push((
                position,
                Deprecation {
                    order: None,
                    annotation_scan: false,
                    processing_order: Some(order),
                    removal,
                    symbol: symbol.to_owned(),
                    owner: owner.to_owned(),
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
fn type_tree_order(mut left: &[[u8; 2]], mut right: &[[u8; 2]]) -> std::cmp::Ordering {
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

    /// Varsler om bruk av utfasede typer og om hjelpeklasser brukt utenfor sin egen kildefil.
    /// Varslene for typebruk i utsatte kropper (`spans`), fra den fulle parsingen av filen.
    /// Varslene for typebruk i utsatte kropper. `self` er fra parsingen av kroppene, `file`
    /// fra resten av filen.
    pub fn body_type_events(
        self,
        file: &SourceWarnings,
        classes: &Classes<'_>,
        warn_internal: bool,
    ) -> Vec<Warning> {
        // `file` er arvet i et fork-barn og skal ikke skrives, så listene lånes som kopier av
        // vektorhodene i stedet for å byttes inn. Ved panikk lekker `this`.
        let mut this = std::mem::ManuallyDrop::new(self);
        // SAFETY: kopiene leses bare, og legges bort uten å droppes før `file` kan endres.
        let own = unsafe {
            (
                std::mem::replace(&mut this.top_levels, std::ptr::read(&file.top_levels)),
                std::mem::replace(
                    &mut this.deferred_type_uses,
                    std::ptr::read(&file.deferred_type_uses),
                ),
            )
        };
        this.check_used_types(classes, &[], warn_internal, None);
        super::identity::resolve(&mut this, classes);
        std::mem::forget(std::mem::replace(&mut this.top_levels, own.0));
        std::mem::forget(std::mem::replace(&mut this.deferred_type_uses, own.1));
        std::mem::ManuallyDrop::into_inner(this).events
    }

    pub fn check_used_types(
        &mut self,
        classes: &Classes<'_>,
        annotations: &[crate::annotation::UseSite],
        warn_internal: bool,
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
        let preview_type = |class: &Class, offset| {
            super::preview::historical_api(
                classes,
                &class.annotations,
                &class.name,
                Some(offset),
                || classes.qualified_name(&class.name),
            )
        };
        for (name, offset) in std::mem::take(&mut self.preview_imports) {
            if let Ok(Some(class)) = classes.find(&name) {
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
            let internal = warn_internal
                && classes.source_class(&name).is_none()
                && name.rsplit_once('/').is_some_and(|(package, _)| {
                    classes
                        .system_modules()
                        .ok()
                        .and_then(|m| m.package_owner(package))
                        == Some("jdk.unsupported")
                });
            // De fleste typene gir ingenting i noen fil; `plain` husker dem.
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
                    self.events.push(Warning {
                        offset,
                        kind: WarningKind::Proprietary(classes.qualified_name(&name)),
                    });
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
                    self.events.push(Warning {
                        offset,
                        kind: WarningKind::AuxiliaryClass(
                            classes.qualified_name(&class.name),
                            file.clone(),
                        ),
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

fn same_package(a: &str, b: &str) -> bool {
    a.rsplit_once('/').map(|(p, _)| p) == b.rsplit_once('/').map(|(p, _)| p)
}

fn class_use(classes: &Classes<'_>, class: &Class) -> Deprecation {
    let name = &class.name;
    let symbol = classes.qualified_name(name);
    let owner = class
        .enclosing
        .as_ref()
        .map(|n| classes.qualified_name(n))
        .unwrap_or_else(|| {
            name.rsplit_once('/')
                .map_or(String::new(), |(p, _)| p.replace('/', "."))
        });
    Deprecation::new(symbol, owner, &class.annotations, class, classes)
}

pub fn qualifier(classes: &Classes<'_>, caller: &Class, class: &Class, offset: Option<usize>) {
    super::preview::historical_api(classes, &class.annotations, &class.name, offset, || {
        classes.qualified_name(&class.name)
    });
    if class.deprecated
        && let Some(offset) = offset
        && !same_nest(classes, caller, class)
    {
        classes.warnings.borrow_mut().push(Warning {
            offset,
            kind: WarningKind::Deprecated(class_use(classes, class)),
        });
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
    if field.deprecated
        && let Some(offset) = offset
        && !same_nest(classes, caller, owner)
    {
        classes.warnings.borrow_mut().push(Warning {
            offset,
            kind: WarningKind::Deprecated(Deprecation::new(
                field.name.clone(),
                classes.qualified_name(&owner.name),
                &field.annotations,
                owner,
                classes,
            )),
        });
    }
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

    let name = classes.display_name(&owner.name, raw);
    let symbol = crate::diagnostics::display_method_symbol(classes, method, &method.name, raw);
    let mut message = if raw {
        format!("compiler.warn.restricted.method: {name}, {symbol}")
    } else {
        format!(
            "warning: [restricted] {name}.{symbol} is a restricted method.\n  (Restricted methods are unsafe and, if used incorrectly, might crash the Java runtime or corrupt memory)"
        )
    };
    if (!raw || classes.where_clauses)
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

/// En diamant bruker konstruktøren javac syntetiserer i `Resolve.findDiamond`.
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
    let owner_name = classes.qualified_name(&owner.name);
    let symbol = if method.name != "<init>" {
        crate::diagnostics::method_symbol(classes, method, &method.name)
    } else if diamond {
        crate::diagnostics::diamond_constructor_symbol(classes, owner, method, &owner_name)
    } else {
        crate::diagnostics::method_symbol(classes, method, &owner_name)
    };
    Some(Deprecation::new(
        symbol,
        owner_name,
        &method.annotations,
        owner,
        classes,
    ))
}
