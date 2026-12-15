use super::{Phase, StopPolicy};
use crate::classpath::Classes;
use crate::compile::ClassOutput;
use crate::hash::HashMap;
use crate::lint::{Located, SourceWarnings};
use crate::syntax::{Class, Result, Type};
use std::path::Path;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Order {
    Simple,
    ByFile,
    #[default]
    ByTodo,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Policy {
    order: Order,
    verbose: bool,
}

impl Policy {
    pub fn set(&mut self, option: &str) {
        let (name, value) = option.split_once('=').unwrap_or((option, ""));
        match name {
            "-XDcompilePolicy" => {
                self.order = match value {
                    "simple" => Order::Simple,
                    "byfile" => Order::ByFile,
                    _ => Order::ByTodo,
                }
            }
            "-XDverboseCompilePolicy" => self.verbose = true,
            _ => (),
        }
    }

    pub fn generates_in_batches(self) -> bool {
        self.order != Order::Simple
    }

    pub fn attributes_after_error(self) -> bool {
        self.order != Order::ByFile
    }
}

struct Message {
    text: crate::diagnostics::keys::Message,
    error: bool,
    pos: usize,
}

struct Unit<'a> {
    top: &'a Class,
    file: usize,
    start: usize,
    members: &'a [Class],
    supers: Vec<usize>,
    signatures: Vec<usize>,
    before_analysis: Vec<Message>,
    after_analysis: Vec<Message>,
    attr: Vec<Message>,
    flow: Vec<Message>,
    warn: Vec<Message>,
    erasure: Vec<Message>,
    lower_errors: Vec<Message>,
    lower_notes: Vec<(
        usize,
        std::cmp::Reverse<usize>,
        crate::diagnostics::keys::Message,
    )>,
    phase: Phase,
    lowered: Vec<(&'a Class, Vec<u8>)>,
}

pub(crate) struct Schedule<'a> {
    policy: Policy,
    stop: StopPolicy,
    units: Vec<Unit<'a>>,
    owners: HashMap<&'a str, usize>,
    errors: usize,
    limit: usize,
    warnings: usize,
    warning_limit: usize,
    quiet: bool,
    werror: Option<String>,
    expected: crate::diagnostics::keys::ExpectedKeys,
}

impl<'a> Schedule<'a> {
    pub fn new(
        policy: Policy,
        stop: StopPolicy,
        classes: &'a [Class],
        origins: &[usize],
        emit: usize,
        lint: &crate::lint::Lint,
        raw: bool,
    ) -> Self {
        let mut units = Vec::new();
        let mut owners = HashMap::default();
        let mut start = 0;
        for (i, (top, &file)) in classes.iter().zip(origins).enumerate() {
            if file >= emit || top.enclosing.is_some() {
                continue;
            }
            let members = &classes[start..=i];
            for class in members {
                owners.insert(class.name.as_str(), units.len());
            }
            units.push(Unit {
                top,
                file,
                start,
                members,
                supers: Vec::new(),
                signatures: Vec::new(),
                before_analysis: vec![],
                after_analysis: vec![],
                attr: Vec::new(),
                flow: Vec::new(),
                warn: Vec::new(),
                erasure: Vec::new(),
                lower_errors: Vec::new(),
                lower_notes: Vec::new(),
                phase: Phase::Init,
                lowered: Vec::new(),
            });
            start = i + 1;
        }
        // `added[dep] == i` once unit `i` lists `dep` as a signature dependency.
        let mut added = vec![usize::MAX; units.len()];
        let mut signatures = Vec::new();
        for (i, unit) in units.iter_mut().enumerate() {
            for class in std::iter::once(unit.top)
                .chain(unit.members.iter().filter(|c| c.enclosing.is_some()))
            {
                if let Some(parent) = class.parent.as_deref().and_then(|p| owners.get(p)).copied()
                    && parent != i
                    && !unit.supers.contains(&parent)
                {
                    unit.supers.push(parent);
                }
                signatures.extend(class.interfaces.iter().map(String::as_str));
                for field in &class.fields {
                    signature_types(&field.ty, &mut signatures);
                }
                for method in &class.methods {
                    signature_types(&method.ret, &mut signatures);
                    for (_, ty) in &method.params {
                        signature_types(ty, &mut signatures);
                    }
                    signatures.extend(method.exceptions.iter().map(String::as_str));
                }
            }
            for name in signatures.drain(..) {
                if let Some(&dep) = owners.get(name)
                    && dep != i
                    && added[dep] != i
                {
                    added[dep] = i;
                    unit.signatures.push(dep);
                }
            }
        }
        Self {
            policy,
            stop,
            units,
            owners,
            errors: 0,
            limit: lint.error_limit.0,
            warnings: 0,
            warning_limit: lint.warning_limit.0,
            quiet: lint.quiet,
            expected: lint.expected.clone(),
            werror: lint
                .werror
                .then(|| lint.unpositioned(&crate::lint::warnings_error(raw), raw)),
        }
    }

