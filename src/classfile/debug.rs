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

/// Source positions for `CharacterRangeTable`.
#[derive(Clone, Copy)]
pub struct CoverageRange {
    pub start: u32,
    pub end: u32,
    /// The start without the captured arguments, if Lower places them after the whole nest.
    pub own: Option<u32>,
}

impl From<(u32, u32)> for CoverageRange {
    fn from((start, end): (u32, u32)) -> Self {
        Self { start, end, own: None }
    }
}

#[derive(Default)]
pub(super) struct DebugTables {
    lines: Vec<(usize, u16)>,
    coverage: Vec<(usize, usize, CoverageRange, u16)>,
    locals: Vec<LocalRange>,
    open: Vec<(usize, LocalRange)>,
    /// Where the last `goto` was removed, and the ranges over it as they were before.
    retracted: (usize, Vec<LocalRange>),
    /// First position that needed no entry because it repeats the line of the only one.
    repeated: Option<usize>,
    /// javac's `pendingStatPos`: the line that the next instruction starts.
    pub(super) pending: Option<u16>,
    /// How many lines began before the first instruction, up to two.
    starts: u8,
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

    pub fn cover(&mut self, start: usize, end: usize, source: Option<CoverageRange>, flags: u16) {
        if let Some(range) = source
            && start < end
            && self.skipped == 0
        {
            self.debug.coverage.push((start, end, range, flags));
        }
    }

    pub(crate) fn has_captures(&self) -> bool {
        self.debug.coverage.iter().any(|(_, _, range, _)| range.own.is_some())
    }

    /// Lower's TreeMaker, which positions captured arguments, ended at `position`.
    pub(super) fn place_captures(&mut self, position: u32) {
        for (_, _, range, _) in &mut self.debug.coverage {
            if let Some(own) = range.own {
                range.start = own.min(position);
            }
        }
    }

    /// Removes the entry just added for code since `start`.
    pub fn uncover(&mut self, start: usize) {
        self.debug.coverage.pop_if(|entry| entry.0 >= start);
    }

    /// Marks the entry just added for the code since `start` as a flow target.
    pub fn cover_target(&mut self, start: usize) {
        let end = self.position();
        if let Some(entry) = self.debug.coverage.last_mut()
            && (entry.0, entry.1) == (start, end)
        {
            entry.3 |= 0x10;
        }
    }

    /// javac's `Code.statBegin`. Statements it skips as dead leave no line.
    pub fn mark_line(&mut self, line: Option<u16>) {
        if line.is_some() && self.skipped == 0 {
            if self.bytes.is_empty() {
                self.debug.starts = (self.debug.starts + 1).min(2);
            }
            self.debug.pending = line;
        }
    }

    /// javac's `Code.markStatBegin`.
    #[inline]
    pub fn settle_line(&mut self) {
        if let Some(line) = self.debug.pending.take()
            && !self.dead
        {
            self.debug.add_line(self.bytes.len(), line);
        }
    }

    /// Settles the line of a `goto` to here that javac emits and later drops.
    pub fn settle_dropped_goto(&mut self) {
        if self.adopting != Some(self.bytes.len()) {
            self.settle_line();
            self.adopting = Some(self.bytes.len());
            self.elided = self.bytes.len();
        }
    }

    /// Gen's `unwind` reads the position for each `try` that a jump leaves, which lands pending
    /// jumps here.
    pub fn leave_try(&mut self) {
        self.adopting = None;
    }

    /// Moves the start of the first statement, unless its first expression began a line itself.
    pub fn set_first_line(&mut self, line: Option<u16>) {
        if let Some(line) = line.filter(|_| self.debug.starts < 2) {
            self.debug.set_first_line(line);
        }
    }

    pub fn line_state(&self) -> LineState {
        let pc = self.position();
        let last = self.debug.lines.last().filter(|&&(at, _)| at == pc);
        LineState { pc, line: last.map(|&(_, line)| line), pending: self.debug.pending }
    }

    pub fn pending_line(&self) -> Option<u16> {
        self.debug.pending
    }

    pub fn set_pending_line(&mut self, line: Option<u16>) {
        self.debug.pending = line;
    }

    /// Gives the code since `pc`, which started with `pending`, another line to start with.
    pub fn begin_line_at(&mut self, pc: usize, pending: Option<u16>, line: Option<u16>) {
        let Some(line) = line.filter(|_| !self.dead) else {
            return;
        };
        let lines = &mut self.debug.lines;
        let mut i = lines.partition_point(|&(at, _)| at < pc);
        if let Some(&(at, own)) = lines.get(i)
            && at == pc
        {
            if pending != Some(own) {
                return;
            }
            lines.remove(i);
        }
        if i == 0 || lines[i - 1].1 != line {
            lines.insert(i, (pc, line));
            i += 1;
        }
        if lines.get(i).is_some_and(|next| next.1 == line) {
            lines.remove(i);
        }
    }

