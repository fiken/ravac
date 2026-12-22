use super::{Limit, bootstrap, branches, count, signature_classes, u2};
use crate::hash::{HashMap, HashSet};
use crate::syntax::{Class, Result};

#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) enum Constant {
    Float(u32),
    Double(u64),
    Long(i64),
    Reserved,
    Utf8(std::rc::Rc<str>),
    /// Keep late-numbered accessors separate from user strings and member names.
    AccessName(std::rc::Rc<str>),
    RawUtf8(Vec<u8>),
    Int(i32),
    Class(u16),
    String(u16),
    NameType(u16, u16),
    Field(u16, u16),
    Method(u16, u16),
    InterfaceMethod(u16, u16),
    Handle(u8, u16),
    MethodType(u16),
    InvokeDynamic(u16, u16),
    Dynamic(u16, u16),
    Module(u16),
    Package(u16),
}

pub enum PrimitiveLabel {
    Long(i64),
    Float(u32),
    Double(u64),
    Boolean(bool),
    /// A primitive type by its descriptor.
    Class(String),
}

pub(super) struct ConstantMark {
    items: usize,
    bootstraps: usize,
}

/// Bitmap of constant pool indices.
#[derive(Default)]
pub(super) struct IndexBits(Vec<u64>);

impl IndexBits {
    pub(super) fn insert(&mut self, index: u16) {
        let word = usize::from(index >> 6);
        if word >= self.0.len() {
            self.0.resize(word + 1, 0);
        }
        self.0[word] |= 1 << (index & 63);
    }

    fn remove(&mut self, index: u16) {
        if let Some(word) = self.0.get_mut(usize::from(index >> 6)) {
            *word &= !(1 << (index & 63));
        }
    }

    pub(super) fn contains(&self, index: u16) -> bool {
        self.0
            .get(usize::from(index >> 6))
            .is_some_and(|word| word & (1 << (index & 63)) != 0)
    }
}

/// The constant pool and the bootstrap methods its dynamic constants refer to.
#[derive(Default)]
pub struct ConstantPool {
    pub(super) items: Vec<Constant>,
    pub(super) bootstraps: indexmap::IndexSet<bootstrap::Bootstrap>,
    indices: HashMap<Constant, u16>,
    utf_indices: HashMap<std::rc::Rc<str>, u16>,
    /// Utf8 entries used as descriptors or signatures.
    pub(super) descriptors: IndexBits,
    /// Entries used only by bootstrap methods. javac writes these last.
    bootstrap_entries: HashSet<u16>,
    pub(super) bootstrap_phase: bool,
    /// Bootstrap methods in the order the written code first uses them.
    bootstrap_uses: indexmap::IndexSet<u16>,
    /// The entries that the constructor of an anonymous class uses.
    pub(super) constructor_uses: Vec<u16>,
    /// How many of them it uses before it stores the outer instance.
    pub(super) constructor_store: usize,
    in_constructor: bool,
    /// Classes that `Gen.normalizeDefs` enters for the initializers of constant fields.
    pub initial_classes: Vec<u16>,
    /// Classes in the conditions and constants that `Lower` removed, entered last first.
    pub pruned_classes: Vec<u16>,
}

impl ConstantPool {
    /// Finds the constants at their new indices, where 0 drops one.
    pub(super) fn reindex(&mut self, items: &[Constant], map: impl Fn(u16) -> u16) {
        self.utf_indices.retain(|_, index| {
            *index = map(*index);
            *index != 0
        });
        self.indices.clear();
        for (item, index) in items.iter().zip(1..) {
            if !matches!(item, Constant::Utf8(_) | Constant::Reserved) {
                self.indices.entry(item.clone()).or_insert(index);
            }
        }
    }

