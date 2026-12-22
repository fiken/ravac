mod bootstrap;
pub(crate) use bootstrap::LambdaMember;
mod branches;
pub(crate) use branches::SwitchEdge;
mod bridge;
mod debug;
mod lambda_bodies;
pub(crate) mod synthetic;
pub(crate) use debug::{CoverageRange, DebugOptions};
mod annotations;
mod module;
mod pool;
mod pool_order;
mod ranges;
use crate::messages::{diag, msg};
use pool::Constant;
pub use pool::{ConstantPool, PrimitiveLabel};
mod class_gen;
mod wide_frames;
pub use class_gen::{ClassGen, LambdaMark, PoolCheckpoint};
/// `compile` still calls the class generator `Pool`.
pub type Pool = ClassGen;
use crate::classpath::Classes;
use crate::hash::{HashMap, HashSet};
pub(crate) use annotations::{AnnotationScope, LocalTarget};
pub(crate) use module::{ACC_TRANSITIVE, ModuleOutput, encode_module};
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::rc::Rc;

use crate::syntax::{Class, Literal, LocalInitializer, Result, Type};

pub(crate) const MAX_CODE: usize = 65535;
/// Longest string constant javac accepts, in UTF-16 code units.
pub const MAX_STRING_LENGTH: usize = 65535;

/// Class file limit exceeded during encoding, with javac's diagnostic key.
pub enum Limit {
    Pool,
    Utf8(String),
}

impl Limit {
    pub fn message(&self, raw: bool) -> String {
        match (self, raw) {
            (Self::Pool, _) => diag!(raw, "compiler.err.limit.pool"),
            (Self::Utf8(prefix), _) => diag!(raw, "compiler.err.limit.string.overflow", prefix),
        }
    }
}

fn u2(out: &mut Vec<u8>, value: u16) {
    out.extend(value.to_be_bytes());
}

fn u4(out: &mut Vec<u8>, value: u32) {
    out.extend(value.to_be_bytes());
}

fn count(out: &mut Vec<u8>, n: usize) -> Result<()> {
    u2(
        out,
        u16::try_from(n).map_err(|_| "class file limit exceeded")?,
    );
    Ok(())
}

/// `LambdaMetafactory.altMetafactory` supports serialization, marker interfaces and bridges whose
/// erasure differs from the functional method's.
#[derive(Clone, Default, PartialEq, Eq, Hash)]
pub struct AlternateFactory {
    pub serializable: bool,
    pub markers: Vec<String>,
    pub bridges: Vec<String>,
}

/// One `if` in `$deserializeLambda$` (javac's `addDeserializationCase`).
#[derive(PartialEq)]
pub struct DeserializeCase {
    pub implementation: (u8, String, String, String),
    pub interface: String,
    pub method: String,
    pub method_descriptor: String,
    pub captured: Vec<Type>,
    pub factory: u16,
    /// Source offset of the lambda or method reference.
    pub site: usize,
    /// Source offset of the outermost enclosing lambda, or `site`.
    pub order: usize,
}

fn intersects(ty: &Type) -> bool {
    match ty {
        Type::Array(element, _) => intersects(element),
        _ => ty.intersection_bounds().is_some(),
    }
}

fn frame_type(ty: &Type) -> Type {
    match ty {
        Type::Extends(bound) => frame_type(bound),
        Type::Super(_) | Type::Wildcard => Type::Object("java/lang/Object".into()),
        _ => ty.clone(),
    }
}

/// JVMS 4.7.4. Compare encoded verification types, so erasure, slotless
/// constants and uninitialized values are handled exactly as in a full frame.
/// The first frame is explicit since its implicit predecessor depends on the method descriptor.
fn frame_header(
    table: &mut Vec<u8>,
    delta: usize,
    stack: usize,
    locals: usize,
    encoded: &[u8],
    previous: Option<(usize, &[u8])>,
) -> Result<()> {
    if let Some((old, bytes)) = previous
        && locals <= usize::from(u16::MAX)
    {
        if stack <= 1 && locals == old && encoded == bytes {
            if delta < 64 {
                table.push((stack * 64 + delta) as u8);
            } else {
                table.push(if stack == 0 { 251 } else { 247 });
                count(table, delta)?;
            }
            return Ok(());
        }
        if stack == 0 && locals.abs_diff(old) <= 3 {
            if locals > old && encoded.starts_with(bytes) {
                table.push(251 + (locals - old) as u8);
                count(table, delta)?;
                table.extend_from_slice(&encoded[bytes.len()..]);
                return Ok(());
            }
            if locals < old && bytes.starts_with(encoded) {
                table.push(251 - (old - locals) as u8);
                count(table, delta)?;
                return Ok(());
            }
        }
    }
    table.push(255);
    count(table, delta)?;
    count(table, locals)?;
    table.extend_from_slice(encoded);
    count(table, stack)
}

#[test]
fn stack_map_headers_use_verification_entries_and_offset_deltas() {
    let mut table = Vec::new();
    let prev = Some((2, &[4, 7, 0, 8][..])); // long and a class
    for (delta, stack, n, locals, expected) in [
        (63, 0, 2, &[4, 7, 0, 8][..], &[63][..]),
        (64, 0, 2, &[4, 7, 0, 8], &[251, 0, 64]),
        (63, 1, 2, &[4, 7, 0, 8], &[127]),
        (64, 1, 2, &[4, 7, 0, 8], &[247, 0, 64]),
        (1, 0, 1, &[4], &[250, 0, 1]),
        (2, 0, 5, &[4, 7, 0, 8, 1, 3, 6], &[254, 0, 2, 1, 3, 6]),
        (3, 0, 1, &[1], &[255, 0, 3, 0, 1, 1, 0, 0]),
        (0, 2, 2, &[4, 7, 0, 8], &[255, 0, 0, 0, 2, 4, 7, 0, 8, 0, 2]),
    ] {
        table.clear();
        frame_header(&mut table, delta, stack, n, locals, prev).unwrap();
        assert_eq!(table, expected);
    }
}

fn verification_type(table: &mut Vec<u8>, ty: &Type, pool: &mut ConstantPool) -> Result<()> {
    match ty {
        Type::Char | Type::Byte | Type::Short | Type::Int | Type::Boolean => table.push(1),
        Type::Float => table.push(2),
        Type::Double => table.push(3),
        Type::Long => table.push(4),
        Type::Variable(..)
        | Type::Inference(_)
        | Type::Intersection(_)
        | Type::Member(..)
        | Type::Capture(_) => {
            table.push(7);
            // Intersections headed by a variable erase to Object in
            // method descriptors. The verifier sees that same erasure
            // at a branch, even if the variable has a narrower bound.
            let name = if ty.variable_first() {
                "java/lang/Object".into()
            } else {
                ty.class_name().ok_or("invalid variable bound")?
            };
            u2(table, pool.class(&name));
        }
        Type::Object(name) | Type::Parameterized(name, _) => {
            table.push(7);
            u2(table, pool.class(name));
        }
        Type::Error(Some(original)) => verification_type(table, original, pool)?,
        Type::Error(None) | Type::None => {
            table.push(7);
            u2(table, pool.class("java/lang/Object"));
        }
        Type::Array(..) => {
            table.push(7);
            u2(table, pool.class(&ty.descriptor()));
        }
        Type::Null => table.push(5),
        // An unassigned local reserved for a hoisted pattern binding.
        Type::Wildcard => table.push(0),
        // A lambda parameter inferred from a recursive bound can still carry
        // a wildcard. Use the same erasure for locals as for stack operands.
        Type::Extends(_) | Type::Super(_) => verification_type(table, &frame_type(ty), pool)?,
        Type::Void => return Err("invalid verification type".into()),
    }
    Ok(())
}

/// Give the deferred putfield the first member slot after the store. Keep other constant indices to
/// preserve ldc widths and bytecode positions.
#[derive(Default)]
struct MemberOrder(Vec<u16>);

impl MemberOrder {
    fn for_outer_store(pool: &ConstantPool, first: usize, field: u16) -> Self {
        let end = usize::from(field);
        if first + 1 >= end {
            return Self::default();
        }
        let slots = (first..end)
            .filter(|&i| {
                matches!(
                    pool.items[i],
                    Constant::Field(..) | Constant::Method(..) | Constant::InterfaceMethod(..)
                )
            })
            .map(|i| (i + 1) as u16)
            .collect();
        Self(slots)
    }

    fn apply_to_pool(&self, items: &mut [Constant]) {
        if self.0.len() < 2 {
            return;
        }
        for pair in self.0.windows(2).rev() {
            items.swap(usize::from(pair[0]) - 1, usize::from(pair[1]) - 1);
        }
        for item in items {
            if let Constant::Handle(_, index) = item {
                *index = self.index(*index);
            }
        }
    }

    fn index(&self, old: u16) -> u16 {
        match self.0.binary_search(&old) {
            Ok(i) => *self.0.get(i + 1).unwrap_or(&self.0[0]),
            Err(_) => old,
        }
    }
}

/// An operand held on the stack below a branching subexpression, recorded in its frames.
#[derive(Clone, PartialEq)]
pub enum Held {
    Value(Type),
    Class(u16),
    Uninitialized(usize),
    UninitializedThis,
}

impl Held {
    pub fn value(ty: &Type) -> Self {
        Self::Value(frame_type(ty))
    }
    fn width(&self) -> i32 {
        match self {
            Self::Value(ty) => ty.width(),
            _ => 1,
        }
    }
}

/// Large generated methods often branch repeatedly with identical locals.
/// Avoid an extra allocation for the small frames common in ordinary methods.
#[derive(Clone)]
enum FrameLocals {
    Owned(Vec<Type>),
    Shared(Rc<Vec<Type>>),
}

impl FrameLocals {
    fn new(locals: Vec<Type>, frames: &BTreeMap<usize, Frame>) -> Self {
        if locals.len() < 32 {
            return Self::Owned(locals);
        }
        // Capture equality can ignore the upper bound. Share only concrete
        // entries whose equality implies the same verification type.
        if let Some((_, Frame { locals: Self::Shared(prev), .. })) = frames.last_key_value()
            && prev.len() == locals.len()
            && locals.iter().zip(prev.iter()).all(|(ty, previous)| {
                matches!(
                    ty,
                    Type::Object(_) | Type::Float | Type::Double | Type::Char | Type::Byte
                        | Type::Short | Type::Long | Type::Boolean | Type::Int | Type::Void
                        | Type::Wildcard | Type::Null
                ) && ty == previous
            })
        {
            return Self::Shared(prev.clone());
        }
        Self::Shared(Rc::new(locals))
    }

    fn take(&mut self) -> Vec<Type> {
        match std::mem::replace(self, Self::Owned(Vec::new())) {
            Self::Owned(v) => v,
            Self::Shared(v) => Rc::unwrap_or_clone(v),
        }
    }
}

impl std::ops::Deref for FrameLocals {
    type Target = Vec<Type>;

    fn deref(&self) -> &Vec<Type> {
        match self {
            Self::Owned(v) => v,
            Self::Shared(v) => v,
        }
    }
}

impl std::ops::DerefMut for FrameLocals {
    fn deref_mut(&mut self) -> &mut Vec<Type> {
        match self {
            Self::Owned(v) => v,
            Self::Shared(v) => Rc::make_mut(v),
        }
    }
}

#[derive(Clone)]
struct Frame {
    locals: FrameLocals,
    uninitialized: Vec<LocalMark>,
    stack: Option<Held>,
    /// Top first so an enclosing expression can add operands at the end.
    held: Vec<Held>,
    /// Extra copies of the first held operand. Deeply nested concatenations
    /// can hold the same String below every branch.
    held_repeats: usize,
    held_allocations: bool,
    /// At an entry point, which has a frame without a jump to it.
    entry: bool,
}

/// A local index and the bytecode offset of its allocation, or None for Top.
type LocalMark = (usize, Option<usize>);

/// The allocation of a local that holds `this` before the constructor call.
const UNINITIALIZED_THIS: usize = usize::MAX;

/// Allocations before an attached buffer count backwards from its start.
fn before_buffer(allocation: usize) -> bool {
    allocation > isize::MAX as usize
}

/// The first mark for each local wins. Index the marks once per frame
/// instead of searching them again for every slot in a large switch.
fn local_marks(count: usize, marks: &[LocalMark]) -> Vec<Option<&LocalMark>> {
    if marks.is_empty() {
        return Vec::new();
    }
    let mut by_local = vec![None; count];
    for mark in marks.iter().rev() {
        if let Some(entry) = by_local.get_mut(mark.0) {
            *entry = Some(mark);
        }
    }
    by_local
}

impl Frame {
    fn new(locals: FrameLocals, held: &[Held]) -> Self {
        let mut frame = Self {
            locals,
            uninitialized: vec![],
            stack: None,
            held: Vec::new(),
            held_repeats: 0,
            held_allocations: false,
            entry: false,
        };
        frame.hold_below(held);
        frame
    }

    fn hold_below(&mut self, items: &[Held]) {
        self.held_allocations |= items.iter().any(|item| matches!(item, Held::Uninitialized(_)));
        for item in items.iter().rev() {
            // Capture equality does not compare upper bounds, which can
            // change the verification type. Only fold concrete operands.
            if self.held.len() == 1
                && matches!(item, Held::Class(_) | Held::Value(Type::Object(_) | Type::Int
                    | Type::Long | Type::Float | Type::Double | Type::Null))
                && self.held[0] == *item
            {
                self.held_repeats += 1;
            } else {
                self.held.push(item.clone());
            }
        }
    }

