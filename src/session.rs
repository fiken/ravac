//! Steps of one compilation round: headers, parsing, Enter, the body loop and the report.

pub mod bodies;
pub mod enter;
pub mod headers;
mod native_headers;

pub(crate) use native_headers::{BatchHeaders, belongs};
pub mod parse;
pub mod report;
pub mod write;

use crate::classpath::{Classes, Libraries};
use crate::diagnostics::{self, layout::Layout};
use crate::hash::{HashMap, HashSet};
use crate::lint::{Lint, Located};
use crate::restart::{Outcome, Reason};
use crate::syntax::{self, Declaration, PackageLookup, Result, unicode::Translated};
use crate::{class_names, console, module, types};
use std::cell::Cell;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// Compiles one round. Restarts when deferred bodies, qualified parents or newly found sources
/// need another.
pub fn compile(
    session: &Session,
    lint: &mut Lint,
    qualified_parents: &mut HashMap<String, Option<syntax::Type>>,
) -> Result<Outcome> {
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
    let mut libraries = session.classes(lint);
    let release = binary.source_level;
    let compiler_release = binary.compiler_level;
    let names = elsa::sync::FrozenVec::new();
    let mut headers = headers::Headers::read(session, &names, &mut libraries, lint)?;
    let defer = headers.defer;
    let locate = Locate::new(session, lint);
    let declared = Declared::new(&headers.declarations);
    libraries.check_requested_sources(|name| {
        headers.hidden.contains(name)
            || declared
                .flags
                .get(name)
                .is_some_and(|d| d.owner.is_none() && d.flags & syntax::SYNTHETIC == 0)
    });
    let duplicate_names =
        declared.flags.len() != headers.declarations.iter().map(Vec::len).sum::<usize>();
    let initial_lint = (lint.preview.clone(), lint.warning_count);
    let import_roots = syntax::ImportRoots::default();
    let class_count = headers.declarations.iter().map(Vec::len).sum();
    let preludes = headers.resolve(
        &mut libraries,
        binary,
        &declared,
        &import_roots,
        duplicate_names,
    );
    // With --system none the compilation itself can supply java.base.
    // Wait for Enter to index source packages before diagnosing its absence.
    if binary.no_system
        && binary.system_modules()?.module("java.base").is_none()
        && (binary.target_level >= 9 && binary.system_modules()?.reader() != Some("java.base")
            || !(libraries.has_source_package("java/lang")
                || inputs.iter().zip(&headers.sources).any(|(path, source)| {
                    path.ends_with("package-info.java")
                        && source.package_name().is_some_and(|(package, _)| {
                            package == "java.lang" || package.starts_with("java.lang.")
                        })
                })
                || libraries.has_package("java/lang", false)?))
    {
        let key = "compiler.err.no.java.lang";
        lint.expected.report(Some(key));
        diagnosticln!("{}", crate::messages::error_line(draw_diagnostics, key, &[]));
        lint.error_count += 1;
        return Ok(Outcome::Done(ExitCode::FAILURE));
    }
    let package_site = (binary.no_system && libraries.package_info_always)
        .then(|| inputs.iter().zip(&headers.sources).take(emit_count).enumerate()
            .find_map(|(file, (path, source))| {
                path.ends_with("package-info.java").then_some(())?;
                source.package_offset().map(|offset| (file, offset))
            }))
        .flatten();
    let lookup = syntax::Lookup {
        body: None,
        import_roots: &import_roots,
        historical_signatures: libraries.historical_signatures(),
        verify_builtins: binary.no_system || binary.fail_complete.is_some(),
        bad_class: &|n| libraries.is_bad_class(n),
        bad_sources: &libraries.bad_sources,
        print_type: &|t| diagnostics::TypePrinter::new(&libraries).print(t),
        arity: &|n| libraries.class_arity(n),
        parameters: &|n| libraries.class_parameters(n),
        has_package: &|p| libraries.has_package(p, true),
        check_package: &|p| libraries.check_package(p),
        check_import: &|p| libraries.check_import(p),
        package_type: &|n, mode| declared.package_type(&libraries, n, mode),
        project: &|ty, owner, entering| types::as_super_in_header(&libraries, ty, owner, entering),
        flags: &|name| declared.type_flags(&libraries, name),
        superclass: &|n| Ok(libraries.find(n)?.and_then(|c| c.parent.clone())),
        inner_depth: &|name| declared.inner_depth(&libraries, name),
        member: &|o, n| libraries.member_type(o, n),
        import_member: Some(&|o, n| {
            Ok(declared.import_visible(o, n, libraries.member_type(o, n)?))
        }),
        static_import_types: &|o, n, package| libraries.static_import_types(o, n, package),
    };
    let body_roots = Default::default();
    let body = (session.signatures_only || emit_count < inputs.len()).then(|| syntax::Lookup {
        import_roots: &body_roots,
        arity: &|_| Ok(None),
        parameters: &|_| Ok(syntax::ClassParameters::None),
        package_type: &|_, _| Ok(None),
        project: &|_, _, _| Ok(None),
        flags: &|_| Ok(None),
        superclass: &|_| Ok(None),
        inner_depth: &|_| Ok(0),
        member: &|_, _| Ok(None),
        import_member: None,
        static_import_types: &|_, _, _| Ok(Vec::new()),
        ..lookup
    });
    let lookup = syntax::Lookup { body: body.as_ref(), ..lookup };
    // A header already requested a restart. Parse the newly appended files
    // to collect their dependencies, then discard the partial result. Always
    // parse every input before resolving parents or reporting diagnostics.
    let partial = !defer && binary.discovering() && session.module.is_some()
        && emit_count == usize::MAX && session.previous_inputs > 0
        && session.previous_inputs < inputs.len() && !duplicate_names
        && headers.declarations[session.previous_inputs..].iter().enumerate().all(|(i, group)| {
            let file = &inputs[session.previous_inputs + i];
            group.iter().all(|d| d.owner.is_some()
                || file.file_stem().and_then(|s| s.to_str()) == d.name.rsplit('/').next())
        });
    let parsed = parse::Parsed::parse(
        session,
        headers.sources,
        &mut headers.line_starts,
        preludes,
        &lookup,
        &libraries,
        &declared,
        qualified_parents,
        &locate,
        lint,
        class_count,
        duplicate_names,
        defer,
        if partial { session.previous_inputs } else { 0 },
    )?;
    if partial {
        return Ok(Outcome::Restart(Reason::Sources));
    }
    let parse::Parsed {
        units,
        origins,
        printable,
        mut state,
    } = parsed;
    let rejected = if duplicates.is_empty() && state.duplicate_names {
        class_names::duplicates(&units, &origins, inputs, draw_diagnostics)
    } else {
        Vec::new()
    };
    // The qualifier q determines the member type in q.new I() {}. Resolve it before binding names
    // in the class body. Files with such a class have no deferred bodies.
    let unresolved: Vec<_> = units
        .iter()
        .filter(|c| {
            c.anonymous.as_ref().is_some_and(|a| a.qualified)
                && !qualified_parents.contains_key(&c.name)
        })
        .collect();
    if defer && !rejected.is_empty() {
        return Ok(Outcome::Restart(Reason::Deferred));
    }
    if rejected.is_empty() && !unresolved.is_empty() {
        return parse::resolve_qualified_parents(libraries, &units, &unresolved, qualified_parents);
    }
    let checks = match state.before_enter(session, lint, &locate, &lookup, &names)? {
        ControlFlow::Continue(checks) => checks,
        ControlFlow::Break(outcome) => return Ok(outcome),
    };
    if !rejected.is_empty() {
        // Parsing errors have already been reported. Enter sees only the first declaration of each
        // name.
        (lint.preview, lint.warning_count) = initial_lint;
        let session = Session {
            duplicates: &rejected,
            ..*session
        };
        return compile(&session, lint, qualified_parents);
    }
    let entered = match enter::Entered::enter(
        session, &units, &origins, libraries, state, checks, &locate, lint, defer,
    )? {
        ControlFlow::Continue(entered) => entered,
        ControlFlow::Break(outcome) => return Ok(outcome),
    };
    let enter::Entered {
        classes,
        module,
        emit_descriptor,
        state,
    } = entered;
    let descriptor = module.as_ref().filter(|_| emit_descriptor);
    // An otherwise empty package descriptor first needs Object at generation.
    // javac has already written module-info.class by this point.
    if let Some((file, offset)) = package_site
        && state.errors.is_empty() && state.diagnostics.is_empty()
        && state.entered_issues == 0 && state.after_parse_werror.is_empty()
        && module.as_ref().is_none_or(|m| m.report.error_count() == 0)
        && binary.stop.allows(crate::phases::Phase::Generate, false)
        && units.iter().zip(&origins).any(|(c, &i)| i == file && c.name.ends_with("/package-info"))
        && classes.find("java/lang/Object")?.is_none()
    {
        if let Some(module) = descriptor {
            crate::output::write_files(&[module.class_file(binary, &classes, dest)?])?;
        }
        let message = diagnostics::missing_class_message(&classes, "java/lang/Object", draw_diagnostics);
        let error = locate.at(file, offset, message);
        return Ok(Outcome::Done(print_diagnostics(&[error], &[], &[], lint)));
    }
    if defer && session.header_dir.is_some() && native_headers::collides(&units, &classes) {
        return Ok(Outcome::Restart(Reason::Deferred));
    }
    let reparse = bodies::Reparse {
        texts,
        names: &names,
        declared: &declared,
        import_roots: &import_roots,
        qualified_parents,
        release,
        compiler_release,
        rawtypes: lint.enabled(crate::lint::Category::Rawtypes, false),
        serial: lint.enabled(crate::lint::Category::Serial, false),
        draw_diagnostics,
        rejected: Default::default(),
    };
    let bodies = match bodies::Bodies::compile(
        session, &units, &origins, &classes, state, &reparse, &locate, lint, defer,
    )? {
        ControlFlow::Continue(bodies) => bodies,
        ControlFlow::Break(outcome) => return Ok(outcome),
    };
    let finished = match bodies.report(
        session,
        &units,
        &origins,
        &classes,
        module.as_ref(),
        emit_descriptor,
        &printable,
        &reparse,
        &locate,
        lint,
    )? {
        ControlFlow::Continue(finished) => finished,
        ControlFlow::Break(outcome) => return Ok(outcome),
    };
    if session.header_dir.is_some() {
        let mut headers = native_headers::Headers::default();
        for (class, &file) in units.iter().zip(&origins) {
            if file < emit_count && let Some(error) = headers.write(session, file, class, &classes)? {
                return Err(error);
            }
        }
    }
    if session.signatures_only {
        // -implicit:none enters the sibling in its own module without
        // attributing method bodies. Its signatures are private to the batch.
        let mut files = Vec::new();
        for class in &units {
            let methods = class.methods.iter().map(|_| None).collect();
            let bytes = crate::classfile::encode(class, &mut Default::default(), methods, &classes)?;
            files.push((dest.join(format!("{}.class", class.name)), bytes));
        }
        crate::output::write_files(&files)?;
        return Ok(Outcome::Done(ExitCode::SUCCESS));
    }
    finished.outputs.write(session, &units, &origins, &classes, descriptor)?;
    // Only a standalone invocation exits after writing. A module batch
    // can keep compiling in this process, including previously built modules.
    if !session.in_batch() {
        std::mem::forget(import_roots);
        std::mem::forget(finished.deferred_bodies);
        std::mem::forget(finished.source_checks);
        std::mem::forget(finished.warnings);
        std::mem::forget(finished.plain_types);
        std::mem::forget(classes);
        std::mem::forget(units);
        std::mem::forget(declared);
        std::mem::forget(headers.declarations);
    }
    Ok(Outcome::Done(ExitCode::SUCCESS))
}

