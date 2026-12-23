use super::{Phase, StopPolicy};
use crate::classpath::Classes;
use crate::compile::ClassOutput;
use crate::hash::{HashMap, HashSet};
use crate::lint::{Located, Mandatory, SourceWarnings};
use crate::syntax::{Class, Result, Type};
use std::path::{Path, PathBuf};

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

    /// Without errors or trace output, a build in the default order differs from this policy only
    /// in the order of its warnings.
    pub fn orders_only_warnings(self) -> bool {
        !self.verbose && self.order != Order::ByFile
    }

    pub fn generates_in_batches(self) -> bool {
        self.order != Order::Simple
    }

    pub fn attributes_after_error(self) -> bool {
        self.order != Order::ByFile
    }
}

pub(super) struct Message {
    pub text: crate::diagnostics::keys::Message,
    pub error: bool,
    pub pos: usize,
}

/// The diagnostics of one top-level class, by the phase that reports them.
#[derive(Default)]
struct Queues {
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
}

impl Queues {
    fn any(&self, test: impl Fn(&Message) -> bool) -> bool {
        let Self { before_analysis, after_analysis, attr, flow, warn, erasure, lower_errors, .. } = self;
        [before_analysis, after_analysis, attr, flow, warn, erasure, lower_errors]
            .into_iter().flatten().any(test)
    }
}

struct Unit<'a> {
    name: &'a str,
    path: &'a Path,
    file: usize,
    supers: Vec<usize>,
    signatures: Vec<usize>,
    queues: Queues,
    /// Recorded for a batch, with a diagnostic that stops the compilation.
    failed: bool,
    phase: Phase,
}

struct Group<'a> {
    top: &'a Class,
    start: usize,
    members: &'a [Class],
    lowered: Vec<(&'a Class, Vec<u8>)>,
}

/// Reports the diagnostics of the units in javac's order and stops where javac does.
struct Phases<'a> {
    policy: Policy,
    stop: StopPolicy,
    units: Vec<Unit<'a>>,
    errors: usize,
    limit: usize,
    warnings: usize,
    warning_limit: usize,
    quiet: bool,
    werror: Option<String>,
    expected: crate::diagnostics::keys::ExpectedKeys,
    mandatory: Mandatory,
    /// Classes that cannot be loaded. javac reports each once.
    bad_classes: HashSet<Box<str>>,
}

/// A unit of one module in a batch, see `Schedule::record`.
pub(crate) struct RecordedUnit {
    name: String,
    pub path: PathBuf,
    members: Vec<String>,
    supers: Vec<String>,
    signatures: Vec<String>,
    queues: Queues,
    output: PathBuf,
}

/// The descriptor of one module in a batch. javac attributes it before all classes.
pub(crate) struct RecordedModule {
    pub path: PathBuf,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
    /// How many of the warnings are about implicit modules, whose descriptors come first.
    pub leading: usize,
    pub output: PathBuf,
}

/// The diagnostics of a module that reached its method bodies.
pub(crate) struct Recorded {
    pub module: Option<RecordedModule>,
    pub units: Vec<RecordedUnit>,
    pub mandatory: Mandatory,
    pub preview: crate::lint::preview::Diagnostics,
    /// Errors and warnings printed before these.
    pub counts: (usize, usize),
}