    fn owner(&self, sources: &[SourceWarnings], file: usize, pos: usize) -> Option<usize> {
        sources[file]
            .top_levels
            .iter()
            .find(|(_, span)| span.contains(&pos))
            .and_then(|(n, _)| self.owners.get(n.as_str()).copied())
            .or_else(|| self.units.iter().position(|u| u.file == file))
    }

    pub fn listeners(&mut self, messages: Vec<(Located, bool)>, sources: &[SourceWarnings]) {
        for ((file, pos, text), start) in messages {
            let msg = Message {
                error: text.is_error(),
                text,
                pos,
            };
            if let Some(owner) = self.owner(sources, file, pos) {
                let unit = &mut self.units[owner];
                if start {
                    unit.before_analysis.push(msg);
                } else {
                    unit.after_analysis.push(msg);
                }
            } else {
                self.report(msg);
            }
        }
    }

    pub fn messages(
        &mut self,
        messages: Vec<Located>,
        sources: &[SourceWarnings],
        phase: Phase,
        error: bool,
    ) {
        for (file, pos, text) in messages {
            let owner = self.owner(sources, file, pos);
            let message = Message { text, error, pos };
            if let Some(i) = owner {
                let unit = &mut self.units[i];
                match phase {
                    Phase::Attr => unit.attr.push(message),
                    Phase::Flow => unit.flow.push(message),
                    Phase::Warn => unit.warn.push(message),
                    Phase::TransTypes => unit.erasure.push(message),
                    Phase::Lower => unit.lower_errors.push(message),
                    _ => unreachable!(),
                }
            } else {
                self.report(message);
            }
        }
    }

    pub fn lower_note(
        &mut self,
        owner: &str,
        offset: usize,
        end: usize,
        message: crate::diagnostics::keys::Message,
    ) {
        if let Some(&index) = self.owners.get(owner) {
            self.units[index]
                .lower_notes
                .push((end, std::cmp::Reverse(offset), message));
        }
    }

    /// Counts warnings printed before the schedule against `-Xmaxwarns`.
    pub fn count_warnings(&mut self, count: usize) {
        self.warnings += count;
    }

    pub fn entered(&mut self, entries: Vec<Located>) {
        for (_, pos, text) in entries {
            self.report(Message {
                text,
                error: true,
                pos,
            });
        }
    }

    fn report(&mut self, message: Message) {
        self.expected.report(message.text.key.as_deref());
        if message.text.is_note() {
            diagnosticln!("{}", message.text);
            return;
        }
        if (message.error && self.errors < self.limit)
            || (!message.error && self.warnings < self.warning_limit)
        {
            diagnosticln!("{}", message.text);
        }
        self.errors += usize::from(message.error);
        self.warnings += usize::from(!message.error);
    }

    fn check(&mut self, i: usize, phase: Phase) {
        if self.units[i].phase >= phase
            || (phase == Phase::Warn && self.units[i].phase < Phase::Flow)
        {
            return;
        }
        if phase == Phase::Attr {
            for msg in std::mem::take(&mut self.units[i].before_analysis) {
                self.report(msg);
            }
        } else if !self.stop.allows(phase, self.errors != 0) {
            if phase == Phase::Flow {
                for msg in std::mem::take(&mut self.units[i].after_analysis) {
                    self.report(msg);
                }
            }
            return;
        }
        let unit = &mut self.units[i];
        unit.phase = phase;
        let (label, diagnostics) = match phase {
            Phase::Attr => ("attribute", &mut unit.attr),
            Phase::Flow => ("flow", &mut unit.flow),
            Phase::Warn => ("warn", &mut unit.warn),
            _ => unreachable!(),
        };
        if self.policy.verbose {
            diagnosticln!("[{label} {}]", unit.top.name.replace('/', "."));
        }
        if diagnostics.iter().any(|d| !d.error) {
            diagnostics.sort_by_key(|d| (d.pos, d.text.attribution_key()));
        }
        for message in std::mem::take(diagnostics) {
            self.report(message);
        }
        if phase == Phase::Flow {
            for msg in std::mem::take(&mut self.units[i].after_analysis) {
                self.report(msg);
            }
        }
        if self.errors == 0
            && self.warnings != 0
            && let Some(text) = self.werror.as_deref()
        {
            self.report(Message {
                text: crate::diagnostics::keys::Message::from(text.to_owned())
                    .with_raw(&crate::lint::warnings_error(true)),
                error: true,
                pos: 0,
            });
        }
    }

