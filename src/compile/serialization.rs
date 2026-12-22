//! Serializable lambdas and method references as in javac's `LambdaToMethod`, including
//! intersection cast targets, `altMetafactory`, stable method names and `$deserializeLambda$`.

use super::*;
use crate::classfile::{AlternateFactory, DeserializeCase};

const SERIALIZED_LAMBDA: &str = "java/lang/invoke/SerializedLambda";

#[derive(Clone, Copy)]
pub(super) enum LambdaOrigin {
    Expression,
    MethodReference,
}

pub(super) struct FunctionalDescriptor<'a, 't> {
    pub owner: &'a Class,
    pub method: &'a Method,
    /// Component that instantiates the functional method.
    pub component: &'t Type,
}

pub(super) struct FunctionalTarget<'a, 't> {
    pub descriptor: FunctionalDescriptor<'a, 't>,
    /// Class created by the factory (the component, or the functional method's owner for
    /// intersections).
    pub class: String,
    pub alternate: Option<AlternateFactory>,
    pub invalid_implementation: bool,
}

impl FunctionalTarget<'_, '_> {
    pub fn serializable(&self) -> bool {
        self.alternate.as_ref().is_some_and(|a| a.serializable)
    }
}

/// Java's `String.hashCode`.
pub(super) fn java_hash(text: &str) -> i32 {
    crate::syntax::unicode::utf16_units(text)
        .fold(0i32, |h, c| h.wrapping_mul(31).wrapping_add(i32::from(c)))
}

/// Method type used by javac in the name (generic signature without synthetic parameters).
fn method_type_signature(method: &Method) -> String {
    method.binary_signature.clone().map_or_else(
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
    )
}

