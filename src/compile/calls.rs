use super::*;

pub(super) struct Candidate<'a> {
    method: &'a Method,
    owner: &'a Class,
    params: Vec<Type>,
    pub(super) result: Type,
}

impl<'a> std::ops::Deref for Candidate<'a> {
    type Target = Method;
    fn deref(&self) -> &Method {
        self.method
    }
}

impl<'a> Context<'a, '_> {
    pub(super) fn candidates(
        &self,
        owner: &'a Class,
        receiver: Option<&Type>,
        name: &str,
        arity: usize,
    ) -> Result<Vec<Candidate<'a>>> {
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
                    let (params, result) =
                        generics::method_types(self.classes, declaring, receiver, method)?
                            .unwrap_or_else(|| {
                                (
                                    method.params.iter().map(|(_, t)| t.clone()).collect(),
                                    method.ret.clone(),
                                )
                            });
                    methods.push(Candidate {
                        owner: declaring,
                        method,
                        params,
                        result,
                    });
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
    pub(super) fn select<'m>(
        &mut self,
        owner: &'a Class,
        methods: &'m [Candidate<'a>],
        args: &[Expr],
    ) -> Result<&'m Candidate<'a>> {
        let actual = args
            .iter()
            .map(|arg| self.expr(arg))
            .collect::<Result<Vec<_>>>()?;
        for expand in [false, true] {
            let mut applicable = vec![];
            for method in methods {
                let mut params = method.params.clone();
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
            self.access(selected.owner, selected.flags, &selected.name)?;
            self.convert_arguments(selected, &actual, expand)?;
            return Ok(selected);
        }
        if methods.len() == 1 {
            for (expected, got) in methods[0].params.iter().zip(&actual) {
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
    fn convert_arguments(
        &mut self,
        method: &Candidate<'_>,
        actual: &[Type],
        expand: bool,
    ) -> Result<()> {
        if !expand
            && !actual
                .iter()
                .zip(&method.params)
                .any(|(a, p)| a == &Type::Int && p == &Type::Long)
        {
            return Ok(());
        }
        let mut next = self.scratch_slot();
        let slots: Vec<_> = actual
            .iter()
            .map(|ty| {
                let slot = next;
                next += ty.width() as usize;
                slot
            })
            .collect();
        for (&slot, ty) in slots.iter().zip(actual).rev() {
            self.code.store(slot, ty)?;
        }
        let fixed = method.params.len() - usize::from(expand);
        for i in 0..fixed {
            self.code.load(slots[i], &actual[i])?;
            self.widen(&actual[i], &method.params[i]);
        }
        if !expand {
            return Ok(());
        }
        let Type::Array(array) = &method.params[fixed] else {
            return Err("invalid varargs descriptor".into());
        };
        let element =
            crate::classpath::value_type(&mut &array[1..]).ok_or("unsupported varargs element")?;
        self.code.integer((actual.len() - fixed) as i32, self.pool);
        self.code.new_array(array, self.pool)?;
        for i in fixed..actual.len() {
            self.code.op(0x59, 1);
            self.code.integer((i - fixed) as i32, self.pool);
            self.code.load(slots[i], &actual[i])?;
            self.widen(&actual[i], &element);
            self.code.op(
                match element {
                    Type::Int => 0x4f,
                    Type::Long => 0x50,
                    Type::Boolean => 0x54,
                    _ => 0x53,
                },
                -2 - element.width(),
            );
        }
        Ok(())
    }
}
