//! The body loop: attribution, flow analysis and code generation for each class, in forked
//! children or serially.

use super::enter::EnterState;
use super::write::{ChildOutputs, EarlyOutputs, Outputs, Streaming};
use super::{Declared, Locate, Session, splittable};
use crate::classpath::{self, Classes};
use crate::hash::{HashMap, HashSet};
use crate::lint::{self, Lint, Located};
use crate::phases::{self, Phase};
use crate::restart::{Outcome, Reason};
use crate::syntax::{self, Class, Result};
use crate::{annotation, compile, console, diagnostics, parallel, restart, types};
use std::ops::ControlFlow;
use std::rc::Rc;

/// What the body loop produced, with the state the report still needs.
pub struct Bodies<'c, 'd> {
    pub warnings: Vec<lint::SourceWarnings>,
    pub source_checks: Vec<syntax::SourceChecks>,
    pub errors: Vec<String>,
    pub diagnostics: Vec<Located>,
    pub attr_checks: HashSet<(usize, usize)>,
    pub header_errors: Vec<(usize, Located)>,
    pub checked_targets: usize,
    pub target_warnings: bool,
    pub entered_issues: usize,
    pub plain_types: HashSet<String>,
    pub before_attr: usize,
    pub has_bound_errors: bool,
    pub body_start: usize,
    pub grouped_names: Vec<(usize, Rc<syntax::unicode::SourceInfo>)>,
    pub deferred_bodies: Vec<Vec<syntax::DeferredBody>>,
    pub after_parse_werror: Vec<String>,
    pub schedule: Option<phases::Schedule<'c>>,
    pub scheduled_flow: Vec<Located>,
    /// The flow errors of a round without a schedule, at their own positions.
    pub first_flow: Vec<Located>,
    pub resolution_notes: Vec<(usize, Located)>,
    pub flow_ends: HashSet<(usize, usize)>,
    pub escape_hosts: HashSet<&'c str>,
    pub erasure_errors: Vec<(&'c String, Located)>,
    pub lower_errors: Vec<Located>,
    pub outputs: Outputs<'c, 'd>,
}

impl<'c, 'd: 'c> Bodies<'c, 'd> {
    /// Compiles every class in attribution order. Breaks with a restart when deferred bodies or a
    /// stream cannot continue.
    pub fn compile(
        session: &Session<'d>,
        units: &'c [Class],
        origins: &[usize],
        classes: &'c Classes<'_>,
        state: EnterState,
        reparse: &Reparse<'_>,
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
            ..
        } = *session;
        let track_keys = locate.track_keys;
        let located = |file: usize, offset: usize, msg: String| locate.explained(classes, file, offset, msg);
        let EnterState {
            mut warnings,
            mut source_checks,
            mut errors,
            mut diagnostics,
            mut reported_positions,
            attr_checks,
            mut member_errors,
            header_errors,
            mut pending,
            mut annotated,
            mut bad_classes,
            late_annotations,
            checked_targets,
            target_warnings,
            entered_issues,
            plain_types,
            before_attr,
            has_bound_errors,
            body_start,
            grouped_names,
            mut deferred_bodies,
            file_units,
            after_parse_werror,
        } = state;
        if let Some(module) = session.module
            && lint.enabled(lint::Category::MissingConstructor, false)
        {
            lint::api::missing_constructors(units, origins, &module.unit.declaration, classes, &mut warnings);
        }
        let create_schedule = |policy, lint: &lint::Lint| {
            phases::Schedule::new(
                policy,
                binary.stop,
                &units,
                &origins,
                inputs,
                emit_count,
                lint,
                draw_diagnostics,
            )
        };
        // Only order the writes up front if this build cannot split, has
        // failed already or header names can collide, also between modules.
        let files = inputs.len().min(emit_count);
        let can_split = splittable(binary, duplicates, draw_diagnostics, track_keys, false);
        let schedule_output = session.ordered_output && !defer
            && (session.replay || session.header_names.is_some() || !can_split || !parallel::defers(files)
                || !diagnostics.is_empty() || !errors.is_empty()
                || !header_errors.is_empty() || !pending.is_empty()
                || session.header_dir.is_some() && super::native_headers::collides(units, classes));
        let schedule_messages = session.ordered_messages && !defer && !session.signatures_only;
        let mut schedule = binary
            .policy
            .or_else(|| {
                (binary.source_output.is_some()
                    || schedule_output
                    || schedule_messages
                    || binary.dump_lambda_deduplication
                    || lint.listener_messages.needs_schedule(lint.werror)
                    || classes.this_escape.is_some() && lint.werror
                        && (!session.ordered_output || binary.sibling_output))
                    .then(|| session.warning_policy.unwrap_or_default())
            })
            // A signature pass has no public outputs. It must continue
            // through report to encode the batch-private signatures.
            .filter(|_| !session.signatures_only)
            .map(|policy| create_schedule(policy, lint));
        let mut unpositioned_files = HashSet::default();
        let mut body_entry =
            |file, anchor, position, message: String, reported: &mut crate::hash::HashSet<_>| {
                if let Some(pos) = position {
                    return reported
                        .insert((file, pos))
                        .then(|| located(file, pos, message));
                }
                unpositioned_files.insert(file).then(|| {
                    let mut diagnostic =
                        diagnostics::keys::Message::from(if let Some(layout) = &locate.layout {
                            layout.format(None, &message)
                        } else if draw_diagnostics {
                            format!("- {message}")
                        } else {
                            format!("error: {message}")
                        });
                    if track_keys && draw_diagnostics {
                        diagnostic = diagnostic.with_raw(&message);
                    }
                    (file, anchor, diagnostic)
                })
            };
        // javac's default byTodo policy attributes classes in completion order.
        let order = schedule
            .as_ref()
            .map(phases::Schedule::attribute_order)
            .or_else(|| {
                (units.len() > 1)
                    .then(|| create_schedule(Default::default(), lint).attribute_order())
            });
        let mut flow_errors = vec![];
        let mut capture_errors = vec![];
        let mut scheduled_flow = vec![];
        let mut first_flow = vec![];
        let mut resolution_notes = Vec::new();
        let mut flow_ends = HashSet::default();
        let mut escape_hosts = HashSet::default();
        let mut erasure_errors = vec![];
        let mut lower_errors = vec![];
        let mut class_start = diagnostics.len();
        let mut sort_class_diagnostics = false;
        let mut nested_class_errors = false;
        let mut compiled = vec![];
        let mut reported = HashSet::default();
        let parallel = can_split && schedule.is_none()
            && pending.is_empty()
            && diagnostics.is_empty()
            && errors.is_empty()
            && member_errors.is_empty()
            && header_errors.is_empty()
            && classes.resolution_notes.is_none()
            && classes.simple_names().is_none()
            && classes.qualified_parents.is_none()
            && classes.bad_sources.is_empty()
            && parallel_safe(&units, &origins, emit_count);
        let recovery_errors = (classes.recover_missing && session.ordered_output
            && schedule.is_some() && !classes.entered_with_errors && !pending.is_empty())
            .then(|| pending.iter().map(|(i, _, _)| *i).collect::<HashSet<_>>());
        // Like javac's `Log.shouldReport`, keep one error per position to suppress cascading errors in
        // an expression.
        let mut flush = |diagnostics: &mut Vec<_>,
                         reported_positions: &mut crate::hash::HashSet<_>,
                         i: usize,
                         before: usize,
                         by_offset: bool| {
            let (due, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut pending).into_iter().partition(
                |(owner, declaration, (_, offset, _))| {
                    *owner == i
                        && declaration
                            .filter(|&(_, member_enter)| !(by_offset && member_enter))
                            .map_or(*offset < before, |(start, _)| start <= before)
                },
            );
            pending = rest;
            for (_, _, entry) in due {
                reported_positions.insert((entry.0, entry.1));
                diagnostics.push(entry);
            }
        };
        console::phase("checks");
        let mut sequence = hosts_first(&units, order.unwrap_or_else(|| (0..units.len()).collect()));
        // During serial module builds, one implicit source can pull in another
        // from a method body. Follow these requests before retrying every body.
        // Only use file indices when implicit sources are appended, and skip
        // the partial pass unless it saves at least half the files.
        let previous = session.source_requests.take();
        let mut requested = Vec::new();
        let track_sources = schedule_output && can_split && !parallel
            && (session.replay || !parallel::defers(files))
            && binary.policy.is_none() && session.header_dir.is_none() && emit_count == usize::MAX;
        let probing = track_sources && !previous.is_empty()
            && previous.iter().filter(|&&active| !active).count() * 2 >= files
            // An auxiliary class can shadow a type in a previously successful
            // body, changing which other source files it requests.
            && units.iter().zip(origins).all(|(class, &file)| {
                file < previous.len() || class.enclosing.is_some()
                    || inputs[file].file_stem().and_then(|s| s.to_str())
                        == class.name.rsplit('/').next()
            });
        if probing && crate::options::env().jobs_stats {
            eprintln!("ravac-jobs: checking implicit source dependencies");
        }
        let keeps_load_order = defer && lint.keeps_load_order();
        if keeps_load_order && classes.load_order_matters() {
            return Ok(ControlFlow::Break(Outcome::Restart(Reason::Deferred)));
        }
        let mut group_ends = group_ends(&units, &sequence, &classes);
        let jobs = parallel::jobs(files);
        // Build before fork so children share the tables.
        let mut prepared = (parallel && jobs > 1)
            .then(|| ChildOutputs::new(&units, &origins, &sequence, &classes, dest));
        let last_positions = |sequence: &[usize]| {
            let mut ends = vec![usize::MAX; if parallel { files } else { 0 }];
            for (position, &i) in sequence.iter().enumerate() {
                if let Some(end) = ends.get_mut(origins[i]) {
                    *end = position;
                }
            }
            ends
        };
        let mut split = parallel::Split::Serial;
        if prepared.is_some() {
            let sizes: Vec<_> = session.texts.iter().map(|text| text.text.len()).collect();
            let order = large_files_first(&sequence, origins, &sizes, jobs);
            let reordered: Vec<_> = order.iter().map(|&position| sequence[position]).collect();
            split = parallel::start(jobs, files, last_positions(&reordered));
            if split.is_child() {
                sequence = reordered;
                group_ends = order.iter().map(|&position| group_ends[position]).collect();
            }
        }
        let ends = last_positions(&sequence);
        if split.is_child()
            && let Some(calls) = &classes.this_escape
        {
            calls.borrow_mut().start_log();
        }
        let mut escape_file = None;
        macro_rules! carry_escape {
            () => {
                if split.is_child()
                    && let Some(calls) = &classes.this_escape
                    && let Some(file) = escape_file
                {
                    let records = calls.borrow_mut().take_log();
                    if !records.is_empty() {
                        split.carry_escape(file, records);
                    }
                }
            };
        }
        // Like the children, serial compilation encodes classes once their file is complete and clean.
        let mut early = (parallel && matches!(split, parallel::Split::Serial)).then(|| {
            let mut ending = vec![vec![]; sequence.len()];
            for (file, &end) in ends.iter().enumerate() {
                if let Some(ending) = ending.get_mut(end) {
                    ending.push(file);
                }
            }
            // With deferred bodies, restart the build if a step needs all classes together.
            let stream = defer
                .then(|| Streaming::start(&units, &origins, &sequence, &classes))
                .flatten();
            EarlyOutputs {
                ending,
                outputs: vec![vec![]; files],
                noisy: vec![false; files],
                last: None,
                stream,
            }
        });
        if defer && matches!(split, parallel::Split::Serial)
            && (early.is_none() || classes.this_escape.is_some())
        {
            if !diagnostics.is_empty() || !errors.is_empty() || !pending.is_empty()
                || !member_errors.is_empty() || !header_errors.is_empty()
            {
                return Ok(ControlFlow::Break(Outcome::Restart(Reason::OrderedOutput)));
            }
            return Ok(ControlFlow::Break(Outcome::Restart(Reason::Deferred)));
        }
        if late_annotations && (split.is_parent() || early.is_some()) {
            // Any diagnostic or state from validation belongs before the bodies. Restart the build.
            let reported = std::cell::Cell::new(false);
            let before = classes.noise();
            annotation::attribute(
                &source_checks,
                &units,
                &origins,
                &classes,
                draw_diagnostics,
                false,
                &mut annotated,
                |file, offset, constant| match constant {
                    annotation::ConstantUse::Deprecated(_) => {
                        warnings[file].annotation_constant(offset, constant);
                    }
                    annotation::ConstantUse::Preview(_) => reported.set(true),
                },
                |_, _, _| reported.set(true),
            )?;
            let validation = annotation::check(
                &source_checks,
                &units,
                &origins,
                &classes,
                draw_diagnostics,
                &mut annotated,
                |_, _, _| reported.set(true),
            )?;
            if reported.get()
                || validation.stops
                || !validation.body_anchors.is_empty()
                || annotated.iter().any(|offsets| !offsets.is_empty())
                || before != classes.noise()
            {
                split.abort();
                return Ok(ControlFlow::Break(Outcome::Restart(Reason::Deferred)));
            }
        }
        if matches!(split, parallel::Split::Serial) {
            // Without children sharing the pages, reuse the memory for bodies.
            source_checks = vec![];
        }
        console::phase("fork");
        let _exit = split.exit_guard();
        let mut child_outputs = prepared.take_if(|_| split.is_child());
        macro_rules! noise {
            ($file:expr) => {
                Noise {
                    diagnostics: diagnostics.len(),
                    errors: errors.len(),
                    flow_errors: flow_errors.len(),
                    capture_errors: capture_errors.len(),
                    scheduled_flow: scheduled_flow.len(),
                    resolution_notes: resolution_notes.len(),
                    erasure_errors: erasure_errors.len(),
                    lower_errors: lower_errors.len(),
                    flow_ends: flow_ends.len(),
                    escape_hosts: escape_hosts.len(),
                    bad_classes: bad_classes.len(),
                    reported: reported.len(),
                    reported_positions: reported_positions.len(),
                    member_errors: member_errors.len(),
                    schedule: schedule.is_some(),
                    printed: console::printed(),
                    regenerated: compile::regenerated(),
                    warning_count: lint.warning_count,
                    error_count: lint.error_count,
                    type_name_parens: grouped_names
                        .iter()
                        .flat_map(|(_, s)| s.name_parens.values())
                        .filter(|g| g.used_as_type.get())
                        .count(),
                    warnings: warnings[$file].noise(),
                    classes: classes.noise(),
                }
            };
        }
        let unchecked_notes = !lint.enabled(lint::Category::Unchecked, false);
        // Before Java 9, carried deprecation warnings for overrides in nested classes print in another
        // order than serial compilation.
        let carries_deprecation = binary.source_level >= 9;
        // Mark the file dirty if anything besides its lint warnings changed, or if its warnings cannot
        // be sent. The parent recompiles it, so the child discards the diagnostics.
        macro_rules! settle {
            ($file:expr, $before:expr) => {
                if let Some((events, before)) = $before {
                    let added = &warnings[$file].events[events..];
                    let sendable = !added.iter().any(|w| {
                        matches!(&w.kind, lint::WarningKind::Deprecated(d)
                            if d.missing.is_some() || d.overriding && !carries_deprecation)
                    });
                    let mut now = noise!($file);
                    before
                        .classes
                        .forgive_annotation_members(&mut now.classes, &classes);
                    let carried = (sendable && before == now)
                        .then(|| {
                            let raw_order = &warnings[$file].raw_order;
                            lint::events::encode(added, unchecked_notes, raw_order, &classes)
                        })
                        .flatten();
                    match carried {
                        Some(bytes) if !bytes.is_empty() => split.carry($file, bytes),
                        Some(_) => {}
                        None => {
                            split.dirty($file);
                            diagnostics.truncate(before.diagnostics);
                            errors.truncate(before.errors);
                            flow_errors.truncate(before.flow_errors);
                            capture_errors.truncate(before.capture_errors);
                            scheduled_flow.truncate(before.scheduled_flow);
                            resolution_notes.truncate(before.resolution_notes);
                            erasure_errors.truncate(before.erasure_errors);
                            lower_errors.truncate(before.lower_errors);
                            if !before.schedule {
                                schedule = None;
                            }
                            sort_class_diagnostics = false;
                            nested_class_errors = false;
                        }
                    }
                }
            };
        }
        let lookups = compile::SharedLookups::default();
        // By class, for the top-level class being compiled.
        let mut generate_failures = vec![];
        compile::enter_module(session.module.map_or("", |m| &m.unit.declaration.name));
        let regenerated = compile::regenerated();
        // The file has been encoded. Its bodies will no longer be read.
        macro_rules! release_bodies {
            ($file:expr) => {
                if defer {
                    let group = &units[file_units[$file].clone()];
                    for method in group.iter().flat_map(|class| &class.methods) {
                        // SAFETY: only class compilation borrows the statements and none is in
                        // progress.
                        unsafe { method.body.release() };
                    }
                    if let Some(info) = group.first().and_then(|c| c.source.as_ref()) {
                        // SAFETY: as above, the positions belong to the bodies just released.
                        unsafe { info.bodies.clear() };
                    }
                }
            };
        }
        // Clear lookup caches after this many completed files in forked children and serial builds.
        const TRIM_FILES: usize = 8;
        let mut emitted = 0;
        macro_rules! trim_caches {
            () => {
                emitted += 1;
                if emitted % TRIM_FILES == 0 {
                    classes.trim_caches();
                    lookups.borrow_mut().clear();
                }
            };
        }
        let settles = split.is_parent() && !session.ordered_output && !session.in_batch();
        if settles {
            *session.settled.borrow_mut() = vec![None; files];
        }
        // The files whose records from the first round are added.
        let mut reused = vec![false; if schedule.is_some() { files } else { 0 }];
        let mut bodies_filled = vec![false; if defer { files } else { 0 }];
        let mut slowest = crate::options::env()
            .jobs_stats
            .then(|| (std::time::Instant::now(), None::<usize>, vec![]));
        for (position, &i) in sequence.iter().enumerate() {
            carry_escape!();
            escape_file = origins.get(i).copied();
            if let Some((start, last, times)) = &mut slowest {
                if let Some(last) = last.replace(i) {
                    times.push((start.elapsed(), last));
                }
                *start = std::time::Instant::now();
            }
            if let Some(early) = &mut early {
                if let Some((file, before)) = early.last.take()
                    && before != noise!(file)
                {
                    early.noisy[file] = true;
                }
                if position > 0 {
                    for file in early.encode(position - 1, &mut compiled, &classes, dest) {
                        release_bodies!(file);
                        trim_caches!();
                    }
                }
                if let Some(&file) = origins.get(i).filter(|&&file| file < files) {
                    early.last = Some((file, noise!(file)));
                }
            }
            for file in split.advance(position) {
                if let Some(outputs) = &mut child_outputs {
                    outputs.emit(file, &mut split, &classes);
                    // The child has finished the file and releases the bodies it filled.
                    release_bodies!(file);
                    trim_caches!();
                }
            }
            let class = &units[i];
            let file = origins[i];
            if file >= emit_count || classes.generate_crashed.get()
                || probing && previous.get(file) == Some(&false)
            {
                continue;
            }
            if schedule.is_some()
                && let Some((bytes, escapes)) = session.settled.borrow().get(file).and_then(Option::as_ref)
            {
                // The replay can restart, so the records stay for its next round.
                let first = !std::mem::replace(&mut reused[file], true);
                if first {
                    let raw_order = &mut warnings[file].raw_order;
                    let events = lint::events::decode(bytes, raw_order).ok_or("invalid worker message")?;
                    warnings[file].events.extend(events);
                }
                if let Some(calls) = &classes.this_escape {
                    if first {
                        calls.borrow_mut().replay(escapes).ok_or("invalid worker message")?;
                    }
                    // The schedule decides which of them javac still prints.
                    if class.anonymous.is_none() && !classes.local_hosts.contains_key(class.name.as_str()) {
                        escape_hosts.insert(class.name.as_str());
                    }
                }
                continue;
            }
            if split.skips(file) {
                let carried = split.take_carried(file);
                if settles {
                    let settled = &mut session.settled.borrow_mut()[file];
                    let settled = settled.get_or_insert_default();
                    if let Some(bytes) = &carried {
                        settled.0.clone_from(bytes);
                    }
                }
                if let Some(bytes) = carried {
                    let raw_order = &mut warnings[file].raw_order;
                    let events = lint::events::decode(&bytes, raw_order)
                        .ok_or("invalid worker message")?;
                    warnings[file].events.extend(events);
                }
                if let Some(calls) = &classes.this_escape {
                    if let Some(bytes) = split.take_escape(file) {
                        if settles && let Some(settled) = &mut session.settled.borrow_mut()[file] {
                            settled.1.clone_from(&bytes);
                        }
                        calls
                            .borrow_mut()
                            .replay(&bytes)
                            .ok_or("invalid worker message")?;
                    }
                    // As for a compiled class without flow errors.
                    let attr_failed =
                        !diagnostics.is_empty() || !errors.is_empty() || !header_errors.is_empty();
                    if class.anonymous.is_none()
                        && !classes.local_hosts.contains_key(class.name.as_str())
                        && binary.stop.allows(binary.stop.warning_phase, attr_failed)
                    {
                        escape_hosts.insert(class.name.as_str());
                    }
                }
                continue;
            }
            let mut body_events = vec![];
            if defer && !bodies_filled[file] && !deferred_bodies[file].is_empty() {
                bodies_filled[file] = true;
                // A forked child inherits the bodies. Moving or freeing them writes to shared pages.
                // Serial builds free them.
                let taken = early
                    .is_some()
                    .then(|| std::mem::take(&mut deferred_bodies[file]));
                let bodies = taken.as_ref().unwrap_or(&deferred_bodies[file]);
                let group = &units[file_units[file].clone()];
                let before = split.is_child().then(|| classes.noise());
                let mut filled =
                    reparse.fill_bodies(file, &classes, group, bodies, &warnings[file])?;
                // Loading a class can leave state for the parent too.
                if let Some(before) = before {
                    let mut now = classes.noise();
                    before.forgive_annotation_members(&mut now, &classes);
                    filled = filled.filter(|_| before == now);
                }
                match filled {
                    Some((events, raw_order)) => {
                        body_events = events;
                        if !raw_order.is_empty() {
                            warnings[file].raw_order.extend(raw_order);
                        }
                    }
                    None if split.is_child() => {
                        split.dirty(file);
                        continue;
                    }
                    None => {
                        split.abort();
                        return Ok(ControlFlow::Break(reparse.restart()));
                    }
                }
            }
            let before = split
                .is_child()
                .then(|| (warnings[file].events.len(), noise!(file)));
            if !body_events.is_empty() {
                warnings[file].events.append(&mut body_events);
            }
            if lint.enabled(lint::Category::Overloads, false) {
                let raw = draw_diagnostics && !console::rich();
                compile::overloads::check(class, &classes, &mut warnings[file], raw);
            }
            if lint.enabled(lint::Category::Serial, false) {
                lint::serial::check(class, &classes, &mut warnings[file])?;
            }
            let path = &inputs[file];
            // An anonymous class whose creation failed has not compiled its members.
            let host = classes.local_hosts.get(class.name.as_str());
            let failed = host
                .filter(|_| !(diagnostics.is_empty() && errors.is_empty()))
                .and_then(|host| classes.source_class(host)?.anonymous.as_ref())
                .filter(|host| !host.compiled.get());
            if let Some(host) = failed
                && let Some(bindings) = host.failed_bindings.take()
            {
                let _ = host.bindings.set(bindings);
            }
            if class.anonymous.is_some() || host.is_some() && failed.is_none() {
                settle!(file, before);
                continue;
            }
            let before_class = diagnostics.len();
            let mut mismatches = Vec::new();
            // A missing type in a later body enables recovery across the session,
            // but the schedule still writes earlier classes (including nested ones).
            if let Some(errors) = &recovery_errors {
                classes.preserve_output.set(diagnostics.is_empty() && !errors.contains(&i));
            }
            let prior = track_sources.then(|| binary.pending_source_count());
            let output = compile::compile_shared(
                class,
                &classes,
                draw_diagnostics.then_some(&mut mismatches),
                &lookups,
            );
            compile::unreachable_initializers(class, &classes, &mut mismatches);
            mismatches.retain(|error| match &error.kind {
                diagnostics::BodyError::HiddenImport => false,
                diagnostics::BodyError::BadClass(name) => !classes.hidden_import(name),
                _ => true,
            });
            if let Some(notes) = &classes.resolution_notes {
                for (root, order, offset, message) in notes.take() {
                    if lint.quiet {
                        lint.expected.report(Some(compile::resolution::KEY));
                        continue;
                    }
                    let mut entry = if draw_diagnostics {
                        located(file, offset, message).2
                    } else {
                        lint.layout
                            .clone()
                            .unwrap_or(diagnostics::layout::Layout::parse("OLD")?)
                            .format(Some((path, &texts[file], offset)), &message)
                            .into()
                    };
                    entry.key = Some(compile::resolution::KEY.into());
                    resolution_notes.push((root, (file, order, entry)));
                }
            }
            for (offset, end, name, types) in classes.lambda_notes.take() {
                let params = diagnostics::TypePrinter::new(&classes)
                    .qualified(draw_diagnostics)
                    .print_types(&types);
                let symbol = format!("{name}({params})");
                const KEY: &str = "compiler.note.verbose.l2m.deduplicate";
                let mut entry = if draw_diagnostics {
                    located(file, offset, format!("{KEY}: {symbol}")).2
                } else {
                    lint.layout
                        .clone()
                        .unwrap_or(diagnostics::layout::Layout::parse("OLD")?)
                        .format(
                            Some((path, &texts[file], offset)),
                            &format!("Note: {}", crate::messages::msg!(KEY, symbol)),
                        )
                        .into()
                };
                entry.key = Some(KEY.into());
                if let Some(schedule) = &mut schedule {
                    schedule.lower_note(&class.name, offset, end, entry);
                }
            }
            // javac leaves an anonymous class alone when the target of its allocation fails.
            for (site, allocation, targets) in classes.anonymous_checks.take() {
                if mismatches.iter().any(|e| targets.contains(&e.offset)) {
                    mismatches.retain(|e| e.offset != site && (e.offset != allocation
                        || !matches!(e.kind, diagnostics::BodyError::AnonymousConstructor { .. })));
                }
            }
            let failure = classes.plain_failure.take();
            let mut attr = classes.plain_attr.take();
            if let Some(count) = prior
                && (!matches!(&output, Ok(Some(_))) || failure.is_some()
                    || !attr.is_empty() || count != binary.pending_source_count())
            {
                // Two files may request the same missing class. Only the first
                // grows the queue, but both need to try again with that class.
                requested.resize(files, false);
                requested[file] = true;
            }
            attr.sort_by_key(|(order, _, _)| *order);
            for (order, offset, message) in attr {
                if let Some(name) = &message.bad_class
                    && !bad_classes.insert(name.to_string())
                {
                    continue;
                }
                flush(&mut diagnostics, &mut reported_positions, i, order, false);
                if message.inferred || diagnostics::plain::names_fresh_variable(&message.text) {
                    let path = &session.inputs[file];
                    diagnostics::plain::keep_inferred(path, offset.unwrap_or(order), &message.text);
                }
                if let Some(mut entry) =
                    body_entry(file, order, offset, message.text, &mut reported_positions)
                {
                    entry.2.key = message.key;
                    entry.2.source_feature = message.source_feature;
                    entry.2.bad_class = message.bad_class;
                    diagnostics.push(entry);
                }
            }
            match output {
                Ok(None) => (),
                Ok(Some(output)) => match &mut child_outputs {
                    Some(outputs) => outputs.compiled(file, class, output),
                    None => {
                        if let Some(early) = &mut early {
                            early.outputs[file].push(compiled.len());
                        }
                        compiled.push((class, output));
                    }
                },
                Err(ref err)
                    if failure
                        .as_ref()
                        .is_some_and(|(_, msg)| err.ends_with(&msg.text)) =>
                {
                    let (offset, message) = failure.unwrap();
                    if diagnostics::plain::names_fresh_variable(&message.text) {
                        let path = &session.inputs[file];
                        diagnostics::plain::keep_inferred(path, offset, &message.text);
                    }
                    let mut entry = located(file, offset, message.text);
                    entry.2.key = message.key;
                    if message.bad_class.as_deref().is_none_or(|name| {
                        bad_classes.insert(name.to_owned())
                            && reported_positions.insert((file, offset))
                    }) {
                        entry.2.bad_class = message.bad_class;
                        diagnostics.push(entry);
                    }
                }
                Err(err) if schedule.is_some() && !console::rich() => {
                    let offset = class.hierarchy_sites.as_ref().map_or(0, |s| s.declaration);
                    diagnostics.push((
                        file,
                        offset,
                        console::ravac_error(&format!("{}: {err}", path.display())).into(),
                    ));
                }
                Err(err) => errors.push(format!("{}: {err}", path.display())),
            }
            // Leave an empty list untouched because writing to `warnings` dirties inherited pages in
            // forked children.
            if !classes.warnings.borrow().is_empty() {
                warnings[file]
                    .events
                    .append(&mut classes.warnings.borrow_mut());
            }
            diagnostics.extend(locate.preview_errors(&classes, file, &mut reported_positions));
            for error in classes.lower_errors.take() {
                schedule.get_or_insert_with(|| create_schedule(Default::default(), lint));
                let raw = error.raw_message(&classes);
                let mut entry = if draw_diagnostics {
                    located(file, error.offset, raw.clone())
                } else {
                    located(file, error.offset, error.kind.plain_message(&classes))
                };
                if track_keys {
                    entry.2 = entry.2.with_raw(&raw);
                }
                lower_errors.push(entry);
            }
            let erasure = classes.erasure_errors.take();
            if !erasure.is_empty() {
                let host = &classes.nest_host(class)?.name;
                erasure_errors.extend(
                    erasure
                        .into_iter()
                        .map(|(pos, msg)| {
                            (host, located(file, pos, msg))
                        }),
                );
            }
            for (offset, message) in classes.plain_flow.take() {
                let mut entry = located(file, offset, message.text);
                entry.2.bad_class = message.bad_class;
                if reported.insert((file, entry.2.clone())) {
                    entry.2.attribution_order = message.attribution_order;
                    flow_errors.push(entry);
                }
            }
            nested_class_errors |= class.enclosing.is_some() && !mismatches.is_empty();
            let mut header_offsets = Vec::new();
            mismatches.sort_by_key(diagnostics::BodyDiagnostic::requires_flow_analysis);
            for error in mismatches {
                if let diagnostics::BodyError::BadClass(name) = &error.kind
                    && !bad_classes.insert(name.clone())
                {
                    continue;
                }
                if nested_class_errors
                    && class.enclosing.is_none()
                    && matches!(error.kind, diagnostics::BodyError::MethodDeclaration(_))
                    && (class
                        .hierarchy_sites
                        .as_ref()
                        .is_some_and(|s| s.declaration == error.offset)
                        || class.methods.iter().any(|m| {
                            m.source_span
                                .as_deref()
                                .is_some_and(|s| s.name == error.offset)
                        }))
                {
                    header_offsets.push(error.offset);
                }
                if let diagnostics::BodyError::BadSource(name) = &error.kind
                    && !classes.bad_sources[name].report()
                {
                    continue;
                }
                sort_class_diagnostics |=
                    matches!(error.kind, diagnostics::BodyError::InitializerReference(_));
                let rich = console::rich();
                let raw = if rich
                    && matches!(
                        error.kind,
                        diagnostics::BodyError::BadClass(_) | diagnostics::BodyError::FlowBadClass(_)
                    )
                {
                    error.kind.plain_message(&classes)
                } else if rich {
                    error.raw_message(&classes) + &error.mismatch_clauses(&classes, class)
                } else {
                    error.raw_message(&classes)
                };
                let rewrite_key = track_keys
                    && matches!(
                        error.kind,
                        diagnostics::BodyError::RewrittenInvocation(_)
                            | diagnostics::BodyError::AnonymousConstructor { .. }
                    );
                let attribution = !matches!(error.kind, diagnostics::BodyError::InvalidCapture(..))
                    && !error.requires_flow_analysis();
                if attribution {
                    let before = match error.kind {
                        diagnostics::BodyError::RecordPattern { end, .. }
                        | diagnostics::BodyError::IncompatibleLambdaParameters(end) => end,
                        diagnostics::BodyError::FunctionalTarget(_)
                        | diagnostics::BodyError::MethodDeclaration(_) => classes
                            .attribution_after
                            .borrow()
                            .get(&error.offset)
                            .copied()
                            .unwrap_or(error.offset),
                        _ => error.offset,
                    };
                    // MemberEnter checks duplicates of local class members with their signatures.
                    let by_offset =
                        matches!(error.kind, diagnostics::BodyError::MethodDeclaration(_));
                    flush(
                        &mut diagnostics,
                        &mut reported_positions,
                        i,
                        before,
                        by_offset,
                    );
                }
                if let Some((_, _, mut message)) = body_entry(
                    file,
                    error.offset,
                    error.kind.position(error.offset),
                    raw,
                    &mut reported_positions,
                ) {
                    message.source_feature = error.kind.source_feature();
                    if let diagnostics::BodyError::BadClass(name)
                    | diagnostics::BodyError::FlowBadClass(name) = &error.kind
                    {
                        message.bad_class = Some(name.as_str().into());
                    }
                    if rewrite_key {
                        message.key = Some("compiler.err.cant.apply.symbol".into());
                    }
                    let sort_offset = match error.kind {
                        diagnostics::BodyError::AnonymousConstructor { after_super, .. } => {
                            after_super
                        }
                        diagnostics::BodyError::InvocationAfterArguments(_, order)
                        | diagnostics::BodyError::TargetMismatch { order, .. }
                        | diagnostics::BodyError::ConstructorPlacement(_, order)
                        | diagnostics::BodyError::InvalidCapture(
                            diagnostics::CaptureKind::GuardAssignment(order),
                            _,
                        ) => order,
                        _ => error.offset,
                    };
                    if !attribution {
                        message.attribution_order = Some(error.kind.flow_order(error.offset));
                    }
                    let entry = (file, sort_offset, message);
                    if matches!(error.kind, diagnostics::BodyError::InvalidCapture(..)) {
                        capture_errors.push(entry);
                    } else if error.requires_flow_analysis() {
                        flow_errors.push(entry);
                    } else {
                        diagnostics.push(entry);
                    }
                }
            }
            flush(
                &mut diagnostics,
                &mut reported_positions,
                i,
                usize::MAX,
                false,
            );
            // javac attributes standalone arguments before the method receiver.
            // Both may contain missing types, so order them only after flushing
            // the parser diagnostics for this class.
            for call in classes.failed_receivers.take() {
                use compile::CallPhase::Standalone;
                let entries = &mut diagnostics[before_class..];
                let within = |f: usize, p| f == file && (call.start..call.end).contains(&p);
                if let Some(first) = entries.iter().position(|&(f, p, _)| within(f, p))
                    && let Some(last) = entries.iter().rposition(|&(f, p, _)| within(f, p))
                {
                    let group = &mut entries[first..=last];
                    if !group.iter().all(|&(f, p, _)| within(f, p)) {
                        continue;
                    }
                    group.sort_by_key(|&(_, p, _)| call.phase(p));
                    // Warning insertion sorts by position. Keep receiver and deferred errors
                    // behind earlier arguments without changing their displayed positions.
                    let mut previous = warnings[file].events.iter()
                        .filter(|w| within(file, w.offset) && matches!(call.phase(w.offset), Standalone(_)))
                        .map(|w| w.order().0.saturating_add(1).min(call.end))
                        .max()
                        .unwrap_or(0);
                    for (_, p, _) in group {
                        if !matches!(call.phase(*p), Standalone(_)) {
                            *p = (*p).max(previous);
                        }
                        previous = previous.max(*p);
                    }
                }
            }
            // javac attributes a local class at its declaration in the host's body.
            if class.local.is_some()
                && let Some(sites) = &class.hierarchy_sites
                && diagnostics.len() > before_class
            {
                let at = diagnostics[class_start.min(before_class)..before_class]
                    .iter()
                    .position(|(f, offset, _)| *f == file && *offset > sites.start)
                    .map_or(before_class, |p| class_start.min(before_class) + p);
                let moved = diagnostics.len() - before_class;
                diagnostics[at..].rotate_right(moved);
            }
            nested_class_errors |= class.enclosing.is_some() && diagnostics.len() > before_class;
            settle!(file, before);
            let failures = classes.generate_failures.take();
            if !failures.is_empty() && !split.is_child() {
                generate_failures.push(failures);
            }
            if (!draw_diagnostics || console::rich()) && !split.is_child() && lint.removal_enabled(classes.compiler_level) {
                let suppressed = |offset| warnings[file].is_suppressed(lint::Category::Removal, offset);
                let missing = warnings[file].events.iter().enumerate().find_map(|(i, w)| match &w.kind {
                    lint::WarningKind::Deprecated(lint::api::Deprecation { missing: Some(missing), .. })
                        if !suppressed(w.offset) && !bad_classes.contains(&missing.0) =>
                    {
                        Some((i, missing.0.clone(), w.offset, missing.1))
                    }
                    _ => None,
                });
                if let Some((index, name, offset, declaration)) = missing {
                    warnings[file].events.remove(index);
                    let offset = declaration.unwrap_or(offset);
                    if let Some(sites) = class.hierarchy_sites.as_ref().filter(|_| declaration.is_some()) {
                        // javac gives up on the class before its body.
                        let body = sites.start..sites.end;
                        warnings[file].events.retain(|w| !body.contains(&w.offset));
                        let mut index = 0;
                        diagnostics.retain(|(f, p, _)| {
                            index += 1;
                            index <= before_class || *f != file || !body.contains(p)
                        });
                    }
                    let raw = classes.bad_class_message(&name, true);
                    let mut entry = located(file, offset, classes.bad_class_message(&name, draw_diagnostics));
                    if track_keys {
                        entry.2 = entry.2.with_raw(&raw);
                    }
                    diagnostics.push(entry);
                    bad_classes.insert(name);
                }
            }
            if let Some(top) = group_ends[position] {
                // javac generates a top-level class only if nothing has failed.
                let failures = std::mem::take(&mut generate_failures).into_iter().next();
                if diagnostics.is_empty() && errors.is_empty() && header_errors.is_empty()
                    && flow_errors.is_empty() && capture_errors.is_empty() && scheduled_flow.is_empty()
                    && erasure_errors.is_empty() && lower_errors.is_empty()
                {
                    if let Some(failure) = failures.into_iter().flatten().next() {
                        if bad_classes.insert(failure.class.clone()) {
                            classes.recover_supertype(&failure.class, false);
                            let raw = classes.bad_class_message(&failure.class, true);
                            let text = match draw_diagnostics {
                                true => raw.clone(),
                                false => classes.bad_class_message(&failure.class, false),
                            };
                            let mut entry = located(file, failure.offset, text);
                            if track_keys {
                                entry.2 = entry.2.with_raw(&raw);
                            }
                            if let Some(site) = &units[top].hierarchy_sites {
                                entry.1 = site.end;
                            }
                            diagnostics.push(entry);
                            classes.generate_crashed.set(failure.depth != 1);
                        }
                    }
                }
                let class = &units[top];
                if let Some(mut entries) = member_errors.remove(&class.name) {
                    diagnostics.append(&mut entries);
                    sort_class_diagnostics = true;
                }
                if sort_class_diagnostics {
                    sort_class_diagnostics = false;
                    diagnostics[class_start..].sort_by_key(|(_, offset, _)| *offset);
                } else if nested_class_errors
                    && diagnostics.len() > class_start + 1
                    && !class.nested.is_empty()
                {
                    let mut members: Vec<_> = class
                        .nested
                        .iter()
                        .filter_map(|name| classes.find(name).ok().flatten())
                        .filter(|nested| nested.member_name.is_some())
                        .filter_map(|nested| nested.hierarchy_sites.as_ref().map(|s| s.declaration))
                        .collect();
                    if !members.is_empty() {
                        members.extend(class.fields.iter().filter_map(|f| f.offset));
                        members.extend(
                            class
                                .methods
                                .iter()
                                .filter_map(|m| m.source_span.as_deref().map(|s| s.start)),
                        );
                        members.sort_unstable();
                        diagnostics[class_start..].sort_by_key(|(_, offset, _)| {
                            if header_offsets.contains(offset) {
                                0
                            } else {
                                1 + members.partition_point(|start| start <= offset)
                            }
                        });
                    }
                }
                let attr_failed =
                    !diagnostics.is_empty() || !errors.is_empty() || !header_errors.is_empty();
                let flow_allowed = binary.stop.allows(Phase::Flow, attr_failed);
                if flow_allowed || schedule.is_some() {
                    flow_errors.retain(|(.., message): &(_, _, diagnostics::keys::Message)| {
                        let bad = message.bad_class.as_deref();
                        bad.is_none_or(|name| bad_classes.insert(name.to_owned()))
                    });
                }
                if classes.this_escape.is_some()
                    && (schedule.is_some() || {
                        let flow_failed = !flow_errors.is_empty() || !capture_errors.is_empty();
                        binary.stop.allows(
                            binary.stop.warning_phase,
                            attr_failed || binary.stop.warning_phase == Phase::Warn && flow_failed,
                        )
                    })
                {
                    escape_hosts.insert(class.name.as_str());
                }
                if schedule.is_some() {
                    scheduled_flow.append(&mut flow_errors);
                    capture_errors.sort_by_key(|(f, pos, _)| (*f, *pos));
                    scheduled_flow.append(&mut capture_errors);
                } else if flow_allowed {
                    if !split.is_child() {
                        first_flow.extend(flow_errors.iter().cloned());
                    }
                    capture_errors.sort_by_key(|(f, pos, _)| (*f, *pos));
                    // Flow follows attribution of the entire top-level class, including lint warnings.
                    if let Some(site) = &class.hierarchy_sites {
                        if !flow_errors.is_empty() || !capture_errors.is_empty() {
                            flow_ends.insert((file, site.end));
                        }
                        let mut last = (0, 0);
                        for (_, order, message) in flow_errors.iter_mut().chain(&mut capture_errors) {
                            *order = site.end;
                            // Flow's own order, among the warnings of the same analyzer.
                            if let Some(at) = &mut message.attribution_order {
                                if at.0 == last.0 {
                                    at.1 = at.1.max(last.1);
                                }
                                last = *at;
                            }
                        }
                    }
                    diagnostics.append(&mut flow_errors);
                    diagnostics.append(&mut capture_errors);
                } else {
                    flow_errors.clear();
                    capture_errors.clear();
                }
                nested_class_errors = false;
                class_start = diagnostics.len();
            }
        }
        carry_escape!();
        if let Some(outputs) = child_outputs {
            outputs.finish(&mut split, &classes);
            split.finish_child();
        }
        let mut stream = None;
        if let Some((start, last, mut times)) = slowest {
            times.extend(last.map(|last| (start.elapsed(), last)));
            times.sort_unstable_by(|a, b| b.0.cmp(&a.0));
            for (time, i) in times.iter().take(5).filter(|t| t.0.as_millis() >= 20) {
                eprintln!("ravac-jobs: slow class {} {:.1} ms", units[*i].name, time.as_secs_f64() * 1e3);
            }
        }
        if let Some(mut early) = early
            && let Some(position) = sequence.len().checked_sub(1)
        {
            if let Some((file, before)) = early.last.take()
                && before != noise!(file)
            {
                early.noisy[file] = true;
            }
            for file in early.encode(position, &mut compiled, &classes, dest) {
                release_bodies!(file);
            }
            stream = early.stream;
        }
        // A phase schedule emits classes even on failure and needs them together.
        if schedule.is_some() && stream.as_ref().is_some_and(|stream| stream.sent) {
            return Ok(ControlFlow::Break(Outcome::Restart(Reason::Deferred)));
        }
        // Compile files the child could not write. A Lower error triggers a phase schedule that emits
        // classes preceding the error, so recompile clean files too.
        if split.is_parent() {
            let mut redo = vec![false; files];
            for file in split.lost() {
                redo[file] = true;
            }
            if schedule.is_some() {
                for (file, redo) in redo.iter_mut().enumerate() {
                    *redo |= split.done(file);
                }
                split.abort();
            }
            for &i in &sequence {
                let class = &units[i];
                if origins[i] >= emit_count
                    || !redo[origins[i]]
                    || class.anonymous.is_some()
                    || classes.local_hosts.contains_key(class.name.as_str())
                {
                    continue;
                }
                let file = origins[i];
                if defer && !bodies_filled[file] && !deferred_bodies[file].is_empty() {
                    bodies_filled[file] = true;
                    let bodies = std::mem::take(&mut deferred_bodies[file]);
                    let group = &units[file_units[file].clone()];
                    let filled =
                        reparse.fill_bodies(file, &classes, group, &bodies, &warnings[file])?;
                    if filled.is_none() {
                        split.abort();
                        return Ok(ControlFlow::Break(reparse.restart()));
                    }
                }
                if let Ok(Some(output)) = compile::compile(class, &classes, None) {
                    compiled.push((class, output));
                }
                classes.plain_failure.take();
                classes.plain_attr.take();
                classes.preview_errors.take();
                classes.lower_errors.take();
                classes.erasure_errors.take();
                classes.plain_flow.take();
                classes.warnings.take();
            }
            if redo.contains(&true) {
                // Preserve serial write order to report the same first write error.
                let position: crate::hash::HashMap<_, _> = sequence
                    .iter()
                    .enumerate()
                    .map(|(position, &i)| (units[i].name.as_str(), position))
                    .collect();
                compiled.sort_by_key(|(class, _)| position[class.name.as_str()]);
            }
        }
        console::phase("bodies");
        if keeps_load_order && classes.load_order_matters() {
            split.abort();
            return Ok(ControlFlow::Break(Outcome::Restart(Reason::Deferred)));
        }
        if track_sources && binary.discovering() {
            session.source_requests.set(requested);
        }
        if probing {
            // The partial pass never reports diagnostics or writes class files.
            let reason = if binary.discovering() { Reason::Sources } else { Reason::CompleteBodies };
            return Ok(ControlFlow::Break(Outcome::Restart(reason)));
        }
        if compile::regenerated() > regenerated {
            split.abort();
            return Ok(ControlFlow::Break(Outcome::Restart(Reason::Regenerate)));
        }
        // On an unsuccessful compilation replay in phase order to
        // preserve the classes and headers preceding the first error.
        if session.ordered_output && schedule.is_none()
            && (!diagnostics.is_empty() || !errors.is_empty() || !header_errors.is_empty()
                || !erasure_errors.is_empty() || !pending.is_empty()
                // The fast path publishes headers before classes. An
                // obstructed path requires interleaving them in source order.
                || (session.header_dir.is_some() || classes.this_escape.is_some() && lint.werror)
                    && super::native_headers::obstructed(session, units, origins, classes))
        {
            return Ok(ControlFlow::Break(Outcome::Restart(Reason::OrderedOutput)));
        }
        if defer {
            restart::settle();
        }
        diagnostics.extend(pending.into_iter().map(|(_, _, entry)| entry));
        Ok(ControlFlow::Continue(Self {
            warnings,
            source_checks,
            errors,
            diagnostics,
            attr_checks,
            header_errors,
            checked_targets,
            target_warnings,
            entered_issues,
            plain_types,
            before_attr,
            has_bound_errors,
            body_start,
            grouped_names,
            deferred_bodies,
            after_parse_werror,
            schedule,
            scheduled_flow,
            first_flow,
            resolution_notes,
            flow_ends,
            escape_hosts,
            erasure_errors,
            lower_errors,
            outputs: Outputs {
                compiled,
                stream,
                prepared,
                split,
            },
        }))
    }
}

