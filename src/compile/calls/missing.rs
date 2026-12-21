use super::*;
use crate::classpath::completion::{unknown_class, unknown_class_error};

/// A method that javac tries for a call.
struct Declared<'m> {
    params: &'m [Type],
    varargs: bool,
    missing_bound: Option<String>,
    accessible: bool,
}

impl<'a> Context<'a, '_> {
    /// The class that javac's `Resolve` fails to complete while it checks the arguments of a call
    /// against `methods` and the inaccessible methods of `owner` with the same name.
    pub(super) fn missing_class_in_call(
        &self,
        owner: &'a Class,
        methods: &[Candidate<'a>],
        args: &[Expr],
    ) -> Result<()> {
        let classes = self.classes;
        let Some(first) = methods.first() else { return Ok(()) };
        let hidden = owner.methods.iter().filter(|m| {
            owner.binary_on_class_path
                && m.name == first.method.name
                && m.flags & 0x1000 == 0
                && !methods.iter().any(|c| std::ptr::eq(c.method, *m))
        });
        let mut involved = false;
        for method in methods.iter().filter(|c| c.owner.binary_on_class_path).map(|c| c.method).chain(hidden.clone()) {
            involved |= classes.missing_in_signature(method)?;
        }
        if !involved && !classes.missing_supertype.get() && !self.partial_arguments(args)? {
            return Ok(());
        }
        let hidden: Vec<_> = hidden
            .map(|m| {
                let generic = m.binary_signature.as_deref().and_then(crate::signature::warning_parameters);
                let params = match generic {
                    Some((_, params)) if params.len() == m.params.len() => params,
                    _ => m.params.iter().map(|(_, ty)| ty.clone()).collect(),
                };
                (m, params)
            })
            .collect();
        let formals: Vec<_> = methods
            .iter()
            .map(|c| {
                let signature = c.binary_signature.as_deref().filter(|_| c.generic() && !c.fixed_parameters);
                let params = signature.and_then(crate::signature::warning_parameters).map(|(_, params)| params);
                params.filter(|params| params.len() == c.params.len())
            })
            .collect();
        let mut declared = vec![];
        for (candidate, formals) in methods.iter().zip(&formals) {
            declared.push(Declared {
                params: formals.as_deref().unwrap_or(&candidate.params),
                varargs: candidate.flags & VARARGS != 0,
                missing_bound: self.missing_bound(candidate.method)?,
                accessible: true,
            });
        }
        for (method, params) in &hidden {
            declared.push(Declared {
                params,
                varargs: method.flags & VARARGS != 0,
                missing_bound: self.missing_bound(method)?,
                accessible: false,
            });
        }
        let mut types = vec![];
        for arg in args {
            types.push(self.argument_types(arg));
        }
        for (loose, expand) in [(false, false), (true, false), (true, true)] {
            let mut applicable: Vec<Vec<Type>> = vec![];
            'methods: for method in &declared {
                let mut params = method.params.to_vec();
                if expand {
                    if !method.varargs || args.len() + 1 < params.len() {
                        continue;
                    }
                    expand_varargs(&mut params, args.len()).ok_or("invalid varargs descriptor")?;
                } else if params.len() != args.len() {
                    continue;
                }
                for ((arg, param), types) in args.iter().zip(&params).zip(&types) {
                    if !self.argument_fits(arg, types, param, loose)? {
                        continue 'methods;
                    }
                }
                self.joined_arguments(&params, &types)?;
                if expand
                    && let Some(Type::Array(element, _)) = method.params.last()
                    && let Some(name) = classes.missing_class_of(element)?
                {
                    return Err(unknown_class_error(&name));
                }
                if let Some(name) = &method.missing_bound {
                    return Err(unknown_class_error(name));
                }
                if method.accessible {
                    applicable.push(params);
                }
            }
            for (i, first) in applicable.iter().enumerate() {
                for second in &applicable[i + 1..] {
                    for (a, b) in [(first, second), (second, first)] {
                        for (from, to) in a.iter().zip(b) {
                            if from != to && !self.type_fits(from, to, true)? {
                                break;
                            }
                        }
                    }
                }
            }
            if !applicable.is_empty() {
                break;
            }
        }
        Ok(())
    }

    fn missing_bound(&self, method: &Method) -> Result<Option<String>> {
        let Some((variables, _)) = method.binary_signature.as_deref().and_then(crate::signature::formals) else {
            return Ok(None);
        };
        for mut bound in variables.into_iter().flat_map(|(_, bounds)| bounds) {
            if let Some(ty) = crate::signature::read_placeholders(&mut bound)
                && let Some(name) = self.classes.missing_class_of(&ty)?
            {
                return Ok(Some(name));
            }
        }
        Ok(None)
    }

    /// The types of the values of an argument. `None` stands for javac's error type.
    fn argument_types(&self, arg: &Expr) -> Vec<Option<Type>> {
        match arg {
            Expr::Conditional(_, yes, no, _) => {
                let mut types = self.argument_types(yes);
                types.extend(self.argument_types(no));
                types
            }
            Expr::Lambda(_) | Expr::MethodReference(..) | Expr::ArrayConstructor(..) => vec![None],
            Expr::Null => vec![Some(Type::Null)],
            _ => {
                let mut pool = Pool::default();
                let mut probe = self.type_probe(&mut pool);
                let ty = probe.invocation_expr(arg, CallContext::Evidence).ok();
                vec![ty.filter(|ty| !erroneous_value(arg, ty) && *ty != Type::Void)]
            }
        }
    }

    fn argument_fits(&self, arg: &Expr, types: &[Option<Type>], param: &Type, loose: bool) -> Result<bool> {
        let mentioned = self.classes.missing_in_type(param)?;
        if let Some(name) = mentioned
            && (matches!(arg, Expr::New(_, args, ..) if args.diamond.is_some())
                || !matches!(arg, Expr::Switch(_)) && infer::poly_argument(self, arg))
        {
            return Err(unknown_class_error(&name));
        }
        if let Expr::Lambda(lambda) = arg
            && lambda.params.len() == lambda.explicit_types.len()
            && let LambdaBody::Value(value) = &lambda.body
            && !matches!(value.expr, Expr::Null)
            && let Ok(descriptor) = self.functional_descriptor(param, None)
            && descriptor.owner.binary_on_class_path
            && let Some(name) = self.classes.missing_class_of(&descriptor.method.ret)?
        {
            return Err(unknown_class_error(&name));
        }
        for ty in types.iter().flatten() {
            if !self.type_fits(ty, param, loose)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn type_fits(&self, from: &Type, to: &Type, loose: bool) -> Result<bool> {
        if let Some(name) = to.declared_name()
            && self.classes.unavailable(name)?
            && (!from.reference() || matches!(from, Type::Array(..))
                || *from == Type::Null && matches!(to, Type::Parameterized(..)))
        {
            return Err(unknown_class_error(name));
        }
        if to.contains_variable(&|_| true) {
            let Some(name) = from.declared_name() else { return Ok(true) };
            return match to {
                Type::Variable(..) => Ok(true),
                Type::Array(..) => self.classes.is_subtype(name, "java/lang/Integer").map(|_| false),
                _ => to.declared_name().map_or(Ok(true), |to| self.classes.is_subtype(name, to)),
            };
        }
        if *from == Type::Null {
            return Ok(to.reference());
        }
        let fits = self.convertible(from, to, loose)?;
        if !fits && let Some(name) = from.declared_name() {
            // Any class that `name` does not extend.
            self.classes.is_subtype(name, "java/lang/Integer")?;
        }
        Ok(fits)
    }

    /// Inference joins the types of the arguments for one type variable, which needs all of their
    /// supertypes.
    fn joined_arguments(&self, params: &[Type], types: &[Vec<Option<Type>>]) -> Result<()> {
        for (i, param) in params.iter().enumerate().filter(|(_, ty)| matches!(ty, Type::Variable(..))) {
            let same = params.iter().zip(types).filter(|(other, _)| *other == param);
            let joined = same.flat_map(|(_, types)| types.iter().flatten());
            let joined: Vec<_> = joined.filter(|ty| **ty != Type::Null).collect();
            if params[..i].contains(param) || joined.iter().all(|ty| *ty == joined[0]) {
                continue;
            }
            for name in joined.iter().filter_map(|ty| ty.declared_name()) {
                if let Some(missing) = self.classes.missing_supertype_of(name)? {
                    return Err(unknown_class_error(&missing));
                }
            }
        }
        Ok(())
    }

    /// Whether a class with a missing supertype is written as an argument.
    fn partial_arguments(&self, args: &[Expr]) -> Result<bool> {
        for arg in args {
            let ty = match arg {
                Expr::New(ty, ..) => Some(ty.clone()),
                Expr::Name(name, _) => self.slot(name).map(|(_, ty)| ty),
                _ => None,
            };
            if let Some(name) = ty.as_ref().and_then(Type::declared_name)
                && self.classes.missing_supertype_of(name)?.is_some()
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Reports a missing supertype of `ty` at `site` where javac looks for its unboxed type.
    pub(in crate::compile) fn check_unboxing(&mut self, ty: &Type, site: usize) -> Result<()> {
        if let Some(name) = ty.declared_name()
            && let Err(error) = self.classes.is_subtype(name, "java/lang/Integer")
        {
            let missing = unknown_class(&error).map(|(name, _)| name.to_owned());
            self.case_error(site, BodyError::BadClass(missing.ok_or(error)?))?;
        }
        Ok(())
    }
}
