use super::pool::{ConstantMark, ConstantPool};
use super::{Code, DeserializeCase, LambdaMember, Limit, bridge, lambda_bodies};
use crate::hash::HashMap;
use crate::syntax::{Class, Method};

pub struct PoolCheckpoint {
    constants: ConstantMark,
    dependents: usize,
}

pub struct LambdaMark {
    methods: usize,
    count: usize,
    numbered: usize,
    duplicates: usize,
    synthetic_bodies: usize,
    per_method: HashMap<String, usize>,
    deserialize: usize,
}

/// A lambda method's name, with a number from the class-wide counter or the one for its prefix.
struct NumberedLambda {
    prefix: String,
    number: usize,
    class_wide: bool,
    /// Source position in the order javac numbers lambdas: the end of the body in javac 21 and
    /// the start of the lambda in javac 24+.
    start: usize,
    end: usize,
}

impl NumberedLambda {
    fn name(&self) -> String {
        format!("{}{}", self.prefix, self.number)
    }
}

/// A lambda that shares the body of the lambda method at index `canonical`.
pub(super) struct DuplicateLambda {
    pub(super) canonical: usize,
    pub(super) name: String,
    pub(super) end: usize,
}

/// What a class gets besides its source members: lambda bodies, bridges, access methods and the
/// other synthetic methods, with their constants in `constants`.
#[derive(Default)]
pub struct ClassGen {
    pub emitting: bool,
    /// At least one assert survives constant folding in this class.
    pub uses_assertion_status: bool,
    pub enum_map: Option<String>,
    /// Only code that `Gen` drops uses the enum map.
    pub unused_enum_map: bool,
    pub long_string_reported: bool,
    /// The last statement or expression with pattern bindings of its own, whose offset javac's
    /// `TransPatterns` gives the handler of record patterns.
    pub pattern_site: usize,
    pub invalid_parameters: bool,
    pub deserialize_cases: Vec<DeserializeCase>,
    pub(super) constants: ConstantPool,
    lambda_count: usize,
    pub(super) lambda_bodies: Option<Box<lambda_bodies::Bodies>>,
    pub(super) bridge_annotations: HashMap<(String, String), bridge::BridgeAnnotations>,
    pub(super) code_annotation_pool: Option<Box<ConstantPool>>,
    pub(super) synthetic_methods: Vec<(Method, Option<Code>)>,
    pub(super) access_methods: Vec<(Method, Option<Code>)>,
    pub(super) lambda_methods: Vec<(Method, Option<Code>, usize)>,
    numbered_lambdas: Vec<NumberedLambda>,
    pub(super) duplicate_lambdas: Vec<DuplicateLambda>,
    synthetic_bodies: indexmap::IndexMap<(usize, String), LambdaMember>,
    lambda_name_counts: HashMap<String, usize>,
}

impl std::ops::Deref for ClassGen {
    type Target = ConstantPool;
    fn deref(&self) -> &ConstantPool {
        &self.constants
    }
}

impl std::ops::DerefMut for ClassGen {
    fn deref_mut(&mut self) -> &mut ConstantPool {
        &mut self.constants
    }
}

impl ClassGen {
    fn dependent_count(&self) -> usize {
        self.synthetic_methods.len()
            + self.access_methods.len()
            + self.lambda_methods.len()
            + self.deserialize_cases.len()
    }

    pub fn checkpoint(&self) -> PoolCheckpoint {
        PoolCheckpoint {
            constants: self.constants.mark(),
            dependents: self.dependent_count(),
        }
    }

