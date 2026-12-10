mod bootstrap;
pub(crate) use bootstrap::LambdaMember;
mod branches;
pub(crate) use branches::SwitchEdge;
mod bridge;
mod debug;
mod lambda_bodies;
pub(crate) mod synthetic;
pub(crate) use debug::DebugOptions;
mod annotations;
mod module;
use crate::classpath::Classes;
use crate::hash::{HashMap, HashSet};
pub(crate) use annotations::{AnnotationScope, LocalTarget};
pub(crate) use module::{ACC_TRANSITIVE, ModuleOutput, encode_module};
use std::collections::BTreeMap;

use crate::syntax::{Class, Literal, Result, Type};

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
            (Self::Pool, true) => "compiler.err.limit.pool".into(),
            (Self::Pool, false) => "too many constants".into(),
            (Self::Utf8(prefix), true) => format!("compiler.err.limit.string.overflow: {prefix}"),
            (Self::Utf8(prefix), false) => format!(
                "UTF8 representation for string \"{prefix}...\" is too long for the constant pool"
            ),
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

#[derive(Clone, PartialEq, Eq, Hash)]
enum Constant {
    Float(u32),
    Double(u64),
    Long(i64),
    Reserved,
    Utf8(std::rc::Rc<str>),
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

pub struct PoolCheckpoint {
    items: usize,
    bootstraps: usize,
    dependents: usize,
}

/// Bitmap of constant pool indices.
#[derive(Default)]
struct IndexBits(Vec<u64>);

impl IndexBits {
    fn insert(&mut self, index: u16) {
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

    fn contains(&self, index: u16) -> bool {
        self.0
            .get(usize::from(index >> 6))
            .is_some_and(|word| word & (1 << (index & 63)) != 0)
    }
}

pub struct LambdaMark {
    methods: usize,
    count: usize,
    counted: usize,
    per_method: HashMap<String, usize>,
    deserialize: usize,
}

#[derive(Default)]
pub struct Pool {
    pub emitting: bool,
    pub enum_map: Option<String>,
    items: Vec<Constant>,
    lambda_count: usize,
    lambda_bodies: Option<Box<lambda_bodies::Bodies>>,
    bridge_annotations: HashMap<(String, String), bridge::BridgeAnnotations>,
    code_annotation_pool: Option<Box<Pool>>,
    synthetic_methods: Vec<(crate::syntax::Method, Option<Code>)>,
    access_methods: Vec<(crate::syntax::Method, Option<Code>)>,
    lambda_methods: Vec<(crate::syntax::Method, Option<Code>, usize)>,
    /// Names from the class-wide lambda counter with their source order.
    counted_lambdas: Vec<(String, usize)>,
    synthetic_bodies: HashMap<(usize, String), LambdaMember>,
    pub long_string_reported: bool,
    pub invalid_parameters: bool,
    lambda_name_counts: HashMap<String, usize>,
    pub deserialize_cases: Vec<DeserializeCase>,
    bootstraps: indexmap::IndexSet<bootstrap::Bootstrap>,
    indices: HashMap<Constant, u16>,
    utf_indices: HashMap<std::rc::Rc<str>, u16>,
    /// Utf8 entries used as descriptors or signatures.
    descriptors: IndexBits,
    /// Entries used only by bootstrap methods. javac writes these last.
    bootstrap_entries: HashSet<u16>,
    bootstrap_phase: bool,
    /// Bootstrap methods in the order the written code first uses them.
    bootstrap_uses: indexmap::IndexSet<u16>,
}

impl Pool {
    /// Notes the bootstrap methods `code` uses, through `invokedynamic` and `ldc` of a dynamic
    /// constant.
    fn note_bootstrap_uses(&mut self, code: &[u8]) {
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
            pc += branches::instruction_length(code, pc);
        }
    }

