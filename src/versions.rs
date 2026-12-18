use crate::{classpath::ModuleOptions, lint::Lint};
use std::process::ExitCode;
use crate::messages::{self, frag, msg};
use std::fmt::Display;

pub(crate) const CURRENT: u8 = 25;

pub(crate) fn jdk21_update(compiler: u8, since: u16) -> bool {
    static UPDATE: std::sync::OnceLock<u16> = std::sync::OnceLock::new();
    compiler == 21 && *UPDATE.get_or_init(|| {
        let version = std::env::var_os("JAVA_HOME")
            .and_then(|home| crate::classpath::platform_full_version(std::path::Path::new(&home)));
        version.as_deref()
            .and_then(|s| s.strip_prefix("21.0."))
            .and_then(|s| s.split(['.', '-', '+']).next()?.parse().ok())
            .unwrap_or(0)
    }) >= since
}

pub(crate) struct VersionOptions<'a> {
    /// Highest release the emulated javac accepts: the version of the JDK in
    /// `JAVA_HOME`, capped at `CURRENT`, or `CURRENT` without a readable JDK.
    pub latest: u8,
    source: Option<(u8, &'a str)>,
    target: Option<(u8, &'a str)>,
    release: Option<u8>,
    /// `--release` was given, but a bad option value kept javac from applying it.
    pub unapplied_release: bool,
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
            unapplied_release: false,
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
                        .ok_or_else(|| msg!("compiler.err.unsupported.release.version", value))?,
                );
            }
            "-source" | "--source" => {
                self.source = Some((
                    version
                        .filter(|v| *v >= 2)
                        .ok_or_else(|| msg!("compiler.err.invalid.source", value))?,
                    value,
                ));
            }
            "-target" | "--target" => {
                self.target = Some((
                    version.ok_or_else(|| msg!("compiler.err.invalid.target", value))?,
                    value,
                ));
            }
            _ => unreachable!(),
        }
        Ok(())
    }

    /// Reports the options `--release` excludes, like javac's `handleReleaseOptions`.
    pub fn release_conflicts(&self, system: bool, modules: &ModuleOptions) -> bool {
        let mut conflict = false;
        for (option, present) in [
            ("--boot-class-path", modules.boot_path_pos.is_some()),
            ("-Xbootclasspath:", modules.xboot_path_pos.is_some()),
            ("--source", self.source.is_some()),
            ("--target", self.target.is_some()),
            ("--system", system),
            ("--upgrade-module-path", !modules.upgrade_path.is_empty()),
        ] {
            if present {
                let key = "compiler.err.release.bootclasspath.conflict";
                diagnosticln!("{}", messages::error_line(false, key, &[&option]));
                conflict = true;
            }
        }
        conflict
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
            let chosen = self.target.unwrap().1;
            if self.latest >= 22 {
                let default = self.latest.to_string();
                let (key, release) = match self.source {
                    Some((_, s)) => ("compiler.err.source.target.conflict", s),
                    None => ("compiler.err.target.default.source.conflict", default.as_str()),
                };
                messages.push(messages::error_line(raw, key, &[&release, &chosen]));
            } else if !lint.quiet {
                let required = name(minimum);
                let (key, release) = match self.source {
                    Some((_, s)) => ("compiler.warn.source.target.conflict", s),
                    None => ("compiler.warn.target.default.source.conflict", chosen),
                };
                messages.push(messages::warning_line(raw, None, key, &[&release, &required]));
            }
            return Err(invalid);
        }

        if self.preview {
            if self.source.is_none() && self.release.is_none() {
                let key = "compiler.err.preview.without.source.or.release";
                messages.push(messages::error_line(raw, key, &[]));
                return Err(invalid);
            }
            let latest = self.latest;
            if source != latest {
                let key = "compiler.err.preview.not.latest";
                let chosen = self.source.map_or(source.to_string(), |s| s.1.to_owned());
                messages.push(messages::error_line(raw, key, &[&chosen, &latest]));
                return Err(invalid);
            }
        }
        let mut warning = |messages: &mut Vec<String>, key: &str, args: &[&dyn Display]| {
            if lint.quiet || !lint.enabled(crate::lint::Category::Options, true) {
                return;
            }
            if lint.expected.active() {
                lint.expected.report(Some(&format!("compiler.warn.{key}")));
            }
            if lint.warning_count < lint.warning_limit.0 {
                let key = format!("compiler.warn.{key}");
                messages.push(messages::warning_line(raw, Some("options"), &key, args));
            }
            lint.warning_count += 1;
        };
        if self.release.is_none()
            && !self.unapplied_release
            && !from_provider
            && source < self.latest
            && if source <= 8 { !modules.explicit_boot_path() } else { !system }
        {
            let key = if source <= 8 {
                "source.no.bootclasspath"
            } else {
                "source.no.system.modules.path"
            };
            let s = name(source);
            if self.latest >= 22 {
                let detail = match self.target {
                    Some((_, target)) => {
                        frag!(raw, &format!("compiler.misc.{key}.with.target"), s, target)
                    }
                    None => frag!(raw, &format!("compiler.misc.{key}"), s),
                };
                warning(messages, key, &[&s, &detail]);
            } else {
                warning(messages, key, &[&s]);
            }
        }
        let mut errors = false;
        for (option, version) in [("source", source), ("target", target)] {
            if version < 8 {
                let key = format!("compiler.err.option.removed.{option}");
                messages.push(messages::error_line(raw, &key, &[&name(version), &8]));
                errors = true;
            } else if version == 8 {
                warning(messages, &format!("option.obsolete.{option}"), &[&8]);
            }
        }
        if target < 9 {
            for (option, present) in [
                ("--module-source-path", modules.module_source_path.is_some()),
                ("--module-path", !modules.module_path.is_empty()),
                ("--upgrade-module-path", !modules.upgrade_path.is_empty()),
                ("--system", system),
                ("--add-modules", !modules.roots.is_empty()),
                ("--limit-modules", modules.limit.is_some()),
                ("--add-exports", !modules.exports.is_empty()),
                ("--add-reads", !modules.reads.is_empty()),
            ] {
                if present {
                    let key = "compiler.err.option.not.allowed.with.target";
                    messages.push(messages::error_line(raw, key, &[&option, &name(target)]));
                    errors = true;
                }
            }
        } else {
            for (option, pos) in [
                ("--boot-class-path", modules.boot_path_pos),
                ("-Xbootclasspath:", modules.xboot_path_pos),
            ] {
                if pos.is_some() {
                    let key = "compiler.err.option.not.allowed.with.target";
                    messages.push(messages::error_line(raw, key, &[&option, &name(target)]));
                    errors = true;
                }
            }
        }
        if source == 8 || target == 8 {
            warning(messages, "option.obsolete.suppression", &[]);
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

