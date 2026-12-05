use super::*;
use crate::classpath::Classes;

pub(super) struct Single {
    pub(super) binary: String,
    pub(super) offset: usize,
    is_static: bool,
}

pub enum Check {
    Package(String),
    Static {
        owner: String,
        member: String,
        package: String,
    },
    StaticOwner,
    Canonical(String),
    Access(String),
    AccessThrough(String, String),
    Conflict(String, bool),
    DeclaredHere(String),
    Ambiguous {
        simple: String,
        first: String,
        other: String,
    },
}

pub(super) fn access_through_message(classes: &Classes, c: &str, owner: &str, raw: bool) -> String {
    let name = classes.qualified_name(c);
    let owner = classes.qualified_name(owner);
    if raw {
        format!("compiler.err.not.def.access.class.intf.cant.access: {name}, {owner}")
    } else {
        format!("{name} is inaccessible through {owner}")
    }
}

/// javacs `report.access` eller `not.def.public.cant.access` for en utilgjengelig klasse.
pub(crate) fn access_message(classes: &Classes, binary: &str, raw: bool) -> Result<String> {
    let class = classes.get(binary)?;
    let name = classes.qualified_name(binary);
    let owner = class
        .enclosing
        .as_ref()
        .map(|o| classes.qualified_name(o))
        .unwrap_or_else(|| {
            binary
                .rsplit_once('/')
                .map_or("", |p| p.0)
                .replace('/', ".")
        });
    Ok(crate::diagnostics::member_access_message(
        &name,
        &owner,
        class.flags,
        raw,
    ))
}

pub(crate) fn ambiguous_type_message(
    classes: &Classes,
    simple: &str,
    first: &str,
    other: &str,
    raw: bool,
) -> Result<String> {
    let describe = |binary: &str| -> Result<String> {
        let class = classes.get(binary)?;
        let kind = if class.flags & ANNOTATION != 0 {
            "class"
        } else {
            class.diagnostic_kind()
        };
        let name = classes.qualified_name(binary);
        let owner = class
            .enclosing
            .as_deref()
            .map(|n| classes.qualified_name(n))
            .unwrap_or_else(|| {
                binary
                    .rsplit_once('/')
                    .map_or(String::new(), |(p, _)| p.replace('/', "."))
            });
        Ok(if raw {
            format!("kindname.{kind}, {name}, {owner}")
        } else {
            format!("{kind} {name} in {owner}")
        })
    };
    let first = describe(first)?;
    let other = describe(other)?;
    Ok(if raw {
        format!("compiler.err.ref.ambiguous: {simple}, {first}, {other}")
    } else {
        format!("reference to {simple} is ambiguous\n  both {first} and {other} match")
    })
}

impl Imports {
    pub(crate) fn named_type_import(&self, simple: &str, binary: &str) -> bool {
        self.file
            .singles
            .get(simple)
            .is_some_and(|s| !s.is_static && s.binary == binary)
    }
}

