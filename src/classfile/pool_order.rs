use super::bootstrap::Bootstrap;
use super::branches::instruction_length;
use super::pool::{Constant, ConstantPool, IndexBits};
use super::{Code, Held, Result};

/// Numbers constants like javac's `PoolWriter`, which gives an entry its index before the entries
/// it refers to.
struct Numbering<'p> {
    items: &'p [Constant],
    /// New index by old index, 0 until assigned.
    indices: Vec<u16>,
    next: u16,
    todo: std::collections::VecDeque<u16>,
}

impl Numbering<'_> {
    fn assign(&mut self, old: u16) -> bool {
        let Some(index) = self.indices.get_mut(usize::from(old)).filter(|index| old != 0 && **index == 0)
        else {
            return false;
        };
        *index = self.next;
        let wide = matches!(self.items[usize::from(old) - 1], Constant::Long(_) | Constant::Double(_));
        self.next += 1 + u16::from(wide);
        true
    }

    fn put(&mut self, old: u16) {
        if !self.assign(old) {
            return;
        }
        self.todo.push_back(old);
        while let Some(at) = self.todo.pop_front() {
            for child in children(&self.items[usize::from(at) - 1]) {
                if self.assign(child) {
                    self.todo.push_back(child);
                }
            }
        }
    }
}

fn children(item: &Constant) -> [u16; 2] {
    match *item {
        Constant::Class(a)
        | Constant::String(a)
        | Constant::Handle(_, a)
        | Constant::MethodType(a)
        | Constant::Module(a)
        | Constant::Package(a)
        | Constant::InvokeDynamic(_, a)
        | Constant::Dynamic(_, a) => [a, 0],
        Constant::NameType(a, b)
        | Constant::Field(a, b)
        | Constant::Method(a, b)
        | Constant::InterfaceMethod(a, b) => [a, b],
        _ => [0; 2],
    }
}

fn word(bytes: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([bytes[at], bytes[at + 1]])
}

impl ConstantPool {
    /// Whether the numbering can decide between `ldc` and `ldc_w`.
    pub(super) fn affects_ldc<'c>(&self, codes: impl Iterator<Item = &'c Code> + Clone) -> bool {
        // The exception classes enter only when the methods are written.
        let handlers: usize = codes.clone().map(|code| code.handlers.len()).sum();
        self.items.len() + 2 * handlers > usize::from(u8::MAX)
            && codes.into_iter().any(|code| code.loads_constant)
    }

    /// Renumbers the constants in the order javac's `Gen` puts them for `codes`, which javac
    /// generates in that order.
    pub(super) fn order_like_gen(&mut self, codes: &mut [&mut Code]) -> Result<()> {
        for code in &mut *codes {
            code.compact()?;
            for handler in code.handlers.iter().filter(|h| !h.exception.is_empty()) {
                self.class(&handler.exception);
            }
        }
        let items = std::mem::take(&mut self.items);
        let mut order = Numbering {
            items: &items,
            indices: vec![0; items.len() + 1],
            next: 1,
            todo: Default::default(),
        };
        for &class in self.initial_classes.iter().chain(self.pruned_classes.iter().rev()) {
            order.put(class);
        }
        for code in &*codes {
            let mut handlers: Vec<_> = code
                .handlers
                .iter()
                .filter(|h| h.start != h.end && !h.exception.is_empty())
                .collect();
            handlers.sort_by_key(|h| h.entry);
            let mut handlers = handlers.into_iter().peekable();
            let mut classes = code.class_references.iter().peekable();
            let mut pc = 0;
            while pc < code.bytes.len() {
                while let Some((_, class)) = classes.next_if(|(at, _)| *at <= pc) {
                    order.put(*class);
                }
                while let Some(handler) = handlers.next_if(|h| h.entry <= pc) {
                    order.put(self.class(&handler.exception));
                }
                if let Some(index) = operand(&code.bytes, pc) {
                    order.put(index);
                }
                pc += instruction_length(&code.bytes, pc, 0);
            }
        }
        // Frames and bootstrap methods have their own. Discarded code left the rest behind.
        for code in &*codes {
            for item in code.frames.values().flat_map(|f| f.held.iter().chain(&f.stack)) {
                if let Held::Class(class) = item {
                    order.put(*class);
                }
            }
        }
        for bootstrap in &self.bootstraps {
            if let Bootstrap::Indexed(handle, args) = bootstrap {
                args.iter().for_each(|&arg| order.put(arg));
                order.put(*handle);
            }
        }
        let count = usize::from(order.next) - 1;
        let indices = order.indices;
        self.renumber(items, count, &indices);
        for code in codes {
            code.renumber_constants(&indices)?;
        }
        Ok(())
    }

    fn renumber(&mut self, items: Vec<Constant>, count: usize, new: &[u16]) {
        let map = |old: u16| new[usize::from(old)];
        let mut ordered = vec![Constant::Reserved; count];
        let mut descriptors = IndexBits::default();
        for (i, item) in items.into_iter().enumerate() {
            let index = new[i + 1];
            if index == 0 {
                continue;
            }
            let item = match item {
                Constant::Class(a) => Constant::Class(map(a)),
                Constant::String(a) => Constant::String(map(a)),
                Constant::Handle(kind, a) => Constant::Handle(kind, map(a)),
                Constant::MethodType(a) => Constant::MethodType(map(a)),
                Constant::Module(a) => Constant::Module(map(a)),
                Constant::Package(a) => Constant::Package(map(a)),
                Constant::InvokeDynamic(b, a) => Constant::InvokeDynamic(b, map(a)),
                Constant::Dynamic(b, a) => Constant::Dynamic(b, map(a)),
                Constant::NameType(a, b) => Constant::NameType(map(a), map(b)),
                Constant::Field(a, b) => Constant::Field(map(a), map(b)),
                Constant::Method(a, b) => Constant::Method(map(a), map(b)),
                Constant::InterfaceMethod(a, b) => Constant::InterfaceMethod(map(a), map(b)),
                other => other,
            };
            if self.descriptors.contains(i as u16 + 1) {
                descriptors.insert(index);
            }
            ordered[usize::from(index) - 1] = item;
        }
        self.reindex(&ordered, map);
        self.items = ordered;
        self.descriptors = descriptors;
        self.renumber_uses(map);
    }
}