    /// Moves a frame of a buffer appended at `base`, which inherited the operands held at `start`.
    fn rebase(&mut self, base: usize, start: usize) {
        self.map_allocations(|at| match at {
            UNINITIALIZED_THIS => at,
            _ if before_buffer(at) => at.wrapping_add(start),
            _ => at + base,
        });
    }

    fn relocate(&mut self, offsets: impl Fn(usize) -> usize) {
        self.map_allocations(|at| if before_buffer(at) { at } else { offsets(at) });
    }

    fn map_allocations(&mut self, offsets: impl Fn(usize) -> usize) {
        for alloc in self
            .uninitialized
            .iter_mut()
            .filter_map(|(_, at)| at.as_mut())
        {
            *alloc = offsets(*alloc);
        }
        if let Some(Held::Uninitialized(at)) = &mut self.stack {
            *at = offsets(*at);
        }
        // Most frames only hold initialized values. Scanning every operand
        // at each enclosing append costs cubic time for nested branches.
        if self.held_allocations {
            for item in &mut self.held {
                if let Held::Uninitialized(at) = item {
                    *at = offsets(*at);
                }
            }
        }
    }
}

#[derive(PartialEq, Eq)]
struct Handler {
    start: usize,
    end: usize,
    entry: usize,
    exception: String,
    /// The offset for javac's error about a handler beyond 64 KB.
    site: usize,
}

#[derive(Clone, Copy)]
struct OuterStore {
    start: usize,
    end: usize,
    stack: i32,
    pool_start: usize,
    /// The line of the last instruction without the store, if that changes it.
    other_return: Option<Option<u16>>,
}

/// javac's `Gen` cannot describe a call because the class of a parameter is missing.
#[derive(Clone)]
pub struct MissingParameter {
    pub class: String,
    pub offset: usize,
    /// The operands on the stack after the call.
    pub depth: i32,
}

/// A jump that javac does not emit.
pub const NO_JUMP: usize = usize::MAX / 2;

#[derive(Default)]
pub struct Code {
    /// End of the synthetic assertion prologue at the start of <clinit>.
    assertion_init_end: usize,
    /// The stack that this initialization needs.
    assertion_stack: i32,
    debug: debug::DebugTables,
    folded: Vec<(usize, usize, bool)>,
    /// The erased type of an intersection-typed read that ends at this position, where it
    /// differs from the intersection's erasure.
    read: Option<(usize, Type)>,
    helper_uses: Vec<(usize, synthetic::Use)>,
    /// The switches on `$SwitchMap$` keys in compacted code.
    enum_switches: Vec<(usize, synthetic::EnumSwitch)>,
    /// Calls of methods whose descriptors name missing classes, by position.
    missing_parameters: Vec<(usize, MissingParameter)>,
    labeled_goto: bool,
    /// Positions where javac's `Code.fixedPc` keeps a `goto` to the next instruction.
    fixed: Vec<usize>,
    hoisted: Vec<ranges::Scope>,
    /// How many scopes were opened since `hoisted` was last empty.
    scopes: usize,
    /// Where the protected code of each open catch-all handler starts, and the handler.
    catch_alls: Vec<(usize, usize)>,
    ranges: std::cell::RefCell<Option<Box<ranges::Ranges>>>,
    /// Branches landed at `landing.0` since the code last advanced.
    landing: (usize, Vec<usize>),
    /// The landing before `landing`, which a removed `goto` exposes again.
    previous_landing: (usize, Vec<usize>),
    /// Position that only pending jumps reach, where javac's `branch(goto_)` emits no goto.
    adopting: Option<usize>,
    /// The last `goto` emitted at such a position.
    adopted: Option<usize>,
    /// The end of the last `checkcast`.
    cast_end: usize,
    /// Where `elide_goto` last removed a `goto`.
    elided: usize,
    /// The end of the last `goto` that stands for a constant condition.
    constant_end: usize,
    /// Branches javac resolved before a later `goto` could adopt them.
    resolved: Vec<usize>,
    /// javac's `!Code.alive`: no path reaches the position, counting folded conditions.
    dead: bool,
    /// Branches emitted in dead code or folded to never jump.
    dead_jumps: Vec<usize>,
    /// Whether code was emitted where `dead`, which compaction removes.
    unreachable: bool,
    /// Depth of statements javac skips because they start in dead code.
    pub skipped: u32,
    /// Nonzero in code that javac's `Lower` removes.
    pub pruned: u32,
    /// Expected position of a nested buffer's start, for switch padding.
    origin: usize,
    switches: bool,
    distant_jumps: Vec<(usize, usize)>,
    /// javac's `fatcode`: compaction gives every jump a 32-bit offset.
    wide: bool,
    /// With `wide`, the frames after conditional jumps.
    wide_frames: BTreeMap<usize, Frame>,
    /// With `wide`, the types of stored locals.
    wide_stores: BTreeMap<usize, Type>,
    /// With `wide`, the slots of `this` and the parameters.
    parameters: usize,
    /// Compaction found a jump beyond 16 bits.
    far: bool,
    /// The offset of the lambda expression whose body this is.
    pub lambda_site: Option<usize>,
    /// The offset of the `try` whose handlers come next.
    pub try_site: usize,
    blanks: branches::BlankLocals,
    type_annotations: [Vec<annotations::CodeAnnotation>; 2],
    pub initialized_this_at: usize,
    bytes: Vec<u8>,
    depth: i32,
    held: Vec<Held>,
    held_width: i32,
    /// A nested buffer that holds the operands below it itself, see [`Self::nested_attached`].
    attached: bool,
    /// The enclosing offset that an attached buffer's inherited allocations count from.
    inherited_at: usize,
    /// Slots of stashed uninitialized operands, with the offset after the store and the allocation.
    uninitialized_stash: Vec<(usize, usize, usize)>,
    pub max_stack: i32,
    pub max_locals: usize,
    frames: BTreeMap<usize, Frame>,
    handlers: Vec<Handler>,
    pub(crate) record_accessors: Option<Vec<(usize, usize)>>,
    /// The constructor's `this.this$N = this$N` and its required stack depth. Remove it if the
    /// field is omitted. Otherwise fill in the field index during serialization.
    outer_this_store: Option<OuterStore>,
    /// Whether the code has an `ldc` or `ldc_w`.
    loads_constant: bool,
    /// Classes that `Gen` enters for constant expressions, by position.
    class_references: Vec<(usize, u16)>,
    /// The constant pushed by the code's final bytes, which a conversion may replace.
    constant_push: Option<(usize, crate::constant::Constant)>,
    /// Position of the last instruction emitted by `op`, and `max_stack` before it.
    last_op: Option<(usize, i32)>,
}

#[test]
fn shared_frame_locals_are_isolated_when_another_branch_joins() {
    let mut code = Code::default();
    let first = code.mark(vec![Type::Int; 64]);
    code.op(0, 0);
    let second = code.mark(vec![Type::Int; 64]);
    assert!(std::ptr::eq(
        code.frames[&first].locals.as_slice(),
        code.frames[&second].locals.as_slice(),
    ));
    code.mark(vec![Type::Int; 40]);
    assert_eq!(code.frames[&first].locals.as_slice(), vec![Type::Int; 64]);
    assert_eq!(code.frames[&second].locals.as_slice(), vec![Type::Int; 40]);
}

#[test]
fn append_keeps_the_existing_frame_at_a_shared_boundary() {
    for count in [2, 32, 64] {
        let mut outer = Code::default();
        outer.op(0, 0);
        let join = outer.mark(vec![Type::Int]);
        let mut inner = Code::default();
        for _ in 0..count {
            inner.mark(vec![Type::Long]);
            inner.op(0, 0);
        }
        outer.append_expression(inner).unwrap();
        assert_eq!(outer.frames.len(), count);
        assert_eq!(outer.frames[&join].locals.as_slice(), [Type::Int]);
        assert_eq!(outer.frames[&(join + count - 1)].locals.as_slice(), [Type::Long]);
    }
}

impl Code {
    pub fn set_read_type(&mut self, ty: Type) {
        self.read = Some((self.position(), ty));
    }

    /// The erased type of the read that left the value on the stack.
    pub fn read_type(&self) -> Option<&Type> {
        let (at, read) = self.read.as_ref()?;
        (*at == self.position()).then_some(read)
    }

    /// The erased type of a value of type `ty` just emitted.
    pub fn stack_type(&self, ty: &Type) -> Type {
        let read = self.read_type().filter(|_| intersects(ty));
        read.cloned().unwrap_or_else(|| ty.erased())
    }

    pub fn store_outer_this(&mut self, pool: &mut ConstantPool, start: usize, previous_stack: i32) {
        self.indexed(0xb5, 0, -2);
        pool.note_outer_store();
        self.outer_this_store = Some(OuterStore {
            start,
            end: self.position(),
            stack: std::mem::replace(&mut self.max_stack, previous_stack),
            pool_start: pool.items.len(),
            other_return: None,
        });
    }
    /// Sets the line of the final return if the store of `this$N` is removed.
    pub fn return_without_outer_this(&mut self, line: Option<u16>) {
        if let Some(store) = &mut self.outer_this_store {
            store.other_return = Some(line);
        }
    }
    fn fill_outer_store(&mut self, field: u16) {
        if let Some(store) = self.outer_this_store {
            self.bytes[store.end - 2..store.end].copy_from_slice(&field.to_be_bytes());
        }
    }
    pub fn map_frame_locals(&mut self, map: impl Fn(Vec<Type>) -> Vec<Type>) {
        for frame in self.frames.values_mut() {
            frame.locals = FrameLocals::Owned(map(frame.locals.take()));
        }
    }
    pub fn append_expression(&mut self, mut expression: Code) -> Result<()> {
        let read = expression.read.take();
        let read = read.filter(|(at, _)| *at == expression.position());
        if expression.switches {
            // Switch padding assumed the buffer's origin; re-pad, or realign with `nop`s.
            let origin = self.origin + self.position();
            if origin % 4 != expression.origin % 4 && !expression.realign(origin) {
                while (self.origin + self.position()) % 4 != expression.origin % 4 {
                    self.bytes.push(0x00);
                }
            }
            self.switches = true;
        }
        let base = self.position();
        let start = expression.inherited_at;
        if !expression.bytes.is_empty() {
            self.start_line();
            self.read = read.map(|(_, ty)| (base + expression.position(), ty));
        }
        let handler_base = self.handlers.len();
        let entries: Vec<usize> = expression.handlers.iter().map(|h| h.entry).collect();
        self.handlers
            .extend(expression.handlers.into_iter().map(|h| Handler {
                start: h.start + base,
                end: h.end + base,
                entry: h.entry + base,
                exception: h.exception,
                site: h.site,
            }));
        let branch_free = expression.frames.is_empty();
        debug_assert!(branch_free || self.wide == expression.wide);
        if let Some(ranges) = expression.record_accessors.filter(|r| !r.is_empty()) {
            self.record_accessors
                .as_mut()
                .ok_or("record pattern outside its region")?
                .extend(ranges.into_iter().map(|(s, e)| (s + base, e + base)));
        }
        // Bulk loading avoids a tree search per frame in deep expressions.
        // Rebuild only when the incoming map dominates the cost, so a
        // sequence of small appends cannot keep rebuilding a large map.
        let bulk = expression.frames.len() >= 32 && self.frames.len() <= expression.frames.len() / 4
            && self.frames.last_key_value().is_none_or(|(&pc, _)| pc <= base);
        let skip_join = bulk && self.frames.contains_key(&base) && expression.frames.contains_key(&0);
        let frames = expression.frames.into_iter().map(|(pc, mut frame)| {
            frame.rebase(base, start);
            // Exception dispatch clears the operand stack.
            if !self.held.is_empty() && !expression.attached && !entries.contains(&pc) {
                frame.hold_below(&self.held);
            }
            (base + pc, frame)
        });
        if bulk {
            // The maps are ordered and can only overlap at the join.
            // Retain the enclosing frame there, as with or_insert below.
            self.frames = std::mem::take(&mut self.frames).into_iter()
                .chain(frames.skip(usize::from(skip_join)))
                .collect();
        } else {
            for (pc, frame) in frames { self.frames.entry(pc).or_insert(frame); }
        }
        for (pc, mut frame) in expression.wide_frames {
            frame.rebase(base, start);
            if !expression.attached {
                frame.hold_below(&self.held);
            }
            self.wide_frames.insert(base + pc, frame);
        }
        let stores = expression.wide_stores.into_iter();
        self.wide_stores.extend(stores.map(|(pc, ty)| (base + pc, ty)));
        self.parameters = self.parameters.max(expression.parameters);
        self.labeled_goto |= expression.labeled_goto;
        self.loads_constant |= expression.loads_constant;
        self.class_references
            .extend(expression.class_references.into_iter().map(|(pc, class)| (base + pc, class)));
        self.unreachable |= expression.unreachable;
        self.fixed
            .extend(expression.fixed.into_iter().map(|pc| base + pc));
        let resolved = self.resolved.len();
        self.resolved
            .extend(expression.resolved.into_iter().map(|pc| base + pc));
        if let Some(ranges) = self.ranges.get_mut() {
            ranges.resolve(&self.resolved[resolved..]);
        }
        self.dead_jumps
            .extend(expression.dead_jumps.into_iter().map(|pc| base + pc));
        if self.dead && !expression.bytes.is_empty() {
            self.unreachable = true;
        }
        self.dead = expression.dead || self.dead && branch_free;
        for (attrs, batch) in self
            .type_annotations
            .iter_mut()
            .zip(expression.type_annotations)
        {
            for mut entry in batch {
                let annotation = &mut entry.bytes;
                let (at, origin) = match annotation[0] {
                    0x43..=0x4b => (1, base),
                    0x40 | 0x41 if annotation[1..3] == [0, 1] => (3, base),
                    // A catch_target stores an exception table index.
                    0x42 => (1, handler_base),
                    _ => return Err("unsupported local scope inside call argument".into()),
                };
                let relative = u16::from_be_bytes([annotation[at], annotation[at + 1]]);
                let offset = u16::try_from(origin + usize::from(relative))
                    .map_err(|_| "instruction exceeds JVM code limit")?;
                annotation[at..at + 2].copy_from_slice(&offset.to_be_bytes());
                attrs.push(entry);
            }
        }
        let below = if expression.attached { 0 } else { self.held_width };
        let (depth, max_stack) = (self.depth + below, self.max_stack);
        self.max_stack = max_stack.max(depth + expression.max_stack);
        self.depth += expression.depth;
        self.max_locals = self.max_locals.max(expression.max_locals);
        self.blanks.append(expression.blanks, base);
        self.helper_uses.extend(
            expression
                .helper_uses
                .into_iter()
                .map(|(pc, usage)| (base + pc, usage)),
        );
        self.missing_parameters.extend(expression.missing_parameters.into_iter().map(|(pc, missing)| {
            (base + pc, MissingParameter { depth: depth + missing.depth, ..missing })
        }));
        self.distant_jumps.extend(
            expression
                .distant_jumps
                .into_iter()
                .map(|(from, to)| (base + from, base + to)),
        );
        self.folded.extend(
            expression
                .folded
                .into_iter()
                .map(|(s, j, b)| (base + s, base + j, b)),
        );
        self.debug.append(expression.debug, base);
        if let Some((start, value)) = expression.constant_push
            && branch_free
        {
            self.constant_push = Some((base + start, value));
        }
        if let Some((at, max)) = expression.last_op {
            self.last_op = Some((base + at, max_stack.max(depth + max)));
        }
        if expression.adopting.is_some_and(|at| at > 0 && at == expression.bytes.len()) {
            self.adopting = Some(base + expression.bytes.len());
        }
        self.bytes.extend(expression.bytes);
        if expression.cast_end != 0 && expression.cast_end + base == self.bytes.len() {
            self.cast_end = self.bytes.len();
        }
        Ok(())
    }
    /// Like javac's `Code.emitop`, gives an instruction starting here the pending line.
    #[inline]
    fn start_line(&mut self) {
        if !self.dead {
            self.settle_line();
        }
    }
    pub fn op(&mut self, opcode: u8, delta: i32) {
        if opcode != 0xa7 || self.adopting != Some(self.bytes.len()) {
            self.start_line();
        }
        self.unreachable |= self.dead;
        if matches!(opcode, 0xa7 | 0xa9..=0xb1 | 0xbf | 0xc8) {
            self.dead = true;
        }
        self.last_op = Some((self.bytes.len(), self.max_stack));
        self.read = None;
        self.bytes.push(opcode);
        self.depth += delta;
        debug_assert!(self.depth >= 0);
        self.max_stack = (self.depth + self.held_width).max(self.max_stack);
    }
    /// Notes a missing parameter class of the call just emitted.
    pub fn missing_parameter(&mut self, class: String, offset: usize) {
        if !self.dead {
            let depth = self.depth + self.held_width;
            let missing = MissingParameter { class, offset, depth };
            self.missing_parameters.push((self.position() - 1, missing));
        }
    }