    pub(super) fn renumber_uses(&mut self, map: impl Fn(u16) -> u16) {
        self.bootstrap_entries = self.bootstrap_entries.drain().map(&map).filter(|&i| i != 0).collect();
        self.bootstraps = std::mem::take(&mut self.bootstraps)
            .into_iter()
            .map(|bootstrap| match bootstrap {
                bootstrap::Bootstrap::Indexed(handle, args) => bootstrap::Bootstrap::Indexed(
                    map(handle),
                    args.into_iter().map(&map).collect(),
                ),
                other => other,
            })
            .collect();
        // The code uses them in this order now.
        self.constructor_uses.clear();
        self.constructor_store = 0;
    }
    pub(crate) fn note_constructor(&mut self, on: bool) {
        self.in_constructor = on;
    }

    pub(super) fn note_outer_store(&mut self) {
        self.constructor_store = self.constructor_uses.len();
    }

    fn note_use(&mut self, index: u16) {
        if self.in_constructor {
            self.constructor_uses.push(index);
        }
    }

    pub(super) fn mark(&self) -> ConstantMark {
        ConstantMark {
            items: self.items.len(),
            bootstraps: self.bootstraps.len(),
        }
    }

    pub(super) fn truncate(&mut self, from: ConstantMark) {
        self.bootstraps.truncate(from.bootstraps);
        self.constructor_uses.retain(|&index| usize::from(index) <= from.items);
        for (i, constant) in self.items.drain(from.items..).enumerate() {
            match &constant {
                Constant::Utf8(text) => self.utf_indices.remove(&**text),
                other => self.indices.remove(other),
            };
            let index = (from.items + i + 1) as u16;
            self.descriptors.remove(index);
            self.bootstrap_entries.remove(&index);
        }
    }

    pub(super) fn utf8_limit(&self) -> Option<Limit> {
        self.items.iter().find_map(|item| match item {
            // CESU-8 takes at most twice as many bytes as UTF-8.
            Constant::Utf8(s)
                if s.len() > usize::from(u16::MAX) / 2
                    && crate::syntax::unicode::java_utf8(s).len() > usize::from(u16::MAX) =>
            {
                Some(Limit::Utf8(s.chars().take(20).collect()))
            }
            _ => None,
        })
    }

    /// Notes the bootstrap methods `code` uses, through `invokedynamic` and `ldc` of a dynamic
    /// constant.
    pub(super) fn note_bootstrap_uses(&mut self, code: &[u8]) {
        let mut pc = 0;
        while pc < code.len() {
            let index = match code[pc] {
                0xba | 0x13 | 0x14 => Some(u16::from_be_bytes([code[pc + 1], code[pc + 2]])),
                0x12 => Some(u16::from(code[pc + 1])),
                _ => None,
            };
            if let Some(index) = index
                && let Some(Constant::InvokeDynamic(bootstrap, _) | Constant::Dynamic(bootstrap, _)) =
                    self.items.get(usize::from(index).wrapping_sub(1))
            {
                self.bootstrap_uses.insert(*bootstrap);
            }
            pc += branches::instruction_length(code, pc, 0);
        }
    }