/// Reports the diagnostics of several modules, whose descriptors and classes are sorted in
/// javac's order. `omitted` gets the files of the top-level classes it would not have reached.
/// `generate` takes the file of each other class and returns the error it fails with.
pub(crate) fn publish_modules(
    (policy, stop): (Policy, StopPolicy),
    mut modules: Vec<RecordedModule>,
    mut recorded: Vec<RecordedUnit>,
    mandatory: Mandatory,
    lint: &mut crate::lint::Lint,
    raw: bool,
    omitted: &mut crate::hash::HashSet<PathBuf>,
    mut generate: impl FnMut(&Path, &mut crate::hash::HashSet<PathBuf>) -> Option<String>,
) -> Result<Mandatory> {
    let queues: Vec<_> = recorded.iter_mut().map(|unit| std::mem::take(&mut unit.queues)).collect();
    let mut owners = HashMap::default();
    let mut files = HashMap::default();
    for (i, unit) in recorded.iter().enumerate() {
        owners.extend(unit.members.iter().map(|name| (name.as_str(), i)));
        files.entry(&unit.path).or_insert(i);
    }
    let resolve = |i: usize, names: &[String]| {
        let mut found: Vec<usize> = vec![];
        for name in names {
            if let Some(&dep) = owners.get(name.as_str()) && dep != i && !found.contains(&dep) {
                found.push(dep);
            }
        }
        found
    };
    let units = recorded.iter().zip(queues).enumerate()
        .map(|(i, (unit, queues))| Unit {
            name: &unit.name,
            path: &unit.path,
            file: files[&unit.path],
            supers: resolve(i, &unit.supers),
            signatures: resolve(i, &unit.signatures),
            queues,
            failed: false,
            phase: Phase::Init,
        })
        .collect();
    let mut phases = Phases::new(policy, stop, units, lint, raw);
    phases.errors = lint.error_count;
    phases.warnings = lint.warning_count;
    phases.mandatory = mandatory;
    for module in &mut modules {
        for text in module.warnings.drain(..module.leading) {
            phases.report(Message { text: text.into(), error: false, pos: 0 });
        }
    }
    phases.check_werror();
    let mut descriptors = vec![];
    for module in modules {
        let failed = !module.errors.is_empty();
        for (messages, error) in [(module.errors, true), (module.warnings, false)] {
            for text in messages {
                phases.report(Message { text: text.into(), error, pos: 0 });
            }
        }
        phases.check_werror();
        if failed || !stop.allows(Phase::Generate, phases.errors != 0) {
            omitted.insert(module.output);
        } else {
            descriptors.push(module.output);
        }
    }
    for batch in phases.batches() {
        for phase in [Phase::Attr, Phase::Flow, stop.warning_phase] {
            for &i in &batch {
                phases.check(i, phase);
            }
        }
        for &i in &batch {
            phases.lower(i, &mut |_| Ok(()))?;
        }
        for i in batch {
            if phases.units[i].phase < Phase::Lower || !stop.allows(Phase::Generate, phases.errors != 0) {
                omitted.insert(recorded[i].output.clone());
            } else if let Some(error) = generate(&recorded[i].output, omitted) {
                phases.report(Message { text: error.into(), error: true, pos: 0 });
            }
        }
    }
    if !policy.generates_in_batches() && !stop.allows(Phase::Generate, phases.errors != 0) {
        omitted.extend(descriptors);
    }
    lint.error_count = phases.errors;
    lint.warning_count = phases.warnings;
    Ok(phases.mandatory)
}

pub(crate) struct Schedule<'a> {
    phases: Phases<'a>,
    groups: Vec<Group<'a>>,
    owners: HashMap<&'a str, usize>,
}