/// Inputs needed to reparse a file after binding the class table.
pub struct Reparse<'a> {
    pub texts: &'a [syntax::unicode::Translated],
    pub names: &'a elsa::sync::FrozenVec<Box<str>>,
    pub declared: &'a Declared<'a>,
    pub import_roots: &'a syntax::ImportRoots,
    pub qualified_parents: &'a HashMap<String, Option<syntax::Type>>,
    pub release: u8,
    pub compiler_release: u8,
    pub rawtypes: bool,
    pub serial: bool,
    pub draw_diagnostics: bool,
    /// A body has an error, so the build fails.
    pub rejected: std::cell::Cell<bool>,
}

impl Reparse<'_> {
    /// How to compile again after `fill_bodies` returned `None`.
    fn restart(&self) -> Outcome {
        Outcome::Restart(if self.rejected.get() { Reason::OrderedOutput } else { Reason::Deferred })
    }

    /// Parses deferred bodies in the file and fills them in `group`. Returns warnings about types
    /// in the bodies, or `None` if the parent needed to see another result.
    fn fill_bodies(
        &self,
        file: usize,
        classes: &Classes<'_>,
        group: &[Class],
        bodies: &[syntax::DeferredBody],
        file_warnings: &lint::SourceWarnings,
    ) -> Result<Option<(Vec<lint::Warning>, lint::RawOrder)>> {
        let Some((parsed, mut checks, mut warnings)) = self.parse(file, classes, bodies) else {
            return Ok(None);
        };
        // Access checks for type names. Anything else is an error for the parent to report.
        syntax::missing::resolve_access(&mut checks.enter_issues, classes)?;
        self.rejected.set(!checks.enter_issues.is_empty());
        let Some(info) = group.first().and_then(|c| c.source.as_ref()) else {
            return Ok(None);
        };
        // Empty `if` warnings are ordered by position when reported, so they can join later.
        let (mut empty_ifs, others) = std::mem::take(&mut warnings.events)
            .into_iter()
            .partition(|w| matches!(w.kind, lint::WarningKind::EmptyIf));
        warnings.events = others;
        if !checks.only_body_sites() || !warnings.only_type_uses() {
            return Ok(None);
        }
        let mut methods: HashMap<_, _> = group
            .iter()
            .flat_map(|class| &class.methods)
            .filter(|method| method.body.is_deferred())
            .filter_map(|method| Some((method.source_span.as_deref()?.body, method)))
            .collect();
        if methods.len() != bodies.len() {
            return Ok(None);
        }
        for (body, statements) in bodies.iter().zip(parsed) {
            let Some(method) = methods.remove(&body.offset) else {
                return Ok(None);
            };
            method.body.fill(statements);
        }
        let _ = info.bodies.set(body_sites(checks));
        let raw_order = std::mem::take(&mut warnings.raw_order);
        let mut events = warnings.body_type_events(file_warnings, classes);
        events.append(&mut empty_ifs);
        events.append(&mut classes.warnings.borrow_mut());
        if !classes.preview_errors.borrow().is_empty() {
            return Ok(None);
        }
        Ok(Some((events, raw_order)))
    }

    /// Fills one body in the parent after a child compiled its file, for the this-escape analysis.
    /// Returns the positions in it.
    pub fn refill(
        &self,
        file: usize,
        classes: &Classes<'_>,
        method: &syntax::Method,
        bodies: &[syntax::DeferredBody],
    ) -> syntax::unicode::BodySites {
        let body = method
            .source_span
            .as_deref()
            .and_then(|span| bodies.iter().position(|b| b.offset == span.body))
            .and_then(|i| self.parse(file, classes, &bodies[i..=i]));
        let (mut statements, checks, _) = body.expect("a child parsed the body");
        method.body.fill(statements.remove(0));
        body_sites(checks)
    }

    fn parse(
        &self,
        file: usize,
        classes: &Classes<'_>,
        bodies: &[syntax::DeferredBody],
    ) -> Option<(Vec<Vec<syntax::Statement>>, syntax::SourceChecks, lint::SourceWarnings)> {
        let declared = self.declared;
        let lookup = syntax::Lookup {
            body: None,
            import_roots: self.import_roots,
            historical_signatures: classes.historical_signatures(),
            verify_builtins: classes.no_system,
            bad_class: &|n| classes.is_bad_class(n),
            bad_sources: &classes.bad_sources,
            print_type: &|t| diagnostics::TypePrinter::new(classes).print(t),
            arity: &|n| classes.class_arity(n),
            parameters: &|n| classes.class_parameters(n),
            has_package: &|p| classes.has_package(p, true),
            check_package: &|p| classes.check_package(p),
            check_import: &|p| classes.check_import(p),
            package_type: &|n, mode| declared.package_type(classes, n, mode),
            project: &|ty, owner, entering| types::as_super_in_header(classes, ty, owner, entering),
            flags: &|name| declared.type_flags(classes, name),
            superclass: &|n| Ok(classes.find(n)?.and_then(|c| c.parent.clone())),
            inner_depth: &|name| declared.inner_depth(classes, name),
            member: &|o, n| classes.member_type(o, n),
            import_member: None,
            static_import_types: &|o, n, package| classes.static_import_types(o, n, package),
        };
        let Ok(source) = syntax::Source::for_bodies(
            &self.texts[file],
            self.release,
            self.compiler_release,
            self.names,
            bodies,
        ) else {
            return None;
        };
        let mut checks = syntax::SourceChecks::default();
        let mut warnings = lint::SourceWarnings::new(
            self.rawtypes,
            self.serial,
            self.compiler_release,
            classes.lint_identity,
        );
        let parsed = source
            .parse_bodies(
                &lookup,
                self.qualified_parents,
                bodies,
                &mut checks,
                self.draw_diagnostics,
                &mut warnings,
            )
            .inspect_err(|&failed| self.rejected.set(failed));
        Some((parsed.ok()?, checks, warnings))
    }
}