impl Parser<'_> {
    fn single_import(
        &mut self,
        file: &mut FileImports,
        simple: &str,
        binary: String,
        offset: usize,
        is_static: bool,
    ) {
        if let Some(prior) = file.singles.get(simple) {
            if prior.binary != binary {
                if !(prior.is_static && is_static) {
                    self.checks.imports.push((
                        offset,
                        Check::Conflict(prior.binary.clone(), prior.is_static),
                    ));
                }
                file.ambiguous.entry(simple.into()).or_insert(binary);
            }
        } else {
            file.singles.insert(
                simple.into(),
                Single {
                    binary,
                    offset,
                    is_static,
                },
            );
        }
    }

    pub(super) fn ambiguous_import(&mut self, start: usize, name: &str, resolved: &str) {
        if let Some(other) = self.imports.file.ambiguous.get(name)
            && let Some(first) = self.imports.file.singles.get(name)
            && first.binary == resolved
        {
            self.checks.imports.push((
                self.words[start].0,
                Check::Ambiguous {
                    simple: name.into(),
                    first: resolved.into(),
                    other: other.clone(),
                },
            ));
        }
    }
    pub(super) fn import_declarations(&mut self) -> Result<Option<usize>> {
        let annotated_package = if self.peek() == "@" {
            self.words.iter().position(|(_, word)| *word == "package")
        } else {
            None
        };
        if let Some(start) = annotated_package {
            self.pos = start;
        }
        if self.take("package") {
            let offset = self.words[self.pos - 1].0;
            loop {
                let name = self.name()?;
                self.package.push_str(&name);
                self.package.push('/');
                if !self.take(".") {
                    break;
                }
            }
            self.need(";")?;
            let package = self.package.trim_end_matches('/').to_owned();
            self.package_issue(offset, package);
        }
        let mut file = FileImports::default();
        if self.source.implicit_str {
            file.static_members
                .insert("STR".into(), vec!["java/lang/StringTemplate".into()]);
        }
        while self.import_after_semicolons() {
            let offset = self.words[self.pos - 1].0;
            let is_static = self.take("static");
            let start = self.pos;
            let mut name = self.name()?;
            let mut wildcard = false;
            while self.take(".") {
                if self.take("*") {
                    wildcard = true;
                    break;
                }
                name.push('/');
                name.push_str(&self.name()?);
            }
            if !wildcard && !name.contains('/') {
                self.expected_after_token(DeclarationError::MissingImportDot);
                self.need(";")?;
                continue;
            }
            self.need(";")?;
            let (path, member) = if is_static && !wildcard {
                let (owner, member) = name.rsplit_once('/').unwrap();
                (owner, Some(member))
            } else {
                (name.as_str(), None)
            };
            let mut qualifiers = Vec::new();
            let root = Imports::package_root(path, |candidate| {
                Ok(self
                    .lookup
                    .qualified_type_flags(
                        self.package.trim_end_matches('/'),
                        candidate,
                        path,
                        wildcard && !is_static,
                    )?
                    .is_some())
            })?;
            let binary = match root {
                Some(r) => match path.get(r.len() + 1..) {
                    Some(rest) => Imports::member_path(
                        r.into(),
                        rest,
                        self.lookup.member,
                        Some(&mut qualifiers),
                    )?,
                    None => Some(r.into()),
                },
                None => None,
            };
            let Some(binary) = binary else {
                if root.is_none() && wildcard && !is_static {
                    (self.lookup.check_package)(path)?;
                    self.checks
                        .imports
                        .push((offset, Check::Package(path.into())));
                    let import = OnDemand::Package(path.into());
                    if path != "java/lang" && !file.on_demand.contains(&import) {
                        file.on_demand.push(import);
                    }
                } else {
                    self.missing_type(start, path, true, &[])?;
                    if member.is_some() {
                        self.checks.imports.push((offset, Check::StaticOwner));
                    }
                }
                continue;
            };
            let last_dot = start + path.bytes().filter(|&b| b == b'/').count() * 2 - 1;
            if qualifiers
                .iter()
                .chain(std::iter::once(&binary))
                .enumerate()
                .any(|(i, name)| self.bad_binary(last_dot - (qualifiers.len() - i) * 2, name))
            {
                if member.is_some() {
                    self.checks.imports.push((offset, Check::StaticOwner));
                }
                continue;
            }
            let mut invalid_qualifier = false;
            for index in 0..=qualifiers.len() {
                let dot = last_dot - (qualifiers.len() - index) * 2;
                if self.words[dot + 1].1 == "yield" {
                    let offset = self.words[dot].0;
                    self.restricted_yield_reference(offset, false);
                    invalid_qualifier |=
                        self.release >= 14 && (index < qualifiers.len() || member.is_some());
                    // Enkeltimporten attribuerer kvalifikatoren også når medlemstypen importeres.
                    if self.release < 14 && !wildcard && !is_static && index < qualifiers.len() {
                        self.warn_yield_reference(offset);
                    }
                }
            }
            if invalid_qualifier {
                if member.is_some() {
                    self.checks.imports.push((offset, Check::StaticOwner));
                }
                continue;
            }
            let package = self.package.trim_end_matches('/');
            for (i, q) in qualifiers.iter().enumerate() {
                let dot = last_dot - (qualifiers.len() - i) * 2;
                self.warnings.use_type(q, self.words[dot].0);
            }
            if self.release < 9 || wildcard || is_static {
                self.warnings.use_type(&binary, self.words[last_dot].0);
            } else if self.lookup.historical_signatures {
                self.warnings
                    .preview_imports
                    .push((binary.clone(), self.words[last_dot].0));
            }
            let mut inaccessible = None;
            for (index, q) in qualifiers
                .iter()
                .chain(std::iter::once(&binary))
                .enumerate()
            {
                if (self.lookup.flags)(q)?
                    .is_some_and(|flags| !import_accessible(flags, q, package))
                {
                    inaccessible = Some((index, q));
                    break;
                }
            }
            if let Some((index, q)) = inaccessible {
                if index == 0 && wildcard && !is_static {
                    self.checks
                        .imports
                        .push((offset, Check::Package(path.into())));
                } else if q != &binary {
                    self.checks.imports.push((
                        self.words[last_dot].0,
                        Check::AccessThrough(binary.clone(), q.clone()),
                    ));
                } else {
                    self.checks
                        .imports
                        .push((self.words[last_dot].0, Check::Access(q.clone())));
                }
                if member.is_some() {
                    self.checks.imports.push((offset, Check::StaticOwner));
                }
                continue;
            } else if let Some(first) = qualifiers.first()
                && format!("{first}{}", path[first.len()..].replace('/', "$")) != binary
            {
                self.checks
                    .imports
                    .push((self.words[last_dot].0, Check::Canonical(binary.clone())));
            }
            if let Some(member) = member {
                if let Some(nested) = (self.lookup.member)(&binary, member)?
                    && let Some(flags) = (self.lookup.flags)(&nested)?
                    && statically_importable(flags, &nested, package)
                {
                    self.single_import(&mut file, member, nested, offset, true);
                } else {
                    self.checks.imports.push((
                        offset,
                        Check::Static {
                            owner: binary.clone(),
                            member: member.into(),
                            package: package.into(),
                        },
                    ));
                }
                let owners = file.static_members.entry(member.into()).or_default();
                if !owners.contains(&binary) {
                    owners.push(binary);
                }
            } else if wildcard {
                let import = if is_static {
                    if !file.static_wildcards.contains(&binary) {
                        file.static_wildcards.push(binary.clone());
                    }
                    OnDemand::Static(binary)
                } else {
                    OnDemand::Type(binary)
                };
                if !file.on_demand.contains(&import) {
                    file.on_demand.push(import);
                }
            } else {
                self.single_import(
                    &mut file,
                    path.rsplit('/').next().unwrap(),
                    binary,
                    offset,
                    false,
                );
            }
        }
        self.imports.file = Rc::new(file);
        Ok(annotated_package)
    }
}

