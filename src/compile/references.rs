use super::*;

fn descriptor(params: &[Type], result: &Type) -> String {
    format!(
        "({}){}",
        params.iter().map(Type::descriptor).collect::<String>(),
        result.descriptor()
    )
}

impl<'a> Context<'a, '_> {
    fn functional_method(&self, interface: &'a Class) -> Result<(&'a Class, &'a Method)> {
        if interface.flags & INTERFACE == 0 {
            return Err(format!("{} is not a functional interface", interface.name));
        }
        let parents = hierarchy::interfaces(interface, &[], self.classes)?;
        let mut seen = HashSet::new();
        let mut found = None;
        for owner in std::iter::once(interface).chain(parents) {
            for method in &owner.methods {
                if method.flags & (STATIC | PRIVATE | 0x0040) != 0 {
                    continue;
                }
                let key = (method.name.as_str(), method.descriptor());
                if matches!(
                    (key.0, key.1.as_str()),
                    ("equals", "(Ljava/lang/Object;)Z")
                        | ("toString", "()Ljava/lang/String;")
                        | ("hashCode", "()I")
                ) || !seen.insert(key)
                    || method.flags & ABSTRACT == 0
                {
                    continue;
                }
                if found.replace((owner, method)).is_some() {
                    return Err(format!("{} has multiple abstract methods", interface.name));
                }
            }
        }
        found.ok_or_else(|| format!("{} has no abstract method", interface.name))
    }

    pub(super) fn bound_reference(&mut self, base: &Expr, name: &str, target: &Type) -> Result<()> {
        let interface = self.object(target.clone())?;
        let (declaring, sam) = self.functional_method(interface)?;
        let (params, result) = generics::method_types(self.classes, declaring, Some(target), sam)?
            .unwrap_or_else(|| {
                (
                    sam.params.iter().map(|(_, t)| t.clone()).collect(),
                    sam.ret.clone(),
                )
            });
        let capture = self.expr(base)?;
        let receiver = self.object(capture.clone())?;
        let methods = self.candidates(receiver, Some(&capture), name, params.len())?;
        let mut found = None;
        for method in &methods {
            if method.flags & STATIC != 0 || method.params.len() != params.len() {
                continue;
            }
            let mut valid = true;
            for (arg, param) in params.iter().zip(&method.params) {
                valid &= assignable(self.classes, arg, param)?;
            }
            if valid && found.replace(method).is_some() {
                return Err(format!("overloaded method reference {name} is unsupported"));
            }
        }
        let method = found.ok_or_else(|| format!("no compatible method reference {name}"))?;
        self.access(method.owner, method.flags, name)?;
        if result != Type::Void {
            expect(self.classes, &method.result, &result)?;
        }
        for exception in &method.exceptions {
            let mut allowed = false;
            for bound in sam
                .exceptions
                .iter()
                .map(String::as_str)
                .chain(["java/lang/RuntimeException", "java/lang/Error"])
            {
                allowed |= self.classes.is_subtype(exception, bound)?;
            }
            if !allowed {
                return Err(format!(
                    "unhandled checked exception {exception} in method reference"
                ));
            }
        }
        self.code.op(0x59, 1);
        let check = self.pool.method(
            "java/util/Objects",
            "requireNonNull",
            "(Ljava/lang/Object;)Ljava/lang/Object;",
        );
        self.code.indexed(0xb8, check, 0);
        self.code.op(0x57, -1);
        let implementation = if receiver.flags & INTERFACE != 0 {
            (
                9,
                self.pool
                    .interface_method(&receiver.name, name, &method.descriptor()),
            )
        } else {
            (
                5,
                self.pool.method(&receiver.name, name, &method.descriptor()),
            )
        };
        let index = self.pool.lambda_factory(
            &sam.name,
            &descriptor(&[capture], target),
            &sam.descriptor(),
            implementation,
            &descriptor(&params, &result),
        )?;
        self.code.invoke_dynamic(index, 0);
        Ok(())
    }
}
