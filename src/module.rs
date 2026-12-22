//! The module declaration of a compilation: finds `module-info.java`, checks
//! it against the module graph and the compiled classes, and writes
//! `module-info.class`.

use crate::classpath::{Classes, SystemModules};
use crate::hash::{HashMap, HashSet};
use crate::lint::Category;
use crate::messages::{self, diag, frag};
use crate::syntax::module::{ModuleDeclaration, Named, PackageDirective};
use crate::syntax::unicode::Translated;
use crate::syntax::{self, ABSTRACT, ENUM, PUBLIC, STATIC};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

pub(crate) mod batch;
pub(crate) mod source_path;

const SOURCE: &str = "module-info.java";

pub fn valid_version(version: &str) -> bool {
    version.as_bytes().first().is_some_and(u8::is_ascii_digit)
        && version.split_once(['-', '+']).is_none_or(|(_, rest)| {
            !rest.is_empty()
                && rest
                    .split_once('+')
                    .is_none_or(|(_, build)| !build.is_empty())
        })
}

/// A parsed `module-info.java`.
pub(crate) struct ModuleUnit {
    path: PathBuf,
    text: Translated,
    pub declaration: ModuleDeclaration,
    extra: Vec<(&'static str, String)>,
}

/// The types named by the `uses` and `provides` directives, as binary names.
#[derive(Default)]
pub(crate) struct Services {
    pub uses: Vec<String>,
    pub provides: Vec<(String, Vec<String>)>,
}

pub(crate) struct Annotations {
    host: syntax::Class,
    checks: syntax::SourceChecks,
}

enum Issue {
    ModuleNotFound(String),
    PackageClash(String, String, String, String),
    DuplicateRequires(String),
    CyclicRequires(String),
    Conflicting(&'static str, String),
    ConflictingTarget(&'static str, String),
    OpensInOpenModule,
    PackageNotFound(String),
    MissingType(String, Option<String>),
    MissingPackage(String),
    InaccessiblePackage(String),
    DuplicateUses(String),
    DuplicateProvides(String, String),
    RepeatedProvides(String),
    ServiceIsEnum(String),
    NotSubtype,
    ProviderNotSubtype,
    Abstract(String),
    Inner(String),
    NoConstructor(String),
    ConstructorNotPublic(String),
    WrongModule(String),
    NotPublic(String, String),
    TransitiveAutomatic,
    PoorName(String),
}

impl Issue {
    /// The key without its `compiler.err.` or `compiler.warn.` prefix, and the arguments.
    fn parts(&self) -> (String, Vec<String>) {
        let one = |key: &str, argument: &String| (key.to_owned(), vec![argument.clone()]);
        let none = |key: &str| (key.to_owned(), vec![]);
        match self {
            Self::PackageClash(module, package, first, second) => (
                "package.clash.from.requires".into(),
                vec![module.clone(), package.clone(), first.clone(), second.clone()],
            ),
            Self::ModuleNotFound(m) => one("module.not.found", m),
            Self::DuplicateRequires(m) => one("duplicate.requires", m),
            Self::CyclicRequires(m) => one("cyclic.requires", m),
            Self::Conflicting(kind, package) => one(&format!("conflicting.{kind}"), package),
            Self::ConflictingTarget(kind, module) => {
                one(&format!("conflicting.{kind}.to.module"), module)
            }
            Self::OpensInOpenModule => none("no.opens.unless.strong"),
            Self::PackageNotFound(p) => one("package.empty.or.not.found", p),
            Self::MissingType(..) | Self::InaccessiblePackage(_) => unreachable!(),
            Self::MissingPackage(p) => one("doesnt.exist", p),
            Self::DuplicateUses(s) => one("duplicate.uses", s),
            Self::DuplicateProvides(service, implementation) => (
                "duplicate.provides".into(),
                vec![service.clone(), implementation.clone()],
            ),
            Self::RepeatedProvides(s) => one("repeated.provides.for.service", s),
            Self::ServiceIsEnum(s) => one("service.definition.is.enum", s),
            Self::NotSubtype => none("service.implementation.must.be.subtype.of.service.interface"),
            Self::ProviderNotSubtype => {
                none("service.implementation.provider.return.must.be.subtype.of.service.interface")
            }
            Self::Abstract(i) => one("service.implementation.is.abstract", i),
            Self::Inner(i) => one("service.implementation.is.inner", i),
            Self::NoConstructor(i) => one(
                "service.implementation.doesnt.have.a.no.args.constructor",
                i,
            ),
            Self::ConstructorNotPublic(i) => {
                one("service.implementation.no.args.constructor.not.public", i)
            }
            Self::WrongModule(module) => one("service.implementation.not.in.right.module", module),
            Self::NotPublic(name, owner) => {
                ("not.def.public".into(), vec![name.clone(), owner.clone()])
            }
            Self::TransitiveAutomatic => none("requires.transitive.automatic"),
            Self::PoorName(name) => one("poor.choice.for.module.name", name),
        }
    }

    fn message(&self, raw: bool) -> String {
        match self {
            Self::MissingType(name, package) => {
                let class = messages::kind(raw, "class");
                match package {
                    Some(package) => {
                        let location = frag!(
                            raw,
                            "compiler.misc.location",
                            messages::kind(raw, "package"),
                            package,
                            "null"
                        );
                        diag!(
                            raw,
                            "compiler.err.cant.resolve.location",
                            class,
                            name,
                            "",
                            "",
                            location
                        )
                    }
                    None => diag!(raw, "compiler.err.cant.resolve", class, name, "", ""),
                }
            }
            Self::InaccessiblePackage(message) => message.clone(),
            _ => {
                let (key, arguments) = self.parts();
                let arguments: Vec<&dyn std::fmt::Display> =
                    arguments.iter().map(|a| a as _).collect();
                messages::diagnostic(raw, &format!("compiler.err.{key}"), &arguments)
            }
        }
    }

    fn warning(&self, category: &str, raw: bool) -> String {
        let (key, arguments) = self.parts();
        let arguments: Vec<&dyn std::fmt::Display> = arguments.iter().map(|a| a as _).collect();
        crate::lint::warn(
            raw,
            Some(category),
            &format!("compiler.warn.{key}"),
            &arguments,
        )
    }
}

/// Diagnostics of one check, in the order javac reports them.
#[derive(Default)]
pub(crate) struct Report {
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
    keys: Vec<Box<str>>,
    pub deferred: Option<crate::lint::ModuleNotes>,
    /// Warnings at the start about the descriptors of implicit modules.
    leading: usize,
    /// Set when `-Werror` turns the warnings into a failure.
    warnings_error: Option<(usize, String)>,
}

impl Report {
    pub fn failure(error: String) -> Self {
        Self {
            errors: vec![error],
            ..Self::default()
        }
    }

    pub fn cancel_werror(&mut self) {
        self.warnings_error = None;
    }

    pub fn error_count(&self) -> usize {
        self.errors.len() + usize::from(self.warnings_error.is_some())
    }

    pub fn report_keys(&self, expected: &crate::diagnostics::keys::ExpectedKeys) {
        for key in &self.keys {
            expected.report(Some(key));
        }
    }

    /// Insert diagnostics from an earlier or later step of module resolution.
    pub fn insert_errors(&mut self, index: usize, errors: Vec<(&'static str, String)>) {
        self.keys.extend(errors.iter().map(|(key, _)| Box::from(*key)));
        self.errors.splice(index..index, errors.into_iter().map(|(_, error)| error));
    }

    /// Prints the diagnostics and adds them to the counts of `lint`.
    pub fn print(&self, lint: &mut crate::lint::Lint) -> ExitCode {
        self.report_keys(&lint.expected);
        let errors = lint.error_limit.0.saturating_sub(lint.error_count);
        for message in self.errors.iter().take(errors) {
            diagnosticln!("{message}");
        }
        let limit = lint.warning_limit.0.saturating_sub(lint.warning_count);
        let mut warnings = self.warnings.iter().take(limit);
        if let Some((after, message)) = &self.warnings_error {
            for warning in warnings.by_ref().take(*after) {
                diagnosticln!("{warning}");
            }
            lint.expected
                .report(Some("compiler.err.warnings.and.werror"));
            diagnosticln!("{message}");
        }
        for warning in warnings {
            diagnosticln!("{warning}");
        }
        lint.error_count += self.error_count();
        lint.warning_count += self.warnings.len();
        if self.error_count() == 0 {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        }
    }
}

/// The module declaration of a run with what is needed to finish it after the classes.
pub(crate) struct Compilation<'a> {
    pub unit: &'a ModuleUnit,
    pub emit_descriptor: bool,
    /// `--module-version`.
    pub version: Option<&'a str>,
    pub source_roots: &'a [PathBuf],
    pub siblings: &'a [source_path::Selection],
    pub emit_implicit: bool,
    pub graph: &'a Report,
}

/// A module declaration checked against the classes of the module.
pub(crate) struct Checked<'a> {
    compilation: &'a Compilation<'a>,
    services: Services,
    annotations: Option<syntax::Class>,
    pub report: Report,
}

impl<'a> Compilation<'a> {
    // The explicit reader is run before its implicit dependencies. javac
    // attributes their module declarations in dependency order, before
    // the reader's members, and checks -Werror between declarations.
    // Only combine names when the single reader itself will warn. A
    // later dependency may otherwise have errors of its own which must
    // precede its name warning, even with -Werror.
    fn name_group(&self) -> Option<(&source_path::Selection, &[source_path::Selection])> {
        let (root, dependencies) = self.siblings.split_last()?;
        let unit = root.unit.as_ref()?;
        (self.emit_implicit
            && !root.implicit
            && !unit.declaration.annotated
            && unit.has_name_warning()
            && dependencies.iter().all(|job| job.implicit))
            .then_some((root, dependencies))
    }

