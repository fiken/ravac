use super::{Code, ConstantPool, Result, attribute, count, u2};
use crate::syntax::{Class, Method, STATIC, Type};

#[derive(Clone, Copy)]
pub(crate) struct DebugOptions {
    pub source: bool,
    pub coverage: bool,
    pub lines: bool,
    pub vars: bool,
}

impl Default for DebugOptions {
    fn default() -> Self {
        Self {
            source: true,
            coverage: false,
            lines: true,
            vars: false,
        }
    }
}

impl DebugOptions {
    pub fn parse(arg: &str) -> Option<Self> {
        let mut options = Self {
            source: false,
            coverage: false,
            lines: false,
            vars: false,
        };
        match arg {
            "-g" => {
                return Some(Self {
                    vars: true,
                    ..Self::default()
                });
            }
            "-g:none" => return Some(options),
            _ => {}
        }
        // Like javac's `split(",+")`, commas may repeat and end the list.
        let list = arg.strip_prefix("-g:")?;
        let kinds = list.trim_end_matches(',');
        for (i, part) in kinds.split(',').enumerate() {
            match part {
                "lines" => options.lines = true,
                "source" => options.source = true,
                "vars" => options.vars = true,
                "" if i > 0 || kinds != list => {}
                _ => return None,
            }
        }
        Some(options)
    }
}

/// The line table's length and its last entry.
pub(super) type LineMark = (usize, Option<(usize, u16)>);

/// The line table before a block statement.
pub struct BlockLines {
    pub(super) start: usize,
    pub(super) mark: LineMark,
}

#[derive(Default)]
pub(super) struct DebugTables {
    lines: Vec<(usize, u16)>,
    coverage: Vec<(usize, usize, u32, u32, u16)>,
    locals: Vec<LocalRange>,
    open: Vec<(usize, LocalRange)>,
    /// The line table where javac last recorded a line without code after it.
    pub(super) settled: Option<(usize, LineMark)>,
}

#[derive(Clone)]
struct LocalRange {
    start: usize,
    end: usize,
    slot: usize,
    name: String,
    ty: Type,
}

fn source_name(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('<')
}

impl Code {
    /// Closes open ranges at method end and adds parameters in slot order, as in javac.
    pub(super) fn close_method_locals(
        &mut self,
        class: &Class,
        method: &Method,
        classes: &crate::classpath::Classes<'_>,
    ) -> crate::syntax::Result<()> {
        let closed = self.debug.locals.len();
        self.close_locals(0);
        self.parameter_ranges(class, method, classes)?;
        self.debug.locals[closed..].sort_by_key(|var| var.slot);
        Ok(())
    }

    fn parameter_ranges(
        &mut self,
        class: &Class,
        method: &Method,
        classes: &crate::classpath::Classes<'_>,
    ) -> crate::syntax::Result<()> {
        let mut slot = 0;
        if method.flags & STATIC == 0 {
            self.local_range(0, slot, "this", &class.declaration_type());
            slot += 1;
        }
        if method.flags & 0x0040 != 0 {
            return Ok(());
        }
        if method.name == "<init>"
            && let Some(owner) = class.outer_instance()
        {
            // javac omits the synthetic parameter in private classes.
            if method.flags & crate::syntax::SYNTHETIC != 0 {
                self.local_range(0, slot, "x0", &Type::Object(owner.into()));
            } else if class.flags & crate::syntax::PRIVATE == 0 {
                let name = classes.outer_field(class)?;
                self.local_range(0, slot, &name, &Type::Object(owner.into()));
            }
            slot += 1;
        }
        for (name, ty) in &method.params {
            self.local_range(0, slot, name, ty);
            slot += ty.width() as usize;
        }
        Ok(())
    }

    pub fn cover(&mut self, start: usize, source: Option<(u32, u32)>, flags: u16) {
        if let Some((lo, hi)) = source
            && start < self.position()
        {
            self.debug
                .coverage
                .push((start, self.position(), lo, hi, flags));
        }
    }

    pub fn mark_line(&mut self, line: Option<u16>) {
        let Some(line) = line else { return };
        // Matches javac's `Code.addLineNumber`.
        let pc = self.position();
        add_line(&mut self.debug.lines, pc, line);
    }