fn body_sites(checks: syntax::SourceChecks) -> syntax::unicode::BodySites {
    syntax::unicode::BodySites {
        type_applications: checks.type_applications,
        call_arguments: checks.call_arguments,
        grouped_arguments: checks.grouped_arguments,
        grouped_reads: checks.grouped_reads,
    }
}

/// State a forked child must preserve for a file to count as clean, including anything reported
/// later. A dirty file truncates the buffers back to it.
#[derive(Debug, PartialEq, Eq)]
pub struct Noise {
    pub diagnostics: usize,
    pub errors: usize,
    pub flow_errors: usize,
    pub capture_errors: usize,
    pub scheduled_flow: usize,
    pub resolution_notes: usize,
    pub erasure_errors: usize,
    pub lower_errors: usize,
    pub flow_ends: usize,
    pub escape_hosts: usize,
    pub bad_classes: usize,
    pub reported: usize,
    pub reported_positions: usize,
    pub member_errors: usize,
    pub schedule: bool,
    pub printed: usize,
    pub regenerated: usize,
    pub warning_count: usize,
    pub error_count: usize,
    pub type_name_parens: usize,
    pub warnings: lint::WarningNoise,
    pub classes: classpath::ClassNoise,
}

/// Fork conditions independent of flags. Class file names differing only in case make output
/// order-dependent. User fields named like `this$N` require all classes in one process for
/// `synthetic_conflict`.
fn parallel_safe(units: &[Class], origins: &[usize], emit_count: usize) -> bool {
    let mut names = HashSet::default();
    units.iter().zip(origins).all(|(class, &file)| {
        names.insert(class.name.to_lowercase())
            && (file >= emit_count
                || class
                    .fields
                    .iter()
                    .all(|f| f.offset.is_none() || !f.name.starts_with("this$")))
    })
}