    /// An implicit dependency may not have a binary descriptor yet.
    pub fn sibling_annotations(
        &self,
        lookup: &syntax::Lookup<'_>,
        release: u8,
        names: &elsa::sync::FrozenVec<Box<str>>,
        raw: bool,
    ) -> syntax::Result<HashMap<String, Box<syntax::Class>>> {
        let mut result = HashMap::default();
        let collect_names = self.name_group().is_some_and(|(root, _)| root.name == self.unit.name());
        for job in self.siblings {
            let Some(unit) = job.unit.as_ref().filter(|u| u.declaration.annotated) else { continue };
            if !(collect_names && job.implicit && unit.has_name_warning())
                && !self.unit.declaration.requires.iter().any(|r| r.module.name == job.name)
            {
                continue;
            }
            let Ok(data) = unit.annotations(lookup, release, names, raw)? else { continue };
            result.insert(job.name.clone(), Box::new(data.host));
        }
        Ok(result)
    }

    /// Return the position of the first -Werror check, if any dependency warns,
    /// and how many name warnings the reader already counted for this descriptor.
    fn check_names(
        &self,
        siblings: &HashMap<String, Box<syntax::Class>>,
        suppressions: &crate::lint::SourceWarnings,
        classes: &Classes<'_>,
        lint: &crate::lint::Lint,
        raw: bool,
        report: &mut Report,
    ) -> (Option<usize>, usize) {
        if !lint.enabled(Category::Module, true) {
            return (None, 0);
        }
        let mut first = None;
        let mut names = Vec::new();
        if let Some((root, dependencies)) = self.name_group() {
            if root.name != self.unit.name() {
                // Reserve the same slots for -Xmaxwarns without printing them twice.
                let reserved = self.unit.poor_names(suppressions).count();
                return (None, reserved);
            }
            for job in dependencies {
                let Some(unit) = job.unit.as_deref().filter(|u| u.has_name_warning()) else {
                    continue;
                };
                let scope = siblings.get(&job.name)
                    .map(|host| crate::lint::SourceWarnings::descriptor_scope(host, classes))
                    .unwrap_or_default();
                unit.name_warnings(&scope, raw, &mut names);
                if !names.is_empty() {
                    first.get_or_insert(names.len());
                }
            }
        }
        self.unit.name_warnings(suppressions, raw, &mut names);
        if lint.expected.active() {
            report.keys.extend(names.iter().map(|_| "compiler.warn.poor.choice.for.module.name".into()));
        }
        report.warnings.splice(0..0, names);
        (first, 0)
    }

