//! The round's report: ordering and printing diagnostics, then handing clean class files to the
//! write step.

use super::bodies::{Bodies, Reparse};
use super::write::Outputs;
use super::{Locate, Session};
use crate::classpath::Classes;
use crate::hash::HashSet;
use crate::lint::{self, Lint};
use crate::phases::{self, Phase};
use crate::restart::{Outcome, Reason};
use crate::syntax::{self, Class, Result, Source};
use crate::{compile, console, diagnostics, module, output};
use std::ops::ControlFlow;
use std::process::ExitCode;

/// A clean round's class files, and tables kept until the process exits.
pub struct Finished<'c, 'd> {
    pub outputs: Outputs<'c, 'd>,
    pub deferred_bodies: Vec<Vec<syntax::DeferredBody>>,
    pub source_checks: Vec<syntax::SourceChecks>,
    pub warnings: Vec<lint::SourceWarnings>,
    pub plain_types: HashSet<String>,
}

impl<'c, 'd: 'c> Bodies<'c, 'd> {
    /// Orders and prints the round's diagnostics. Breaks with the outcome unless the class files
    /// are ready to write.
    pub fn report(
        self,
        session: &Session<'d>,
        units: &'c [Class],
        origins: &[usize],
        classes: &'c Classes<'_>,
        module: Option<&module::Checked<'_>>,
        emit_descriptor: bool,
        printable: &[Source<'_>],
        reparse: &Reparse<'_>,
        locate: &Locate<'_>,
        lint: &mut Lint,
    ) -> Result<ControlFlow<Outcome, Finished<'c, 'd>>> {
        let Session {
            inputs,
            texts,
            binary,
            dest,
            emit_count,
            draw_diagnostics,
            ..
        } = *session;
        let located = |file: usize, offset: usize, msg: String| locate.explained(classes, file, offset, msg);
        let module_report = module.map(|m| &m.report);
        let exports = session
            .module
            .map(|m| m.unit.declaration.exports.as_slice());
        let Self {
            mut warnings,
            source_checks,
            mut errors,
            mut diagnostics,
            attr_checks,
            mut header_errors,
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
            mut schedule,
            mut scheduled_flow,
            mut first_flow,
            resolution_notes,
            flow_ends,
            mut escape_hosts,
            mut erasure_errors,
            mut lower_errors,
            outputs:
                Outputs {
                    mut compiled,
                    stream,
                    prepared,
                    split,
                },
        } = self;
        // javac's exit code after a crash.
        let failure = ExitCode::from(if classes.generate_crashed.get() { 4 } else { 1 });
        lint::retain_first_source_features(&mut diagnostics, &warnings, &classes);
        if binary.discovering() {
            return Ok(ControlFlow::Break(Outcome::Restart(Reason::Sources)));
        }
        // With only flow errors, whose text is certain, a schedule orders them like a replay does.
        let class = |name: &str| {
            name.chars().all(char::is_alphanumeric)
                && (units.iter().any(|c| c.enclosing.is_none() && c.name.rsplit('/').next() == Some(name))
                    || ["java/lang", "java/io", "java/util", "java/util/concurrent", "java/net", "java/sql"]
                        .iter()
                        .any(|package| classes.find(&format!("{package}/{name}")).is_ok_and(|c| c.is_some())))
        };
        let merges = schedule.is_none()
            && session.warning_policy.is_none()
            && !first_flow.is_empty()
            && first_flow.len() == diagnostics.len()
            && errors.is_empty()
            && header_errors.is_empty()
            && erasure_errors.is_empty()
            && resolution_notes.is_empty()
            && !lint.werror
            && !draw_diagnostics
            && !session.signatures_only
            && !session.ordered_output
            && !session.in_batch()
            && module.is_none()
            // The code of a class can be compiled in another order than javac analyzes it.
            && (1..=3).all(|analyzer| {
                let keys = first_flow.iter().map(|(file, _, m)| (*file, m.attribution_key()));
                keys.filter(|(_, key)| key.0 == analyzer).is_sorted()
            })
            // javac reports one error at a position.
            && {
                let mut positions = HashSet::default();
                first_flow.iter().all(|(file, pos, _)| positions.insert((*file, *pos)))
            }
            && first_flow.iter().all(|(.., message)| diagnostics::plain::certain(&message.text, &class));
        session.flow_errors.set(diagnostics.iter().filter(|(file, pos, _)| flow_ends.contains(&(*file, *pos))).count());
        if merges {
            diagnostics.clear();
            scheduled_flow.append(&mut first_flow);
            schedule = Some(phases::Schedule::new(
                Default::default(), binary.stop, units, origins, inputs, emit_count, lint, draw_diagnostics,
            ));
            session.certain.set(true);
            escape_hosts.extend(units.iter().zip(origins).filter_map(|(class, &file)| {
                let host = file < emit_count && class.anonymous.is_none()
                    && !classes.local_hosts.contains_key(class.name.as_str());
                host.then_some(class.name.as_str())
            }));
        }
        // javac detects synthetic field conflicts in Lower, which runs only without earlier errors.
        if binary.stop.allows(Phase::Lower, false)
            && diagnostics.is_empty()
            && errors.is_empty()
            && header_errors.is_empty()
        {
            for (class, &file) in units.iter().zip(origins) {
                if file < emit_count
                    && let Some((offset, message)) =
                        compile::synthetic_conflict(class, &classes, draw_diagnostics)?
                {
                    let errors = if schedule.is_some() { &mut lower_errors } else { &mut diagnostics };
                    errors.push(located(file, offset, message));
                }
            }
        }
        if !header_errors.is_empty() {
            // javac validates a header type's arguments before its qualifier.
            header_errors.sort_by_key(|(group, h)| (h.0, *group));
            let mut headers = header_errors.into_iter().peekable();
            for body in diagnostics.split_off(body_start) {
                while let Some((_, header)) =
                    headers.next_if(|(group, h)| (h.0, *group) <= (body.0, body.1))
                {
                    diagnostics.push(header);
                }
                diagnostics.push(body);
            }
            diagnostics.extend(headers.map(|(_, h)| h));
        }
        let attribution = (diagnostics.len() > body_start).then(|| {
            let order = lint::AttributionOrder::new(&warnings, &classes);
            order.order_body_errors(&mut diagnostics, body_start, &flow_ends, binary.stop);
            order
        });
        if let Some(calls) = &classes.this_escape {
            let count = emit_count.min(warnings.len());
            lint::this_escape::check(
                &units,
                &origins,
                &classes,
                &calls.borrow(),
                &mut warnings[..count],
                &escape_hosts,
                &|file, method| {
                    reparse.refill(file, classes, method, &deferred_bodies[file])
                },
                |file, class| {
                    let package = class.name.rsplit_once('/').map_or("", |(p, _)| p);
                    if let Some(exports) = exports {
                        let dotted = package.replace('/', ".");
                        exports.iter().any(|e| e.package.name == dotted)
                    } else {
                        binary
                            .patch_exports(&inputs[file])
                            .is_none_or(|p| p.contains(package))
                    }
                },
            );
        }
        if classes.preview {
            lint.preview_api_uses(&mut warnings, &classes, inputs, draw_diagnostics, &located);
        }
        if !classes.preview_uses.borrow().is_empty() {
            if let Some(schedule) = &schedule {
                schedule.mark_preview_classes(&classes);
            } else {
                phases::Schedule::new(
                    session.warning_policy.unwrap_or_default(),
                    binary.stop,
                    &units,
                    &origins,
                    inputs,
                    emit_count,
                    lint,
                    draw_diagnostics,
                )
                .mark_preview_classes(&classes);
            }
        }
        let before_parens = diagnostics.len();
        for (file, source) in grouped_names {
            if file >= emit_count {
                continue;
            }
            for (&name, group) in &source.name_parens {
                if group.used_as_type.get() {
                    for &offset in &group.openings {
                        let (_, _, message) = located(
                            file,
                            offset,
                            diagnostics::DeclarationError::ParenthesizedQualifier
                                .message(draw_diagnostics),
                        );
                        diagnostics.push((file, name, message));
                    }
                }
            }
        }
        let has_paren_errors = diagnostics.len() != before_parens;
        // A batch prints the warnings of a clean module in order with those of the others.
        let late = !session.signatures_only && schedule.is_none()
            && (session.in_batch() || session.warning_policy.is_some()
                || !lint.werror && warnings.iter().any(|s| s.events.iter().any(lint::Warning::needs_schedule)))
            && diagnostics.is_empty() && errors.is_empty() && erasure_errors.is_empty()
            && resolution_notes.is_empty();
        if session.warning_policy.is_some() && schedule.is_none() && !late {
            // Only a clean round can order its diagnostics afterwards.
            return Ok(ControlFlow::Break(Outcome::Restart(Reason::OrderedOutput)));
        }
        let schedule = schedule.or_else(|| late.then(|| phases::Schedule::new(
            session.warning_policy.unwrap_or_default(), binary.stop, units, origins, inputs, emit_count, lint, draw_diagnostics,
        )));
        let module_errors = module_report.map_or(0, module::Report::error_count);
        let before = lint.warning_count;
        let mut entered_warnings = classes.report_annotation_members(draw_diagnostics, lint)
            || classes.entered_class_files.1 != 0 && !lint.quiet
            || target_warnings;
        // An annotation can be on the source path only.
        if binary.discovering() {
            return Ok(ControlFlow::Break(Outcome::Restart(Reason::Sources)));
        }
        classes.report_unknown_targets(
            checked_targets,
            &[],
            &units,
            &origins,
            draw_diagnostics,
            lint,
        )?;
        binary.report_class_versions(draw_diagnostics, lint, |message| {
            entered_warnings = false;
            diagnostics.push((0, 0, message.into()))
        });
        if lint.werror
            && schedule.is_none()
            && module_errors == 0
            && (target_warnings || lint.warning_count > before)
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
        }
        // Module warnings precede body diagnostics and consume -Xmaxwarns slots.
        let reserved = module_report.map_or(0, |r| r.warnings.len());
        lint.warning_count += reserved;
        let mut report = lint.report(
            &mut warnings,
            inputs,
            texts,
            &classes,
            draw_diagnostics,
            schedule.is_some(),
            attribution,
            diagnostics[before_attr.min(diagnostics.len())..].iter().map(|(file, pos, _)| (*file, *pos)).min(),
            module_report.and_then(|r| r.deferred.as_ref()),
        );
        lint.warning_count -= reserved;
        // When attribution continues after -Werror, Enter warnings precede positioned body warnings.
        report.warnings.splice(
            ..0,
            after_parse_werror
                .into_iter()
                .map(|message| (0, 0, message.into())),
        );
        if schedule.is_none()
            && lint.werror
            && module_errors == 0
            && errors.is_empty()
            && let Some((file, pos, _)) = report.warnings.iter().find(|(_, _, msg)| !msg.is_note())
        {
            let end = warnings[*file]
                .top_levels
                .iter()
                .find(|(_, span)| span.contains(pos))
                .and_then(|(name, _)| classes.find(name).ok().flatten())
                .and_then(|c| c.hierarchy_sites.as_ref())
                .map_or(*pos, |s| s.end);
            if !diagnostics.iter().any(|(f, p, _)| (*f, *p) <= (*file, end)) {
                diagnostics.push((
                    *file,
                    end.saturating_add(1),
                    diagnostics::keys::Message::from(
                        lint.unpositioned(
                            &lint::warnings_error(draw_diagnostics),
                            draw_diagnostics,
                        ),
                    )
                    .with_raw(&lint::warnings_error(true)),
                ));
            }
        }
        // Flow analysis follows the attribution of a class and stops after an earlier error.
        let ordered = (report.needs_schedule || !flow_ends.is_empty())
            && errors.is_empty() && diagnostics.len() + report.warnings.len() > 1;
        if schedule.is_none() && !session.signatures_only
            && (session.ordered_output || ordered)
            && (!diagnostics.is_empty() || lint.werror && report.needs_schedule)
        {
            return Ok(ControlFlow::Break(Outcome::Restart(Reason::OrderedOutput)));
        }
        let count = report.warnings.len();
        for (name, output) in classes.local_outputs.take() {
            compiled.push((classes.get(&name)?, output));
        }
        if schedule.is_none()
            && binary.stop.allows(
                Phase::TransTypes,
                module_errors != 0 || !diagnostics.is_empty() || !errors.is_empty(),
            )
        {
            let first_host = erasure_errors.first().map(|&(host, _)| host);
            diagnostics.extend(
                erasure_errors
                    .drain(..)
                    .filter(|&(host, _)| {
                        Some(host) == first_host || binary.stop.allows(Phase::TransTypes, true)
                    })
                    .map(|(_, error)| error),
            );
        }
        let leading_warnings = if report.before_errors.is_empty() || diagnostics.is_empty() {
            Vec::new()
        } else {
            report
                .warnings
                .extract_if(.., |(file, pos, _)| {
                    report.before_errors.contains(&(*file, *pos))
                })
                .collect()
        };
        let source_output = binary.source_output.as_ref().map(|options| {
            output::source::Output::new(options, inputs, texts, &printable, draw_diagnostics)
        });
        if let Some(mut schedule) = schedule {
            let entered = before_attr.min(diagnostics.len());
            let leading = lint.preview.leading_errors.min(entered);
            let import_warnings = lint.preview.imports.len();
            for (i, diagnostic) in diagnostics.drain(..entered).enumerate() {
                lint.preview.flush_imports(i);
                if i == leading {
                    lint.preview.flush_warnings();
                }
                schedule.entered(vec![diagnostic], true);
            }
            lint.preview.flush_imports(usize::MAX);
            lint.preview.flush_warnings();
            lint.report_after_enter(entered);
            schedule.messages(
                erasure_errors.into_iter().map(|(_, error)| error).collect(),
                &warnings,
                Phase::TransTypes,
                true,
            );
            schedule.messages(lower_errors, &warnings, Phase::Lower, true);
            schedule.messages(leading_warnings, &warnings, Phase::Attr, false);
            compile::resolution::merge_notes(&mut diagnostics, resolution_notes);
            schedule.messages(diagnostics, &warnings, Phase::Attr, true);
            schedule.messages(scheduled_flow, &warnings, Phase::Flow, true);
            schedule.set_mandatory(report.mandatory);
            let listener_warnings = report
                .listeners
                .iter()
                .filter(|((_, _, m), _)| !m.is_error() && !m.is_note())
                .count();
            lint.warning_count -= import_warnings
                + count
                + report.flow_warnings.len()
                + report.warn_warnings.len()
                + report.entered.len()
                + listener_warnings;
            schedule.count_warnings(lint.warning_count + import_warnings + reserved);
            schedule.entered(report.entered, false);
            if entered_warnings {
                schedule.check_werror();
            }
            schedule.listeners(report.listeners, &warnings);
            schedule.messages(report.warnings, &warnings, Phase::Attr, false);
            schedule.messages(report.flow_warnings, &warnings, Phase::Flow, false);
            schedule.order_flow(classes.compiler_level);
            schedule.messages(report.warn_warnings, &warnings, Phase::Warn, false);
            if let Some(recorded) = session.recorded.filter(|_| !session.signatures_only) {
                // The batch reports the rest, in order with the diagnostics of the other modules.
                if let Some(report) = module_report {
                    report.report_keys(&lint.expected);
                }
                *recorded.borrow_mut() = Some(phases::Recorded {
                    module: module.map(|m| m.record(dest)),
                    units: schedule.record(dest),
                    mandatory: schedule.take_mandatory(),
                    preview: Default::default(),
                    counts: (schedule.errors(), lint.warning_count + import_warnings),
                });
                lint.error_count = schedule.errors();
                if late && module_errors == 0 && lint.error_count == 0 {
                    return Ok(ControlFlow::Continue(Finished {
                        outputs: Outputs { compiled, stream, prepared, split },
                        deferred_bodies,
                        source_checks,
                        warnings,
                        plain_types,
                    }));
                }
            } else if let Some(report) = module_report {
                lint.error_count = schedule.errors();
                let _ = report.print(lint);
            }
            let mut headers = if session.full_headers && session.header_dir.is_some() {
                super::native_headers::Headers::full(units, classes)
            } else {
                super::native_headers::Headers::default()
            };
            let (errors_seen, warnings_seen, mandatory) = schedule.publish(
                (!late && !merges).then(|| std::mem::take(&mut compiled)),
                &classes,
                (session.ordered_output || !session.ordered_messages && !late && !merges).then_some(dest),
                module_errors,
                source_output.as_ref(),
                session.header_dir.map(|_| |file, class: &Class| {
                    Ok(headers.write(session, file, class, classes)?.map(|message| {
                        let offset = class.hierarchy_sites.as_ref().map_or(0, |site| site.declaration);
                        located(file, offset, message)
                    }))
                }),
            )?;
            lint.error_count = errors_seen;
            lint.warning_count = warnings_seen;
            for message in errors {
                if lint.error_count < lint.error_limit.0 {
                    diagnosticln!("{}", console::ravac_error(&message));
                }
                lint.error_count += 1;
            }
            for note in lint.mandatory_notes(&mandatory, classes.compiler_level, draw_diagnostics && !console::rich()) {
                diagnosticln!("{}", lint.unpositioned(&note, draw_diagnostics));
            }
            if late && lint.error_count == 0 && binary.stop.allows(Phase::Generate, false) {
                return Ok(ControlFlow::Continue(Finished {
                    outputs: Outputs { compiled, stream, prepared, split },
                    deferred_bodies,
                    source_checks,
                    warnings,
                    plain_types,
                }));
            }
            // javac generates the module descriptors after Enter and
            // before attributing the ordinary classes on the module path.
            let generate = binary.stop.allows(Phase::Generate, false);
            let descriptors = entered == 0 && !has_bound_errors
                && binary.policy.is_none_or(|p| p.generates_in_batches());
            // A warning on the requiring module does not discard descriptors
            // generated for its dependencies.
            let early_descriptor = descriptors && module_errors == 0;
            if classes.compressed() {
                lint.expected.report(Some("compiler.note.compressed.diags"));
                diagnosticln!(
                    "{}",
                    crate::lint::note(draw_diagnostics, "compiler.note.compressed.diags", &[])
                );
            }
            if let Some(module) = module.filter(|_| emit_descriptor)
                && generate && (lint.error_count == 0 || early_descriptor)
            {
                output::write_files(&[module.class_file(binary, &classes, dest)?])?;
            }
            if lint.error_count != 0 {
                return Ok(ControlFlow::Break(Outcome::Done(failure)));
            }
            return Ok(ControlFlow::Break(Outcome::Done(ExitCode::SUCCESS)));
        }
        let attr_start = if (count > 0 || has_bound_errors) && before_attr > 0 {
            let early = &mut diagnostics[..before_attr];
            // Keep completion order for Enter diagnostics. Only attribution
            // diagnostics share source ordering with warnings from method bodies.
            early.sort_by_key(|(file, pos, _)| attr_checks.contains(&(*file, *pos)));
            early.partition_point(|(file, pos, _)| !attr_checks.contains(&(*file, *pos)))
        } else {
            0
        };
        if has_bound_errors {
            // javac checks the bounds of a class right before its bodies.
            let mut attr = diagnostics.split_off(attr_start);
            attr.sort_by_key(|(file, offset, msg)| (*file, *offset, msg.attribution_key()));
            let mut seen = HashSet::default();
            attr.retain(|(.., msg)| msg.bad_class.clone().is_none_or(|name| seen.insert(name)));
            diagnostics.append(&mut attr);
        }
        let error_count = diagnostics.len() + errors.len() + module_errors;
        let has_located_errors = !diagnostics.is_empty() || module_errors != 0;
        for (_, _, msg) in &diagnostics {
            lint.expected.report(msg.key.as_deref());
        }
        if error_count > lint.error_limit.0 {
            if count > 0 || has_bound_errors || has_paren_errors {
                diagnostics[attr_start..]
                    .sort_by_key(|(file, offset, msg)| (*file, *offset, msg.attribution_key()));
            }
            diagnostics.truncate(lint.error_limit.0);
            errors.truncate(lint.error_limit.0 - diagnostics.len());
        }
        let attr_start = attr_start.min(diagnostics.len());
        if count > 0 {
            diagnostics.splice(attr_start..attr_start, leading_warnings);
            diagnostics.extend(report.warnings);
        }
        if count > 0 || has_bound_errors || has_paren_errors {
            diagnostics[attr_start..]
                .sort_by_key(|(file, offset, msg)| (*file, *offset, msg.attribution_key()));
        }
        // javac checks the module declaration after class headers and before bodies.
        let module_position = entered_issues.min(diagnostics.len());
        if !resolution_notes.is_empty() {
            lint.expected.report(Some(compile::resolution::KEY));
        }
        compile::resolution::merge_notes(&mut diagnostics, resolution_notes);
        let leading = lint.preview.leading_errors.min(entered_issues);
        let entered = if count > 0 || has_bound_errors {
            attr_start
        } else {
            before_attr.min(diagnostics.len())
        };
        for (i, (_, _, message)) in diagnostics.iter().enumerate() {
            lint.preview.flush_imports(i);
            if i == leading {
                lint.preview.flush_warnings();
            }
            if i == entered {
                lint.report_after_enter(i);
            }
            if let Some(report) = module_report.filter(|_| i == module_position) {
                let _ = report.print(lint);
            }
            diagnosticln!("{message}");
        }
        lint.preview.flush_imports(usize::MAX);
        lint.preview.flush_warnings();
        lint.report_after_enter(diagnostics.len());
        if let Some(report) = module_report.filter(|_| module_position == diagnostics.len()) {
            let _ = report.print(lint);
        }
        if draw_diagnostics && has_located_errors {
            for message in &errors {
                diagnosticln!("{message}");
            }
        } else if draw_diagnostics && !errors.is_empty() {
            diagnosticln!("ravac: {}", errors.join("\n"));
        } else {
            for message in &errors {
                diagnosticln!("{}", console::ravac_error(message));
            }
        }
        for note in lint.mandatory_notes(&report.mandatory, classes.compiler_level, draw_diagnostics) {
            diagnosticln!("{}", lint.unpositioned(&note, draw_diagnostics));
        }
        if classes.compressed() {
            lint.expected.report(Some("compiler.note.compressed.diags"));
            diagnosticln!(
                "{}",
                crate::lint::note(draw_diagnostics, "compiler.note.compressed.diags", &[])
            );
        }
        if error_count > 0 {
            if has_located_errors || error_count > lint.error_limit.0 {
                lint.error_count = error_count;
            }
            return Ok(ControlFlow::Break(Outcome::Done(failure)));
        }
        if !binary.stop.allows(Phase::Generate, false) {
            return Ok(ControlFlow::Break(Outcome::Done(ExitCode::SUCCESS)));
        }
        Ok(ControlFlow::Continue(Finished {
            outputs: Outputs {
                compiled,
                stream,
                prepared,
                split,
            },
            deferred_bodies,
            source_checks,
            warnings,
            plain_types,
        }))
    }
}