    fn lower(
        &mut self,
        i: usize,
        outputs: &mut HashMap<&str, ClassOutput>,
        classes: &Classes<'_>,
    ) -> Result<()> {
        if self.units[i].phase >= Phase::Lower
            || !self.stop.allows(Phase::TransTypes, self.errors != 0)
        {
            return Ok(());
        }
        for j in 0..self.units[i].supers.len() {
            let dep = self.units[i].supers[j];
            if self.units[dep].phase < self.stop.warning_phase {
                self.check(dep, Phase::Attr);
                self.check(dep, Phase::Flow);
                self.check(dep, self.stop.warning_phase);
                if self.units[dep].phase == self.stop.warning_phase {
                    self.lower(dep, outputs, classes)?;
                }
            }
        }
        if !self.stop.allows(Phase::TransTypes, self.errors != 0) {
            return Ok(());
        }
        let unit = &mut self.units[i];
        if self.policy.verbose {
            diagnosticln!("[desugar {}]", unit.top.name.replace('/', "."));
        }
        for message in std::mem::take(&mut unit.erasure) {
            self.report(message);
        }
        let unit = &mut self.units[i];
        if !self.stop.allows(Phase::Lower, self.errors != 0) {
            return Ok(());
        }
        unit.lower_notes
            .sort_by_key(|(end, start, _)| (*end, *start));
        for (_, _, note) in std::mem::take(&mut unit.lower_notes) {
            self.expected.report(note.key.as_deref());
            if !self.quiet {
                diagnosticln!("{note}");
            }
        }
        for message in std::mem::take(&mut unit.lower_errors) {
            self.report(message);
        }
        let unit = &mut self.units[i];
        unit.phase = Phase::Lower;
        if classes.source_output.is_some() {
            return Ok(());
        }
        for class in unit.members {
            let output = if let Some(anon) = &class.anonymous {
                anon.bytecode.get().and_then(|c| c.borrow_mut().take())
            } else {
                outputs.remove(class.name.as_str())
            };
            if let Some(output) = output {
                unit.lowered.push((class, output.finish(class, classes)?));
            }
        }
        Ok(())
    }

    fn batches(&self) -> Vec<Vec<usize>> {
        let mut seen = vec![false; self.units.len()];
        let mut pending: Vec<_> = (0..self.units.len()).rev().collect();
        let mut batches: Vec<Vec<usize>> = vec![];
        let mut files = HashMap::default();
        while let Some(i) = pending.pop() {
            if std::mem::replace(&mut seen[i], true) {
                continue;
            }
            let unit = &self.units[i];
            let next = batches.len();
            let group = match self.policy.order {
                Order::Simple => 0,
                Order::ByFile => *files.entry(unit.file).or_insert(next),
                Order::ByTodo => next,
            };
            if group == next {
                batches.push(vec![]);
            }
            batches[group].push(i);
            pending.extend(unit.signatures.iter().rev());
            pending.extend(unit.supers.iter().rev());
        }
        batches
    }

    pub fn mark_preview_classes(&self, classes: &Classes<'_>) {
        let uses = classes.preview_uses.take();
        let mut marked = classes.preview_uses.borrow_mut();
        let mut files = crate::hash::HashSet::default();
        let mut attributed = vec![false; self.units.len()];
        for batch in self.batches() {
            let mut pending = batch.clone();
            while let Some(i) = pending.pop() {
                if std::mem::replace(&mut attributed[i], true) {
                    continue;
                }
                let unit = &self.units[i];
                pending.extend(&unit.supers);
                if unit.members.iter().any(|class| uses.contains(&class.name)) {
                    files.insert(unit.file);
                }
            }
            for i in batch {
                let unit = &self.units[i];
                if files.contains(&unit.file) {
                    marked.extend(unit.members.iter().map(|class| class.name.clone()));
                }
            }
        }
    }

