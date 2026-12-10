//! Steps of one compilation round: headers, parsing, Enter, the body loop and the report.

pub mod bodies;
pub mod enter;
pub mod headers;
pub mod parse;
pub mod report;
pub mod write;

use crate::classpath::{Classes, Libraries};
use crate::diagnostics::{self, layout::Layout};
use crate::hash::{HashMap, HashSet};
use crate::lint::{Lint, Located};
use crate::syntax::{self, Declaration, PackageLookup, Result, unicode::Translated};
use crate::{class_names, module};
use std::cell::Cell;
use std::path::{Path, PathBuf};

/// Inputs fixed for one compilation round.
#[derive(Clone, Copy)]
pub struct Session<'a> {
    pub inputs: &'a [PathBuf],
    pub texts: &'a [Translated],
    pub binary: &'a Libraries,
    pub dest: &'a Path,
    pub emit_count: usize,
    pub draw_diagnostics: bool,
    /// Declarations Enter skips because an earlier one has the name.
    pub duplicates: &'a [class_names::Duplicate],
    pub module: Option<&'a module::Compilation<'a>>,
    pub defer_allowed: bool,
}

impl<'a> Session<'a> {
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
        if draw_diagnostics || lint.formatter.is_some() {
            let default = diagnostics::names::FormatterOptions::default();
            let formatter = lint.formatter.as_ref().unwrap_or(&default);
            libraries.where_clauses = formatter.where_clauses && draw_diagnostics;
            libraries.disambiguate_tvars = formatter.disambiguate_tvars && draw_diagnostics;
            libraries.simple_names = Some(Box::new(
                diagnostics::names::SimpleNames::new(formatter.simple_names).into(),
            ));
        }
        libraries.compact_method_diagnostics =
            lint.compact_diagnostics.unwrap_or(!draw_diagnostics);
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
            layout: lint.layout.clone().filter(|_| !session.draw_diagnostics),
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

    pub fn at(&self, file: usize, offset: usize, msg: String) -> Located {
        let key = (self.track_keys && self.draw_diagnostics)
            .then(|| diagnostics::keys::Message::raw_key(&msg))
            .flatten()
            .map(Into::into);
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
        if let Some(d) = self.flags.get(name) {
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