    /// javac's `Code.entryPoint` records the pending line.
    pub fn settle_line(&mut self) {
        self.debug.settle_line(self.position());
    }

    pub fn block_lines(&self) -> BlockLines {
        BlockLines {
            start: self.position(),
            mark: self.debug.line_mark(),
        }
    }

    pub fn start_local(&mut self, scope: usize, slot: usize, name: &str, ty: &Type) {
        if !source_name(name) {
            return;
        }
        if self.debug.open.iter().any(|(_, v)| v.slot == slot) {
            return;
        }
        self.debug.open.push((
            scope,
            LocalRange {
                start: self.position(),
                end: 0,
                slot,
                name: name.into(),
                ty: ty.clone(),
            },
        ));
    }

    pub fn close_locals(&mut self, scope: usize) {
        self.close_local_range(scope, usize::MAX);
    }

    /// Closes variables with indices in `from..to`.
    pub fn close_local_range(&mut self, from: usize, to: usize) {
        let end = self.position();
        for (_, mut var) in self
            .debug
            .open
            .extract_if(.., |(depth, _)| *depth > from && *depth <= to)
        {
            if var.start < end {
                var.end = end;
                self.debug.locals.push(var);
            }
        }
    }

    pub fn local_range(&mut self, start: usize, slot: usize, name: &str, ty: &Type) {
        let end = self.position();
        if start < end && source_name(name) {
            self.debug.locals.push(LocalRange {
                start,
                end,
                slot,
                name: name.into(),
                ty: ty.clone(),
            });
        }
    }
}

impl DebugTables {
    pub(super) fn has_local_ranges(&self) -> bool {
        !self.locals.is_empty()
    }

    pub(super) fn has_line_after(&self, pc: usize) -> bool {
        self.lines.iter().any(|&(at, _)| at > pc)
    }

    pub(super) fn line_mark(&self) -> LineMark {
        (self.lines.len(), self.lines.last().copied())
    }

    /// Drops the entries added since `mark`, which can have replaced its last one.
    pub(super) fn restore_lines(&mut self, (len, last): LineMark) {
        self.lines.truncate(len.saturating_sub(1));
        self.lines.extend(last);
    }

    /// javac keeps the line entry of a `goto` it elides and of a loop's start.
    pub(super) fn settle_line(&mut self, pc: usize) {
        self.settled = Some((pc, self.line_mark()));
    }

    /// Brings back the line table settled at `pc`.
    pub(super) fn restore_settled(&mut self, pc: usize) -> bool {
        match self.settled {
            Some((at, mark)) if at == pc => self.restore_lines(mark),
            _ => return false,
        }
        true
    }

    /// Drops a line entry at `pc` that no code follows, unless it is settled.
    pub(super) fn drop_pending_line(&mut self, pc: usize) -> bool {
        if self.restore_settled(pc) {
            return false;
        }
        if self.lines.last().is_some_and(|last| last.0 == pc) {
            self.lines.pop();
        }
        true
    }

    /// Code from `start` to `end` was removed, like javac's `adjustAliveRanges`.
    pub(super) fn retract(&mut self, start: usize, end: usize) {
        self.lines.retain(|(pc, _)| *pc <= start);
        self.settled = self.settled.filter(|(pc, _)| *pc <= start);
        for range in &mut self.locals {
            if range.end > start && range.end <= end {
                range.end = start;
            }
        }
        self.locals.retain(|r| r.start < r.end);
        for (_, range) in &mut self.open {
            range.start = range.start.min(start);
        }
    }
    pub(super) fn relocate(&mut self, offsets: &[usize], ranges: &super::branches::LocalRanges) {
        for (start, end, ..) in &mut self.coverage {
            *start = offsets[*start];
            *end = offsets[*end];
        }
        let mut lines = Vec::new();
        for (pc, line) in self.lines.drain(..) {
            let pc = offsets[pc];
            if lines.last().is_some_and(|&(old, _)| old == pc) {
                lines.pop();
            }
            lines.push((pc, line));
        }
        self.lines = lines;
        for (_, var) in &mut self.open {
            var.start = offsets[var.start];
        }
        let locals = std::mem::take(&mut self.locals);
        for mut var in locals {
            if let Some(spans) = ranges.get(&(var.start, var.end, var.slot)) {
                for &(start, end) in spans {
                    self.locals.push(LocalRange {
                        start,
                        end,
                        ..var.clone()
                    });
                }
            } else {
                var.start = offsets[var.start];
                var.end = offsets[var.end];
                if var.start < var.end {
                    self.locals.push(var);
                }
            }
        }
    }

