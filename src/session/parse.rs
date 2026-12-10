//! Parsing the source files into classes, with the errors javac reports before Enter.

use super::{Declared, Locate, Session};
use crate::classpath::{self, Classes};
use crate::hash::{HashMap, HashSet};
use crate::lint::{self, Lint, Located};
use crate::phases::Phase;
use crate::syntax::{self, Class, ImportPrelude, Result, Source};
use crate::{class_names, console, diagnostics, options, restart};
use std::ops::Range;
use std::rc::Rc;

/// The parsed classes and what parsing reported, before javac's Enter.
pub struct Parsed<'s> {
    pub units: Vec<Class>,
    /// The file of each unit.
    pub origins: Vec<usize>,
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
    /// Sources for `-printsource`.
    pub printable: Vec<Source<'s>>,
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

        let index_local = |class: &Class, members| libraries.index_local_parents(class, members);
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
        }
        console::phase("hierarchy");
        let parse_start = std::time::Instant::now();
        for (i, source) in sources.into_iter().enumerate() {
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
            let path = &inputs[i];
            for (anchor, offset, issue) in &source.lexical_errors {
                syntax_errors = true;
                syntax_positions.insert((i, *offset));
                recover_lexical &= matches!(issue, diagnostics::LexicalError::IllegalDot);
                let (_, _, mut message) = located(i, *offset, issue.message(draw_diagnostics));
                if track_keys && !draw_diagnostics {
                    message = message.with_raw(&issue.message(true));
                }
                diagnostics.push((i, *anchor, message));
            }
            let unnamed = !source.unnamed_sites.is_empty();
            let mut reported = HashSet::default();
            let lexical: Vec<_> = source.lexical_errors.iter().map(|e| e.1).collect();
            let package_info = path.file_name() == Some(std::ffi::OsStr::new("package-info.java"));
            let package = package_info.then(|| source.package_name()).flatten();
            let other_module = if release >= 9
                && let Some(start) = source.package_offset()
                && let Some((name, _)) = source.package_name()
            {
                let modules = binary.system_modules()?;
                modules
                    .package_in_other_module(&name.replace('.', "/"))
                    .map(|owner| (start, owner.to_owned()))
            } else {
                None
            };
            let parsed = source
                    .parse(
                        &lookup,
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
                            if issue.validator() {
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
                            if track_keys && !draw_diagnostics {
                                message = message.with_raw(&issue.message(true));
                            }
                            diagnostics.push((i, anchor, message));
                        },
                    )
                    .map(|mut group| {
                        let info = group.iter().position(|c| c.name.ends_with("package-info"));
                        if let Some((name, offset)) = package.clone() {
                            if let Some(annotated) = package_infos.get_mut(&name) {
                                let message = if draw_diagnostics {
                                    format!("compiler.warn.pkg-info.already.seen: {name}")
                                } else {
                                    format!("warning: a package-info.java file has already been seen for package {name}")
                                };
                                enter_warnings.push(located(i, offset, message).2.text);
                                // Like javac's `Annotate`, allow only one set of annotations per package.
                                if let Some(index) = info
                                    && std::mem::replace(annotated, true)
                                {
                                    let offset = group[index].annotations[0].offset.unwrap_or(0);
                                    let message = if draw_diagnostics {
                                        format!("compiler.err.already.annotated: kindname.package, {name}")
                                    } else {
                                        format!("package {name} has already been annotated")
                                    };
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
                            let message = if draw_diagnostics {
                                "compiler.err.pkg.annotations.sb.in.package-info.java"
                            } else {
                                "package annotations should be in file package-info.java"
                            };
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
                            let message = if draw_diagnostics {
                                format!("compiler.err.package.in.other.module: {owner}")
                            } else {
                                format!("package exists in another module: {owner}")
                            };
                            enter_errors.push(located(i, *offset, message));
                            // javac enters the classes in the unnamed module's package, which the
                            // module's own package hides from every lookup.
                            hidden_classes |= !group.is_empty();
                            group.clear();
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
                    diagnostics.push(located(
                        i,
                        offset,
                        diagnostics::DeclarationError::ExpectedTopLevel(binary.source_level)
                            .message(draw_diagnostics),
                    ));
                }
                if let Some(offset) = source.package_offset() {
                    let msg = match (compiler_release >= 25, draw_diagnostics) {
                        (true, true) => {
                            "compiler.err.implicit.class.should.not.have.package.declaration"
                        }
                        (true, false) => "compact source file should not have package declaration",
                        (false, true) => {
                            "compiler.err.unnamed.class.should.not.have.package.declaration"
                        }
                        (false, false) => "unnamed class should not have package declaration",
                    };
                    diagnostics.push(located(i, offset, msg.into()));
                }
            }
            match parsed {
                Ok(mut group) => {
                    if unnamed {
                        let top = group
                            .iter_mut()
                            .find(|c| c.enclosing.is_none() && !c.name.ends_with("package-info"))
                            .unwrap();
                        if preview_class {
                            top.flags |= syntax::SYNTHETIC;
                        }
                        if (binary.preview || release >= 25)
                            && diagnostics.is_empty()
                            && (!lint.werror || lint.preview.warnings.is_empty())
                            && !top.methods.iter().any(syntax::Method::launchable_main)
                        {
                            let msg = match (release >= 25, draw_diagnostics) {
                                (true, true) => {
                                    "compiler.err.implicit.class.does.not.have.main.method"
                                }
                                (true, false) => {
                                    "compact source file does not have main method in the form of void main() or void main(String[] args)"
                                }
                                (false, true) => {
                                    "compiler.err.unnamed.class.does.not.have.main.method"
                                }
                                (false, false) => {
                                    "unnamed class does not have main method in the form of void main() or void main(String[] args)"
                                }
                            };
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
                    if uses_preview
                        || binary.debug.coverage
                        || binary.debug.source
                        || binary.debug.lines
                        || !source_checks[i].scoped_bounds.is_empty()
                        || !source_checks[i].erroneous_formals.is_empty()
                        || !source_checks[i].type_applications.is_empty()
                        || !source_checks[i].name_parens.is_empty()
                        || !source_checks[i].call_arguments.is_empty()
                        || !source_checks[i].grouped_arguments.is_empty()
                        || !source_checks[i].repeated_groups.is_empty()
                        || deferred_here
                        || source_checks[i]
                            .annotations
                            .iter()
                            .any(|a| a.in_body && !a.arguments.is_empty())
                    {
                        let source = std::rc::Rc::new(syntax::unicode::SourceInfo {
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
                                .map(|sites| Box::new(texts[i].coverage(sites, path))),
                            type_applications: std::mem::take(
                                &mut source_checks[i].type_applications,
                            ),
                            name_parens: std::mem::take(&mut source_checks[i].name_parens),
                            call_arguments: std::mem::take(&mut source_checks[i].call_arguments),
                            grouped_arguments: std::mem::take(
                                &mut source_checks[i].grouped_arguments,
                            ),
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
            printable,
            deferred_bodies,
            file_units,
            duplicate_names,
        })
    }
}
