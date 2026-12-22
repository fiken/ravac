mod flow_order;
mod schedule;
use crate::syntax::Result;
pub(crate) use schedule::{Policy, Recorded, RecordedModule, Schedule, publish_modules};

#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Phase {
    #[default]
    Init,
    Process,
    Attr,
    Flow,
    Warn,
    TransTypes,
    Lower,
    Generate,
}

#[derive(Clone, Copy)]
pub struct StopPolicy {
    pub(crate) warning_phase: Phase,
    at: Option<Phase>,
    if_error: Phase,
    if_ok: Phase,
}

impl StopPolicy {
    pub fn new(compiler_level: u8) -> Self {
        Self {
            warning_phase: if compiler_level >= 25 {
                Phase::Warn
            } else {
                Phase::Flow
            },
            at: None,
            if_error: Phase::Init,
            if_ok: Phase::Generate,
        }
    }

    pub fn set(&mut self, option: &str) -> Result<()> {
        let (key, value) = option
            .split_once('=')
            .ok_or_else(|| format!("expected phase in {option}"))?;
        let phase = match value {
            "INIT" => Phase::Init,
            "PROCESS" => Phase::Process,
            "ATTR" => Phase::Attr,
            "FLOW" => Phase::Flow,
            "WARN" if self.warning_phase == Phase::Warn => Phase::Warn,
            "TRANSTYPES" => Phase::TransTypes,
            "LOWER" => Phase::Lower,
            "GENERATE" => Phase::Generate,
            _ => return Err(format!("unsupported compiler phase '{value}'")),
        };
        match key {
            "at" => self.at = Some(phase),
            "ifError" => self.if_error = phase,
            "ifNoError" if phase >= Phase::Attr => self.if_ok = phase,
            _ => return Err(format!("unsupported stop policy '{option}'")),
        }
        Ok(())
    }

    pub fn allows(self, phase: Phase, errors: bool) -> bool {
        let limit = if errors {
            self.at.unwrap_or(self.if_error)
        } else {
            self.if_ok
        };
        phase <= limit
    }

    /// Stops a compilation without errors where one with errors stops, and before it writes
    /// classes. javac has then reported an error outside the sources.
    pub fn fail(&mut self) {
        let limit = self.at.unwrap_or(self.if_error);
        self.if_ok = self.if_ok.min(limit.clamp(Phase::Attr, Phase::Lower));
    }

    pub fn attributes_after_error(self) -> bool {
        self.at.is_none_or(|at| at >= Phase::Attr)
    }

    pub fn stops_at_warn(self) -> bool {
        self.at.unwrap_or(self.if_error) == Phase::Warn || self.if_ok == Phase::Warn
    }

    pub fn defer_flow(self) -> bool {
        self.if_ok < Phase::Flow || self.allows(Phase::Flow, true)
    }
}