/// Prints diagnostics of a round that stops before the report.
pub fn print_diagnostics(
    diagnostics: &[Located],
    errors: &[String],
    warnings: &[Located],
    lint: &mut Lint,
) -> ExitCode {
    for (_, _, msg) in diagnostics.iter().chain(warnings) {
        lint.expected.report(msg.key.as_deref());
    }
    let leading = lint.preview.leading_errors;
    for (index, message) in diagnostics
        .iter()
        .map(|(_, _, msg)| &msg.text)
        .take(lint.error_limit.0)
        .enumerate()
    {
        lint.preview.flush_imports(index);
        if index == leading {
            lint.preview.flush_warnings();
        }
        diagnosticln!("{message}");
    }
    lint.preview.flush_imports(usize::MAX);
    lint.preview.flush_warnings();
    let shown = diagnostics.len().min(lint.error_limit.0);
    for message in errors.iter().take(lint.error_limit.0 - shown) {
        if console::raw() {
            diagnosticln!("{message}");
        } else {
            diagnosticln!("{}", console::ravac_error(message));
        }
    }
    for (_, _, message) in warnings {
        diagnosticln!("{message}");
    }
    lint.error_count = diagnostics.len() + errors.len();
    ExitCode::FAILURE
}

/// Inputs fixed for one compilation round.
#[derive(Clone, Copy)]
pub struct Session<'a> {
    /// Files with unresolved bodies to revisit while looking for implicit sources.
    pub source_requests: &'a Cell<Vec<bool>>,
    /// Input count before the latest batch of implicit sources was added.
    pub previous_inputs: usize,
    /// Multiple source discovery rounds have already occurred.
    pub cache_tokens: bool,
    pub inputs: &'a [PathBuf],
    pub texts: &'a [Translated],
    pub binary: &'a Libraries,
    pub dest: &'a Path,
    pub header_dir: Option<&'a Path>,
    pub full_headers: bool,
    pub header_names: Option<&'a BatchHeaders>,
    pub encoding: &'a crate::encoding::Encoding<'a>,
    pub emit_count: usize,
    pub ordered_output: bool,
    /// Replays a failed round with a phase schedule, only to order its diagnostics.
    pub ordered_messages: bool,
    /// Takes the diagnostics of a module in a batch, also with a current binary descriptor.
    pub recorded: Option<&'a std::cell::RefCell<Option<crate::phases::Recorded>>>,
    pub signatures_only: bool,
    /// Only look for syntax errors, after another module in the batch failed.
    pub parse_only: bool,
    pub draw_diagnostics: bool,
    /// Declarations Enter skips because an earlier one has the name.
    pub duplicates: &'a [class_names::Duplicate],
    pub module: Option<&'a module::Compilation<'a>>,
    pub defer_allowed: bool,
    /// The round compiles in the default order, and only its warnings follow this policy.
    /// `main` discards a round that does not succeed and compiles with the policy from the start.
    pub warning_policy: Option<crate::phases::Policy>,
    /// Compile with a phase schedule from the start: an earlier round found errors that must
    /// leave the class files and headers before them, or implicit sources to follow.
    pub replay: bool,
    /// The lint events and `this-escape` records of each file a child compiled without errors in the
    /// first round. The round that prints plain text does not compile these files again.
    pub settled: &'a std::cell::RefCell<Vec<Option<(Vec<u8>, Vec<u8>)>>>,
    /// The flow errors of the round. javac omits them after an error in an earlier class.
    pub flow_errors: &'a Cell<usize>,
    /// The round printed its diagnostics as a replay would.
    pub certain: &'a Cell<bool>,
}