    pub fn take_missing_parameters(&mut self) -> impl Iterator<Item = MissingParameter> + use<> {
        std::mem::take(&mut self.missing_parameters).into_iter().map(|(_, missing)| missing)
    }

    /// Removes a trailing one-byte push of `opcode` that ends the code, if there is one.
    pub fn retract_push(&mut self, opcode: u8) -> bool {
        let end = self.bytes.len();
        let Some((at, max_stack)) = self.last_op else {
            return false;
        };
        if self.bytes.last() != Some(&opcode) || at + 1 != end || self.frames.contains_key(&end) {
            return false;
        }
        self.last_op = None;
        self.max_stack = max_stack;
        self.bytes.pop();
        self.cut_ranges();
        self.depth -= 1;
        true
    }
    pub fn ldc(&mut self, index: u16) {
        self.loads_constant = true;
        if let Ok(index) = u8::try_from(index) {
            self.op(0x12, 1);
            self.bytes.push(index);
        } else {
            self.indexed(0x13, index, 1);
        }
    }
    /// Removes dead code and shortens branches. Returns `false` if the code is still too large.
    fn compact(&mut self) -> Result<bool> {
        if self.labeled_goto
            || self.unreachable
            || !self.folded.is_empty()
            || !self.blanks.is_empty()
            || self.wide
        {
            if !self.compact_branches()? {
                return Ok(false);
            }
            if self.far {
                return Ok(true);
            }
            self.folded.clear();
            self.labeled_goto = false;
            self.unreachable = false;
            self.blanks = Default::default();
        }
        Ok(self.bytes.len() <= MAX_CODE)
    }
    pub fn exceeds_size_limit(&mut self) -> Result<bool> {
        Ok((self.wide || self.bytes.len() > MAX_CODE) && !self.compact()?)
    }
    /// Offsets of the `try` statements with a range or handler beyond the size limit.
    pub fn distant_tries(&self) -> impl Iterator<Item = usize> {
        let distant = |h: &&Handler| h.entry.max(h.end) > MAX_CODE;
        self.handlers.iter().filter(distant).map(|h| h.site)
    }
    /// Compiles the method with wide jumps, like javac's `Gen.genMethod` with `fatcode`.
    pub fn use_wide_jumps(&mut self, wide: bool) {
        self.wide = wide;
    }
    pub fn wide(&self) -> bool {
        self.wide
    }
    /// Whether a jump does not fit in 16 bits, for which javac generates the method again.
    pub fn needs_wide_jumps(&mut self) -> Result<bool> {
        // Compaction can lengthen code only by padding switches, by less than a quarter.
        Ok(self.bytes.len() > 1 << 14
            && self.compact()?
            && (self.far || !self.distant_jumps.is_empty()))
    }
    /// Takes the code, leaving an empty buffer for the same method.
    pub fn take(&mut self) -> Code {
        let wide = self.wide;
        std::mem::replace(
            self,
            Code {
                wide,
                ..Code::default()
            },
        )
    }
    pub fn ends_with(&self, instruction: &[u8]) -> bool {
        self.bytes.ends_with(instruction)
    }
    pub fn indexed(&mut self, opcode: u8, index: u16, delta: i32) {
        self.op(opcode, delta);
        u2(&mut self.bytes, index);
        if opcode == 0xc0 {
            self.cast_end = self.bytes.len();
        }
    }
    pub fn ends_in_cast(&self) -> bool {
        self.cast_end != 0 && self.cast_end == self.bytes.len()
    }
    /// RHS branches use a relative stack depth above the initialized receiver.
    pub fn hold_field_receiver(&mut self, class: u16) {
        debug_assert_eq!(self.depth, 1);
        self.hold(Held::Class(class));
    }

    pub fn release_field_receiver(&mut self) {
        self.release(1);
    }

    /// Treats the top operand as held below the relative stack, so that branches inside the next
    /// subexpression record it in their frames.
    pub fn hold(&mut self, item: Held) {
        let width = item.width();
        self.depth -= width;
        debug_assert!(self.depth >= 0);
        self.held_width += width;
        self.held.push(item);
    }

    /// Holds `items`, listed bottom first, which must make up the whole relative stack.
    pub fn hold_below(&mut self, items: Vec<Held>) -> Result<()> {
        if self.depth != items.iter().map(Held::width).sum::<i32>() {
            return Err("operand below a branching argument has no frame type".into());
        }
        self.depth = 0;
        for item in items {
            self.held_width += item.width();
            self.held.push(item);
        }
        Ok(())
    }

    pub fn hold_value(&mut self, ty: &Type) {
        self.hold(Held::Value(frame_type(ty)));
    }

    pub fn release(&mut self, count: usize) {
        for _ in 0..count {
            let item = self.held.pop().expect("released operand was not held");
            let width = item.width();
            self.held_width -= width;
            self.depth += width;
        }
    }

    pub fn restore_held(&mut self, held: Vec<Held>) {
        self.held_width = held.iter().map(Held::width).sum();
        self.held = held;
    }

    /// An empty buffer for a subexpression that is appended later.
    pub fn nested(&self) -> Code {
        Code {
            record_accessors: self.record_accessors.as_ref().map(|_| Vec::new()),
            origin: self.origin + self.position(),
            dead: self.dead,
            skipped: self.skipped,
            pruned: self.pruned,
            wide: self.wide,
            max_locals: self.max_locals,
            ..Code::default()
        }
    }

    /// The stack depth and the number of held operands, for `reset_operands`.
    pub fn operands(&self) -> (i32, usize) {
        (self.depth, self.held.len())
    }

    /// Forgets the operands that abandoned code left behind.
    pub fn reset_operands(&mut self, (depth, held): (i32, usize)) {
        self.release(self.held.len().saturating_sub(held));
        self.depth = depth;
    }

    /// A nested buffer expected to start `ahead` bytes after the current position.
    pub fn nested_ahead(&self, ahead: usize) -> Code {
        Code {
            origin: self.origin + self.position() + ahead,
            ..self.nested()
        }
    }

    /// A nested buffer appended where it is created, with the operands held here held in it too.
    /// A switch expression with `try` inside it can stash them, and its frames record what is left.
    pub fn nested_attached(&self, ahead: usize) -> Code {
        debug_assert_eq!(self.depth, 0);
        let inherited_at = self.position() + ahead;
        let mut held = self.held.clone();
        for item in &mut held {
            if let Held::Uninitialized(at) = item {
                *at = at.wrapping_sub(inherited_at);
            }
        }
        Code {
            held,
            inherited_at,
            held_width: self.held_width,
            attached: true,
            ..self.nested_ahead(ahead)
        }
    }

    pub fn has_frames(&self) -> bool {
        !self.frames.is_empty()
    }

    /// Appends `expression` with `below` held, if its frames need it.
    pub fn append_above(&mut self, below: &Type, expression: Code) -> Result<()> {
        if expression.frames.is_empty() {
            return self.append_expression(expression);
        }
        self.hold_value(below);
        let result = self.append_expression(expression);
        self.release(1);
        result
    }

    pub fn held_count(&self) -> usize {
        self.held.len()
    }

    pub fn held_items(&self) -> &[Held] {
        &self.held
    }

    /// Removes the value pushed since `start` if it only loads constants, locals and fields, for
    /// javac's `Lower.abstractRval`, which evaluates literals, `this` and final locals again
    /// instead of storing them.
    pub fn cut_pure(&mut self, start: usize) -> Option<Vec<u8>> {
        self.cut_pure_values(start, 1)
    }

    /// Like [`Self::cut_pure`] for `values` operands.
    pub fn cut_pure_values(&mut self, start: usize, values: i32) -> Option<Vec<u8>> {
        let mut pc = start;
        while pc < self.bytes.len() {
            pc += match self.bytes[pc] {
                0x01..=0x08 | 0x0b..=0x0d | 0x1a..=0x1d | 0x22..=0x25 | 0x2a..=0x2d => 1,
                0x10 | 0x12 | 0x15 | 0x17 | 0x19 => 2,
                0x11 | 0x13 | 0xb4 => 3,
                _ => return None,
            };
        }
        if start == self.bytes.len()
            || self.depth < values
            || self.frames.range(start + 1..).next().is_some()
            || self.helper_uses.iter().any(|(at, _)| *at >= start)
            || self.debug.has_line_after(start)
        {
            return None;
        }
        self.depth -= values;
        self.constant_push = None;
        self.last_op = self.last_op.filter(|&(at, _)| at < start);
        let cut = self.bytes.split_off(start);
        self.cut_ranges();
        Some(cut)
    }

    /// Cuts a pure value pushed since `start` and popped right away, returning it without the pop.
    pub fn cut_discarded_value(&mut self, start: usize) -> Option<Vec<u8>> {
        if self.bytes.len() <= start + 1 || self.bytes.last() != Some(&0x57) {
            return None;
        }
        self.bytes.pop();
        self.cut_ranges();
        self.depth += 1;
        let cut = self.cut_pure_values(start, 1);
        if cut.is_none() {
            self.bytes.push(0x57);
            self.depth -= 1;
        }
        cut
    }

    pub fn emit_pure(&mut self, bytes: &[u8]) {
        self.emit_pure_values(bytes, 1);
    }