/// The constant pool index in the instruction at `pc`.
fn operand(bytes: &[u8], pc: usize) -> Option<u16> {
    match bytes[pc] {
        0x12 => Some(bytes[pc + 1].into()),
        0x13 | 0x14 | 0xb2..=0xbb | 0xbd | 0xc0 | 0xc1 | 0xc5 => Some(word(bytes, pc + 1)),
        _ => None,
    }
}

impl Code {
    /// Notes a class that javac's `ClassReferenceVisitor` finds in a constant expression.
    pub fn refer_to_class(&mut self, class: u16) {
        if self.alive() {
            self.class_references.push((self.position(), class));
        }
    }

    /// Notes the classes in `folded`, which a constant replaces.
    pub fn keep_class_references(&mut self, folded: &Code) {
        let at = self.position();
        self.class_references
            .extend(folded.class_references.iter().map(|&(_, class)| (at, class)));
    }

    pub fn take_class_references(&mut self, start: usize) -> impl Iterator<Item = u16> + use<> {
        let from = self.class_references.partition_point(|&(at, _)| at < start);
        self.class_references.split_off(from).into_iter().map(|(_, class)| class)
    }

    fn renumber_constants(&mut self, new: &[u16]) -> Result<()> {
        let mut edits = vec![];
        let mut pc = 0;
        while pc < self.bytes.len() {
            let length = instruction_length(&self.bytes, pc, 0);
            if let Some(old) = operand(&self.bytes, pc) {
                let index = new[usize::from(old)];
                let [high, low] = index.to_be_bytes();
                match self.bytes[pc] {
                    0x12 if high == 0 => self.bytes[pc + 1] = low,
                    0x12 => edits.push((pc, vec![0x13, high, low])),
                    0x13 if high == 0 => edits.push((pc, vec![0x12, low])),
                    _ => self.bytes[pc + 1..pc + 3].copy_from_slice(&[high, low]),
                }
            }
            pc += length;
        }
        for frame in self.frames.values_mut() {
            for item in frame.held.iter_mut().chain(&mut frame.stack) {
                if let Held::Class(class) = item {
                    *class = new[usize::from(*class)];
                }
            }
        }
        if edits.is_empty() {
            return Ok(());
        }
        // The other width is one byte shorter or longer.
        let edits: Vec<_> = edits
            .iter()
            .map(|(pc, with)| (*pc, pc + 5 - with.len(), with.as_slice()))
            .collect();
        self.rewrite(&edits)
    }
}