impl<'a> Session<'a> {
    fn in_batch(&self) -> bool {
        self.recorded.is_some()
    }

    /// The class table with this round's lint settings.
    pub fn classes(&self, lint: &Lint) -> Classes<'a> {
        let Self {
            binary,
            draw_diagnostics,
            ..
        } = *self;
        let mut libraries = Classes::new(binary);
        libraries.track_keys = lint.expected.active();
        libraries.this_escape = lint
            .enabled(crate::lint::Category::ThisEscape, false)
            .then(Default::default);
        libraries.lint_divzero = lint.enabled(crate::lint::Category::DivZero, false);
        libraries.lint_lossy_conversions =
            lint.enabled(crate::lint::Category::LossyConversions, false);
        libraries.lint_auxiliary_class = lint.enabled(crate::lint::Category::AuxiliaryClass, false);
        libraries.lint_proprietary = !lint.ignore_symbol_file;
        libraries.lint_unchecked = lint.enabled(crate::lint::Category::Unchecked, false);
        libraries.rawtypes = lint.enabled(crate::lint::Category::Rawtypes, false);
        libraries.overrides = lint.enabled(crate::lint::Category::Overrides, false);
        libraries.lint_try = lint.enabled(crate::lint::Category::Try, false);
        libraries.warn_serial_access = lint.warn_serial_access;
        libraries.lint_identity = binary.compiler_level >= 25
            && lint.enabled(crate::lint::Category::Synchronization, true);
        libraries.lint_serial = lint.enabled(crate::lint::Category::Serial, false);
        libraries.lint_cast = lint.enabled(crate::lint::Category::Cast, false);
        libraries.analyzers = lint.analyzers;
        // Like javac's `compactMethodDiags`, enabled by default outside raw diagnostics.
        let rich = console::rich();
        libraries.set_rich(rich);
        if rich && lint.formatter.is_none() {
            libraries.where_clauses.set(true);
            libraries.disambiguate_tvars.set(true);
        } else if draw_diagnostics || lint.formatter.is_some() {
            let default = diagnostics::names::FormatterOptions::new(draw_diagnostics);
            let formatter = lint.formatter.as_ref().unwrap_or(&default);
            libraries.where_clauses.set(formatter.where_clauses && draw_diagnostics);
            libraries.disambiguate_tvars.set(formatter.disambiguate_tvars && draw_diagnostics);
            libraries.formatter_names = Some(Box::new(
                diagnostics::names::SimpleNames::new(formatter.simple_names).into(),
            ));
        }
        libraries.compact_method_diagnostics =
            lint.compact_diagnostics.unwrap_or(!draw_diagnostics || rich);
        libraries.warn_forward_reference = lint.warn_forward_reference;
        libraries
    }
}