    pub fn emit_pure_values(&mut self, bytes: &[u8], values: i32) {
        self.unreachable |= self.dead;
        self.start_line();
        self.bytes.extend_from_slice(bytes);
        self.depth += values;
        self.max_stack = self.max_stack.max(self.depth + self.held_width);
    }

    pub fn move_receiver_below(&mut self, value: &Type) {
        if value.width() == 2 {
            self.op(0x5b, 1);
            self.op(0x57, -1);
        } else {
            self.op(0x5f, 0);
        }
    }
    pub fn array_load(&mut self, element: &Type) {
        self.op(
            match element {
                Type::Int => 0x2e,
                Type::Char => 0x34,
                Type::Short => 0x35,
                Type::Float => 0x30,
                Type::Double => 0x31,
                Type::Long => 0x2f,
                Type::Boolean | Type::Byte => 0x33,
                _ => 0x32,
            },
            element.width() - 2,
        );
    }
    pub fn array_store(&mut self, element: &Type) {
        self.op(
            match element {
                Type::Int => 0x4f,
                Type::Char => 0x55,
                Type::Short => 0x56,
                Type::Float => 0x51,
                Type::Double => 0x52,
                Type::Long => 0x50,
                Type::Boolean | Type::Byte => 0x54,
                _ => 0x53,
            },
            -2 - element.width(),
        );
    }
    pub fn allocate_array(
        &mut self,
        descriptor: &str,
        dimensions: usize,
        pool: &mut ClassGen,
    ) -> Result<()> {
        if dimensions == 1 {
            return self.new_array(descriptor, pool);
        }
        let count = u8::try_from(dimensions).map_err(|_| "array exceeds JVM dimension limit")?;
        self.indexed(0xc5, pool.class(descriptor), 1 - i32::from(count));
        self.bytes.push(count);
        Ok(())
    }
    pub fn clone_array(&mut self, ty: Type, pool: &mut ConstantPool) -> Type {
        let descriptor = ty.descriptor();
        self.indexed(
            0xb6,
            pool.method(&descriptor, "clone", "()Ljava/lang/Object;"),
            0,
        );
        if matches!(ty, Type::Array(..)) {
            ty
        } else {
            Type::Object("java/lang/Object".into())
        }
    }
    pub fn new_array(&mut self, descriptor: &str, pool: &mut ClassGen) -> Result<()> {
        let element = descriptor
            .strip_prefix('[')
            .ok_or("expected varargs array")?;
        if element == "V" {
            // Attributes calls to a void vararg that already produced a diagnostic.
            pool.invalid_parameters = true;
            return Ok(());
        } else if let Some(name) = element.strip_prefix('L').and_then(|s| s.strip_suffix(';')) {
            self.indexed(0xbd, pool.class(name), 0);
        } else if element.starts_with('[') {
            self.indexed(0xbd, pool.class(element), 0);
        } else {
            let kind = match element {
                "Z" => 4,
                "C" => 5,
                "F" => 6,
                "D" => 7,
                "B" => 8,
                "S" => 9,
                "I" => 10,
                "J" => 11,
                _ => return Err(format!("invalid array type {element}")),
            };
            self.op(0xbc, 0);
            self.bytes.push(kind);
        }
        Ok(())
    }
    pub fn invoke_dynamic(&mut self, index: u16, delta: i32) {
        self.indexed(0xba, index, delta);
        self.bytes.extend([0, 0]);
    }
    pub fn invoke_interface(&mut self, index: u16, params: usize, delta: i32) -> Result<()> {
        self.indexed(0xb9, index, delta);
        self.bytes.extend([
            u8::try_from(params + 1).map_err(|_| "too many interface call parameters")?,
            0,
        ]);
        Ok(())
    }
    pub fn local(&mut self, opcode: u8, slot: usize, delta: i32) -> Result<()> {
        let wide = u16::try_from(slot).map_err(|_| msg!("compiler.err.limit.locals"))?;
        let short = match opcode {
            0x15..=0x19 => Some(0x1a + (opcode - 0x15) * 4),
            0x36..=0x3a => Some(0x3b + (opcode - 0x36) * 4),
            _ => None,
        };
        match (short, u8::try_from(slot)) {
            (Some(base), Ok(slot @ 0..=3)) => self.op(base + slot, delta),
            (_, Ok(slot)) => {
                self.op(opcode, delta);
                self.bytes.push(slot);
            }
            (_, Err(_)) => {
                self.start_line();
                self.bytes.push(0xc4);
                self.op(opcode, delta);
                u2(&mut self.bytes, wide);
            }
        }
        self.max_locals = self.max_locals.max(slot + delta.unsigned_abs() as usize);
        Ok(())
    }
    pub fn iinc(&mut self, slot: usize, delta: i16) -> Result<()> {
        let wide = u16::try_from(slot).map_err(|_| msg!("compiler.err.limit.locals"))?;
        match (u8::try_from(slot), i8::try_from(delta)) {
            (Ok(slot), Ok(delta)) => {
                self.op(0x84, 0);
                self.bytes.extend([slot, delta as u8]);
            }
            _ => {
                self.start_line();
                self.bytes.push(0xc4);
                self.op(0x84, 0);
                u2(&mut self.bytes, wide);
                self.bytes.extend(delta.to_be_bytes());
            }
        }
        self.max_locals = self.max_locals.max(slot + 1);
        Ok(())
    }
    pub fn literal(&mut self, value: &Literal, pool: &mut ConstantPool) {
        match value {
            Literal::Float(bits) => self.float(f32::from_bits(*bits), pool),
            Literal::Double(bits) => self.double(f64::from_bits(*bits), pool),
            Literal::Long(n) => self.long(*n, pool),
            Literal::Int(n) => self.integer(*n, pool),
            Literal::String(s) => self.ldc(pool.string(s)),
        }
    }
    /// javac's `ImmediateItem.load`.
    pub fn float(&mut self, value: f32, pool: &mut ConstantPool) {
        let start = self.bytes.len();
        if value.to_bits() == 0 || value == 1.0 || value == 2.0 {
            self.op(0x0b + value as u8, 1);
        } else {
            self.ldc(pool.add(Constant::Float(value.to_bits())));
        }
        self.constant_push = Some((start, crate::constant::Constant::Float(value)));
    }
    pub fn double(&mut self, value: f64, pool: &mut ConstantPool) {
        let start = self.bytes.len();
        if value.to_bits() == 0 || value == 1.0 {
            self.op(0x0e + value as u8, 2);
        } else {
            self.indexed(0x14, pool.add(Constant::Double(value.to_bits())), 2);
        }
        self.constant_push = Some((start, crate::constant::Constant::Double(value)));
    }
    pub fn long(&mut self, value: i64, pool: &mut ConstantPool) {
        let start = self.bytes.len();
        match value {
            0 | 1 => self.op(0x09 + value as u8, 2),
            _ => self.indexed(0x14, pool.add(Constant::Long(value)), 2),
        }
        self.constant_push = Some((start, crate::constant::Constant::Long(value)));
    }
    /// Pushes a numeric constant of `ty` like javac's `ImmediateItem`.
    pub fn numeric_constant(
        &mut self,
        value: crate::constant::Constant,
        ty: &Type,
        pool: &mut ConstantPool,
    ) -> bool {
        use crate::constant::Constant as Value;
        match value.cast(ty) {
            Some(Value::Long(n)) => self.long(n, pool),
            Some(Value::Float(n)) => self.float(n, pool),
            Some(Value::Double(n)) => self.double(n, pool),
            Some(Value::Bool(b)) => self.integer(i32::from(b), pool),
            Some(v) => match v.as_int() {
                Some(n) => self.integer(n, pool),
                None => return false,
            },
            None => return false,
        }
        true
    }
    /// The constant pushed right before `at` and its position, unless a branch lands after it.
    pub fn constant_before(&self, at: usize) -> Option<(usize, crate::constant::Constant)> {
        let (start, value) = self.constant_push.clone()?;
        (self.constant_end(start, &value)? == at && self.frames.range(start + 1..).next().is_none())
            .then_some((start, value))
    }
    fn constant_end(&self, start: usize, value: &crate::constant::Constant) -> Option<usize> {
        Some(
            start
                + match value {
                    crate::constant::Constant::Long(0 | 1) => 1,
                    crate::constant::Constant::Long(_) | crate::constant::Constant::Double(_) => {
                        if matches!(self.bytes.get(start), Some(0x0e | 0x0f)) {
                            1
                        } else {
                            3
                        }
                    }
                    _ => match self.bytes.get(start)? {
                        0x02..=0x0d => 1,
                        0x10 | 0x12 => 2,
                        _ => 3,
                    },
                },
        )
    }
    pub fn forget_constant_push(&mut self) {
        self.constant_push = None;
    }
    pub fn ends_with_constant(&self) -> bool {
        !self.dead && self.frames.is_empty() && self.constant_before(self.bytes.len()).is_some()
    }
    /// Removes the constant the code ends with, unless a branch lands after its start.
    pub fn take_constant_push(&mut self) -> Option<crate::constant::Constant> {
        let (start, value) = self.constant_push.take()?;
        let end = start
            + match &value {
                crate::constant::Constant::Long(0 | 1) => 1,
                crate::constant::Constant::Long(_) | crate::constant::Constant::Double(_) => {
                    if matches!(self.bytes.get(start), Some(0x0e | 0x0f)) {
                        1
                    } else {
                        3
                    }
                }
                _ => match self.bytes.get(start)? {
                    0x02..=0x0d => 1,
                    0x10 | 0x12 => 2,
                    _ => 3,
                },
            };
        if end != self.bytes.len() || self.frames.range(start + 1..).next().is_some() {
            return None;
        }
        self.bytes.truncate(start);
        self.cut_ranges();
        self.depth -= value.ty().width();
        if let Some((at, max_stack)) = self.last_op
            && at == start
        {
            self.max_stack = max_stack;
        }
        Some(value)
    }
    pub fn default_value(&mut self, ty: &Type) {
        match ty.original() {
            Type::Float => self.op(0x0b, 1),
            Type::Double => self.op(0x0e, 2),
            Type::Long => self.op(0x09, 2),
            t if t.reference() => self.op(0x01, 1),
            _ => self.op(0x03, 1),
        }
    }
    pub fn load(&mut self, slot: usize, ty: &Type) -> Result<()> {
        let op = match ty.original() {
            Type::Float => 0x17,
            Type::Double => 0x18,
            Type::Long => 0x16,
            t if t.reference() => 0x19,
            _ => 0x15,
        };
        self.local(op, slot, ty.width())
    }
    pub fn store(&mut self, slot: usize, ty: &Type) -> Result<()> {
        let op = match ty.original() {
            Type::Float => 0x38,
            Type::Double => 0x39,
            Type::Long => 0x37,
            t if t.reference() => 0x3a,
            _ => 0x36,
        };
        if self.wide {
            self.wide_stores.insert(self.position(), ty.clone());
        }
        self.local(op, slot, -ty.width())
    }
    pub fn integer(&mut self, value: i32, pool: &mut ConstantPool) {
        let start = self.bytes.len();
        self.push_int(value, pool);
        self.constant_push = Some((start, crate::constant::Constant::Int(value)));
    }
    fn push_int(&mut self, value: i32, pool: &mut ConstantPool) {
        match value {
            -1..=5 => self.op((3 + value) as u8, 1),
            -128..=127 => {
                self.op(0x10, 1);
                self.bytes.push(value as u8);
            }
            -32768..=32767 => self.indexed(0x11, value as u16, 1),
            _ => self.ldc(pool.int(value)),
        }
    }
    pub fn jump(&mut self, opcode: u8, delta: i32) -> usize {
        // javac's `Code.branch` emits nothing in dead code.
        if self.dead && opcode == 0xa7 {
            self.depth += delta;
            return NO_JUMP;
        }
        let pos = self.bytes.len();
        if opcode == 0xa7 && !self.labeled_goto {
            self.labeled_goto = self.frames.contains_key(&pos);
        }
        if opcode == 0xa7 && self.goto_adopted() {
            if self.elided == pos {
                self.debug.reinstate(pos);
            } else {
                self.adopted = Some(pos);
            }
        }
        if self.dead {
            self.dead_jumps.push(pos);
        }
        self.indexed(opcode, 0, delta);
        pos
    }
    /// A wide conditional jump is negated over a `goto_w`, so the code after it needs a frame.
    pub fn fall_through(&mut self, mut locals: Vec<Type>, parameters: usize) {
        debug_assert_eq!(self.depth, 0);
        self.parameters = parameters;
        // Unclaimed trailing slots have the same verification type as
        // omitted ones. Reserve no space for them in each wide frame.
        while locals.last() == Some(&Type::Wildcard) {
            locals.pop();
        }
        locals.shrink_to_fit();
        let frame = Frame::new(FrameLocals::Owned(locals), &self.held);
        self.wide_frames.insert(self.position(), frame);
    }
    /// Tracks a value that dead code does not push.
    pub fn skip_push(&mut self, width: i32) {
        debug_assert!(self.dead);
        self.depth += width;
    }
    pub fn alive(&self) -> bool {
        !self.dead
    }
    pub fn set_alive(&mut self, alive: bool) {
        self.dead = !alive;
    }
    /// Like javac's `Code.entryPoint`, makes the position reachable.
    pub fn enter(&mut self) {
        self.dead = false;
        self.adopting = None;
    }
    pub fn goto(&mut self, target: usize) -> Result<()> {
        let edge = self.jump(0xa7, 0);
        self.patch_jump(edge, target)
    }
    pub fn land(&mut self, branch: usize, locals: Vec<Type>) -> Result<()> {
        debug_assert_eq!(self.depth, 0);
        if branch == NO_JUMP {
            return Ok(());
        }
        self.frame(locals);
        self.patch_jump(branch, self.position())
    }
    pub fn patch_jump(&mut self, branch: usize, target: usize) -> Result<()> {
        if branch == NO_JUMP {
            return Ok(());
        }
        if target == self.position() {
            if !self.dead_jumps.contains(&branch) {
                if self.dead {
                    self.adopting = Some(target);
                }
                self.dead = false;
            }
            if self.landing.0 != target {
                self.previous_landing = std::mem::replace(&mut self.landing, (target, vec![]));
            }
            self.landing.1.push(branch);
        }
        if let Ok(offset) = i16::try_from(target as i64 - branch as i64) {
            self.bytes[branch + 1..branch + 3].copy_from_slice(&offset.to_be_bytes());
        } else {
            self.distant_jumps.push((branch, target));
        }
        if let Some(ranges) = self.ranges.get_mut() {
            ranges.jump(branch, target);
        }
        Ok(())
    }
    pub fn finish_condition(
        &mut self,
        mut jumps: Vec<usize>,
        taken: bool,
        end: usize,
        locals: Vec<Type>,
    ) -> Result<()> {
        debug_assert_eq!(self.depth, 0);
        while let Some(last) = jumps.iter().position(|jump| jump + 3 == self.position())
            && self.elide_goto(jumps[last])
        {
            jumps.remove(last);
        }
        if !jumps.is_empty() {
            let target = self.mark(locals.clone());
            for jump in jumps {
                self.patch_jump(jump, target)?;
            }
        }
        self.op(if taken { 0x04 } else { 0x03 }, 1);
        if end == NO_JUMP {
            return Ok(());
        }
        self.frame(locals).stack = Some(Held::Value(Type::Int));
        self.patch_jump(end, self.position())
    }
    /// Lands `end` after a value of type `ty` that every incoming edge leaves on the stack.
    pub fn land_value(&mut self, end: usize, ty: &Type, locals: Vec<Type>) -> Result<()> {
        if end == NO_JUMP {
            return Ok(());
        }
        self.frame(locals).stack = Some(Held::Value(frame_type(ty)));
        self.patch_jump(end, self.position())
    }
    pub fn mark(&mut self, locals: Vec<Type>) -> usize {
        debug_assert_eq!(self.depth, 0);
        self.frame(locals).entry = true;
        self.position()
    }
    /// javac's `Code.resolve` joins the state at a dropped `goto` with the branches that are
    /// pending here. Branches it resolved before the `goto` keep their frame.
    pub fn join(&mut self, locals: &[Type]) {
        let pos = self.bytes.len();
        if self.landing.0 == pos
            && !self.landing.1.is_empty()
            && let Some(frame) = self.frames.get_mut(&pos)
        {
            merge_frame_locals(&mut frame.locals, locals);
        }
    }
    fn frame(&mut self, locals: Vec<Type>) -> &mut Frame {
        let pos = self.position();
        self.read = None;
        let locals = FrameLocals::new(locals, &self.frames);
        self.frames
            .entry(pos)
            .and_modify(|frame| merge_frame_locals(&mut frame.locals, &locals))
            .or_insert_with(|| Frame::new(locals, &self.held))
    }
    /// The frames after `start` that have the local at `slot`, with its index in each.
    fn frames_with(
        &mut self,
        slot: usize,
        start: usize,
    ) -> impl Iterator<Item = (usize, &mut Frame)> {
        self.frames
            .range_mut((start + 1)..)
            .chain(self.wide_frames.range_mut((start + 1)..))
            .filter_map(move |(_, frame)| {
                let slots = branches::entry_slots(&frame.locals);
                branches::frame_entry(&frame.locals, &slots, slot).map(|local| (local, frame))
            })
    }
    /// Records that the operand just stored in `slot` can be uninitialized.
    pub fn stash_uninitialized(&mut self, slot: usize, item: &Held) {
        let allocation = match item {
            Held::Uninitialized(at) => *at,
            Held::UninitializedThis => UNINITIALIZED_THIS,
            _ => return,
        };
        self.uninitialized_stash.push((slot, self.position(), allocation));
    }
    pub fn uninitialized_stash(&self) -> usize {
        self.uninitialized_stash.len()
    }
    /// Marks the operands stashed since `from` in the frames since then.
    pub fn mark_uninitialized_stash(&mut self, from: usize) {
        for (slot, start, allocation) in self.uninitialized_stash.split_off(from) {
            for (local, frame) in self.frames_with(slot, start) {
                frame.uninitialized.push((local, Some(allocation)));
            }
        }
    }
    pub fn mark_reserved_local(&mut self, slot: usize, start: usize) {
        for (local, frame) in self.frames_with(slot, start) {
            if frame.locals.len() == local + 1 {
                frame.locals.truncate(local);
            } else {
                frame.uninitialized.push((local, None));
            }
        }
    }
    pub fn empty_stack(&self) -> bool {
        self.depth == 0
    }
    pub fn end_assertion_init(&mut self) {
        self.assertion_init_end = self.position();
        self.assertion_stack = std::mem::take(&mut self.max_stack);
    }
    /// javac's `Code.curCP`, which resolves pending jumps here.
    pub fn resolve_pending(&mut self) {
        if self.skipped > 0 {
            return;
        }
        // javac's `resolvePending` first drops a pending `goto` to here. Dead code has no jumps there.
        let mut end = self.position();
        while self.landing.0 == end
            && self.fixed.last() != Some(&end)
            && let Some(jump) = end.checked_sub(3)
            && self.dead_jumps.contains(&jump)
            && self.landing.1.contains(&jump)
            && self.elide_goto(jump)
        {
            end -= 3;
        }
        if self.wide || end != self.position() {
            // Wide jumps stay.
        } else if self.landing.0 == end && self.dead_jumps.contains(&end.wrapping_sub(3)) {
            let mut last = end - 3;
            while self.dead_jumps.contains(&last.wrapping_sub(3)) {
                last -= 3;
            }
            if self.fixed.last().is_none_or(|&at| at < last)
                && let Some(&jump) = self.landing.1.iter().find(|&&jump| jump + 3 == last)
                && self.bytes[jump] == 0xa7
            {
                self.blank_jump(jump);
            }
        } else if self.landing.0 == end && self.fixed.last() != Some(&end) {
            let last = self.landing.1.iter().copied().find(|&jump| jump + 3 == end);
            if last.is_some_and(|jump| self.elide_goto(jump)) {
                // The jumps now land where it was.
            } else if let Some(exit) = self.exit_before_adopters() {
                for jump in (exit..end).step_by(3) {
                    if self.reaches_end(jump) {
                        self.blank_jump(jump);
                    }
                }
                self.blank_adopted(exit);
            } else if let Some(jump) = last.filter(|&jump| self.blanks.reaches(jump)) {
                // Only blank code separates the goto from here, so it goes in the final pass.
                self.blank_jump(jump);
            }
        }
        self.settle_line();
        self.adopting = None;
        self.debug.forget_retracted();
        self.fix_position();
        if self.landing.0 == self.position() {
            if let Some(ranges) = self.ranges.get_mut() {
                ranges.resolve(&self.landing.1);
            }
            self.resolved.append(&mut self.landing.1);
        }
    }
    /// The `goto` to here that ends the code before others that only take over the jumps pending
    /// there. javac's `branch(goto_)` emits nothing for those after dead code, so the former is
    /// the last instruction.
    pub fn exit_before_adopters(&self) -> Option<usize> {
        let end = self.position();
        let mut jump = end.checked_sub(3)?;
        while self.frames.contains_key(&jump)
            && !self.fixed.contains(&jump)
            && self.bytes[jump] == 0xa7
            && let Some(before) = jump.checked_sub(3)
            && self.bytes[before] == 0xa7
            && self.reaches_end(before)
        {
            jump = before;
        }
        (jump + 3 < end).then_some(jump)
    }
    /// Whether this is thrown away although javac's Lower keeps it.
    pub fn drops_lowered(&self) -> bool {
        self.skipped > 0 && self.pruned == 0
    }
    /// Whether a `goto` emitted here takes the place of the one that was pending.
    pub fn goto_adopted(&self) -> bool {
        self.adopting == Some(self.position())
    }
    pub fn jumps_pending(&self) -> bool {
        self.landing.0 == self.position() && !self.landing.1.is_empty()
    }
    pub fn fix_position(&mut self) {
        if self.skipped > 0 {
            return;
        }
        let position = self.position();
        if self.fixed.last() != Some(&position) {
            self.fixed.push(position);
        }
    }
    pub fn stack_depth(&self) -> i32 {
        self.depth
    }
    /// Sets the tracked operand stack depth, returning the previous one.
    pub fn set_depth(&mut self, depth: i32) -> i32 {
        std::mem::replace(&mut self.depth, depth)
    }
    pub fn position(&self) -> usize {
        self.bytes.len()
    }

