//! Lintvarsler som et fork-barn sender til forelderen. Bare varianter uten typer kan sendes;
//! andre gjør filen skitten.

use super::{Warning, WarningKind};

#[derive(Default)]
pub(crate) struct Writer(Vec<u8>);

impl Writer {
    fn number(&mut self, value: usize) {
        self.0.extend((value as u64).to_le_bytes());
    }

    pub(super) fn option(&mut self, value: Option<usize>) {
        self.number(value.map_or(0, |v| v + 1));
    }

    pub(super) fn flag(&mut self, value: bool) {
        self.0.push(u8::from(value));
    }

    pub(super) fn text(&mut self, value: &str) {
        self.number(value.len());
        self.0.extend(value.as_bytes());
    }
}

pub(crate) struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn number(&mut self) -> Option<usize> {
        let (head, rest) = self.0.split_first_chunk::<8>()?;
        self.0 = rest;
        usize::try_from(u64::from_le_bytes(*head)).ok()
    }

    pub(super) fn option(&mut self) -> Option<Option<usize>> {
        Some(self.number()?.checked_sub(1))
    }

    fn byte(&mut self) -> Option<u8> {
        let (&head, rest) = self.0.split_first()?;
        self.0 = rest;
        Some(head)
    }

    pub(super) fn flag(&mut self) -> Option<bool> {
        Some(self.byte()? != 0)
    }

    pub(super) fn text(&mut self) -> Option<String> {
        let len = self.number()?;
        if len > self.0.len() {
            return None;
        }
        let (head, rest) = self.0.split_at(len);
        self.0 = rest;
        String::from_utf8(head.to_vec()).ok()
    }
}

/// `unchecked_notes`: unchecked er av, så slike varsler gir bare notatet og sendes uten typer.
pub(crate) fn encode(events: &[Warning], unchecked_notes: bool) -> Option<Vec<u8>> {
    let mut out = Writer::default();
    for event in events {
        out.number(event.offset);
        let (tag, value) = match &event.kind {
            WarningKind::Cast(..)
            | WarningKind::Assignment(..)
            | WarningKind::Array(..)
            | WarningKind::RawCall { .. }
            | WarningKind::UncheckedCall { .. }
                if unchecked_notes =>
            {
                (15, Some(event.offset))
            }
            WarningKind::Override {
                scope,
                varargs: false,
                ..
            } if unchecked_notes => (15, Some(*scope)),
            WarningKind::UncheckedNote(scope) => (15, Some(*scope)),
            WarningKind::Deprecated(usage) => {
                out.0.push(0);
                usage.encode(&mut out);
                continue;
            }
            WarningKind::DanglingDocComment(scope) => (1, Some(*scope)),
            WarningKind::MissingDeprecatedAnnotation(end) => (2, Some(*end)),
            WarningKind::ExplicitClose => (3, None),
            WarningKind::EmptyIf => (4, None),
            WarningKind::Fallthrough => (5, None),
            WarningKind::AbruptFinally => (6, None),
            WarningKind::DivisionByZero => (7, None),
            WarningKind::Synchronization => (8, None),
            WarningKind::YieldReference => (9, None),
            WarningKind::ExtraneousSemicolon => (10, None),
            WarningKind::Strictfp => (11, None),
            WarningKind::PotentialLambda => (12, None),
            WarningKind::RedundantDiamond => (13, None),
            WarningKind::RedundantLocalType => (14, None),
            _ => return None,
        };
        out.0.push(tag);
        if let Some(value) = value {
            out.number(value);
        }
    }
    Some(out.0)
}

pub(crate) fn decode(bytes: &[u8]) -> Option<Vec<Warning>> {
    let mut input = Reader(bytes);
    let mut events = Vec::new();
    while !input.0.is_empty() {
        let offset = input.number()?;
        let kind = match input.byte()? {
            0 => WarningKind::Deprecated(super::api::Deprecation::decode(&mut input)?),
            1 => WarningKind::DanglingDocComment(input.number()?),
            2 => WarningKind::MissingDeprecatedAnnotation(input.number()?),
            3 => WarningKind::ExplicitClose,
            4 => WarningKind::EmptyIf,
            5 => WarningKind::Fallthrough,
            6 => WarningKind::AbruptFinally,
            7 => WarningKind::DivisionByZero,
            8 => WarningKind::Synchronization,
            9 => WarningKind::YieldReference,
            10 => WarningKind::ExtraneousSemicolon,
            11 => WarningKind::Strictfp,
            12 => WarningKind::PotentialLambda,
            13 => WarningKind::RedundantDiamond,
            14 => WarningKind::RedundantLocalType,
            15 => WarningKind::UncheckedNote(input.number()?),
            _ => return None,
        };
        events.push(Warning { offset, kind });
    }
    Some(events)
}