    pub(super) fn append(&mut self, other: Self, base: usize) {
        self.coverage.extend(
            other
                .coverage
                .into_iter()
                .map(|(start, end, lo, hi, flags)| (start + base, end + base, lo, hi, flags)),
        );
        for (pc, line) in other.lines {
            add_line(&mut self.lines, base + pc, line);
        }
        self.open
            .extend(other.open.into_iter().map(|(depth, mut var)| {
                var.start += base;
                (depth, var)
            }));
        self.locals.extend(other.locals.into_iter().map(|mut var| {
            var.start += base;
            var.end += base;
            var
        }));
    }

    pub(super) fn encode(
        mut self,
        len: usize,
        pool: &mut ConstantPool,
        coverage: bool,
    ) -> Result<(usize, Vec<u8>)> {
        let mut out = Vec::new();
        let mut n = 0;
        self.lines.retain(|&(pc, _)| pc < len);
        if !self.lines.is_empty() {
            let mut table = Vec::new();
            count(&mut table, self.lines.len())?;
            for (pc, line) in self.lines {
                count(&mut table, pc)?;
                u2(&mut table, line);
            }
            attribute(&mut out, pool.utf("LineNumberTable"), table)?;
            n += 1;
        }
        if coverage {
            self.coverage
                .retain(|&(start, end, ..)| start < end && end <= len);
            let mut table = Vec::new();
            count(&mut table, self.coverage.len())?;
            for (start, end, lo, hi, flags) in self.coverage {
                count(&mut table, start)?;
                count(&mut table, end - 1)?;
                super::u4(&mut table, lo);
                super::u4(&mut table, hi);
                u2(&mut table, flags);
            }
            attribute(&mut out, pool.utf("CharacterRangeTable"), table)?;
            n += 1;
        }
        if self.locals.is_empty() {
            return Ok((n, out));
        }
        for generic in [false, true] {
            let mut table = vec![0, 0];
            let mut entries = 0u16;
            for var in &self.locals {
                let desc = var.ty.descriptor();
                let ty = if generic {
                    let sig = var.ty.signature();
                    if sig == desc || !var.ty.denotable() {
                        continue;
                    }
                    sig
                } else {
                    desc
                };
                count(&mut table, var.start)?;
                count(&mut table, var.end - var.start)?;
                u2(&mut table, pool.utf(&var.name));
                u2(&mut table, pool.descriptor(&ty));
                count(&mut table, var.slot)?;
                entries = entries.checked_add(1).ok_or("too many debug locals")?;
            }
            if entries != 0 {
                table[..2].copy_from_slice(&entries.to_be_bytes());
                let name = if generic {
                    "LocalVariableTypeTable"
                } else {
                    "LocalVariableTable"
                };
                attribute(&mut out, pool.utf(name), table)?;
                n += 1;
            }
        }
        Ok((n, out))
    }
}

fn add_line(lines: &mut Vec<(usize, u16)>, pc: usize, line: u16) {
    if lines.last().is_some_and(|last| last.0 == pc) {
        lines.pop();
    }
    if lines.last().is_none_or(|last| last.1 != line) {
        lines.push((pc, line));
    }
}

impl DebugTables {
    pub(super) fn shift(&mut self, map: &impl Fn(usize) -> usize) {
        for (start, end, ..) in &mut self.coverage {
            *start = map(*start);
            *end = map(*end);
        }
        for (pc, _) in &mut self.lines {
            *pc = map(*pc);
        }
        for var in self
            .locals
            .iter_mut()
            .chain(self.open.iter_mut().map(|(_, v)| v))
        {
            var.start = map(var.start);
            var.end = map(var.end);
        }
    }
}