    pub fn check(
        &'a self,
        annotations: Option<Result<Annotations, String>>,
        siblings: HashMap<String, Box<syntax::Class>>,
        classes: &Classes<'_>,
        own: HashSet<&str>,
        output: &Path,
        modules: &SystemModules,
        lint: &mut crate::lint::Lint,
        raw: bool,
    ) -> syntax::Result<Checked<'a>> {
        let members = Members {
            patches: classes.binary_patches()?,
            classes: own,
            output,
            source_roots: self.source_roots,
        };
        let mut errors = Vec::new();
        let mut preview_warnings = Vec::new();
        let annotations = match annotations {
            Some(Ok(mut annotation)) => {
                let mut seen = [HashSet::default()];
                syntax::missing::resolve_access(&mut annotation.checks.enter_issues, classes)?;
                for issue in &annotation.checks.enter_issues {
                    if !seen[0].insert(issue.offset) {
                        continue;
                    }
                    if let Some(message) = issue.diagnostic(classes, raw)? {
                        errors.push(self.unit.located(issue.offset, &message, raw));
                    }
                }
                let checks = std::slice::from_ref(&annotation.checks);
                let hosts = std::slice::from_ref(&annotation.host);
                let mut emit = |_, offset, message: String| {
                    errors.push(self.unit.located(offset, &message, raw))
                };
                syntax::imports::check(checks, classes, raw, &mut Default::default(), &mut emit)?;
                crate::annotation::attribute(
                    checks,
                    hosts,
                    &[0],
                    classes,
                    raw,
                    false,
                    &mut seen,
                    |_, pos, constant| {
                        if let crate::annotation::ConstantUse::Preview(symbol) = constant {
                            preview_warnings.push((pos, symbol));
                        }
                    },
                    &mut emit,
                )?;
                crate::annotation::check(checks, hosts, &[0], classes, raw, &mut seen, emit)?;
                Some(annotation.host)
            }
            Some(Err(error)) => {
                errors.push(error);
                None
            }
            None => None,
        };
        let suppressions = annotations
            .as_ref()
            .map(|host| crate::lint::SourceWarnings::descriptor_scope(host, classes))
            .unwrap_or_default();
        let imports = annotations.as_ref().map(|host| &host.imports);
        let (mut report, services) = self.unit.check_members(
            classes,
            &members,
            modules,
            imports,
            &suppressions,
            lint,
            raw,
        )?;
        let (leading, reserved) =
            self.check_names(&siblings, &suppressions, classes, lint, raw, &mut report);
        let warning_count = lint.warning_count + reserved;
        let mut deferred = [false; 2];
        let mut reported = [false; 2];
        let enabled = [
            lint.enabled(Category::Deprecation, false),
            lint.removal_enabled(classes.compiler_level),
        ];
        for req in &self.unit.declaration.requires {
            let name = &req.module.name;
            let offset = req.module.offset;
            let Some(removal) = siblings.get(name)
                .filter(|host| host.annotations.iter().any(crate::annotation::Annotation::is_deprecated))
                .map(|host| crate::lint::api::Deprecation::for_removal(&host.annotations, host, classes))
                .or_else(|| modules.module(name).and_then(|m| m.deprecated))
            else { continue };
            let (category, message) = if removal {
                (Category::Removal, "compiler.warn.has.been.deprecated.for.removal.module")
            } else {
                if annotations.as_ref().is_some_and(|host| host.deprecated
                    || host.annotations.iter().any(crate::annotation::Annotation::is_deprecated))
                {
                    continue;
                }
                (Category::Deprecation, "compiler.warn.has.been.deprecated.module")
            };
            if suppressions.is_suppressed(category, offset) {
                continue;
            }
            let k = usize::from(removal);
            if enabled[k] && warning_count + report.warnings.len() < lint.warning_limit.0 {
                let text = crate::lint::warn(raw, Some(category.name()), message, &[name]);
                report.warnings.push(self.unit.located(offset, &text, raw));
                report.keys.push(message.into());
                reported[k] = true;
            } else {
                deferred[k] = true;
            }
        }
        if deferred.contains(&true) {
            report.deferred = Some(crate::lint::ModuleNotes {
                path: self.unit.path.clone(),
                deferred,
                reported,
            });
        }
        for (pos, symbol) in preview_warnings {
            if !suppressions.is_suppressed(Category::Preview, pos)
                && lint.report_reflective_preview(
                    &self.unit.path,
                    classes.source_level,
                    warning_count + report.warnings.len() < lint.warning_limit.0,
                )
            {
                let msg = crate::lint::preview::reflective_message(&symbol, raw);
                report.warnings.push(self.unit.located(pos, &msg, raw));
            }
        }
        errors.append(&mut report.errors);
        report.errors = errors;
        if self.unit.declaration.annotated && !suppressions.is_suppressed(Category::Module, 0) {
            report
                .warnings
                .splice(0..0, self.graph.warnings.iter().cloned());
            report.keys.extend(self.graph.keys.iter().cloned());
        }
        let warned = !report.warnings.is_empty()
            || !self.unit.declaration.annotated && !self.graph.warnings.is_empty();
        if lint.werror && report.errors.is_empty() && warned {
            let after = leading.unwrap_or(report.warnings.len());
            report.warnings_error = Some((after, crate::lint::warnings_error(raw)));
        }
        report.leading = leading.unwrap_or(0);
        Ok(Checked {
            compilation: self,
            services,
            annotations,
            report,
        })
    }
}

impl Checked<'_> {
    /// The diagnostics of the declaration, for a batch to print.
    pub fn record(&self, output: &Path) -> crate::phases::RecordedModule {
        let mut warnings = self.report.warnings.clone();
        if !self.compilation.unit.declaration.annotated {
            warnings.splice(self.report.leading..self.report.leading, self.compilation.graph.warnings.iter().cloned());
        }
        crate::phases::RecordedModule {
            path: self.compilation.unit.path.clone(),
            leading: self.report.leading,
            errors: self.report.errors.clone(),
            warnings,
            output: output.join("module-info"),
        }
    }

