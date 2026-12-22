use super::*;
use crate::classpath::Classes;

#[derive(PartialEq)]
pub(super) struct Single {
    name: Rc<str>,
    binary: Rc<str>,
    offset: usize,
    /// Hash of `name`, the primary key for sorting and searching the list.
    key: u32,
    is_static: bool,
}

impl super::Imports {
    /// The top-level classes that the file's imports name, in order, those on demand last.
    pub(crate) fn completed_classes<'a>(&'a self, checks: &'a [(usize, Check)]) -> Vec<&'a str> {
        fn top_level(binary: &str) -> &str {
            let package = binary.rfind('/').map_or(0, |i| i + 1);
            binary[package..].find('$').map_or(binary, |i| &binary[..package + i])
        }
        let statics = checks.iter().filter_map(|(offset, check)| match check {
            Check::Static { owner, .. } => Some((*offset, owner.as_str())),
            _ => None,
        });
        let singles = self.file.singles.iter().map(|s| (s.offset, &*s.binary));
        let mut named: Vec<_> = singles.chain(statics).collect();
        named.sort_unstable();
        let on_demand = self.file.on_demand.iter().filter_map(|import| match import {
            super::resolve::OnDemand::Type(name) | super::resolve::OnDemand::Static(name) => {
                Some(name.as_str())
            }
            super::resolve::OnDemand::Package(_) => None,
        });
        named.into_iter().map(|(_, name)| name).chain(on_demand).map(top_level).collect()
    }
}

impl Single {
    /// The class of an imported member type, with the import's offset.
    pub(super) fn member_owner(&self) -> Option<(usize, &str)> {
        let (owner, _) = self.binary.rsplit_once('$')?;
        (!self.is_static).then_some((self.offset, owner))
    }
}

fn key(name: &str) -> u32 {
    (std::hash::BuildHasher::hash_one(&crate::hash::BuildFx::default(), name) >> 32) as u32
}

thread_local! {
    static NAMES: std::cell::RefCell<crate::hash::HashSet<Rc<str>>> = Default::default();
}

/// The same imported name occurs across files, so share a single copy.
fn intern(name: &str) -> Rc<str> {
    NAMES.with_borrow_mut(|names| {
        if let Some(name) = names.get(name) {
            return name.clone();
        }
        let name: Rc<str> = name.into();
        names.insert(name.clone());
        name
    })
}

fn groups(singles: &[Single]) -> impl DoubleEndedIterator<Item = &[Single]> {
    singles.chunk_by(|a, b| a.offset == b.offset)
}

#[derive(PartialEq)]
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
    ModuleNotFound(String),
    /// The module importing (`None` if unnamed) and the imported module.
    ModuleNotRead(Option<String>, String),
}

impl Check {
    /// Whether javac reports the error once the file's first class is complete, not while it
    /// resolves the import.
    pub fn deferred(&self) -> bool {
        matches!(
            self,
            Check::Conflict(..) | Check::DeclaredHere(_) | Check::Static { .. } | Check::Package(_)
        )
    }
}

pub(super) fn access_through_message(classes: &Classes, c: &str, owner: &str, raw: bool) -> String {
    let name = classes.qualified_name(c);
    let owner = classes.qualified_name(owner);
    crate::messages::diag!(raw, "compiler.err.not.def.access.class.intf.cant.access", name, owner)
}

/// javac's `report.access` or `not.def.public.cant.access` for an inaccessible class.
pub(crate) fn access_message(classes: &Classes, binary: &str, raw: bool) -> Result<String> {
    let error = crate::diagnostics::BodyError::inaccessible_type(classes, classes.get(binary)?);
    Ok(if raw {
        error.raw_message(classes)
    } else {
        error.plain_message(classes)
    })
}

