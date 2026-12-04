use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

#[derive(Clone, Default)]
pub(crate) struct Diagnostics {
    pub warnings: Vec<String>,
    reported: BTreeSet<PathBuf>,
    deferred: BTreeSet<PathBuf>,
    verbose: bool,
    /// Java SE release whose preview features are enabled.
    pub version: u8,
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
            eprintln!("{warning}");
        }
    }

    pub fn print_notes(&self, raw: bool) {
        let Some(first) = self.deferred.first() else {
            return;
        };
        let multiple = self.deferred.len() > 1;
        let additional = self.verbose && (multiple || self.reported.contains(first));
        if raw {
            let suffix = if additional { ".additional" } else { "" };
            let version = if additional {
                self.version.to_string()
            } else {
                "DEFAULT".into()
            };
            if multiple {
                eprintln!("- compiler.note.preview.plural{suffix}: {version}");
            } else {
                eprintln!(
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
            eprintln!(
                "Note: {subject} {verb} preview features of Java SE {}.",
                self.version
            );
        }
        if !self.verbose {
            eprintln!(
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
                errors.push(locate(pos, message));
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
                self.preview.warnings.push(locate(pos, message).2);
                self.warning_count += 1;
            }
            self.preview.record(path, visible, verbose);
        }
    }
}