    /// Like javac's `PoolWriter`, numbers bootstrap methods by first use in the written methods,
    /// then in the arguments of those. Code that is not written leaves unused ones.
    pub(super) fn order_bootstraps(&mut self) {
        let mut order = std::mem::take(&mut self.bootstrap_uses);
        let count = self.bootstraps.len();
        let mut next = 0;
        while let Some(&index) = order.get_index(next) {
            if let Some(bootstrap::Bootstrap::Indexed(_, args)) =
                self.bootstraps.get_index(usize::from(index))
            {
                order.extend(args.iter().filter_map(|&arg| {
                    match self.items.get(usize::from(arg).wrapping_sub(1)) {
                        Some(&Constant::Dynamic(nested, _)) => Some(nested),
                        _ => None,
                    }
                }));
            }
            next += 1;
        }
        // A constant whose bootstrap method is not written becomes its own name and type.
        for i in 0..self.items.len() {
            if let Constant::InvokeDynamic(index, name) | Constant::Dynamic(index, name) = self.items[i]
                && !order.contains(&index)
            {
                let name = self.items[usize::from(name) - 1].clone();
                self.indices.remove(&std::mem::replace(&mut self.items[i], name));
            }
        }
        let order: Vec<usize> = order.into_iter().map(usize::from).collect();
        if order.len() == count && order.iter().enumerate().all(|(new, &old)| new == old) {
            return;
        }
        let mut renumber = vec![0u16; count];
        for (new, &old) in order.iter().enumerate() {
            renumber[old] = new as u16;
        }
        let old = std::mem::take(&mut self.bootstraps);
        let mut slots: Vec<Option<bootstrap::Bootstrap>> = old.into_iter().map(Some).collect();
        self.bootstraps = order.iter().map(|&i| slots[i].take().unwrap()).collect();
        self.renumber_bootstraps(&renumber);
    }

    /// Renames the lambda methods that bootstrap methods refer to.
    pub(super) fn rename_lambdas(&mut self, renames: &HashMap<bootstrap::LambdaMember, String>) {
        let mut renumber = vec![];
        for bootstrap in std::mem::take(&mut self.bootstraps) {
            // A new name can match one left by a lambda in pruned code.
            let (index, _) = self.bootstraps.insert_full(bootstrap.renamed(renames));
            renumber.push(index as u16);
        }
        if self.bootstraps.len() != renumber.len() {
            self.renumber_bootstraps(&renumber);
        }
    }

    fn renumber_bootstraps(&mut self, renumber: &[u16]) {
        for item in &mut self.items {
            let renumbered = match *item {
                Constant::InvokeDynamic(b, nat) => {
                    Constant::InvokeDynamic(renumber[usize::from(b)], nat)
                }
                Constant::Dynamic(b, nat) => Constant::Dynamic(renumber[usize::from(b)], nat),
                _ => continue,
            };
            let old = std::mem::replace(item, renumbered.clone());
            if let Some(index) = self.indices.remove(&old) {
                self.indices.insert(renumbered, index);
            }
        }
    }

    pub fn rename_accessors(&mut self, renames: &HashMap<String, String>) {
        let mut renamed = vec![];
        for (index, item) in self.items.iter_mut().enumerate() {
            if let Constant::AccessName(text) = item
                && let Some(name) = renames.get(&**text)
            {
                self.indices.remove(item);
                *item = Constant::AccessName(name.as_str().into());
                renamed.push((item.clone(), (index + 1) as u16));
            }
        }
        for (item, index) in renamed {
            self.indices.entry(item).or_insert(index);
        }
    }

    pub(super) fn add(&mut self, constant: Constant) -> u16 {
        let constant = match constant {
            Constant::Float(bits) if f32::from_bits(bits).is_nan() => {
                Constant::Float(f32::NAN.to_bits())
            }
            Constant::Double(bits) if f64::from_bits(bits).is_nan() => {
                Constant::Double(f64::NAN.to_bits())
            }
            value => value,
        };
        if let Some(index) = self.index_of(&constant) {
            return index;
        }
        self.reserve_first();
        self.items.push(constant.clone());
        // write() checks the pool size before any class file is published.
        let index = self.items.len() as u16;
        if self.bootstrap_phase {
            self.bootstrap_entries.insert(index);
        }
        if matches!(constant, Constant::Long(_) | Constant::Double(_)) {
            self.items.push(Constant::Reserved);
        }
        self.remember(constant, index);
        self.note_use(index);
        index
    }

    fn index_of(&mut self, constant: &Constant) -> Option<u16> {
        let index = *match constant {
            Constant::Utf8(text) => self.utf_indices.get(&**text),
            other => self.indices.get(other),
        }?;
        self.used_outside_bootstrap(index);
        self.note_use(index);
        Some(index)
    }