pub(crate) fn ambiguous_type_message(
    classes: &Classes,
    simple: &str,
    first: &str,
    other: &str,
    raw: bool,
) -> Result<String> {
    use crate::diagnostics::names;
    let mut names = names::SimpleNames::new(true);
    for class in [first, other] {
        names.add_symbol(classes, class);
        if let Some(owner) = classes.get(class)?.enclosing.as_deref() {
            names.add_symbol(classes, owner);
        }
    }
    let symbol = |binary: &str| {
        if raw { names::raw_symbol(classes, binary) } else { names.display_symbol(classes, binary) }
    };
    let describe = |binary: &str| -> Result<[String; 3]> {
        let class = classes.get(binary)?;
        let kind = if class.flags & ANNOTATION != 0 {
            "class"
        } else {
            class.diagnostic_kind()
        };
        let name = symbol(binary);
        let owner = class
            .enclosing
            .as_deref()
            .map(&symbol)
            .unwrap_or_else(|| match binary.rsplit_once('/') {
                Some((p, _)) => p.replace('/', "."),
                None => crate::messages::diag!(raw, "compiler.misc.unnamed.package"),
            });
        Ok([crate::messages::kind(raw, kind), name, owner])
    };
    let [k1, n1, o1] = describe(first)?;
    let [k2, n2, o2] = describe(other)?;
    Ok(crate::messages::diag!(raw, "compiler.err.ref.ambiguous", simple, k1, n1, o1, k2, n2, o2))
}

impl FileImports {
    fn add_single(
        &mut self,
        simple: &str,
        types: impl IntoIterator<Item = String>,
        offset: usize,
        is_static: bool,
    ) {
        let name = intern(simple);
        let key = key(simple);
        self.singles.extend(types.into_iter().map(|binary| Single {
            name: name.clone(),
            key,
            binary: intern(&binary),
            offset,
            is_static,
        }));
    }

    /// Single imports of `name` in source order.
    fn named(&self, name: &str) -> &[Single] {
        if self.singles.is_empty() {
            return &[];
        }
        let key = key(name);
        let start = self
            .singles
            .partition_point(|s| (s.key, &*s.name) < (key, name));
        let len = self.singles[start..].partition_point(|s| s.key == key && &*s.name == name);
        &self.singles[start..start + len]
    }

    pub(super) fn check_singles(&self, classes: &[Class], checks: &mut Vec<(usize, Check)>) {
        let declared: HashMap<_, _> = classes
            .iter()
            .filter_map(|c| {
                let name = c.name.rsplit('/').next().unwrap();
                (c.enclosing.is_none() && !self.named(name).is_empty()).then_some((name, &c.name))
            })
            .collect();
        let mut conflicts = Vec::new();
        for singles in self.singles.chunk_by(|a, b| a.name == b.name) {
            let local = declared.get(&*singles[0].name);
            if singles.len() == 1 && local.is_none() {
                continue;
            }
            let mut ordinary = [None::<&Single>; 2];
            let mut statics = ordinary;
            for group in groups(singles) {
                for candidate in group.iter().rev() {
                    let clash = ordinary
                        .iter()
                        .chain(statics.iter().filter(|_| !candidate.is_static))
                        .flatten()
                        .find(|s| s.binary != candidate.binary);
                    let check = if let Some(s) = clash {
                        Check::Conflict(s.binary.to_string(), s.is_static)
                    } else if let Some(local) = local
                        && ***local != *candidate.binary
                    {
                        Check::DeclaredHere(local.replace('/', "."))
                    } else {
                        continue;
                    };
                    conflicts.push((candidate.offset, check));
                    break;
                }
                for candidate in group.iter().rev() {
                    let recent = if candidate.is_static {
                        &mut statics
                    } else {
                        &mut ordinary
                    };
                    if recent[0].is_none_or(|s| s.binary != candidate.binary) {
                        *recent = [Some(candidate), recent[0]];
                    }
                }
            }
        }
        conflicts.sort_unstable_by_key(|&(offset, _)| offset);
        checks.extend(conflicts);
    }

    /// A single static import of a type `name` other than `declared`, which javac's Attr finds
    /// ambiguous with the class of the same name declared in the file.
    pub(super) fn static_type_clash(&self, name: &str, declared: &str) -> Option<String> {
        self.named(name)
            .iter()
            .find(|s| s.is_static && *s.binary != *declared)
            .map(|s| s.binary.to_string())
    }

    pub(super) fn resolve_single(
        &self,
        name: &str,
        phase: ImportPhase,
    ) -> std::result::Result<Option<String>, TypeLookupError> {
        fn resolve<'a>(
            name: &str,
            mut types: impl Iterator<Item = &'a Single>,
        ) -> std::result::Result<Option<String>, TypeLookupError> {
            let first = &types.next().unwrap().binary;
            if let Some(other) = types.find(|s| s.binary != *first) {
                return Err(TypeLookupError::Ambiguous(
                    name.into(),
                    [String::from(&**first), String::from(&*other.binary)],
                ));
            }
            Ok(Some(String::from(&**first)))
        }