/// For each position in `sequence`, the top-level class whose attribution ends there. Local
/// static classes compile after their host but belong to its top-level class.
fn group_ends(units: &[Class], sequence: &[usize], classes: &Classes) -> Vec<Option<usize>> {
    let index: HashMap<_, _> = units
        .iter()
        .enumerate()
        .map(|(i, c)| (c.name.as_str(), i))
        .collect();
    let outermost = |mut i: usize| {
        while let Some(&j) = units[i].enclosing.as_deref().and_then(|e| index.get(e)) {
            i = j;
        }
        i
    };
    let standalone = |i: usize| {
        units[i].anonymous.is_none() && !classes.local_hosts.contains_key(units[i].name.as_str())
    };
    // A local class, or a member class inside one.
    let in_local = |mut i: usize| loop {
        if units[i].local.is_some() || units[i].anonymous.is_some() {
            return true;
        }
        match units[i].enclosing.as_deref().and_then(|e| index.get(e)) {
            Some(&j) => i = j,
            None => return false,
        }
    };
    let mut ends = vec![None; sequence.len()];
    for (p, &i) in sequence.iter().enumerate() {
        if units[i].enclosing.is_some() {
            continue;
        }
        let mut end = p;
        for (q, &j) in sequence.iter().enumerate().skip(p + 1) {
            if !standalone(j) {
                continue;
            }
            if !in_local(j) || outermost(j) != i {
                break;
            }
            end = q;
        }
        ends[end] = Some(i);
    }
    ends
}