    pub fn discard_unused(&mut self, from: PoolCheckpoint) {
        // A synthetic method can reference constants from dead code.
        if self.dependent_count() != from.dependents {
            return;
        }
        self.constants.truncate(from.constants);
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
        (start, end): (usize, usize),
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
                self.numbered_lambdas.push(NumberedLambda {
                    prefix,
                    number: *next - 1,
                    class_wide: !per_method,
                    start,
                    end,
                });
                return name;
            }
        }
    }

    pub fn serial_lambda_name(&mut self, prefix: String, (start, end): (usize, usize)) -> String {
        let next = self.lambda_name_counts.entry(prefix.clone()).or_insert(1);
        let lambda = NumberedLambda {
            prefix,
            number: *next,
            class_wide: false,
            start,
            end,
        };
        *next += 1;
        let name = lambda.name();
        self.numbered_lambdas.push(lambda);
        name
    }

    pub fn numbered_lambdas(&self) -> usize {
        self.numbered_lambdas.len()
    }

    /// The last source position in the lambdas numbered since `from`.
    pub fn lambdas_end(&self, from: usize) -> Option<usize> {
        self.numbered_lambdas[from..].iter().map(|l| l.end).max()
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

    pub(super) fn pool_overflow(&self) -> bool {
        let limit = usize::from(u16::MAX);
        self.constants.items.len() >= limit
            || self
                .code_annotation_pool
                .as_ref()
                .is_some_and(|p| p.items.len() >= limit)
    }

    pub fn exceeded_limit(&self) -> Option<Limit> {
        if self.pool_overflow() {
            return Some(Limit::Pool);
        }
        self.constants.utf8_limit()
    }

    pub fn add_synthetic(&mut self, method: Method, code: Code) {
        self.synthetic_methods.push((method, Some(code)));
    }

    /// Reorders the bridges, the only methods added so far, by `key`.
    pub fn sort_bridges<K: Ord>(&mut self, mut key: impl FnMut(&Method) -> K) {
        self.synthetic_methods
            .sort_by_cached_key(|(method, _)| key(method));
    }

    /// javac's `Lower` creates access methods after the lambdas.
    pub fn add_access_method(&mut self, method: Method, code: Code) {
        self.access_methods.push((method, Some(code)));
    }

    pub fn lambda_mark(&self) -> LambdaMark {
        LambdaMark {
            methods: self.lambda_methods.len(),
            count: self.lambda_count,
            numbered: self.numbered_lambdas.len(),
            duplicates: self.duplicate_lambdas.len(),
            synthetic_bodies: self.synthetic_bodies.len(),
            per_method: self.lambda_name_counts.clone(),
            deserialize: self.deserialize_cases.len(),
        }
    }

    /// Drops the lambdas created since `mark`, as javac 24+ does for code `Lower` prunes.
    pub fn drop_lambdas_since(&mut self, mark: LambdaMark) {
        if self.lambda_methods.len() > mark.methods
            && let Some(bodies) = &mut self.lambda_bodies
        {
            bodies.truncate(mark.methods);
        }
        self.lambda_methods.truncate(mark.methods);
        self.lambda_count = mark.count;
        self.numbered_lambdas.truncate(mark.numbered);
        self.duplicate_lambdas.truncate(mark.duplicates);
        // A later copy of the same `finally` block creates its lambdas again.
        self.synthetic_bodies.truncate(mark.synthetic_bodies);
        self.lambda_name_counts = mark.per_method;
        self.deserialize_cases.truncate(mark.deserialize);
    }

    pub fn add_lambda_method(&mut self, method: Method, code: Code, end: usize) {
        self.lambda_methods.push((method, Some(code), end));
    }

    /// Lambda methods in javac order (`LambdaToMethod` prepends them), with `$deserializeLambda$`
    /// first.
    pub fn finish_lambda_methods(&mut self, deserialize: Option<(Method, Code)>) {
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

    pub fn synthetic_bodies(&mut self) -> impl Iterator<Item = (&Method, &mut Code)> {
        self.synthetic_methods
            .iter_mut()
            .filter_map(|(method, code)| Some((&*method, code.as_mut()?)))
    }

    /// Numbers and lists the lambda methods in source order across the class's members, like
    /// javac. Ravac compiles field initializers with each constructor, and `finally` blocks at
    /// the first exit that runs them.
    pub fn order_lambdas(&mut self, class: &Class) {
        let lambdas = std::mem::take(&mut self.numbered_lambdas);
        let mut counters: HashMap<Option<&str>, Vec<usize>> = HashMap::default();
        for (i, lambda) in lambdas.iter().enumerate() {
            let counter = (!lambda.class_wide).then_some(lambda.prefix.as_str());
            counters.entry(counter).or_default().push(i);
        }
        let mut renames = HashMap::default();
        for mut by_order in counters.into_values() {
            let mut numbers: Vec<usize> = by_order.iter().map(|&i| lambdas[i].number).collect();
            numbers.sort_unstable();
            by_order.sort_by_key(|&i| (lambdas[i].start, i));
            for (&i, number) in by_order.iter().zip(numbers) {
                let lambda = &lambdas[i];
                if number != lambda.number {
                    renames.insert(lambda.name(), format!("{}{number}", lambda.prefix));
                }
            }
        }
        // Of equal lambdas, javac keeps the first.
        let mut kept = HashMap::default();
        for duplicate in std::mem::take(&mut self.duplicate_lambdas) {
            let (_, _, end) = &mut self.lambda_methods[duplicate.canonical];
            if duplicate.end < *end {
                *end = duplicate.end;
                kept.insert(duplicate.canonical, duplicate.name);
            }
        }
        if !renames.is_empty() || !kept.is_empty() {
            let mut members = HashMap::default();
            let mut names = HashMap::default();
            for (i, (method, ..)) in self.lambda_methods.iter_mut().enumerate() {
                let name = kept.remove(&i).unwrap_or_else(|| method.name.clone());
                let name = renames.get(&name).cloned().unwrap_or(name);
                if name == method.name {
                    continue;
                }
                let member = LambdaMember::new(
                    &class.name,
                    &method.name,
                    method.descriptor(),
                    class.flags & crate::syntax::INTERFACE != 0,
                );
                members.insert(member, name.clone());
                names.insert(std::mem::replace(&mut method.name, name.clone()), name);
            }
            self.constants.rename_lambdas(&members);
            for case in &mut self.deserialize_cases {
                let (_, owner, name, _) = &mut case.implementation;
                if *owner == class.name
                    && let Some(new) = names.get(name)
                {
                    name.clone_from(new);
                }
            }
        }
        self.lambda_methods.sort_by_key(|(_, _, end)| *end);
    }
}
