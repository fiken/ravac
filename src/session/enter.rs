//! javac's Enter: binding the class table and the errors reported before attribution.

use super::parse::{ParseChecks, ParseState};
use super::print_diagnostics;
use super::{Locate, Session};
use crate::classpath::{self, Classes};
use crate::hash::{HashMap, HashSet};
use crate::lint::{self, Lint, Located};
use crate::restart::{Outcome, Reason};
use crate::syntax::{self, Class, Result};
use crate::{annotation, class_names, compile, diagnostics, module, parallel};
use std::ops::ControlFlow;
use std::rc::Rc;

/// The bound class table and what Enter reported, ready for the body loop.
pub struct Entered<'u> {
    pub classes: Classes<'u>,
    pub module: Option<module::Checked<'u>>,
    pub emit_descriptor: bool,
    pub state: EnterState,
}

/// Diagnostics and per-file state that the body loop extends.
pub struct EnterState {
    pub warnings: Vec<lint::SourceWarnings>,
    pub source_checks: Vec<syntax::SourceChecks>,
    pub errors: Vec<String>,
    pub diagnostics: Vec<Located>,
    pub reported_positions: HashSet<(usize, usize)>,
    pub attr_checks: HashSet<(usize, usize)>,
    /// Errors in local class members, reported with their host class.
    pub member_errors: HashMap<String, Vec<Located>>,
    pub header_errors: Vec<(usize, Located)>,
    /// Diagnostics javac reports while attributing a class: its index, declaration and entry.
    pub pending: Vec<(usize, Option<(usize, bool)>, Located)>,
    pub annotated: Vec<HashSet<usize>>,
    pub bad_classes: HashSet<String>,
    /// Declaration annotations to validate while the children compile.
    pub late_annotations: bool,
    pub checked_targets: usize,
    pub target_warnings: bool,
    pub entered_issues: usize,
    pub plain_types: HashSet<String>,
    pub before_attr: usize,
    pub has_bound_errors: bool,
    pub body_start: usize,
    pub grouped_names: Vec<(usize, Rc<syntax::unicode::SourceInfo>)>,
    pub deferred_bodies: Vec<Vec<syntax::DeferredBody>>,
    pub file_units: Vec<std::ops::Range<usize>>,
    pub after_parse_werror: Vec<String>,
}

