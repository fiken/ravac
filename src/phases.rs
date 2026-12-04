mod schedule;
use crate::syntax::Result;
pub(crate) use schedule::{Policy, Schedule};

#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Phase {
    #[default]
    Init,
    Process,
    Attr,
    Flow,
    TransTypes,
    Lower,
    Generate,
}

#[derive(Clone, Copy)]
pub struct StopPolicy {
    at: Option<Phase>,
    if_error: Phase,
    if_ok: Phase,
}

impl Default for StopPolicy {
    fn default() -> Self {
        Self {
            at: None,
            if_error: Phase::Init,
            if_ok: Phase::Generate,
        }
    }
}

impl StopPolicy {
    pub fn set(&mut self, option: &str) -> Result<()> {
        let (key, value) = option
            .split_once('=')
            .ok_or_else(|| format!("expected phase in {option}"))?;
        let phase = match value {
            "INIT" => Phase::Init,
            "PROCESS" => Phase::Process,
            "ATTR" => Phase::Attr,
            "FLOW" => Phase::Flow,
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

    pub fn attributes_after_error(self) -> bool {
        self.at.is_none_or(|at| at >= Phase::Attr)
    }

    pub fn defer_flow(self) -> bool {
        self.if_ok < Phase::Flow || self.allows(Phase::Flow, true)
    }
}