    fn remember(&mut self, constant: Constant, index: u16) {
        match constant {
            Constant::Utf8(text) => self.utf_indices.insert(text, index),
            other => self.indices.insert(other, index),
        };
    }

    pub(super) fn utf(&mut self, value: &str) -> u16 {
        // Avoid allocating a key for existing text on the most common lookup path.
        if let Some(&index) = self.utf_indices.get(value) {
            self.used_outside_bootstrap(index);
            self.note_use(index);
            return index;
        }
        self.reserve_first();
        let text: std::rc::Rc<str> = value.into();
        self.items.push(Constant::Utf8(text.clone()));
        let index = self.items.len() as u16;
        if self.bootstrap_phase {
            self.bootstrap_entries.insert(index);
        }
        self.utf_indices.insert(text, index);
        self.note_use(index);
        index
    }

    fn used_outside_bootstrap(&mut self, index: u16) {
        if !self.bootstrap_phase && !self.bootstrap_entries.is_empty() {
            self.bootstrap_entries.remove(&index);
        }
    }

    /// A typical class has about a hundred constants. Reserve space to avoid early reallocations.
    fn reserve_first(&mut self) {
        if self.items.is_empty() {
            self.items.reserve(128);
            self.utf_indices.reserve(96);
            self.indices.reserve(48);
        }
    }

