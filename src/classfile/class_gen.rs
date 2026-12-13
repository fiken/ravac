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
    counted: usize,
    per_method: HashMap<String, usize>,
    deserialize: usize,
}

/// What a class gets besides its source members: lambda bodies, bridges, access methods and the
/// other synthetic methods, with their constants in `constants`.
#[derive(Default)]
pub struct ClassGen {
    pub emitting: bool,
    pub enum_map: Option<String>,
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
    /// Names from the class-wide lambda counter with their source order.
    counted_lambdas: Vec<(String, usize)>,
    synthetic_bodies: HashMap<(usize, String), LambdaMember>,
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
            counted: self.counted_lambdas.len(),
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
        self.counted_lambdas.truncate(mark.counted);
        self.lambda_name_counts = mark.per_method;
        self.deserialize_cases.truncate(mark.deserialize);
    }

    pub fn add_lambda_method(&mut self, method: Method, code: Code, order: usize) {
        self.lambda_methods.push((method, Some(code), order));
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

    pub fn sort_lambdas(&mut self) {
        self.lambda_methods.sort_by_key(|(_, _, order)| *order);
    }

    /// javac 21 numbers lambdas as its `LambdaToMethod` analyzer completes them, after their
    /// bodies and in source order across the class's members. Ravac compiles field initializers
    /// with each constructor, so renumber the class-wide counter by source order and list the
    /// lambda methods to match.
    pub fn order_lambdas(&mut self, class: &Class) {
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
        let mut members = HashMap::default();
        for (method, ..) in &mut self.lambda_methods {
            if let Some(name) = renames.remove(&method.name) {
                let member = LambdaMember::new(
                    &class.name,
                    &method.name,
                    method.descriptor(),
                    class.flags & crate::syntax::INTERFACE != 0,
                );
                members.insert(member, name.clone());
                method.name = name;
            }
        }
        if !members.is_empty() {
            self.constants.bootstraps = std::mem::take(&mut self.constants.bootstraps)
                .into_iter()
                .map(|bootstrap| bootstrap.renamed(&members))
                .collect();
        }
    }
}