/// Conditions for both deferred bodies and parallel compilation. Deferral expects the parallel
/// path and restarts the build without it, so the shared conditions live here.
pub fn splittable(
    binary: &Libraries,
    duplicates: &[class_names::Duplicate],
    draw_diagnostics: bool,
    track_keys: bool,
    this_escape: bool,
) -> bool {
    duplicates.is_empty()
        && !draw_diagnostics
        && !track_keys
        && binary.source_output.is_none()
        && binary.dump_modifiers.is_none()
        && !binary.dump_lambda_deduplication
        && !binary.preview
        && !binary.discovering()
        && binary.fail_complete.is_none()
        && binary.stop.allows(crate::phases::Phase::Generate, false)
        && !this_escape
        && !crate::options::env().infer_debug
}

/// Places diagnostics at file positions.
pub struct Locate<'a> {
    inputs: &'a [PathBuf],
    texts: &'a [Translated],
    pub layout: Option<Layout>,
    pub track_keys: bool,
    draw_diagnostics: bool,
}

impl<'a> Locate<'a> {
    pub fn new(session: &Session<'a>, lint: &Lint) -> Self {
        Self {
            inputs: session.inputs,
            texts: session.texts,
            layout: lint.layout.clone().filter(|_| !session.draw_diagnostics || console::rich()),
            track_keys: lint.expected.active(),
            draw_diagnostics: session.draw_diagnostics,
        }
    }

