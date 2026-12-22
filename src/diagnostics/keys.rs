use std::{cell::RefCell, fmt, process::ExitCode, rc::Rc};

#[derive(Clone, Default)]
pub(crate) struct ExpectedKeys {
    remaining: Option<Rc<RefCell<Vec<String>>>>,
}

impl ExpectedKeys {
    pub fn parse(value: &str) -> Self {
        let mut keys: Vec<_> = value
            .split(',')
            .enumerate()
            .map(|(i, s)| if i == 0 { s } else { s.trim_start_matches(' ') })
            .collect();
        if !value.is_empty() {
            while keys.last() == Some(&"") {
                keys.pop();
            }
        }
        // javac writes remaining keys in Java HashSet iteration order.
        let capacity = ((keys.len() * 4).div_ceil(3)).max(16).next_power_of_two();
        keys.sort_by_key(|key| {
            let hash = key
                .encode_utf16()
                .fold(0_u32, |h, ch| h.wrapping_mul(31).wrapping_add(ch.into()));
            ((hash ^ (hash >> 16)) as usize) & (capacity - 1)
        });
        let mut seen = crate::hash::HashSet::default();
        keys.retain(|key| seen.insert(*key));
        Self {
            remaining: Some(Rc::new(RefCell::new(
                keys.into_iter().map(str::to_owned).collect(),
            ))),
        }
    }

    pub fn fresh(&self) -> Self {
        Self {
            remaining: self.remaining.as_deref().map(|keys| Rc::new(keys.clone())),
        }
    }

    pub fn active(&self) -> bool {
        self.remaining.is_some()
    }

    pub fn report(&self, key: Option<&str>) {
        if let (Some(remaining), Some(key)) = (&self.remaining, key) {
            remaining.borrow_mut().retain(|s| s != key);
        }
    }

    pub fn finish(&self, status: ExitCode) -> ExitCode {
        let Some(keys) = &self.remaining else {
            return status;
        };
        let keys = keys.borrow();
        if keys.is_empty() {
            diagnosticln!("all expected diagnostics found");
            ExitCode::SUCCESS
        } else {
            diagnosticln!("expected diagnostic keys not found: [{}]", keys.join(", "));
            ExitCode::FAILURE
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq, Hash)]
pub(crate) enum SourceFeature {
    PrimitivePatterns,
    PatternSwitch,
    PatternSwitchLabel,
    FlexibleConstructors,
}

#[derive(Clone, Eq, PartialEq, Hash)]
pub(crate) struct Message {
    pub text: String,
    pub key: Option<Box<str>>,
    pub source_feature: Option<SourceFeature>,
    pub attribution_order: Option<(usize, usize)>,
    /// The class that cannot be loaded. javac reports it once.
    pub bad_class: Option<Box<str>>,
    /// The `Mandatory` category of a warning.
    pub mandatory: Option<(usize, Box<std::path::Path>)>,
    /// The text names the fresh variables of an inference, which raw text does not tell apart.
    pub inferred: bool,
}

impl Message {
    pub fn attribution_key(&self) -> (usize, usize) {
        self.attribution_order.unwrap_or((usize::MAX, 0))
    }

    pub fn is_error(&self) -> bool {
        self.key
            .as_deref()
            .is_some_and(|key| key.starts_with("compiler.err."))
    }

    pub fn is_note(&self) -> bool {
        self.key
            .as_deref()
            .is_some_and(|key| key.starts_with("compiler.note."))
    }
    pub fn raw_key(raw: &str) -> Option<&str> {
        let raw = raw.strip_prefix("- ").unwrap_or(raw);
        let key = raw.split_once(':').map_or(raw, |(key, _)| key);
        (key.starts_with("compiler.err.")
            || key.starts_with("compiler.warn.")
            || key.starts_with("compiler.note."))
        .then_some(key)
    }
    pub fn with_raw(mut self, raw: &str) -> Self {
        self.key = Self::raw_key(raw).map(Into::into);
        self
    }
}

impl From<String> for Message {
    fn from(text: String) -> Self {
        Self {
            text,
            key: None,
            source_feature: None,
            attribution_order: None,
            bad_class: None,
            mandatory: None,
            inferred: false,
        }
    }
}
impl fmt::Display for Message {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.text.fmt(f)
    }
}