    /// Notes that the catch-all handler that starts here also gets a range from `start`.
    pub fn enter_catch_all(&mut self, start: usize) {
        self.catch_alls.push((start, self.position()));
    }
    pub fn leave_catch_all(&mut self) {
        self.catch_alls.pop();
    }
    /// Adds a catch-all range for the handler at `entry`.
    pub fn catch_all(&mut self, start: usize, end: usize, entry: usize) {
        self.handlers.push(Handler {
            start,
            end,
            entry,
            exception: String::new(),
            site: self.try_site,
        });
    }
    pub fn handler(&mut self, start: usize, end: usize, exception: &str, locals: Vec<Type>) {
        self.handlers([(start, end, exception)], exception, locals);
    }
    pub fn handlers<'e>(
        &mut self,
        ranges: impl IntoIterator<Item = (usize, usize, &'e str)>,
        common: &str,
        locals: Vec<Type>,
    ) {
        debug_assert_eq!(self.depth, 0);
        self.dead = false;
        let entry = self.position();
        let frame = self.frame(locals);
        frame.held.clear();
        frame.held_repeats = 0;
        frame.held_allocations = false;
        frame.stack = Some(Held::Value(Type::Object(common.to_owned().into())));
        let site = self.try_site;
        self.handlers
            .extend(ranges.into_iter().map(|(start, end, exception)| Handler {
                start,
                end,
                entry,
                exception: exception.to_owned(),
                site,
            }));
        self.depth = 1;
        self.max_stack = self.max_stack.max(1);
        if self.held.iter().any(|item| matches!(item, Held::Class(_))) {
            // Exception dispatch clears the operand stack, including the field receiver.
            self.op(0x2a, 0);
            self.op(0x5f, 0);
        }
    }
    /// javac's Code.compressCatchTable and fillExceptionParameterPositions.
    fn compress_catch_table(&mut self) -> Result<()> {
        let entries: Vec<usize> = self.handlers.iter().map(|h| h.entry).collect();
        let keep = |h: &Handler| {
            h.start != h.end && !(h.start + 1 == h.end && entries.contains(&h.start))
        };
        if self.type_annotations.iter().flatten().any(|a| a.bytes[0] == 0x42) {
            let mut first = HashMap::default();
            let mut last = HashMap::default();
            for (i, h) in self.handlers.iter().filter(|h| keep(h)).enumerate() {
                if h.exception.is_empty() { continue; }
                // Nested catches can protect the same start and type. javac
                // finds the first such entry after compressing the table.
                let i = u16::try_from(i).map_err(|_| "too many exception handlers")?;
                let index = *first.entry((h.start, &h.exception)).or_insert(i);
                // Inlined finally blocks split a protected region. Gen.genCatch
                // sets the position on each range, leaving the last one.
                last.insert((h.entry, &h.exception), index);
            }
            for group in &mut self.type_annotations {
                group.retain_mut(|a| {
                    let bytes = &mut a.bytes;
                    if bytes[0] != 0x42 { return true; }
                    let i = usize::from(u16::from_be_bytes([bytes[1], bytes[2]]));
                    let Some(h) = self.handlers.get(i) else { return false };
                    // A completely empty protected region leaves no target.
                    let Some(index) = last.get(&(h.entry, &h.exception)) else { return false };
                    bytes[1..3].copy_from_slice(&index.to_be_bytes());
                    true
                });
            }
        }
        self.handlers.retain(keep);
        Ok(())
    }