    pub fn attribute_order(&self) -> Vec<usize> {
        self.batches()
            .into_iter()
            .flatten()
            .flat_map(|i| {
                let unit = &self.units[i];
                unit.start..unit.start + unit.members.len()
            })
            .collect()
    }

    pub fn publish(
        mut self,
        compiled: Vec<(&Class, ClassOutput)>,
        classes: &Classes<'_>,
        dest: &Path,
        reported_errors: usize,
        source: Option<&crate::output::source::Output<'_>>,
        mut write_header: impl FnMut(usize, &Class) -> Result<Option<Located>>,
    ) -> Result<(usize, usize)> {
        self.errors += reported_errors;
        let mut source_roots = Vec::new();
        let mut outputs = compiled
            .into_iter()
            .map(|(c, o)| (c.name.as_str(), o))
            .collect();
        let batches = self.batches();
        'generate: for batch in batches {
            if self.policy.order == Order::ByFile
                && !self.stop.allows(Phase::Attr, self.errors != 0)
            {
                break;
            }
            for &i in &batch {
                self.check(i, Phase::Attr);
            }
            for &i in &batch {
                self.check(i, Phase::Flow);
            }
            if self.stop.warning_phase == Phase::Warn {
                for &i in &batch {
                    self.check(i, Phase::Warn);
                }
            }
            for &i in &batch {
                self.lower(i, &mut outputs, classes)?;
            }
            if self.stop.allows(Phase::Generate, self.errors != 0) {
                for i in batch {
                    let unit = &mut self.units[i];
                    if let Some(source) = source {
                        if unit.phase == Phase::Lower && source.is_root(unit.top, unit.file) {
                            if self.policy.verbose {
                                diagnosticln!(
                                    "[generate  source {}]",
                                    display_name(unit.top, classes)?
                                );
                            }
                            source_roots.push((unit.top, unit.file));
                        }
                        continue;
                    }
                    let mut files = Vec::with_capacity(unit.lowered.len());
                    for (class, bytes) in std::mem::take(&mut unit.lowered) {
                        match write_header(unit.file, class) {
                            Ok(None) => {}
                            Ok(Some(error)) => {
                                crate::output::write_files(&files)?;
                                self.entered(vec![error]);
                                continue 'generate;
                            }
                            Err(error) => {
                                // Earlier nested classes precede a failed
                                // header write on the enclosing class.
                                crate::output::write_files(&files)?;
                                return Err(error);
                            }
                        }
                        if self.policy.verbose {
                            diagnosticln!("[generate code {}]", display_name(class, classes)?);
                        }
                        files.push((crate::output::class_path(dest, class, &class.name), bytes));
                        if let Some(file) =
                            crate::classfile::synthetic::output(class, classes, dest)?
                        {
                            files.push(file);
                        }
                    }
                    crate::output::write_files(&files)?;
                }
            }
        }
        if let Some(source) = source {
            self.errors += source.write(source_roots, classes, &self.expected)?;
        }
        Ok((self.errors, self.warnings))
    }
}

fn signature_types<'a>(ty: &'a Type, result: &mut Vec<&'a str>) {
    match ty {
        Type::Object(n) => result.push(n),
        Type::Parameterized(n, args) => {
            result.push(n);
            for arg in args {
                signature_types(arg, result);
            }
        }
        Type::Variable(_, bound) => signature_types(bound, result),
        Type::Array(t, _) | Type::Super(t) | Type::Extends(t) => signature_types(t, result),
        Type::Member(owner, inner) => {
            signature_types(owner, result);
            signature_types(inner, result);
        }
        Type::Intersection(bounds) => {
            for t in bounds {
                signature_types(t, result);
            }
        }
        _ => (),
    }
}

fn display_name(class: &Class, classes: &Classes<'_>) -> Result<String> {
    if let Some(local) = &class.local {
        return Ok(local.name.clone());
    }
    if class.anonymous.is_some() {
        return Ok(format!("<anonymous {}>", class.name.replace('/', ".")));
    }
    if let (Some(owner), Some(member)) = (&class.enclosing, &class.member_name) {
        let parent = classes.get(owner)?;
        return if parent.anonymous.is_some() {
            Ok(member.clone())
        } else {
            Ok(format!("{}.{member}", display_name(parent, classes)?))
        };
    }
    Ok(class.name.replace('/', "."))
}
