//! Class files: written early by serial builds and forked children, and at the end of a clean
//! round.

use super::bodies::Noise;
use crate::classpath::Classes;
use crate::hash::{HashMap, HashSet};
use crate::syntax::{Class, Result};
use crate::{classfile, compile, console, module, output, parallel};
use std::path::Path;

/// The body loop's class files and how the parent writes them.
pub struct Outputs<'u, 'd> {
    pub compiled: Vec<(&'u Class, compile::ClassOutput)>,
    /// Files a serial build streamed during the loop.
    pub stream: Option<Streaming<'u>>,
    /// Write order after a fork.
    pub prepared: Option<ChildOutputs<'u, 'd>>,
    pub split: parallel::Split,
}

impl<'u> Outputs<'u, '_> {
    /// Writes the round's class files and the module descriptor.
    pub fn write(
        self,
        session: &super::Session,
        units: &'u [Class],
        origins: &[usize],
        classes: &'u Classes<'_>,
        descriptor: Option<&module::Checked<'_>>,
    ) -> Result<()> {
        let super::Session { emit_count, binary, dest, .. } = *session;
        let Self {
            mut compiled,
            stream,
            prepared,
            mut split,
        } = self;
        console::phase("report");
        for (class, &file) in units.iter().zip(origins) {
            if file >= emit_count || split.done(file) {
                continue;
            }
            if stream.as_ref().is_some_and(|stream| stream.written[file]) {
                continue;
            }
            if let Some(anonymous) = &class.anonymous {
                if classes.omitted(class) {
                    continue;
                }
                let output = anonymous
                    .bytecode
                    .get()
                    .and_then(|slot| slot.borrow_mut().take())
                    .ok_or_else(|| format!("uncompiled anonymous class {}", class.name))?;
                compiled.push((class, output));
            }
        }
        let (stream, stream_order) = match stream {
            Some(stream) => (Some(stream.writer), Some(stream.order)),
            None => (None, None),
        };
        let order = prepared
            .filter(|_| split.is_parent())
            .map(|outputs| outputs.order)
            .or(stream_order);
        let mut files = Vec::with_capacity(compiled.len());
        let mut orders = Vec::new();
        let mut written = Vec::with_capacity(compiled.len());
        for (class, output) in compiled {
            if matches!(output, compile::ClassOutput::Written) {
                continue;
            }
            files.push((
                output::class_path(dest, class, &class.name),
                output.finish(class, &classes)?,
            ));
            if let Some(order) = &order {
                orders.push(order.of(class, 0));
            }
            if let Some(file) = classfile::synthetic::output(class, &classes, dest)? {
                files.push(file);
                if let Some(order) = &order {
                    orders.push(order.of(class, 1));
                }
            }
            written.push(class);
        }
        if let Some(kinds) = &classes.dump_modifiers {
            for index in javac_write_order(&written) {
                let class = &written[index];
                // javac's `getQualifiedName()` is empty for anonymous classes.
                let name = if class.anonymous.is_some() {
                    String::new()
                } else {
                    classes.display_name(&class.name, true)
                };
                eprint!(
                    "{}",
                    console::text(&output::dump_modifiers(kinds, &name, &files[index].1)?)
                );
            }
        }
        if let Some(module) = descriptor {
            files.push(module.class_file(binary, &classes, dest)?);
            orders.push((3, 0, 0));
        }
        if let Some(stream) = stream {
            let (draft, unwritten) = stream
                .finish()
                .ok_or("class file writer exited unexpectedly")?;
            let mut own: Vec<_> = orders
                .into_iter()
                .zip(&files)
                .map(|(order, (path, bytes))| {
                    (parallel::key(order), path.as_path(), bytes.as_slice())
                })
                .chain(
                    unwritten
                        .iter()
                        .flatten()
                        .map(|(key, path, bytes)| (*key, path.as_path(), bytes.as_slice())),
                )
                .collect();
            own.sort_by_key(|(key, _, _)| *key);
            output::write_rest(draft, &own)?;
        } else if split.is_parent() {
            let mut own: Vec<_> = orders
                .into_iter()
                .zip(&files)
                .map(|(order, (path, bytes))| {
                    (parallel::key(order), path.as_path(), bytes.as_slice())
                })
                .collect();
            own.sort_by_key(|(key, _, _)| *key);
            split.write(&own)?;
        } else {
            output::write_files(&files)?;
        }
        console::phase("write");
        drop(split);
        console::phase("wait");
        // A standalone process can leave its encoded classes for the OS to reclaim.
        if !session.in_batch() {
            std::mem::forget(files);
        }
        Ok(())
    }
}