impl<'a> Context<'a, '_> {
    pub(super) fn intersection_interfaces(&self, bounds: &[Type]) -> Result<Vec<&'a Class>> {
        let mut interfaces = vec![];
        for bound in bounds {
            let class = self.object(bound.clone())?;
            if class.flags & INTERFACE != 0
                && (self.classes.compiler_level < 23 || class.flags & ANNOTATION == 0)
            {
                interfaces.push(class);
            } else if class.name != "java/lang/Object" {
                return Err(msg!("compiler.misc.not.a.functional.intf", "intersection type"));
            }
        }
        Ok(interfaces)
    }

    fn intersection_descriptor<'t>(
        &self,
        bounds: &'t [Type],
        interfaces: &[&'a Class],
    ) -> Result<FunctionalDescriptor<'a, 't>> {
        let references::AbstractMethods::One(owner, method) =
            references::joint_abstract_methods(self.classes, interfaces)?
        else {
            return Err(msg!("compiler.misc.not.a.functional.intf", "intersection type"));
        };
        let (owner, method) =
            references::descriptor_symbol(self.classes, bounds, interfaces, method)?
                .unwrap_or((owner, method));
        for bound in bounds.iter().rev() {
            if let Some(name) = bound.class_name()
                && self.classes.is_subtype(&name, &owner.name)?
            {
                return Ok(FunctionalDescriptor {
                    owner,
                    method,
                    component: bound,
                });
            }
        }
        Err("missing functional interface bound".into())
    }

    pub(super) fn functional_descriptor<'t>(
        &self,
        target: &'t Type,
        site: Option<usize>,
    ) -> Result<FunctionalDescriptor<'a, 't>> {
        if let Type::Intersection(bounds) = target {
            return self.intersection_descriptor(bounds, &self.intersection_interfaces(bounds)?);
        }
        if matches!(target, Type::Variable(..) | Type::Capture(_)) {
            return Err(msg!("compiler.misc.not.a.functional.intf", "a type variable"));
        }
        if self.classes.erroneous_type(target)? {
            return Err("erroneous functional interface".into());
        }
        let (owner, method) = self.functional_method(self.object(target.clone())?, site)?;
        Ok(FunctionalDescriptor {
            owner,
            method,
            component: target,
        })
    }

    pub(super) fn functional_target<'t>(
        &mut self,
        target: &'t Type,
        site: usize,
    ) -> Result<FunctionalTarget<'a, 't>> {
        let Type::Intersection(bounds) = target else {
            let descriptor = self.functional_descriptor(target, Some(site))?;
            for argument in target.direct_arguments() {
                self.classes.pass_type_argument(argument)?;
            }
            if descriptor.owner.binary_on_class_path {
                let params = descriptor.method.params.iter().map(|(_, ty)| ty);
                for ty in params.chain([&descriptor.method.ret]) {
                    if let Some(name) = self.classes.missing_class_of(ty)? {
                        return Err(crate::classpath::completion::unknown_class_at(&name, site));
                    }
                }
            }
            let interface = self.object(target.clone())?;
            let serializable = self
                .classes
                .is_subtype(&interface.name, "java/io/Serializable")?;
            let (mut bridges, invalid_implementation) =
                self.implementation_bridges(&[interface], descriptor.method, target, site)?;
            self.default_bridges(interface, &descriptor, target, &mut bridges)?;
            let alternate = (serializable || !bridges.is_empty()).then(|| AlternateFactory {
                serializable,
                markers: vec![],
                bridges,
            });
            return Ok(FunctionalTarget {
                descriptor,
                class: interface.name.clone(),
                alternate,
                invalid_implementation,
            });
        };
        let interfaces = self.intersection_interfaces(bounds)?;
        let descriptor = self.intersection_descriptor(bounds, &interfaces)?;
        let class = descriptor.owner.name.clone();
        let mut serializable = false;
        for interface in &interfaces {
            serializable |= self
                .classes
                .is_subtype(&interface.name, "java/io/Serializable")?;
        }
        let markers = bounds
            .iter()
            .filter_map(Type::class_name)
            .filter(|name| {
                *name != "java/io/Serializable" && *name != "java/lang/Object" && *name != class
            })
            .map(|name| name.into_owned())
            .collect();
        let (bridges, invalid_implementation) =
            self.implementation_bridges(&interfaces, descriptor.method, target, site)?;
        Ok(FunctionalTarget {
            descriptor,
            class,
            invalid_implementation,
            alternate: Some(AlternateFactory {
                serializable,
                markers,
                bridges,
            }),
        })
    }

    /// Default methods that the parameterized descriptor overrides get bridges too, as in javac's
    /// `functionalInterfaceBridges` over the functional interface class of the target.
    fn default_bridges(
        &self,
        interface: &Class,
        descriptor: &FunctionalDescriptor<'a, '_>,
        target: &Type,
        bridges: &mut Vec<String>,
    ) -> Result<()> {
        if !matches!(target, Type::Parameterized(..)) {
            return Ok(());
        }
        let sam = descriptor.method;
        let Some((params, _)) =
            generics::member_signature(self.classes, descriptor.owner, target, sam)?
        else {
            return Ok(());
        };
        let own = sam.descriptor();
        let mut pending = vec![interface];
        let mut seen = vec![];
        while let Some(class) = pending.pop() {
            if seen.contains(&class.name) {
                continue;
            }
            seen.push(class.name.clone());
            for method in &class.methods {
                if method.name != sam.name
                    || method.flags & (ABSTRACT | STATIC | PRIVATE | SYNTHETIC) != 0
                    || method.params.len() != params.len()
                {
                    continue;
                }
                let erasure = method.descriptor();
                if erasure == own || bridges.contains(&erasure) {
                    continue;
                }
                let member = generics::member_signature(self.classes, class, target, method)?
                    .map(|(p, _)| p)
                    .unwrap_or_else(|| method.params.iter().map(|(_, t)| t.clone()).collect());
                let erased: Vec<Type> = member.iter().map(Type::erased).collect();
                if member == params || erased == params {
                    bridges.push(erasure);
                }
            }
            for name in &class.interfaces {
                pending.push(self.classes.get(name)?);
            }
        }
        Ok(())
    }

    /// Before javac 24, a local class could own a lambda in a field initializer.
    fn local_field_owner(&self) -> Option<&'a Class> {
        if self.classes.compiler_level >= 24 {
            return None;
        }
        self.initializing_field?;
        let mut class = self.class;
        loop {
            if class.local.is_some() || class.anonymous.is_some() {
                return Some(self.class);
            }
            class = self.classes.get(class.enclosing.as_ref()?).ok()?;
        }
    }

    fn reference_field(&self, origin: LambdaOrigin) -> Option<&Field> {
        self.initializing_field.filter(|_| {
            self.classes.compiler_level >= 24
                && matches!(origin, LambdaOrigin::MethodReference)
                && !matches!(self.capture_context, CaptureKind::Lambda)
        })
    }

    pub(super) fn lambda_enclosing_name(&self, origin: LambdaOrigin) -> String {
        if let Some(field) = self.reference_field(origin) {
            return field.name.clone();
        }
        if let Some(class) = self.local_field_owner() {
            return match (&class.local, &class.member_name) {
                (Some(local), _) => local.name.clone(),
                (None, Some(member)) => member.clone(),
                _ => String::new(),
            };
        }
        match self.lexical_method.name.as_str() {
            "<clinit>" => "static".into(),
            "<init>" => "new".into(),
            name => name.into(),
        }
    }

    /// `lambda$<method>$<hash>$` for serializable lambdas (javac's `serializedLambdaName`).
    pub(super) fn serial_lambda_prefix(
        &self,
        origin: LambdaOrigin,
        sam_owner: &Class,
        captured: &[(String, Type)],
    ) -> String {
        let enclosing = &self.lexical_method.name;
        let in_initializer = self.initializing_field.is_some() || self.in_initializer_block;
        // Initializers belong to the first constructor in javac's scope, the last one declared.
        let owner = if enclosing == "<init>" && in_initializer {
            self.class
                .methods
                .iter()
                .rev()
                .find(|m| m.name == "<init>")
                .unwrap_or(self.lexical_method)
        } else {
            self.lexical_method
        };
        let owner = if let Some(field) = self.reference_field(origin) {
            field.ty.signature()
        } else if let Some(class) = self.local_field_owner() {
            format!("L{};", class.name)
        } else if enclosing == "<init>" && in_initializer && self.classes.compiler_level >= 24 {
            // Attr gives an initializer lambda a fake `()V` owner.
            "()V".into()
        } else {
            method_type_signature(owner)
        };
        let mut text = format!("{owner}:{} ", sam_owner.name.replace('/', "."));
        let in_lambda = matches!(self.capture_context, CaptureKind::Lambda);
        let assigned = self.declaring.as_deref().or_else(|| {
            self.initializing_field
                .filter(|_| self.classes.compiler_level >= 24 || !in_lambda)
                .map(|f| f.name.as_str())
        });
        if let Some(name) = assigned {
            text.push_str(name);
            text.push('=');
        }
        for (name, ty) in captured {
            let ty = match ty {
                Type::Intersection(_) => ty.erased(),
                _ => ty.clone(),
            };
            text.push_str(&ty.signature());
            text.push(' ');
            text.push_str(name);
            text.push(',');
        }
        format!(
            "lambda${}${:x}$",
            self.lambda_enclosing_name(origin),
            java_hash(&text) as u32
        )
    }

    /// Registers a case in `$deserializeLambda$` for a serializable factory.
    pub(super) fn deserialization_case(
        &mut self,
        sam: &Method,
        interface: String,
        implementation: (u8, crate::classfile::LambdaMember),
        captured: &[Type],
        factory: u16,
        object_method: bool,
        site: usize,
    ) -> Result<()> {
        let (class, name, descriptor) = implementation.1.parts();
        let implementation = if object_method {
            (5, "java/lang/Object".into(), name, descriptor)
        } else {
            (implementation.0, class, name, descriptor)
        };
        let case = DeserializeCase {
            implementation,
            interface,
            method: sam.name.clone(),
            method_descriptor: sam.descriptor(),
            captured: captured.iter().map(Type::erased).collect(),
            factory,
            site,
            order: self.outermost_lambda.unwrap_or(site),
        };
        // Code compiled more than once, such as `finally` blocks, has a case once per expression.
        if !self.pool.deserialize_cases.contains(&case) {
            self.pool.deserialize_cases.push(case);
        }
        Ok(())
    }
}