    /// Like javac's `PoolWriter`, numbers bootstrap methods by first use in the written methods.
    fn order_bootstraps(&mut self) {
        let uses = std::mem::take(&mut self.bootstrap_uses);
        let count = self.bootstraps.len();
        let mut order: Vec<usize> = uses
            .into_iter()
            .map(usize::from)
            .filter(|&i| i < count)
            .collect();
        let used: HashSet<usize> = order.iter().copied().collect();
        order.extend((0..count).filter(|i| !used.contains(i)));
        if order.iter().enumerate().all(|(new, &old)| new == old) {
            return;
        }
        let mut renumber = vec![0u16; count];
        for (new, &old) in order.iter().enumerate() {
            renumber[old] = new as u16;
        }
        let old = std::mem::take(&mut self.bootstraps);
        let mut slots: Vec<Option<bootstrap::Bootstrap>> = old.into_iter().map(Some).collect();
        self.bootstraps = order.iter().map(|&i| slots[i].take().unwrap()).collect();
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
    fn dependent_count(&self) -> usize {
        self.synthetic_methods.len()
            + self.access_methods.len()
            + self.lambda_methods.len()
            + self.deserialize_cases.len()
    }

    pub fn checkpoint(&self) -> PoolCheckpoint {
        PoolCheckpoint {
            items: self.items.len(),
            bootstraps: self.bootstraps.len(),
            dependents: self.dependent_count(),
        }
    }

    pub fn discard_unused(&mut self, from: PoolCheckpoint) {
        // A synthetic method can reference constants from dead code.
        if self.dependent_count() != from.dependents {
            return;
        }
        self.bootstraps.truncate(from.bootstraps);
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

    pub fn emitting() -> Self {
        Self {
            emitting: true,
            ..Self::default()
        }
    }
    pub fn lambda_name(
        &mut self,
        class: &Class,
        enclosing: &str,
        descriptor: &str,
        per_method: bool,
        order: usize,
    ) -> String {
        let prefix = format!("lambda${enclosing}$");
        let next = if per_method {
            self.lambda_name_counts.entry(prefix.clone()).or_default()
        } else {
            &mut self.lambda_count
        };
        loop {
            let name = format!("{prefix}{next}");
            *next += 1;
            if !class
                .methods
                .iter()
                .any(|m| m.name == name && (!per_method || m.descriptor() == descriptor))
            {
                if !per_method {
                    self.counted_lambdas.push((name.clone(), order));
                }
                return name;
            }
        }
    }
    pub fn indexed_lambda_name(&mut self, prefix: String, start: usize) -> String {
        let next = self
            .lambda_name_counts
            .entry(prefix.clone())
            .or_insert(start);
        let name = format!("{prefix}{next}");
        *next += 1;
        name
    }
    pub fn synthetic_body(&self, key: usize, descriptor: &str) -> Option<LambdaMember> {
        self.synthetic_bodies
            .get(&(key, descriptor.to_owned()))
            .cloned()
    }
    pub fn remember_synthetic_body(
        &mut self,
        key: usize,
        descriptor: String,
        member: LambdaMember,
    ) {
        self.synthetic_bodies.insert((key, descriptor), member);
    }
    fn pool_overflow(&self) -> bool {
        let limit = usize::from(u16::MAX);
        self.items.len() >= limit
            || self
                .code_annotation_pool
                .as_ref()
                .is_some_and(|p| p.items.len() >= limit)
    }

    pub fn exceeded_limit(&self) -> Option<Limit> {
        if self.pool_overflow() {
            return Some(Limit::Pool);
        }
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
    pub fn add_synthetic(&mut self, method: crate::syntax::Method, code: Code) {
        self.synthetic_methods.push((method, Some(code)));
    }
    /// Reorders the bridges, the only methods added so far, by `key`.
    pub fn sort_bridges<K: Ord>(&mut self, mut key: impl FnMut(&crate::syntax::Method) -> K) {
        self.synthetic_methods
            .sort_by_cached_key(|(method, _)| key(method));
    }
    /// javac's `Lower` creates access methods after the lambdas.
    pub fn add_access_method(&mut self, method: crate::syntax::Method, code: Code) {
        self.access_methods.push((method, Some(code)));
    }
    pub fn lambda_mark(&self) -> LambdaMark {
        LambdaMark {
            methods: self.lambda_methods.len(),
            count: self.lambda_count,
            counted: self.counted_lambdas.len(),
            per_method: self.lambda_name_counts.clone(),
            deserialize: self.deserialize_cases.len(),
        }
    }
    /// Drops the lambdas created since `mark`, as javac 24+ does for code `Lower` prunes.
    pub fn drop_lambdas_since(&mut self, mark: LambdaMark) {
        self.lambda_methods.truncate(mark.methods);
        self.lambda_count = mark.count;
        self.counted_lambdas.truncate(mark.counted);
        self.lambda_name_counts = mark.per_method;
        self.deserialize_cases.truncate(mark.deserialize);
    }
    pub fn add_lambda_method(&mut self, method: crate::syntax::Method, code: Code, order: usize) {
        self.lambda_methods.push((method, Some(code), order));
    }
    /// Lambda methods in javac order (`LambdaToMethod` prepends them), with `$deserializeLambda$`
    /// first.
    pub fn finish_lambda_methods(&mut self, deserialize: Option<(crate::syntax::Method, Code)>) {
        let lambdas = std::mem::take(&mut self.lambda_methods);
        self.synthetic_methods
            .extend(deserialize.map(|(method, code)| (method, Some(code))));
        self.synthetic_methods.extend(
            lambdas
                .into_iter()
                .rev()
                .map(|(method, code, _)| (method, code)),
        );
    }
    /// Renames Utf8 entries, such as access methods numbered late.
    pub fn rename_utf8(&mut self, renames: &HashMap<String, String>) {
        let mut renamed = vec![];
        for (index, item) in self.items.iter_mut().enumerate() {
            if let Constant::Utf8(text) = item
                && let Some(name) = renames.get(&**text)
            {
                self.utf_indices.remove(&**text);
                *text = name.as_str().into();
                renamed.push((text.clone(), (index + 1) as u16));
            }
        }
        for (text, index) in renamed {
            self.utf_indices.entry(text).or_insert(index);
        }
    }

    pub fn sort_lambdas(&mut self) {
        self.lambda_methods.sort_by_key(|(_, _, order)| *order);
    }

    /// javac 21 numbers lambdas as its `LambdaToMethod` analyzer completes them, after their
    /// bodies and in source order across the class's members. Ravac compiles field initializers
    /// with each constructor, so renumber the class-wide counter by source order and list the
    /// lambda methods to match.
    pub fn order_lambdas(&mut self) {
        let mut counted = std::mem::take(&mut self.counted_lambdas);
        self.lambda_methods.sort_by_key(|(_, _, order)| *order);
        if counted.len() < 2 {
            return;
        }
        let split = |name: &str| -> Option<(String, usize)> {
            let (prefix, number) = name.rsplit_once('$')?;
            Some((prefix.to_owned(), number.parse().ok()?))
        };
        let Some(parts) = counted
            .iter()
            .map(|(name, _)| split(name))
            .collect::<Option<Vec<_>>>()
        else {
            return;
        };
        let mut numbers: Vec<usize> = parts.iter().map(|(_, n)| *n).collect();
        numbers.sort_unstable();
        let mut by_order: Vec<usize> = (0..counted.len()).collect();
        by_order.sort_by_key(|&i| (counted[i].1, i));
        let mut renames = HashMap::default();
        for (&i, number) in by_order.iter().zip(numbers) {
            let name = format!("{}${number}", parts[i].0);
            if name != counted[i].0 {
                renames.insert(std::mem::take(&mut counted[i].0), name);
            }
        }
        for (method, ..) in &mut self.lambda_methods {
            if let Some(name) = renames.get(&method.name) {
                method.name = name.clone();
            }
        }
        self.bootstraps = std::mem::take(&mut self.bootstraps)
            .into_iter()
            .map(|bootstrap| bootstrap.renamed(&renames))
            .collect();
        let mut renamed = vec![];
        for (index, item) in self.items.iter_mut().enumerate() {
            if let Constant::Utf8(text) = item
                && let Some(name) = renames.get(&**text)
            {
                self.utf_indices.remove(&**text);
                *text = name.as_str().into();
                renamed.push((text.clone(), (index + 1) as u16));
            }
        }
        self.utf_indices.extend(renamed);
    }
    fn add(&mut self, constant: Constant) -> u16 {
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
        index
    }
    fn index_of(&mut self, constant: &Constant) -> Option<u16> {
        let index = *match constant {
            Constant::Utf8(text) => self.utf_indices.get(&**text),
            other => self.indices.get(other),
        }?;
        self.used_outside_bootstrap(index);
        Some(index)
    }
    fn remember(&mut self, constant: Constant, index: u16) {
        match constant {
            Constant::Utf8(text) => self.utf_indices.insert(text, index),
            other => self.indices.insert(other, index),
        };
    }
    fn utf(&mut self, value: &str) -> u16 {
        // Avoid allocating a key for existing text on the most common lookup path.
        if let Some(&index) = self.utf_indices.get(value) {
            self.used_outside_bootstrap(index);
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
    fn referenced_classes(
        &self,
        range: std::ops::Range<usize>,
        bootstrap: bool,
        out: &mut Vec<String>,
    ) {
        for k in range {
            let index = (k + 1) as u16;
            if self.bootstrap_entries.contains(&index) != bootstrap {
                continue;
            }
            match &self.items[k] {
                Constant::Class(name) => {
                    if let Some(Constant::Utf8(name)) = self.items.get(*name as usize - 1) {
                        if name.starts_with('[') {
                            signature_classes(name, out);
                        } else {
                            out.push(name.to_string());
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
    fn descriptor(&mut self, value: &str) -> u16 {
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
    fn member(&mut self, class: &str, name: &str, descriptor: &str) -> (u16, u16) {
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
    ) -> u16 {
        // The member reference precedes the new constants it references.
        let slot = self.items.len();
        self.items.push(Constant::Reserved);
        let (class, ty) = self.member(owner, name, desc);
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
    pub fn field(&mut self, owner: &str, name: &str, descriptor: &str) -> u16 {
        self.member_ref(owner, name, descriptor, Constant::Field)
    }
    pub fn method(&mut self, owner: &str, name: &str, descriptor: &str) -> u16 {
        self.member_ref(owner, name, descriptor, Constant::Method)
    }
    pub fn interface_method(&mut self, owner: &str, name: &str, descriptor: &str) -> u16 {
        self.member_ref(owner, name, descriptor, Constant::InterfaceMethod)
    }
    fn method_type(&mut self, descriptor: &str) -> u16 {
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

    fn dynamic(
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
    fn write(&self, out: &mut Vec<u8>) -> Result<()> {
        count(out, self.items.len() + 1)?;
        for item in &self.items {
            match item {
                Constant::Utf8(s) => {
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

fn frame_type(ty: &Type) -> Type {
    match ty {
        Type::Extends(bound) => frame_type(bound),
        Type::Super(_) | Type::Wildcard => Type::Object("java/lang/Object".into()),
        _ => ty.clone(),
    }
}

fn verification_type(table: &mut Vec<u8>, ty: &Type, pool: &mut Pool) -> Result<()> {
    match ty {
        Type::Char | Type::Byte | Type::Short | Type::Int | Type::Boolean => table.push(1),
        Type::Float => table.push(2),
        Type::Double => table.push(3),
        Type::Long => table.push(4),
        Type::Variable(..) | Type::Intersection(_) | Type::Member(..) | Type::Capture(_) => {
            table.push(7);
            u2(
                table,
                pool.class(&ty.class_name().ok_or("invalid variable bound")?),
            );
        }
        Type::Object(name) | Type::Parameterized(name, _) => {
            table.push(7);
            u2(table, pool.class(name));
        }
        Type::Array(_) => {
            table.push(7);
            u2(table, pool.class(&ty.descriptor()));
        }
        Type::Null => table.push(5),
        // An unassigned local reserved for a hoisted pattern binding.
        Type::Wildcard => table.push(0),
        Type::Void | Type::Extends(_) | Type::Super(_) => {
            return Err("invalid verification type".into());
        }
    }
    Ok(())
}

/// Give the deferred putfield the first member slot after the store. Keep other constant indices to
/// preserve ldc widths and bytecode positions.
#[derive(Default)]
struct MemberOrder(Vec<u16>);

impl MemberOrder {
    fn for_outer_store(pool: &Pool, first: usize, field: u16) -> Self {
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

struct Frame {
    locals: Vec<Type>,
    uninitialized: Vec<(usize, Option<usize>)>,
    stack: Option<Held>,
    held: Vec<Held>,
}

impl Frame {
    fn relocate(&mut self, offsets: impl Fn(usize) -> usize) {
        for alloc in self
            .uninitialized
            .iter_mut()
            .filter_map(|(_, at)| at.as_mut())
        {
            *alloc = offsets(*alloc);
        }
        for item in self.held.iter_mut().chain(&mut self.stack) {
            if let Held::Uninitialized(at) = item {
                *at = offsets(*at);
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
}

#[derive(Clone, Copy)]
struct OuterStore {
    start: usize,
    end: usize,
    stack: i32,
    pool_start: usize,
}

#[derive(Default)]
pub struct Code {
    debug: debug::DebugTables,
    folded: Vec<(usize, usize, bool)>,
    helper_uses: Vec<(usize, synthetic::Use)>,
    labeled_goto: bool,
    /// Positions where javac's `Code.fixedPc` keeps a `goto` to the next instruction.
    fixed: Vec<usize>,
    /// Branches landed at `landing.0` since the code last advanced.
    landing: (usize, Vec<usize>),
    /// The landing before `landing`, which a removed `goto` exposes again.
    previous_landing: (usize, Vec<usize>),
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
    /// Expected position of a nested buffer's start, for switch padding.
    origin: usize,
    switches: bool,
    distant_jumps: Vec<(usize, usize)>,
    blanks: branches::BlankLocals,
    type_annotations: [Vec<Vec<u8>>; 2],
    pub initialized_this_at: usize,
    bytes: Vec<u8>,
    depth: i32,
    held: Vec<Held>,
    held_width: i32,
    pub max_stack: i32,
    pub max_locals: usize,
    frames: BTreeMap<usize, Frame>,
    handlers: Vec<Handler>,
    pub(crate) record_accessors: Option<Vec<(usize, usize)>>,
    /// The constructor's `this.this$N = this$N` and its required stack depth. Remove it if the
    /// field is omitted. Otherwise fill in the field index during serialization.
    outer_this_store: Option<OuterStore>,
    /// The constant pushed by the code's final bytes, which a conversion may replace.
    constant_push: Option<(usize, crate::constant::Constant)>,
    /// Position of the last instruction emitted by `op`.
    last_op: Option<usize>,
}

impl Code {
    pub fn store_outer_this(&mut self, pool: &Pool, start: usize, previous_stack: i32) {
        self.indexed(0xb5, 0, -2);
        self.outer_this_store = Some(OuterStore {
            start,
            end: self.position(),
            stack: std::mem::replace(&mut self.max_stack, previous_stack),
            pool_start: pool.items.len(),
        });
    }
    pub fn append_expression(&mut self, mut expression: Code) -> Result<()> {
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
        let entries: Vec<usize> = expression.handlers.iter().map(|h| h.entry).collect();
        self.handlers
            .extend(expression.handlers.into_iter().map(|h| Handler {
                start: h.start + base,
                end: h.end + base,
                entry: h.entry + base,
                exception: h.exception,
            }));
        let branch_free = expression.frames.is_empty();
        if let Some(ranges) = expression.record_accessors.filter(|r| !r.is_empty()) {
            self.record_accessors
                .as_mut()
                .ok_or("record pattern outside its region")?
                .extend(ranges.into_iter().map(|(s, e)| (s + base, e + base)));
        }
        for (pc, mut frame) in expression.frames {
            frame.relocate(|at| at + base);
            // Exception dispatch clears the operand stack.
            if !entries.contains(&pc) {
                frame.held.splice(0..0, self.held.iter().cloned());
            }
            self.frames.entry(base + pc).or_insert(frame);
        }
        self.labeled_goto |= expression.labeled_goto;
        self.unreachable |= expression.unreachable;
        self.fixed
            .extend(expression.fixed.into_iter().map(|pc| base + pc));
        self.resolved
            .extend(expression.resolved.into_iter().map(|pc| base + pc));
        self.dead_jumps
            .extend(expression.dead_jumps.into_iter().map(|pc| base + pc));
        if self.dead && !expression.bytes.is_empty() {
            self.unreachable = true;
        }
        self.dead = expression.dead || self.dead && branch_free;
        self.landing.1.clear();
        for (attrs, batch) in self
            .type_annotations
            .iter_mut()
            .zip(expression.type_annotations)
        {
            for mut annotation in batch {
                let at = match annotation[0] {
                    0x43..=0x4b => 1,
                    0x40 | 0x41 if annotation[1..3] == [0, 1] => 3,
                    _ => return Err("unsupported local scope inside call argument".into()),
                };
                let relative = u16::from_be_bytes([annotation[at], annotation[at + 1]]);
                let offset = u16::try_from(base + usize::from(relative))
                    .map_err(|_| "instruction exceeds JVM code limit")?;
                annotation[at..at + 2].copy_from_slice(&offset.to_be_bytes());
                attrs.push(annotation);
            }
        }
        self.max_stack = self
            .max_stack
            .max(self.depth + self.held_width + expression.max_stack);
        self.depth += expression.depth;
        self.max_locals = self.max_locals.max(expression.max_locals);
        self.blanks.append(expression.blanks, base);
        self.helper_uses.extend(
            expression
                .helper_uses
                .into_iter()
                .map(|(pc, usage)| (base + pc, usage)),
        );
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
        if let Some(at) = expression.last_op
            && at + 1 == expression.bytes.len()
        {
            self.last_op = Some(base + at);
        }
        self.bytes.extend(expression.bytes);
        Ok(())
    }
    pub fn op(&mut self, opcode: u8, delta: i32) {
        self.unreachable |= self.dead;
        if matches!(opcode, 0xa7 | 0xa9..=0xb1 | 0xbf | 0xc8) {
            self.dead = true;
        }
        self.last_op = Some(self.bytes.len());
        self.bytes.push(opcode);
        self.depth += delta;
        debug_assert!(self.depth >= 0);
        self.max_stack = (self.depth + self.held_width).max(self.max_stack);
    }
    /// Removes a trailing one-byte push of `opcode` that ends the code, if there is one.
    pub fn retract_push(&mut self, opcode: u8) -> bool {
        let end = self.bytes.len();
        if self.bytes.last() != Some(&opcode)
            || self.last_op != Some(end - 1)
            || self.frames.contains_key(&end)
        {
            return false;
        }
        self.bytes.pop();
        self.depth -= 1;
        true
    }
    pub fn ldc(&mut self, index: u16) {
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
        {
            if !self.compact_branches()? {
                return Ok(false);
            }
            self.folded.clear();
            self.labeled_goto = false;
            self.unreachable = false;
            self.blanks = Default::default();
        }
        Ok(self.bytes.len() <= MAX_CODE)
    }
    pub fn exceeds_size_limit(&mut self) -> Result<bool> {
        Ok(self.bytes.len() > MAX_CODE && !self.compact()?)
    }
    pub fn indexed(&mut self, opcode: u8, index: u16, delta: i32) {
        self.op(opcode, delta);
        u2(&mut self.bytes, index);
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

    /// An empty buffer for a subexpression that is appended later.
    pub fn nested(&self) -> Code {
        Code {
            record_accessors: self.record_accessors.as_ref().map(|_| Vec::new()),
            origin: self.origin + self.position(),
            dead: self.dead,
            skipped: self.skipped,
            ..Code::default()
        }
    }

    /// A nested buffer expected to start `ahead` bytes after the current position.
    pub fn nested_ahead(&self, ahead: usize) -> Code {
        Code {
            origin: self.origin + self.position() + ahead,
            ..self.nested()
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
        self.last_op = self.last_op.filter(|&at| at < start);
        Some(self.bytes.split_off(start))
    }

    /// Cuts a pure value pushed since `start` and popped right away, returning it without the pop.
    pub fn cut_discarded_value(&mut self, start: usize) -> Option<Vec<u8>> {
        if self.bytes.len() <= start + 1 || self.bytes.last() != Some(&0x57) {
            return None;
        }
        self.bytes.pop();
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
        pool: &mut Pool,
    ) -> Result<()> {
        if dimensions == 1 {
            return self.new_array(descriptor, pool);
        }
        let count = u8::try_from(dimensions).map_err(|_| "array exceeds JVM dimension limit")?;
        self.indexed(0xc5, pool.class(descriptor), 1 - i32::from(count));
        self.bytes.push(count);
        Ok(())
    }
    pub fn clone_array(&mut self, ty: Type, pool: &mut Pool) -> Type {
        let descriptor = ty.descriptor();
        self.indexed(
            0xb6,
            pool.method(&descriptor, "clone", "()Ljava/lang/Object;"),
            0,
        );
        if matches!(ty, Type::Array(_)) {
            ty
        } else {
            Type::Object("java/lang/Object".into())
        }
    }
    pub fn new_array(&mut self, descriptor: &str, pool: &mut Pool) -> Result<()> {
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
        let wide = u16::try_from(slot).map_err(|_| "too many local variables")?;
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
                self.bytes.push(0xc4);
                self.op(opcode, delta);
                u2(&mut self.bytes, wide);
            }
        }
        self.max_locals = self.max_locals.max(slot + delta.unsigned_abs() as usize);
        Ok(())
    }
    pub fn iinc(&mut self, slot: usize, delta: i16) -> Result<()> {
        let wide = u16::try_from(slot).map_err(|_| "too many local variables")?;
        match (u8::try_from(slot), i8::try_from(delta)) {
            (Ok(slot), Ok(delta)) => {
                self.op(0x84, 0);
                self.bytes.extend([slot, delta as u8]);
            }
            _ => {
                self.bytes.push(0xc4);
                self.op(0x84, 0);
                u2(&mut self.bytes, wide);
                self.bytes.extend(delta.to_be_bytes());
            }
        }
        self.max_locals = self.max_locals.max(slot + 1);
        Ok(())
    }
    pub fn literal(&mut self, value: &Literal, pool: &mut Pool) {
        match value {
            Literal::Float(bits) => self.float(f32::from_bits(*bits), pool),
            Literal::Double(bits) => self.double(f64::from_bits(*bits), pool),
            Literal::Long(n) => self.long(*n, pool),
            Literal::Int(n) => self.integer(*n, pool),
            Literal::String(s) => self.ldc(pool.string(s)),
        }
    }
    /// javac's `ImmediateItem.load`.
    pub fn float(&mut self, value: f32, pool: &mut Pool) {
        let start = self.bytes.len();
        if value.to_bits() == 0 || value == 1.0 || value == 2.0 {
            self.op(0x0b + value as u8, 1);
        } else {
            self.ldc(pool.add(Constant::Float(value.to_bits())));
        }
        self.constant_push = Some((start, crate::constant::Constant::Float(value)));
    }
    pub fn double(&mut self, value: f64, pool: &mut Pool) {
        let start = self.bytes.len();
        if value.to_bits() == 0 || value == 1.0 {
            self.op(0x0e + value as u8, 2);
        } else {
            self.indexed(0x14, pool.add(Constant::Double(value.to_bits())), 2);
        }
        self.constant_push = Some((start, crate::constant::Constant::Double(value)));
    }
    pub fn long(&mut self, value: i64, pool: &mut Pool) {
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
        pool: &mut Pool,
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
        self.depth -= value.ty().width();
        Some(value)
    }
    pub fn default_value(&mut self, ty: &Type) {
        match ty {
            Type::Float => self.op(0x0b, 1),
            Type::Double => self.op(0x0e, 2),
            Type::Long => self.op(0x09, 2),
            t if t.reference() => self.op(0x01, 1),
            _ => self.op(0x03, 1),
        }
    }
    pub fn load(&mut self, slot: usize, ty: &Type) -> Result<()> {
        let op = match ty {
            Type::Float => 0x17,
            Type::Double => 0x18,
            Type::Long => 0x16,
            t if t.reference() => 0x19,
            _ => 0x15,
        };
        self.local(op, slot, ty.width())
    }
    pub fn store(&mut self, slot: usize, ty: &Type) -> Result<()> {
        let op = match ty {
            Type::Float => 0x38,
            Type::Double => 0x39,
            Type::Long => 0x37,
            t if t.reference() => 0x3a,
            _ => 0x36,
        };
        self.local(op, slot, -ty.width())
    }
    pub fn integer(&mut self, value: i32, pool: &mut Pool) {
        let start = self.bytes.len();
        self.push_int(value, pool);
        self.constant_push = Some((start, crate::constant::Constant::Int(value)));
    }
    fn push_int(&mut self, value: i32, pool: &mut Pool) {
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
        let pos = self.bytes.len();
        if opcode == 0xa7 && !self.labeled_goto {
            self.labeled_goto = self.frames.contains_key(&pos);
        }
        if self.dead {
            self.dead_jumps.push(pos);
        }
        self.indexed(opcode, 0, delta);
        pos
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
    }
    pub fn goto(&mut self, target: usize) -> Result<()> {
        let distance = target as i64 - self.position() as i64;
        if i16::try_from(distance).is_ok() {
            let edge = self.jump(0xa7, 0);
            self.patch_jump(edge, target)
        } else {
            let offset =
                i32::try_from(distance).map_err(|_| "method exceeds JVM code size limit")?;
            self.op(0xc8, 0);
            self.bytes.extend(offset.to_be_bytes());
            Ok(())
        }
    }
    pub fn land(&mut self, branch: usize, locals: Vec<Type>) -> Result<()> {
        debug_assert_eq!(self.depth, 0);
        let pos = self.mark(locals);
        self.patch_jump(branch, pos)
    }
    pub fn patch_jump(&mut self, branch: usize, target: usize) -> Result<()> {
        if target == self.position() {
            if !self.dead_jumps.contains(&branch) {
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
        Ok(())
    }
    pub fn finish_condition(
        &mut self,
        jumps: Vec<usize>,
        taken: bool,
        end: usize,
        locals: Vec<Type>,
    ) -> Result<()> {
        debug_assert_eq!(self.depth, 0);
        let target = self.mark(locals.clone());
        for jump in jumps {
            self.patch_jump(jump, target)?;
        }
        self.op(if taken { 0x04 } else { 0x03 }, 1);
        self.frame(locals).stack = Some(Held::Value(Type::Int));
        self.patch_jump(end, self.position())
    }
    /// Lands `end` after a value of type `ty` that every incoming edge leaves on the stack.
    pub fn land_value(&mut self, end: usize, ty: &Type, locals: Vec<Type>) -> Result<()> {
        self.frame(locals).stack = Some(Held::Value(frame_type(ty)));
        self.patch_jump(end, self.position())
    }
    pub fn mark(&mut self, locals: Vec<Type>) -> usize {
        debug_assert_eq!(self.depth, 0);
        self.frame(locals);
        self.position()
    }
    fn frame(&mut self, locals: Vec<Type>) -> &mut Frame {
        let pos = self.position();
        self.frames
            .entry(pos)
            .and_modify(|frame| merge_frame_locals(&mut frame.locals, &locals))
            .or_insert(Frame {
                locals,
                uninitialized: vec![],
                stack: None,
                held: self.held.clone(),
            })
    }
    pub fn mark_uninitialized_local(&mut self, local: usize, allocation: usize) {
        for (_, frame) in self.frames.range_mut((allocation + 1)..) {
            frame.uninitialized.push((local, Some(allocation)));
        }
    }
    pub fn mark_reserved_local(&mut self, local: usize, start: usize) {
        for (_, frame) in self.frames.range_mut((start + 1)..) {
            if frame.locals.len() == local + 1 {
                frame.locals.truncate(local);
            } else if frame.locals.len() > local {
                frame.uninitialized.push((local, None));
            }
        }
    }
    pub fn empty_stack(&self) -> bool {
        self.depth == 0
    }
    /// javac's `Code.curCP`, which resolves pending jumps here.
    pub fn resolve_pending(&mut self) {
        if self.skipped > 0 {
            return;
        }
        // javac's `resolvePending` first drops a pending `goto` to here.
        let end = self.position();
        if self.landing.0 == end
            && self.fixed.last() != Some(&end)
            && let Some(&jump) = self.landing.1.iter().find(|&&jump| jump + 3 == end)
            && !self.elide_goto(jump)
            && self.blanks.reaches(jump)
        {
            // Only blank code separates the goto from here, so it goes in the final pass.
            self.blank_jump(jump);
        } else if self.landing.0 == end
            && self.fixed.last() != Some(&end)
            && let Some(&jump) = self.landing.1.iter().find(|&&jump| {
                // javac's `branch(goto_)` after dead code takes over the pending jumps without
                // emitting a goto, so the goto before it is the last instruction.
                jump + 6 == end
                    && self.bytes[jump] == 0xa7
                    && self.bytes[jump + 3] == 0xa7
                    && self.previous_landing.0 == jump + 3
                    && !self.previous_landing.1.is_empty()
                    && !self.fixed.contains(&(jump + 3))
            })
        {
            self.blank_jump(jump);
        }
        self.fix_position();
        if self.landing.0 == self.position() {
            self.resolved.append(&mut self.landing.1);
        }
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

    /// Adds a catch-all range for the handler at `entry`.
    pub fn catch_all(&mut self, start: usize, end: usize, entry: usize) {
        self.handlers.push(Handler {
            start,
            end,
            entry,
            exception: String::new(),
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
        frame.stack = Some(Held::Value(Type::Object(common.to_owned())));
        self.handlers
            .extend(ranges.into_iter().map(|(start, end, exception)| Handler {
                start,
                end,
                entry,
                exception: exception.to_owned(),
            }));
        self.depth = 1;
        self.max_stack = self.max_stack.max(1);
        if self.held.iter().any(|item| matches!(item, Held::Class(_))) {
            // Exception dispatch clears the operand stack, including the field receiver.
            self.op(0x2a, 0);
            self.op(0x5f, 0);
        }
    }
    fn attribute(
        mut self,
        pool: &mut Pool,
        code_constants: Option<&Pool>,
        coverage: bool,
    ) -> Result<Vec<u8>> {
        self.compact()?;
        // javac's `Code.compressCatchTable`.
        let entries: Vec<usize> = self.handlers.iter().map(|h| h.entry).collect();
        if self
            .type_annotations
            .iter()
            .all(|batch| batch.iter().all(|a| a[0] != 0x42))
        {
            self.handlers.retain(|h| {
                h.start != h.end && !(h.start + 1 == h.end && entries.contains(&h.start))
            });
        }
        if !self.distant_jumps.is_empty() {
            return Err("branch exceeds signed 16-bit offset".into());
        }
        if self.bytes.len() > MAX_CODE {
            return Err("method exceeds JVM code size limit".into());
        }
        debug_assert_eq!(self.depth, 0);
        pool.note_bootstrap_uses(&self.bytes);
        let mut out = vec![];
        let store_stack = self.outer_this_store.map_or(0, |store| store.stack);
        count(&mut out, self.max_stack.max(store_stack) as usize)?;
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
            let mut next = 0;
            for (
                offset,
                Frame {
                    locals,
                    uninitialized,
                    stack,
                    held,
                },
            ) in self.frames
            {
                table.push(255);
                count(&mut table, offset - next)?;
                next = offset + 1;
                let extra = uninitialized
                    .iter()
                    .filter(|(index, at)| {
                        at.is_none() && locals.get(*index).is_some_and(|ty| ty.width() == 2)
                    })
                    .count();
                let slotless = locals.iter().filter(|ty| **ty == Type::Void).count();
                count(&mut table, locals.len() + extra - slotless)?;
                for (index, ty) in locals.into_iter().enumerate() {
                    if ty == Type::Void {
                        continue;
                    }
                    if index == 0 && offset < self.initialized_this_at {
                        table.push(6);
                        continue;
                    }
                    if let Some((_, allocation)) =
                        uninitialized.iter().find(|(local, _)| *local == index)
                    {
                        if let Some(at) = allocation {
                            table.push(8);
                            count(&mut table, *at)?;
                        } else {
                            table.resize(table.len() + ty.width() as usize, 0);
                        }
                        continue;
                    }
                    verification_type(&mut table, &ty, pool)?;
                }
                count(&mut table, held.len() + usize::from(stack.is_some()))?;
                for item in held.into_iter().chain(stack) {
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

fn deprecated_attribute(out: &mut Vec<u8>, pool: &mut Pool, deprecated: bool) -> Result<u16> {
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

fn inner_class_entry(entries: &mut Vec<u8>, pool: &mut Pool, inner: &Class) {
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
    pool: &Pool,
    classes: &'c Classes<'_>,
    header_end: usize,
    outer_store: Option<usize>,
    helper: Option<&str>,
) -> (Vec<&'c Class>, Option<usize>) {
    let mut order = vec![];
    let split = outer_store.unwrap_or(0);
    pool.referenced_classes(0..split, false, &mut order);
    if outer_store.is_some() {
        order.push(class.name.clone());
        order.extend(class.outer_instance().map(str::to_owned));
    }
    pool.referenced_classes(split..header_end, false, &mut order);
    for member in [true, false] {
        for c in directly_nested(class, classes) {
            if c.member_name.is_some() == member {
                order.push(c.name.clone());
            }
        }
    }
    pool.referenced_classes(header_end..pool.items.len(), false, &mut order);
    pool.referenced_classes(0..pool.items.len(), true, &mut order);
    let mut seen = HashSet::default();
    let mut nested = vec![];
    let mut helper_index = None;
    for name in &order {
        if Some(name.as_str()) == helper {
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
    host.nested
        .iter()
        .rev()
        .filter_map(|name| classes.find(name).ok().flatten())
        .filter(|c| c.enclosing.as_ref() == Some(&class.name))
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
    pool: &mut Pool,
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

fn enter_inner<'c>(
    name: &str,
    classes: &'c Classes<'_>,
    seen: &mut HashSet<String>,
    nested: &mut Vec<&'c Class>,
) {
    if seen.contains(name) {
        return;
    }
    let Some(class) = classes.find(name).ok().flatten() else {
        return;
    };
    let Some(outer) = &class.enclosing else {
        return;
    };
    enter_inner(outer, classes, seen, nested);
    if seen.insert(name.to_owned()) {
        nested.push(class);
    }
}

/// Classes referenced by a descriptor or signature, in the order javac's signature generator
/// reports them.
fn signature_classes(sig: &str, out: &mut Vec<String>) {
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

fn signature_type(b: &[u8], i: usize, out: &mut Vec<String>) -> usize {
    match b.get(i) {
        Some(b'[' | b'+' | b'-') => signature_type(b, i + 1, out),
        Some(b'T') => b[i..]
            .iter()
            .position(|&c| c == b';')
            .map_or(b.len(), |p| i + p + 1),
        Some(b'L') => {
            let mut i = i + 1;
            let mut name = String::new();
            let mut arguments = vec![];
            loop {
                let start = i;
                while i < b.len() && !matches!(b[i], b'<' | b'.' | b';') {
                    i += 1;
                }
                if !name.is_empty() {
                    name.push('$');
                }
                name.push_str(&String::from_utf8_lossy(&b[start..i]));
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
            out.push(name);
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

fn signature(data: &mut Vec<u8>, pool: &mut Pool, sig: String, descriptor: &str) -> Result<u16> {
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

fn coverage_ids(out: &mut Vec<u8>, pool: &mut Pool, source_id: i128) -> Result<u16> {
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
    pool: &mut Pool,
    methods: Vec<Option<Code>>,
    classes: &Classes<'_>,
) -> Result<Vec<u8>> {
    if pool.pool_overflow() {
        return Err("too many constants".into());
    }
    let code_constants = pool.code_annotation_pool.take();
    let mut body = vec![];
    let outer = class.outer_instance();
    let outer_field = classes.emits_outer_this(class)?;
    let first_store = methods
        .iter()
        .flatten()
        .filter_map(|c| c.outer_this_store)
        .map(|s| s.pool_start)
        .min();
    let (store_field, member_order) = if let Some(outer) = outer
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
        (None, MemberOrder::default())
    };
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
        &mut body,
        (access & !(crate::syntax::STATIC | crate::syntax::PRIVATE | crate::syntax::PROTECTED))
            | visibility,
    );
    u2(&mut body, pool.class(&class.name));
    u2(
        &mut body,
        class.parent.as_ref().map_or(0, |name| pool.class(name)),
    );
    count(&mut body, class.interfaces.len())?;
    for interface in &class.interfaces {
        u2(&mut body, pool.class(interface));
    }
    let header_end = pool.items.len();
    let captures: Vec<_> = class.local_captures().map(|c| &c.field).collect();
    count(
        &mut body,
        class.fields.len() + captures.len() + usize::from(outer_field),
    )?;
    for field in class.fields.iter().chain(captures) {
        u2(&mut body, field.flags);
        u2(&mut body, pool.utf(&field.name));
        u2(&mut body, pool.descriptor(&field.ty.descriptor()));
        let (n, mut data) = annotations::encode(
            &field.annotations,
            annotations::Site::Field(&field.ty),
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
            u2(&mut body, n + 1);
        } else {
            u2(&mut body, n);
        }
        body.extend(data);
    }
    if let Some(outer) = outer.filter(|_| outer_field) {
        u2(&mut body, crate::syntax::FINAL | 0x1000);
        u2(&mut body, pool.utf(&classes.outer_field(class)?));
        u2(&mut body, pool.descriptor(&format!("L{outer};")));
        u2(&mut body, 0);
    }
    let elide_clinit = class.methods.iter().zip(&methods).any(|(method, code)| {
        method.name == "<clinit>"
            && code.as_ref().is_some_and(|c| c.bytes == [0xb1])
            && method
                .body
                .iter()
                .all(|s| matches!(s.kind, crate::syntax::Stmt::InitStatic(..)))
    });
    // javac 21 emits source methods, bridges and lambdas, followed by methods from `Lower`
    // (`$values`, access methods) and finally `<clinit>` from `Gen`.
    let late = |m: &crate::syntax::Method| {
        m.name == "<clinit>" || (m.flags & 0x1000 != 0 && m.name.starts_with("$values"))
    };
    let mut ordered: Vec<(&crate::syntax::Method, Option<Code>)> = vec![];
    let mut lowered = vec![];
    let mut clinit = None;
    for (method, code) in class.methods.iter().zip(methods) {
        if method.name == "<clinit>" {
            clinit = Some((method, code));
        } else if late(method) {
            lowered.push((method, code));
        } else {
            ordered.push((method, code));
        }
    }
    let (synthetic, synthetic_code): (Vec<_>, Vec<_>) = std::mem::take(&mut pool.synthetic_methods)
        .into_iter()
        .unzip();
    let (access, access_code): (Vec<_>, Vec<_>) =
        std::mem::take(&mut pool.access_methods).into_iter().unzip();
    // `Lower` puts access methods first in the class, so Gen numbers their bootstrap methods first.
    for code in access_code.iter().flatten() {
        pool.note_bootstrap_uses(&code.bytes);
    }
    if classes.compiler_level >= 24 {
        // javac 23+ runs LambdaToMethod after Lower, so lambdas follow Lower's methods.
        let (bridges, lambdas): (Vec<_>, Vec<_>) = synthetic
            .iter()
            .zip(synthetic_code)
            .partition(|(method, _)| method.flags & 0x0040 != 0);
        ordered.extend(bridges);
        ordered.extend(lowered);
        ordered.extend(access.iter().zip(access_code));
        ordered.extend(lambdas);
    } else {
        ordered.extend(synthetic.iter().zip(synthetic_code));
        ordered.extend(lowered);
        ordered.extend(access.iter().zip(access_code));
    }
    ordered.extend(clinit);
    count(&mut body, ordered.len() - usize::from(elide_clinit))?;
    for (method, code) in ordered {
        if elide_clinit && method.name == "<clinit>" {
            continue;
        }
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
        u2(&mut body, flags);
        u2(&mut body, pool.utf(&method.name));
        u2(&mut body, pool.descriptor(&class.binary_descriptor(method)));
        let bridge = method.flags & 0x0040 != 0;
        let mut head = vec![];
        let mut n = 0u16;
        if let Some(mut code) = code {
            if let Some(store) = code.outer_this_store {
                let field = store_field.ok_or("outer field store without enclosing instance")?;
                code.bytes[store.end - 2..store.end].copy_from_slice(&field.to_be_bytes());
            }
            if member_order.0.len() >= 2 {
                code.remap_members(&member_order);
            }
            if classes.debug.vars {
                code.close_method_locals(class, method, classes)?;
            }
            attribute(
                &mut head,
                pool.utf("Code"),
                code.attribute(pool, code_constants.as_deref(), classes.debug.coverage)?,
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
            && (bridge
                || outer_param
                || value_of
                || method.params.iter().any(|(n, _)| n == "<name>"));
        let total = method.params.len() + usize::from(outer_param) + capture_params;
        if (names || flagged) && total != 0 {
            let name_index = |pool: &mut Pool, n: &str| if names { pool.utf(n) } else { 0 };
            let mut parameters =
                vec![u8::try_from(total).map_err(|_| "too many method parameters")?];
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
            attribute(&mut data, pool.utf("MethodParameters"), parameters)?;
            n += 1;
        }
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
        u2(&mut body, n);
        body.extend(head);
        body.extend(data);
    }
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
    if class.enclosing.is_some() || !class.nested.is_empty() || host_map.is_some() {
        let host = classes.nest_host(class)?;
        if let Some(owner) = &class.enclosing {
            if classes.target_level >= 11 {
                let index = pool.class(&host.name);
                attribute(
                    &mut nest,
                    pool.utf("NestHost"),
                    index.to_be_bytes().to_vec(),
                )?;
                n += 1;
            }
            if class.member_name.is_none() {
                let mut enclosing = pool.class(owner).to_be_bytes().to_vec();
                let method = if let Some((name, desc)) = class.enclosing_method() {
                    let parent = classes.get(owner)?;
                    let mut constructors = parent.methods.iter().filter(|m| m.name == "<init>");
                    let constructor = if name == "<init>" && desc.is_empty() {
                        constructors.next_back()
                    } else if name == "<init>" && parent.local.is_some() {
                        constructors.find(|m| m.descriptor() == *desc)
                    } else {
                        None
                    };
                    if let Some(m) = constructor {
                        let desc = if desc.is_empty() {
                            // javac uses the source signature with the enclosing instance,
                            // excluding captures, name and ordinal.
                            let mut desc = m.descriptor();
                            if parent.flags & crate::syntax::ENUM != 0 {
                                desc = desc.replacen("(Ljava/lang/String;I", "(", 1);
                            }
                            if let Some(outer) = parent.outer_instance() {
                                desc.insert_str(1, &format!("L{outer};"));
                            }
                            desc
                        } else {
                            parent.binary_descriptor(m)
                        };
                        pool.member(owner, name, &desc).1
                    } else {
                        pool.member(owner, name, desc).1
                    }
                } else {
                    0
                };
                u2(&mut enclosing, method);
                attribute(
                    &mut enclosing_method,
                    pool.utf("EnclosingMethod"),
                    enclosing,
                )?;
                n += 1;
            }
        } else if classes.target_level >= 11 {
            let mut listed = vec![];
            list_nested(host, classes, &mut listed);
            let mut seen = HashSet::default();
            listed.retain(|c| seen.insert(&c.name));
            let mut members = vec![];
            count(&mut members, listed.len() + usize::from(host_map.is_some()))?;
            if let Some(map) = host_map {
                u2(&mut members, pool.class(&map.name));
            }
            for nested in listed {
                u2(&mut members, pool.class(&nested.name));
            }
            attribute(&mut nest, pool.utf("NestMembers"), members)?;
            n += 1;
        }
    }
    pool.order_bootstraps();
    let bootstrap_methods = pool.write_bootstraps()?;
    n += u16::from(!bootstrap_methods.is_empty());
    let mut inner_classes = vec![];
    let helper = if maps.is_empty() {
        None
    } else {
        maps.get(&classes.nest_host(class)?.name)
            .filter(|h| h.used())
    };
    let name = helper.map(|h| h.name.as_str());
    let (nested, mentioned) = inner_class_list(
        class,
        pool,
        classes,
        header_end,
        first_store.filter(|_| outer_field && classes.compiler_level >= 24),
        name,
    );
    let index = if pool.enum_map.is_some() || host_map.is_some_and(|h| h.has_enum_map()) {
        Some(0)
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
    u2(&mut body, n);
    body.extend(data);
    let mut result = vec![0xca, 0xfe, 0xba, 0xbe, 0, 0, 0, classes.target_level + 44];
    member_order.apply_to_pool(&mut pool.items);
    pool.write(&mut result)?;
    result.extend(body);
    Ok(result)
}

pub(super) fn mark_preview(class: &Class, classes: &Classes, bytes: &mut [u8]) {
    if class.source.as_ref().is_some_and(|source| source.preview)
        || classes.preview
            && classes
                .primitive_pattern_classes
                .borrow()
                .contains(&class.name)
    {
        bytes[4..6].copy_from_slice(&u16::MAX.to_be_bytes());
    }
}

/// javac's `State.join`: a local defined differently on two edges is undefined.
fn merge_frame_locals(merged: &mut Vec<Type>, other: &[Type]) {
    let mut kept = 0;
    for (i, (a, b)) in merged.iter_mut().zip(other).enumerate() {
        if a != b {
            if a.width() != b.width() {
                break;
            }
            *a = Type::Wildcard;
            if b.width() == 2 {
                break;
            }
        }
        kept = i + 1;
    }
    merged.truncate(kept);
    while merged.last() == Some(&Type::Wildcard) {
        merged.pop();
    }
}