/// Serial compilation tracks each file's outputs and whether it reported diagnostics.
pub struct EarlyOutputs<'u> {
    /// Files completed at each position in compilation order.
    pub ending: Vec<Vec<usize>>,
    /// Indices into `compiled` by file.
    pub outputs: Vec<Vec<usize>>,
    pub noisy: Vec<bool>,
    /// Previous unit's file and the noise before it.
    pub last: Option<(usize, Noise)>,
    pub stream: Option<Streaming<'u>>,
}

impl<'u> EarlyOutputs<'u> {
    /// Encodes and returns clean files completed after `position`. With `stream`, also writes them.
    pub fn encode(
        &mut self,
        position: usize,
        compiled: &mut [(&'u Class, compile::ClassOutput)],
        classes: &'u Classes<'_>,
        dest: &Path,
    ) -> Vec<usize> {
        let mut clean = std::mem::take(&mut self.ending[position]);
        clean.retain(|&file| !self.noisy[file]);
        for &file in &clean {
            let outputs = std::mem::take(&mut self.outputs[file]);
            for &index in &outputs {
                let (class, output) = &mut compiled[index];
                output.encode_early(class, classes);
            }
            if let Some(stream) = &mut self.stream {
                stream.write(file, &outputs, compiled, classes, dest);
            }
        }
        clean
    }
}

/// In serial builds with deferred bodies, write a clean file's classes as soon as it finishes to
/// release the bytes. The draft removes them on build failure.
pub struct Streaming<'u> {
    pub writer: output::Stream,
    pub order: WriteOrder<'u>,
    file_of: HashMap<&'u str, usize>,
    anonymous: HashMap<usize, Vec<&'u Class>>,
    /// Files sent to the writer.
    pub written: Vec<bool>,
    pub sent: bool,
}

impl<'u> Streaming<'u> {
    pub fn start(
        units: &'u [Class],
        origins: &[usize],
        sequence: &[usize],
        classes: &Classes<'_>,
    ) -> Option<Self> {
        let mut anonymous: HashMap<_, Vec<_>> = Default::default();
        for (class, &file) in units.iter().zip(origins) {
            if class.anonymous.is_some() {
                anonymous.entry(file).or_default().push(class);
            }
        }
        Some(Self {
            writer: output::Stream::start()?,
            order: WriteOrder::new(units, sequence, classes),
            file_of: units
                .iter()
                .zip(origins)
                .map(|(class, &file)| (class.name.as_str(), file))
                .collect(),
            anonymous,
            written: vec![false; origins.iter().max().map_or(0, |&file| file + 1)],
            sent: false,
        })
    }

