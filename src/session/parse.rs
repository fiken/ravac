//! Parsing the source files into classes, with the errors javac reports before Enter.

use super::print_diagnostics;
use super::{Declared, Locate, Session};
use crate::classpath::{self, Classes};
use crate::hash::{HashMap, HashSet};
use crate::lint::{self, Lint, Located};
use crate::phases::Phase;
use crate::restart::{Outcome, Reason};
use crate::syntax::{self, Class, ImportPrelude, Result, Source};
use crate::{class_names, compile, console, diagnostics, module, options, restart};
use std::ops::ControlFlow;
use std::ops::Range;
use std::rc::Rc;

/// The parsed classes and what parsing reported, before javac's Enter.
pub struct Parsed<'s> {
    pub units: Vec<Class>,
    /// The file of each unit.
    pub origins: Vec<usize>,
    /// Sources for `-printsource`.
    pub printable: Vec<Source<'s>>,
    pub state: ParseState,
}

/// Diagnostics and per-file state that the later steps extend.
pub struct ParseState {
    pub warnings: Vec<lint::SourceWarnings>,
    pub source_checks: Vec<syntax::SourceChecks>,
    pub errors: Vec<String>,
    pub diagnostics: Vec<Located>,
    /// Early errors suppress subsequent diagnostics at the same position.
    pub reported_positions: HashSet<(usize, usize)>,
    pub recoverable: bool,
    /// Semantic errors among `diagnostics`, and whether they stay after syntax errors.
    pub checked: Vec<(usize, bool)>,
    /// Errors javac's Attr reports with the declaration.
    pub attr_checks: HashSet<(usize, usize)>,
    pub void_parameters: HashMap<(usize, usize), usize>,
    /// javac's Check.Validator reports these while attributing the declaration.
    pub validator_errors: HashSet<(usize, usize)>,
    pub syntax_errors: bool,
    pub syntax_failed: bool,
    pub syntax_positions: HashSet<(usize, usize)>,
    /// javac's Enter errors, reported only when all files are free of syntax errors.
    pub enter_errors: Vec<Located>,
    pub enter_warnings: Vec<String>,
    pub hidden_classes: bool,
    pub has_lexical_errors: bool,
    pub recover_lexical: bool,
    pub grouped_names: Vec<(usize, Rc<syntax::unicode::SourceInfo>)>,
    pub deferred_bodies: Vec<Vec<syntax::DeferredBody>>,
    /// Each file's units with deferred bodies.
    pub file_units: Vec<Range<usize>>,
    pub duplicate_names: bool,
}