/// The positions of `sequence` in the order the children compile. In plain order, a child could
/// start on a large file when the others are almost done. The classes of a file stay in order.
fn large_files_first(sequence: &[usize], origins: &[usize], sizes: &[usize], jobs: usize) -> Vec<usize> {
    let large = sizes.iter().sum::<usize>() / jobs / 16;
    let mut order: Vec<_> = (0..sequence.len()).collect();
    order.sort_by_key(|&position| {
        let size = sizes.get(origins[sequence[position]]).map_or(0, |&size| size);
        std::cmp::Reverse(if size > large { size } else { 0 })
    });
    order
}

/// Compile classes nested inside anonymous or local classes immediately after the class whose
/// method contains them, which can be a static local class. Only then is it known whether their
/// enclosing classes have an enclosing instance or failed to compile.
fn hosts_first(units: &[Class], order: Vec<usize>) -> Vec<usize> {
    let index: HashMap<_, _> = units
        .iter()
        .enumerate()
        .map(|(i, c)| (c.name.as_str(), i))
        .collect();
    let host = |mut i: usize| {
        let mut inside = false;
        loop {
            let class = &units[i];
            let local = class.anonymous.is_some() || class.local.is_some();
            let separate = class.anonymous.is_none() && class.flags & crate::syntax::STATIC != 0;
            if inside && (!local || separate) {
                return Some(i);
            }
            inside |= local;
            i = *index.get(class.enclosing.as_deref()?)?;
        }
    };
    let mut pending: HashMap<usize, Vec<usize>> = Default::default();
    let mut direct = vec![];
    for i in order {
        match host(i) {
            Some(h) if h != i => pending.entry(h).or_default().push(i),
            _ => direct.push(i),
        }
    }
    fn emit(i: usize, pending: &mut HashMap<usize, Vec<usize>>, out: &mut Vec<usize>) {
        out.push(i);
        for j in pending.remove(&i).unwrap_or_default() {
            emit(j, pending, out);
        }
    }
    let mut sequence = Vec::with_capacity(units.len());
    for i in direct {
        emit(i, &mut pending, &mut sequence);
    }
    let mut rest: Vec<_> = pending.into_values().flatten().collect();
    rest.sort_unstable();
    sequence.extend(rest);
    sequence
}