    /// The path and contents of `module-info.class`.
    pub fn class_file(
        &self,
        libraries: &crate::classpath::Libraries,
        classes: &Classes<'_>,
        output: &Path,
    ) -> syntax::Result<(PathBuf, Vec<u8>)> {
        let modules = libraries.system_modules()?;
        let bytes = crate::classfile::encode_module(
            &self.compilation.unit.declaration,
            &self.services,
            modules,
            classes,
            crate::classfile::ModuleOutput {
                target: libraries.target_level,
                coverage_source: libraries
                    .debug
                    .coverage
                    .then(|| syntax::unicode::source_id(&self.compilation.unit.path)),
                source_file: libraries.debug.source.then_some(SOURCE),
                version: self.compilation.version,
                annotations: self.annotations.as_ref(),
            },
        )?;
        let path = if libraries.sibling_output {
            self.compilation.unit.path.with_file_name("module-info.class")
        } else {
            output.join("module-info.class")
        };
        Ok((path, bytes))
    }
}

/// Collects positioned issues and prints them in source order.
struct Findings<'a> {
    unit: &'a ModuleUnit,
    raw: bool,
    errors: Vec<(usize, Issue)>,
    warnings: Vec<(usize, &'static str, Issue)>,
    suppressions: Option<&'a crate::lint::SourceWarnings>,
}

impl<'a> Findings<'a> {
    fn new(unit: &'a ModuleUnit, raw: bool) -> Self {
        Self {
            unit,
            raw,
            suppressions: None,
            errors: vec![],
            warnings: vec![],
        }
    }

    fn error(&mut self, offset: usize, issue: Issue) {
        self.errors.push((offset, issue));
    }

    fn warn(&mut self, lint: &crate::lint::Lint, category: Category, offset: usize, issue: Issue) {
        if lint.enabled(category, true)
            && !self
                .suppressions
                .is_some_and(|s| s.is_suppressed(category, offset))
        {
            self.warnings.push((offset, category.name(), issue));
        }
    }