impl<'s> Parsed<'s> {
    pub fn parse(
        session: &Session<'_>,
        sources: Vec<Source<'s>>,
        line_starts: &mut [Vec<u32>],
        mut preludes: Vec<Option<ImportPrelude>>,
        lookup: &syntax::Lookup<'_>,
        libraries: &Classes<'_>,
        declared: &Declared<'_>,
        qualified_parents: &HashMap<String, Option<syntax::Type>>,
        locate: &Locate<'_>,
        lint: &mut Lint,
        class_count: usize,
        mut duplicate_names: bool,
        defer: bool,
        first: usize,
    ) -> Result<Self> {
        let Session {
            inputs,
            texts,
            binary,
            draw_diagnostics,
            ..
        } = *session;
        let release = binary.source_level;
        let compiler_release = binary.compiler_level;
        let track_keys = locate.track_keys;
        let located = |file: usize, offset: usize, msg: String| locate.at(file, offset, msg);
        let mut warnings = Vec::with_capacity(inputs.len());
        let mut units = Vec::with_capacity(class_count);
        let mut origins = Vec::with_capacity(class_count);
        let mut errors = Vec::new();
        let mut diagnostics = Vec::new();
        // Early errors suppress subsequent diagnostics at the same position.
        let mut reported_positions = HashSet::default();
        let attribute_after_error = binary.stop.allows(Phase::Attr, true);
        let mut recoverable = attribute_after_error;
        // Suppress javac's `Check` errors when a file has syntax errors.
        let mut checked = vec![];
        let mut attr_checks = HashSet::default();
        let mut void_parameters = HashMap::default();
        // javac's Check.Validator reports these while attributing the declaration.
        let mut validator_errors = HashSet::default();
        let mut syntax_errors = false;
        // Report javac Enter errors only when all files are free of syntax errors.
        let mut enter_errors = vec![];
        let mut hidden_classes = false;
        let has_lexical_errors = sources.iter().any(|s| !s.lexical_errors.is_empty());
        let mut recover_lexical = recoverable;

        let explicit = syntax::Lookup { body: None, ..*lookup };
        let mut source_checks = Vec::with_capacity(sources.len());
        let mut syntax_failed = false;
        let mut syntax_positions = HashSet::default();
        let mut grouped_names = vec![];
        // Packages with a `package-info.java` file and whether it contains annotations.
        let mut printable = Vec::new();
        let mut package_infos = HashMap::default();
        let package_info_always = libraries.package_info_always;
        let mut enter_warnings = vec![];
        let mut deferred_bodies: Vec<Vec<syntax::DeferredBody>> = Vec::new();
        let mut file_units = Vec::new();
        if defer {
            deferred_bodies.resize_with(sources.len(), Vec::new);
            file_units.resize(sources.len(), 0..0);
            restart::defer();
        } else {
            deferred_bodies.resize_with(sources.len(), Vec::new);
        }
        console::phase("hierarchy");
        let parse_start = std::time::Instant::now();
        if first > 0 && crate::options::env().jobs_stats {
            eprintln!("ravac-jobs: parsing new implicit sources from file {first}");
        }
        // Before Java 9, loading a class makes its parent packages exist for the import checks.
        let keeps_load_order = defer && release >= 9 && lint.keeps_load_order();
        let mut checked_annotations = 0;
        for (i, source) in sources.into_iter().enumerate() {
            // Restart now rather than after parsing the rest.
            if keeps_load_order && libraries.new_order_matters(&mut checked_annotations) {
                return Err(String::new());
            }
            declared.parsing.set(i);
            source_checks.push(syntax::SourceChecks {
                coverage_sites: binary.debug.coverage.then(Default::default),
                ..Default::default()
            });
            warnings.push(lint::SourceWarnings::new(
                lint.enabled(lint::Category::Rawtypes, false),
                lint.enabled(lint::Category::Serial, false),
                compiler_release,
                libraries.lint_identity,
            ));
            if i < first {
                continue;
            }
            let path = &inputs[i];
            for (anchor, offset, issue) in &source.lexical_errors {
                syntax_errors = true;
                syntax_positions.insert((i, *offset));
                // javac keeps these literals; attribution reads them the same way.
                recover_lexical &= matches!(
                    issue,
                    diagnostics::LexicalError::IllegalDot
                        | diagnostics::LexicalError::Number(
                            diagnostics::NumberError::Underscore
                                | diagnostics::NumberError::InvalidHex
                        )
                );
                let (_, _, mut message) = located(i, *offset, issue.message(draw_diagnostics));
                if track_keys && !draw_diagnostics {
                    message = message.with_raw(&issue.message(true));
                }
                diagnostics.push((i, *anchor, message));
            }
            let unnamed = !source.unnamed_sites.is_empty();
            let mut reported = HashSet::default();
            // javac prints the parser's errors in the order it finds them.
            let mut emitted = 0;
            let lexical: Vec<_> = source.lexical_errors.iter().map(|e| e.1).collect();
            let package_info = path.file_name() == Some(std::ffi::OsStr::new("package-info.java"));
            let package = package_info.then(|| source.package_name()).flatten();
            let other_module = if release >= 9
                && let Some(start) = source.package_offset()
                && let Some((name, _)) = source.package_name()
                && !binary.system_modules()?.forward_source(path)
            {
                let modules = binary.system_modules()?;
                modules
                    .package_in_other_module(&name.replace('.', "/"))
                    .map(|owner| (start, owner.to_owned()))
            } else {
                None
            };
            // With -implicit:none, javac parses a dependency for its signatures
            // without resolving names in its method bodies.
            let signatures_only = session.signatures_only || i >= session.emit_count;
            let index_local = |class: &Class, member, members: &[_]| {
                if signatures_only { Ok(()) } else { libraries.index_local_parents(class, member, members) }
            };
            let parsed = source
                    .parse(
                        if signatures_only { lookup } else { &explicit },
                        &index_local,
                        qualified_parents,
                        &mut source_checks[i],
                        draw_diagnostics,
                        &mut warnings[i],
                        preludes[i].take(),
                        |offset, anchor, issue, member_enter| {
                            // Like javac's `Log.shouldReport`, emit one error per position.
                            if lexical.contains(&offset) || !reported.insert(offset) {
                                return;
                            }
                            reported_positions.insert((i, offset));
                            recoverable &= issue.recoverable();
                            if issue.syntax() {
                                syntax_errors = true;
                                syntax_positions.insert((i, offset));
                            }
                            if let diagnostics::DeclarationError::VoidParameter(declaration) = issue {
                                void_parameters.insert((i, anchor), declaration);
                            }
                            // javac's `Check.Validator` runs while attributing the declaration.
                            if issue.validator() || issue.annotation_member_check() {
                                validator_errors.insert((i, anchor));
                            }
                            if issue.semantic() {
                                let after_parse = attribute_after_error && issue.annotation_member_check()
                                    || matches!(issue, diagnostics::DeclarationError::VoidParameter(_))
                                        && binary.stop.allows(Phase::Process, true);
                                checked.push((diagnostics.len(), after_parse));
                                if !member_enter {
                                    attr_checks.insert((i, anchor));
                                }
                            }
                            let (_, _, mut message) = located(i, offset, issue.message(draw_diagnostics));
                            if matches!(issue, diagnostics::DeclarationError::Feature(..))
                                || track_keys && !draw_diagnostics
                            {
                                message = message.with_raw(&issue.message(true));
                            }
                            if matches!(issue, diagnostics::DeclarationError::Feature("pattern.switch", ..)) {
                                message.source_feature = Some(diagnostics::keys::SourceFeature::PatternSwitchLabel);
                            }
                            let order = if has_lexical_errors && !issue.semantic() {
                                emitted = anchor.max(emitted);
                                emitted
                            } else {
                                anchor
                            };
                            diagnostics.push((i, order, message));
                        },
                    )
                    .map(|mut group| {
                        if signatures_only {
                            // The body lookup deliberately leaves those names unresolved.
                            source_checks[i].enter_issues.retain(|issue| {
                                issue.phase != syntax::missing::Phase::Body
                            });
                            // Body-local classes and their member classes
                            // cannot contribute to the enclosing signature.
                            let mut hidden: HashSet<_> = group.iter()
                                .filter(|c| c.local.is_some() || c.anonymous.is_some())
                                .map(|c| c.name.clone()).collect();
                            while !hidden.is_empty() {
                                let before = hidden.len();
                                for c in &group {
                                    if c.enclosing.as_ref().is_some_and(|n| hidden.contains(n)) {
                                        hidden.insert(c.name.clone());
                                    }
                                }
                                if hidden.len() == before {
                                    break;
                                }
                            }
                            group.retain(|c| !hidden.contains(&c.name));
                        }
                        let info = group.iter().position(|c| c.name.ends_with("package-info"));
                        if let Some((name, offset)) = package.clone() {
                            if let Some(annotated) = package_infos.get_mut(&name) {
                                let message = crate::lint::warn(draw_diagnostics, None, "compiler.warn.pkg-info.already.seen", &[&name]);
                                enter_warnings.push(located(i, offset, message).2.text);
                                // Like javac's `Annotate`, allow only one set of annotations per package.
                                if let Some(index) = info
                                    && std::mem::replace(annotated, true)
                                {
                                    let offset = group[index].annotations[0].offset.unwrap_or(0);
                                    let message = crate::messages::diag!(
                                        draw_diagnostics,
                                        "compiler.err.already.annotated",
                                        crate::messages::kind(draw_diagnostics, "package"),
                                        name
                                    );
                                    enter_errors.push(located(i, offset, message));
                                    group.remove(index);
                                }
                            } else {
                                package_infos.insert(name, info.is_some());
                            }
                        }
                        if !package_info
                            && let Some(index) = group.iter().position(|c| c.name.ends_with("package-info"))
                        {
                            let offset = group[index].annotations[0].offset.unwrap_or(0);
                            let message = crate::messages::diag!(draw_diagnostics, "compiler.err.pkg.annotations.sb.in.package-info.java");
                            enter_errors.push(located(i, offset, message.into()));
                            group.remove(index);
                        }
                        // Like javac's `-Xpkginfo:always`, emit package-info.class even without
                        // annotations.
                        if package_info_always
                            && info.is_none()
                            && let Some((name, _)) = &package
                        {
                            let package = format!("{}/", name.replace('.', "/"));
                            group.push(syntax::Class::package_info(&package, vec![], Default::default()));
                        }
                        if let Some((offset, owner)) = &other_module {
                            let message = crate::messages::diag!(draw_diagnostics, "compiler.err.package.in.other.module", owner);
                            enter_errors.push(located(i, *offset, message));
                            // javac enters the classes in the unnamed module's package, which the
                            // module's own package hides from every lookup.
                            hidden_classes |= !group.is_empty();
                            if !group.iter().any(|c| libraries.hidden_sources.contains(&c.name)) {
                                // A declaration shadowing a system class has its own members,
                                // while references by name must still bind to the system class.
                                // Nested classes would require remapping enclosing references too.
                                if let [class] = &mut group[..]
                                    && class.enclosing.is_none()
                                    && !package_info
                                {
                                    class.name.push_str(classpath::SHADOWED_SOURCE);
                                    class.declaration_type_cache.get_mut().take();
                                    // Enum constants implicitly have the type of this declaration,
                                    // unlike explicit type names that refer to the system class.
                                    if class.is_enum_declaration() {
                                        for field in &mut class.fields {
                                            if field.flags & syntax::ENUM != 0 {
                                                field.ty = syntax::Type::Object(class.name.clone().into());
                                            }
                                        }
                                    }
                                    // Hidden declarations were excluded from the header duplicate check.
                                    duplicate_names = true;
                                } else {
                                    group.clear();
                                }
                            }
                        }
                        for class in &group {
                            duplicate_names |= class.local.as_ref().is_some_and(|local| local.is_duplicate());
                            if let Some((offset, message)) = class_names::public_filename_error(path, class, draw_diagnostics) {
                                enter_errors.push(located(i, offset, message));
                            }
                        }
                        group
                    });
            let deferred_here = !source_checks[i].deferred_bodies.is_empty();
            if deferred_here {
                deferred_bodies[i] = std::mem::take(&mut source_checks[i].deferred_bodies);
            }
            let checks = &mut source_checks[i];
            duplicate_names |= checks.duplicate_members;
            let vars = &mut checks.unnamed_variables;
            if binary.source_level >= 22 {
                vars.clear();
            }
            vars.sort_unstable();
            vars.dedup();
            let preview_class = unnamed && compiler_release < 25;
            let uses_preview =
                preview_class || !vars.is_empty() || !checks.string_templates.is_empty();
            if uses_preview {
                lint.preview_features(
                    path,
                    binary.preview,
                    draw_diagnostics,
                    [
                        if preview_class {
                            &source.unnamed_sites
                        } else {
                            &[]
                        },
                        if binary.preview { vars } else { &[] },
                        &checks.string_templates,
                    ],
                    |pos, msg| located(i, pos, msg),
                    &mut diagnostics,
                );
            }
            if unnamed {
                if compiler_release >= 25 && release < 25 {
                    syntax_errors = true;
                    syntax_positions.insert((i, source.unnamed_sites[0]));
                    let feature =
                        diagnostics::DeclarationError::Feature("implicit.classes", release, 25);
                    diagnostics.push(located(
                        i,
                        source.unnamed_sites[0],
                        feature.message(draw_diagnostics),
                    ));
                }
                for &offset in &source.invalid_unnamed_items {
                    if lexical.contains(&offset) {
                        continue;
                    }
                    let issue = if release >= 25 && source.package_offset().is_none() {
                        diagnostics::DeclarationError::ExpectedTypeOrMember
                    } else {
                        diagnostics::DeclarationError::ExpectedTopLevel(binary.source_level)
                    };
                    diagnostics.push(located(i, offset, issue.message(draw_diagnostics)));
                }
                if let Some(offset) = source.package_offset() {
                    let issue = diagnostics::DeclarationError::UnnamedClassPackage(compiler_release);
                    let msg = issue.message(draw_diagnostics);
                    diagnostics.push(located(i, offset, msg));
                }
            }
            match parsed {
                Ok(mut group) => {
                    // A package owned by another module can hide the entire group.
                    if unnamed
                        && let Some(top) = group.iter_mut()
                            .find(|c| c.enclosing.is_none() && !c.name.ends_with("package-info"))
                    {
                        if preview_class {
                            top.flags |= syntax::SYNTHETIC;
                        }
                        if (binary.preview || release >= 25)
                            && diagnostics.is_empty()
                            && (!lint.werror || lint.preview.warnings.is_empty())
                            && !top.methods.iter().any(syntax::Method::launchable_main)
                        {
                            let key = if release >= 25 {
                                "compiler.err.implicit.class.does.not.have.main.method"
                            } else {
                                "compiler.err.unnamed.class.does.not.have.main.method"
                            };
                            let msg = crate::messages::diag!(draw_diagnostics, key);
                            let pos = if release >= 25 {
                                top.hierarchy_sites.as_ref().unwrap().declaration
                            } else {
                                source.primary_pos(top)
                            };
                            diagnostics.push(located(i, pos, msg.into()));
                        }
                    }
                    let file = path.file_name().unwrap_or_default().to_string_lossy();
                    for class in group.iter_mut().filter(|c| {
                        c.enclosing.is_none()
                            && c.flags & syntax::PUBLIC == 0
                            && classpath::auxiliary_source(&c.name, &file)
                    }) {
                        class.auxiliary = Some(path.display().to_string());
                    }
                    // -XDforcePreview marks class files as if the source used a preview feature.
                    let uses_preview = uses_preview || lint.force_preview && binary.preview;
                    let sibling_dir = binary.sibling_output.then(|| path.parent())
                        .flatten().filter(|dir| dir.as_os_str().is_empty() || dir.is_dir());
                    if sibling_dir.is_some()
                        || uses_preview
                        || binary.debug.coverage
                        || binary.debug.source
                        || binary.debug.lines
                        || !source_checks[i].scoped_bounds.is_empty()
                        || !source_checks[i].erroneous_formals.is_empty()
                        || !source_checks[i].type_applications.is_empty()
                        || !source_checks[i].name_parens.is_empty()
                        || !source_checks[i].call_arguments.is_empty()
                        || !source_checks[i].grouped_arguments.is_empty()
                        || !source_checks[i].grouped_reads.is_empty()
                        || !source_checks[i].repeated_groups.is_empty()
                        || deferred_here
                        || source_checks[i]
                            .annotations
                            .iter()
                            .any(|a| a.in_body && !a.arguments.is_empty())
                    {
                        let source = std::rc::Rc::new(syntax::unicode::SourceInfo {
                            sibling_dir: sibling_dir.map(Into::into),
                            scoped_bounds: std::mem::take(&mut source_checks[i].scoped_bounds),
                            erroneous_formals: std::mem::take(
                                &mut source_checks[i].erroneous_formals,
                            ),
                            invalid_repeated_annotations: Default::default(),
                            local_annotation_values: Default::default(),
                            preview: uses_preview,
                            coverage: source_checks[i]
                                .coverage_sites
                                .take()
                                .map(|sites| Box::new(texts[i].coverage(*sites, path))),
                            type_applications: std::mem::take(
                                &mut source_checks[i].type_applications,
                            ),
                            name_parens: std::mem::take(&mut source_checks[i].name_parens),
                            call_arguments: std::mem::take(&mut source_checks[i].call_arguments),
                            grouped_arguments: std::mem::take(
                                &mut source_checks[i].grouped_arguments,
                            ),
                            grouped_reads: std::mem::take(&mut source_checks[i].grouped_reads),
                            file: binary.debug.source.then(|| {
                                path.file_name()
                                    .unwrap_or_default()
                                    .to_string_lossy()
                                    .into_owned()
                            }),
                            starts: std::mem::take(&mut line_starts[i]),
                            bodies: Default::default(),
                        });
                        if !source.name_parens.is_empty() {
                            grouped_names.push((i, source.clone()));
                        }
                        for class in &mut group {
                            class.source = Some(source.clone());
                        }
                    }
                    origins.extend(std::iter::repeat_n(i, group.len()));
                    if defer {
                        file_units[i] = units.len()..units.len() + group.len();
                    }
                    units.extend(group);
                }
                Err(syntax::ParseFailure::Reported) => syntax_failed = true,
                Err(syntax::ParseFailure::Message(err)) => {
                    errors.push(format!("{}: {err}", path.display()))
                }
            }
            if binary.source_output.is_some() {
                printable.push(source);
            }
        }
        syntax::release_token_pages();
        if options::env().jobs_stats {
            let methods = units.iter().map(|c| c.methods.len()).sum::<usize>();
            let deferred: usize = deferred_bodies.iter().map(Vec::len).sum();
            eprintln!(
                "ravac-jobs: parse {:.0} ms, {deferred} of {methods} method bodies deferred",
                parse_start.elapsed().as_secs_f64() * 1e3
            );
        }
        console::phase("parse");
        Ok(Self {
            units,
            origins,
            printable,
            state: ParseState {
                warnings,
                source_checks,
                errors,
                diagnostics,
                reported_positions,
                recoverable,
                checked,
                attr_checks,
                void_parameters,
                validator_errors,
                syntax_errors,
                syntax_failed,
                syntax_positions,
                enter_errors,
                enter_warnings,
                hidden_classes,
                has_lexical_errors,
                recover_lexical,
                grouped_names,
                deferred_bodies,
                file_units,
                duplicate_names,
            },
        })
    }
}