    fn attribute(
        mut self,
        pool: &mut ConstantPool,
        code_constants: Option<&ConstantPool>,
        coverage: bool,
    ) -> Result<Vec<u8>> {
        self.compact()?;
        self.compress_catch_table()?;
        if self.far || !self.distant_jumps.is_empty() {
            return Err("branch exceeds signed 16-bit offset".into());
        }
        if self.bytes.len() > MAX_CODE {
            return Err("method exceeds JVM code size limit".into());
        }
        debug_assert_eq!(self.depth, 0);
        pool.note_bootstrap_uses(&self.bytes);
        let mut out = vec![];
        let store_stack = self.outer_this_store.map_or(0, |store| store.stack);
        count(&mut out, self.max_stack.max(store_stack).max(self.assertion_stack) as usize)?;
        count(&mut out, self.max_locals)?;
        u4(&mut out, self.bytes.len() as u32);
        let debug = self.debug.encode(self.bytes.len(), pool, coverage)?;
        out.extend(self.bytes);
        count(&mut out, self.handlers.len())?;
        for h in self.handlers {
            count(&mut out, h.start)?;
            count(&mut out, h.end)?;
            count(&mut out, h.entry)?;
            u2(
                &mut out,
                if h.exception.is_empty() {
                    0
                } else {
                    pool.class(&h.exception)
                },
            );
        }
        let type_count = self
            .type_annotations
            .iter()
            .filter(|types| !types.is_empty())
            .count();
        count(
            &mut out,
            debug.0 + type_count + usize::from(!self.frames.is_empty()),
        )?;
        out.extend(debug.1);
        if !self.frames.is_empty() {
            let mut table = vec![];
            count(&mut table, self.frames.len())?;
            let mut previous = Vec::new();
            let mut encoded = Vec::new();
            let mut last_count = None;
            let mut next = 0;
            for (
                offset,
                Frame {
                    locals,
                    uninitialized,
                    stack,
                    held,
                    held_repeats,
                    ..
                },
            ) in self.frames
            {
                let delta = offset - next;
                next = offset + 1;
                let extra = uninitialized
                    .iter()
                    .filter(|(index, at)| {
                        at.is_none() && locals.get(*index).is_some_and(|ty| ty.width() == 2)
                    })
                    .count();
                let slotless = locals.iter().filter(|ty| **ty == Type::Void).count();
                let local_count = locals.len() + extra - slotless;
                encoded.clear();
                let marks = local_marks(locals.len(), &uninitialized);
                for (index, ty) in locals.iter().enumerate() {
                    if *ty == Type::Void {
                        continue;
                    }
                    if index == 0 && offset < self.initialized_this_at {
                        encoded.push(6);
                        continue;
                    }
                    if let Some((_, allocation)) = marks.get(index).copied().flatten() {
                        if *allocation == Some(UNINITIALIZED_THIS) {
                            encoded.push(6);
                        } else if let Some(at) = allocation {
                            encoded.push(8);
                            count(&mut encoded, *at)?;
                        } else {
                            encoded.resize(encoded.len() + ty.width() as usize, 0);
                        }
                        continue;
                    }
                    verification_type(&mut encoded, ty, pool)?;
                }
                let stack_count = held.len() + held_repeats + usize::from(stack.is_some());
                frame_header(
                    &mut table, delta, stack_count, local_count, &encoded,
                    last_count.map(|n| (n, previous.as_slice())),
                )?;
                std::mem::swap(&mut previous, &mut encoded);
                last_count = Some(local_count);
                let held_len = held.len();
                for (index, item) in held.into_iter().rev().chain(stack).enumerate() {
                    let start = table.len();
                    match item {
                        Held::Value(ty) => verification_type(&mut table, &ty, pool)?,
                        Held::Class(class) => {
                            table.push(7);
                            u2(&mut table, class);
                        }
                        Held::Uninitialized(at) => {
                            table.push(8);
                            count(&mut table, at)?;
                        }
                        Held::UninitializedThis => table.push(6),
                    }
                    if held_repeats > 0 && index + 1 == held_len {
                        let end = table.len();
                        for _ in 0..held_repeats {
                            table.extend_from_within(start..end);
                        }
                    }
                }
            }
            attribute(&mut out, pool.utf("StackMapTable"), table)?;
        }
        annotations::write_code_type_attributes(
            &mut out,
            self.type_annotations,
            pool,
            code_constants,
        )?;
        Ok(out)
    }
}

fn deprecated_attribute(
    out: &mut Vec<u8>,
    pool: &mut ConstantPool,
    deprecated: bool,
) -> Result<u16> {
    if deprecated {
        attribute(out, pool.utf("Deprecated"), vec![])?;
    }
    Ok(u16::from(deprecated))
}

fn attribute(out: &mut Vec<u8>, name: u16, data: Vec<u8>) -> Result<()> {
    u2(out, name);
    u4(
        out,
        data.len()
            .try_into()
            .map_err(|_| "attribute exceeds JVM size limit")?,
    );
    out.extend(data);
    Ok(())
}

/// Flags allowed in InnerClasses include visibility, static, final, interface, abstract, synthetic,
/// annotation and enum.
const INNER_CLASS_FLAGS: u16 = 0x761F;

fn inner_class_entry(entries: &mut Vec<u8>, pool: &mut ConstantPool, inner: &Class) {
    u2(entries, pool.class(&inner.name));
    let flags = if inner.source.is_some() {
        inner.classfile_flags()
    } else {
        inner.flags & INNER_CLASS_FLAGS
    };
    if let Some(simple) = &inner.member_name {
        u2(entries, pool.class(inner.enclosing.as_ref().unwrap()));
        u2(entries, pool.utf(simple));
        u2(entries, flags);
    } else if let Some(local) = &inner.local {
        u2(entries, 0);
        u2(entries, pool.utf(&local.name));
        u2(entries, flags);
    } else {
        entries.extend([0; 4]);
        u2(entries, inner.flags);
    }
}

/// Nested classes in javac's InnerClasses order (`PoolWriter.enterInner`, outer first). Start with
/// classes referenced by code, then member and local classes in reverse, the remaining pool and
/// finally bootstrap-only references.
fn inner_class_list<'c>(
    class: &Class,
    pool: &ConstantPool,
    classes: &'c Classes<'_>,
    header_end: usize,
    outer_store: Option<usize>,
    helper: Option<&str>,
) -> (Vec<&'c Class>, Option<usize>) {
    let mut order: Vec<Cow<str>> = vec![];
    let split = outer_store.unwrap_or(0);
    // javac generates the constructor of an anonymous class before its methods.
    let uses = pool.constructor_uses.iter().map(|&index| usize::from(index) - 1);
    if pool.constructor_uses.is_empty() {
        pool.referenced_classes(0..split, false, &mut order);
    } else {
        pool.referenced_classes(uses.clone().take(pool.constructor_store), false, &mut order);
    }
    if outer_store.is_some() {
        order.push(class.name.as_str().into());
        order.extend(class.outer_instance().map(Cow::Borrowed));
    }
    pool.referenced_classes(uses.skip(pool.constructor_store), false, &mut order);
    pool.referenced_classes(0..header_end, false, &mut order);
    let children = directly_nested(class, classes);
    for member in [true, false] {
        for &c in &children {
            if c.member_name.is_some() == member {
                order.push(c.name.as_str().into());
            }
        }
    }
    pool.referenced_classes(header_end..pool.items.len(), false, &mut order);
    pool.referenced_classes(0..pool.items.len(), true, &mut order);
    let mut seen = HashSet::default();
    let mut nested = vec![];
    let mut helper_index = None;
    for name in &order {
        if Some(&**name) == helper {
            helper_index.get_or_insert(nested.len());
        } else {
            enter_inner(name, classes, &mut seen, &mut nested);
        }
    }
    (nested, helper_index)
}

/// Classes nested directly in `class`, in reverse order like javac's member scope and
/// `trans_local`.
fn directly_nested<'c>(class: &Class, classes: &'c Classes<'_>) -> Vec<&'c Class> {
    let Ok(host) = classes.nest_host(class) else {
        return vec![];
    };
    if let Some(children) = classes.nest_children.get(host.name.as_str()) {
        return children
            .get(class.name.as_str())
            .into_iter()
            .flatten()
            .copied()
            .filter(|c| !classes.omitted(c))
            .collect();
    }
    host.nested
        .iter()
        .rev()
        .filter_map(|name| classes.find(name).ok().flatten())
        .filter(|c| c.enclosing.as_ref() == Some(&class.name) && !classes.omitted(c))
        .collect()
}

/// NestMembers in javac's `ClassWriter.listNested` order. Each class precedes its member classes,
/// then its local classes.
fn list_nested<'c>(class: &Class, classes: &'c Classes<'_>, out: &mut Vec<&'c Class>) {
    let nested = directly_nested(class, classes);
    for member in [true, false] {
        for c in &nested {
            if c.member_name.is_some() == member {
                out.push(c);
                list_nested(c, classes, out);
            }
        }
    }
}

fn write_inner_classes(
    inner_classes: &mut Vec<u8>,
    pool: &mut ConstantPool,
    nested: Vec<&Class>,
    helper: Option<(&str, usize)>,
) -> Result<u16> {
    if nested.is_empty() && helper.is_none() {
        return Ok(0);
    }
    let mut entries = vec![];
    count(&mut entries, nested.len() + usize::from(helper.is_some()))?;
    let (before, after) = nested.split_at(helper.map_or(nested.len(), |(_, index)| index));
    for inner in before {
        inner_class_entry(&mut entries, pool, inner);
    }
    if let Some((name, _)) = helper {
        synthetic::inner_entry(&mut entries, pool.class(name));
    }
    for inner in after {
        inner_class_entry(&mut entries, pool, inner);
    }
    attribute(inner_classes, pool.utf("InnerClasses"), entries)?;
    Ok(1)
}

fn enter_inner<'c: 'a, 'a>(
    name: &'a str,
    classes: &'c Classes<'_>,
    seen: &mut HashSet<&'a str>,
    nested: &mut Vec<&'c Class>,
) {
    if !seen.insert(name) {
        return;
    }
    let Some(class) = classes.find(name).ok().flatten() else {
        return;
    };
    let Some(outer) = &class.enclosing else {
        return;
    };
    if classes.omitted(class) {
        return;
    }
    enter_inner(outer, classes, seen, nested);
    nested.push(class);
}

/// Classes referenced by a descriptor or signature, in the order javac's signature generator
/// reports them.
fn signature_classes<'s>(sig: &'s str, out: &mut Vec<Cow<'s, str>>) {
    let b = sig.as_bytes();
    let mut i = 0;
    if b.first() == Some(&b'<') {
        i = 1;
        while i < b.len() && b[i] != b'>' {
            while i < b.len() && b[i] != b':' {
                i += 1;
            }
            while i < b.len() && b[i] == b':' {
                i += 1;
                if i < b.len() && matches!(b[i], b'L' | b'T' | b'[') {
                    i = signature_type(b, i, out);
                }
            }
        }
        i += 1;
    }
    while i < b.len() {
        i = match b[i] {
            b'(' | b')' | b'^' => i + 1,
            _ => signature_type(b, i, out),
        };
    }
}

fn signature_type<'s>(b: &'s [u8], i: usize, out: &mut Vec<Cow<'s, str>>) -> usize {
    match b.get(i) {
        Some(b'[' | b'+' | b'-') => signature_type(b, i + 1, out),
        Some(b'T') => b[i..]
            .iter()
            .position(|&c| c == b';')
            .map_or(b.len(), |p| i + p + 1),
        Some(b'L') => {
            let mut i = i + 1;
            let mut name: Option<Cow<str>> = None;
            let mut arguments = vec![];
            loop {
                let start = i;
                while i < b.len() && !matches!(b[i], b'<' | b'.' | b';') {
                    i += 1;
                }
                let part = String::from_utf8_lossy(&b[start..i]);
                name = Some(match name {
                    None => part,
                    Some(outer) => format!("{outer}${part}").into(),
                });
                if b.get(i) == Some(&b'<') {
                    let start = i;
                    let mut depth = 0;
                    while i < b.len() {
                        match b[i] {
                            b'<' => depth += 1,
                            b'>' => {
                                depth -= 1;
                                if depth == 0 {
                                    break;
                                }
                            }
                            _ => {}
                        }
                        i += 1;
                    }
                    arguments.push(start + 1..i);
                    i += 1;
                }
                match b.get(i) {
                    Some(b'.') => i += 1,
                    _ => break,
                }
            }
            out.push(name.unwrap_or_default());
            for range in arguments {
                let mut j = range.start;
                while j < range.end {
                    j = match b[j] {
                        b'*' => j + 1,
                        _ => signature_type(b, j, out),
                    };
                }
            }
            i + 1
        }
        Some(_) => i + 1,
        None => b.len(),
    }
}

fn signature(
    data: &mut Vec<u8>,
    pool: &mut ConstantPool,
    sig: String,
    descriptor: &str,
) -> Result<u16> {
    if sig == descriptor {
        return Ok(0);
    }
    let index = pool.descriptor(&sig);
    attribute(data, pool.utf("Signature"), index.to_be_bytes().to_vec())?;
    Ok(1)
}

fn supertype_signature<'a>(
    class: &'a Class,
    classes: &Classes<'_>,
) -> Option<std::borrow::Cow<'a, str>> {
    if let Some(sig) = &class.signature {
        return Some(sig.as_str().into());
    }
    if let Some(parent) = class
        .anonymous
        .as_ref()
        .and_then(|a| a.generic_parent.get())
        .filter(|parent| parent.raw_in_variable().is_none())
    {
        return Some(
            if class.interfaces.is_empty() {
                parent.signature()
            } else {
                format!("Ljava/lang/Object;{}", parent.signature())
            }
            .into(),
        );
    }
    let name = class.parent.as_deref()?;
    if !name.contains('$') {
        return None;
    }
    let parent = classes.source_class(name)?;
    if parent.local.is_none()
        || !parent
            .hierarchy_sites
            .as_ref()
            .is_some_and(|s| s.parameterized)
        || parent
            .signature
            .as_ref()
            .is_some_and(|sig| sig.starts_with('<'))
    {
        return None;
    }
    // javac writes a local superclass with enclosing type arguments using its binary name.
    let mut sig = format!("L{name};");
    for interface in &class.interfaces {
        sig.push('L');
        sig.push_str(interface);
        sig.push(';');
    }
    Some(sig.into())
}