        let singles = self.named(name);
        if singles.is_empty() {
            return Ok(None);
        }
        if singles.len() == 1 {
            return Ok(Some(String::from(&*singles[0].binary)));
        }
        match phase {
            ImportPhase::Enter => resolve(name, groups(singles).flat_map(|g| g.iter().rev())),
            ImportPhase::Attr => resolve(name, singles.iter()),
        }
    }
}

impl Imports {
    pub(crate) fn on_demand_packages(&self) -> impl Iterator<Item = &str> {
        self.file.on_demand.iter().filter_map(|import| match import {
            OnDemand::Package(name) => Some(&**name),
            _ => None,
        })
    }

    fn single_imports<'a>(
        &'a self,
        checks: Option<&'a SourceChecks>,
        select: impl Fn(&'a Single) -> Option<&'a str>,
    ) -> Vec<(usize, &'a str)> {
        let mut singles: Vec<_> = self
            .file
            .singles
            .iter()
            .filter_map(|s| Some((s.offset, select(s)?)))
            .collect();
        if let Some(checks) = checks {
            singles.extend(
                checks
                    .imports
                    .iter()
                    .filter_map(|(offset, check)| match check {
                        Check::Static { owner, .. } => Some((*offset, owner.as_str())),
                        _ => None,
                    }),
            );
        }
        singles.sort_by_key(|s| s.0);
        singles
    }

    pub(super) fn single_owners<'a>(&'a self, checks: &'a SourceChecks) -> impl Iterator<Item = &'a str> {
        self.single_imports(Some(checks), |s| s.binary.strip_suffix(&*s.name)?.strip_suffix('$'))
            .into_iter()
            .map(|s| s.1)
    }

    pub(crate) fn imported_types<'a>(&'a self, checks: Option<&'a SourceChecks>) -> Vec<&'a str> {
        self.single_imports(checks, |s| Some(&s.binary))
            .into_iter()
            .map(|s| s.1)
            .chain(self.file.on_demand.iter().filter_map(|i| match i {
                OnDemand::Type(n) | OnDemand::Static(n) => Some(n.as_str()),
                OnDemand::Package(_) => None,
            }))
            .collect()
    }

    pub(crate) fn named_type_import(&self, simple: &str, binary: &str) -> bool {
        self.file
            .named(simple)
            .iter()
            .any(|s| !s.is_static && &*s.binary == binary)
    }
}

/// State left by `import_declarations` in the hierarchy pass so `parse` can reuse the resolved
/// imports.
pub struct ImportPrelude {
    package: String,
    file: crate::parallel::Inherited<FileImports>,
    pos: usize,
    checks: Vec<(usize, Check)>,
    enter_issues: Vec<missing::EnterIssue>,
    used_types: HashMap<Rc<str>, Vec<usize>>,
    preview_imports: Vec<(String, usize)>,
}

/// For debugging, `RAVAC_CHECK_IMPORTS=1` resolves imports again and stops on a mismatch.
fn check_preludes() -> bool {
    crate::options::env().check_imports
}

