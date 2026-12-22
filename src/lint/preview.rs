use crate::messages::{self, diag, frag};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Marker in javac's historical platform signatures (ct.sym).
pub(crate) const SIGNATURE_ANNOTATION: &str = "jdk/internal/PreviewFeature+Annotation";

pub(crate) const PREVIEW_ANNOTATION: &str = "jdk/internal/javac/PreviewFeature";

pub(crate) fn reflective(
    classes: &crate::classpath::Classes<'_>,
    annotations: &[crate::annotation::Annotation],
    owner: &str,
) -> Option<bool> {
    api_marker(classes, annotations, owner, false)
}

pub(super) fn api_marker(
    classes: &crate::classpath::Classes<'_>,
    annotations: &[crate::annotation::Annotation],
    owner: &str,
    include_enabled: bool,
) -> Option<bool> {
    let annotation = annotations.iter().find(|a| {
        a.name == SIGNATURE_ANNOTATION
            || a.name == PREVIEW_ANNOTATION && a.offset.is_none() && (include_enabled || !classes.preview)
    })?;
    if classes
        .system_modules()
        .is_ok_and(|m| m.participates_in_preview(owner))
    {
        return None;
    }
    Some(
        annotation
            .values
            .iter()
            .any(|(k, v)| k == "reflective" && matches!(v, crate::annotation::Value::Bool(true))),
    )
}

pub(crate) fn reflective_message(symbol: &str, raw: bool) -> String {
    super::warn(raw, Some("preview"), "compiler.warn.is.preview.reflective", &[&symbol])
}

pub(crate) fn disabled_message(symbol: &str, raw: bool) -> String {
    diag!(raw, "compiler.err.is.preview", symbol)
}

pub(super) fn historical_api(
    classes: &crate::classpath::Classes<'_>,
    annotations: &[crate::annotation::Annotation],
    owner: &str,
    offset: Option<usize>,
    symbol: impl FnOnce() -> String,
) {
    let Some(offset) = offset else { return };
    match api_marker(classes, annotations, owner, true) {
        Some(true) => classes.warnings.borrow_mut().push(super::Warning {
            offset,
            kind: super::WarningKind::ReflectivePreview(symbol(), false),
        }),
        Some(false) if classes.preview => classes.warnings.borrow_mut().push(super::Warning {
            offset,
            kind: super::WarningKind::PreviewApi(symbol(), false),
        }),
        Some(false) => classes.preview_errors.borrow_mut().push((offset, symbol())),
        None => {}
    }
}

/// `historical_api` for a class, which the warning names when it is printed.
pub(super) fn historical_class(
    classes: &crate::classpath::Classes<'_>,
    class: &crate::syntax::Class,
    offset: Option<usize>,
) {
    let Some(offset) = offset else { return };
    match api_marker(classes, &class.annotations, &class.name, true) {
        Some(true) => classes.warnings.borrow_mut().push(super::Warning {
            offset,
            kind: super::WarningKind::ReflectivePreview(class.name.clone(), true),
        }),
        Some(false) if classes.preview => classes.warnings.borrow_mut().push(super::Warning {
            offset,
            kind: super::WarningKind::PreviewApi(class.name.clone(), true),
        }),
        Some(false) => {
            let symbol = classes.qualified_name(&class.name);
            classes.preview_errors.borrow_mut().push((offset, symbol));
        }
        None => {}
    }
}

#[derive(Clone, Default)]
pub(crate) struct Diagnostics {
    pub warnings: Vec<String>,
    /// Errors reported before `warnings`, from member declarations entered before the warnings.
    pub leading_errors: usize,
    /// Parser and import warnings, each with the number of errors preceding it.
    pub imports: Vec<(usize, String)>,
    /// Enter errors javac reports while it completes classes: after it enters them all, and
    /// before it attributes annotations and bodies. It resolves a file's imports in between.
    pub completion_errors: (usize, usize),
    reported: BTreeSet<PathBuf>,
    deferred: BTreeSet<PathBuf>,
    verbose: bool,
    /// Java SE release whose preview features are enabled.
    pub version: u8,
    pub historical: bool,
}

impl Diagnostics {
    /// Adds the files of another module.
    pub fn append(&mut self, other: Self) {
        self.reported.extend(other.reported);
        self.deferred.extend(other.deferred);
        self.verbose |= other.verbose;
        self.historical |= other.historical;
        self.version = other.version;
    }

    pub fn record(&mut self, path: &Path, visible: bool, verbose: bool) {
        self.verbose = verbose;
        if visible {
            self.reported.insert(path.into());
        } else {
            self.deferred.insert(path.into());
        }
    }

    /// Prints the parser and import warnings that precede the error at index `errors`.
    pub fn flush_imports(&mut self, errors: usize) {
        let ready = self.imports.partition_point(|(slot, _)| *slot <= errors);
        for (_, warning) in self.imports.drain(..ready) {
            diagnosticln!("{warning}");
        }
    }

    pub fn flush_warnings(&mut self) {
        for warning in self.warnings.drain(..) {
            diagnosticln!("{warning}");
        }
    }