    /// Errors for preview APIs used without `--enable-preview`, once per position.
    pub fn preview_errors(
        &self,
        classes: &Classes,
        file: usize,
        positions: &mut HashSet<(usize, usize)>,
    ) -> Vec<Located> {
        let mut errors = classes.preview_errors.take();
        errors.sort_by_key(|(pos, _)| *pos);
        errors
            .into_iter()
            .filter_map(move |(offset, symbol)| {
                positions.insert((file, offset)).then(|| {
                    let message =
                        crate::lint::preview::disabled_message(&symbol, self.draw_diagnostics);
                    self.at(file, offset, message)
                })
            })
            .collect::<Vec<_>>()
    }

    /// `at`, with the where clauses of the types that plain text names.
    pub fn explained(&self, classes: &Classes, file: usize, offset: usize, mut msg: String) -> Located {
        if console::rich() {
            msg = diagnostics::notes::finish(classes, &msg, &self.texts[file], offset);
        }
        self.at(file, offset, msg)
    }

    pub fn at(&self, file: usize, offset: usize, mut msg: String) -> Located {
        let key = (self.track_keys && self.draw_diagnostics)
            .then(|| diagnostics::keys::Message::raw_key(&msg))
            .flatten()
            .map(Into::into);
        if console::rich() {
            msg = diagnostics::plain::inferred(&self.inputs[file], offset, &msg)
                .unwrap_or_else(|| diagnostics::plain::render(&msg));
        }
        let text = if let Some(layout) = &self.layout {
            layout.format(Some((&self.inputs[file], &self.texts[file], offset)), &msg)
        } else {
            let path = &self.inputs[file];
            let (line, column) = self.texts[file].position(offset);
            let path = if self.draw_diagnostics {
                Path::new(path.file_name().unwrap_or_default())
            } else {
                path
            };
            format!("{}:{line}:{column}: {msg}", path.display())
        };
        (
            file,
            offset,
            diagnostics::keys::Message {
                text,
                key,
                source_feature: None,
                attribution_order: None,
                mandatory: None,
                inferred: false,
                bad_class: None,
            },
        )
    }
}