impl Parser<'_> {
    /// State just after `import_declarations` in a new parser. Returns `None` if imports left more
    /// state than `ImportPrelude` carries.
    pub(super) fn take_import_prelude(&mut self) -> Option<ImportPrelude> {
        let plain = self.source.lexical_errors.is_empty()
            && self.declaration_errors.is_empty()
            && self.header_errors.is_empty()
            && self.syntax_error.is_none()
            && self.syntax_error_end.is_none()
            && self.checks.parse_warnings.is_empty()
            && self.warnings.events.is_empty()
            && self.checks.enter_issues.len() == usize::from(!self.package.is_empty());
        plain.then(|| ImportPrelude {
            package: self.package.clone(),
            file: self.imports.file.clone(),
            pos: self.pos,
            checks: std::mem::take(&mut self.checks.imports),
            enter_issues: std::mem::take(&mut self.checks.enter_issues),
            used_types: std::mem::take(&mut self.warnings.used_types),
            preview_imports: std::mem::take(&mut self.warnings.preview_imports),
        })
    }

    /// Runs `import_declarations` or reuses its result from the hierarchy pass.
    pub(super) fn imports_or_prelude(
        &mut self,
        prelude: Option<ImportPrelude>,
    ) -> Result<Option<usize>> {
        let Some(prelude) = prelude else {
            return self.import_declarations();
        };
        if check_preludes() {
            let package = self.import_declarations()?;
            assert!(
                package.is_none()
                    && self.package == prelude.package
                    && *self.imports.file == *prelude.file
                    && self.pos == prelude.pos
                    && self.checks.imports == prelude.checks
                    && self.checks.enter_issues.len() == prelude.enter_issues.len()
                    && self.warnings.used_types == prelude.used_types
                    && self.warnings.preview_imports == prelude.preview_imports
                    && self.declaration_errors.is_empty()
                    && self.header_errors.is_empty()
                    && self.checks.parse_warnings.is_empty()
                    && self.warnings.events.is_empty(),
                "import prelude diverged in package '{}'",
                self.package
            );
            return Ok(None);
        }
        self.package = prelude.package;
        self.imports.file = prelude.file;
        self.pos = prelude.pos;
        self.checks.imports = prelude.checks;
        self.checks.enter_issues = prelude.enter_issues;
        self.warnings.used_types = prelude.used_types;
        self.warnings.preview_imports = prelude.preview_imports;
        Ok(None)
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
                let name = self.name_word()?;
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
        let mut file = FileImports {
            base_imports: self.source.base_imports.clone(),
            ..Default::default()
        };
        if self.source.implicit_str {
            file.static_members
                .insert("STR".into(), vec!["java/lang/StringTemplate".into()]);
        }
        let mut module_packages = Vec::new();
        while self.import_after_semicolons() {
            let offset = self.words[self.pos - 1].0;
            if self.source.module_imports_allowed()
                && self.peek() == "module"
                && identifier(self.words[self.pos + 1].1)
            {
                self.pos += 1;
                let mut name = self.name_word()?.into_owned();
                while self.take(".") {
                    name.push('.');
                    name.push_str(&self.name_word()?);
                }
                self.need(";")?;
                match self.source.module_imports.get(&name) {
                    Some(crate::classpath::ModuleImport::Found { packages, unread }) => {
                        if let Some(reader) = unread {
                            self.checks
                                .imports
                                .push((offset, Check::ModuleNotRead(reader.clone(), name)));
                        }
                        for package in packages {
                            if !module_packages.contains(package) {
                                module_packages.push(package.clone());
                            }
                        }
                    }
                    _ => self
                        .checks
                        .imports
                        .push((offset, Check::ModuleNotFound(name))),
                }
                continue;
            }
            let is_static = self.take("static");
            let start = self.pos;
            let mut name = self.name_word()?.into_owned();
            let mut qualifier_offset = self.words[start].0;
            let mut wildcard = false;
            while self.take(".") {
                if self.take("*") {
                    wildcard = true;
                    break;
                }
                qualifier_offset = self.words[self.pos - 1].0;
                name.push('/');
                name.push_str(&self.name_word()?);
            }
            if !wildcard && !name.contains('/') {
                self.expected_after_token(DeclarationError::MissingImportDot);
                self.need(";")?;
                continue;
            }
            self.need(";")?;
            let package_offset = if self.source.compiler_release >= 23 {
                qualifier_offset
            } else {
                offset
            };
            let (path, member) = if is_static && !wildcard {
                let (owner, member) = name.rsplit_once('/').unwrap();
                (owner, Some(member))
            } else {
                (name.as_str(), None)
            };
            let mut qualifiers = Vec::new();
            let root = Imports::import_root(
                path,
                self.package.trim_end_matches('/'),
                wildcard && !is_static,
                self.lookup,
            )?;
            let binary = match root {
                Some(r) => match path.get(r.len() + 1..) {
                    Some(rest) => Imports::member_path(
                        r.into(),
                        rest,
                        self.lookup.import_member(),
                        Some(&mut qualifiers),
                    )?,
                    None => Some(r.into()),
                },
                None => None,
            };
            let Some(binary) = binary else {
                if root.is_none() && wildcard && !is_static {
                    if (self.lookup.check_import)(path).is_err() {
                        // javac reports the hidden package and still imports its classes.
                        let location =
                            missing::Location::InvisiblePackage(path.into(), qualifier_offset, String::new());
                        self.record_missing_type(qualifier_offset, "*", location, vec![]);
                        self.checks.hidden_packages.push(path.into());
                    } else {
                        self.checks
                            .imports
                            .push((package_offset, Check::Package(path.into())));
                    }
                    let import = OnDemand::Package(path.into());
                    if path != "java/lang" && !file.on_demand.contains(&import) {
                        file.on_demand.push(import);
                    }
                } else {
                    self.missing_type(start, path, true, &[])?;
                    // javac's import phase reports this right after the missing owner.
                    if member.is_some() {
                        self.invalid_type_use(offset, DeclarationError::StaticImportOwner);
                    } else if !wildcard
                        && let Some((package, simple)) = path.rsplit_once('/')
                        && (self.lookup.check_package)(package).is_err()
                        && (self.lookup.package_type)(path, PackageLookup::Qualified)?.is_some()
                    {
                        // javac reports no use of the imported class of a hidden package.
                        file.add_single(simple, [path.to_owned()], offset, false);
                        self.checks.hidden_imports.push(path.to_owned());
                    }
                }
                continue;
            };
            if let Some(reads) = &mut self.checks.header_reads {
                reads.imports.extend(qualifiers.iter().cloned());
                if is_static || wildcard {
                    reads.imports.push(binary.clone());
                }
            }
            let last_dot = start + path.bytes().filter(|&b| b == b'/').count() * 2 - 1;
            if qualifiers
                .iter()
                .chain(std::iter::once(&binary))
                .enumerate()
                .any(|(i, name)| self.bad_binary(last_dot - (qualifiers.len() - i) * 2, name))
            {
                let bad = self.checks.enter_issues.last();
                if let Some((issue, name)) = bad.and_then(|issue| Some((issue, issue.bad_class()?))) {
                    self.checks.bad_imports.push((issue.offset, name.to_owned()));
                }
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
                    // A single import attributes the qualifier even when importing the member type.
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
            } else if self.source.preview || self.lookup.historical_signatures
                || crate::lint::api::maybe_proprietary(&binary)
            {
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
                        .push((package_offset, Check::Package(path.into())));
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
                let types = (self.lookup.static_import_types)(&binary, member, package)?;
                if !types.is_empty() {
                    file.add_single(member, types, offset, true);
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
                file.add_single(path.rsplit('/').next().unwrap(), [binary], offset, false);
            }
        }
        if !module_packages.is_empty() {
            // javac searches the most recently imported package first.
            let base = file.base_imports.as_deref().unwrap_or_default();
            module_packages.retain(|p| !base.contains(p));
            module_packages.reverse();
            module_packages.extend(base.iter().cloned());
            file.base_imports = Some(module_packages.into());
        }
        file.singles
            .sort_by(|a, b| (a.key, &a.name).cmp(&(b.key, &b.name)));
        file.singles = exact(&mut file.singles);
        if file.singles.iter().any(|s| s.is_static) {
            file.top_level = Source::scan_types(&self.words, self.release, None, |_| {})
                .into_iter()
                .filter(|d| d.owner.is_none())
                .map(|d| d.name)
                .collect();
        }
        self.imports.file = crate::parallel::Inherited::new(file);
        Ok(annotated_package)
    }
}