/// Key order in javac's `HashMap<String, …>`, by bucket after hash spreading, then insertion order.
fn hash_map_order(keys: &[&str]) -> Vec<usize> {
    let mut capacity = 16;
    while keys.len() * 4 > capacity * 3 {
        capacity *= 2;
    }
    let mut order: Vec<usize> = (0..keys.len()).collect();
    order.sort_by_key(|&i| {
        let h = java_hash(keys[i]) as u32;
        ((h ^ (h >> 16)) as usize) & (capacity - 1)
    });
    order
}

fn jump_if(code: &mut Code, opcode: u8, delta: i32, locals: Vec<Type>) -> usize {
    let jump = code.jump(opcode, delta);
    if code.wide() {
        code.fall_through(locals, 1);
    }
    jump
}

/// `$deserializeLambda$` for the class's serializable lambdas, or `None` if there are none.
pub(super) fn deserialize_method(
    pool: &mut Pool,
    class: &Class,
) -> Result<Option<(Method, Code)>> {
    let mut cases = std::mem::take(&mut pool.deserialize_cases);
    // LambdaToMethod adds the cases in source order of the members, while initializers compile
    // with the constructors and `<clinit>`.
    cases.sort_by_key(|case| case.order);
    if cases.is_empty() {
        return Ok(None);
    }
    let mut names: Vec<&str> = vec![];
    for case in &cases {
        if !names.contains(&case.implementation.2.as_str()) {
            names.push(&case.implementation.2);
        }
    }
    // javac's `makeDeserializeMethod` switches on the implementation method name; `Lower` turns
    // the string switch into a switch on `hashCode()` and one on the case index.
    let lambda = Type::Object(SERIALIZED_LAMBDA.into());
    let string = Type::Object("java/lang/String".into());
    let outer = || vec![Type::Object(SERIALIZED_LAMBDA.into())];
    let locals = || {
        vec![
            Type::Object(SERIALIZED_LAMBDA.into()),
            Type::Object("java/lang/String".into()),
            Type::Int,
        ]
    };
    let mut code = Code::default();
    code.mark_line(
        class
            .source
            .as_ref()
            .and_then(|source| source.line(class.generated_start()?)),
    );
    code.max_locals = 3;
    code.use_wide_jumps(wide::find(class, || {
        format!("$deserializeLambda$(L{SERIALIZED_LAMBDA};)Ljava/lang/Object;")
    }));
    let getter = |pool: &mut Pool, name: &str, result: &str| {
        pool.method(SERIALIZED_LAMBDA, name, &format!("(){result}"))
    };
    let string_equals = pool.method("java/lang/String", "equals", "(Ljava/lang/Object;)Z");
    let object_equals = pool.method("java/lang/Object", "equals", "(Ljava/lang/Object;)Z");
    let order = hash_map_order(&names);
    code.load(0, &lambda)?;
    code.indexed(
        0xb6,
        getter(pool, "getImplMethodName", "Ljava/lang/String;"),
        0,
    );
    code.store(1, &string)?;
    code.integer(-1, pool);
    code.store(2, &Type::Int)?;
    code.load(1, &string)?;
    code.indexed(0xb6, pool.method("java/lang/String", "hashCode", "()I"), 0);
    let mut hashes: Vec<(i32, Vec<usize>)> = vec![];
    for (position, &index) in order.iter().enumerate() {
        let hash = java_hash(names[index]);
        match hashes.iter_mut().find(|(h, _)| *h == hash) {
            Some((_, positions)) => positions.push(position),
            None => hashes.push((hash, vec![position])),
        }
    }
    let mut keys: Vec<(i32, usize)> = hashes
        .iter()
        .enumerate()
        .map(|(group, (hash, _))| (*hash, group))
        .collect();
    let (edges, defaults) = code.integer_switch(&mut keys);
    let mut matched = vec![];
    for (group, (_, positions)) in hashes.iter().enumerate() {
        let group_edges: Vec<_> = edges
            .iter()
            .filter(|(g, _)| *g == group)
            .map(|(_, e)| *e)
            .collect();
        code.land_switch(&group_edges, locals());
        let mut otherwise = None;
        for &position in positions.iter().rev() {
            if let Some(branch) = otherwise.take() {
                code.land(branch, locals())?;
            }
            code.load(1, &string)?;
            code.ldc(pool.string(names[order[position]]));
            code.indexed(0xb6, string_equals, -1);
            otherwise = Some(jump_if(&mut code, 0x99, -1, locals()));
            code.integer(position as i32, pool);
            code.store(2, &Type::Int)?;
            matched.push(code.jump(0xa7, 0));
        }
        matched.extend(otherwise);
    }
    if let Some(last) = matched.iter().position(|&j| j + 3 == code.position())
        && code.elide_goto(matched[last])
    {
        matched.remove(last);
    }
    let end = code.mark(locals());
    code.patch_switch(&defaults, end);
    for jump in matched {
        code.patch_jump(jump, end)?;
    }
    code.load(2, &Type::Int)?;
    let mut keys: Vec<(i32, usize)> = (0..order.len()).map(|i| (i as i32, i)).collect();
    let (edges, defaults) = code.integer_switch(&mut keys);
    let exception = "java/lang/IllegalArgumentException";
    let exception_type = pool.class(exception);
    let kind = getter(pool, "getImplMethodKind", "I");
    // Allocate the validation strings before unboxing adds method references to the pool.
    let mut validations = vec![];
    for &index in &order {
        let mut group = vec![];
        for case in cases.iter().filter(|c| c.implementation.2 == names[index]) {
            let checks = [
                ("getFunctionalInterfaceClass", &case.interface),
                ("getFunctionalInterfaceMethodName", &case.method),
                (
                    "getFunctionalInterfaceMethodSignature",
                    &case.method_descriptor,
                ),
                ("getImplClass", &case.implementation.1),
                ("getImplMethodSignature", &case.implementation.3),
            ]
            .map(|(name, value)| (getter(pool, name, "Ljava/lang/String;"), pool.string(value)));
            group.push((case, checks));
        }
        validations.push(group);
    }
    let mut to_throw = vec![];
    for (position, group) in validations.into_iter().enumerate() {
        let case_edges: Vec<_> = edges
            .iter()
            .filter(|(g, _)| *g == position)
            .map(|(_, e)| *e)
            .collect();
        code.land_switch(&case_edges, locals());
        let mut next: Vec<usize> = vec![];
        for (case, checks) in group {
            if !next.is_empty() {
                let target = code.mark(locals());
                for branch in next.drain(..) {
                    code.patch_jump(branch, target)?;
                }
            }
            code.load(0, &lambda)?;
            code.indexed(0xb6, kind, 0);
            code.integer(i32::from(case.implementation.0), pool);
            next.push(jump_if(&mut code, 0xa0, -2, locals()));
            for (method, string) in checks {
                code.load(0, &lambda)?;
                code.indexed(0xb6, method, 0);
                code.ldc(string);
                code.indexed(0xb6, object_equals, -1);
                next.push(jump_if(&mut code, 0x99, -1, locals()));
            }
            let captured_arg =
                pool.method(SERIALIZED_LAMBDA, "getCapturedArg", "(I)Ljava/lang/Object;");
            for (i, ty) in case.captured.iter().enumerate() {
                code.load(0, &lambda)?;
                code.integer(i as i32, pool);
                code.indexed(0xb6, captured_arg, -1);
                if let Some((wrapper, unbox)) = types::wrapper(ty) {
                    code.indexed(0xc0, pool.class(wrapper), 0);
                    let method = pool.method(wrapper, unbox, &format!("(){}", ty.descriptor()));
                    code.indexed(0xb6, method, ty.width() - 1);
                } else if let Some(name) = ty.class_name()
                    && name != "java/lang/Object"
                {
                    code.indexed(0xc0, pool.class(&name), 0);
                }
            }
            let width: i32 = case.captured.iter().map(Type::width).sum();
            code.invoke_dynamic(case.factory, 1 - width);
            code.op(0xb0, -1);
        }
        to_throw.append(&mut next);
    }
    let end = code.mark(outer());
    code.patch_switch(&defaults, end);
    for branch in to_throw {
        code.patch_jump(branch, end)?;
    }
    code.indexed(0xbb, exception_type, 1);
    code.op(0x59, 1);
    code.ldc(pool.string("Invalid lambda deserialization"));
    code.indexed(
        0xb7,
        pool.method(exception, "<init>", "(Ljava/lang/String;)V"),
        -2,
    );
    code.op(0xbf, -1);
    let method = Method {
        deprecated: false,
        binary_metadata: None,
        source_span: None,
        name: "$deserializeLambda$".into(),
        flags: PRIVATE | STATIC | 0x1000,
        params: vec![("lambda".into(), lambda)],
        ret: Type::Object("java/lang/Object".into()),
        annotations: Default::default(),
        parameter_annotations: Default::default(),
        final_params: Default::default(),
        body: vec![].into(),
        override_site: None,
        exceptions: Default::default(),
        binary_signature: None,
    };
    Ok(Some((method, code)))
}
