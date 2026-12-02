use super::*;

impl<'a> Context<'a, '_> {
    pub(super) fn candidates(
        &self,
        owner: &'a Class,
        name: &str,
        arity: usize,
    ) -> Result<Vec<&'a Method>> {
        let mut owners = vec![owner];
        if name != "<init>" {
            let supers = self.classes.superclasses(&owner.name)?;
            let interfaces = hierarchy::interfaces(owner, &supers, self.classes)?;
            owners.extend(supers);
            owners.extend(interfaces);
        }
        let mut methods = vec![];
        let mut seen = HashSet::new();
        for declaring in owners {
            for method in declaring.methods.iter().filter(|m| m.name == name) {
                if method.flags & 0x0040 != 0
                    || (method.params.len() != arity
                        && !(method.flags & VARARGS != 0 && method.params.len() <= arity + 1))
                {
                    continue;
                }
                if declaring.name != owner.name
                    && (method.flags & PRIVATE != 0
                        || (declaring.flags & INTERFACE != 0 && method.flags & STATIC != 0)
                        || (method.flags & (PUBLIC | PROTECTED) == 0
                            && declaring.name.rsplit_once('/').map(|p| p.0)
                                != owner.name.rsplit_once('/').map(|p| p.0)))
                {
                    continue;
                }
                let signature: Vec<_> = method.params.iter().map(|(_, t)| t.descriptor()).collect();
                if seen.insert(signature) {
                    methods.push(method);
                }
            }
        }
        if methods.is_empty() {
            return Err(format!(
                "no method '{}.{name}' with {arity} supported parameters",
                owner.name
            ));
        }
        Ok(methods)
    }
    pub(super) fn select(
        &mut self,
        owner: &'a Class,
        methods: &[&'a Method],
        args: &[Expr],
    ) -> Result<&'a Method> {
        let actual = args
            .iter()
            .map(|arg| self.expr(arg))
            .collect::<Result<Vec<_>>>()?;
        for expand in [false, true] {
            let mut applicable = vec![];
            for &method in methods {
                let mut params: Vec<_> = method.params.iter().map(|(_, ty)| ty.clone()).collect();
                if expand {
                    if method.flags & VARARGS == 0 {
                        continue;
                    }
                    let Some(Type::Array(array)) = params.pop() else {
                        return Err("invalid varargs descriptor".into());
                    };
                    let Some(element) = crate::classpath::value_type(&mut &array[1..]) else {
                        continue;
                    };
                    if actual.len() < params.len() {
                        continue;
                    }
                    // Keep one element type for specificity when the varargs tail is empty.
                    params.resize(actual.len().max(params.len() + 1), element);
                } else if params.len() != actual.len() {
                    continue;
                }
                if self.compatible(&actual, &params)? {
                    applicable.push((method, params));
                }
            }
            if applicable.is_empty() {
                continue;
            }
            let mut best = None;
            for (method, types) in &applicable {
                let mut specific = true;
                for (_, other) in &applicable {
                    if !self.compatible(types, other)? {
                        specific = false;
                        break;
                    }
                }
                if specific && best.replace(*method).is_some() {
                    return Err(format!(
                        "ambiguous overload of '{}.{}'",
                        owner.name, method.name
                    ));
                }
            }
            let selected = best.ok_or_else(|| {
                format!("ambiguous overload of '{}.{}'", owner.name, methods[0].name)
            })?;
            for exception in &selected.exceptions {
                self.check_exception(exception)?;
            }
            self.access(owner, selected.flags, &selected.name)?;
            if expand {
                self.pack_varargs(selected, &actual)?;
            }
            return Ok(selected);
        }
        if methods.len() == 1 {
            for ((_, expected), got) in methods[0].params.iter().zip(&actual) {
                expect(self.classes, got, expected)?;
            }
        }
        Err(format!(
            "no applicable overload of '{}.{}' for {actual:?}",
            owner.name, methods[0].name
        ))
    }
    fn compatible(&self, actual: &[Type], params: &[Type]) -> Result<bool> {
        for (ty, param) in actual.iter().zip(params) {
            if !assignable(self.classes, ty, param)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
    fn pack_varargs(&mut self, method: &Method, actual: &[Type]) -> Result<()> {
        let Some((_, Type::Array(array))) = method.params.last() else {
            return Err("invalid varargs descriptor".into());
        };
        let tail = &actual[method.params.len() - 1..];
        let slot = self.locals.len();
        for (i, ty) in tail.iter().enumerate().rev() {
            self.code
                .local(if ty.reference() { 0x3a } else { 0x36 }, slot + i, -1)?;
        }
        self.code.integer(tail.len() as i32, self.pool);
        self.code.new_array(array, self.pool)?;
        for (i, ty) in tail.iter().enumerate() {
            self.code.op(0x59, 1);
            self.code.integer(i as i32, self.pool);
            self.code
                .local(if ty.reference() { 0x19 } else { 0x15 }, slot + i, 1)?;
            self.code.op(
                match &array[1..] {
                    "I" => 0x4f,
                    "Z" => 0x54,
                    _ => 0x53,
                },
                -3,
            );
        }
        Ok(())
    }
}