fn coverage_ids(out: &mut Vec<u8>, pool: &mut ConstantPool, source_id: i128) -> Result<u16> {
    let compiled = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i128;
    for (name, value) in [("SourceID", source_id), ("CompilationID", compiled)] {
        let id = pool.utf(&value.to_string());
        attribute(out, pool.utf(name), id.to_be_bytes().to_vec())?;
    }
    Ok(2)
}

pub fn encode(
    class: &Class,
    pool: &mut ClassGen,
    methods: Vec<Option<Code>>,
    classes: &Classes<'_>,
) -> Result<Vec<u8>> {
    if pool.pool_overflow() {
        return Err(msg!("compiler.err.limit.pool"));
    }
    let code_constants = pool.code_annotation_pool.take();
    let code_bytes: usize = methods.iter().flatten().map(|c| c.position()).sum();
    let mut body = Vec::with_capacity(
        256 + code_bytes + 64 * class.methods.len() + 16 * class.fields.len(),
    );
    let outer = class.outer_instance();
    let outer_field = classes.emits_outer_this(class)?;
    let (mut ordered, access_methods) = order_methods(class, methods, pool, classes)?;
    let mut first_store = ordered
        .iter()
        .filter_map(|(_, code)| code.as_ref()?.outer_this_store)
        .map(|s| s.pool_start)
        .min();
    let (mut store_field, mut member_order) = if let Some(outer) = outer
        && outer_field
        && let Some(first) = first_store
    {
        let field = pool.field(
            &class.name,
            &classes.outer_field(class)?,
            &format!("L{outer};"),
        );
        (
            Some(field),
            MemberOrder::for_outer_store(pool, first, field),
        )
    } else {
        if first_store.is_some() {
            return Err("outer field store without enclosing instance".into());
        }
        (None, MemberOrder::default())
    };
    if pool.affects_ldc(ordered.iter().filter_map(|(_, code)| code.as_ref())) {
        // `Gen` generates the constructor of an anonymous class first, and `Lower`
        // puts access methods and `$values` first in the class.
        let mut codes: Vec<_> = ordered.iter_mut().collect();
        codes.sort_by_key(|(method, _)| {
            !(access_methods.contains(&method.name)
                || class.anonymous.is_some() && method.name == "<init>"
                || method.flags & 0x1000 != 0 && method.name.starts_with("$values"))
        });
        let mut codes: Vec<_> = codes.into_iter().filter_map(|(_, code)| code.as_mut()).collect();
        if let Some(field) = store_field {
            codes.iter_mut().for_each(|code| code.fill_outer_store(field));
        }
        pool.order_like_gen(&mut codes)?;
        (store_field, first_store, member_order) = (None, None, MemberOrder::default());
    }
    write_header(&mut body, class, pool)?;
    let header_end = pool.items.len();
    write_fields(&mut body, class, pool, classes, outer, outer_field)?;
    let context = MethodContext {
        outer,
        store_field,
        member_order: &member_order,
        code_constants: code_constants.as_deref(),
    };
    write_methods(&mut body, class, ordered, pool, classes, &context)?;
    let outer_store = first_store.filter(|_| outer_field);
    let (n, data) = class_attributes(class, pool, classes, header_end, outer_store)?;
    u2(&mut body, n);
    body.extend(data);
    let pool_bytes: usize = pool
        .items
        .iter()
        .map(|item| match item {
            pool::Constant::Utf8(text) => 3 + text.len(),
            _ => 5,
        })
        .sum();
    let mut result = Vec::with_capacity(10 + pool_bytes + body.len());
    result.extend([0xca, 0xfe, 0xba, 0xbe, 0, 0, 0, classes.target_level + 44]);
    member_order.apply_to_pool(&mut pool.items);
    pool.write(&mut result)?;
    result.extend(body);
    Ok(result)
}

fn write_header(body: &mut Vec<u8>, class: &Class, pool: &mut ConstantPool) -> Result<()> {
    let flags = class.classfile_flags();
    let access = if flags & 0x0200 == 0 {
        flags | 0x20
    } else {
        flags
    };
    let visibility = if flags & crate::syntax::PROTECTED != 0 {
        crate::syntax::PUBLIC
    } else {
        0
    };
    u2(
        body,
        (access & !(crate::syntax::STATIC | crate::syntax::PRIVATE | crate::syntax::PROTECTED))
            | visibility,
    );
    u2(body, pool.class(&class.name));
    u2(
        body,
        class.parent.as_ref().map_or(0, |name| pool.class(name)),
    );
    count(body, class.interfaces.len())?;
    for interface in &class.interfaces {
        u2(body, pool.class(interface));
    }
    Ok(())
}

fn write_fields(
    body: &mut Vec<u8>,
    class: &Class,
    pool: &mut ClassGen,
    classes: &Classes<'_>,
    outer: Option<&str>,
    outer_field: bool,
) -> Result<()> {
    let captures: Vec<_> = class.local_captures().map(|c| &c.field).collect();
    // The parser appends the synthetic field before we know which assertions survive Lower.
    let mut fields = class.fields.as_slice();
    if !pool.uses_assertion_status
        && let Some((field, rest)) = fields.split_last()
        && field.hidden_synthetic()
        && field.name == crate::syntax::ASSERTIONS_DISABLED
    {
        fields = rest;
    }
    count(
        body,
        fields.len() + captures.len() + usize::from(outer_field),
    )?;
    for field in fields.iter().chain(captures) {
        u2(body, field.flags);
        u2(body, pool.utf(&field.name));
        u2(body, pool.descriptor(&field.ty.descriptor()));
        let (n, mut data) = annotations::encode(
            &field.annotations,
            annotations::Site::Field(field),
            pool,
            AnnotationScope::new(class, field.flags),
            classes,
        )?;
        let n = n + deprecated_attribute(&mut data, pool, field.deprecated)?;
        // javac writes no Signature for synthetic members, such as captured `val$` fields.
        let n = n + if field.flags & 0x1000 == 0 {
            signature(
                &mut data,
                pool,
                field.ty.signature(),
                &field.ty.descriptor(),
            )?
        } else {
            0
        };
        if let Some(value) = field.constant.get() {
            let index = match value {
                Literal::Float(bits) => pool.add(Constant::Float(*bits)),
                Literal::Double(bits) => pool.add(Constant::Double(*bits)),
                Literal::Int(i) => pool.int(*i),
                Literal::Long(i) => pool.add(Constant::Long(*i)),
                Literal::String(s) => pool.string(s),
            };
            attribute(
                &mut data,
                pool.utf("ConstantValue"),
                index.to_be_bytes().to_vec(),
            )?;
            u2(body, n + 1);
        } else {
            u2(body, n);
        }
        body.extend(data);
    }
    if let Some(outer) = outer.filter(|_| outer_field) {
        u2(body, crate::syntax::FINAL | 0x1000);
        u2(body, pool.utf(&classes.outer_field(class)?));
        u2(body, pool.descriptor(&format!("L{outer};")));
        u2(body, 0);
    }
    Ok(())
}

type MethodCode<'c> = (Cow<'c, crate::syntax::Method>, Option<Code>);

/// The methods to write: source methods, then the generated ones in javac's order. Also returns
/// the names of the access methods.
fn order_methods<'c>(
    class: &'c Class,
    methods: Vec<Option<Code>>,
    pool: &mut ClassGen,
    classes: &Classes<'_>,
) -> Result<(Vec<MethodCode<'c>>, Vec<String>)> {
    let mut elide_clinit = false;
    // javac 21 emits source methods, bridges and lambdas, followed by methods from `Lower`
    // (`$values`, access methods) and finally `<clinit>` from `Gen`.
    let late = |m: &crate::syntax::Method| {
        m.name == "<clinit>" || (m.flags & 0x1000 != 0 && m.name.starts_with("$values"))
    };
    let mut ordered: Vec<MethodCode<'c>> = vec![];
    let mut lowered = vec![];
    let mut clinit = None;
    for (method, mut code) in class.methods.iter().zip(methods) {
        if method.name == "<clinit>" {
            if let Some(init) = &mut code {
                if !pool.uses_assertion_status {
                    init.discard_assertion_init()?;
                }
                elide_clinit = init.bytes == [0xb1]
                    && method.body.iter().all(|s| {
                        matches!(
                            s.kind,
                            crate::syntax::Stmt::InitStatic(..)
                                | crate::syntax::Stmt::AssertionStatus
                        )
                    });
            }
            clinit = Some((Cow::Borrowed(method), code));
        } else if late(method) {
            lowered.push((Cow::Borrowed(method), code));
        } else {
            ordered.push((Cow::Borrowed(method), code));
        }
    }
    let owned = |(method, code)| -> MethodCode<'c> { (Cow::Owned(method), code) };
    let synthetic = std::mem::take(&mut pool.synthetic_methods).into_iter().map(owned);
    let access: Vec<_> = std::mem::take(&mut pool.access_methods).into_iter().map(owned).collect();
    let names = access.iter().map(|(method, _)| method.name.clone()).collect();
    // `Lower` puts access methods first in the class, so Gen numbers their bootstrap methods first.
    for (_, code) in &access {
        if let Some(code) = code {
            pool.note_bootstrap_uses(&code.bytes);
        }
    }
    if classes.compiler_level >= 24 {
        // javac 23+ runs LambdaToMethod after Lower, so lambdas follow Lower's methods.
        let (bridges, lambdas): (Vec<_>, Vec<_>) =
            synthetic.partition(|(method, _)| method.flags & 0x0040 != 0);
        ordered.extend(bridges);
        ordered.extend(lowered);
        ordered.extend(access);
        ordered.extend(lambdas);
    } else {
        ordered.extend(synthetic);
        ordered.extend(lowered);
        ordered.extend(access);
    }
    ordered.extend(clinit.filter(|_| !elide_clinit));
    Ok((ordered, names))
}

fn write_methods(
    body: &mut Vec<u8>,
    class: &Class,
    methods: Vec<MethodCode<'_>>,
    pool: &mut ClassGen,
    classes: &Classes<'_>,
    context: &MethodContext<'_>,
) -> Result<()> {
    count(body, methods.len())?;
    for (method, code) in methods {
        write_method(body, class, &method, code, pool, classes, context)?;
    }
    Ok(())
}

/// What every method of a class shares when it is written.
struct MethodContext<'a> {
    outer: Option<&'a str>,
    store_field: Option<u16>,
    member_order: &'a MemberOrder,
    code_constants: Option<&'a ConstantPool>,
}

fn write_method(
    body: &mut Vec<u8>,
    class: &Class,
    method: &crate::syntax::Method,
    code: Option<Code>,
    pool: &mut ClassGen,
    classes: &Classes<'_>,
    context: &MethodContext<'_>,
) -> Result<()> {
    let method = if method.name == "<init>" {
        class
            .anonymous
            .as_ref()
            .and_then(|a| a.constructor.get())
            .unwrap_or(method)
    } else {
        method
    };
    let mut flags = if classes.target_level >= 17 {
        method.flags & !crate::syntax::STRICTFP
    } else {
        method.flags
    };
    if method.name == "<init>"
        && flags & crate::syntax::PRIVATE != 0
        && classes
            .relaxed_constructors
            .borrow()
            .contains(&(class.name.clone(), class.binary_descriptor(method)))
    {
        flags &= !crate::syntax::PRIVATE;
    }
    u2(body, flags);
    u2(body, pool.utf(&method.name));
    u2(body, pool.descriptor(&class.binary_descriptor(method)));
    let bridge = method.flags & 0x0040 != 0;
    let mut head = vec![];
    let mut n = 0u16;
    if let Some(mut code) = code {
        if let Some(field) = context.store_field {
            code.fill_outer_store(field);
        }
        if context.member_order.0.len() >= 2 {
            code.remap_members(context.member_order);
        }
        if classes.debug.vars {
            code.close_method_locals(class, method, classes)?;
        }
        attribute(
            &mut head,
            pool.utf("Code"),
            code.attribute(pool, context.code_constants, classes.debug.coverage)?,
        )?;
        n += 1;
    }
    if !method.exceptions.is_empty() {
        let mut list = vec![];
        count(&mut list, method.exceptions.len())?;
        for name in &method.exceptions {
            u2(&mut list, pool.class(name));
        }
        attribute(&mut head, pool.utf("Exceptions"), list)?;
        n += 1;
    }
    let mut data = vec![];
    if let Some(element) = class
        .definition
        .as_ref()
        .and_then(|d| d.elements.get(&method.name))
        && let crate::annotation::ElementDefault::Source(value) = &element.default
    {
        let mut bytes = vec![];
        let encoded = annotations::encode_value(
            value,
            &element.descriptor,
            pool,
            AnnotationScope::new(class, crate::syntax::STATIC),
            classes,
            &mut bytes,
        );
        if encoded.is_ok() || !classes.annotation_errors {
            encoded?;
            attribute(&mut data, pool.utf("AnnotationDefault"), bytes)?;
            n += 1;
        }
    }
    n += method_parameters(&mut data, class, method, context.outer, pool, classes)?;
    n += deprecated_attribute(&mut data, pool, method.deprecated)?;
    // javac's `ANONCONSTR` (a constructor derived from the superclass constructor) never gets a
    // Signature attribute. TypeEnter derives one for an interface only after diamond inference
    // resolved its constructor.
    let derived_constructor = method.name == "<init>"
        && class
            .anonymous
            .as_ref()
            .is_some_and(|a| class.interfaces.is_empty() || a.diamond);
    if method.flags & 0x1000 == 0 && !derived_constructor {
        let sig = method.binary_signature.clone().map_or_else(
            || {
                let params: String = method
                    .params
                    .iter()
                    .filter(|(name, _)| !name.starts_with('<'))
                    .map(|(_, ty)| ty.signature())
                    .collect();
                format!("({params}){}", method.ret.signature())
            },
            String::from,
        );
        let descriptor = if method.name == "<init>" && class.local_captures().next().is_some() {
            class.binary_descriptor(method)
        } else {
            method.descriptor()
        };
        n += signature(&mut data, pool, sig, &descriptor)?;
    }
    let (annotation_count, annotations) = if bridge {
        pool.write_bridge_annotations(method, classes)?
    } else {
        annotations::encode(
            &method.annotations,
            annotations::Site::Method(method),
            pool,
            AnnotationScope::new(class, method.flags),
            classes,
        )?
    };
    n += annotation_count;
    data.extend(annotations);
    u2(body, n);
    body.extend(head);
    body.extend(data);
    Ok(())
}