    fn report(mut self, track_keys: bool, graph: bool) -> Report {
        self.errors.sort_by_key(|e| e.0);
        self.warnings.sort_by_key(|w| w.0);
        let mut keys = vec![];
        if track_keys {
            let errors = self.errors.iter().map(|(_, i)| i.message(true));
            let warnings = self
                .warnings
                .iter()
                .filter(|_| !graph || self.errors.is_empty())
                .map(|(_, category, issue)| issue.warning(category, true));
            keys.extend(errors.chain(warnings).filter_map(|raw| {
                crate::diagnostics::keys::Message::raw_key(&raw).map(Into::into)
            }));
        }
        Report {
            keys,
            errors: self
                .errors
                .iter()
                .map(|(offset, issue)| {
                    self.unit
                        .located(*offset, &issue.message(self.raw), self.raw)
                })
                .collect(),
            warnings: self
                .warnings
                .iter()
                .map(|(offset, category, issue)| {
                    let message = issue.warning(category, self.raw);
                    self.unit.located(*offset, &message, self.raw)
                })
                .collect(),
            warnings_error: None,
            deferred: None,
            leading: 0,
        }
    }
}

pub(crate) fn located(path: &Path, text: &Translated, offset: usize, message: &str, raw: bool) -> String {
    if !raw || crate::console::rich() {
        let message = if raw { crate::diagnostics::plain::render(message) } else { message.to_owned() };
        return crate::diagnostics::layout::Layout::javac()
            .format(Some((path, text, offset)), &message);
    }
    let (line, column) = text.position(offset);
    format!(
        "{}:{line}:{column}: {message}",
        Path::new(path.file_name().unwrap_or_default()).display()
    )
}

impl ModuleUnit {
    fn has_name_warning(&self) -> bool {
        self.name().split('.').any(|name| name.ends_with(|c: char| c.is_ascii_digit()))
    }

    fn poor_names(&self, scope: &crate::lint::SourceWarnings) -> impl Iterator<Item = (&str, usize)> {
        // javac's checkModuleName goes from the last component to the first.
        let offsets = self.declaration.name_positions.iter().rev().copied();
        self.name().rsplit('.').zip(offsets).filter(move |(name, offset)| {
            name.ends_with(|c: char| c.is_ascii_digit())
                && !scope.is_suppressed(Category::Module, *offset)
        })
    }

    fn name_warnings(&self, scope: &crate::lint::SourceWarnings, raw: bool, out: &mut Vec<String>) {
        for (name, offset) in self.poor_names(scope) {
            let issue = Issue::PoorName(name.to_owned());
            out.push(self.located(offset, &issue.warning("module", raw), raw));
        }
    }

    /// Finds the module declaration among `inputs` and takes it out of them.
    /// Without one, a `module-info.java` on an explicit source path is compiled too.
    pub fn locate(
        inputs: &mut Vec<PathBuf>,
        source_roots: Option<&[PathBuf]>,
        load: impl Fn(&Path) -> syntax::Result<Translated>,
        require_descriptor: bool,
        versions: crate::versions::Versions,
        raw: bool,
    ) -> syntax::Result<Result<Option<Self>, String>> {
        let named = |path: &PathBuf| path.file_name().is_some_and(|name| name == SOURCE);
        let mut found: Vec<_> = inputs.iter().filter(|p| named(p)).cloned().collect();
        if found.is_empty() && versions.source >= 9 {
            let implicit = source_roots
                .into_iter()
                .flatten()
                .map(|root| root.join(SOURCE))
                .find(|path| path.is_file());
            found.extend(implicit);
        }
        let mut units = Vec::new();
        let mut seen = HashSet::default();
        for path in found {
            if !seen.insert(path.clone()) {
                continue;
            }
            let text = load(&path)?;
            match Self::parse(path, text, versions, raw, require_descriptor) {
                Ok(Some(unit)) => {
                    inputs.retain(|input| input != &unit.path);
                    units.push(unit);
                }
                Ok(None) => {}
                Err(diagnostic) => return Ok(Err(diagnostic)),
            }
        }
        let mut units = units.into_iter();
        let Some(mut unit) = units.next() else {
            return Ok(Ok(None));
        };
        // Without --module-source-path, javac enters all module names but
        // checks the directives of the first module only.
        let mut seen = HashSet::default();
        for other in units {
            let name = &other.declaration.name;
            let (offset, key, message) = if name == unit.name() || !seen.insert(name.clone()) {
                (other.declaration.keyword, "compiler.err.duplicate.module",
                    diag!(raw, "compiler.err.duplicate.module", name))
            } else {
                (other.declaration.start, "compiler.err.too.many.modules",
                    diag!(raw, "compiler.err.too.many.modules"))
            };
            if require_descriptor {
                return Ok(Err(other.located(0, &message, raw)));
            }
            unit.extra.push((key, other.located(offset, &message, raw)));
        }
        Ok(Ok(Some(unit)))
    }

    fn parse(
        path: PathBuf,
        text: Translated,
        versions: crate::versions::Versions,
        raw: bool,
        require_descriptor: bool,
    ) -> Result<Option<Self>, String> {
        let mut unit = Self {
            path,
            text,
            declaration: ModuleDeclaration::default(),
            extra: Vec::new(),
        };
        let names = elsa::sync::FrozenVec::new();
        let source = syntax::Source::new(&unit.text, versions.source, &names)
            .map_err(|e| format!("{}: {e}", unit.path.display()))?;
        if let Some((_, offset, issue)) = source.lexical_errors.first() {
            return Err(unit.located(*offset, &issue.message(raw), raw));
        }
        let ordinary = source.ordinary_module_source();
        if require_descriptor && (ordinary || source.module_source_package().is_none()) {
            let message = if raw {
                "compiler.err.expected.module"
            } else {
                "module declaration expected"
            };
            return Err(unit.located(source.start(), message, raw));
        }
        if ordinary {
            return Ok(None);
        }
        if versions.source < 9 {
            let issue =
                crate::diagnostics::DeclarationError::Feature("modules", versions.source, 9);
            return Err(unit.located(source.start(), &issue.message(raw), raw));
        }
        let declaration = source
            .module_declaration(versions.latest)
            .map_err(|(offset, issue)| unit.located(offset, &issue.message(raw), raw))?;
        drop(source);
        unit.declaration = declaration;
        Ok(Some(unit))
    }