pub fn check(
    sources: &[SourceChecks],
    classes: &Classes<'_>,
    raw: bool,
    mut report: impl FnMut(usize, usize, String),
) -> Result<()> {
    let mut packages = HashMap::new();
    for checks in sources {
        for (_, check) in &checks.imports {
            if let Check::Package(p) = check
                && !packages.contains_key(p.as_str())
            {
                packages.insert(p.as_str(), classes.has_package(p, false)?);
            }
        }
    }
    for (file, checks) in sources.iter().enumerate() {
        for (offset, check) in &checks.imports {
            let msg = match check {
                Check::Package(p) => {
                    if packages[p.as_str()]
                        || classes.source_level < 9
                            && (classes.legacy_subpackage_seen(p)
                                || packages.iter().any(|(child, found)| {
                                    *found
                                        && child.strip_prefix(p).is_some_and(|s| s.starts_with('/'))
                                }))
                    {
                        continue;
                    }
                    let p = p.replace('/', ".");
                    if raw {
                        format!("compiler.err.doesnt.exist: {p}")
                    } else {
                        format!("package {p} does not exist")
                    }
                }
                Check::Static {
                    owner,
                    member,
                    package,
                } => {
                    let Some(c) = classes.find(owner)? else {
                        continue;
                    };
                    if has_static(classes, c, member, package)? {
                        continue;
                    }
                    let name = classes.qualified_name(owner);
                    let kind = if c.flags & ANNOTATION != 0 {
                        "annotation"
                    } else if c.flags & INTERFACE != 0 {
                        "interface"
                    } else {
                        "class"
                    };
                    if raw {
                        format!(
                            "compiler.err.cant.resolve.location: kindname.static, {member}, null, null, (compiler.misc.location: kindname.{kind}, {name}, null)"
                        )
                    } else {
                        format!("cannot find static member {member} in {name}")
                    }
                }
                Check::StaticOwner => if raw {
                    "compiler.err.static.imp.only.classes.and.interfaces"
                } else {
                    "static import only from classes and interfaces"
                }
                .into(),
                Check::Canonical(c) => {
                    let name = classes.qualified_name(c);
                    if raw {
                        format!("compiler.err.import.requires.canonical: {name}")
                    } else {
                        format!("import requires canonical name {name}")
                    }
                }
                Check::Access(c) => access_message(classes, c, raw)?,
                Check::AccessThrough(c, owner) => access_through_message(classes, c, owner, raw),
                Check::Conflict(c, is_static) => {
                    let name = classes.qualified_name(c);
                    let kind = if *is_static { "static." } else { "" };
                    if raw {
                        format!("compiler.err.already.defined.{kind}single.import: {name}")
                    } else {
                        format!("conflicting import with {name}")
                    }
                }
                Check::DeclaredHere(name) => {
                    if raw {
                        format!("compiler.err.already.defined.this.unit: {name}")
                    } else {
                        format!("{name} is already defined in this compilation unit")
                    }
                }
                Check::Ambiguous {
                    simple,
                    first,
                    other,
                } => ambiguous_type_message(classes, simple, first, other, raw)?,
            };
            report(file, *offset, msg);
        }
    }
    Ok(())
}