/// What the checks between parsing and Enter decided.
pub struct ParseChecks {
    /// Enter warnings that follow positioned body warnings after `-Werror`.
    pub after_parse_werror: Vec<String>,
    /// Leading diagnostics from javac's Enter.
    pub type_enter_count: usize,
    pub enter_issues: bool,
    pub missing_types: bool,
    pub siblings: HashMap<String, Box<Class>>,
    pub annotations: Option<std::result::Result<module::Annotations, String>>,
}

impl ParseState {
    /// Orders the parse diagnostics as javac reports them before Enter. Breaks with the outcome
    /// when the round stops there.
    pub fn before_enter(
        &mut self,
        session: &Session<'_>,
        lint: &mut Lint,
        locate: &Locate<'_>,
        lookup: &syntax::Lookup<'_>,
        names: &elsa::sync::FrozenVec<Box<str>>,
    ) -> Result<ControlFlow<Outcome, ParseChecks>> {
        let Session {
            binary,
            draw_diagnostics,
            module,
            ..
        } = *session;
        let release = binary.source_level;
        let located = |file: usize, offset: usize, msg: String| locate.at(file, offset, msg);
        let has_lexical_errors = self.has_lexical_errors;
        let recover_lexical = self.recover_lexical;
        let syntax_errors = self.syntax_errors;
        let syntax_failed = self.syntax_failed;
        let Self {
            diagnostics,
            errors,
            checked,
            enter_warnings,
            enter_errors,
            reported_positions,
            source_checks,
            warnings,
            recoverable,
            ..
        } = self;
        let mut semantic_errors = 0;
        let mut parse_werror = false;
        let mut after_parse_werror = vec![];
        let warning_base = lint.preview.warnings.len();
        let mut warning_sites = vec![];
        if release < 17 {
            let before_parse = lint.warning_count;
            for (file, checks) in source_checks.iter_mut().enumerate() {
                checks.parse_warnings.sort_by_key(|w| w.0);
                checks.parse_warnings.dedup_by_key(|w| w.0);
                for &(offset, warning) in &checks.parse_warnings {
                    let count = lint.warning_count;
                    lint.enter_warning(
                        located(file, offset, warning.message(draw_diagnostics).into())
                            .2
                            .text,
                    );
                    if count < lint.warning_count {
                        warning_sites.push((file, offset));
                    }
                }
                if !checks
                    .enter_issues
                    .iter()
                    .any(|issue| issue.yield_warning())
                {
                    continue;
                }
                for issue in syntax::missing::in_order(
                    &checks.enter_issues,
                    syntax::missing::Phase::Declaration,
                ) {
                    if issue.yield_warning() {
                        enter_warnings.push(
                            located(
                                file,
                                issue.offset,
                                lint::ParseWarning::YieldReference
                                    .message(draw_diagnostics)
                                    .into(),
                            )
                            .2
                            .text,
                        );
                    }
                }
                checks.enter_issues.retain(|issue| {
                    if issue.yield_warning() && issue.phase == syntax::missing::Phase::Body {
                        warnings[file].events.push(lint::Warning {
                            offset: issue.offset,
                            kind: lint::WarningKind::YieldReference,
                        });
                    }
                    !issue.yield_warning()
                });
            }
            parse_werror = lint.werror
                && lint.warning_count > before_parse
                && diagnostics.is_empty()
                && errors.is_empty();
        }
        let lexical_failure = has_lexical_errors && !recover_lexical;
        if lexical_failure && binary.discovering() {
            return Ok(ControlFlow::Break(Outcome::Restart(Reason::Sources)));
        }
        if lexical_failure || syntax_errors || syntax_failed {
            let mut after_parse = vec![];
            for (index, report) in std::mem::take(checked).into_iter().rev() {
                let diagnostic = diagnostics.remove(index);
                if report {
                    after_parse.push(diagnostic);
                }
            }
            if has_lexical_errors {
                diagnostics.sort_by_key(|(file, offset, _)| (*file, *offset));
            }
            diagnostics.extend(after_parse.into_iter().rev());
        } else {
            if !parse_werror || binary.stop.allows(Phase::Attr, true) {
                let parse_count = lint.preview.warnings.len();
                for warning in std::mem::take(enter_warnings) {
                    lint.enter_warning(warning);
                }
                if parse_werror {
                    after_parse_werror = lint.preview.warnings.split_off(parse_count);
                }
            }
            semantic_errors = checked.len();
        }
        if !parse_werror && !warning_sites.is_empty() {
            // javac interleaves parser warnings and errors in token order.
            // A feature check precedes the type name check on the same token.
            // Deferred declaration checks do not precede parser warnings.
            let parse_end = checked.first().map_or(diagnostics.len(), |&(i, _)| i);
            let mut slot = 0;
            let range = warning_base..warning_base + warning_sites.len();
            for (site, warning) in warning_sites.into_iter().zip(lint.preview.warnings.drain(range)) {
                while let Some((file, offset, msg)) = diagnostics[..parse_end].get(slot) {
                    let at = (*file, *offset);
                    let feature = msg.key.as_deref()
                        .is_some_and(|key| key.starts_with("compiler.err.feature.not.supported.in.source"));
                    if at > site || at == site && !feature {
                        break;
                    }
                    slot += 1;
                }
                lint.preview.imports.push((slot, warning));
            }
        }
        if lexical_failure {
            return Ok(ControlFlow::Break(Outcome::Done(print_diagnostics(
                &diagnostics,
                &[],
                &[],
                lint,
            ))));
        }
        if let Some(report) = binary.module_failure.as_ref().filter(|_| !session.parse_only)
            && !binary.discovering()
        {
            // Only syntax errors precede the errors of the modules.
            if !syntax_errors && !syntax_failed {
                diagnostics.clear();
            }
            let _ = print_diagnostics(diagnostics, &[], &[], lint);
            let _ = report.print(lint);
            return Ok(ControlFlow::Break(Outcome::Done(std::process::ExitCode::FAILURE)));
        }
        if let Some(error) = &binary.unusable
            && !syntax_errors
            && !syntax_failed
            && !binary.discovering()
        {
            lint.expected.report(Some("compiler.err.error.reading.file"));
            diagnosticln!("{}", lint.unpositioned(error, draw_diagnostics));
            lint.error_count += 1;
            return Ok(ControlFlow::Break(Outcome::Done(std::process::ExitCode::FAILURE)));
        }
        let type_enter_count = if semantic_errors == diagnostics.len() && !enter_errors.is_empty() {
            reported_positions.extend(
                enter_errors
                    .iter()
                    .map(|(file, offset, _)| (*file, *offset)),
            );
            semantic_errors += enter_errors.len();
            let count = enter_errors.len();
            diagnostics.splice(0..0, std::mem::take(enter_errors));
            count
        } else {
            0
        };
        // javac continues attribution after non-syntax errors but skips flow analysis.
        *recoverable |= semantic_errors > 0
            && semantic_errors == diagnostics.len()
            && binary.stop.attributes_after_error();
        let enter_issues = (diagnostics.is_empty() || *recoverable)
            && source_checks.iter().any(|c| !c.enter_issues.is_empty());
        let missing_types = enter_issues && !session.parse_only
            && source_checks
                .iter()
                .any(|c| c.enter_issues.iter().any(|i| i.unresolved()));
        // Like javac, stop before Enter after syntax errors unless the stop policy overrides this.
        if (!errors.is_empty() || syntax_failed || syntax_errors && !*recoverable) && !missing_types
        {
            if !diagnostics.is_empty() && (!binary.discovering() || session.parse_only) {
                return Ok(ControlFlow::Break(Outcome::Done(print_diagnostics(
                    &diagnostics,
                    &errors,
                    &[],
                    lint,
                ))));
            }
            if errors.len() > lint.error_limit.0 {
                return Ok(ControlFlow::Break(Outcome::Done(print_diagnostics(
                    &[],
                    &errors,
                    &[],
                    lint,
                ))));
            }
            if !console::raw() {
                for message in &errors[..errors.len().saturating_sub(1)] {
                    diagnosticln!("{}", console::ravac_error(message));
                }
                return Err(errors.last().cloned().unwrap_or_default());
            }
            return Err(errors.join("\n"));
        }
        if session.parse_only {
            return Ok(ControlFlow::Break(Outcome::Done(std::process::ExitCode::SUCCESS)));
        }
        let siblings = module
            .map(|m| m.sibling_annotations(lookup, release, names, draw_diagnostics))
            .transpose()?.unwrap_or_default();
        let annotations = module
            .filter(|m| m.unit.declaration.annotated || m.unit.declaration.has_imports)
            .map(|m| m.unit.annotations(lookup, release, names, draw_diagnostics))
            .transpose()?;
        if binary.discovering() {
            return Ok(ControlFlow::Break(Outcome::Restart(Reason::Sources)));
        }
        if lint.werror
            && !lint.preview.warnings.is_empty()
            && diagnostics.is_empty()
            && errors.is_empty()
        {
            diagnostics.push((
                0,
                0,
                diagnostics::keys::Message::from(
                    lint.unpositioned(&lint::warnings_error(draw_diagnostics), draw_diagnostics),
                )
                .with_raw(&lint::warnings_error(true)),
            ));
            if !parse_werror || !binary.stop.allows(Phase::Attr, true) {
                return Ok(ControlFlow::Break(Outcome::Done(print_diagnostics(
                    &diagnostics,
                    &[],
                    &[],
                    lint,
                ))));
            }
        }
        // javac raises -Werror only while there is no error, and `after_enter` is one.
        lint.werror &= lint.after_enter.is_none();
        Ok(ControlFlow::Continue(ParseChecks {
            after_parse_werror,
            type_enter_count,
            enter_issues,
            missing_types,
            annotations,
            siblings,
        }))
    }
}