    pub fn print_notes(&self, raw: bool, expected: &crate::diagnostics::keys::ExpectedKeys) {
        let Some(first) = self.deferred.first() else {
            return;
        };
        let multiple = self.deferred.len() > 1;
        let additional = self.verbose && (multiple || self.reported.contains(first));
        let suffix = if additional { ".additional" } else { "" };
        if expected.active() {
            let subject = if multiple { "plural" } else { "filename" };
            expected.report(Some(&format!("compiler.note.preview.{subject}{suffix}")));
        }
        let version = if raw && !additional && !self.historical {
            "DEFAULT".into()
        } else {
            self.version.to_string()
        };
        let file = if raw {
            first.file_name().unwrap_or_default().to_string_lossy()
        } else {
            first.as_os_str().to_string_lossy()
        };
        let subject = if multiple { "plural" } else { "filename" };
        let args: &[&dyn std::fmt::Display] = if multiple {
            &[&version]
        } else {
            &[&file, &version]
        };
        let key = format!("compiler.note.preview.{subject}{suffix}");
        diagnosticln!("{}", super::note(raw, &key, args));
        if !self.verbose {
            expected.report(Some("compiler.note.preview.recompile"));
            diagnosticln!("{}", super::note(raw, "compiler.note.preview.recompile", &[]));
        }
    }
}

pub(crate) struct ClassFile {
    pub name: String,
    pub full: String,
    pub version: u16,
}

impl ClassFile {
    pub fn message(&self, enabled: bool, raw: bool) -> String {
        if raw {
            let key = if enabled {
                "warn.preview.feature.use"
            } else {
                "err.preview.feature.disabled"
            };
            let name = self.name.rsplit('/').next().unwrap();
            format!("- compiler.{key}.classfile: {name}, {}", self.version)
        } else if enabled {
            let key = "compiler.warn.preview.feature.use.classfile";
            super::warn(false, Some("preview"), key, &[&self.full, &self.version])
        } else {
            let key = "compiler.err.preview.feature.disabled.classfile";
            messages::prefixed(false, "error: ", key, &[&self.full, &self.version])
        }
    }
}

impl super::Lint {
    // Header types are resolved before any top-level class is generated.
    // A use in a body affects the current and later compilation batches.
    pub(crate) fn preview_api_uses(
        &mut self,
        sources: &mut [super::SourceWarnings],
        classes: &crate::classpath::Classes<'_>,
        paths: &[PathBuf],
        raw: bool,
        locate: impl Fn(usize, usize, String) -> super::Located,
    ) {
        let verbose = self.enabled(super::Category::Preview, false);
        let mut marked = classes.preview_uses.borrow_mut();
        for (file, source) in sources.iter_mut().enumerate() {
            let mut headers: Vec<_> = source.events.extract_if(.., |event| {
                if !matches!(event.kind, super::WarningKind::PreviewApi(..)) { return false; }
                let pos = event.offset;
                let header = !source.top_levels.iter().any(|(_, span)| span.contains(&pos))
                    || source.deferred_type_uses.iter().any(|d| !d.in_body && d.contains(pos));
                for (name, span) in &source.top_levels {
                    if header || span.contains(&event.offset) { marked.insert(name.clone()); }
                }
                // JDK 25 reports member types at Enter, before local suppressions.
                header && classes.compiler_level >= 25
            }).collect();
            headers.sort_by_key(|e| e.offset);
            headers.dedup_by_key(|e| e.offset);
            for event in headers {
                let visible = verbose && self.warning_count < self.warning_limit.0;
                self.preview.record(&paths[file], visible, verbose);
                if visible && let Some(message) = event.kind.message(classes, raw) {
                    self.expected.report(Some("compiler.warn.is.preview"));
                    let slot = self.preview.imports.last().map_or(0, |(slot, _)| *slot);
                    self.preview.imports.push((slot, locate(file, event.offset, message).2.text));
                    self.warning_count += 1;
                }
            }
        }
    }

    pub(crate) fn report_reflective_preview(
        &mut self,
        path: &Path,
        source_level: u8,
        within_limit: bool,
    ) -> bool {
        let verbose = self.enabled(super::Category::Preview, true);
        let visible = verbose && within_limit;
        self.preview.version = source_level;
        self.preview.historical = true;
        self.preview.record(path, visible, verbose);
        visible
    }

    pub fn preview_features(
        &mut self,
        path: &Path,
        enabled: bool,
        raw: bool,
        sites: [&[usize]; 3],
        locate: impl Fn(usize, String) -> super::Located,
        errors: &mut Vec<super::Located>,
    ) {
        let verbose = self.enabled(super::Category::Preview, false);
        let mut events = Vec::new();
        for (positions, (key, label)) in sites.into_iter().zip([
            ("unnamed.classes", "unnamed classes"),
            ("unnamed.variables", "unnamed variables"),
            ("string.templates", "string templates"),
        ]) {
            for &offset in positions {
                events.push((offset, key, label));
                if !enabled {
                    break;
                }
            }
        }
        events.sort_unstable_by_key(|e| e.0);
        for (pos, key, label) in events {
            let key = format!("compiler.misc.feature.{key}");
            // JDK 25 dropped the names of features it no longer previews.
            let feature = if raw || messages::exists(&key) {
                frag!(raw, &key)
            } else {
                label.to_owned()
            };
            if !enabled {
                let message = diag!(raw, "compiler.err.preview.feature.disabled.plural", feature);
                let mut entry = locate(pos, message);
                if self.expected.active() {
                    entry.2.key = Some("compiler.err.preview.feature.disabled.plural".into());
                }
                errors.push(entry);
                continue;
            }
            let visible = verbose && self.warning_count < self.warning_limit.0;
            if visible {
                let key = "compiler.warn.preview.feature.use.plural";
                let message = super::warn(raw, Some("preview"), key, &[&feature]);
                self.expected
                    .report(Some("compiler.warn.preview.feature.use.plural"));
                self.preview.warnings.push(locate(pos, message).2.text);
                self.warning_count += 1;
            }
            self.preview.record(path, visible, verbose);
        }
    }
}