    pub fn annotations(
        &self,
        lookup: &syntax::Lookup<'_>,
        release: u8,
        names: &elsa::sync::FrozenVec<Box<str>>,
        raw: bool,
    ) -> syntax::Result<Result<Annotations, String>> {
        let source = syntax::Source::new(&self.text, release, names)?;
        Ok(source
            .module_annotations(lookup, raw)
            .map(|(host, checks)| Annotations { host, checks })
            .map_err(|(offset, message)| self.located(offset, &message, raw)))
    }

    fn located(&self, offset: usize, message: &str, raw: bool) -> String {
        located(&self.path, &self.text, offset, message, raw)
    }

    pub fn has_extra_declarations(&self) -> bool {
        !self.extra.is_empty()
    }

    pub fn name(&self) -> &str {
        &self.declaration.name
    }

    /// The module with the names of the modules it requires, for building the module graph.
    pub fn dependences(&self) -> (String, Vec<String>) {
        let requires = &self.declaration.requires;
        (
            self.declaration.name.clone(),
            requires.iter().map(|r| r.module.name.clone()).collect(),
        )
    }

    pub fn missing_dependency(&self, report: &mut Report, name: &str, raw: bool) {
        let symbol = format!("{name}.module-info");
        let reason = crate::messages::frag!(raw, "compiler.misc.cant.resolve.modules");
        let key = "compiler.err.cant.access";
        report.errors.push(crate::messages::error_line(raw, key, &[&symbol, &reason]));
        report.keys.push(key.into());
        report.errors.push(self.located(self.declaration.start, &Issue::ModuleNotFound(name.into()).message(raw), raw));
        report.keys.push("compiler.err.module.not.found".into());
    }

    /// Checks the directives against the module graph. Errors here stop the compilation.
    pub fn check_graph(
        &self,
        modules: &SystemModules,
        lint: &crate::lint::Lint,
        raw: bool,
    ) -> Report {
        let mut findings = Findings::new(self, raw);
        let own = self.name();
        let mut required = HashSet::default();
        let mut excluded = None;
        for requires in &self.declaration.requires {
            let Named { offset, name, .. } = &requires.module;
            if name == own || modules.requires(name, own) {
                findings.error(*offset, Issue::CyclicRequires(name.clone()));
            } else if modules.module(name).is_none() && !modules.excluded(name) {
                findings.error(*offset, Issue::ModuleNotFound(name.clone()));
            } else if !required.insert(name) {
                findings.error(*offset, Issue::DuplicateRequires(name.clone()));
            } else if modules.excluded(name) {
                excluded.get_or_insert(name);
            }
        }
        if findings.errors.is_empty() {
            for (package, first, second) in modules.clashes(&self.declaration.requires) {
                let issue = Issue::PackageClash(own.to_owned(), package, first, second);
                findings.error(self.declaration.start, issue);
            }
        }
        let directives = [
            ("exports", &self.declaration.exports),
            ("opens", &self.declaration.opens),
        ];
        for (kind, directives) in directives {
            let mut packages = HashSet::default();
            for directive in directives {
                let package = &directive.package;
                if kind == "opens" && self.declaration.open {
                    findings.error(directive.offset, Issue::OpensInOpenModule);
                    continue;
                }
                if !packages.insert(&package.name) {
                    findings.error(
                        package.offset,
                        Issue::Conflicting(kind, package.name.clone()),
                    );
                }
                let mut targets = HashSet::default();
                for target in &directive.targets {
                    if target.name != own && !modules.known_target(&target.name) {
                        let issue = Issue::ModuleNotFound(target.name.clone());
                        findings.warn(lint, Category::Module, target.offset, issue);
                    }
                    if !targets.insert(&target.name) {
                        let issue = Issue::ConflictingTarget(kind, target.name.clone());
                        findings.error(target.offset, issue);
                    }
                }
            }
        }
        // Errors added after graph resolution suppress its warnings too.
        // Drop them before collecting keys for -XDexpectKeys.
        if excluded.is_some() || self.has_extra_declarations() {
            findings.warnings.clear();
        }
        let mut report = findings.report(lint.expected.active(), true);
        // javac resolves names and checks duplicates before checking the
        // graph. Only the first excluded dependency is reported, at the module.
        if let Some(name) = excluded {
            let message = Issue::ModuleNotFound(name.clone()).message(raw);
            report.errors.push(self.located(self.declaration.keyword, &message, raw));
            if lint.expected.active() {
                report.keys.push("compiler.err.module.not.found".into());
            }
        }
        if self.has_extra_declarations() {
            report.insert_errors(0, self.extra.clone());
        }
        // javac withholds warnings when the module graph has errors.
        if !report.errors.is_empty() {
            report.warnings.clear();
        }
        report
    }

