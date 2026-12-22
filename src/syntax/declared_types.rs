use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum DimensionMode {
    Type,
    ExprOrType,
    LaterDeclarator,
    Varargs,
}

enum ParameterBound {
    Valid(Type),
    Missing,
    Partial(Type),
    Invalid,
}

pub(super) struct TypeChecks {
    declarations: usize,
    pub(super) validations: usize,
    pub(super) enter: usize,
    /// First issue of the type, with its leading annotations.
    pub(super) leading: usize,
}

impl Parser<'_> {
    pub(super) fn type_checks(&self) -> TypeChecks {
        TypeChecks {
            declarations: self.declaration_errors.len(),
            validations: self.raw_validations.len(),
            enter: self.checks.enter_issues.len(),
            leading: self.checks.enter_issues.len(),
        }
    }

    pub(super) fn locate_type_arguments(
        &mut self,
        site: Option<TypeUseSite>,
        parse: impl FnOnce(&mut Self) -> Result<Type>,
    ) -> Result<Type> {
        let (ty, applications) = self.with_type_applications(self.locate_bounds, parse)?;
        if !applications.is_empty() {
            let site = site.unwrap_or_else(|| TypeUseSite::At(self.words[self.pos].0));
            self.checks
                .type_applications
                .insert(site, applications.into());
        }
        Ok(ty)
    }

    pub(super) fn with_type_applications<R>(
        &mut self,
        enabled: bool,
        parse: impl FnOnce(&mut Self) -> Result<R>,
    ) -> Result<(R, Vec<TypeApplication>)> {
        if !enabled {
            return Ok((parse(self)?, vec![]));
        }
        let outer = self.type_applications.replace(Vec::new());
        let parsed = parse(self);
        let applications = std::mem::replace(&mut self.type_applications, outer).unwrap();
        Ok((parsed?, applications))
    }

    pub(super) fn copy_type_arguments(&mut self, from: usize, to: usize) {
        if let Some(sites) = self
            .checks
            .type_applications
            .get(&TypeUseSite::At(from))
            .cloned()
        {
            self.checks
                .type_applications
                .insert(TypeUseSite::At(to), sites);
        }
    }

    /// Moves the type arguments of a method reference's qualifier to its final position.
    pub(super) fn move_qualifier(&mut self, from: usize, to: usize) {
        let sites = &mut self.checks.type_applications;
        if let Some(written) = sites.remove(&TypeUseSite::Qualifier(from)) {
            sites.insert(TypeUseSite::Qualifier(to), written);
        }
    }

    fn record_application(&mut self, ty: &Type, open: Option<usize>, mut arguments: Vec<usize>) {
        if !arguments.is_empty()
            && let Some(open) = open
            && let Some(sites) = &mut self.type_applications
        {
            for argument in &mut arguments {
                let issues = self.checks.enter_issues.iter().rev();
                if issues.take_while(|i| i.offset >= open).any(|i| i.is_primitive_argument(*argument)) {
                    *argument = TypeApplication::ERRONEOUS;
                }
            }
            sites.push(TypeApplication {
                ty: ty.clone(),
                open,
                arguments,
            });
        }
    }

    /// The bound of a type parameter of an enclosing class that a static member type cannot name.
    /// A member type of that class does.
    pub(super) fn static_owner_bound(&self, name: &str) -> Option<VariableBound> {
        self.generic_owners.iter().rev().flat_map(Type::direct_arguments).find_map(|t| match t {
            Type::Variable(n, bound) if **n == *name => Some(bound.clone()),
            _ => None,
        })
    }

    pub(super) fn type_parameters(
        &mut self,
        owner: &str,
        method: bool,
        annotations: &mut Vec<Annotation>,
    ) -> Result<String> {
        if !self.take("<") {
            return Ok(String::new());
        }
        let mut depth = 0usize;
        let mut parens = 0usize;
        let mut in_bound = false;
        let mut previous = "";
        for &(_, word) in &self.words[self.pos..] {
            match word {
                "(" => parens += 1,
                ")" => {
                    parens = parens
                        .checked_sub(1)
                        .ok_or("unexpected ')' in type parameters")?
                }
                _ if parens > 0 => {}
                "<" => depth += 1,
                ">" if depth > 0 => depth -= 1,
                "extends" | "," | ">" if depth == 0 => {
                    if !in_bound
                        && (type_identifier(previous, self.release)
                            || restricted_type(previous, self.release).is_some())
                    {
                        self.type_variables.insert(
                            previous.into(),
                            TypeVariable {
                                bound: Type::Object("java/lang/Object".into()).into(),
                                owner_depth: self.imports.lexical_owners.len(),
                                local_count: self.imports.local_types.len(),
                                class_parameter: !method,
                                bounds_known: false,
                            },
                        );
                    }
                    if word == ">" {
                        break;
                    }
                    in_bound = word == "extends";
                }
                _ => {}
            }
            previous = word;
        }
        let header_start = self.checks.header_types.len();
        let intersection_start = self.checks.intersections.len();
        let mut signature = String::from("<");
        let formals_offset = self.words[self.pos - 1].0;
        let mut names = HashMap::default();
        let mut declarations = Vec::new();
        let mut variable_bounds = Vec::new();
        let mut problems = Vec::new();
        let mut any_missing = false;
        loop {
            let index = u16::try_from(declarations.len()).map_err(|_| "too many type parameters")?;
            let missing_start = self.checks.enter_issues.len();
            annotations.extend(self.type_annotations(TypeTarget::Parameter { method, index })?);
            for issue in &mut self.checks.enter_issues[missing_start..] {
                if issue.phase != missing::Phase::Body {
                    issue.phase = missing::Phase::Annotation;
                }
            }
            let offset = self.words[self.pos].0;
            let (name, missing) = match self.declared_type_name() {
                Ok(name) => (name, false),
                // javac's `ident()` reports the name and continues.
                Err(_) if !identifier(self.peek()) && self.recover_syntax_error() => {
                    (error_name(self.pos), true)
                }
                Err(err) => return Err(err),
            };
            any_missing |= missing;
            let duplicate = missing
                || match names.entry(name.clone()) {
                    std::collections::hash_map::Entry::Vacant(entry) => {
                        entry.insert(declarations.len());
                        false
                    }
                    std::collections::hash_map::Entry::Occupied(_) => {
                        self.duplicate_type_parameter(offset, &name, owner, method);
                        true
                    }
                };
            declarations.push((name.clone(), offset));
            let mut bound_annotations = vec![];
            let mut first_invalid = false;
            let mut error_bound = None;
            let bound = if self.take("extends") {
                let (bound, _, _) = self.type_parameter_bound(
                    TypeTarget::Bound {
                        method,
                        index,
                        bound: 0,
                    },
                    &mut bound_annotations,
                    true,
                )?;
                match bound {
                    ParameterBound::Valid(ty) => ty,
                    bound => {
                        error_bound = Some(bound);
                        first_invalid = true;
                        Type::Object("java/lang/Object".into())
                    }
                }
            } else {
                Type::Object("java/lang/Object".into())
            };
            let mut interface = match &bound {
                Type::Object(raw) | Type::Parameterized(raw, _) => {
                    (self.lookup.flags)(raw)?.is_some_and(|f| f & INTERFACE != 0)
                }
                Type::Member(..) => (self.lookup.flags)(&bound.class_name().unwrap())?
                    .is_some_and(|f| f & INTERFACE != 0),
                Type::Variable(parent, _) => {
                    variable_bounds.push((usize::from(index), parent.clone()));
                    false
                }
                _ => return Err("invalid type variable bound".into()),
            };
            let mut bounds = vec![bound];
            let mut position = u16::from(interface);
            for a in &mut bound_annotations {
                a.type_use.as_mut().unwrap().target = TypeTarget::Bound {
                    method,
                    index,
                    bound: position,
                };
            }
            annotations.append(&mut bound_annotations);
            while self.take("&") {
                let first_secondary = position == u16::from(interface);
                position = position.checked_add(1).ok_or("too many bounds")?;
                let first_variable = matches!(bounds[0], Type::Variable(..));
                let (next, offset, class_offset) = self.type_parameter_bound(
                    TypeTarget::Bound {
                        method,
                        index,
                        bound: position,
                    },
                    &mut bound_annotations,
                    !first_invalid && !first_variable,
                )?;
                if first_invalid {
                    bound_annotations.clear();
                    continue;
                }
                let next = match next {
                    ParameterBound::Valid(ty) => ty,
                    bound => {
                        if first_variable {
                            if first_secondary && !matches!(bound, ParameterBound::Missing) {
                                problems.push((
                                    usize::from(index),
                                    offset,
                                    DeclarationError::BoundAfterVariable,
                                ));
                            }
                        } else if !matches!(bound, ParameterBound::Invalid) {
                            error_bound = Some(bound);
                        }
                        bound_annotations.clear();
                        continue;
                    }
                };
                if let Type::Variable(parent, _) = &next {
                    variable_bounds.push((usize::from(index), parent.clone()));
                }
                let problem = if matches!(bounds[0], Type::Variable(..)) {
                    first_secondary.then_some(DeclarationError::BoundAfterVariable)
                } else if let Type::Variable(parent, _) = &next {
                    Some(DeclarationError::VariableAsInterface(parent.to_string()))
                } else {
                    let raw = next.class_name().ok_or("expected an interface bound")?;
                    let flags = match (self.lookup.flags)(&raw)? {
                        Some(flags) => flags,
                        None => self
                            .generated
                            .iter()
                            .find(|c| c.name == raw)
                            .map(|c| c.flags)
                            .ok_or_else(|| format!("unknown interface bound {raw}"))?,
                    };
                    if flags & INTERFACE == 0 {
                        Some(DeclarationError::InterfaceExpected)
                    } else if bounds
                        .iter()
                        .any(|t| t.class_name().as_deref() == Some(&raw))
                    {
                        Some(DeclarationError::RepeatedInterface)
                    } else {
                        None
                    }
                };
                // javac's checkIntersection keeps just a leading type variable.
                if !matches!(bounds[0], Type::Variable(..)) {
                    bounds.push(next);
                }
                if matches!(
                    problem,
                    Some(
                        DeclarationError::InterfaceExpected
                            | DeclarationError::VariableAsInterface(_)
                    )
                ) && !matches!(bounds[0], Type::Variable(..))
                {
                    // javac's checkIntersection gives the type variable an erroneous bound.
                    error_bound = Some(ParameterBound::Missing);
                }
                if let Some(problem) = problem {
                    // Check.checkBase reports at the class of a parameterized type.
                    let offset = if matches!(problem, DeclarationError::InterfaceExpected) {
                        class_offset
                    } else {
                        offset
                    };
                    problems.push((usize::from(index), offset, problem));
                }
                annotations.append(&mut bound_annotations);
            }
            if let Some(ParameterBound::Partial(ty)) = error_bound {
                interface = (self.lookup.flags)(ty.declared_name().unwrap())?
                    .is_some_and(|flags| flags & INTERFACE != 0);
                bounds = vec![ty];
            } else if matches!(error_bound, Some(ParameterBound::Missing)) {
                self.checks
                    .erroneous_formals
                    .entry(formals_offset)
                    .or_default()
                    .push(usize::from(index));
            }
            signature.push_str(&name);
            if interface {
                signature.push(':');
            }
            for bound in &bounds {
                signature.push(':');
                signature.push_str(&bound.signature());
            }
            let classes = bounds.iter().filter_map(Type::class_name);
            let classes = classes.filter(|name| name != "java/lang/Object");
            self.checks
                .type_bounds
                .extend(classes.map(|name| (offset, name.into_owned())));
            if bounds.len() > 1 && !bounds.iter().any(|b| matches!(b, Type::Variable(..))) {
                let mut parents = bounds.clone();
                if !interface {
                    parents.rotate_left(1);
                }
                self.checks.intersections.push((
                    offset..self.previous_end(),
                    parents,
                    self.package.trim_end_matches('/').into(),
                ));
            }
            if !duplicate {
                for (index, ty) in bounds
                    .iter()
                    .enumerate()
                    .filter(|(_, ty)| ty.has_hidden_owner())
                {
                    self.checks
                        .scoped_bounds
                        .entry(formals_offset)
                        .or_default()
                        .push(ScopedTypeBound {
                            parameter: name.clone(),
                            index,
                            ty: ty.clone(),
                        });
                }
            }
            for bound in &bounds {
                self.warnings.identity_type(bound, offset, offset);
            }
            if !duplicate {
                if !self.type_variables.contains_key(&name) && !matches!(self.peek(), ">" | ",") {
                    return Err(self.expected(&[">"]));
                }
                // The scan above may have stopped at an earlier `>`.
                if !self.type_variables.contains_key(&name) {
                    return Err(self.expected(&[">"]));
                }
                let variable = self
                    .type_variables
                    .get_mut(&name)
                    .ok_or("invalid type parameter declaration")?;
                variable.bound = Type::from_bounds(bounds).into();
                variable.bounds_known = true;
            }
            if self.take(",") {
                continue;
            }
            // javac's `accept(GT)`, which fails on the rest of `>>` or `>>>`.
            if self.peek() == ">" && !self.in_shift_token(self.pos) {
                self.pos += 1;
            } else {
                let here = self.words[self.pos].0;
                self.set_error_end(here);
                let error = if self.peek().is_empty() {
                    DeclarationError::PrematureEof
                } else {
                    DeclarationError::Expected(vec![">".into()])
                };
                self.report_syntax_error_at(self.previous_end(), here, error);
            }
            break;
        }
        if any_missing {
            // After a syntax error the declaration is never compiled.
            return Ok(String::new());
        }
        let cyclic = check_bound_cycles(
            &declarations,
            &names,
            &variable_bounds,
            if method {
                &mut self.declaration_errors
            } else {
                &mut self.header_errors
            },
        );
        if !cyclic.is_empty() {
            // javac gives the variable an erroneous bound, which those bounded by it share.
            let mut reaching = cyclic.clone();
            while variable_bounds.iter().any(|(i, parent)| {
                names.get(&**parent).is_some_and(|j| reaching.contains(j)) && reaching.insert(*i)
            }) {}
            let erroneous = self
                .checks
                .erroneous_formals
                .entry(formals_offset)
                .or_default();
            erroneous.extend(reaching);
        }
        let invalid = !cyclic.is_empty()
            || problems
                .iter()
                .any(|(_, _, p)| !matches!(p, DeclarationError::BoundAfterVariable));
        for (index, offset, problem) in problems {
            if !cyclic.contains(&index) {
                self.checks
                    .invalid_bounds
                    .push((offset, InvalidTypeBound::Declaration(problem)));
            }
        }
        if invalid {
            self.checks.scoped_bounds.remove(&formals_offset);
            self.checks.header_types.truncate(header_start);
            signature.truncate(1);
            let erroneous = self
                .checks
                .erroneous_formals
                .get(&formals_offset)
                .cloned()
                .unwrap_or_default();
            let owner = (!method).then(|| Rc::<str>::from(owner));
            for (index, (name, _)) in declarations.into_iter().enumerate() {
                signature.push_str(&name);
                let parent = variable_bounds.iter().find(|(i, parent)| {
                    *i == index
                        && !cyclic.contains(i)
                        && erroneous.contains(&index)
                        && names.contains_key(&**parent)
                });
                match parent {
                    Some((_, parent)) => signature.push_str(&format!(":T{parent};")),
                    None => signature.push_str(":Ljava/lang/Object;"),
                }
                let object = Type::Object("java/lang/Object".into());
                self.type_variables.get_mut(&name).unwrap().bound = if erroneous
                    .contains(&names[&name])
                {
                    VariableBound::recursive(object, VariableDeclaration::incomplete(owner.clone()))
                } else {
                    object.into()
                };
            }
            signature.push('>');
            return Ok(signature);
        }
        signature.push('>');
        let enclosing = |name: &str, hidden: Option<&str>| {
            if hidden.is_some() {
                return None;
            }
            let outer = || self.header_boundary.and_then(|_| self.static_owner_bound(name));
            let bound = self.type_variables.get(name).map(|v| v.bound.clone()).or_else(outer)?;
            Some(Type::Variable(name.into(), bound))
        };
        let owner = (!method).then(|| Rc::<str>::from(owner));
        let erroneous = self.checks.erroneous_formals.get(&formals_offset);
        let scoped = self
            .checks
            .scoped_bounds
            .get(&formals_offset)
            .map_or(&[][..], Vec::as_slice);
        let parameters =
            crate::signature::qualified_parameters(&signature, scoped, &enclosing, &|name| {
                if erroneous.is_some_and(|bad| bad.contains(&names[name])) {
                    return Some(VariableDeclaration::incomplete(owner.clone()));
                }
                Some(VariableDeclaration::lexical(owner.as_ref()?.clone(), false))
            })
            .ok_or("invalid or cyclic type variable bound")?;
        for (name, parameter) in parameters {
            let Type::Variable(_, bound) = parameter else {
                unreachable!()
            };
            self.type_variables.get_mut(name).unwrap().bound = bound;
        }
        let mut resolve = |name: &str, bound: &VariableBound| {
            if bound.hidden_owner().is_some() {
                return None;
            }
            Some(Type::Variable(
                name.into(),
                self.type_variables.get(name)?.bound.clone(),
            ))
        };
        // Recursive references in a compound bound initially see a placeholder.
        // Member return types must see every bound when checked for conflicts.
        for (_, parents, _) in &mut self.checks.intersections[intersection_start..] {
            for parent in parents {
                *parent = map_variable_bounds(parent, &mut resolve);
            }
        }
        for header in &mut self.checks.header_types[header_start..] {
            header.ty = map_variable_bounds(&header.ty, &mut resolve);
            for application in &mut header.applications {
                application.ty = map_variable_bounds(&application.ty, &mut resolve);
            }
        }
        Ok(signature)
    }

    pub(super) fn type_annotations(&mut self, target: TypeTarget) -> Result<Vec<Annotation>> {
        let mut items = vec![];
        self.read_annotations(&mut items, Some(target))?;
        Ok(items)
    }

    /// Checks the receiver parameter like javac's `MemberEnter.checkReceiver`.
    /// The `this` of a receiver name `this` or `A.B.this` starting at `at`.
    pub(super) fn receiver_this(&self, at: usize) -> Option<usize> {
        let mut i = at;
        while identifier(self.words.get(i)?.1) && self.words.get(i + 1)?.1 == "." {
            i += 2;
        }
        (self.words.get(i)?.1 == "this").then_some(i)
    }

    pub(super) fn check_receiver(
        &mut self,
        class: &Class,
        constructor: bool,
        ty: &Type,
        formals: &str,
        type_start: usize,
        resolved: bool,
    ) -> Result<()> {
        let type_site = self.type_position(type_start, self.pos);
        let qualified = self.peek() != "this";
        let current = self.generic_owners.len() - 1;
        let name_start = self.words[self.pos].0;
        let (named, name_site) = if qualified {
            let this_at = self.receiver_this(self.pos).ok_or("expected receiver")?;
            let mut outer = self.qualified(self.peek())?;
            for segment in (self.pos + 2..this_at).step_by(2) {
                outer = format!("{outer}${}", self.words[segment].1);
            }
            let index = self
                .generic_owners
                .iter()
                .rposition(|t| t.class_name().as_deref() == Some(outer.as_str()))
                .ok_or("receiver qualifier is not an enclosing class")?;
            let site = self.words[this_at - 1].0;
            self.pos = this_at;
            (index, site)
        } else {
            (current, name_start)
        };
        self.need("this")?;
        let static_outer = self.inner_depths[current] < current - named;
        if static_outer {
            self.receiver_issue(name_site, missing::Receiver::StaticOuter);
        }
        let expected = if !constructor {
            current
        } else if class.enclosing.is_some() {
            current - 1
        } else {
            self.receiver_issue(name_start, missing::Receiver::TopLevelConstructor);
            return Ok(());
        };
        let expected_type = self.generic_owners[expected].clone();
        let shadowed = crate::signature::formals(formals).is_some_and(|(vars, _)| {
            vars.iter()
                .any(|(name, _)| receiver_uses_parameter(ty, name))
        });
        if resolved && (expected_type != *ty || shadowed) {
            let issue = missing::Receiver::Type {
                constructor,
                expected: expected_type.clone(),
                found: ty.clone(),
            };
            // javac reports this before attribution's malformed-type check at the same position.
            self.declaration_errors.retain(|(offset, error)| {
                *offset != type_site || !matches!(error, DeclarationError::RawEnclosingType)
            });
            self.receiver_issue(type_site, issue);
            // javac validates no type annotations on the rejected receiver type.
            let end = self.words[self.pos].0;
            self.checks
                .scoping_annotations
                .retain(|s| !(type_site..end).contains(&s.offset));
        }
        if !static_outer && named != expected {
            let issue = missing::Receiver::Name {
                constructor,
                expected: expected_type,
                found: self.generic_owners[named].clone(),
            };
            self.receiver_issue(name_site, issue);
        }
        Ok(())
    }

    /// javac's reported position for a type tree is the last top-level `.` or `<`, or the name.
    pub(super) fn type_position(&self, start: usize, end: usize) -> usize {
        self.type_tree_position(start, end, false)
    }

    pub(super) fn type_tree_position(&self, start: usize, end: usize, array_site: bool) -> usize {
        let mut site = None;
        let mut depth = 0usize;
        let mut i = start;
        while i < end {
            let word = self.words[i].1;
            if word == "@" && depth == 0 {
                // Recovery can leave an annotation without its closing parenthesis.
                // after_annotations stops at EOF and leaves an interface declaration untouched.
                i = self.after_annotations(i).max(i + 1);
                continue;
            }
            if depth == 0 && matches!(word, "[" | "...") && array_site {
                return self.words[i].0;
            }
            if depth == 0 && (site.is_none() || matches!(word, "." | "<")) {
                site = Some(i);
            }
            if word == "<" {
                depth += 1;
            } else if word.starts_with('>') {
                depth = depth.saturating_sub(word.len());
            }
            i += 1;
        }
        self.words[site.unwrap_or(start)].0
    }

    pub(super) fn record_identity_type(&mut self, ty: &Type, start: usize) {
        if self.warnings.check_identity && crate::lint::identity::may_require_identity(ty) {
            let site = self.type_tree_position(start, self.pos, true);
            self.warnings.identity_type(ty, site, site);
        }
    }

    pub(super) fn declared_type(
        &mut self,
        out: &mut Vec<Annotation>,
        target: TypeTarget,
    ) -> Result<Type> {
        self.positioned_type(out, target, true)
    }

    pub(super) fn positioned_type(
        &mut self,
        out: &mut Vec<Annotation>,
        target: TypeTarget,
        check_raw: bool,
    ) -> Result<Type> {
        self.positioned_type_at(out, target, check_raw, None)
    }

    fn positioned_type_at(
        &mut self,
        out: &mut Vec<Annotation>,
        target: TypeTarget,
        check_raw: bool,
        mut site: Option<&mut usize>,
    ) -> Result<Type> {
        let issues = self.checks.enter_issues.len();
        let mut annotations = self.type_annotations(target)?;
        let leading = annotations.first().and_then(|a| a.offset);
        let name = self.words[self.pos].0;
        self.leading_issues = Some(issues);
        let ty = self.declared_value_type(
            &mut annotations,
            check_raw,
            site.as_deref_mut(),
            DimensionMode::Type,
        )?;
        if let Some(site) = site
            && !matches!(ty, Type::Array(..))
        {
            if *site == name
                && let Some(pos) = leading
            {
                *site = pos;
            } else if let Some(pos) = annotations
                .iter()
                .filter_map(|a| a.offset)
                .find(|&pos| pos > *site)
                && !matches!(ty, Type::Parameterized(..))
                && !matches!(&ty, Type::Member(_, leaf) if matches!(**leaf,Type::Parameterized(..)))
            {
                *site = pos;
            }
        }

        for a in &mut annotations {
            a.type_use.as_mut().unwrap().target = target;
        }
        out.extend(annotations);
        Ok(ty)
    }

    pub(super) fn declared_value_type(
        &mut self,
        annotations: &mut Vec<Annotation>,
        check_raw: bool,
        position: Option<&mut usize>,
        mode: DimensionMode,
    ) -> Result<Type> {
        let mut site = SupertypeSite::default();
        let leaf =
            self.declared_prefix_at(annotations, position.as_ref().map(|_| &mut site), check_raw)?;
        let dimensions_start = self.words[self.pos].0;
        let mode = if mode == DimensionMode::ExprOrType && matches!(leaf, Type::Parameterized(..)) {
            DimensionMode::Type
        } else {
            mode
        };
        let (dimensions, _) = self.declared_dimensions(annotations, mode)?;
        if let Some(offset) = position {
            *offset = if dimensions == 0 {
                site.application.unwrap_or(site.offset)
            } else {
                dimensions_start
            };
        }
        Ok(self.array_type(leaf, dimensions, self.words[self.pos].0))
    }

    pub(super) fn declared_prefix(&mut self, annotations: &mut Vec<Annotation>) -> Result<Type> {
        self.declared_prefix_at(annotations, None, true)
    }

    pub(super) fn supertype(
        &mut self,
        declaring: &str,
        out: &mut Vec<Annotation>,
        index: u16,
    ) -> Result<Option<(Type, SupertypeSite)>> {
        let issues = self.checks.enter_issues.len();
        let start = self.words[self.pos].0;
        self.header_context = Some((
            declaring.into(),
            if index == u16::MAX {
                HeaderPart::Superclass
            } else {
                HeaderPart::Interfaces
            },
        ));
        let result = self.header_type(out, TypeTarget::Supertype(index));
        self.header_context = None;
        if let Some(reads) = &mut self.checks.header_reads {
            reads
                .bases
                .entry(declaring.to_string())
                .or_default()
                .push((index, start..self.words[self.pos].0));
        }
        let (ty, mut site) = match result {
            Ok(result) => result,
            // javac's `parseType` returns an erroneous tree and the class goes on.
            Err(_) if self.recover_syntax_error() => return Ok(None),
            Err(error) => return Err(error),
        };
        let invalid = self.erroneous_supertype(&ty, site.offset, issues, index != u16::MAX)?;
        let errors = &mut self.checks.enter_issues[issues..];
        let missing_base = errors.iter_mut().any(|i| i.recover_missing_supertype(site.offset));
        if invalid || missing_base {
            // Missing arguments do not prevent checking the body once the
            // supertype is dropped. An arity error inside an argument leaves
            // the erased base and its inherited members available.
            let mut missing = false;
            for issue in &mut *errors {
                missing |= issue.recover_missing_type();
            }
            let nested_arity = |at| {
                let mut invalid = errors.iter().filter(|i| i.invalid_type_tree()).peekable();
                invalid.peek().is_some() && invalid.all(|i| i.offset > at && i.arity_at(i.offset))
            };
            if missing_base || !missing || !site.application.is_some_and(nested_arity)
                || !matches!(ty.declared_name(), Some(name) if name != "java/lang/Object"
                    && (self.lookup.flags)(name)?.is_some())
            {
                return Ok(None);
            }
        }
        if let Type::Variable(name, _) = ty {
            // javac's TypeEnter reports it while completing the class header.
            self.invalid_type_use(site.offset, DeclarationError::ClassRequired(name.to_string()));
            return Ok(None);
        }
        if ty.declared_name().is_none() {
            if !self.checks.enter_issues[issues..]
                .iter()
                .any(|i| i.erroneous_type())
            {
                let found = (self.lookup.print_type)(&ty);
                self.invalid_type_use(site.offset, DeclarationError::InvalidSupertype(found));
            }
            return Ok(None);
        }
        if let Some(wildcard) = ty.direct_wildcard() {
            let found = (self.lookup.print_type)(wildcard);
            self.invalid_type_use(site.offset, DeclarationError::WildcardSupertype(found));
            self.wildcard_supertype = Some(ty);
            return Ok(None);
        }
        if matches!(ty, Type::Parameterized(..) | Type::Member(..)) {
            site.declared_type = Some(Box::new(ty.clone()));
        }
        let offset = site.application.unwrap_or(site.offset);
        self.warnings.identity_type(&ty, offset, offset);
        Ok(Some((ty, site)))
    }

    fn type_parameter_bound(
        &mut self,
        target: TypeTarget,
        annotations: &mut Vec<Annotation>,
        report: bool,
    ) -> Result<(ParameterBound, usize, usize)> {
        let issues = self.checks.enter_issues.len();
        let (ty, site) = self.header_type(annotations, target)?;
        let offset = site.application.unwrap_or(site.offset);
        let mut erroneous = false;
        let mut unresolved = false;
        for issue in &mut self.checks.enter_issues[issues..] {
            if issue.recover_missing_type() {
                unresolved = true;
            } else {
                erroneous |= issue.erroneous_type();
            }
        }
        if unresolved || erroneous {
            let recovered = match ty.declared_name() {
                Some(name) if (self.lookup.flags)(name)?.is_none() => ParameterBound::Missing,
                Some(_) if unresolved && !erroneous => {
                    if ty.erroneous(&|name| Ok((self.lookup.flags)(name)?.is_none()))? {
                        ParameterBound::Partial(ty)
                    } else {
                        ParameterBound::Valid(ty)
                    }
                }
                _ => ParameterBound::Invalid,
            };
            return Ok((recovered, offset, site.offset));
        }
        if ty.declared_name().is_some() || matches!(ty, Type::Variable(..)) {
            return Ok((ParameterBound::Valid(ty), offset, site.offset));
        }
        if report {
            for annotation in annotations.iter_mut() {
                if let Some(offset) = annotation.offset
                    && (self.lookup.flags)(&annotation.name)?.is_none()
                {
                    let first = self.words.partition_point(|&(pos, _)| pos <= offset);
                    let end = self.end_of_name_at(first);
                    annotation.name = self.words[first..end]
                        .iter()
                        .map(|&(_, w)| if w == "." { "/" } else { w })
                        .collect();
                }
            }
            self.checks.invalid_bounds.push((
                offset,
                InvalidTypeBound::Type {
                    ty,
                    annotations: std::mem::take(annotations),
                    scope: self.lexical_class(),
                },
            ));
        }
        Ok((ParameterBound::Invalid, offset, site.offset))
    }

    fn header_type(
        &mut self,
        out: &mut Vec<Annotation>,
        target: TypeTarget,
    ) -> Result<(Type, SupertypeSite)> {
        let ((ty, site), applications) =
            self.with_type_applications(self.locate_bounds, |p| p.located_bound(out, target))?;
        if matches!(ty, Type::Parameterized(..) | Type::Member(..)) {
            let offset = site.application.unwrap_or(site.offset);
            self.checks.header_types.push(HeaderType {
                ty: ty.clone(),
                offset,
                anchor: if matches!(
                    target,
                    TypeTarget::Supertype(_) | TypeTarget::Bound { method: false, .. }
                ) {
                    self.supertype_anchor
                } else {
                    offset
                },
                applications,
            });
        }
        Ok((ty, site))
    }

    pub(super) fn located_bound(
        &mut self,
        out: &mut Vec<Annotation>,
        target: TypeTarget,
    ) -> Result<(Type, SupertypeSite)> {
        let mut annotations = self.type_annotations(target)?;
        let mut site = SupertypeSite::default();
        let mut ty = self.declared_prefix_at(&mut annotations, Some(&mut site), true)?;
        if matches!(target, TypeTarget::Supertype(_) | TypeTarget::Bound { .. })
            && matches!(self.peek(), "[" | "@")
        {
            site.offset =
                self.words[if matches!(target, TypeTarget::Bound { .. }) && !ty.reference() {
                    self.after_annotations(self.pos)
                } else {
                    self.pos
                }]
                .0;
            site.application = None;
            let (dimensions, _) =
                self.declared_dimensions(&mut annotations, DimensionMode::Type)?;
            ty = self.array_type(ty, dimensions, site.offset);
        }
        for annotation in &mut annotations {
            annotation.type_use.as_mut().unwrap().target = target;
        }
        out.extend(annotations);
        Ok((ty, site))
    }

    pub(super) fn declared_prefix_at(
        &mut self,
        annotations: &mut Vec<Annotation>,
        mut site: Option<&mut SupertypeSite>,
        check_raw: bool,
    ) -> Result<Type> {
        let start = self.pos;
        let end = self.end_of_name();
        let leading_issues = self.leading_issues.take();
        let issue_start = leading_issues.unwrap_or(self.checks.enter_issues.len());
        let leading = annotations.len();
        let mut checks = self.type_checks();
        checks.leading = issue_start;
        let mut annotated_names = vec![];
        let base = self.annotated_base_at(
            annotations,
            site.as_deref_mut(),
            &mut annotated_names,
            leading_issues,
        )?;
        if let Some(reads) = &mut self.checks.header_reads
            && let Some(name) = base.strip_prefix('L').and_then(|s| s.strip_suffix(';'))
        {
            reads.record(self.words[self.pos.saturating_sub(1)].0, name);
        }
        let ambiguous = self.checks.enter_issues[checks.enter..]
            .iter()
            .any(|issue| issue.ambiguous_type());
        let args_start = annotations.len();
        let application = (self.peek() == "<" && !primitive_keyword(self.words[start].1))
            .then(|| self.words[self.pos].0);
        let variable_application = application.is_some()
            && self.words[self.pos + 1].1 != ">"
            && self.invalid_variable_application(self.words[start].0, &base);
        let unresolved = self.checks.enter_issues[checks.enter..]
            .iter()
            .any(|i| i.erroneous_type());
        let mut positions = vec![];
        let args = if let Some(offset) = application {
            self.pos += 1;
            if let Some(site) = site.as_deref_mut() {
                site.application = Some(offset);
            }
            self.declared_arguments_at(
                annotations,
                base == "Ljava/lang/Class;",
                true,
                &mut positions,
            )?
        } else {
            vec![]
        };
        let mut value = if variable_application {
            Type::Object("java/lang/Object".into())
        } else {
            finish_type(
                base,
                if ambiguous { vec![] } else { args },
                0,
                &self.type_variables,
            )?
        };
        if (leading != 0 || annotations.len() > args_start)
            && let Type::Object(name) | Type::Parameterized(name, _) = &value
        {
            if leading != 0 {
                let first = self.words[start].1;
                let depth = if self.words.get(start + 1).is_some_and(|t| t.1 == ".") {
                    self.qualified(first)
                        .ok()
                        .map(|n| self.inner_type_depth(&n))
                        .transpose()?
                        .unwrap_or(0)
                } else {
                    self.inner_type_depth(name)?
                };
                prepend(&mut annotations[..leading], [1, 0], depth);
            }
            if annotations.len() > args_start {
                prepend(
                    &mut annotations[args_start..],
                    [1, 0],
                    self.inner_type_depth(name)?,
                );
            }
        }
        let invalid = unresolved || self.check_arity(&mut value, application)?;
        let value = if ambiguous {
            value
        } else {
            self.named_member(start, end, &annotated_names, value, application)?
        };
        self.record_application(&value, application, positions);
        let ty = self.member_type_suffix(value, annotations, site, None, &checks, invalid)?;
        if !invalid || unresolved {
            self.scoping_annotations(start, &ty, annotations, false)?;
        }
        if self.checks.enter_issues[checks.enter..]
            .iter()
            .any(|i| i.invalid_type_tree())
        {
            self.prefix_end = Some((issue_start, self.pos));
            return Ok(ty.erased());
        }
        if check_raw && !ambiguous {
            self.raw_type_use(start, &ty, annotations)?;
            self.annotate_raw_type(start, &ty, annotations, false)?;
        }
        if self.raw_argument_depth == 0 {
            self.order_raw_validations(checks.validations);
        }
        self.prefix_end = Some((issue_start, self.pos));
        Ok(ty)
    }

    pub(super) fn order_raw_validations(&mut self, start: usize) {
        let visits = &self.raw_validations[start..];
        if !visits.is_sorted() {
            let mut slots = visits.to_vec();
            slots.sort_unstable();
            for (&site, anchor) in visits.iter().zip(slots) {
                if site == anchor {
                    self.warnings.raw_order.remove(&site);
                } else {
                    self.warnings.raw_order.insert(site, anchor);
                }
            }
        }
    }

    pub(super) fn annotate_raw_type(
        &mut self,
        start: usize,
        ty: &Type,
        items: &[Annotation],
        modifiers: bool,
    ) -> Result<()> {
        use crate::lint::{RawAnnotation, WarningKind};
        if !self.warnings.rawtypes
            || items.is_empty()
            || modifiers && self.source.compiler_release >= 23
        {
            return Ok(());
        }
        let mut leaf = ty;
        while let Type::Array(t, _) = leaf {
            leaf = t;
        }
        let Type::Object(name) = leaf else {
            return Ok(());
        };
        let depth = if modifiers {
            self.qualified(self.words[start].1)
                .ok()
                .map(|n| self.inner_type_depth(&n))
                .transpose()?
                .unwrap_or(0)
        } else {
            0
        };
        let Some(event) = self.warnings.events.last_mut() else {
            return Ok(());
        };
        let WarningKind::RawType(binary, annotations) = &mut event.kind else {
            return Ok(());
        };
        if binary != name
            || event.offset < self.words[start].0
                && !items.iter().any(|a| a.offset == Some(event.offset))
        {
            return Ok(());
        }
        for item in items {
            let depth = if modifiers {
                if item.type_use.is_some() {
                    continue;
                }
                depth
            } else {
                let Some(path) = item.type_use.as_ref().map(|use_| &use_.path) else {
                    continue;
                };
                if !path.iter().all(|s| *s == [1, 0]) {
                    continue;
                }
                path.len()
            };
            annotations.push(RawAnnotation {
                depth,
                annotation: item.clone(),
                scope: self.imports.lexical_owners.last().cloned(),
            });
        }
        annotations.sort_by_key(|a| a.annotation.offset);
        Ok(())
    }

    pub(super) fn raw_type_use(
        &mut self,
        start: usize,
        ty: &Type,
        annotations: &[Annotation],
    ) -> Result<()> {
        if !self.warnings.rawtypes {
            return Ok(());
        }
        let mut leaf = ty;
        while let Type::Array(t, _) = leaf {
            leaf = t;
        }
        let Type::Object(name) = leaf else {
            return Ok(());
        };
        if !name.contains('$') && (self.lookup.parameters)(name)? == ClassParameters::None {
            return Ok(());
        }
        let mut end = self.pos;
        while end > start && matches!(self.words[end - 1].1, "[" | "]") {
            end -= 1;
        }
        let site = if end >= start + 3 && self.words[end - 2].1 == "." {
            end - 2
        } else {
            start
        };
        let mut first = end.saturating_sub(1);
        for annotation in annotations.iter().rev() {
            if let Some(i) = annotation
                .offset
                .and_then(|pos| self.words.binary_search_by_key(&pos, |t| t.0).ok())
                && annotations::after_annotation(&self.words, i) == Some(first)
            {
                first = i;
            }
        }
        let offset = self.words[if first + 1 < end { first } else { site }].0;
        self.raw_validations.push(offset);
        self.warnings.events.push(crate::lint::Warning {
            offset,
            kind: crate::lint::WarningKind::RawType(name.to_string(), Vec::new()),
        });
        Ok(())
    }

    pub(super) fn inner_type_depth(&self, name: &str) -> Result<usize> {
        if name.contains('$') {
            (self.lookup.inner_depth)(name)
        } else {
            Ok(0)
        }
    }

    pub(super) fn member_type_suffix(
        &mut self,
        mut value: Type,
        annotations: &mut Vec<Annotation>,
        mut site: Option<&mut SupertypeSite>,
        mut creation: Option<&mut CreationSite>,
        checks: &TypeChecks,
        mut erroneous: bool,
    ) -> Result<Type> {
        if creation.is_none()
            && self.peek() == "."
            && let Some(end) = self.type_arguments_end(self.pos + 1)
            && identifier(self.words[end].1)
        {
            // javac's `typeArgumentsOpt(EXPR)` rejects `.<T>` in a type with `illegal()`, then
            // rejects the selected name's leftover type arguments the same way.
            let here = self.words[self.pos + 1].0;
            self.set_error_end(here);
            self.report_syntax_error(here, DeclarationError::IllegalStartOfType);
            self.pos = end + 1;
            if self.peek() == "." && identifier(self.words[self.pos + 1].1) {
                self.pos += 1;
            }
            while self.peek() == "[" && self.words[self.pos + 1].1 == "]" {
                self.pos += 2;
            }
            let here = self.words[self.pos].0;
            self.set_error_end(here);
            self.report_syntax_error(here, DeclarationError::IllegalStartOfType);
            return Ok(value.erased());
        }
        while self.peek() == "."
            && self.words.get(self.pos + 1).is_some_and(|(_, n)| {
                matches!(*n, "@" | "this") || type_identifier(n, self.release)
            })
        {
            if self.words[self.pos + 1].1 == "this" {
                // javac's `ident()` reports `this` and takes it as an erroneous name.
                self.report_syntax_error(
                    self.words[self.pos + 1].0,
                    DeclarationError::ThisAsIdentifier,
                );
                self.pos += 2;
                erroneous = true;
                continue;
            }
            let invalid_qualifier = creation.as_ref().is_some_and(|c| c.diamond);
            if invalid_qualifier {
                self.report_syntax_error(
                    self.words[self.pos].0,
                    DeclarationError::IllegalStartOfType,
                );
            }
            let owner = value.class_name().ok_or("expected enclosing class")?;
            if let Some(site) = site.as_deref_mut() {
                site.offset = self.words[self.pos].0;
                if self.in_supertype() {
                    site.qualifiers.push((owner.to_string(), site.offset));
                }
                site.application = None;
            }
            let dot = self.words[self.pos].0;
            self.pos += 1;
            let before = annotations.len();
            let issues = self.checks.enter_issues.len();
            annotations.extend(self.type_annotations(TypeTarget::Declared)?);
            // javac nests the earlier segments with their type arguments inside this one.
            let annotated = issues..self.checks.enter_issues.len();
            self.hoist_issues(checks.leading, &[annotated]);
            let name = self.type_identifier()?;
            let binary = if erroneous {
                "java/lang/Object".to_string()
            } else if let Type::Variable(var, upper) = &value {
                let declared = &self.type_variables[&**var];
                if !declared.bounds_known
                    || self.in_supertype()
                        && declared.class_parameter
                        && declared.owner_depth == self.imports.lexical_owners.len()
                {
                    self.invalid_type_use(dot, DeclarationError::TypeVariableDereference);
                    erroneous = true;
                    "java/lang/Object".into()
                } else {
                    self.variable_member(upper, &name, dot)?.unwrap_or_else(|| {
                        erroneous = true;
                        "java/lang/Object".into()
                    })
                }
            } else if let Some(binary) = (self.lookup.member)(&owner, &name)? {
                self.member_access(dot, &binary)?;
                binary
            } else {
                if !self.checks.enter_issues[checks.enter..]
                    .iter()
                    .any(|i| i.erroneous_type())
                {
                    self.missing_member_type(dot, &name, &value);
                }
                erroneous = true;
                "java/lang/Object".into()
            };
            if let Some(reads) = &mut self.checks.header_reads {
                reads.record(self.words[self.pos.saturating_sub(1)].0, &binary);
            }
            self.warnings.use_type(&binary, dot);
            let application = (self.peek() == "<").then(|| self.words[self.pos].0);
            if let Some(c) = creation.as_deref_mut() {
                c.name = dot;
                c.arguments = application;
            }
            let argument_issues = self.declaration_errors.len();
            let argument_validations = self.raw_validations.len();
            let mut positions = vec![];
            let mut member = if self.take("<") {
                if let Some(site) = site.as_deref_mut() {
                    site.application = Some(self.words[self.pos - 1].0);
                }
                if let Some(c) = creation.as_deref_mut()
                    && self.take(">")
                {
                    c.diamond = true;
                    Type::Object(binary.into())
                } else {
                    Type::Parameterized(
                        binary.into(),
                        self.declared_arguments_at(annotations, false, true, &mut positions)?,
                    )
                }
            } else {
                Type::Object(binary.into())
            };
            erroneous = erroneous || self.check_arity(&mut member, application)?;
            if erroneous {
                member = member.erased();
            }
            if before < annotations.len() {
                let depth = self.inner_type_depth(&member.class_name().unwrap())?;
                prepend(&mut annotations[before..], [1, 0], depth);
            }
            // javac skips checks on a static member of a parameterized type when the member has
            // annotations and type arguments.
            let annotated = before != annotations.len();
            let selection = (!annotated || application.is_none()).then_some(dot);
            value = if invalid_qualifier || erroneous {
                member
            } else {
                self.member_of(&value, member, selection, application)?
            };
            self.record_application(&value, application, positions);
            if application.is_some() {
                let count = self.declaration_errors.len() - argument_issues;
                // Parser errors keep their order.
                if !self.declaration_errors[checks.declarations..]
                    .iter()
                    .any(|(_, e)| e.syntax())
                {
                    self.declaration_errors[checks.declarations..].rotate_right(count);
                    let validated = DeclarationError::validator;
                    let errors = &self.declaration_errors[checks.declarations..];
                    if let Some(first) = errors
                        .iter()
                        .filter(|(_, e)| validated(e))
                        .map(|&(offset, _)| offset)
                        .min()
                    {
                        for &(offset, ref e) in errors {
                            if validated(e) {
                                self.validator_anchors.insert(offset, first);
                            }
                        }
                    }
                }
                // Check.Validator visits the member arguments before the enclosing type.
                let count = self.raw_validations.len() - argument_validations;
                self.raw_validations[checks.validations..].rotate_right(count);
            }
        }
        Ok(value)
    }

    fn variable_member(&mut self, upper: &Type, name: &str, offset: usize) -> Result<Option<String>> {
        let bounds = upper
            .intersection_bounds()
            .unwrap_or_else(|| std::slice::from_ref(upper));
        let mut found: Option<String> = None;
        for bound in bounds {
            if let Some(owner) = bound.class_name()
                && let Some(binary) = (self.lookup.member)(&owner, name)?
            {
                if let Some(prior) = &found {
                    if prior != &binary {
                        self.checks.imports.push((
                            offset,
                            imports::Check::Ambiguous {
                                simple: name.into(),
                                first: prior.clone(),
                                other: binary,
                            },
                        ));
                        break;
                    }
                } else {
                    found = Some(binary);
                }
            }
        }
        let Some(found) = found else {
            self.missing_member_type(offset, name, upper);
            return Ok(None);
        };
        // Attr.selectSym reports a private member of a type variable's bound as inaccessible.
        if (self.lookup.flags)(&found)?.is_some_and(|flags| flags & PRIVATE != 0) {
            self.private_variable_member(offset, &found);
        }
        Ok(Some(found))
    }

    pub(super) fn named_member(
        &mut self,
        start: usize,
        end: usize,
        annotated_names: &[usize],
        value: Type,
        application: Option<usize>,
    ) -> Result<Type> {
        let Some(binary) = value.class_name() else {
            return Ok(value);
        };
        if !binary.contains('$') {
            return Ok(value);
        }
        if !annotated_names.is_empty() {
            return self.named_member_path(annotated_names, value, application);
        }
        if end == start + 1 {
            return self.named_member_path(&[start], value, application);
        }
        let names = (start..end).step_by(2).collect::<Vec<_>>();
        self.named_member_path(&names, value, application)
    }

    fn named_member_path(
        &mut self,
        names: &[usize],
        value: Type,
        application: Option<usize>,
    ) -> Result<Type> {
        let Some(binary) = value.class_name() else {
            return Ok(value);
        };
        let Some((outer, member)) = binary.rsplit_once('$') else {
            return Ok(value);
        };
        let (&last, prefix) = names.split_last().unwrap();
        if self.words[last].1 != member
            || (self.lookup.flags)(&binary)?.is_none_or(|f| f & STATIC != 0)
        {
            return Ok(value);
        }
        if let Some(&previous) = prefix.last() {
            let name = prefix
                .iter()
                .map(|i| self.words[*i].1)
                .collect::<Vec<_>>()
                .join("/");
            let qualifier = Type::Object(self.qualified(&name)?.into());
            let qualifier = self.named_member_path(prefix, qualifier, None)?;
            return self.member_of(
                &qualifier,
                value,
                Some(self.words[previous + 1].0),
                application,
            );
        }
        let boundary = self.header_boundary.unwrap_or(self.static_boundary);
        for (index, owner) in self.generic_owners.iter().enumerate().rev() {
            let Some(scope) = owner.class_name() else {
                continue;
            };
            if scope != outer && (self.lookup.member)(&scope, member)?.as_deref() != Some(&binary) {
                continue;
            }
            if index < boundary
                && !matches!(owner, Type::Object(_))
                && (self.lookup.parameters)(outer)? != ClassParameters::None
            {
                self.non_static_member(self.words[last].0, binary.into_owned());
                return Ok(value);
            }
            let qualifier = if application.is_some()
                && index < boundary
                && index + 1 < self.generic_owners.len()
            {
                Type::Object(outer.to_string().into())
            } else {
                map_variable_bounds(owner, &mut |name, bound| {
                    let owner = bound.lexical_owner()?;
                    let visible = self.type_variables.get(name)?;
                    if Some(owner) == visible.bound.lexical_owner() {
                        return None;
                    }
                    let mut bound = bound.clone();
                    Rc::make_mut(bound.declaration.as_mut().unwrap()).hidden = true;
                    Some(Type::Variable(name.into(), bound))
                })
            };
            return self.member_of(&qualifier, value, None, application);
        }
        let qualifier = Type::Object(outer.to_string().into());
        self.member_of(&qualifier, value, None, application)
    }

    fn member_of(
        &mut self,
        qualifier: &Type,
        member: Type,
        selection: Option<usize>,
        application: Option<usize>,
    ) -> Result<Type> {
        let binary = member.class_name().ok_or("expected member class")?;
        let Some((owner, _)) = binary.rsplit_once('$') else {
            return Ok(member);
        };
        if (self.lookup.flags)(&binary)?.is_none_or(|f| f & STATIC != 0) {
            if let Some(offset) = selection
                && matches!(qualifier, Type::Parameterized(..) | Type::Member(..))
            {
                self.declaration_errors
                    .push((offset, DeclarationError::StaticMemberOfParameterizedType));
            }
            return Ok(member);
        }
        let enclosing = if qualifier.class_name().as_deref() == Some(owner) {
            Some(qualifier.clone())
        } else {
            if let Some(reads) = &mut self.checks.header_reads
                && let Some(name) = qualifier.declared_name()
            {
                reads.record(
                    selection.unwrap_or(self.words[self.pos.saturating_sub(1)].0),
                    name,
                );
            }
            // javac substitutes an unbounded wildcard as is, so `Sub<?>.Inner` stays reifiable.
            let marked = mark_wildcards(qualifier);
            (self.lookup.project)(
                &marked,
                owner,
                self.header_context
                    .as_ref()
                    .map(|(name, part)| (name.as_str(), *part)),
            )?
            .map(|t| {
                crate::syntax::types::map_variables(&t, &|name, _| {
                    name.starts_with(WILDCARD_MARK).then_some(Type::Wildcard)
                })
            })
        };
        if let Some(offset) = application {
            if matches!(enclosing, Some(Type::Object(_)))
                && (self.lookup.parameters)(owner)? != ClassParameters::None
                && !self.checks.enter_issues.iter().rev().any(|issue| issue.arity_at(offset))
            {
                if self.warnings.rawtypes {
                    self.raw_validations.push(offset);
                }
                self.declaration_errors
                    .push((offset, DeclarationError::RawEnclosingType));
            }
        } else if matches!(enclosing, Some(Type::Parameterized(..) | Type::Member(..)))
            && (self.lookup.parameters)(&binary)? == ClassParameters::Declared
        {
            if let Some(offset) = selection
                && matches!(qualifier, Type::Parameterized(..) | Type::Member(..))
            {
                if self.warnings.rawtypes {
                    self.raw_validations.push(offset);
                }
                self.declaration_errors
                    .push((offset, DeclarationError::MissingMemberArguments));
            }
            return Ok(member);
        }
        match enclosing {
            Some(t @ (Type::Parameterized(..) | Type::Member(..))) => {
                Ok(Type::Member(Box::new(t), Box::new(member)))
            }
            _ => Ok(member),
        }
    }

    /// Moves the issues from `split` on before those from `start`, as javac attributes the
    /// enclosing tree of a type first.
    pub(super) fn issues_first(&mut self, start: usize, split: usize) {
        let issues = &mut self.checks.enter_issues;
        if start < split && split <= issues.len() {
            issues[start..].rotate_left(split - start);
        }
    }

    /// javac's tree for `@L a.@B b.@C C` nests the annotated qualifiers outermost first and the
    /// leading annotations around `a`, so it attributes `@C`, `@B`, then `@L`.
    fn order_qualifier_issues(
        &mut self,
        leading: Option<usize>,
        start: usize,
        levels: &[std::ops::Range<usize>],
    ) {
        if levels.iter().all(|l| l.is_empty()) {
            return;
        }
        let from = leading.map_or(start, |l| l.min(start));
        let blocks: Vec<_> = levels.iter().rev().cloned().chain([from..start]).collect();
        self.hoist_issues(from, &blocks);
    }

    /// Moves the issues in `blocks`, in that order, to `from`, followed by the other issues from
    /// `from` on.
    fn hoist_issues(&mut self, from: usize, blocks: &[std::ops::Range<usize>]) {
        let issues = &mut self.checks.enter_issues;
        if issues.len() < from
            || blocks
                .iter()
                .any(|b| b.start < from || b.end > issues.len())
        {
            return;
        }
        let mut tail: Vec<_> = issues.drain(from..).map(Some).collect();
        for block in blocks {
            issues.extend(block.clone().filter_map(|i| tail[i - from].take()));
        }
        issues.extend(tail.into_iter().flatten());
    }

    pub(super) fn annotated_base_at(
        &mut self,
        annotations: &mut Vec<Annotation>,
        mut site: Option<&mut SupertypeSite>,
        annotated_names: &mut Vec<usize>,
        leading_issues: Option<usize>,
    ) -> Result<String> {
        if !identifier(self.peek()) && !primitive_keyword(self.peek()) {
            return Err(self.illegal_start(false));
        }
        let start = self.pos;
        let end = self.end_of_name();
        let var_allowed = std::mem::take(&mut self.allow_restricted_type);
        let restricted_names = std::mem::take(&mut self.restricted_names);
        if end == start + 1
            && self.words[end].1 != "<"
            && restricted_names != RestrictedNames::Unchecked
            && let name @ ("record" | "sealed" | "permits") = self.peek()
            && restricted_type(name, self.release).is_some()
        {
            let tree = if self.words[end].1 == "[" && restricted_names == RestrictedNames::Tree {
                end
            } else {
                start
            };
            self.declaration_errors.push((
                self.words[tree].0,
                DeclarationError::RestrictedType(name.into(), RestrictedUse::Here),
            ));
        }
        if self.words[end - 1].1 != "yield" {
            if self.words[end].1 != "<" {
                self.restricted_type_warning(end - 1);
            }
        } else if end == start + 1 && self.words[end].1 != "<" && !var_allowed {
            if self.release < 14 {
                self.restricted_type_warning(start);
            } else {
                self.declaration_errors.push((
                    self.words[start].0,
                    DeclarationError::RestrictedType("yield".into(), RestrictedUse::Here),
                ));
                self.pos += 1;
                return Ok("Ljava/lang/Object;".into());
            }
        }
        if end == start + 1
            && !var_allowed
            && self.words[end].1 != "<"
            && self.peek() == "var"
            && self.release >= 10
        {
            // javac points to the type tree, at `[` for an array type.
            let tree = if self.words[start + 1].1 == "[" {
                start + 1
            } else {
                start
            };
            self.declaration_errors.push((
                self.words[tree].0,
                DeclarationError::RestrictedType("var".into(), RestrictedUse::Here),
            ));
            self.pos += 1;
            return Ok("Ljava/lang/Object;".into());
        }
        if let Some(site) = site.as_deref_mut() {
            site.offset = self.words[if end > start + 1 { end - 2 } else { start }].0;
        }
        let name = self.peek();
        if let Some(variable) = self.lexical_type_variable(name)? {
            let inaccessible = variable.behind_static_boundary(self.static_boundary);
            self.check_underscore_identifier();
            self.pos += 1;
            if inaccessible {
                self.missing_type(start, name, false, &[])?;
                return Ok("Ljava/lang/Object;".into());
            }
            if name == "yield" && self.release < 14 {
                self.warn_yield_reference(self.words[start].0);
            }
            return Ok(format!("T{name};"));
        }
        if matches!(self.words.get(end..end + 2), Some([(_, "."), (_, "@")]))
            || ((site.is_some() || self.checks.header_reads.is_some()) && end > start + 1)
        {
            let mut name = self.dotted_name()?;
            let mut missing_qualifier = false;
            let mut invalid_scopes = Vec::new();
            annotated_names.extend((start..end).step_by(2));
            let mut dots = vec![];
            let loop_issues = self.checks.enter_issues.len();
            let mut levels = vec![];
            while self.take(".") {
                if dots.is_empty() {
                    dots.extend((start + 1..end).step_by(2));
                }
                dots.push(self.pos - 1);
                if let Some(site) = site.as_deref_mut() {
                    site.offset = self.words[self.pos - 1].0;
                }
                let uses = self.checks.annotations.len();
                let level_issues = self.checks.enter_issues.len();
                let mut level = self.type_annotations(TypeTarget::Declared)?;
                levels.push(level_issues..self.checks.enter_issues.len());
                name.push('/');
                annotated_names.push(self.pos);
                name.push_str(&self.name()?);
                if !level.is_empty() {
                    let binary = self.qualified(&name)?;
                    if !missing_qualifier
                        && self.peek() == "."
                        && (self.lookup.flags)(&binary)?.is_none()
                    {
                        self.missing_annotated_qualifier(start, &name, &dots)?;
                        missing_qualifier = true;
                        for site in &mut self.checks.annotations[uses..] {
                            site.erroneous_qualifier =
                                level.iter().any(|a| a.offset == Some(site.offset));
                        }
                    } else if missing_qualifier && self.peek() == "." {
                        invalid_scopes.push((self.words[*dots.last().unwrap()].0, level.clone()));
                    }
                    prepend(&mut level, [1, 0], self.inner_type_depth(&binary)?);
                    annotations.extend(level);
                }
            }
            self.order_qualifier_issues(leading_issues, loop_issues, &levels);
            if missing_qualifier {
                self.checks
                    .scoping_annotations
                    .extend(invalid_scopes.into_iter().map(|(offset, annotations)| {
                        crate::annotation::ScopingAnnotations {
                            ty: crate::annotation::ScopingType::Unresolved(name.clone()),
                            offset,
                            dropped: annotations.iter().filter_map(|a| a.offset).collect(),
                            annotations,
                            modifiers: false,
                        }
                    }));
                return Ok(["L", &self.qualified(&name)?, ";"].concat());
            }
            let mut qualifiers = Vec::new();
            let binary = self.named_type(
                start,
                &name,
                &dots,
                (self.checks.header_reads.is_some() || self.in_supertype() && site.is_some())
                    .then_some(&mut qualifiers),
            )?;
            let start_dot = annotated_names.len() - 1 - qualifiers.len();
            for (i, owner) in qualifiers.into_iter().enumerate() {
                let index = start_dot + i;
                let dot = dots.get(index).copied().unwrap_or(start + 2 * index + 1);
                let pos = self.words[dot].0;
                if let Some(reads) = &mut self.checks.header_reads {
                    reads.record(pos, &owner);
                }
                if self.in_supertype()
                    && let Some(site) = site.as_deref_mut()
                {
                    site.qualifiers.push((owner, pos));
                }
            }
            Ok(["L", &binary, ";"].concat())
        } else {
            self.type_base()
        }
    }

    pub(super) fn new_array(
        &mut self,
        element: Type,
        mut annotations: Vec<Annotation>,
        offset: usize,
        element_issues: usize,
    ) -> Result<Expr> {
        let dimension_issues = self.checks.enter_issues.len();
        let mut level_issues = vec![];
        let mut lengths = vec![];
        let mut dimensions = 0;
        let mut invalid_dimension = false;
        let mut levels = vec![];
        let first_dim = self.checks.repeated_groups.len();
        while matches!(self.peek(), "[" | "@") {
            let issues = self.checks.enter_issues.len();
            let mut level = self.type_annotations(TypeTarget::New)?;
            level_issues.push(issues..self.checks.enter_issues.len());
            prepend(&mut level, [0, 0], dimensions);
            levels.extend(level);
            self.need("[")?;
            if !self.take("]") {
                if !invalid_dimension && lengths.len() != dimensions {
                    self.report_syntax_error(
                        self.previous_end(),
                        DeclarationError::Expected(vec!["]".into()]),
                    );
                    invalid_dimension = true;
                }
                lengths.push(self.with_annotation_scan(None, |p| {
                    p.located_expr_in(ExpressionMode::ArrayDimension)
                })?);
                self.need("]")?;
            }
            dimensions += 1;
        }
        // javac's `TypeAnnotate` scans the dimensions before the element type.
        level_issues.push(element_issues..dimension_issues);
        self.hoist_issues(element_issues, &level_issues);
        self.order_array_groups(&annotations, &levels, first_dim, true);
        prepend(&mut annotations, [0, 0], dimensions);
        for annotation in &mut annotations {
            annotation.type_use.as_mut().unwrap().target = TypeTarget::New;
        }
        levels.extend(annotations);
        self.expression_annotations(&levels, offset, lengths.len().max(1));
        let ty = self.array_type(element, dimensions, offset);
        // javac attributes the rest of the body with an erroneous element type.
        for issue in &mut self.checks.enter_issues[element_issues..] {
            if issue.phase == missing::Phase::Body {
                issue.recover_missing_type();
            }
        }
        if self.peek() == "{" {
            let brace = self.words[self.pos].0;
            let init = self.array_initializer(ty, levels, offset, true)?;
            if !lengths.is_empty() {
                if !invalid_dimension {
                    self.report_syntax_error(brace, DeclarationError::SizedArrayInitializer);
                }
                return Ok(Expr::erroneous(offset));
            }
            return Ok(init);
        }
        if lengths.is_empty() {
            self.report_syntax_error(
                self.words[self.pos].0,
                DeclarationError::MissingArrayDimension,
            );
            return Ok(Expr::erroneous(offset));
        }
        if self.imports.generic_array(&ty) {
            self.invalid_type_use(offset, DeclarationError::GenericArray);
        }
        Ok(Expr::NewArray(ty, lengths, levels))
    }

    pub(super) fn array_type(&mut self, base: Type, dimensions: usize, offset: usize) -> Type {
        if dimensions == 0 {
            return base;
        }
        let mut element = &base;
        let mut available = usize::from(u8::MAX);
        while let Type::Array(inner, _) = element {
            available -= 1;
            element = inner;
        }
        if dimensions > available {
            self.declaration_errors
                .push((offset, DeclarationError::ArrayDimensions));
        }
        base.array_of(dimensions.min(available))
    }

    pub(super) fn invocation_types(
        &mut self,
        target: impl Fn(u16) -> TypeTarget,
    ) -> Result<InvocationTypes> {
        let mut sites = vec![];
        let mut args = vec![];
        let mut annotations = vec![];
        let mut applications = vec![];
        loop {
            let index =
                u16::try_from(args.len()).map_err(|_| "too many invocation type arguments")?;
            let kind = target(index);
            let mut site = 0;
            if self.peek() == "void" {
                return Err(self.illegal_start(false));
            }
            if self.peek() == "?" {
                // javac's `illegal()` leaves `?` for the enclosing expression, which reads it as a
                // conditional operator.
                let offset = self.words[self.pos].0;
                self.set_error_end(offset);
                self.report_syntax_error(offset, DeclarationError::IllegalStartOfType);
                self.resume_expression = Some(self.pos);
                return Err(crate::messages::msg!("compiler.err.illegal.start.of.type"));
            }
            let start = self.words[self.pos].0;
            let (ty, written) = self.with_type_applications(self.locate_bounds, |p| {
                p.positioned_type_at(&mut annotations, kind, true, Some(&mut site))
            })?;
            applications.extend(written);
            self.warnings.identity_type(&ty, site, site);
            sites.push(site);
            args.push(self.reference_argument(start, ty));
            if self.take(">") {
                if !applications.is_empty() {
                    let site = TypeUseSite::Arguments(sites[0]);
                    self.checks
                        .type_applications
                        .insert(site, applications.into());
                }
                return Ok(InvocationTypes {
                    args,
                    annotations,
                    sites,
                });
            }
            self.need(",")?;
        }
    }

    pub(super) fn declared_arguments_at(
        &mut self,
        out: &mut Vec<Annotation>,
        class_owner: bool,
        wildcards: bool,
        positions: &mut Vec<usize>,
    ) -> Result<Vec<Type>> {
        let check_raw = !class_owner || self.raw_argument_depth > 0;
        self.raw_argument_depth += 1;
        let result = self.argument_list(out, check_raw, wildcards, positions);
        self.raw_argument_depth -= 1;
        result
    }

    fn argument_list(
        &mut self,
        out: &mut Vec<Annotation>,
        check_raw: bool,
        wildcards: bool,
        positions: &mut Vec<usize>,
    ) -> Result<Vec<Type>> {
        let mut args = vec![];
        if self.peek() == ">" {
            // Like javac, report `T<>` in a type at `>` and continue with the raw type.
            self.declaration_errors
                .push((self.words[self.pos].0, DeclarationError::EmptyTypeArguments));
            self.pos += 1;
            return Ok(args);
        }
        loop {
            let issues = self.checks.enter_issues.len();
            let start = self.words[self.pos].0;
            let mut annotations = self.type_annotations(TypeTarget::Declared)?;
            let mut offset = self.words[self.pos].0;
            let ty = if self.take("?") {
                if !wildcards {
                    return Err(self.syntax_failure(offset, DeclarationError::IllegalStartOfType));
                }
                let extends = self.take("extends");
                if extends || self.take("super") {
                    let mut bound = vec![];
                    let t = self.declared_type(&mut bound, TypeTarget::Declared)?;
                    // Attr.visitWildcard checks the bound with the wildcard's position.
                    let t = self.reference_argument(offset, t);
                    prepend(&mut bound, [2, 0], 1);
                    annotations.extend(bound);
                    if extends {
                        Type::Extends(Box::new(t))
                    } else {
                        Type::Super(Box::new(t))
                    }
                } else {
                    Type::Wildcard
                }
            } else if self.peek() == "void" {
                // javac's parser takes `void` as a type here without dimensions; attribution
                // rejects it.
                self.invalid_type_use(offset, DeclarationError::IllegalStartOfType);
                self.pos += 1;
                Type::Object("java/lang/Object".into())
            } else {
                self.leading_issues = Some(issues);
                self.declared_value_type(
                    &mut annotations,
                    check_raw,
                    self.type_applications.is_some().then_some(&mut offset),
                    DimensionMode::Type,
                )?
            };
            if self.type_applications.is_some() {
                positions.push(offset);
            }
            // javac reports at the annotated type, which starts with its annotations.
            let site = if annotations.is_empty() {
                offset
            } else {
                start
            };
            let ty = self.reference_argument(site, ty);
            if !annotations.is_empty() {
                prepend(&mut annotations, [3, args.len() as u32], 1);
                out.extend(annotations);
            }
            args.push(ty);
            if self.take(">") {
                args.shrink_to_fit();
                return Ok(args);
            }
            if self.peek() == "."
                && !identifier(self.words[self.pos + 1].1)
                && !matches!(self.words[self.pos + 1].1, "@" | "<" | "")
            {
                // javac's type name takes the `.` and reports the missing identifier after it.
                self.pos += 1;
                let here = self.words[self.pos].0;
                self.set_error_end(here);
                let error = DeclarationError::Expected(vec!["<identifier>".into()]);
                self.report_syntax_error_at(self.previous_end(), here, error);
                while self.peek() == "[" && self.words[self.pos + 1].1 == "]" {
                    self.pos += 2;
                }
                if self.take(">") {
                    args.shrink_to_fit();
                    return Ok(args);
                }
            }
            if !self.take(",") {
                let err = self.expected_here(&[">", ","]);
                if !self.recover_syntax_error() {
                    return Err(err);
                }
                args.shrink_to_fit();
                return Ok(args);
            }
        }
    }

    // javac scans dimensions before the element type and then any length expressions.
    fn order_array_groups(
        &mut self,
        leaf: &[Annotation],
        dimensions: &[Annotation],
        first_dim: usize,
        creation: bool,
    ) {
        let groups = &mut self.checks.repeated_groups;
        if groups.len() == first_dim || dimensions.is_empty() {
            return;
        }
        let first = leaf
            .iter()
            .filter(|a| a.type_use.is_some())
            .filter_map(|a| a.offset)
            .min();
        let start = first.map_or(first_dim, |at| {
            groups[..first_dim]
                .iter()
                .rposition(|g| g.offset < at)
                .map_or(0, |i| i + 1)
        });
        groups[start..].sort_by_key(|group| {
            if leaf
                .iter()
                .any(|a| a.type_use.is_some() && a.offset == Some(group.offset))
            {
                1
            } else if creation && !dimensions.iter().any(|a| a.offset == Some(group.offset)) {
                2
            } else {
                0
            }
        });
    }

    pub(super) fn parameter_dimensions(
        &mut self,
        annotations: &mut Vec<Annotation>,
        varargs: bool,
        record: bool,
    ) -> Result<usize> {
        if self.peek() == "[" {
            let error = if varargs {
                Some(DeclarationError::VarargsOldArray)
            } else {
                record.then_some(DeclarationError::RecordOldArray)
            };
            if let Some(error) = error {
                self.declaration_errors
                    .push((self.words[self.pos].0, error));
            }
        }
        self.declared_dimensions(annotations, DimensionMode::Type)
            .map(|(depth, _)| depth)
    }

    pub(super) fn declared_dimensions(
        &mut self,
        leaf: &mut Vec<Annotation>,
        mode: DimensionMode,
    ) -> Result<(usize, bool)> {
        let first_dim = self.checks.repeated_groups.len();
        let allow_varargs = mode == DimensionMode::Varargs;
        let element = self
            .prefix_end
            .filter(|&(_, end)| end == self.pos)
            .map(|(i, _)| i);
        let dimension_issues = self.checks.enter_issues.len();
        let mut depth = 0;
        let mut dimensions = vec![];
        let mut varargs = false;
        while self.peek() == "[" || self.peek() == "@" || (allow_varargs && self.peek() == "...") {
            let start = self.words[self.pos].0;
            let mut level = self.type_annotations(TypeTarget::Declared)?;
            varargs = allow_varargs && self.take("...");
            if !varargs {
                if !self.take("[") {
                    let error = if mode == DimensionMode::ExprOrType {
                        DeclarationError::MissingExpression
                    } else {
                        DeclarationError::IllegalStartOfType
                    };
                    self.report_syntax_error(start, error);
                    break;
                }
                if !self.take("]") {
                    let err = self.expected(&["]"]);
                    if !self.recover_syntax_error() {
                        return Err(err);
                    }
                }
            }
            prepend(&mut level, [0, 0], depth);
            dimensions.extend(level);
            depth += 1;
            if varargs {
                break;
            }
        }
        if mode != DimensionMode::LaterDeclarator {
            self.order_array_groups(leaf, &dimensions, first_dim, false);
        }
        prepend(leaf, [0, 0], depth);
        leaf.extend(dimensions);
        if let Some(element) = element {
            self.issues_first(element, dimension_issues);
        }
        Ok((depth, varargs))
    }
}