fn has_static(classes: &Classes<'_>, owner: &Class, name: &str, package: &str) -> Result<bool> {
    if let Some(nested) = classes.member_type(&owner.name, name)?
        && let Some(class) = classes.find(&nested)?
        && statically_importable(class.flags, &nested, package)
    {
        return Ok(true);
    }
    let mut pending = vec![(owner, true, true, true)];
    let mut seen = HashSet::new();
    while let Some((c, fields, methods, same_package)) = pending.pop() {
        if !seen.insert((c.name.as_str(), fields, methods, same_package)) {
            continue;
        }
        let field = if fields {
            classes.entered_field(c, name, None)?
        } else {
            None
        };
        let importable = |flags| {
            statically_importable(flags, &c.name, package)
                && (same_package || flags & (PUBLIC | PROTECTED) != 0)
        };
        if field.is_some_and(|f| importable(f.flags))
            || methods
                && c.methods
                    .iter()
                    .any(|m| m.name == name && importable(m.flags))
        {
            return Ok(true);
        }
        let fields = fields && field.is_none();
        if fields {
            for i in &c.interfaces {
                if let Some(parent) = classes.find(i)? {
                    pending.push((
                        parent,
                        true,
                        false,
                        same_package
                            && c.name.rsplit_once('/').map(|p| p.0)
                                == i.rsplit_once('/').map(|p| p.0),
                    ));
                }
            }
        }
        if (fields || methods)
            && let Some(p) = &c.parent
            && p != "java/lang/Object"
            && let Some(parent) = classes.find(p)?
        {
            pending.push((
                parent,
                fields,
                methods,
                same_package
                    && c.name.rsplit_once('/').map(|p| p.0) == p.rsplit_once('/').map(|p| p.0),
            ));
        }
    }
    Ok(false)
}

impl Parser<'_> {
    /// Tar `import`, også etter overflødige `;` foran, som javac melder fra release 21 og
    /// ellers varsler om.
    fn import_after_semicolons(&mut self) -> bool {
        let start = self.pos;
        while self.peek() == ";" {
            self.pos += 1;
        }
        if !self.take("import") {
            self.pos = start;
            return false;
        }
        if self.pos - 1 > start {
            let offset = self.words[start].0;
            if self.release >= 21 {
                self.report_syntax_error(offset, DeclarationError::ExtraneousSemicolon);
            } else {
                self.warnings.events.push(crate::lint::Warning {
                    offset,
                    kind: crate::lint::WarningKind::ExtraneousSemicolon,
                });
            }
        }
        true
    }
}