/// Classes the source files declare, for lookups before the class table is bound.
pub struct Declared<'d> {
    pub flags: HashMap<&'d str, &'d Declaration>,
    /// The file declaring each class.
    pub files: HashMap<&'d str, usize>,
    /// The file being parsed.
    pub parsing: Cell<usize>,
}

impl<'d> Declared<'d> {
    pub fn new(declarations: &'d [Vec<Declaration>]) -> Self {
        Self {
            flags: declarations
                .iter()
                .flatten()
                .map(|d| (d.name.as_str(), d))
                .collect(),
            files: declarations
                .iter()
                .enumerate()
                .flat_map(|(file, decls)| decls.iter().map(move |d| (d.name.as_str(), file)))
                .collect(),
            parsing: Cell::new(0),
        }
    }

    pub fn type_flags(&self, classes: &Classes, name: &str) -> Result<Option<u16>> {
        if let Some(&value) = self.flags.get(name) {
            Ok((value.flags & syntax::SYNTHETIC == 0).then_some(value.flags))
        } else if let Some(flags) = classes.local_member_flags(name) {
            Ok(Some(flags))
        } else {
            Ok(classes.find(name)?.map(|c| c.flags))
        }
    }

    pub fn inner_depth(&self, classes: &Classes, name: &str) -> Result<usize> {
        let mut name = name;
        let mut depth = 0;
        while let Some(decl) = self.flags.get(name) {
            let Some(owner) = decl
                .owner
                .as_deref()
                .filter(|_| decl.flags & syntax::STATIC == 0)
            else {
                return Ok(depth);
            };
            depth += 1;
            name = owner;
        }
        Ok(depth + classes.inner_type_depth(name)?)
    }

    pub fn package_type(
        &self,
        classes: &Classes,
        name: &str,
        mode: PackageLookup,
    ) -> Result<Option<u16>> {
        if let Some(d) = self.flags.get(name)
            && !classes.hidden_sources.contains(name)
        {
            Ok((d.owner.is_none() && d.flags & syntax::SYNTHETIC == 0).then_some(d.flags))
        } else {
            classes.package_type_flags(name, mode)
        }
    }

    /// javac's import phase completes no source class, so their supertypes contribute members
    /// only once the class completed with an earlier file.
    pub fn import_visible(&self, o: &str, n: &str, found: Option<String>) -> Option<String> {
        found.filter(|member| {
            member
                .strip_prefix(o)
                .and_then(|tail| tail.strip_prefix('$'))
                == Some(n)
                || self.files.get(o).is_none_or(|&f| f < self.parsing.get())
        })
    }
}