    /// Sends all class files for `file` together. If any are missing or encoding fails, leave
    /// everything for the normal writer to report the error.
    fn write(
        &mut self,
        file: usize,
        outputs: &[usize],
        compiled: &mut [(&'u Class, compile::ClassOutput)],
        classes: &'u Classes<'_>,
        dest: &Path,
    ) {
        use compile::ClassOutput::{Encoded, Written};
        let anonymous = self.anonymous.get(&file).map_or(&[][..], Vec::as_slice);
        let slot = |class: &'u Class| class.anonymous.as_ref().and_then(|a| a.bytecode.get());
        let mut local = Vec::new();
        {
            let mut outputs = classes.local_outputs.borrow_mut();
            for (name, output) in outputs.iter_mut() {
                if self.file_of.get(name.as_str()) != Some(&file) {
                    continue;
                }
                let Ok(class) = classes.get(name) else { return };
                output.encode_early(class, classes);
                local.push(class);
            }
            if local
                .iter()
                .any(|class| !matches!(outputs[&class.name], Encoded(_)))
            {
                return;
            }
        }
        for &class in anonymous {
            if classes.omitted(class) {
                return;
            }
            match slot(class).map(|slot| slot.borrow_mut()) {
                Some(mut slot) if slot.is_some() => {
                    let output = slot.as_mut().unwrap();
                    output.encode_early(class, classes);
                    if !matches!(output, Encoded(_)) {
                        return;
                    }
                }
                _ => return,
            }
        }
        if outputs
            .iter()
            .any(|&index| !matches!(compiled[index].1, Encoded(_)))
        {
            return;
        }
        let named = outputs.iter().map(|&index| compiled[index].0);
        let all: Vec<&'u Class> = named
            .chain(local.iter().copied())
            .chain(anonymous.iter().copied())
            .collect();
        let mut synthetic = Vec::with_capacity(all.len());
        for &class in &all {
            match classfile::synthetic::output(class, classes, dest) {
                Ok(output) => synthetic.push(output),
                Err(_) => return,
            }
        }
        let mut bytes = Vec::with_capacity(all.len());
        for &index in outputs {
            bytes.push(std::mem::replace(&mut compiled[index].1, Written));
        }
        for class in &local {
            bytes.extend(classes.local_outputs.borrow_mut().remove(&class.name));
        }
        for &class in anonymous {
            bytes.extend(slot(class).and_then(|slot| slot.borrow_mut().take()));
        }
        let mut list = Vec::with_capacity(all.len());
        for ((class, output), synthetic) in all.into_iter().zip(bytes).zip(synthetic) {
            let Encoded(bytes) = output else {
                unreachable!()
            };
            list.push((
                parallel::key(self.order.of(class, 0)),
                output::class_path(dest, class, &class.name),
                bytes,
            ));
            if let Some((path, bytes)) = synthetic {
                list.push((parallel::key(self.order.of(class, 1)), path, bytes));
            }
        }
        self.written[file] = true;
        self.sent = true;
        // If the writer thread is unavailable, the build fails when collecting the draft.
        let _ = self.writer.send(list);
    }
}

/// A forked child's class files. Write a clean file once all its units have compiled. Its outputs
/// depend only on classes in that file.
pub struct ChildOutputs<'u, 'd> {
    file_of: HashMap<&'u str, usize>,
    anonymous: HashMap<usize, Vec<&'u Class>>,
    compiled: HashMap<usize, Vec<(&'u Class, compile::ClassOutput)>>,
    local: HashMap<usize, Vec<(&'u Class, compile::ClassOutput)>>,
    emitted: HashSet<usize>,
    pub order: WriteOrder<'u>,
    dest: &'d Path,
}

impl<'u, 'd> ChildOutputs<'u, 'd> {
    pub fn new(
        units: &'u [Class],
        origins: &[usize],
        sequence: &[usize],
        classes: &Classes<'_>,
        dest: &'d Path,
    ) -> Self {
        let mut anonymous: HashMap<_, Vec<_>> = Default::default();
        for (class, &file) in units.iter().zip(origins) {
            if class.anonymous.is_some() {
                anonymous.entry(file).or_default().push(class);
            }
        }
        Self {
            file_of: units
                .iter()
                .zip(origins)
                .map(|(class, &file)| (class.name.as_str(), file))
                .collect(),
            anonymous,
            compiled: Default::default(),
            local: Default::default(),
            emitted: Default::default(),
            order: WriteOrder::new(units, sequence, classes),
            dest,
        }
    }

    pub fn compiled(&mut self, file: usize, class: &'u Class, output: compile::ClassOutput) {
        self.compiled.entry(file).or_default().push((class, output));
    }

    pub fn emit(&mut self, file: usize, split: &mut parallel::Split, classes: &'u Classes<'_>) {
        for (name, output) in classes.local_outputs.take() {
            let Some(&owner) = self.file_of.get(name.as_str()) else {
                continue;
            };
            match classes.get(&name) {
                Ok(class) => self.local.entry(owner).or_default().push((class, output)),
                Err(_) => split.dirty(owner),
            }
        }
        if !self.emitted.insert(file) || split.is_dirty(file) {
            return;
        }
        let mut entries = self.compiled.remove(&file).unwrap_or_default();
        entries.extend(self.local.remove(&file).unwrap_or_default());
        for &class in self.anonymous.get(&file).into_iter().flatten() {
            if classes.omitted(class) {
                continue;
            }
            match class
                .anonymous
                .as_ref()
                .and_then(|a| a.bytecode.get())
                .and_then(|s| s.borrow_mut().take())
            {
                Some(output) => entries.push((class, output)),
                None => return split.dirty(file),
            }
        }
        let mut list = Vec::with_capacity(entries.len());
        for (class, output) in entries {
            let bytes = output.finish(class, classes).and_then(|bytes| {
                Ok((
                    bytes,
                    classfile::synthetic::output(class, classes, self.dest)?,
                ))
            });
            let Ok((bytes, synthetic)) = bytes else {
                return split.dirty(file);
            };
            list.push((
                parallel::key(self.order.of(class, 0)),
                output::class_path(self.dest, class, &class.name),
                bytes,
            ));
            if let Some((path, bytes)) = synthetic {
                list.push((parallel::key(self.order.of(class, 1)), path, bytes));
            }
        }
        split.write_file(file, list);
    }

    /// Writes clean files that were not reported during compilation.
    pub fn finish(mut self, split: &mut parallel::Split, classes: &'u Classes<'_>) {
        for file in split.clean_files() {
            self.emit(file, split, classes);
        }
        // Freeing inherited tables would write to shared pages.
        std::mem::forget(self);
    }
}

/// Serial class file write order. Named classes follow compilation order, then local classes,
/// anonymous classes in unit order and finally the module.
pub struct WriteOrder<'u> {
    position: HashMap<&'u str, u64>,
    index: HashMap<&'u str, u64>,
    local: HashSet<&'u str>,
}

impl<'u> WriteOrder<'u> {
    fn new(units: &'u [Class], sequence: &[usize], classes: &Classes<'_>) -> Self {
        Self {
            position: sequence
                .iter()
                .enumerate()
                .map(|(position, &i)| (units[i].name.as_str(), position as u64))
                .collect(),
            index: units
                .iter()
                .enumerate()
                .map(|(i, class)| (class.name.as_str(), i as u64))
                .collect(),
            local: units
                .iter()
                .map(|class| class.name.as_str())
                .filter(|name| classes.local_hosts.contains_key(name))
                .collect(),
        }
    }

    pub fn of(&self, class: &Class, sub: u8) -> parallel::Order {
        let name = class.name.as_str();
        if class.anonymous.is_some() {
            (2, self.index.get(name).copied().unwrap_or(u64::MAX), sub)
        } else if self.local.contains(name) {
            // Serial order comes from a hash table. Stable sorting preserves it.
            (1, 0, 0)
        } else {
            (0, self.position.get(name).copied().unwrap_or(u64::MAX), sub)
        }
    }
}

/// javac writes each top-level class after its nested classes. `Lower` adds them while translating
/// the class body.
fn javac_write_order(classes: &[&Class]) -> Vec<usize> {
    fn visit(index: usize, classes: &[&Class], done: &mut [bool], order: &mut Vec<usize>) {
        done[index] = true;
        let name = &classes[index].name;
        for child in 0..classes.len() {
            if !done[child] && classes[child].enclosing.as_ref() == Some(name) {
                visit(child, classes, done, order);
            }
        }
        order.push(index);
    }
    let names: HashSet<_> = classes.iter().map(|c| &c.name).collect();
    let mut done = vec![false; classes.len()];
    let mut order = Vec::with_capacity(classes.len());
    for root in 0..classes.len() {
        let enclosed = classes[root]
            .enclosing
            .as_ref()
            .is_some_and(|e| names.contains(e));
        if !done[root] && !enclosed {
            visit(root, classes, &mut done, &mut order);
        }
    }
    order
}