pub fn check(
    sources: &[SourceChecks],
    classes: &Classes<'_>,
    raw: bool,
    bad_classes: &mut HashSet<String>,
    mut report: impl FnMut(usize, usize, String),
) -> Result<()> {
    let mut packages = HashMap::default();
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
        let phase = |check: &Check| match check {
            Check::Conflict(..) | Check::DeclaredHere(_) => 1,
            Check::Static { .. } => 2,
            Check::Package(_) => 3,
            _ => 0,
        };
        let ordered = (0..=3).flat_map(|stage| {
            checks
                .imports
                .iter()
                .filter(move |(_, c)| phase(c) == stage)
        });
        for (offset, check) in ordered {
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
                    crate::messages::diag!(raw, "compiler.err.doesnt.exist", p)
                }
                Check::Static {
                    owner,
                    member,
                    package,
                } => {
                    let Some(c) = classes.find(owner)? else {
                        continue;
                    };
                    let found = has_static(classes, c, member, package)?;
                    // javac looks for the member in all supertypes.
                    if let Some(bad) = classes.bad_member_owner(c)? {
                        if bad_classes.insert(bad.clone()) {
                            report(file, *offset, classes.bad_class_message(&bad, raw));
                        }
                        continue;
                    }
                    if found {
                        continue;
                    }
                    let name = classes.qualified_name(owner);
                    // javac's `Kinds.kindName` of the class symbol.
                    let kind = if c.flags & (ANNOTATION | INTERFACE) == INTERFACE {
                        "interface"
                    } else if c.flags & (ANNOTATION | ENUM) == ENUM {
                        "enum"
                    } else if c.flags & ANNOTATION == 0 && c.components.is_some() {
                        "record"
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
                Check::StaticOwner => crate::messages::diag!(raw, "compiler.err.static.imp.only.classes.and.interfaces")
                .into(),
                Check::Canonical(c) => {
                    let name = classes.qualified_name(c);
                    crate::messages::diag!(raw, "compiler.err.import.requires.canonical", name)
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
                    crate::messages::diag!(raw, "compiler.err.already.defined.this.unit", name)
                }
                Check::Ambiguous {
                    simple,
                    first,
                    other,
                } => ambiguous_type_message(classes, simple, first, other, raw)?,
                Check::ModuleNotFound(name) => {
                    crate::messages::diag!(raw, "compiler.err.import.module.not.found", name)
                }
                Check::ModuleNotRead(Some(reader), name) => {
                    crate::messages::diag!(raw, "compiler.err.import.module.does.not.read", reader, name)
                }
                Check::ModuleNotRead(None, name) => {
                    crate::messages::diag!(raw, "compiler.err.import.module.does.not.read.unnamed", name)
                }
            };
            report(file, *offset, msg);
        }
    }
    Ok(())
}