    /// Checks the directives that name packages and types of the module itself,
    /// once its classes are known.
    pub fn check_members(
        &self,
        classes: &Classes<'_>,
        members: &Members<'_>,
        modules: &SystemModules,
        imports: Option<&syntax::Imports>,
        suppressions: &crate::lint::SourceWarnings,
        lint: &crate::lint::Lint,
        raw: bool,
    ) -> syntax::Result<(Report, Services)> {
        let mut findings = Findings::new(self, raw);
        findings.suppressions = Some(suppressions);
        let default_imports = syntax::Imports::default();
        let imports = imports.unwrap_or(&default_imports);
        let declaration = &self.declaration;
        for PackageDirective { package, .. } in &declaration.exports {
            if !members.has_package(&package.name) {
                findings.error(package.offset, Issue::PackageNotFound(package.name.clone()));
            }
        }
        for PackageDirective { package, .. } in &declaration.opens {
            if !members.has_package(&package.name) {
                let issue = Issue::PackageNotFound(package.name.clone());
                findings.warn(lint, Category::Opens, package.offset, issue);
            }
        }
        for requires in &declaration.requires {
            let automatic = modules
                .module(&requires.module.name)
                .is_some_and(|m| m.automatic);
            if requires.transitive && automatic {
                findings.warn(
                    lint,
                    Category::RequiresTransitiveAutomatic,
                    requires.module.offset,
                    Issue::TransitiveAutomatic,
                );
            }
        }
        let mut services = Services::default();
        // A module declaration is outside every package and can access only public types.
        let resolve = |findings: &mut Findings, named: &Named| -> syntax::Result<_> {
            let (binary, found) =
                classes
                    .resolve_type_with(imports, "", &named.name.replace('.', "/"), &|_| Ok(()))?;
            if !found || classes.find(&binary)?.is_none() {
                findings.error(named.offset, self.missing(classes, &named.name)?);
                return Ok(None);
            }
            if let Some((package, _)) = binary.rsplit_once('/')
                && let Some(message) = classes.invisible_package(package, raw)?
            {
                let position = named.package_position(package);
                findings.error(position, Issue::InaccessiblePackage(message));
                return Ok(None);
            }
            let mut current = Some(binary.as_str());
            let mut inaccessible = None;
            while let Some(name) = current {
                let class = classes.get(name)?;
                if class.flags & PUBLIC == 0 {
                    inaccessible = Some(class);
                }
                current = class.enclosing.as_deref();
            }
            if let Some(class) = inaccessible {
                let owner = match &class.enclosing {
                    Some(outer) => outer.as_str(),
                    None => class.name.rsplit_once('/').map_or("", |p| p.0),
                };
                let issue = Issue::NotPublic(dotted(&class.name), dotted(owner));
                findings.error(named.offset, issue);
                return Ok(Some((binary, false)));
            }
            Ok(Some((binary, true)))
        };
        // javac reports an implementation in the wrong module after other errors.
        let mut misplaced = vec![];
        let mut service_warnings = Vec::new();
        let mut used = HashSet::default();
        for (directive, service) in &declaration.uses {
            let Some((binary, true)) = resolve(&mut findings, service)? else {
                continue;
            };
            if classes.get(&binary)?.flags & ENUM != 0 {
                findings.error(service.offset, Issue::ServiceIsEnum(service.name.clone()));
            } else if !used.insert(binary.clone()) {
                findings.error(*directive, Issue::DuplicateUses(dotted(&binary)));
            } else {
                services.uses.push(binary);
            }
        }
        let mut warned = HashSet::default();
        let mut provided: HashMap<String, HashSet<String>> = HashMap::default();
        for provides in &declaration.provides {
            let Some((service, true)) = resolve(&mut findings, &provides.service)? else {
                continue;
            };
            let repeated = provided.contains_key(&service);
            if repeated {
                let issue = Issue::RepeatedProvides(dotted(&service));
                findings.error(provides.service.offset, issue);
            }

            let warn_unused = !lint.quiet
                && members.has_class(&service)
                && !used.contains(&service)
                && service.rsplit_once('/').is_some_and(|(package, _)| {
                    !declaration
                        .exports
                        .iter()
                        .any(|export| export.package.name == dotted(package))
                });
            let known = provided.entry(service.clone()).or_default();
            let mut implementations = vec![];
            for named in &provides.implementations {
                let Some((implementation, accessible)) = resolve(&mut findings, named)? else {
                    continue;
                };
                if warn_unused && warned.insert((service.clone(), implementation.clone())) {
                    let message = crate::lint::warn(
                        raw,
                        None,
                        "compiler.warn.service.provided.but.not.exported.or.used",
                        &[&dotted(&service)],
                    );
                    service_warnings.push(self.located(provides.offset, &message, raw));
                }
                if !accessible {
                    continue;
                }
                if !members.has_class(&implementation) {
                    let package = implementation.rsplit_once('/').map_or("", |p| p.0);
                    let owner = modules.package_owner(package).unwrap_or_default();
                    misplaced.push((provides.offset, Issue::WrongModule(owner.to_owned())));
                }
                if let Some(issue) = provider_issue(classes, &service, &implementation)? {
                    findings.error(named.offset, issue);
                } else if !known.insert(implementation.clone()) {
                    let issue = Issue::DuplicateProvides(dotted(&service), dotted(&implementation));
                    findings.error(named.offset, issue);
                } else {
                    implementations.push(implementation);
                }
            }
            if !repeated {
                services.provides.push((service, implementations));
            }
        }
        let mut report = findings.report(lint.expected.active(), false);
        report.warnings.extend(service_warnings);
        for (offset, issue) in misplaced {
            report
                .errors
                .push(self.located(offset, &issue.message(raw), raw));
        }
        Ok((report, services))
    }