impl<'u> Entered<'u> {
    /// Binds the class table and reports javac's Enter, MemberEnter and Annotate errors. Breaks with
    /// the outcome when the round stops before attribution.
    pub fn enter(
        session: &Session<'u>,
        units: &'u [Class],
        origins: &[usize],
        mut libraries: Classes<'u>,
        state: ParseState,
        checks: ParseChecks,
        locate: &Locate<'_>,
        lint: &mut Lint,
        defer: bool,
    ) -> Result<ControlFlow<Outcome, Self>> {
        let Session {
            inputs,
            texts,
            binary,
            dest,
            emit_count,
            draw_diagnostics,
            duplicates,
            module,
            ..
        } = *session;
        let track_keys = locate.track_keys;
        let located = |file: usize, offset: usize, msg: String| locate.at(file, offset, msg);
        let ParseState {
            mut warnings,
            mut source_checks,
            errors,
            mut diagnostics,
            mut reported_positions,
            mut recoverable,
            mut attr_checks,
            void_parameters,
            validator_errors,
            syntax_errors,
            syntax_positions,
            hidden_classes,
            grouped_names,
            deferred_bodies,
            file_units,
            ..
        } = state;
        let ParseChecks {
            after_parse_werror,
            type_enter_count,
            enter_issues,
            missing_types,
            annotations,
            siblings,
        } = checks;
        libraries.free_headers = session.in_batch() || parallel::jobs(inputs.len().min(emit_count)) <= 1;
        let mut classes = libraries.bind(&units)?;
        classes
            .hidden_imports
            .extend(source_checks.iter().flat_map(|c| c.hidden_imports.iter().cloned()));
        classes
            .hidden_packages
            .extend(source_checks.iter().flat_map(|c| c.hidden_packages.iter().cloned()));
        macro_rules! located {
            ($file:expr, $offset:expr, $message:expr $(,)?) => {
                locate.explained(&classes, $file, $offset, $message)
            };
        }
        classes.diagnostic_sources.extend(
            units
                .iter()
                .zip(origins)
                .map(|(c, &file)| (c.name.as_str(), &texts[file])),
        );
        if !lint.quiet || lint.expected.active() {
            classes.resolution_notes = binary.verbose_resolution.notes(draw_diagnostics);
        }
        let mut name_errors = vec![];
        let mut member_errors = HashMap::<_, Vec<_>>::default();
        for duplicate in duplicates {
            let error = located!(
                duplicate.file,
                duplicate.offset,
                class_names::message(&duplicate.issue, &classes, draw_diagnostics)?,
            );
            if let class_names::Collision::Defined(name) = &duplicate.issue
                && let previous = classes.get(name)?
                && (previous.local.is_some()
                    || classes.local_hosts.contains_key(previous.name.as_str()))
            {
                member_errors
                    .entry(classes.nest_host(previous)?.name.clone())
                    .or_default()
                    .push(error);
            } else {
                name_errors.push(error);
            }
        }
        for (class, &file) in units.iter().zip(origins) {
            if let Some((other, local)) = class_names::enclosing_conflict(class, &classes)
                && let Some(site) = &class.hierarchy_sites
            {
                reported_positions.insert((file, site.declaration));
                let entry = located!(
                    file,
                    site.declaration,
                    class_names::defined(other, &classes, draw_diagnostics)?,
                );
                if local {
                    member_errors
                        .entry(classes.nest_host(class)?.name.clone())
                        .or_default()
                        .push(entry);
                } else {
                    name_errors.push(entry);
                }
            }
        }
        // javac completes members when Enter constructs the diagnostic for a name clash.
        let first_name_error = name_errors.iter().map(|(file, pos, _)| (*file, *pos)).min();
        let mut type_errors = Vec::new();
        for (file, checks) in source_checks.iter_mut().enumerate() {
            for (offset, issue, local_owner) in checks.member_type_errors.drain(..) {
                if !reported_positions.insert((file, offset)) {
                    continue;
                }
                let entry = located!(file, offset, issue.message(draw_diagnostics));
                if let Some(owner) = local_owner {
                    let host = classes.nest_host(classes.get(&owner)?)?;
                    member_errors
                        .entry(host.name.clone())
                        .or_default()
                        .push(entry);
                } else if first_name_error.is_some_and(|first| first < (file, offset)) {
                    name_errors.push(entry);
                } else {
                    type_errors.push(entry);
                }
            }
        }
        let name_clashes = !name_errors.is_empty();
        if binary.compiler_level >= 25 {
            type_errors.append(&mut name_errors);
        }
        if !type_errors.is_empty() || !name_errors.is_empty() {
            recoverable |= diagnostics.is_empty() && binary.stop.attributes_after_error();
            if !type_errors.is_empty() {
                let end = type_enter_count + type_errors.len();
                diagnostics.splice(type_enter_count..type_enter_count, type_errors);
                diagnostics[..end].sort_by_key(|(file, offset, _)| (*file, *offset));
            }
            name_errors.sort_by_key(|(file, offset, _)| (*file, *offset));
            diagnostics.append(&mut name_errors);
        }
        let entered_classes = if name_clashes {
            diagnostics.len()
        } else {
            type_enter_count
        };
        let emit_descriptor =
            binary.source_output.is_none() && module.is_some_and(|m| m.emit_descriptor);
        let module_constants = module.is_some_and(|m| m.unit.declaration.annotated);
        if module_constants {
            compile::resolve_constants(&units, &classes)?;
        }
        let mut module = module
            .map(|module| {
                let own = units.iter().map(|c| c.name.as_str()).collect();
                module.check(
                    annotations,
                    siblings,
                    &classes,
                    own,
                    dest,
                    binary.system_modules()?,
                    lint,
                    draw_diagnostics,
                )
            })
            .transpose()?;
        let module_report = module.as_ref().map(|m| &m.report);
        for checks in &mut source_checks {
            syntax::missing::resolve_access(&mut checks.enter_issues, &classes)?;
        }
        let mut hidden = syntax::missing::HiddenClasses::default();
        for phase in 0..3 {
            for issue in source_checks.iter_mut().flat_map(|c| &mut c.enter_issues) {
                let order = match issue.phase {
                    _ if issue.from_import => 0,
                    syntax::missing::Phase::Body => 2,
                    _ => 1,
                };
                if order == phase {
                    hidden.resolve(issue, &classes)?;
                }
            }
        }
        let enter_issues = enter_issues && source_checks.iter().any(|c| !c.enter_issues.is_empty());
        lint.preview.completion_errors = (entered_classes, usize::MAX);
        let mut header_errors = Vec::new();
        // With missing types, javac reports duplicates among the member signatures in MemberEnter.
        let mut member_duplicates = Vec::new();
        {
            let start = diagnostics.len();
            // javac's MemberEnter reports them in member order with the other member errors.
            let merged = missing_types || enter_issues && start == 0;
            let mut duplicates = HashMap::default();
            for (owner, &file) in units.iter().zip(origins) {
                let checked = compile::check_duplicate_methods(
                    &classes,
                    owner,
                    draw_diagnostics,
                    |offset, kind, message| {
                        duplicates.insert((owner.name.as_str(), offset), kind);
                        // Attr enters the members of a local class with its body.
                        let local = owner.local.is_some() || owner.anonymous.is_some();
                        if !local && !reported_positions.contains(&(file, offset)) {
                            let error = located!(file, offset, message);
                            if merged {
                                member_duplicates.push(error);
                            } else {
                                diagnostics.push(error);
                            }
                        }
                    },
                );
                if !missing_types {
                    checked?;
                }
            }
            classes.duplicate_methods = duplicates;
            if start == 0
                && (!diagnostics.is_empty() || !missing_types && !member_duplicates.is_empty())
            {
                recoverable = true;
            }
        }
        let mut invalid_header = false;
        let mut report = |file, offset, msg| {
            invalid_header = true;
            if !reported_positions.contains(&(file, offset)) {
                diagnostics.push(located!(file, offset, msg));
            }
        };
        let mut missing_supers = vec![];
        let mut final_supers = vec![];
        let mut local_supers = vec![];
        compile::check_inheritance(
            &units,
            &origins,
            &classes,
            draw_diagnostics,
            missing_types,
            &mut missing_supers,
            &mut final_supers,
            &mut local_supers,
            &mut report,
        )?;
        recoverable &= !invalid_header && errors.is_empty();
        if !final_supers.is_empty() && diagnostics.is_empty() && errors.is_empty() {
            recoverable = true;
        }
        let merges_supers = missing_types && enter_issues && (diagnostics.is_empty() || recoverable);
        for (file, offset, msg) in final_supers {
            if reported_positions.insert((file, offset)) {
                let error = located!(file, offset, msg);
                // javac completes each class before the next, so missing types mix with these.
                if merges_supers {
                    member_duplicates.push(error);
                } else {
                    diagnostics.push(error);
                }
            }
        }
        // javac completes the imports of a file before the supertypes of its classes.
        let imports = source_checks.iter().flat_map(|c| &c.bad_imports);
        let imported: Vec<_> = imports
            .filter(|_| enter_issues)
            .map(|(_, name)| name.clone())
            .collect();
        let mut bad_classes: HashSet<_> = imported.iter().cloned().collect();
        missing_supers.retain(|(.., kind)| match kind {
            diagnostics::BodyError::BadClass(name) => bad_classes.insert(name.clone()),
            _ => true,
        });
        let before_supers = diagnostics.len();
        if !missing_supers.is_empty() {
            recoverable |= diagnostics.is_empty() && errors.is_empty();
            for (file, offset, kind) in missing_supers {
                let raw = kind.raw_message(&classes);
                let msg = if draw_diagnostics {
                    raw.clone()
                } else {
                    kind.plain_message(&classes)
                };
                let mut entry = located!(file, offset, msg);
                if track_keys {
                    entry.2 = entry.2.with_raw(&raw);
                }
                diagnostics.push(entry);
            }
        }
        let supers = before_supers..diagnostics.len();
        let mut import_errors = Vec::new();
        let deferred_imports: HashSet<_> = source_checks
            .iter()
            .enumerate()
            .flat_map(|(file, checks)| {
                let deferred = checks.imports.iter().filter(|(_, check)| check.deferred());
                deferred.map(move |(offset, _)| (file, *offset))
            })
            .collect();
        let mut body_issues = 0..0;
        let mut body_anchored = false;
        // Signature errors of local class members by position, with the class body where javac's
        // MemberEnter reports them.
        let member_enter = std::cell::RefCell::new(HashMap::default());
        syntax::imports::check(
            &source_checks,
            &classes,
            draw_diagnostics,
            &mut bad_classes,
            |f, p, m| import_errors.push(located!(f, p, m)),
        )?;
        for name in &imported {
            bad_classes.remove(name);
        }
        // javac reports Enter and MemberEnter errors first, then Annotate (including missing annotation
        // names), then Attr.
        let mut annotated = vec![HashSet::default(); source_checks.len()];
        let mut annotations_checked = false;
        let mut annotation_validation = annotation::Validation::default();
        let invalid_bounds = |classes: &classpath::Classes<'_>| {
            let mut bound_errors = vec![];
            for (file, checks) in source_checks.iter().enumerate() {
                for (offset, bound) in &checks.invalid_bounds {
                    let msg = bound.diagnostic(classes, draw_diagnostics);
                    bound_errors.push(locate.explained(classes, file, *offset, msg));
                }
            }
            bound_errors
        };
        let entered = diagnostics.is_empty() || recoverable;
        if let Some((file, offset)) = compile::object_completion_site(&units, &origins, &classes)? {
            let message = if classes.fail_complete.as_deref() == Some("java.lang.Object") {
                let name = if draw_diagnostics { "java.lang.Object" } else { "Object" };
                diagnostics::completion_failure(name, draw_diagnostics)
            } else {
                diagnostics::missing_class_message(&classes, "java/lang/Object", draw_diagnostics)
            };
            diagnostics.push(located!(file, offset, message));
        }
        if enter_issues {
            if entered {
                use syntax::missing::Phase;
                let import_slots = std::cell::RefCell::new(vec![0; source_checks.len()]);
                let file_order = syntax::missing::file_completion_order(&source_checks);

                let anchored = std::cell::Cell::new(false);
                // Before modules, a wildcard import enters its parent packages
                // when javac completes the importing file's first class.
                let enter_packages = |file: usize| -> Result<()> {
                    if classes.source_level < 9 {
                        for (_, check) in &source_checks[file].imports {
                            if let syntax::imports::Check::Package(p) = check
                                && classes.has_package(p, false)?
                            {
                                classes.record_legacy_package(p);
                            }
                        }
                    }
                    Ok(())
                };
                let mut phases = |diagnostics: &mut Vec<_>, phase| -> Result<()> {
                    use syntax::missing::EnterStep;
                    let mut emit = |file: usize,
                                    ordered: &[&syntax::missing::EnterIssue],
                                    diagnostics: &mut Vec<_>| -> Result<()> {
                        let begin = diagnostics.len();
                        let mut file_anchored = false;
                        for issue in ordered {
                            if syntax_positions.contains(&(file, issue.offset)) {
                                continue;
                            }
                            if issue
                                .bad_class()
                                .is_some_and(|name| !bad_classes.insert(name.to_owned()))
                            {
                                continue;
                            }
                            if let Some(message) =
                                issue.keyed_diagnostic(&classes, draw_diagnostics, track_keys)?
                            {
                                let mut entry = located!(file, issue.offset, message.text);
                                if let Some(anchor) = issue.anchor.filter(|_| phase == Phase::Body)
                                {
                                    entry.1 = anchor;
                                    anchored.set(true);
                                    file_anchored = true;
                                } else if let Some(open) = issue.member_enter {
                                    member_enter.borrow_mut().insert((file, issue.offset), open);
                                }
                                entry.2.key = message.key;
                                diagnostics.push(entry);
                            }
                        }
                        if file_anchored {
                            diagnostics[begin..].sort_by_key(|entry| entry.1);
                        }
                        Ok(())
                    };
                    if phase == Phase::Declaration {
                        let mut slots = import_slots.borrow_mut();
                        let mut last = vec![0; source_checks.len()];
                        for event in syntax::missing::declaration_order(&source_checks, units) {
                            match event {
                                EnterStep::Start(file) => {
                                    if !source_checks[file].class_bodies.is_empty() {
                                        enter_packages(file)?;
                                    }
                                }
                                EnterStep::Issue(file, issue) => {
                                    emit(file, &[issue], diagnostics)?;
                                    last[file] = diagnostics.len();
                                }
                                EnterStep::Imports(file) => slots[file] = diagnostics.len(),
                            }
                        }
                        for (file, checks) in source_checks.iter().enumerate() {
                            // Static imports can complete later declarations of the same file.
                            if checks.imports.iter()
                                .any(|(_, c)| matches!(c, syntax::imports::Check::Static { .. }))
                            {
                                slots[file] = slots[file].max(last[file]);
                            }
                        }
                    } else {
                        for (file, checks) in source_checks.iter().enumerate() {
                            let ordered = syntax::missing::in_order(&checks.enter_issues, phase);
                            emit(file, &ordered, diagnostics)?;
                        }
                    }
                    Ok(())
                };
                phases(&mut diagnostics, Phase::Enter)?;
                let before_declarations = diagnostics.len();
                phases(&mut diagnostics, Phase::Declaration)?;
                // Supertypes were reported before the imports of their own and earlier files.
                for i in supers.rev().filter(|_| !imported.is_empty()) {
                    let file = diagnostics[i].0;
                    let import = diagnostics[i..].iter().rposition(|(f, pos, _)| {
                        *f <= file && source_checks[*f].bad_imports.iter().any(|(p, _)| p == pos)
                    });
                    if let Some(import) = import {
                        diagnostics[i..=i + import].rotate_left(1);
                    }
                }
                for error in member_duplicates.drain(..) {
                    let at = diagnostics[before_declarations..]
                        .iter()
                        .position(|(file, offset, _)| (*file, *offset) > (error.0, error.1))
                        .map_or(diagnostics.len(), |i| before_declarations + i);
                    for slot in import_slots.borrow_mut().iter_mut().filter(|s| **s > at) {
                        *slot += 1;
                    }
                    diagnostics.insert(at, error);
                }
                let declaration_errors = diagnostics.len() - before_declarations;
                if missing_types {
                    lint.preview.leading_errors = diagnostics.len();
                }
                // An incorrect receiver type allows attribution to continue, as with other semantic
                // errors.
                if !missing_types {
                    recoverable |= binary.stop.attributes_after_error();
                }
                if !module_constants {
                    compile::resolve_constants(&units, &classes)?;
                }
                let import_count = import_errors.len();
                recoverable |= diagnostics.is_empty() && errors.is_empty() && import_count > 0;
                // javac checks a file's imports once its first class is complete.
                let mut imports = std::mem::take(&mut import_errors);
                let slots = import_slots.take();
                let mut file_order = file_order;
                file_order.sort_by_key(|&file| slots[file]);
                for &file in file_order.iter().rev() {
                    let slot = slots[file];
                    // javac checks the imports of files without classes after all classes.
                    let classless = units.iter().zip(origins).all(|(unit, &origin)| {
                        origin != file || unit.name.ends_with("package-info")
                    });
                    if classless {
                        enter_packages(file)?;
                        continue;
                    }
                    let (own, rest) = imports.into_iter().partition(|e| e.0 == file);
                    imports = rest;
                    diagnostics.splice(slot..slot, own);
                }
                diagnostics.append(&mut imports);
                lint.preview.completion_errors.1 = diagnostics.len();
                let before = diagnostics.len();
                annotation::attribute(
                    &source_checks,
                    &units,
                    &origins,
                    &classes,
                    draw_diagnostics,
                    false,
                    &mut annotated,
                    |file, offset, constant| warnings[file].annotation_constant(offset, constant),
                    |file, offset, msg| diagnostics.push(located!(file, offset, msg)),
                )?;
                let mut annotation_errors = diagnostics.len() - before;
                let start = diagnostics.len();
                recoverable |= missing_types
                    && diagnostics.len() == declaration_errors + import_count + annotation_errors
                    && errors.is_empty()
                    && !source_checks
                        .iter()
                        .any(|checks| checks.enter_issues.iter().any(|i| i.blocks_attribution()));
                if !session.signatures_only {
                    phases(&mut diagnostics, Phase::Body)?;
                }
                body_issues = start..diagnostics.len();
                body_anchored = anchored.get();
                for (file, offset, _) in &diagnostics[body_issues.clone()] {
                    let events = &mut warnings[*file].events;
                    if let Some(i) = events.iter().position(|w| {
                        w.offset == *offset && matches!(w.kind, lint::WarningKind::YieldReference)
                    }) {
                        events.remove(i);
                        lint.enter_warning(
                            located!(
                                *file,
                                *offset,
                                lint::ParseWarning::YieldReference
                                    .message(draw_diagnostics)
                                    .into(),
                            )
                            .2
                            .text,
                        );
                    }
                }
                let before = diagnostics.len();
                let local_anchors = annotation::attribute(
                    &source_checks,
                    &units,
                    &origins,
                    &classes,
                    draw_diagnostics,
                    true,
                    &mut annotated,
                    |file, offset, constant| warnings[file].annotation_constant(offset, constant),
                    |file, offset, msg| diagnostics.push(located!(file, offset, msg)),
                )?;
                annotation_errors += diagnostics.len() - before;
                // javac attributes annotations in bodies with their statements.
                if body_issues.end == before && diagnostics.len() > before {
                    anchor_body_annotations(&mut diagnostics[before..], local_anchors);
                    body_issues.end = diagnostics.len();
                    body_anchored = true;
                }
                let before = diagnostics.len();
                annotation_validation = annotation::check(
                    &source_checks,
                    &units,
                    &origins,
                    &classes,
                    draw_diagnostics,
                    &mut annotated,
                    |file, offset, msg| diagnostics.push(located!(file, offset, msg)),
                )?;
                annotation_errors += diagnostics.len() - before;
                annotations_checked = true;
                // Like javac, annotation errors leave attribution of the bodies to go on.
                classes.annotation_errors |= annotation_errors > 0;
                recoverable &= !annotation_validation.stops;
            }
            if missing_types {
                if !recoverable && !binary.policy.is_some_and(|p| p.attributes_after_error()) {
                    diagnostics.append(&mut import_errors);
                    if entered
                        && binary.policy.is_none()
                        && binary.stop.attributes_after_error()
                        && !member_errors.is_empty()
                    {
                        diagnostics.extend(member_errors.into_values().flatten());
                        diagnostics[body_issues.start..]
                            .sort_by_key(|(file, pos, _)| (*file, *pos));
                    }
                    if entered && !syntax_errors && binary.stop.attributes_after_error() {
                        diagnostics.extend(invalid_bounds(&classes));
                    }
                    let module_errors = module_report.map_or(&[][..], |r| &r.errors);
                    lint.import_warnings(
                        &mut warnings,
                        &classes,
                        draw_diagnostics,
                        &diagnostics,
                        &deferred_imports,
                        &located,
                    );
                    let status = print_diagnostics(&diagnostics, module_errors, &[], lint);
                    classes.report_annotation_members(draw_diagnostics, lint);
                    classes.report_unknown_targets(
                        0,
                        &source_checks,
                        &units,
                        &origins,
                        draw_diagnostics,
                        lint,
                    )?;
                    return Ok(ControlFlow::Break(Outcome::Done(status)));
                }
                if binary.policy.is_some_and(|p| p.attributes_after_error()) {
                    recoverable = true;
                }
                classes.recover_missing = true;
            }
        }
        // javac's error types for members declared with an invalid or inaccessible type.
        if hidden_classes || classes.hides_imports() || source_checks.iter().any(|c| c.erroneous_declarations) {
            classes.recover_missing = true;
        }
        if diagnostics.is_empty() && errors.is_empty() && !import_errors.is_empty() {
            recoverable = true;
        }
        diagnostics.append(&mut import_errors);
        // With deferred bodies, validate declaration annotations while the children compile.
        let late_annotations = defer && !annotations_checked;
        if !annotations_checked {
            if !module_constants {
                compile::resolve_constants(&units, &classes)?;
            }
            let before = diagnostics.len();
            for body in [late_annotations, true] {
                let start = diagnostics.len();
                let local_anchors = annotation::attribute(
                    &source_checks,
                    &units,
                    &origins,
                    &classes,
                    draw_diagnostics,
                    body,
                    &mut annotated,
                    |file, offset, constant| warnings[file].annotation_constant(offset, constant),
                    |file, offset, msg| diagnostics.push(located!(file, offset, msg)),
                )?;
                if body && body_issues.is_empty() && diagnostics.len() > start {
                    anchor_body_annotations(&mut diagnostics[start..], local_anchors);
                    body_issues = start..diagnostics.len();
                    body_anchored = true;
                }
            }
            if !late_annotations {
                annotation_validation = annotation::check(
                    &source_checks,
                    &units,
                    &origins,
                    &classes,
                    draw_diagnostics,
                    &mut annotated,
                    |file, offset, msg| diagnostics.push(located!(file, offset, msg)),
                )?;
            }
            classes.annotation_errors |= diagnostics.len() != before;
            // Signature validation errors (javac's `Check`) allow attribution to continue.
            if before == 0 && diagnostics.len() > before {
                recoverable = binary.stop.attributes_after_error();
            }
            recoverable &= !annotation_validation.stops;
            // javac's Annotate runs before the declaration checks of Attr.
            if let Some(first) = diagnostics[..before]
                .iter()
                .position(|(file, pos, _)| attr_checks.contains(&(*file, *pos)))
            {
                let added = diagnostics.len() - before;
                diagnostics[first..].rotate_right(added);
            }
        }
        let before_target_warnings = lint.warning_count;
        let checked_targets = classes.report_unknown_targets(
            0,
            &source_checks,
            &units,
            &origins,
            draw_diagnostics,
            lint,
        )?;
        let target_warnings = lint.warning_count != before_target_warnings;
        let entered_issues = diagnostics.len();
        classes.entered_class_files = classes.noted_class_files();
        classes.entered_with_errors = entered_issues > body_issues.len();
        let mut report = |file, offset, msg| diagnostics.push(located!(file, offset, msg));
        let mut bound_errors = invalid_bounds(&classes);
        let mut bad_bounds = HashSet::default();
        for (file, checks) in source_checks.iter().enumerate() {
            for (offset, bound) in &checks.type_bounds {
                if let Some(bad) = classes.bad_supertype(bound)?
                    && !bad_classes.contains(&bad)
                    && bad_bounds.insert(bad.clone())
                {
                    let msg = classes.bad_class_message(&bad, draw_diagnostics);
                    let mut entry = located!(file, *offset, msg);
                    entry.2.bad_class = Some(bad.into());
                    bound_errors.push(entry);
                }
            }
            for (span, bounds, package) in &checks.intersections {
                if let Some(msg) = compile::bound_conflict(
                    span.start,
                    &classes,
                    bounds,
                    package,
                    draw_diagnostics,
                )? {
                    bound_errors.push(located!(file, span.start, msg));
                }
                warnings[file]
                    .events
                    .append(&mut classes.warnings.borrow_mut());
                compile::check_interface_bounds(&classes, bounds, draw_diagnostics, |msg| {
                    let (_, _, message) = located!(file, span.start, msg);
                    bound_errors.push((file, span.end, message));
                })?;
            }
        }
        if !binary.discovering() {
            annotation::check_containers(
                &units,
                &classes,
                draw_diagnostics,
                |unit, offset, msg| report(origins[unit], offset, msg),
            )?;
            let mut clashes = vec![];
            annotation::check_element_clashes(
                &units,
                &classes,
                draw_diagnostics,
                |unit, offset, msg| clashes.push(located!(origins[unit], offset, msg)),
            )?;
            let mut cycles = vec![];
            annotation::check_cycles(&units, &classes, |unit, offset, name| {
                let message = if draw_diagnostics {
                    format!("compiler.err.cyclic.annotation.element: {name}")
                } else {
                    format!("cyclic annotation element type {name}")
                };
                cycles.push(located!(origins[unit], offset, message));
            })?;
            // javac's Attr checks an element's clashes with its other declaration checks.
            for clash in clashes {
                let at = diagnostics
                    .iter()
                    .position(|(file, pos, _)| {
                        attr_checks.contains(&(*file, *pos)) && (*file, *pos) > (clash.0, clash.1)
                    })
                    .unwrap_or(diagnostics.len());
                diagnostics.insert(at, clash);
            }
            diagnostics.append(&mut cycles);
        }
        if binary.discovering() {
            return Ok(ControlFlow::Break(Outcome::Restart(Reason::Sources)));
        }
        if !diagnostics.is_empty() && (!recoverable || diagnostics.len() != entered_issues) {
            // Without attribution, still report the supertypes of local and anonymous classes.
            for (file, offset, msg) in local_supers {
                if !reported_positions.contains(&(file, offset)) {
                    diagnostics.push(located!(file, offset, msg));
                }
            }
            lint.import_warnings(
                &mut warnings,
                &classes,
                draw_diagnostics,
                &diagnostics,
                &deferred_imports,
                &located,
            );
            let report = lint.report(
                &mut warnings,
                inputs,
                texts,
                &classes,
                draw_diagnostics,
                false,
                None,
                None,
                module_report.and_then(|r| r.deferred.as_ref()),
            );
            return Ok(ControlFlow::Break(Outcome::Done(print_diagnostics(
                &diagnostics,
                &errors,
                &report.warnings,
                lint,
            ))));
        }
        if !missing_types {
            for (file, checks) in source_checks.iter().enumerate() {
                compile::check_header_types(
                    &checks.header_types,
                    &classes,
                    draw_diagnostics,
                    |group, offset, msg| {
                        header_errors.push((group, located!(file, offset, msg)));
                    },
                );
            }
        }
        // Attribute local and anonymous classes together with their host class.
        let mut pending = Vec::new();
        let mut kept = Vec::new();
        let mut deferred: Vec<_> = diagnostics.drain(body_issues.clone()).collect();
        let mut insert_at = body_issues.start;
        if !void_parameters.is_empty() || !validator_errors.is_empty() {
            let mut index = 0;
            deferred.extend(diagnostics.extract_if(.., |(file, offset, _)| {
                let parameter = void_parameters.contains_key(&(*file, *offset))
                    || validator_errors.contains(&(*file, *offset));
                if parameter && index < body_issues.start {
                    insert_at -= 1;
                }
                index += 1;
                parameter
            }));
            deferred.sort_by_key(|(file, offset, _)| (*file, *offset));
        }
        if body_anchored {
            deferred.sort_by_key(|(file, offset, _)| (*file, *offset));
        }
        if !annotation_validation.body_anchors.is_empty() {
            deferred.extend(diagnostics.extract_if(insert_at.., |(file, pos, _)| {
                if let Some(anchor) = annotation_validation.body_anchors.get(&(*file, *pos)) {
                    *pos = *anchor;
                    true
                } else {
                    false
                }
            }));
            deferred.sort_by_key(|(file, pos, _)| (*file, *pos));
        }
        for entry in deferred {
            let (file, offset, _) = entry;
            let owner = units
                .iter()
                .enumerate()
                .filter(|(i, class)| {
                    origins[*i] == file
                        && class.anonymous.is_none()
                        && !classes.local_hosts.contains_key(class.name.as_str())
                })
                .filter_map(|(i, class)| {
                    let sites = class.hierarchy_sites.as_ref()?;
                    (sites.start <= offset && offset <= sites.end)
                        .then(|| (sites.end - sites.start, i))
                })
                .min();
            if let Some((_, i)) = owner {
                let declaration = void_parameters
                    .get(&(file, offset))
                    .map(|&start| (start, false))
                    .or_else(|| {
                        let member_enter = member_enter.borrow();
                        member_enter
                            .get(&(file, offset))
                            .map(|&start| (start, true))
                    });
                pending.push((i, declaration, entry));
            } else {
                attr_checks.insert((file, offset));
                kept.push(entry);
            }
        }
        diagnostics.splice(insert_at..insert_at, kept);
        let mut body_preview = Vec::new();
        let mut plain_types = HashSet::default();
        for (file, source) in warnings.iter_mut().enumerate() {
            source.annotation_members(&source_checks[file].annotations, &classes);
            source.check_used_types(
                &classes,
                &source_checks[file].annotations,
                Some(&mut plain_types),
            );
            for error in locate.preview_errors(&classes, file, &mut reported_positions) {
                let offset = error.1;
                if source.deferred_type_uses.iter().any(|d| d.contains(offset))
                    || !source
                        .top_levels
                        .iter()
                        .any(|(_, span)| span.contains(&offset))
                {
                    diagnostics.push(error);
                } else {
                    body_preview.push(error);
                }
            }
            source.events.append(&mut classes.warnings.borrow_mut());
            source.resolve_suppressions(&units, &origins, file, &classes);
        }
        let imports = lint.warning_count;
        lint.import_warnings(
            &mut warnings,
            &classes,
            draw_diagnostics,
            &diagnostics,
            &deferred_imports,
            &located,
        );
        // javac checks -Werror between Enter and Attr. Flow does not run after the error.
        if lint.werror
            && lint.warning_count > imports
            && diagnostics.is_empty()
            && errors.is_empty()
            && module_report.is_none_or(|r| r.error_count() == 0)
        {
            diagnostics.push((
                0,
                0,
                diagnostics::keys::Message::from(
                    lint.unpositioned(&lint::warnings_error(draw_diagnostics), draw_diagnostics),
                )
                .with_raw(&lint::warnings_error(true)),
            ));
        }
        if (!diagnostics.is_empty() || !errors.is_empty()) && let Some(m) = &mut module {
            m.report.cancel_werror();
        }
        let before_attr = diagnostics.len();
        let has_bound_errors = !bound_errors.is_empty();
        diagnostics.append(&mut bound_errors);
        let body_start = diagnostics.len();
        diagnostics.append(&mut body_preview);
        let inner_statics: Vec<_> = source_checks
            .iter_mut()
            .enumerate()
            .filter(|(_, c)| !c.inner_statics.is_empty())
            .map(|(file, c)| (file, std::mem::take(&mut c.inner_statics)))
            .collect();
        compile::check_inner_statics(
            inner_statics,
            &classes,
            draw_diagnostics,
            |file, pos, msg, host| {
                let error = located!(file, pos, msg);
                if let Some(host) = host {
                    member_errors.entry(host).or_default().push(error);
                } else {
                    diagnostics.push(error);
                }
            },
        )?;
        compile::resolve_enum_modifiers(&units, &classes)?;
        Ok(ControlFlow::Continue(Self {
            classes,
            module,
            emit_descriptor,
            state: EnterState {
                warnings,
                source_checks,
                errors,
                diagnostics,
                reported_positions,
                attr_checks,
                member_errors,
                header_errors,
                pending,
                annotated,
                bad_classes,
                late_annotations,
                checked_targets,
                target_warnings,
                entered_issues,
                plain_types,
                before_attr,
                has_bound_errors,
                body_start,
                grouped_names,
                deferred_bodies,
                file_units,
                after_parse_werror,
            },
        }))
    }
}

fn anchor_body_annotations(
    entries: &mut [(usize, usize, impl Sized)],
    anchors: Vec<(usize, usize, usize)>,
) {
    for (file, offset, anchor) in anchors {
        if let Some(entry) = entries.iter_mut().find(|e| e.0 == file && e.1 == offset) {
            entry.1 = anchor;
        }
    }
}