/// The `MethodParameters` attribute, if javac writes one.
fn method_parameters(
    data: &mut Vec<u8>,
    class: &Class,
    method: &crate::syntax::Method,
    outer: Option<&str>,
    pool: &mut ConstantPool,
    classes: &Classes<'_>,
) -> Result<u16> {
    let bridge = method.flags & 0x0040 != 0;
    let canonical = method.name == "<init>"
        && class.components.as_ref().is_some_and(|components| {
            components
                .iter()
                .map(|c| (&c.name, &c.ty))
                .eq(method.params.iter().map(|(name, ty)| (name, ty)))
        });
    let outer_param = method.name == "<init>" && outer.is_some();
    let capture_params = if method.name == "<init>" {
        class.local_captures().count()
    } else {
        0
    };
    let value_of = matches!(
        method.body.as_slice(),
        [crate::syntax::Statement {
            kind: crate::syntax::Stmt::EnumValueOf,
            ..
        }]
    );
    let compact = canonical
        && method
            .source_span
            .as_deref()
            .is_some_and(|s| s.compact_constructor);
    let names = canonical
        || classes.emit_parameters
            && (method.flags & 0x1000 == 0 || bridge)
            && !method.name.starts_with("lambda$");
    // javac writes flags without names for synthetic or mandated enclosing-instance and enum
    // parameters.
    let flagged = classes.target_level >= 8
        && !(method.name == "<init>" && method.flags & crate::syntax::SYNTHETIC != 0)
        && (bridge || outer_param || value_of || method.params.iter().any(|(n, _)| n == "<name>"));
    let total = method.params.len() + usize::from(outer_param) + capture_params;
    if !(names || flagged) || total == 0 {
        return Ok(0);
    }
    let name_index = |pool: &mut ConstantPool, n: &str| if names { pool.utf(n) } else { 0 };
    let mut parameters = vec![u8::try_from(total).map_err(|_| "too many method parameters")?];
    if outer_param {
        let index = name_index(pool, &classes.outer_field(class)?);
        u2(&mut parameters, index);
        let mandated = class.flags & crate::syntax::PRIVATE == 0;
        u2(
            &mut parameters,
            crate::syntax::FINAL | if mandated { 0x8000 } else { 0x1000 },
        );
    }
    for (name, _) in &method.params {
        let (index, flags) = match name.as_str() {
            "<name>" => (name_index(pool, "$enum$name"), 0x1000),
            "<ordinal>" => (name_index(pool, "$enum$ordinal"), 0x1000),
            n if n.starts_with('<') => (0, 0x1000),
            n if value_of || compact => (name_index(pool, n), 0x8000),
            n => (
                name_index(pool, n),
                if method.final_params.contains(n) {
                    crate::syntax::FINAL
                } else {
                    0
                },
            ),
        };
        u2(&mut parameters, index);
        u2(&mut parameters, flags | if bridge { 0x1000 } else { 0 });
    }
    for c in class.local_captures().take(capture_params) {
        let index = name_index(pool, &c.field.name);
        u2(&mut parameters, index);
        u2(&mut parameters, 0x1000 | crate::syntax::FINAL);
    }
    attribute(data, pool.utf("MethodParameters"), parameters)?;
    Ok(1)
}

/// The class attributes and their count.
fn class_attributes(
    class: &Class,
    pool: &mut ClassGen,
    classes: &Classes<'_>,
    header_end: usize,
    outer_store: Option<usize>,
) -> Result<(u16, Vec<u8>)> {
    let mut n = 0;
    let mut class_signature = vec![];
    if let Some(sig) = supertype_signature(class, classes) {
        attribute(
            &mut class_signature,
            pool.utf("Signature"),
            pool.descriptor(&sig).to_be_bytes().to_vec(),
        )?;
        n += 1;
    }
    let mut source_file = vec![];
    if let Some(file) = class.source.as_ref().and_then(|s| s.file.as_ref()) {
        attribute(
            &mut source_file,
            pool.utf("SourceFile"),
            pool.utf(file).to_be_bytes().to_vec(),
        )?;
        n += 1;
    }
    if let Some(info) = class.source.as_ref().and_then(|s| s.coverage.as_ref()) {
        n += coverage_ids(&mut source_file, pool, info.source_id)?;
    }
    let mut deprecated = vec![];
    n += deprecated_attribute(&mut deprecated, pool, class.deprecated)?;
    let header_scope = AnnotationScope::header(class, classes)?;
    let (annotation_count, annotation_data) = annotations::encode(
        &class.annotations,
        annotations::Site::Class,
        pool,
        header_scope,
        classes,
    )?;
    n += annotation_count;
    let mut permitted_subclasses = vec![];
    if classes.target_level >= 17
        && let crate::syntax::Sealing::Sealed(names) = &class.sealing
    {
        let mut permitted = vec![];
        count(&mut permitted, names.len())?;
        for name in names {
            u2(&mut permitted, pool.class(name));
        }
        attribute(
            &mut permitted_subclasses,
            pool.utf("PermittedSubclasses"),
            permitted,
        )?;
        n += 1;
    }
    let mut record_attribute = vec![];
    if let Some(components) = &class.components {
        let mut record = vec![];
        count(&mut record, components.len())?;
        for component in components {
            let ty = &component.ty;
            u2(&mut record, pool.utf(&component.name));
            u2(&mut record, pool.descriptor(&ty.descriptor()));
            let (n, mut attributes) = annotations::encode(
                &component.annotations,
                annotations::Site::Component(ty),
                pool,
                AnnotationScope::new(class, crate::syntax::STATIC),
                classes,
            )?;
            let size = n + signature(&mut attributes, pool, ty.signature(), &ty.descriptor())?;
            u2(&mut record, size);
            record.extend(attributes);
        }
        attribute(&mut record_attribute, pool.utf("Record"), record)?;
        n += 1;
    }
    let (mut enclosing_method, mut nest) = (vec![], vec![]);
    let maps = classes.synthetic_helpers.borrow();
    let host_map = maps.get(&class.name).filter(|map| map.used());
    n += nesting_attributes(
        class,
        pool,
        classes,
        host_map,
        &mut enclosing_method,
        &mut nest,
    )?;
    pool.order_bootstraps();
    let bootstrap_methods = pool.write_bootstraps()?;
    n += u16::from(!bootstrap_methods.is_empty());
    let mut inner_classes = vec![];
    let helper = if maps.is_empty() {
        None
    } else {
        maps.get(&classes.nest_host(class)?.name)
            .filter(|h| h.used())
            .filter(|h| host_map.is_some() || !(pool.unused_enum_map && h.only_enum_maps()))
    };
    let name = helper.map(|h| h.name.as_str());
    let (nested, mentioned) = inner_class_list(class, pool, classes, header_end, outer_store, name);
    let index = if host_map.is_some_and(|h| h.has_enum_map()) {
        Some(0)
    } else if pool.enum_map.is_some() {
        mentioned.or(Some(0))
    } else {
        mentioned.or_else(|| host_map.map(|_| 0))
    };
    n += write_inner_classes(&mut inner_classes, pool, nested, name.zip(index))?;
    let data = [
        class_signature,
        source_file,
        deprecated,
        annotation_data,
        enclosing_method,
        nest,
        record_attribute,
        permitted_subclasses,
        bootstrap_methods,
        inner_classes,
    ]
    .concat();
    Ok((n, data))
}

/// `NestHost` or `NestMembers`, and `EnclosingMethod`, with their count.
fn nesting_attributes(
    class: &Class,
    pool: &mut ConstantPool,
    classes: &Classes<'_>,
    host_map: Option<&synthetic::Helper>,
    enclosing_method: &mut Vec<u8>,
    nest: &mut Vec<u8>,
) -> Result<u16> {
    let mut n = 0;
    if class.enclosing.is_some() || !class.nested.is_empty() || host_map.is_some() {
        let host = classes.nest_host(class)?;
        if let Some(owner) = &class.enclosing {
            if classes.target_level >= 11 {
                let index = pool.class(&host.name);
                attribute(nest, pool.utf("NestHost"), index.to_be_bytes().to_vec())?;
                n += 1;
            }
            // javac writes none for a class in a field's initializer outside a lambda.
            let in_field = class
                .local
                .as_ref()
                .is_some_and(|l| matches!(l.initializer, Some(LocalInitializer::Field(_))));
            if class.member_name.is_none() && !in_field {
                let mut enclosing = pool.class(owner).to_be_bytes().to_vec();
                let method = if let Some((name, desc)) = class.enclosing_method() {
                    let parent = classes.get(owner)?;
                    let mut constructors = parent.methods.iter().filter(|m| m.name == "<init>");
                    let constructor = match name.as_str() {
                        "<init>" if desc.is_empty() => constructors.next_back(),
                        "<init>" => class.declaring_method_in(parent),
                        _ => None,
                    };
                    let desc = match constructor {
                        // Before javac 24, `LambdaToMethod` kept the signature from before `Lower`
                        // added captures, name and ordinal.
                        Some(m) if classes.compiler_level < 24 && class.in_lambda() => {
                            let mut desc = parent.source_descriptor(m);
                            if let Some(outer) = parent.outer_instance() {
                                desc.insert_str(1, &format!("L{outer};"));
                            }
                            desc
                        }
                        Some(m) => parent.binary_descriptor(m),
                        None => desc.clone(),
                    };
                    pool.member(owner, name, &desc).1
                } else {
                    0
                };
                u2(&mut enclosing, method);
                attribute(enclosing_method, pool.utf("EnclosingMethod"), enclosing)?;
                n += 1;
            }
        } else if classes.target_level >= 11 {
            let mut listed = vec![];
            list_nested(host, classes, &mut listed);
            let mut seen = HashSet::default();
            listed.retain(|c| seen.insert(&c.name));
            if !listed.is_empty() || host_map.is_some() {
                let mut members = vec![];
                count(&mut members, listed.len() + usize::from(host_map.is_some()))?;
                if let Some(map) = host_map {
                    u2(&mut members, pool.class(&map.name));
                }
                for nested in listed {
                    u2(&mut members, pool.class(&nested.name));
                }
                attribute(nest, pool.utf("NestMembers"), members)?;
                n += 1;
            }
        }
    }
    Ok(n)
}

pub(super) fn mark_preview(class: &Class, classes: &Classes, bytes: &mut [u8]) {
    if class.source.as_ref().is_some_and(|source| source.preview)
        || classes.preview
            && classes
                .preview_uses
                .borrow()
                .contains(&class.name)
    {
        bytes[4..6].copy_from_slice(&u16::MAX.to_be_bytes());
    }
}

/// javac's `State.join`: a local defined differently on two edges is undefined. An undefined wide
/// slot takes two entries.
fn merge_frame_locals(merged: &mut Vec<Type>, other: &[Type]) {
    let undefined = |locals: &[Type]| locals.starts_with(&[Type::Wildcard, Type::Wildcard]);
    let (mut kept, mut at) = (0, 0);
    while let (Some(a), Some(b)) = (merged.get(kept), other.get(at)) {
        if a.width() == 2 && undefined(&other[at..]) {
            merged.splice(kept..=kept, [Type::Wildcard, Type::Wildcard]);
            (kept, at) = (kept + 2, at + 2);
            continue;
        }
        if b.width() == 2 && undefined(&merged[kept..]) {
            (kept, at) = (kept + 2, at + 1);
            continue;
        }
        if a != b {
            if a.width() != b.width() || b.width() == 2 {
                break;
            }
            merged[kept] = Type::Wildcard;
        }
        (kept, at) = (kept + 1, at + 1);
    }
    merged.truncate(kept);
    while merged.last() == Some(&Type::Wildcard) {
        merged.pop();
    }
}
