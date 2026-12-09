use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Marker in javac's historical platform signatures (ct.sym).
pub(crate) const SIGNATURE_ANNOTATION: &str = "jdk/internal/PreviewFeature+Annotation";

pub(crate) fn reflective(
    classes: &crate::classpath::Classes<'_>,
    annotations: &[crate::annotation::Annotation],
    owner: &str,
) -> Option<bool> {
    let annotation = annotations
        .iter()
        .find(|a| a.name == SIGNATURE_ANNOTATION)?;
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
    if raw {
        format!("compiler.warn.is.preview.reflective: {symbol}")
    } else {
        format!(
            "warning: [preview] {symbol} is a reflective preview API and may be removed in a future release."
        )
    }
}

pub(crate) fn disabled_message(symbol: &str, raw: bool) -> String {
    if raw {
        format!("compiler.err.is.preview: {symbol}")
    } else {
        format!(
            "{symbol} is a preview API and is disabled by default.\n  (use --enable-preview to enable preview APIs)"
        )
    }
}

pub(super) fn historical_api(
    classes: &crate::classpath::Classes<'_>,
    annotations: &[crate::annotation::Annotation],
    owner: &str,
    offset: Option<usize>,
    symbol: impl FnOnce() -> String,
) {
    let Some(offset) = offset else { return };
    match reflective(classes, annotations, owner) {
        Some(true) => classes.warnings.borrow_mut().push(super::Warning {
            offset,
            kind: super::WarningKind::ReflectivePreview(symbol()),
        }),
        Some(false) => classes.preview_errors.borrow_mut().push((offset, symbol())),
        None => {}
    }
}

#[derive(Clone, Default)]
pub(crate) struct Diagnostics {
    pub warnings: Vec<String>,
    /// Errors reported before `warnings`, from member declarations entered before the warnings.
    pub leading_errors: usize,
    reported: BTreeSet<PathBuf>,
    deferred: BTreeSet<PathBuf>,
    verbose: bool,
    /// Java SE release whose preview features are enabled.
    pub version: u8,
    pub historical: bool,
}

impl Diagnostics {
    pub fn record(&mut self, path: &Path, visible: bool, verbose: bool) {
        self.verbose = verbose;
        if visible {
            self.reported.insert(path.into());
        } else {
            self.deferred.insert(path.into());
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
        if raw {
            let version = if additional || self.historical {
                self.version.to_string()
            } else {
                "DEFAULT".into()
            };
            if multiple {
                diagnosticln!("- compiler.note.preview.plural{suffix}: {version}");
            } else {
                diagnosticln!(
                    "- compiler.note.preview.filename{suffix}: {}, {version}",
                    first.file_name().unwrap_or_default().to_string_lossy()
                );
            }
        } else {
            let subject = if multiple {
                "Some input files".into()
            } else {
                first.display().to_string()
            };
            let verb = match (multiple, additional) {
                (true, true) => "have additional uses of",
                (false, true) => "has additional uses of",
                (true, false) => "use",
                (false, false) => "uses",
            };
            diagnosticln!(
                "Note: {subject} {verb} preview features of Java SE {}.",
                self.version
            );
        }
        if !self.verbose {
            expected.report(Some("compiler.note.preview.recompile"));
            diagnosticln!(
                "{}",
                if raw {
                    "- compiler.note.preview.recompile"
                } else {
                    "Note: Recompile with -Xlint:preview for details."
                }
            );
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
        } else {
            let (prefix, hint) = if enabled {
                ("warning: [preview]", "")
            } else {
                (
                    "error:",
                    "\n  (use --enable-preview to allow loading of class files which contain preview features)",
                )
            };
            format!(
                "{prefix} class file for {} uses preview features of Java SE {}.{hint}",
                self.full, self.version
            )
        }
    }
}

impl super::Lint {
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
            if !enabled {
                let message = if raw {
                    format!(
                        "compiler.err.preview.feature.disabled.plural: (compiler.misc.feature.{key})"
                    )
                } else {
                    format!("{label} are a preview feature and are disabled by default.")
                };
                let mut entry = locate(pos, message);
                if self.expected.active() {
                    entry.2.key = Some("compiler.err.preview.feature.disabled.plural".into());
                }
                errors.push(entry);
                continue;
            }
            let visible = verbose && self.warning_count < self.warning_limit.0;
            if visible {
                let message = if raw {
                    format!(
                        "compiler.warn.preview.feature.use.plural: (compiler.misc.feature.{key})"
                    )
                } else {
                    format!(
                        "warning: [preview] {label} are a preview feature and may be removed in a future release."
                    )
                };
                self.expected
                    .report(Some("compiler.warn.preview.feature.use.plural"));
                self.preview.warnings.push(locate(pos, message).2.text);
                self.warning_count += 1;
            }
            self.preview.record(path, visible, verbose);
        }
    }
}
