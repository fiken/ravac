//! Lint warnings sent from child to parent. Variants with types are sent as printed unchecked
//! warnings or not at all, which marks the file dirty.

use super::{RawOrder, Warning, WarningKind};

#[derive(Default)]
pub(crate) struct Writer(pub(super) Vec<u8>);

impl Writer {
    pub(super) fn number(&mut self, value: usize) {
        self.0.extend((value as u64).to_le_bytes());
    }

    pub(super) fn option(&mut self, value: Option<usize>) {
        self.flag(value.is_some());
        if let Some(value) = value {
            self.number(value);
        }
    }

    pub(super) fn flag(&mut self, value: bool) {
        self.0.push(u8::from(value));
    }

    pub(super) fn text(&mut self, value: &str) {
        self.number(value.len());
        self.0.extend(value.as_bytes());
    }
}

pub(crate) struct Reader<'a>(pub(super) &'a [u8]);

impl Reader<'_> {
    pub(super) fn number(&mut self) -> Option<usize> {
        let (head, rest) = self.0.split_first_chunk::<8>()?;
        self.0 = rest;
        usize::try_from(u64::from_le_bytes(*head)).ok()
    }

    pub(super) fn option(&mut self) -> Option<Option<usize>> {
        Some(if self.flag()? { Some(self.number()?) } else { None })
    }

    pub(super) fn byte(&mut self) -> Option<u8> {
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

/// With `unchecked_notes`, unchecked warnings only produce the note and are sent without types.
pub(crate) fn encode(
    events: &[Warning],
    unchecked_notes: bool,
    raw_order: &RawOrder,
    classes: &crate::classpath::Classes<'_>,
) -> Option<Vec<u8>> {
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
            WarningKind::Cast(..)
            | WarningKind::Assignment(..)
            | WarningKind::Array(..)
            | WarningKind::RawCall { .. }
            | WarningKind::UncheckedCall { .. }
            | WarningKind::Varargs(..)
            | WarningKind::RawField { .. } => {
                let rendered = event.render_unchecked(classes)?;
                out.0.push(18);
                out.text(&rendered.text);
                out.number(rendered.order.0);
                out.number(rendered.order.1);
                out.number(rendered.order.2);
                out.number(rendered.scope);
                out.flag(rendered.before_errors);
                continue;
            }
            WarningKind::RawType(name, annotations) if annotations.is_empty() => {
                out.0.push(17);
                out.text(name);
                out.option(raw_order.get(&event.offset).copied());
                continue;
            }
            WarningKind::UnsafeVarargsUse(name) => {
                out.0.push(19);
                out.text(name);
                continue;
            }
            WarningKind::Proprietary(usage) => {
                out.0.push(21);
                usage.encode(&mut out);
                continue;
            }
            WarningKind::RedundantSafeVarargs(ty) => {
                out.0.push(20);
                let names = event.kind.names(classes);
                out.text(
                    &crate::diagnostics::TypePrinter::new(classes)
                        .names(&names)
                        .print(ty),
                );
                continue;
            }
            WarningKind::Serial(diagnostic) => {
                out.0.push(16);
                diagnostic.encode(&mut out);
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

pub(crate) fn decode(bytes: &[u8], raw_order: &mut RawOrder) -> Option<Vec<Warning>> {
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
            16 => WarningKind::Serial(super::serial::Diagnostic::decode(&mut input)?),
            17 => {
                let name = input.text()?;
                if let Some(anchor) = input.option()? {
                    raw_order.insert(offset, anchor);
                }
                WarningKind::RawType(name, Vec::new())
            }
            18 => WarningKind::Unchecked(Box::new(super::RenderedUnchecked {
                text: input.text()?,
                order: (input.number()?, input.number()?, input.number()?),
                scope: input.number()?,
                before_errors: input.flag()?,
            })),
            19 => WarningKind::UnsafeVarargsUse(input.text()?),
            20 => WarningKind::PrintedSafeVarargs(input.text()?),
            21 => WarningKind::Proprietary(super::api::Proprietary::decode(&mut input)?),
            _ => return None,
        };
        events.push(Warning { offset, kind });
    }
    Some(events)
}