/// The qualifier q determines the member type in q.new I() {}. Finds it by compiling the hosts of
/// `unresolved` against a probe class table, for a restart that binds names in the class bodies.
pub fn resolve_qualified_parents<'u>(
    mut libraries: Classes<'u>,
    units: &'u [Class],
    unresolved: &[&Class],
    qualified_parents: &mut HashMap<String, Option<syntax::Type>>,
) -> Result<Outcome> {
    // The caller restarts with the resolved parents in the same process.
    libraries.free_headers = true;
    let mut probe = libraries.bind(units)?;
    probe.qualified_parents = Some(Default::default());
    let mut hosts = HashSet::default();
    for class in unresolved {
        let mut host = *class;
        while host.local.is_some() || host.anonymous.is_some() {
            host = probe.get(host.enclosing.as_deref().ok_or("missing enclosing class")?)?;
        }
        if hosts.insert(&host.name) {
            let _ = compile::compile(host, &probe, Some(&mut vec![]));
        }
    }
    let mut found = probe.qualified_parents.take().unwrap().into_inner();
    let prior = qualified_parents.len();
    for class in unresolved {
        if let Some(ty) = found.remove(&class.name) {
            qualified_parents.insert(class.name.clone(), Some(ty));
        }
    }
    if prior == qualified_parents.len() {
        qualified_parents.extend(unresolved.iter().map(|class| (class.name.clone(), None)));
    }
    Ok(Outcome::Restart(Reason::QualifiedParents))
}