    pub fn drop_lines(&mut self) {
        self.debug.lines.clear();
        self.debug.pending = None;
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

/// The lines at the end of the code.
pub struct LineState {
    pc: usize,
    line: Option<u16>,
    pending: Option<u16>,
}

impl DebugTables {
    /// Gives the last instruction, at `pc`, another line.
    pub(super) fn set_last_line(&mut self, pc: usize, line: Option<u16>) {
        self.lines.pop_if(|last| last.0 == pc);
        if let Some(line) = line
            && self.lines.last().is_none_or(|last| last.1 != line)
        {
            self.lines.push((pc, line));
        }
    }

    pub(super) fn has_local_ranges(&self) -> bool {
        !self.locals.is_empty()
    }

    pub(super) fn has_line_after(&self, pc: usize) -> bool {
        self.lines.iter().any(|&(at, _)| at > pc)
    }

    /// Leaves the line that starts at `pc`, where the code ends, to the next instruction.
    pub(super) fn reopen_line(&mut self, pc: usize) {
        if self.pending.is_none()
            && let Some((_, line)) = self.lines.pop_if(|&mut (at, _)| at == pc)
        {
            self.pending = Some(line);
        }
    }

    pub(super) fn restore_lines(&mut self, state: LineState) {
        self.lines.pop_if(|&mut (at, _)| at == state.pc);
        self.lines.extend(state.line.map(|line| (state.pc, line)));
        self.pending = state.pending;
    }

    /// Code from `start` to `end` was removed, like javac's `adjustAliveRanges`.
    pub(super) fn retract(&mut self, start: usize, end: usize) {
        self.lines.retain(|(pc, _)| *pc <= start);
        self.retracted = (start, vec![]);
        for range in &mut self.locals {
            if range.end > start && range.end <= end {
                self.retracted.1.push(range.clone());
                range.end = start;
            }
        }
        self.locals.retain(|r| r.start < r.end);
        for (from, to, ..) in &mut self.coverage {
            *from = (*from).min(start);
            *to = (*to).min(start);
        }
        for (_, range) in &mut self.open {
            range.start = range.start.min(start);
        }
    }
    pub(super) fn forget_retracted(&mut self) {
        self.retracted.1.clear();
    }

    /// A `goto` at `pc` takes the place of the one removed there.
    pub(super) fn reinstate(&mut self, pc: usize) {
        if self.retracted.0 != pc {
            return;
        }
        for old in std::mem::take(&mut self.retracted.1) {
            let same = |r: &&mut LocalRange| (r.start, r.end, r.slot) == (old.start, pc, old.slot);
            if let Some(range) = self.locals.iter_mut().find(same) {
                range.end = old.end;
            } else {
                self.locals.push(old);
            }
        }
    }
    pub(super) fn relocate(&mut self, offsets: &[usize], ranges: &super::branches::LocalRanges) {
        for (start, end, ..) in &mut self.coverage {
            *start = offsets[*start];
            *end = offsets[*end];
        }
        for (pc, line) in std::mem::take(&mut self.lines) {
            self.add_line(offsets[pc], line);
        }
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
        if base == 0 && other.lines.first().is_some_and(|line| line.0 == 0) {
            self.starts = 2;
        }
        self.coverage.extend(
            other
                .coverage
                .into_iter()
                .map(|(start, end, range, flags)| (start + base, end + base, range, flags)),
        );
        for (pc, line) in other.lines {
            self.add_line(base + pc, line);
        }
        self.pending = other.pending.or(self.pending);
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
            for (start, end, range, flags) in self.coverage {
                count(&mut table, start)?;
                count(&mut table, end - 1)?;
                super::u4(&mut table, range.start);
                super::u4(&mut table, range.end);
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

impl DebugTables {
    /// javac's `Code.addLineNumber`.
    fn add_line(&mut self, pc: usize, line: u16) {
        let lines = &mut self.lines;
        if lines.last().is_some_and(|last| last.0 == pc) {
            lines.pop();
        }
        if lines.last().is_none_or(|last| last.1 != line) {
            lines.push((pc, line));
        } else if lines.len() == 1 {
            self.repeated.get_or_insert(pc);
        }
    }

    /// Changes the line that the code starts with.
    fn set_first_line(&mut self, line: u16) {
        let [(0, first), rest @ ..] = &mut self.lines[..] else {
            return;
        };
        let old = std::mem::replace(first, line);
        if old == line {
            return;
        }
        let next = rest.first().copied();
        if let Some(pc) = self.repeated.filter(|&pc| next.is_none_or(|next| pc < next.0)) {
            self.lines.insert(1, (pc, old));
        } else if next.is_some_and(|next| next.1 == line) {
            self.lines.remove(1);
        }
    }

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