    /// Classes referenced by class entries and descriptors in `range`. `bootstrap` selects entries
    /// used only by bootstrap methods.
    pub(super) fn referenced_classes<'p>(
        &'p self,
        entries: impl IntoIterator<Item = usize>,
        bootstrap: bool,
        out: &mut Vec<std::borrow::Cow<'p, str>>,
    ) {
        if bootstrap && self.bootstrap_entries.is_empty() {
            return;
        }
        let any_bootstrap = !self.bootstrap_entries.is_empty();
        for k in entries {
            let index = (k + 1) as u16;
            if any_bootstrap && self.bootstrap_entries.contains(&index) != bootstrap {
                continue;
            }
            match &self.items[k] {
                Constant::Class(name) => {
                    if let Some(Constant::Utf8(name)) = self.items.get(*name as usize - 1) {
                        if name.starts_with('[') {
                            signature_classes(name, out);
                        } else {
                            out.push(std::borrow::Cow::Borrowed(name));
                        }
                    }
                }
                Constant::Utf8(text) if self.descriptors.contains(index) => {
                    signature_classes(text, out);
                }
                _ => {}
            }
        }
    }

    pub fn descriptor(&mut self, value: &str) -> u16 {
        let index = self.utf(value);
        self.descriptors.insert(index);
        index
    }

    pub fn class(&mut self, name: &str) -> u16 {
        let index = self.utf(name);
        self.add(Constant::Class(index))
    }

    pub fn string(&mut self, value: &str) -> u16 {
        let index = self.utf(value);
        self.add(Constant::String(index))
    }

    pub fn int(&mut self, value: i32) -> u16 {
        self.add(Constant::Int(value))
    }

    pub(super) fn member(&mut self, class: &str, name: &str, descriptor: &str) -> (u16, u16) {
        let owner = self.class(class);
        let name = self.utf(name);
        let descriptor = self.descriptor(descriptor);
        (owner, self.add(Constant::NameType(name, descriptor)))
    }

    fn member_ref(
        &mut self,
        owner: &str,
        name: &str,
        desc: &str,
        kind: fn(u16, u16) -> Constant,
        accessor: bool,
    ) -> u16 {
        // The member reference precedes the new constants it references.
        self.reserve_first();
        let slot = self.items.len();
        self.items.push(Constant::Reserved);
        let (class, ty) = if accessor {
            let class = self.class(owner);
            let name = self.add(Constant::AccessName(name.into()));
            let descriptor = self.descriptor(desc);
            (class, self.add(Constant::NameType(name, descriptor)))
        } else {
            self.member(owner, name, desc)
        };
        let entry = kind(class, ty);
        if self.items.len() == slot + 1 {
            self.items.pop();
            return self.add(entry);
        }
        let index = (slot + 1) as u16;
        self.items[slot] = entry.clone();
        self.remember(entry, index);
        if self.bootstrap_phase {
            self.bootstrap_entries.insert(index);
        }
        index
    }

    pub fn access_method(
        &mut self,
        owner: &str,
        name: &str,
        descriptor: &str,
        interface: bool,
    ) -> u16 {
        let kind = if interface {
            Constant::InterfaceMethod
        } else {
            Constant::Method
        };
        self.member_ref(owner, name, descriptor, kind, true)
    }

    pub fn field(&mut self, owner: &str, name: &str, descriptor: &str) -> u16 {
        self.member_ref(owner, name, descriptor, Constant::Field, false)
    }

    pub fn method(&mut self, owner: &str, name: &str, descriptor: &str) -> u16 {
        self.member_ref(owner, name, descriptor, Constant::Method, false)
    }

    pub fn interface_method(&mut self, owner: &str, name: &str, descriptor: &str) -> u16 {
        self.member_ref(owner, name, descriptor, Constant::InterfaceMethod, false)
    }

    pub(super) fn method_type(&mut self, descriptor: &str) -> u16 {
        let desc = self.descriptor(descriptor);
        self.add(Constant::MethodType(desc))
    }

    /// A `StringConcatFactory` call site. Like javac's `PoolWriter`, the recipe and the factory
    /// enter the pool only with the `BootstrapMethods` attribute.
    pub fn string_concat(
        &mut self,
        descriptor: &str,
        recipe: Option<(&str, Vec<String>)>,
    ) -> Result<u16> {
        let name = if recipe.is_some() {
            "makeConcatWithConstants"
        } else {
            "makeConcat"
        };
        let recipe = recipe.map(|(recipe, constants)| (recipe.to_owned(), constants));
        self.dynamic(
            name,
            descriptor,
            bootstrap::Bootstrap::Concat(recipe),
            Constant::InvokeDynamic,
        )
    }

    pub fn string_template(
        &mut self,
        descriptor: &str,
        fragments: Option<&[String]>,
    ) -> Result<u16> {
        self.bootstrap_phase = true;
        let (name, bootstrap, args) = if let Some(fragments) = fragments {
            (
                "newStringTemplate",
                "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;[Ljava/lang/String;)Ljava/lang/invoke/CallSite;",
                fragments.iter().map(|s| self.string(s)).collect(),
            )
        } else {
            (
                "newLargeStringTemplate",
                "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;",
                vec![],
            )
        };
        let meta = self.method("java/lang/runtime/TemplateRuntime", name, bootstrap);
        let handle = self.add(Constant::Handle(6, meta));
        self.bootstrap_phase = false;
        self.dynamic(
            "process",
            descriptor,
            (handle, args),
            Constant::InvokeDynamic,
        )
    }

    pub fn record_method(&mut self, class: &Class, method: &crate::syntax::Method) -> Result<u16> {
        self.bootstrap_phase = true;
        let bootstrap = self.method("java/lang/runtime/ObjectMethods", "bootstrap", "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/TypeDescriptor;Ljava/lang/Class;Ljava/lang/String;[Ljava/lang/invoke/MethodHandle;)Ljava/lang/Object;");
        let handle = self.add(Constant::Handle(6, bootstrap));
        let components = class.components.as_ref().unwrap();
        let names = components
            .iter()
            .map(|component| component.name.as_str())
            .collect::<Vec<_>>()
            .join(";");
        let mut args = vec![self.class(&class.name), self.string(&names)];
        for component in components {
            let field = self.field(&class.name, &component.name, &component.ty.descriptor());
            args.push(self.add(Constant::Handle(1, field)));
        }
        self.bootstrap_phase = false;
        let descriptor = format!("(L{};{}", class.name, &method.descriptor()[1..]);
        self.dynamic(
            &method.name,
            &descriptor,
            (handle, args),
            Constant::InvokeDynamic,
        )
    }

    /// A `typeSwitch` label of javac 23+ for a primitive constant or a primitive type pattern.
    pub fn primitive_label(&mut self, label: PrimitiveLabel) -> Result<u16> {
        self.bootstrap_phase = true;
        let index = match label {
            PrimitiveLabel::Long(value) => Ok(self.add(Constant::Long(value))),
            PrimitiveLabel::Float(bits) => Ok(self.add(Constant::Float(bits))),
            PrimitiveLabel::Double(bits) => Ok(self.add(Constant::Double(bits))),
            PrimitiveLabel::Boolean(value) => {
                let bootstrap = self.method(
                    "java/lang/invoke/ConstantBootstraps",
                    "getStaticFinal",
                    "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/Class;)Ljava/lang/Object;",
                );
                let handle = self.add(Constant::Handle(6, bootstrap));
                let name = if value { "TRUE" } else { "FALSE" };
                self.dynamic(
                    name,
                    "Ljava/lang/Boolean;",
                    (handle, vec![]),
                    Constant::Dynamic,
                )
            }
            PrimitiveLabel::Class(descriptor) => {
                let bootstrap = self.method(
                    "java/lang/invoke/ConstantBootstraps",
                    "primitiveClass",
                    "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/Class;)Ljava/lang/Class;",
                );
                let handle = self.add(Constant::Handle(6, bootstrap));
                self.dynamic(
                    &descriptor,
                    "Ljava/lang/Class;",
                    (handle, vec![]),
                    Constant::Dynamic,
                )
            }
        };
        self.bootstrap_phase = false;
        index
    }

    pub fn enum_label(&mut self, owner: &str, name: &str, exact: bool) -> Result<u16> {
        self.bootstrap_phase = true;
        let label = if exact {
            Ok(self.string(name))
        } else {
            self.enum_desc(owner, name)
        };
        self.bootstrap_phase = false;
        label
    }

    pub fn enum_switch(&mut self, selector: Option<&str>, labels: Vec<u16>) -> Result<u16> {
        match selector {
            Some(name) => self.switch_bootstrap("enumSwitch", &format!("L{name};"), labels),
            None => self.switch_bootstrap("typeSwitch", "Ljava/lang/Object;", labels),
        }
    }

    /// A `SwitchBootstraps` call site taking a selector of type `selector` and the restart index.
    pub fn switch_bootstrap(
        &mut self,
        method: &str,
        selector: &str,
        labels: Vec<u16>,
    ) -> Result<u16> {
        let descriptor = format!("({selector}I)I");
        self.bootstrap_phase = true;
        let bootstrap = self.method("java/lang/runtime/SwitchBootstraps", method, "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;[Ljava/lang/Object;)Ljava/lang/invoke/CallSite;");
        let handle = self.add(Constant::Handle(6, bootstrap));
        self.bootstrap_phase = false;
        self.dynamic(
            method,
            &descriptor,
            (handle, labels),
            Constant::InvokeDynamic,
        )
    }

    fn enum_desc(&mut self, owner: &str, name: &str) -> Result<u16> {
        let invoke = self.method("java/lang/invoke/ConstantBootstraps", "invoke", "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/Class;Ljava/lang/invoke/MethodHandle;[Ljava/lang/Object;)Ljava/lang/Object;");
        let invoke = self.add(Constant::Handle(6, invoke));
        let class_desc = self.interface_method(
            "java/lang/constant/ClassDesc",
            "of",
            "(Ljava/lang/String;)Ljava/lang/constant/ClassDesc;",
        );
        let class_desc = self.add(Constant::Handle(6, class_desc));
        let binary_name = self.string(&owner.replace('/', "."));
        let declaring = self.dynamic(
            "invoke",
            "Ljava/lang/constant/ClassDesc;",
            (invoke, vec![class_desc, binary_name]),
            Constant::Dynamic,
        )?;
        let enum_desc = self.method(
            "java/lang/Enum$EnumDesc",
            "of",
            "(Ljava/lang/constant/ClassDesc;Ljava/lang/String;)Ljava/lang/Enum$EnumDesc;",
        );
        let enum_desc = self.add(Constant::Handle(6, enum_desc));
        let name = self.string(name);
        self.dynamic(
            "invoke",
            "Ljava/lang/Enum$EnumDesc;",
            (invoke, vec![enum_desc, declaring, name]),
            Constant::Dynamic,
        )
    }

    pub(super) fn dynamic(
        &mut self,
        name: &str,
        descriptor: &str,
        bootstrap: impl Into<bootstrap::Bootstrap>,
        kind: fn(u16, u16) -> Constant,
    ) -> Result<u16> {
        let (index, _) = self.bootstraps.insert_full(bootstrap.into());
        let name = self.utf(name);
        let desc = self.descriptor(descriptor);
        let ty = self.add(Constant::NameType(name, desc));
        Ok(self.add(kind(
            u16::try_from(index).map_err(|_| "too many bootstrap methods")?,
            ty,
        )))
    }

    pub(super) fn write(&self, out: &mut Vec<u8>) -> Result<()> {
        count(out, self.items.len() + 1)?;
        for item in &self.items {
            match item {
                Constant::Utf8(s) | Constant::AccessName(s) => {
                    out.push(1);
                    // ASCII without NUL is already valid. Skip the bytewise check.
                    let encoded = if s.is_ascii() && !s.as_bytes().contains(&0) {
                        std::borrow::Cow::Borrowed(s.as_bytes())
                    } else {
                        crate::syntax::unicode::java_utf8(s)
                    };
                    count(out, encoded.len())?;
                    out.extend_from_slice(&encoded);
                }
                Constant::RawUtf8(bytes) => {
                    out.push(1);
                    count(out, bytes.len())?;
                    out.extend(bytes);
                }
                Constant::Handle(kind, index) => {
                    out.extend([15, *kind]);
                    u2(out, *index);
                }
                Constant::MethodType(index) => {
                    out.push(16);
                    u2(out, *index);
                }
                Constant::Module(index) | Constant::Package(index) => {
                    out.push(if matches!(item, Constant::Module(_)) {
                        19
                    } else {
                        20
                    });
                    u2(out, *index);
                }
                Constant::Float(v) => {
                    out.push(4);
                    out.extend(v.to_be_bytes());
                }
                Constant::Double(v) => {
                    out.push(6);
                    out.extend(v.to_be_bytes());
                }
                Constant::Reserved => continue,
                Constant::Long(v) => {
                    out.push(5);
                    out.extend(v.to_be_bytes());
                }
                Constant::Int(v) => {
                    out.push(3);
                    out.extend(v.to_be_bytes());
                }
                Constant::Class(i) | Constant::String(i) => {
                    out.push(if matches!(item, Constant::Class(_)) {
                        7
                    } else {
                        8
                    });
                    u2(out, *i);
                }
                Constant::Field(a, b)
                | Constant::Method(a, b)
                | Constant::InterfaceMethod(a, b)
                | Constant::InvokeDynamic(a, b)
                | Constant::Dynamic(a, b)
                | Constant::NameType(a, b) => {
                    out.push(match item {
                        Constant::Field(..) => 9,
                        Constant::Method(..) => 10,
                        Constant::InterfaceMethod(..) => 11,
                        Constant::Dynamic(..) => 17,
                        Constant::InvokeDynamic(..) => 18,
                        _ => 12,
                    });
                    u2(out, *a);
                    u2(out, *b);
                }
            }
        }
        Ok(())
    }
}