fn has_static(classes: &Classes<'_>, owner: &Class, name: &str, package: &str) -> Result<bool> {
    if !classes
        .static_import_types(&owner.name, name, package)?
        .is_empty()
        || !classes
            .static_import_fields(owner, name, package)?
            .is_empty()
    {
        return Ok(true);
    }
    let mut class = owner;
    let mut seen = HashSet::default();
    let mut same_package_path = true;
    while seen.insert(class.name.as_str()) {
        if class.methods.iter().any(|m| {
            m.name == name
                && statically_importable(m.flags, &class.name, package)
                && (same_package_path || m.flags & (PUBLIC | PROTECTED) != 0)
        }) {
            return Ok(true);
        }
        let Some(name) = class.parent.as_deref() else {
            break;
        };
        let Some(parent) = classes.find(name)? else {
            break;
        };
        same_package_path &=
            class.name.rsplit_once('/').map(|p| p.0) == parent.name.rsplit_once('/').map(|p| p.0);
        class = parent;
    }
    Ok(false)
}

impl Source<'_> {
    /// Module imports are standard from release 25 and a preview feature in 23 and 24.
    pub(super) fn module_imports_allowed(&self) -> bool {
        self.release >= 25 || self.release >= 23 && self.preview
    }

    /// Names of the modules in `import module` declarations.
    pub fn module_import_names(&self) -> Vec<String> {
        if !self.module_imports_allowed() {
            return Vec::new();
        }
        let words: &[crate::syntax::words::Word<'_>] = &self.words;
        let mut names = Vec::new();
        for (i, window) in words.windows(3).enumerate() {
            if window[0].1 != "import" || window[1].1 != "module" || !identifier(window[2].1) {
                continue;
            }
            let mut name = String::new();
            for &(_, word) in &words[i + 2..] {
                if word == ";" || !(word == "." || identifier(word)) {
                    break;
                }
                name.push_str(word);
            }
            names.push(name);
        }
        names
    }
}

impl Parser<'_> {
    /// Consumes `import` after any redundant leading `;`. javac reports these as errors from
    /// release 21 and warnings on earlier releases.
    fn import_after_semicolons(&mut self) -> bool {
        let start = self.pos;
        while self.peek() == ";" {
            self.pos += 1;
        }
        if self.peek() != "import" {
            self.pos = start;
            return false;
        }
        if self.pos > start {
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
        self.pos += 1;
        true
    }
}