impl<'a> Schedule<'a> {
    pub fn new(
        policy: Policy,
        stop: StopPolicy,
        classes: &'a [Class],
        origins: &[usize],
        paths: &'a [PathBuf],
        emit: usize,
        lint: &crate::lint::Lint,
        raw: bool,
    ) -> Self {
        let mut units = Vec::new();
        let mut groups = Vec::new();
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
                name: &top.name,
                path: &paths[file],
                file,
                supers: Vec::new(),
                signatures: Vec::new(),
                queues: Queues::default(),
                failed: false,
                phase: Phase::Init,
            });
            groups.push(Group { top, start, members, lowered: Vec::new() });
            start = i + 1;
        }
        // `added[dep] == i` once unit `i` lists `dep` as a signature dependency.
        let mut added = vec![usize::MAX; units.len()];
        let mut signatures = Vec::new();
        for (i, (unit, group)) in units.iter_mut().zip(&groups).enumerate() {
            for class in group.classes() {
                if let Some(parent) = class.parent.as_deref().and_then(|p| owners.get(p)).copied()
                    && parent != i
                    && !unit.supers.contains(&parent)
                {
                    unit.supers.push(parent);
                }
                class_signatures(class, &mut signatures);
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
        Self { phases: Phases::new(policy, stop, units, lint, raw), groups, owners }
    }

    /// Hands the units and their diagnostics to a batch of modules.
    pub fn record(&mut self, dest: &Path) -> Vec<RecordedUnit> {
        let mut units = Vec::with_capacity(self.groups.len());
        let werror = self.phases.werror.is_some();
        for (unit, group) in self.phases.units.iter_mut().zip(&self.groups) {
            unit.failed = unit.queues.any(|m| m.error || werror && !m.text.is_note());
            let mut signatures = Vec::new();
            for class in group.classes() {
                class_signatures(class, &mut signatures);
            }
            let mut seen = crate::hash::HashSet::default();
            signatures.retain(|name| seen.insert(*name));
            units.push(RecordedUnit {
                name: unit.name.to_owned(),
                path: unit.path.to_owned(),
                members: group.members.iter().map(|c| c.name.clone()).collect(),
                supers: group.classes().filter_map(|c| c.parent.clone()).collect(),
                signatures: signatures.into_iter().map(str::to_owned).collect(),
                queues: std::mem::take(&mut unit.queues),
                output: crate::output::class_path(dest, group.top, &group.top.name).with_extension(""),
            });
        }
        units
    }

    pub fn errors(&self) -> usize {
        self.phases.errors
    }

    fn owner(&self, sources: &[SourceWarnings], file: usize, pos: usize) -> Option<usize> {
        sources[file]
            .top_levels
            .iter()
            .find(|(_, span)| span.contains(&pos))
            .and_then(|(n, _)| self.owners.get(n.as_str()).copied())
            .or_else(|| self.phases.units.iter().position(|u| u.file == file))
    }

    pub fn listeners(&mut self, messages: Vec<(Located, bool)>, sources: &[SourceWarnings]) {
        for ((file, pos, text), start) in messages {
            let msg = Message {
                error: text.is_error(),
                text,
                pos,
            };
            if let Some(owner) = self.owner(sources, file, pos) {
                let queues = &mut self.phases.units[owner].queues;
                if start {
                    queues.before_analysis.push(msg);
                } else {
                    queues.after_analysis.push(msg);
                }
            } else {
                self.phases.report(msg);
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
                let queues = &mut self.phases.units[i].queues;
                match phase {
                    Phase::Attr => queues.attr.push(message),
                    Phase::Flow => queues.flow.push(message),
                    Phase::Warn => queues.warn.push(message),
                    Phase::TransTypes => queues.erasure.push(message),
                    Phase::Lower => queues.lower_errors.push(message),
                    _ => unreachable!(),
                }
            } else {
                self.phases.report(message);
            }
        }
    }

    /// Sorts the flow diagnostics of each class after all of them are added.
    pub fn order_flow(&mut self, compiler_level: u8) {
        for (unit, group) in self.phases.units.iter_mut().zip(&self.groups) {
            super::flow_order::sort(&mut unit.queues.flow, group.members, compiler_level);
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
            self.phases.units[index]
                .queues
                .lower_notes
                .push((end, std::cmp::Reverse(offset), message));
        }
    }

    /// Counts warnings printed before the schedule against `-Xmaxwarns`.
    pub fn count_warnings(&mut self, count: usize) {
        self.phases.warnings += count;
    }

    /// Reports -Werror for warnings before attribution.
    pub fn check_werror(&mut self) {
        self.phases.check_werror();
    }

    pub fn set_mandatory(&mut self, mandatory: Mandatory) {
        self.phases.mandatory = mandatory;
    }

    pub fn take_mandatory(&mut self) -> Mandatory {
        std::mem::take(&mut self.phases.mandatory)
    }

    pub fn entered(&mut self, entries: Vec<Located>, error: bool) {
        let check = !error && !entries.is_empty();
        for (_, pos, text) in entries {
            self.phases.report(Message { text, error, pos });
        }
        if check {
            self.phases.check_werror();
        }
    }

    pub fn mark_preview_classes(&self, classes: &Classes<'_>) {
        let uses = classes.preview_uses.take();
        let mut marked = classes.preview_uses.borrow_mut();
        let mut files = crate::hash::HashSet::default();
        let mut attributed = vec![false; self.groups.len()];
        for batch in self.phases.batches() {
            let mut pending = batch.clone();
            while let Some(i) = pending.pop() {
                if std::mem::replace(&mut attributed[i], true) {
                    continue;
                }
                let unit = &self.phases.units[i];
                pending.extend(&unit.supers);
                if self.groups[i].members.iter().any(|class| uses.contains(&class.name)) {
                    files.insert(unit.file);
                }
            }
            for i in batch {
                if files.contains(&self.phases.units[i].file) {
                    marked.extend(self.groups[i].members.iter().map(|class| class.name.clone()));
                }
            }
        }
    }

    pub fn attribute_order(&self) -> Vec<usize> {
        self.phases.batches()
            .into_iter()
            .flatten()
            .flat_map(|i| {
                let group = &self.groups[i];
                group.start..group.start + group.members.len()
            })
            .collect()
    }

    /// Reports everything in order. Writes the classes generated before an error unless `dest`
    /// is `None`. Without `compiled`, the caller writes the classes.
    pub fn publish(
        self,
        compiled: Option<Vec<(&Class, ClassOutput)>>,
        classes: &Classes<'_>,
        dest: Option<&Path>,
        reported_errors: usize,
        source: Option<&crate::output::source::Output<'_>>,
        mut write_header: Option<impl FnMut(usize, &Class) -> Result<Option<Located>>>,
    ) -> Result<(usize, usize, Mandatory)> {
        let Self { mut phases, mut groups, .. } = self;
        phases.errors += reported_errors;
        let mut source_roots = Vec::new();
        let encoded = compiled.is_none();
        let mut outputs: HashMap<&str, ClassOutput> = compiled
            .into_iter()
            .flatten()
            .map(|(c, o)| (c.name.as_str(), o))
            .collect();
        let batches = phases.batches();
        'generate: for batch in batches {
            if phases.policy.order == Order::ByFile
                && !phases.stop.allows(Phase::Attr, phases.errors != 0)
            {
                break;
            }
            for &i in &batch {
                phases.check(i, Phase::Attr);
            }
            for &i in &batch {
                phases.check(i, Phase::Flow);
            }
            if phases.stop.warning_phase == Phase::Warn {
                for &i in &batch {
                    phases.check(i, Phase::Warn);
                }
            }
            for &i in &batch {
                phases.lower(i, &mut |i| {
                    if encoded || classes.source_output.is_some() {
                        return Ok(());
                    }
                    let Group { members, lowered, .. } = &mut groups[i];
                    for class in *members {
                        let output = if let Some(anon) = &class.anonymous {
                            anon.bytecode.get().and_then(|c| c.borrow_mut().take())
                        } else {
                            outputs.remove(class.name.as_str())
                        };
                        if let Some(output) = output {
                            lowered.push((class, output.finish(class, classes)?));
                        }
                    }
                    Ok(())
                })?;
            }
            if phases.stop.allows(Phase::Generate, phases.errors != 0) {
                for i in batch {
                    let unit = &phases.units[i];
                    let group = &mut groups[i];
                    if let Some(source) = source {
                        if unit.phase == Phase::Lower && source.is_root(group.top, unit.file) {
                            if phases.policy.verbose {
                                diagnosticln!(
                                    "[generate  source {}]",
                                    display_name(group.top, classes)?
                                );
                            }
                            source_roots.push((group.top, unit.file));
                        }
                        continue;
                    }
                    let Some(dest) = dest else { continue };
                    let mut files = Vec::with_capacity(group.lowered.len());
                    for (class, bytes) in std::mem::take(&mut group.lowered) {
                        if let Some(write_header) = &mut write_header {
                            // javac generates each header immediately before its class.
                            // A failed nested class must stop the enclosing header too.
                            if !files.is_empty() {
                                crate::output::write_files(&files)?;
                                files.clear();
                            }
                            if let Some(error) = write_header(unit.file, class)? {
                                let (_, pos, text) = error;
                                phases.report(Message { text, error: true, pos });
                                continue 'generate;
                            }
                        }
                        if phases.policy.verbose {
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
            phases.errors += source.write(source_roots, classes, &phases.expected)?;
        }
        phases.check_werror();
        Ok((phases.errors, phases.warnings, phases.mandatory))
    }
}

impl<'a> Phases<'a> {
    fn new(
        policy: Policy,
        stop: StopPolicy,
        units: Vec<Unit<'a>>,
        lint: &crate::lint::Lint,
        raw: bool,
    ) -> Self {
        Self {
            policy,
            stop,
            units,
            errors: 0,
            limit: lint.error_limit.0,
            warnings: 0,
            warning_limit: lint.warning_limit.0,
            quiet: lint.quiet,
            expected: lint.expected.clone(),
            werror: lint
                .werror
                .then(|| lint.unpositioned(&crate::lint::warnings_error(raw), raw)),
            mandatory: Mandatory::default(),
            bad_classes: HashSet::default(),
        }
    }

    fn report_all(&mut self, i: usize, queue: impl Fn(&mut Queues) -> &mut Vec<Message>) {
        for message in std::mem::take(queue(&mut self.units[i].queues)) {
            self.report(message);
        }
    }

    fn report(&mut self, message: Message) {
        if let Some((k, path)) = &message.text.mandatory
            && !self.mandatory.report(*k, path, self.warnings < self.warning_limit)
        {
            return;
        }
        if message.text.bad_class.as_ref().is_some_and(|name| !self.bad_classes.insert(name.clone())) {
            return;
        }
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
            self.errors += usize::from(self.units[i].failed);
            self.report_all(i, |queues| &mut queues.before_analysis);
        } else if !self.stop.allows(phase, self.errors != 0) {
            if phase == Phase::Flow {
                self.report_all(i, |queues| &mut queues.after_analysis);
            }
            return;
        }
        let unit = &mut self.units[i];
        unit.phase = phase;
        let (label, diagnostics) = match phase {
            Phase::Attr => ("attribute", &mut unit.queues.attr),
            Phase::Flow => ("flow", &mut unit.queues.flow),
            Phase::Warn => ("warn", &mut unit.queues.warn),
            _ => unreachable!(),
        };
        if self.policy.verbose {
            diagnosticln!("[{label} {}]", unit.name.replace('/', "."));
        }
        if phase != Phase::Flow && diagnostics.iter().any(|d| !d.error) {
            diagnostics.sort_by_key(|d| (d.pos, d.text.attribution_key()));
        }
        for message in std::mem::take(diagnostics) {
            self.report(message);
        }
        if phase == Phase::Flow {
            self.report_all(i, |queues| &mut queues.after_analysis);
        }
        self.check_werror();
    }

    /// Like javac's `errorCount`, which reports -Werror at the first look after a warning.
    fn check_werror(&mut self) {
        if self.errors == 0
            && self.warnings != 0
            && let Some(text) = self.werror.as_deref()
        {
            let text = crate::diagnostics::keys::Message::from(text.to_owned())
                .with_raw(&crate::lint::warnings_error(true));
            self.report(Message { text, error: true, pos: 0 });
        }
    }

    fn lower(&mut self, i: usize, encode: &mut dyn FnMut(usize) -> Result<()>) -> Result<()> {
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
                    self.lower(dep, encode)?;
                }
            }
        }
        if !self.stop.allows(Phase::TransTypes, self.errors != 0) {
            return Ok(());
        }
        if self.policy.verbose {
            diagnosticln!("[desugar {}]", self.units[i].name.replace('/', "."));
        }
        self.report_all(i, |queues| &mut queues.erasure);
        if !self.stop.allows(Phase::Lower, self.errors != 0) {
            return Ok(());
        }
        let mut notes = std::mem::take(&mut self.units[i].queues.lower_notes);
        notes.sort_by_key(|(end, start, _)| (*end, *start));
        for (_, _, note) in notes {
            self.expected.report(note.key.as_deref());
            if !self.quiet {
                diagnosticln!("{note}");
            }
        }
        self.report_all(i, |queues| &mut queues.lower_errors);
        self.units[i].phase = Phase::Lower;
        encode(i)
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
}

impl<'a> Group<'a> {
    fn classes(&self) -> impl Iterator<Item = &'a Class> + use<'a> {
        std::iter::once(self.top).chain(self.members.iter().filter(|c| c.enclosing.is_some()))
    }
}

fn class_signatures<'a>(class: &'a Class, result: &mut Vec<&'a str>) {
    result.extend(class.interfaces.iter().map(String::as_str));
    for field in &class.fields {
        signature_types(&field.ty, result);
    }
    for method in &class.methods {
        signature_types(&method.ret, result);
        for (_, ty) in &method.params {
            signature_types(ty, result);
        }
        result.extend(method.exceptions.iter().map(String::as_str));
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