    fn missing(&self, classes: &Classes<'_>, name: &str) -> syntax::Result<Issue> {
        Ok(match name.rsplit_once('.') {
            None => Issue::MissingType(name.to_owned(), None),
            Some((package, simple)) => {
                if classes.has_package(&package.replace('.', "/"), false)? {
                    Issue::MissingType(simple.to_owned(), Some(package.to_owned()))
                } else {
                    Issue::MissingPackage(package.to_owned())
                }
            }
        })
    }
}

/// Binary members contributed by --patch-module to a source declaration.
#[derive(Default)]
pub(crate) struct BinaryPatches {
    pub directories: Vec<PathBuf>,
    pub classes: HashMap<String, HashSet<String>>,
}

/// The packages and classes that belong to the module being compiled.
pub(crate) struct Members<'a> {
    patches: BinaryPatches,
    /// Binary names of the classes compiled in this run.
    pub classes: HashSet<&'a str>,
    /// Where earlier compiled classes and other sources of the module are.
    pub output: &'a Path,
    pub source_roots: &'a [PathBuf],
}

impl Members<'_> {
    fn has_package(&self, package: &str) -> bool {
        let path = package.replace('.', "/");
        let compiled = self
            .classes
            .iter()
            .any(|class| class.rsplit_once('/').is_some_and(|(p, name)| p == path && name != "package-info"));
        let holds = |root: &Path, extension: &str| {
            std::fs::read_dir(root.join(&path)).is_ok_and(|entries| {
                entries
                    .flatten()
                    .any(|e| {
                        let path = e.path();
                        path.extension().is_some_and(|ext| ext == extension)
                            && path.file_stem().is_some_and(|name| name != "package-info")
                    })
            })
        };
        compiled
            || holds(self.output, "class")
            || self.source_roots.iter().any(|root| holds(root, "java"))
            || self.patches.classes.contains_key(&path)
            || self.patches.directories.iter().any(|root| {
                std::fs::read_dir(root.join(&path)).is_ok_and(|entries| {
                    entries.flatten().any(|entry| {
                        entry.file_name().to_str()
                            .and_then(|name| name.strip_suffix(".class"))
                            .is_some_and(syntax::valid_identifier)
                            && entry.path().is_file()
                    })
                })
            })
    }

    fn has_class(&self, binary: &str) -> bool {
        let top = binary.split('$').next().unwrap_or(binary);
        self.classes.contains(binary)
            || self.output.join(format!("{binary}.class")).is_file()
            || self
                .source_roots
                .iter()
                .any(|root| root.join(format!("{top}.java")).is_file())
            || self.patches.directories.iter().any(|root| root.join(format!("{binary}.class")).is_file())
            || binary.rsplit_once('/').is_some_and(|(p, name)| {
                self.patches.classes.get(p).is_some_and(|classes| classes.contains(name))
            })
    }
}

/// A binary name as it is written in source.
fn dotted(binary: &str) -> String {
    binary.replace(['/', '$'], ".")
}

/// Why `implementation` cannot be a provider of `service` (JLS 7.7.4).
fn provider_issue(
    classes: &Classes<'_>,
    service: &str,
    implementation: &str,
) -> syntax::Result<Option<Issue>> {
    let class = classes.get(implementation)?;
    let dotted = dotted(implementation);
    let provider = class.methods.iter().find(|m| {
        m.name == "provider"
            && m.params.is_empty()
            && m.flags & (PUBLIC | STATIC) == PUBLIC | STATIC
    });
    if let Some(provider) = provider {
        let returned = provider.ret.class_name();
        let conforms = match &returned {
            Some(returned) => classes.is_subtype(returned, service)?,
            None => false,
        };
        return Ok((!conforms).then_some(Issue::ProviderNotSubtype));
    }
    if !classes.is_subtype(implementation, service)? {
        return Ok(Some(Issue::NotSubtype));
    }
    if class.flags & ABSTRACT != 0 {
        return Ok(Some(Issue::Abstract(dotted)));
    }
    if class.outer_instance().is_some() {
        return Ok(Some(Issue::Inner(dotted)));
    }
    let mut constructors = class
        .methods
        .iter()
        .filter(|m| m.name == "<init>")
        .peekable();
    if constructors.peek().is_none() {
        // The default constructor has the same access as its class.
        return Ok((class.flags & PUBLIC == 0).then_some(Issue::ConstructorNotPublic(dotted)));
    }
    Ok(match constructors.find(|m| m.params.is_empty()) {
        None => Some(Issue::NoConstructor(dotted)),
        Some(constructor) if constructor.flags & PUBLIC == 0 => {
            Some(Issue::ConstructorNotPublic(dotted))
        }
        Some(_) => None,
    })
}