fn receiver_uses_parameter(ty: &Type, name: &str) -> bool {
    match ty {
        Type::Variable(n, _) => **n == *name,
        Type::Parameterized(_, args) => args.iter().any(|arg| receiver_uses_parameter(arg, name)),
        Type::Member(outer, inner) => {
            receiver_uses_parameter(outer, name) || receiver_uses_parameter(inner, name)
        }
        _ => false,
    }
}

pub(super) fn prepend(annotations: &mut [Annotation], step: [u32; 2], count: usize) {
    for position in annotations.iter_mut().filter_map(|a| a.type_use.as_mut()) {
        position.path.splice(0..0, std::iter::repeat_n(step, count));
    }
}

fn check_bound_cycles(
    declarations: &[(String, usize)],
    names: &HashMap<String, usize>,
    variable_bounds: &[(usize, Rc<str>)],
    errors: &mut Vec<(usize, DeclarationError)>,
) -> HashSet<usize> {
    let mut cyclic = HashSet::default();
    if variable_bounds.is_empty() {
        return cyclic;
    }
    let mut edges = vec![Vec::new(); declarations.len()];
    for (i, parent) in variable_bounds {
        if let Some(&j) = names.get(&**parent) {
            edges[*i].push(j);
        }
    }
    let mut visited = vec![false; declarations.len()];
    let mut active = vec![false; declarations.len()];
    let mut stack = Vec::new();
    for (root, (_, offset)) in declarations.iter().enumerate() {
        stack.push((root, false));
        while let Some((node, leaving)) = stack.pop() {
            if leaving {
                active[node] = false;
            } else if active[node] {
                if cyclic.insert(node) {
                    errors.push((
                        *offset,
                        DeclarationError::CyclicBound(declarations[node].0.clone()),
                    ));
                }
            } else if !visited[node] {
                visited[node] = true;
                active[node] = true;
                stack.push((node, true));
                stack.extend(edges[node].iter().rev().map(|&next| (next, false)));
            }
        }
    }
    cyclic
}

const WILDCARD_MARK: &str = "\u{2}?";

/// `t` with each unbounded wildcard argument of its own classes replaced by a marker variable.
fn mark_wildcards(t: &Type) -> Type {
    match t {
        Type::Parameterized(name, args) => Type::Parameterized(
            name.clone(),
            args.iter()
                .enumerate()
                .map(|(i, a)| match a {
                    Type::Wildcard => Type::Variable(
                        format!("{WILDCARD_MARK}{i}").into(),
                        Type::Object("java/lang/Object".into()).into(),
                    ),
                    _ => a.clone(),
                })
                .collect(),
        ),
        Type::Member(outer, inner) => {
            Type::Member(mark_wildcards(outer).into(), mark_wildcards(inner).into())
        }
        _ => t.clone(),
    }
}
