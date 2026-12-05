use crate::{classpath::ModuleOptions, lint::Lint};
use std::process::ExitCode;

pub(crate) const CURRENT: u8 = 25;

pub(crate) struct VersionOptions<'a> {
    /// Highest release the emulated javac accepts: the version of the JDK in
    /// `JAVA_HOME`, capped at `CURRENT`, or `CURRENT` without a readable JDK.
    pub latest: u8,
    source: Option<(u8, &'a str)>,
    target: Option<(u8, &'a str)>,
    release: Option<u8>,
    pub preview: bool,
}

#[derive(Clone, Copy)]
pub(crate) struct Versions {
    pub implicit_levels: bool,
    pub source: u8,
    pub target: u8,
    pub release: Option<u8>,
    pub preview: bool,
    /// Release of the emulated javac; preview features belong to this release.
    pub latest: u8,
}

fn name(version: u8) -> String {
    if version <= 4 {
        format!("1.{version}")
    } else {
        version.to_string()
    }
}

impl<'a> VersionOptions<'a> {
    pub fn new(platform: Option<u8>) -> Self {
        Self {
            latest: platform.map_or(CURRENT, |v| v.clamp(8, CURRENT)),
            source: None,
            target: None,
            release: None,
            preview: false,
        }
    }

    pub fn set(&mut self, option: &str, value: &'a str) -> Result<(), String> {
        let number = value.strip_prefix("1.").unwrap_or(value);
        let version = number.parse::<u8>().ok().filter(|v| {
            (1..=self.latest).contains(v)
                && v.to_string() == number
                && (value == number && *v >= 5 || value != number && *v <= 10)
        });
        match option {
            "--release" => {
                self.release = Some(
                    version
                        .filter(|v| *v >= 8 && value == number)
                        .ok_or_else(|| format!("release version {value} not supported"))?,
                );
            }
            "-source" | "--source" => {
                self.source = Some((
                    version
                        .filter(|v| *v >= 2)
                        .ok_or_else(|| format!("invalid source release: {value}"))?,
                    value,
                ));
            }
            "-target" | "--target" => {
                self.target = Some((
                    version.ok_or_else(|| format!("invalid target release: {value}"))?,
                    value,
                ));
            }
            _ => unreachable!(),
        }
        Ok(())
    }

    pub fn release_conflicts(&self, system: bool) -> Option<ExitCode> {
        let mut conflict = false;
        for (option, present) in [
            ("--source", self.source.is_some()),
            ("--target", self.target.is_some()),
            ("--system", system),
        ] {
            if present {
                diagnosticln!("error: option {option} cannot be used together with --release");
                conflict = true;
            }
        }
        conflict.then(|| ExitCode::from(2))
    }

    pub fn resolve(
        &self,
        system: bool,
        from_provider: bool,
        modules: &ModuleOptions,
        raw: bool,
        lint: &mut Lint,
        messages: &mut Vec<String>,
    ) -> Result<Versions, ExitCode> {
        let invalid = ExitCode::from(2);
        if self.release.is_some()
            && let Some(code) = self.release_conflicts(system)
        {
            return Err(code);
        }
        let source = self
            .source
            .map(|s| s.0)
            .or(self.release)
            .unwrap_or(self.latest);
        let target = self
            .target
            .map(|t| t.0)
            .or(self.release)
            .unwrap_or(self.latest);
        let minimum = if source < 4 { 1 } else { source };
        if target < minimum {
            if !lint.quiet {
                let required = name(minimum);
                if let Some((_, s)) = self.source {
                    if raw {
                        messages.push(format!(
                            "- compiler.warn.source.target.conflict: {s}, {required}"
                        ));
                    } else {
                        messages.push(format!(
                            "warning: source release {s} requires target release {required}"
                        ));
                    }
                } else {
                    let t = self.target.unwrap().1;
                    if raw {
                        messages.push(format!(
                            "- compiler.warn.target.default.source.conflict: {t}, {required}"
                        ));
                    } else {
                        messages.push(format!(
                            "warning: target release {t} conflicts with default source release {required}"
                        ));
                    }
                }
            }
            return Err(invalid);
        }

        if self.preview {
            if self.source.is_none() && self.release.is_none() {
                messages.push(
                    if raw {
                        "- compiler.err.preview.without.source.or.release"
                    } else {
                        "error: --enable-preview must be used with either -source or --release"
                    }
                    .into(),
                );
                return Err(invalid);
            }
            let latest = self.latest;
            if source != latest {
                messages.push(if raw { format!("- compiler.err.preview.not.latest: {source}, {latest}") } else { format!("error: invalid source release {source} with --enable-preview\n  (preview language features are only supported for release {latest})") });
                return Err(invalid);
            }
        }
        let mut warning = |messages: &mut Vec<String>, key: &str, value: &str, text: &str| {
            if lint.quiet || !lint.enabled(crate::lint::Category::Options, true) {
                return;
            }
            if lint.expected.active() {
                lint.expected.report(Some(&format!("compiler.warn.{key}")));
            }
            if lint.warning_count < lint.warning_limit.0 {
                if raw {
                    if value.is_empty() {
                        messages.push(format!("- compiler.warn.{key}"));
                    } else {
                        messages.push(format!("- compiler.warn.{key}: {value}"));
                    }
                } else {
                    messages.push(format!("warning: [options] {text}"));
                }
            }
            lint.warning_count += 1;
        };
        if self.release.is_none()
            && !from_provider
            && source < self.latest
            && (source <= 8 || !system)
        {
            let (key, path) = if source <= 8 {
                ("source.no.bootclasspath", "bootstrap class path")
            } else {
                ("source.no.system.modules.path", "system modules path")
            };
            let s = name(source);
            if self.latest >= 24 {
                let path = if source <= 8 {
                    path
                } else {
                    "location of system modules"
                };
                let (detail, options) = match self.target {
                    Some(_) => (
                        format!("{key}.with.target: {s}, {target}"),
                        format!("-source {s} -target {target}"),
                    ),
                    None => (format!("{key}: {s}"), format!("-source {s}")),
                };
                warning(
                    messages,
                    key,
                    &format!("{s}, (compiler.misc.{detail})"),
                    &format!(
                        "{path} is not set in conjunction with -source {s}\n  not setting the {path} may lead to class files that cannot run on JDK {s}\n    --release {s} is recommended instead of {options} because it sets the {path} automatically"
                    ),
                );
            } else {
                warning(
                    messages,
                    key,
                    &s,
                    &format!("{path} not set in conjunction with -source {s}"),
                );
            }
        }
        let mut errors = false;
        for (option, version) in [("source", source), ("target", target)] {
            if version < 8 {
                let v = name(version);
                if raw {
                    messages.push(format!("- compiler.err.option.removed.{option}: {v}, 8"));
                } else {
                    let label = if option == "source" {
                        "Source"
                    } else {
                        "Target"
                    };
                    messages.push(format!(
                        "error: {label} option {v} is no longer supported. Use 8 or later."
                    ));
                }
                errors = true;
            } else if version == 8 {
                warning(
                    messages,
                    &format!("option.obsolete.{option}"),
                    "8",
                    &format!(
                        "{option} value 8 is obsolete and will be removed in a future release"
                    ),
                );
            }
        }
        if target < 9 {
            for (option, present) in [
                ("--module-source-path", modules.module_source_path.is_some()),
                ("--module-path", !modules.module_path.is_empty()),
                ("--system", system),
                ("--add-modules", !modules.roots.is_empty()),
                ("--add-exports", !modules.exports.is_empty()),
                ("--add-reads", !modules.reads.is_empty()),
            ] {
                if present {
                    let t = name(target);
                    if raw {
                        messages.push(format!(
                            "- compiler.err.option.not.allowed.with.target: {option}, {t}"
                        ));
                    } else {
                        messages.push(format!(
                            "error: option {option} not allowed with target {t}"
                        ));
                    }
                    errors = true;
                }
            }
        }
        if source == 8 || target == 8 {
            warning(
                messages,
                "option.obsolete.suppression",
                "",
                "To suppress warnings about obsolete options, use -Xlint:-options.",
            );
        }
        if errors {
            return Err(invalid);
        }
        if (self.release.is_some() || from_provider) && !modules.exports.is_empty() {
            messages.push("ravac: combining --release with --add-exports is unsupported".into());
            return Err(invalid);
        }
        Ok(Versions {
            implicit_levels: self.source.is_none()
                && self.target.is_none()
                && self.release.is_none(),
            source,
            target,
            release: self.release,
            preview: self.preview,
            latest: self.latest,
        })
    }
}
