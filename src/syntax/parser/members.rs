//! Class members: fields, methods, constructors and initializers.

use super::*;

impl<'a> Parser<'a> {
    pub(super) fn members(&mut self, class: Class, simple: &str) -> Result<Class> {
        if let Some(&index) = self.class_order.last() {
            if let [.., parent, _] = self.class_order.as_slice() {
                self.checks.enclosing_classes.push((index, *parent));
            }
            self.checks
                .class_bodies
                .push((index, class.name.clone(), self.words[self.pos].0));
        }
        let outer = (
            self.class_lambdas,
            self.in_local_class,
            self.local_signatures,
            self.local_owner,
        );
        self.class_lambdas = self.lambda_names.len();
        self.in_local_class |= class.local.is_some() || class.anonymous.is_some();
        if class.local.is_some() || class.anonymous.is_some() {
            self.local_signatures = Some((self.attribution_depth(), self.words[self.pos].0));
            self.local_owner = self.generic_owners.len();
        }
        let start = self.warnings.deferred_type_uses.len();
        let class = self.with_annotation_anchor(None, |p| p.class_members(class, simple));
        if self.in_local_class && !outer.1 {
            for usage in &mut self.warnings.deferred_type_uses[start..] {
                usage.in_body = true;
            }
        }
        (
            self.class_lambdas,
            self.in_local_class,
            self.local_signatures,
            self.local_owner,
        ) = outer;
        class
    }

    /// Reads the supertypes of the classes declared in a local class before its body, which can
    /// name the member types they inherit.
    fn index_member_classes(&self, class: &Class, members: &[Declaration]) {
        let mut parser = self.source.parser(self.lookup, self.index_local);
        parser.package.clone_from(&self.package);
        parser.imports = self.imports.clone();
        parser.generic_owners.clone_from(&self.generic_owners);
        parser.type_variables.clone_from(&self.type_variables);
        parser.static_boundary = self.static_boundary;
        parser.index_nested(&class.name, self.in_local_class, members, self.pos + 1);
    }

    /// Enters the header of a static member class. Inside a `local` class javac attributes it
    /// in the scope of the enclosing class, with its type parameters.
    fn enter_static_header(&mut self, local: bool) {
        let depth = self.generic_owners.len();
        self.static_boundary = depth - usize::from(local);
        self.type_variables
            .retain(|_, v| local && v.class_parameter && v.owner_depth + 1 == depth);
    }

    /// javac looks for the member types in the header of a static class in its own owner
    /// before it leaves the static context.
    pub(crate) fn member_header_boundary(&self, boundary: usize, flags: u16) -> usize {
        match flags & STATIC {
            0 => boundary,
            _ => boundary.max(self.generic_owners.len().saturating_sub(1)),
        }
    }

    pub(super) fn leave_static_header(&mut self) {
        let depth = self.generic_owners.len();
        self.static_boundary = depth;
        self.type_variables.retain(|_, v| v.owner_depth >= depth);
    }

    fn index_nested(&mut self, owner: &str, local: bool, members: &[Declaration], first: usize) {
        let depth = self.imports.lexical_owners.len();
        let boundary = self.static_boundary;
        let mut entered = vec![];
        let mut pending: Vec<_> =
            members.iter().filter(|m| m.owner.as_deref() == Some(owner)).collect();
        // A supertype can be a member that a later class inherits.
        let mut retry = true;
        while !pending.is_empty() {
            let count = pending.len();
            let mut unresolved = vec![];
            for member in pending {
                let variables = self.type_variables.clone();
                if member.flags & STATIC != 0 {
                    self.enter_static_header(local);
                }
                self.pos = first + member.pos;
                self.header_boundary = Some(self.member_header_boundary(boundary, member.flags));
                let header =
                    self.type_header(Some(owner), None, member.flags & !ENUM, Default::default());
                self.imports.lexical_owners.truncate(depth);
                if member.flags & STATIC != 0 {
                    self.leave_static_header();
                }
                let variables = std::mem::replace(&mut self.type_variables, variables);
                let boundary = std::mem::replace(&mut self.static_boundary, boundary);
                let Ok(class) = header else {
                    continue;
                };
                if retry && class.hierarchy_sites.as_ref().is_some_and(|s| s.unresolved_supertype) {
                    unresolved.push(member);
                    continue;
                }
                let declared = class.declaration_type_in(self.generic_owners.last(), &variables);
                if (self.index_local)(&class, Some(declared.clone()), &[]).is_ok() {
                    entered.push((class.name, declared, variables, boundary));
                }
            }
            retry = unresolved.len() < count;
            pending = unresolved;
        }
        for (name, declared, variables, boundary) in entered {
            if members.iter().any(|m| m.owner.as_ref() == Some(&name)) {
                self.generic_owners.push(declared);
                self.imports.lexical_owners.push(name.clone());
                self.type_variables = variables;
                self.static_boundary = boundary;
                self.index_nested(&name, local, members, first);
                self.imports.lexical_owners.pop();
                self.generic_owners.pop();
            }
        }
    }

    pub(super) fn class_members(&mut self, mut class: Class, simple: &str) -> Result<Class> {
        let first_use = self.checks.annotations.len();
        let class_depth = self.attribution_depth();
        let legacy_inner =
            self.release < 16 && class.enclosing.is_some() && class.flags & STATIC == 0;
        let class_start = class
            .hierarchy_sites
            .as_ref()
            .map_or(self.words[self.pos].0, |sites| sites.declaration);
        let declared = class.declaration_type_in(self.generic_owners.last(), &self.type_variables);
        if let Some(local) = &class.local
            && let Type::Parameterized(..) = &declared
            && !matches!(class.declaration_type(), Type::Parameterized(..))
        {
            let _ = local.declaration.set(declared.clone());
        }
        if let Some((formals, _)) = class.signature.as_deref().and_then(crate::signature::formals)
            && let Some(sites) = &mut class.hierarchy_sites
        {
            let own = |name: &str| formals.iter().any(|(formal, _)| *formal == name);
            // A local class's constructor may use an enclosing variable
            // even when no class bound names it. Diamond inference reads
            // that signature after the enclosing scope is gone.
            if class.local.is_some() {
                for (name, variable) in &self.type_variables {
                    if !own(name) && !variable.behind_static_boundary(self.static_boundary) {
                        let ty = Type::Variable(name.as_str().into(), variable.bound.clone());
                        sites.enclosing_variables.push((name.clone(), ty));
                    }
                }
                sites.enclosing_variables.sort_unstable_by(|a, b| a.0.cmp(&b.0));
            } else {
                for bound in formals.iter().flat_map(|(_, bounds)| bounds) {
                    let Some(ty) = crate::signature::read_placeholders(&mut &**bound) else {
                        continue;
                    };
                    map_variable_bounds(&ty, &mut |name, _| {
                        if own(name)
                            || sites.enclosing_variables.iter().any(|(known, _)| known == name)
                        {
                            return None;
                        }
                        let bound = match self.type_variables.get(name) {
                            Some(variable) => self.in_local_class.then(|| variable.bound.clone()),
                            None => self.static_owner_bound(name),
                        };
                        if let Some(bound) = bound {
                            let ty = Type::Variable(name.into(), bound);
                            sites.enclosing_variables.push((name.to_owned(), ty));
                        }
                        None
                    });
                }
                if !sites.enclosing_variables.is_empty() {
                    class.declaration_type_cache.take();
                }
            }
        }
        let inner = if class.local.is_some() || class.anonymous.is_some() {
            class.flags & (ENUM | INTERFACE) == 0
                && class.components.is_none()
                && self.static_boundary < self.generic_owners.len()
        } else {
            class.enclosing.is_some() && class.flags & STATIC == 0
        };
        let depth = if inner {
            1 + self.inner_depths.last().copied().unwrap_or(0)
        } else {
            0
        };
        self.inner_depths.push(depth);
        if let Some(sites) = &mut class.hierarchy_sites {
            sites.inner_depth = depth;
            sites.static_boundary = self.static_boundary;
            let generic = |owner: &Type| !matches!(owner, Type::Object(_));
            if !sites.enclosing_variables.is_empty()
                && self.generic_owners[self.local_owner..].iter().any(generic)
            {
                let first = self.generic_owners.len().saturating_sub(depth);
                for mut owner in &self.generic_owners[first..] {
                    if let Type::Member(_, inner) = owner {
                        owner = inner;
                    }
                    if let Type::Parameterized(_, formals) = owner {
                        sites.outer_parameters.extend_from_slice(formals);
                    }
                }
            }
        }
        let mut members = vec![];
        if class.local.is_some() || class.anonymous.is_some() {
            members = Source::scan_types(
                &self.words[self.pos + 1..],
                self.release,
                Some((class.name.clone(), class.flags & INTERFACE != 0)),
                |_| {},
            );
            self.checks.duplicate_members |=
                (1..members.len()).any(|i| members[..i].iter().any(|m| m.name == members[i].name));
            (self.index_local)(&class, None, &members)?;
        }
        let enclosing_boundary = self.static_boundary;
        self.generic_owners.push(declared);
        if !members.is_empty() {
            self.index_member_classes(&class, &members);
        }
        let parameterized = class
            .hierarchy_sites
            .as_ref()
            .is_some_and(|s| s.parameterized);
        let class_strict = class
            .hierarchy_sites
            .as_ref()
            .is_some_and(|s| s.strict_context);
        let enclosing_strict = std::mem::replace(&mut self.strict_context, class_strict);
        let enclosing_context = std::mem::replace(&mut self.parameterized_context, parameterized);
        let enclosing_assertion = std::mem::take(&mut self.has_assertion);
        let is_interface = class.flags & INTERFACE != 0;
        let is_enum = class.is_enum_declaration();
        let class_variables = self.type_variables.clone();
        let mut fields = HashSet::default();
        let mut static_init = vec![];
        let single = std::mem::take(&mut self.single_member);
        let mut parsed_member = false;
        // javac's `classInterfaceOrRecordBody` skips to the body after a header error and leaves
        // the class empty without one.
        let mut no_body = false;
        if self.peek().is_empty() {
            return Err(self.expected(&["{"]));
        }
        if single {
        } else if is_enum {
            // javac's `enumBody` goes on with the members after a missing `{`.
            self.accept("{");
        } else if !self.accept("{")
            || self
                .error_end
                .is_some_and(|end| self.words[self.pos].0 <= end)
        {
            self.skip_to(RecoveryTarget::MethodBody);
            no_body = !self.take("{");
        }
        let mut enum_body = enums::Body::default();
        if is_enum && self.take(",") && !matches!(self.peek(), ";" | "}") {
            let error = self.expected(&["}", ";"]);
            if !self.recover_syntax_error() {
                return Err(error);
            }
            enum_body.bad_separator = true;
        }
        let mut compact_member_docs = None;
        let mut body_scope: Option<Rc<BodyScope>> = None;
        'members: loop {
            if let Some(docs) = compact_member_docs.take() {
                self.pending_docs = docs;
                self.discard_doc_comments();
            }
            if single {
                if parsed_member {
                    break;
                }
                parsed_member = true;
            }
            let unnamed = class.enclosing.is_none()
                && class.local.is_none()
                && class.anonymous.is_none()
                && !self.source.unnamed_sites.is_empty();
            if unnamed && self.peek() == "}" {
                // A `}` that closes nothing in a file with an unnamed class, reported with the
                // other invalid top-level items.
                self.pos += 1;
                continue;
            }
            if no_body || self.take("}") {
                break;
            }
            if unnamed
                && self.peek().is_empty()
                && (self.pos + 2 == self.words.len() || self.source.eof_ends_modifiers())
            {
                self.pos = self.words.len() - 1;
                break;
            }
            if self.peek().is_empty() {
                // Like javac's `accept(RBRACE)`, at the previous token's end.
                return Err(self.expected(&["}"]));
            }
            if is_enum && self.enum_item(&mut enum_body, &mut class, simple, &mut fields)? {
                continue;
            }
            if self.take(";") {
                continue;
            }
            if self.source.compiler_release >= 24
                && matches!(
                    self.peek(),
                    "switch"
                        | "if"
                        | "while"
                        | "do"
                        | "for"
                        | "try"
                        | "return"
                        | "throw"
                        | "break"
                        | "continue"
                        | "assert"
                )
            {
                self.report_syntax_error(
                    self.words[self.pos].0,
                    DeclarationError::StatementNotExpected,
                );
                let start = self.words[self.pos].0;
                let first = self.checks.enter_issues.len();
                let statement = self.statement()?;
                for issue in &mut self.checks.enter_issues[first..] {
                    issue.phase = missing::Phase::Body;
                }
                class.initializer_blocks.push(InitializerBlock {
                    before_field: class.fields.len(),
                    offset: start,
                    end: self.words[self.pos - 1].0,
                    body: vec![statement],
                });
                continue;
            }
            if self.peek() == "import"
                && class.enclosing.is_none()
                && !self.source.unnamed_sites.is_empty()
            {
                self.report_syntax_error(self.words[self.pos].0, self.unexpected_top_level());
                self.skip_top_level(false);
                continue;
            }
            self.type_variables.clone_from(&class_variables);
            let declaration_start = self.words[self.pos].0;
            let mut annotations = annotations::ModifierAnnotations::default();
            let mut flags = 0;
            let mut default_method = false;
            let mut sealing = Sealing::Open;
            loop {
                self.declaration_annotations(&mut annotations)?;
                if self.peek() == ILLEGAL_TOKEN {
                    // javac's `modifiersOpt` takes an error token and the token after it.
                    self.pos = (self.pos + 2).min(self.words.len() - 1);
                    continue;
                }
                if self.sealing_modifier(&mut sealing)? {
                    continue;
                }
                if self.take("default") {
                    if !is_interface {
                        return Err("invalid default modifier".into());
                    }
                    if default_method {
                        self.declaration_errors.push((
                            self.words[self.pos - 1].0,
                            DeclarationError::RepeatedModifier,
                        ));
                    }
                    default_method = true;
                    continue;
                }
                let flag = match self.peek() {
                    "public" => PUBLIC,
                    "private" => PRIVATE,
                    "protected" => PROTECTED,
                    "abstract" => ABSTRACT,
                    "static" => STATIC,
                    "synchronized" => SYNCHRONIZED,
                    "native" => NATIVE,
                    "strictfp" => STRICTFP,
                    "transient" => TRANSIENT,
                    "volatile" => VOLATILE,
                    "final" => FINAL,
                    _ => break,
                };
                if flags & flag != 0 {
                    self.declaration_errors
                        .push((self.words[self.pos].0, DeclarationError::RepeatedModifier));
                }
                flags |= flag;
                self.pos += 1;
            }
            if unnamed && self.peek().is_empty() && self.source.eof_ends_modifiers() {
                continue;
            }
            // javac reports uses in declaration annotations after the signature
            // (`deferredLintHandler`).
            let modifiers = declaration_start..self.words[self.pos].0;
            let interface_field = is_interface
                && !class_variables.is_empty()
                && self.skip_type(self.pos).is_some_and(|name| {
                    self.words
                        .get(name + 1)
                        .is_some_and(|&(_, token)| matches!(token, "=" | "," | "[" | "@" | ";"))
                });
            if interface_field {
                flags |= STATIC;
            }
            self.static_boundary = if flags & STATIC != 0 {
                self.generic_owners.len()
            } else {
                enclosing_boundary
            };
            self.parameterized_context = parameterized && flags & STATIC == 0;
            if self.peek() == "{"
                && matches!(flags, 0 | STATIC)
                && !is_interface
                && annotations.parsed.is_empty()
                && annotations.deferred.is_empty()
                && matches!(sealing, Sealing::Open)
            {
                let missing_start = self.checks.enter_issues.len();
                if flags == STATIC {
                    if legacy_inner {
                        self.checks.inner_statics.push((
                            class.name.clone(),
                            declaration_start,
                            InnerStatic::Member,
                        ));
                    }
                    let body = self.initializer_block(true)?;
                    let end = self.words[self.pos - 1].0;
                    static_init.push(Stmt::StaticBlock(declaration_start, end, body).into());
                } else if class.components.is_some() {
                    self.report_syntax_error(
                        self.words[self.pos].0,
                        DeclarationError::RecordInstanceInitializer,
                    );
                    self.initializer_block(false)?;
                } else {
                    let body = self.initializer_block(false)?;
                    class.initializer_blocks.push(InitializerBlock {
                        before_field: class.fields.len(),
                        offset: declaration_start,
                        end: self.words[self.pos - 1].0,
                        body,
                    });
                }
                for issue in &mut self.checks.enter_issues[missing_start..] {
                    issue.phase = missing::Phase::Body;
                }
                continue;
            }
            if self.annotation_declaration()
                || matches!(self.peek(), "class" | "interface" | "enum")
                || self.record_declaration_start()
            {
                let annotation = self.annotation_declaration();
                let (offset, keyword) = self.words[self.pos + usize::from(annotation)];
                if legacy_inner || annotation && class.enclosing.is_some() {
                    let kind = match self.peek() {
                        "enum" => Some(InnerStatic::Enum),
                        "record" => None,
                        _ if annotation => Some(InnerStatic::Annotation {
                            explicit_static: flags & STATIC != 0,
                        }),
                        _ if flags & STATIC != 0 => Some(InnerStatic::ExplicitType),
                        "interface" | "@" if legacy_inner => Some(InnerStatic::Member),
                        _ => None,
                    };
                    if let Some(kind) = kind {
                        self.checks
                            .inner_statics
                            .push((class.name.clone(), offset, kind));
                    }
                }
                if is_interface {
                    flags |= PUBLIC | STATIC;
                }
                if let Some(error) = modifiers::member_type(&mut flags, keyword, default_method)
                    && !(annotation && self.in_local_class)
                {
                    let owner = self.in_local_class.then(|| class.name.clone());
                    self.checks.member_type_errors.push((offset, error, owner));
                }
                let declared_static = flags & STATIC != 0;
                if self.peek() != "class" {
                    flags |= STATIC;
                }
                let imports = self.imports.clone();
                if flags & STATIC != 0 {
                    self.enter_static_header(self.in_local_class);
                }
                self.header_boundary = Some(self.member_header_boundary(enclosing_boundary, flags));
                let mut member = self.type_declaration(
                    declaration_start,
                    Some(&class.name),
                    flags,
                    annotations,
                    sealing,
                )?;
                if let Some(sites) = member.hierarchy_sites.as_deref_mut() {
                    sites.declared_static = declared_static;
                }
                self.generated.push(member);
                self.imports = imports;
                continue;
            }
            if !matches!(sealing, Sealing::Open) {
                return Err("sealed modifier requires a class or interface".into());
            }
            if flags & STATIC != 0 && !interface_field {
                self.type_variables.clear();
            }
            // javac speculatively reads the entire top-level member before parsing the declaration.
            if class.implicitly_declared() && !self.pending_docs.is_empty() {
                compact_member_docs = Some(std::mem::take(&mut self.pending_docs));
            }
            let formals_start = self.pos;
            let deferred = annotations.deferred;
            let mut annotations = annotations.parsed;
            let formals = self.type_parameters(&class.name, true, &mut annotations)?;
            self.resolve_modifier_annotations(&deferred, &mut annotations)?;
            let override_site = annotations
                .iter()
                .find(|a| a.name == "java/lang/Override")
                .and_then(|a| a.offset)
                .and_then(|offset| std::num::NonZeroU32::new((offset as u32).wrapping_add(1)));
            if !formals.is_empty() {
                if class.definition.is_some() {
                    self.declaration_errors.push((
                        self.words[formals_start + 1].0,
                        DeclarationError::AnnotationTypeParameters,
                    ));
                }
            }
            let annotated_after_formals =
                (!formals.is_empty() && self.peek() == "@").then(|| self.words[self.pos].0);
            if annotated_after_formals.is_some() {
                annotations.extend(self.annotations()?);
            }
            let compact = class.components.is_some()
                && identifier(self.peek())
                && match self.words[self.pos + 1].1 {
                    "{" => true,
                    "throws" => self.peek() == simple,
                    _ => false,
                };
            let constructor = compact
                || !is_interface && identifier(self.peek()) && self.words[self.pos + 1].1 == "(";
            let mut return_offset = self.words[self.pos].0;
            let return_start = self.pos;
            let mut identity_site = None;
            let return_validations = self.raw_validations.len();
            let return_annotations_start = annotations.len();
            let return_missing_start = self.checks.enter_issues.len();
            let (ty, name, name_offset) = if constructor {
                // javac parses the name as a type before recognizing the
                // constructor, even when it differs from the class name.
                self.restricted_type_warning(self.pos);
                if !self.check_underscore_identifier() {
                    if restricted_type(self.peek(), self.release).is_some() {
                        self.declaration_errors.push((
                            return_offset,
                            DeclarationError::RestrictedType(self.peek().into(), RestrictedUse::Here),
                        ));
                    } else if self.peek() != simple || class.implicitly_declared() {
                        self.report_syntax_error(
                            return_offset,
                            DeclarationError::MissingReturnType,
                        );
                    } else if let Some(offset) = annotated_after_formals {
                        // javac's `illegal(annosAfterParams.head.pos)`.
                        self.set_error_end(offset);
                        let error = if self.expression_mode {
                            DeclarationError::MissingExpression
                        } else {
                            DeclarationError::IllegalStartOfType
                        };
                        self.report_syntax_error(offset, error);
                    }
                }
                self.pos += 1;
                (Type::Void, "<init>".into(), return_offset)
            } else {
                let type_issues = self.checks.enter_issues.len();
                let ty = if self.take("void") {
                    Type::Void
                } else if class.definition.is_some() {
                    let mut positioned = vec![];
                    let (ty, site) = self.located_bound(&mut positioned, TypeTarget::Declared)?;
                    let dim_start = self.words[self.pos].0;
                    let (dims, _) =
                        self.declared_dimensions(&mut positioned, DimensionMode::Type)?;
                    annotations.extend(positioned);
                    return_offset = if dims == 0 {
                        site.application.unwrap_or(site.offset)
                    } else {
                        dim_start
                    };
                    self.array_type(ty, dims, return_offset)
                } else {
                    let start = self.pos;
                    match self.locate_type_arguments(None, |p| {
                        p.declared_type(&mut annotations, TypeTarget::Declared)
                    }) {
                        Err(err)
                            if self.pos == start
                                && matches!(
                                    self.syntax_error,
                                    Some((_, _, DeclarationError::IllegalStartOfType))
                                ) =>
                        {
                            self.skip_to(RecoveryTarget::Member);
                            if self.words[self.pos].0 != declaration_start
                                && self.recover_syntax_error()
                            {
                                continue;
                            }
                            return Err(err);
                        }
                        parsed => parsed?,
                    }
                };
                // javac takes the `.` of `T.class` into the type; `term3Rest` selects `class`
                // from a primitive or array type with `ident(true)`.
                if self.peek() == "." && self.words[self.pos + 1].1 == "class" {
                    self.pos += 1;
                    let here = self.words[self.pos].0;
                    self.set_error_end(here);
                    let error = DeclarationError::Expected(vec!["<identifier>".into()]);
                    self.report_syntax_error_at(self.previous_end(), here, error);
                    if self.words[self.pos - 2].1 == "]"
                        || primitive_keyword(self.words[self.pos - 2].1)
                    {
                        self.pos += 1;
                    }
                }
                if self.warnings.check_identity && crate::lint::identity::may_require_identity(&ty)
                {
                    identity_site = Some(self.type_tree_position(return_start, self.pos, true));
                }
                self.scoping_annotations(
                    return_start,
                    &ty,
                    &mut annotations[..return_annotations_start],
                    true,
                )?;
                self.annotate_raw_type(
                    return_start,
                    &ty,
                    &annotations[..return_annotations_start],
                    true,
                )?;
                if self.skip_illegal_member() {
                    continue;
                }
                if self.peek() == ";" && ty != Type::Void && formals.is_empty() {
                    self.expected_after_token(DeclarationError::MissingIdentifier);
                    self.pos += 1;
                    continue;
                }
                let name_offset = self.words[self.pos].0;
                let name = match self.name() {
                    Ok(name) => name,
                    Err(err) if !self.recover_syntax_error() => return Err(err),
                    // javac's `ident()` reports the name and continues.
                    Err(_) => error_name(self.pos),
                };
                let issues = &self.checks.enter_issues[type_issues..];
                let ty = if issues
                    .iter()
                    .any(missing::EnterIssue::erroneous_resolved_type)
                    && !issues.iter().any(missing::EnterIssue::unresolved)
                {
                    self.checks.erroneous_declarations = true;
                    Type::erroneous_type(ty)
                } else {
                    ty
                };
                (ty, name, name_offset)
            };
            if self.skip_illegal_member() {
                continue;
            }
            if !constructor && ty == Type::Void && self.peek() != "(" {
                let error = self.expected_here(&["("]);
                if !self.recover_syntax_error() {
                    return Err(error);
                }
                self.skip_to(RecoveryTarget::Member);
                continue;
            }
            // javac's `constructorOrMethodOrFieldDeclaration` takes anything but `(` as a field.
            let field =
                !constructor && self.peek() != "(" && ty != Type::Void && formals.is_empty();
            let modifier_error = if field {
                modifiers::field(&mut flags, is_interface)
            } else if constructor {
                modifiers::constructor(&mut flags, class.flags & ENUM != 0)
            } else {
                None
            };
            if let Some(error) = modifier_error {
                self.declaration_errors.push((name_offset, error));
            }
            if field {
                self.warnings.deferred_type_uses.extend([
                    Deferral::new(modifiers.end..name_offset, declaration_start, 0),
                    Deferral::new(modifiers.clone(), declaration_start, 1),
                ]);
            }
            if is_interface && flags & PRIVATE != 0 && !field {
                self.require_feature("private.intf.methods", self.pos, 9);
            }
            let explicit_strict = self.release < 17 && flags & STRICTFP != 0;
            if flags & STRICTFP != 0 && !field {
                self.strictfp_warning(name_offset);
            }
            if !field
                && class.definition.is_some()
                && (flags & !(PUBLIC | ABSTRACT) != 0 || default_method)
            {
                self.annotation_element_modifiers(name_offset, flags, default_method);
                flags &= PUBLIC | ABSTRACT;
                default_method = false;
            } else if !field && !constructor && class.definition.is_none() {
                if let Some(error) = modifiers::method(
                    &mut flags,
                    is_interface,
                    default_method,
                    class.components.is_some(),
                ) {
                    self.declaration_errors.push((name_offset, error));
                }
            } else if flags & NATIVE != 0 && (field || constructor) {
                self.declaration_errors.push((
                    name_offset,
                    DeclarationError::IllegalModifier("native".into()),
                ));
                flags &= !NATIVE;
            }
            if flags & STRICTFP != 0 {
                flags &= !STRICTFP;
                let error = if flags & ABSTRACT != 0 {
                    Some(DeclarationError::ConflictingModifiers(
                        "abstract", "strictfp",
                    ))
                } else if flags & NATIVE != 0 {
                    Some(DeclarationError::ConflictingModifiers("native", "strictfp"))
                } else if field
                    || constructor
                    || (is_interface && !default_method && flags & (STATIC | PRIVATE) == 0)
                {
                    Some(DeclarationError::IllegalModifier("strictfp".into()))
                } else {
                    None
                };
                if let Some(error) = error {
                    self.declaration_errors.push((name_offset, error));
                }
            }
            if field {
                if default_method {
                    return Err("invalid field modifier".into());
                }
                let written_static = is_interface && flags & STATIC != 0;
                if is_interface {
                    flags |= PUBLIC | STATIC | FINAL;
                    self.static_boundary = self.generic_owners.len();
                    self.parameterized_context = false;
                }
                if !formals.is_empty() {
                    return Err("expected field with a value type".into());
                }
                let invalid_record_field = class.components.is_some() && flags & STATIC == 0;
                let field_start = class.fields.len();
                let mut name = name;
                let type_issues = return_missing_start..self.checks.enter_issues.len();
                let first_name = name_offset;
                if let Some(reads) = &mut self.checks.header_reads {
                    reads
                        .members
                        .entry(class.name.clone())
                        .or_default()
                        .push(declaration_start..name_offset);
                }
                let mut name_offset = name_offset;
                loop {
                    let mut field_annotations = annotations.clone();
                    let dimension_issues = self.checks.enter_issues.len();
                    let (dims, _) = self.declared_dimensions(
                        &mut field_annotations,
                        if name_offset == first_name {
                            DimensionMode::Type
                        } else {
                            DimensionMode::LaterDeclarator
                        },
                    )?;
                    if name_offset == first_name {
                        self.issues_first(type_issues.start, dimension_issues);
                    }
                    let docs =
                        self.save_doc_comments(Some(declaration_start), self.words[self.pos].0);
                    let field_type = self.array_type(ty.clone(), dims, name_offset);
                    if is_interface && self.peek() != "=" {
                        let here = self.words[self.pos].0;
                        self.set_error_end(here);
                        let error = if self.peek().is_empty() {
                            DeclarationError::PrematureEof
                        } else {
                            DeclarationError::Expected(vec!["=".into()])
                        };
                        self.report_syntax_error_at(here, here, error);
                    }
                    let mut initializer = None;
                    if self.take("=") {
                        if written_static && let Some(sites) = &mut class.hierarchy_sites {
                            sites.static_fields.push(name_offset);
                        }
                        let first = self.peek();
                        let missing_start = self.checks.enter_issues.len();
                        self.initializer_depth += 1;
                        let outer = self.initializer_lambda.replace(InitializerContext {
                            is_static: is_interface || flags & STATIC != 0,
                            written_static,
                            outer_lambdas: self.lambda_names.len(),
                            field: Some(name_offset),
                        });
                        let first_group = self.checks.repeated_groups.len();
                        let anchor = Some(self.words[self.pos].0);
                        let lookup = self.lookup;
                        if let Some(body) = lookup.body {
                            // Only constant variables can expose their
                            // initializer to consumers of a signature.
                            let constant = (is_interface || flags & FINAL != 0)
                                && (!field_type.reference() || field_type.declared_name() == Some("java/lang/String"))
                                && first != "new";
                            if !constant {
                                self.lookup = body;
                            }
                        }
                        let expr = self.with_annotation_anchor(anchor, |p| {
                            p.with_annotation_scan(Some(name_offset), |p| {
                                p.located_initializer(&field_type)
                            })
                        });
                        self.lookup = lookup;
                        self.anchor_repeated_groups(first_group, name_offset);
                        self.initializer_lambda = outer;
                        self.initializer_depth -= 1;
                        let mut expr = expr?;
                        if matches!(
                            expr.expr,
                            Expr::MethodReference(..) | Expr::ArrayConstructor(..)
                        ) && self.checks.enter_issues[type_issues.clone()]
                            .iter()
                            .any(|i| i.erroneous_type())
                        {
                            self.checks.enter_issues.truncate(missing_start);
                            expr.expr = Expr::erroneous(name_offset);
                        }
                        for issue in &mut self.checks.enter_issues[missing_start..] {
                            issue.phase = missing::Phase::Body;
                        }
                        if self.warnings.serial
                            && name == "serialPersistentFields"
                            && first == "null"
                            && matches!(expr.expr, Expr::Null)
                        {
                            self.warnings
                                .serial_fields
                                .push(crate::lint::serial::FieldSite {
                                    field: name_offset,
                                    null: expr.offset.unwrap(),
                                });
                        }
                        if flags & STATIC == 0 {
                            initializer = Some(Box::new(expr));
                        } else {
                            static_init
                                .push(Stmt::InitStatic(class.fields.len(), expr).at(name_offset));
                        }
                    }
                    self.attach_doc_comments(docs, name_offset);
                    if let Some(offset) = identity_site {
                        self.warnings.identity_declaration(
                            &field_type,
                            offset,
                            self.words[self.pos].0,
                            declaration_start,
                        );
                    }
                    if !invalid_record_field && !fields.insert(name.clone()) {
                        self.duplicate_field(name_offset, &name, &mut class);
                    }
                    self.warnings.scope(
                        &field_annotations,
                        declaration_start..self.words[self.pos].0,
                    );
                    if flags & STATIC != 0 {
                        for site in self.checks.annotations.iter_mut().rev() {
                            if site.offset < declaration_start {
                                break;
                            }
                            if !site.nested && !site.in_body && site.offset < name_offset {
                                site.static_field = true;
                            }
                        }
                    }
                    self.slot_signature_refs(declaration_start, |offset| {
                        (offset < name_offset).then_some(1)
                    });
                    if legacy_inner && flags & STATIC != 0 {
                        self.checks.inner_statics.push((
                            class.name.clone(),
                            name_offset,
                            InnerStatic::Field(class.fields.len()),
                        ));
                    }
                    if initializer.is_some()
                        && flags & STATIC == 0
                        && let Some(sites) = &mut class.hierarchy_sites
                    {
                        sites.initialized_fields.push((name_offset, declaration_start));
                    }
                    class.fields.push(Field {
                        deprecated: self.deprecated(
                            declaration_start,
                            &field_annotations,
                            name_offset,
                            name_offset,
                        ),
                        offset: Some(name_offset),
                        binary_signature: None,
                        initializer,
                        annotations: field_annotations.into(),
                        name,
                        ty: field_type,
                        flags,
                        constant: Default::default(),
                    });
                    if let Some(sites) = &mut self.checks.coverage_sites {
                        let (at, token) = self.words[self.pos];
                        let site = unicode::CoverageSite {
                            start: declaration_start,
                            end: at + token.len(),
                            flags: 1,
                        };
                        sites.statements.insert(name_offset, site);
                    }
                    if !self.take(",") {
                        if !self.take(";") {
                            if self.peek().is_empty() {
                                return Err(self.expected(&[";"]));
                            }
                            self.set_error_end(self.words[self.pos].0);
                            self.report_syntax_error(
                                self.previous_end(),
                                DeclarationError::MissingSemicolon,
                            );
                            self.skip_to(RecoveryTarget::Member);
                        }
                        break;
                    }
                    name_offset = self.words[self.pos].0;
                    self.copy_type_arguments(first_name, name_offset);
                    name = if self.release >= 22 && self.take("_") {
                        self.declaration_errors
                            .push((name_offset, DeclarationError::UnderscoreAsIdentifier(true)));
                        "_".into()
                    } else {
                        match self.name() {
                            Ok(name) => name,
                            Err(_) if self.recover_syntax_error() => error_name(self.pos),
                            Err(err) => return Err(err),
                        }
                    };
                }
                if invalid_record_field {
                    class.fields.truncate(field_start);
                    self.report_syntax_error(first_name, DeclarationError::RecordInstanceField);
                }
                continue;
            }
            if legacy_inner && flags & STATIC != 0 {
                self.checks.inner_statics.push((
                    class.name.clone(),
                    name_offset,
                    InnerStatic::Member,
                ));
            }
            if flags & (TRANSIENT | VOLATILE) != 0 {
                return Err("field modifier on method".into());
            }
            let return_missing = self.checks.enter_issues.len() - return_missing_start;
            let mut vararg_site = None;
            if compact {
                self.duplicate_compact_parameters(&class.name);
            }
            let mut params = if compact {
                let components = class.components.as_ref().unwrap();
                if components.last().is_some_and(|c| c.varargs) {
                    flags |= VARARGS;
                    vararg_site = components.first().map(|c| c.type_offset);
                }
                records::parameters(components)
            } else {
                if self.peek() != "(" {
                    // javac's `constructorOrMethodOrFieldDeclaration` expects `(` after a void or
                    // generic member and skips ahead.
                    if self.peek().is_empty() {
                        return Err(self.expected_here(&["("]));
                    }
                    let here = self.words[self.pos].0;
                    self.set_error_end(here);
                    self.report_syntax_error_at(
                        here,
                        here,
                        DeclarationError::Expected(vec!["(".into()]),
                    );
                    self.skip_to(RecoveryTarget::Member);
                    continue;
                }
                self.pos += 1;
                vec![]
            };
            let mut final_params = Names::default();
            let mut parameter_annotations = if compact {
                records::parameter_annotations(class.components.as_ref().unwrap())
            } else {
                vec![]
            };
            let mut receiver_annotations = None;
            let mut parameter_semicolon = None;
            let mut receiver_range = None;
            let mut annotation_param_site = None;
            let mut first_parameter = None;
            let mut parameter_names = Vec::new();
            let parameter_validations = self.raw_validations.len();
            let parameter_deferrals = self.warnings.deferred_type_uses.len();
            let parameters_open = self.words[self.pos - 1].0;
            if !compact && !self.take(")") {
                loop {
                    let parameter_start = self.words[self.pos].0;
                    let (mut modifiers, is_final) = self.optional_final()?;
                    let mut positioned = vec![];
                    let type_start = self.pos;
                    // Report the type before parameter annotations. Set the anchor after `throws`.
                    self.warnings.deferred_type_uses.push(Deferral::new(
                        parameter_start..self.words[type_start].0,
                        0,
                        2 * parameter_start + 1,
                    ));
                    let issues_before = self.checks.enter_issues.len();
                    let parameter_issues = self.declaration_errors.len();
                    let void_parameter = self.take_void_parameter(name_offset);
                    let parameter = if void_parameter {
                        Type::Void
                    } else {
                        match self.locate_type_arguments(
                            Some(TypeUseSite::Parameter(name_offset, params.len())),
                            |p| p.declared_prefix(&mut positioned),
                        ) {
                            Ok(ty) => ty,
                            // javac's `methodDeclaratorRest` skips to the body after an illegal
                            // parameter type.
                            Err(_)
                                if self.pos == type_start
                                    && matches!(
                                        self.syntax_error,
                                        Some((_, _, DeclarationError::IllegalStartOfType))
                                    )
                                    && self.recover_syntax_error() =>
                            {
                                self.skip_to(RecoveryTarget::MethodBody);
                                if self.peek() != "{" {
                                    continue 'members;
                                }
                                break;
                            }
                            Err(error) => return Err(error),
                        }
                    };
                    self.scoping_annotations(type_start, &parameter, &mut modifiers, true)?;
                    self.annotate_raw_type(type_start, &parameter, &modifiers, true)?;
                    let issues = &self.checks.enter_issues[issues_before..];
                    let parameter = if issues
                        .iter()
                        .any(missing::EnterIssue::erroneous_resolved_type)
                        && !issues.iter().any(missing::EnterIssue::unresolved)
                    {
                        self.checks.erroneous_declarations = true;
                        Type::erroneous_type(parameter)
                    } else {
                        parameter
                    };
                    let (dims, varargs) = if void_parameter && self.peek() != "..." {
                        (0, false)
                    } else {
                        self.declared_dimensions(&mut positioned, DimensionMode::Varargs)?
                    };
                    let param_site = self.words[self.pos].0;
                    if self.warnings.check_identity
                        && crate::lint::identity::may_require_identity(&parameter)
                    {
                        let site = self.type_tree_position(type_start, self.pos, true);
                        self.warnings
                            .identity_declaration(&parameter, site, site, parameter_start);
                    }
                    self.warnings.deferred_type_uses.push(Deferral::new(
                        self.words[type_start].0..param_site,
                        0,
                        2 * parameter_start,
                    ));
                    if class.definition.is_some() && params.is_empty() {
                        annotation_param_site = Some(param_site);
                    }
                    let this_at = self.receiver_this(self.pos);
                    let qualified = this_at.is_some_and(|at| at > self.pos);
                    if (qualified || self.peek() == "this")
                        && (!params.is_empty() || receiver_annotations.is_some())
                    {
                        if !params.is_empty() {
                            receiver_range = Some(parameter_start..param_site);
                        }
                        // javac accepts a receiver only as the first parameter. Elsewhere it treats
                        // `this` as a name.
                        self.pos = this_at.unwrap_or(self.pos);
                        self.declaration_errors
                            .push((self.words[self.pos].0, DeclarationError::ThisAsIdentifier));
                        self.pos += 1;
                        while self.peek() == "[" && self.words[self.pos + 1].1 == "]" {
                            self.pos += 2;
                        }
                        if self.take(")") {
                            break;
                        }
                        self.need(",")?;
                        continue;
                    }
                    if qualified || self.peek() == "this" {
                        if receiver_annotations.is_some() || dims != 0 {
                            return Err("invalid receiver parameter".into());
                        }
                        if is_final {
                            self.declaration_errors.push((
                                param_site,
                                DeclarationError::IllegalModifier("final".into()),
                            ));
                        }
                        if flags & STATIC != 0 {
                            self.declaration_errors
                                .push((param_site, DeclarationError::StaticReceiver));
                        }
                        let resolved = !self.checks.enter_issues[issues_before..]
                            .iter()
                            .any(|i| i.erroneous_type());
                        self.check_receiver(
                            &class,
                            constructor,
                            &parameter,
                            &formals,
                            type_start,
                            resolved,
                        )?;
                        if !modifiers.is_empty() {
                            let first = self.words[type_start].1;
                            let binary = self.qualified(first)?;
                            let depth = self.inner_type_depth(&binary)?;
                            for annotation in &mut modifiers {
                                annotation.type_use = Some(TypeUse {
                                    target: TypeTarget::Receiver,
                                    path: vec![[1, 0]; depth],
                                });
                            }
                        }
                        for a in &mut positioned {
                            a.type_use.as_mut().unwrap().target = TypeTarget::Receiver;
                        }
                        modifiers.extend(positioned);
                        receiver_annotations = Some(modifiers);
                        if self.take(")") {
                            break;
                        }
                        self.need(",")?;
                        continue;
                    }
                    first_parameter.get_or_insert(param_site);
                    let method_name = &name;
                    parameter_names.push(self.words[self.pos].0);
                    let missing_name = void_parameter && matches!(self.peek(), "[" | "@");
                    let mut recovered_name = false;
                    let mut name = if missing_name {
                        self.report_syntax_error(
                            self.previous_end(),
                            DeclarationError::MissingIdentifier,
                        );
                        error_name(self.pos)
                    } else {
                        match self.name() {
                            Ok(name) => name,
                            // javac's `ident()` reports the name and continues.
                            Err(_) if self.recover_syntax_error() => {
                                recovered_name = true;
                                error_name(self.pos)
                            }
                            Err(err) => return Err(err),
                        }
                    };
                    // The first parameter can be a receiver. A qualified name without `this` is an
                    // error.
                    let dotted = params.is_empty() && self.peek() == ".";
                    while params.is_empty()
                        && self.peek() == "."
                        && identifier(self.words[self.pos + 1].1)
                    {
                        self.pos += 1;
                        name = self.name()?;
                    }
                    if dotted {
                        let error = if varargs {
                            DeclarationError::VarargsAndReceiver
                        } else if self.peek() == "[" {
                            DeclarationError::ArrayAndReceiver
                        } else {
                            DeclarationError::WrongReceiver
                        };
                        self.declaration_errors
                            .push((self.words[self.pos].0, error));
                        while self.peek() == "[" && self.words[self.pos + 1].1 == "]" {
                            self.pos += 2;
                        }
                    }
                    self.warnings.check_deprecated_annotation(
                        &modifiers,
                        self.words[self.pos - 1].0,
                        "variable",
                    );
                    if let Some((_, previous)) =
                        params.iter().rev().find(|(prior, _)| prior == &name)
                    {
                        self.duplicate_variable(
                            param_site,
                            &name,
                            &class.name,
                            Some((method_name, previous)),
                        );
                    }
                    if is_final {
                        final_params.insert(name.clone());
                    }
                    let dimension_issues = self.declaration_errors.len();
                    let declarator_issues = self.checks.enter_issues.len();
                    let after_name = self.parameter_dimensions(&mut positioned, varargs, false)?;
                    self.issues_first(issues_before, declarator_issues);
                    if void_parameter
                        && self.declaration_errors[dimension_issues..]
                            .iter()
                            .any(|(_, e)| matches!(e, DeclarationError::IllegalStartOfType))
                    {
                        self.declaration_errors.remove(parameter_issues);
                    }
                    modifiers.extend(positioned);
                    self.warnings
                        .scope(&modifiers, parameter_start..self.words[self.pos].0);
                    parameter_annotations.push(modifiers);
                    params.push((
                        name,
                        self.array_type(parameter, dims + after_name, param_site),
                    ));
                    if varargs {
                        if self.peek() == "," {
                            self.declaration_errors
                                .push((param_site, DeclarationError::VarargsNotLast));
                        } else {
                            flags |= VARARGS;
                            vararg_site = first_parameter;
                        }
                    }
                    if (missing_name || recovered_name) && !matches!(self.peek(), "," | ")") {
                        self.report_syntax_error(
                            self.previous_end(),
                            DeclarationError::ParameterDelimiter,
                        );
                        self.skip_to(RecoveryTarget::MethodBody);
                        if self.peek() != "{" {
                            continue 'members;
                        }
                        break;
                    }
                    if !matches!(self.peek(), "," | ")")
                        && self.words.get(self.pos + 1).is_some_and(|w| w.1 == ")")
                    {
                        self.expected_after_token(DeclarationError::ParameterDelimiter);
                        parameter_semicolon = (self.peek() == ";").then(|| self.words[self.pos].0);
                        self.pos += 1;
                        if parameter_semicolon.is_some() {
                            self.report_syntax_error(
                                self.words[self.pos].0,
                                DeclarationError::MissingType,
                            );
                        }
                    }
                    if self.take(")") {
                        break;
                    }
                    self.need(",")?;
                    if self.peek() == ")" {
                        self.declaration_errors
                            .push((self.words[self.pos].0, DeclarationError::MissingType));
                        self.pos += 1;
                        break;
                    }
                }
            }
            self.checks.enter_issues[return_missing_start..].rotate_left(return_missing);
            if let Some(site) = annotation_param_site {
                self.declaration_errors
                    .push((site, DeclarationError::AnnotationParameters));
            }
            if ty == Type::Void && matches!(self.peek(), "[" | "@") {
                let expected = if self.source.compiler_release >= 24 {
                    vec!["{".into(), ";".into()]
                } else {
                    vec![";".into()]
                };
                self.report_syntax_error(self.previous_end(), DeclarationError::Expected(expected));
                self.skip_to(RecoveryTarget::MethodBody);
                if self.peek() != "{" {
                    continue;
                }
            }
            let ty = if matches!(self.peek(), "[" | "@") && ty != Type::Void {
                return_offset = self.words[self.pos].0;
                let mut positioned = annotations.split_off(return_annotations_start);
                let (dims, _) = self.declared_dimensions(&mut positioned, DimensionMode::Type)?;
                annotations.extend(positioned);
                self.array_type(ty, dims, name_offset)
            } else {
                ty
            };
            if let Some(offset) = identity_site {
                self.warnings.identity_declaration(
                    &ty,
                    offset,
                    self.words[self.pos].0,
                    declaration_start,
                );
            }
            if let Some(receiver) = receiver_annotations {
                annotations.extend(receiver);
            }
            let mut exceptions = vec![];
            let mut throws = vec![];
            let mut thrown_signature = String::new();
            let mut generic_throws = false;
            let parameter_count = self.raw_validations.len() - parameter_validations;
            if return_validations < parameter_validations && parameter_count != 0 {
                self.raw_validations[return_validations..].rotate_right(parameter_count);
                self.order_raw_validations(return_validations);
            }
            let mut depth = 0usize;
            let formals_end = (formals_start..return_start)
                .find(|&i| {
                    match self.words[i].1 {
                        "<" => depth += 1,
                        ">" => depth = depth.saturating_sub(1),
                        ">>" => depth = depth.saturating_sub(2),
                        ">>>" => depth = depth.saturating_sub(3),
                        _ => return false,
                    }
                    depth == 0
                })
                .map_or(self.words[formals_start].0, |i| self.words[i].0);
            self.queue_method_annotations(
                declaration_start,
                self.words[formals_start].0..formals_end,
                parameters_open..self.words[self.pos - 1].0,
            );
            let mut parameters_end = None;
            if compact && self.peek() == "throws" {
                self.report_syntax_error(
                    self.words[self.pos].0,
                    DeclarationError::CompactConstructorThrows(simple.to_string()),
                );
            }
            if self.take("throws") {
                let before_throws = self.words[self.pos - 1].0;
                parameters_end = Some(before_throws);
                loop {
                    let index = u16::try_from(exceptions.len())
                        .map_err(|_| "too many declared exceptions")?;
                    let target = TypeTarget::Throws(index);
                    let name_end = self.annotated_name_end(self.end_of_name());
                    if identifier(self.peek()) && self.words[name_end].1 == "<" {
                        // javac's `qualidentList` takes no type arguments.
                        self.pos = name_end;
                        break;
                    }
                    self.allow_restricted_type = self.peek() == "yield";
                    self.restricted_names = RestrictedNames::Unchecked;
                    let type_start = self.pos;
                    let exception = if index == 0 && class.definition.is_some() {
                        let (exception, site) = self.located_bound(&mut annotations, target)?;
                        self.declaration_errors
                            .push((site.offset, DeclarationError::AnnotationThrows));
                        exception
                    } else {
                        self.declared_type(&mut annotations, target)?
                    };
                    throws.push(self.type_tree_position(type_start, self.pos, false));
                    thrown_signature.push('^');
                    thrown_signature.push_str(&exception.signature());
                    match exception {
                        Type::Variable(_, bound) => {
                            generic_throws = true;
                            exceptions.push(
                                bound
                                    .class_name()
                                    .ok_or("invalid exception bound")?
                                    .into_owned(),
                            );
                        }
                        Type::Object(name) => exceptions.push(name.to_string()),
                        _ => return Err("invalid exception type".into()),
                    }
                    if !self.take(",") {
                        break;
                    }
                }
            }
            let docs = self.save_doc_comments(Some(declaration_start), self.words[self.pos].0);
            let header_end = self.words[self.pos].0;
            for deferral in &mut self.warnings.deferred_type_uses[parameter_deferrals..] {
                deferral.set_anchor(header_end);
            }
            // Report method signature and annotations before checking overrides at the name, then
            // report parameters.
            let parameters_end = parameters_end.unwrap_or(header_end);
            if let Some(reads) = &mut self.checks.header_reads {
                let return_start = self.words[return_start].0;
                let members = if constructor && class.components.is_some() {
                    &mut reads.components
                } else {
                    &mut reads.members
                };
                let parts = members.entry(class.name.clone()).or_default();
                parts.push(declaration_start..return_start);
                let param_start = receiver_range.as_ref().map_or(name_offset, |r| r.end);
                parts.push(param_start..parameters_end);
                parts.push(return_start..name_offset);
                parts.extend(receiver_range);
                parts.push(parameters_end..header_end);
            }
            self.warnings.deferred_type_uses.extend([
                Deferral::new(name_offset..parameters_end, header_end, 0),
                Deferral::new(modifiers.end..name_offset, declaration_start, 0),
                Deferral::new(parameters_end..header_end, declaration_start, 0),
                Deferral::new(modifiers, declaration_start, 1),
            ]);
            if is_interface {
                if flags & PRIVATE == 0 {
                    flags |= PUBLIC;
                }
                if !default_method && flags & (STATIC | PRIVATE) == 0 {
                    flags |= ABSTRACT;
                }
            }
            if let Some(def) = &mut class.definition {
                if default_method || flags & !VARARGS != (PUBLIC | ABSTRACT) {
                    return Err(format!("invalid annotation element {name}"));
                }
                let start = self.words[self.pos].0;
                def.elements.insert(
                    name.clone(),
                    self.annotation_element(&ty, return_offset, name_offset)?,
                );
                if self.source.preview && start < self.words[self.pos].0 {
                    self.warnings.deferred_type_uses.push(Deferral::new(
                        start..self.words[self.pos].0, declaration_start, 0,
                    ));
                }
            }
            let default_value = class.definition.is_none() && self.take("default");
            if default_value {
                self.annotation_value_at(&mut 0, false)?;
                if self.peek() != ";" {
                    self.need(";")?;
                }
            }
            let body_start = parameter_semicolon.unwrap_or(self.words[self.pos].0);
            let conflicting_abstract = flags & ABSTRACT != 0
                && (flags & PRIVATE != 0
                    || default_method
                    || !is_interface && flags & (STATIC | FINAL | NATIVE | SYNCHRONIZED) != 0);
            if conflicting_abstract && self.peek() == "{" {
                flags &= !ABSTRACT;
            }
            let mut record_delegates = false;
            let mut deferred = false;
            // javac's `methodDeclaratorRest` without a body: `accept(SEMI)`, then a body after
            // skipping ahead.
            let mut missing_body = false;
            if parameter_semicolon.is_none()
                && flags & (NATIVE | ABSTRACT) == 0
                && !matches!(self.peek(), "{" | ";" | "")
                && !(compact && class.components.is_some())
            {
                let here = self.words[self.pos].0;
                self.set_error_end(here);
                self.report_syntax_error_at(
                    self.previous_end(),
                    here,
                    DeclarationError::MissingSemicolon,
                );
                self.skip_to(RecoveryTarget::MethodBody);
                missing_body = self.peek() != "{";
            }
            if !params.is_empty() {
                let names: std::rc::Rc<[String]> =
                    params.iter().map(|(name, _)| name.clone()).collect();
                for site in self.checks.annotations.iter_mut().rev() {
                    if site.offset < declaration_start {
                        break;
                    }
                    if !site.nested && !site.in_body {
                        site.parameters = Some(names.clone());
                    }
                }
            }
            let mut body = if parameter_semicolon.is_some() {
                vec![]
            } else if flags & (NATIVE | ABSTRACT) != 0 && self.peek() != "{" {
                self.need(";")?;
                vec![]
            } else if missing_body || self.take(";") {
                vec![]
            } else {
                let descriptor = format!(
                    "({}){}",
                    params
                        .iter()
                        .map(|(_, t)| t.descriptor())
                        .collect::<String>(),
                    ty.descriptor()
                );
                let previous = self.enclosing_method.replace((name.clone(), descriptor));
                let outer_names = self.body_names.len();
                self.body_names
                    .extend(params.iter().map(|(name, _)| name.clone()));
                let initializer = self.initializer_lambda.take();
                self.strict_context = class_strict || explicit_strict;
                let body = if constructor && class.components.is_some() {
                    let (body, delegates) = self.record_constructor_body()?;
                    record_delegates = delegates;
                    body
                } else if let Some(end) = self.deferrable_body(constructor && (is_enum || self.source.eager_constructors)) {
                    let scope = body_scope.get_or_insert_with(|| {
                        Rc::new(BodyScope {
                            package: self.package.clone(),
                            imports: self.imports.clone(),
                            generic_owners: self.generic_owners.clone(),
                            inner_depths: self.inner_depths.clone(),
                            class_order: self.class_order.clone(),
                        })
                    });
                    self.checks.deferred_bodies.push(DeferredBody {
                        scope: scope.clone(),
                        before: self.words[self.pos - 1].0,
                        offset: self.words[self.pos].0,
                        end: self.words[end - 1].0 + 1,
                        tokens: end - self.pos,
                        type_variables: self.type_variables.clone(),
                        static_boundary: self.static_boundary,
                        strict_context: self.strict_context,
                        parameterized_context: self.parameterized_context,
                        classes_entered: self.classes_entered,
                    });
                    self.skip_body_docs(end);
                    self.pos = end;
                    deferred = true;
                    vec![]
                } else {
                    self.member_block()?
                };
                self.strict_context = class_strict;
                self.enclosing_method = previous;
                self.body_names.truncate(outer_names);
                self.initializer_lambda = initializer;
                body
            };
            self.attach_doc_comments(docs, name_offset);
            if explicit_strict && flags & ABSTRACT == 0 {
                flags |= STRICTFP;
            }
            if compact {
                let assignments = records::assignments(params.iter().map(|(name, _)| name));
                body.extend(assignments.into_iter().map(|mut statement| {
                    statement.offset = Some(name_offset);
                    statement
                }));
            }
            let generic = generic_throws
                || !formals.is_empty()
                || !ty.signature_is_descriptor()
                || params.iter().any(|(_, t)| !t.signature_is_descriptor());
            let binary_signature = generic.then(|| {
                let mut sig = formals;
                sig.push('(');
                for (_, t) in &params {
                    t.push_signature(&mut sig);
                }
                sig.push(')');
                ty.push_signature(&mut sig);
                if generic_throws {
                    sig.push_str(&thrown_signature);
                }
                sig
            });
            self.warnings
                .scope(&annotations, declaration_start..self.words[self.pos].0);
            if let Some(offset) = vararg_site
                && let Some((_, Type::Array(element, _))) = params.last()
                && !element.reifiable()
                && !annotations
                    .iter()
                    .any(|a| a.name == "java/lang/SafeVarargs")
            {
                self.warnings.events.push(crate::lint::Warning {
                    offset,
                    kind: crate::lint::WarningKind::Varargs(
                        (**element).clone(), name_offset,
                        crate::lint::WarningScopes::declaration(&class.name, name_offset),
                    ),
                });
            }
            params.shrink_to_fit();
            parameter_annotations.shrink_to_fit();
            class.methods.push(Method {
                deprecated: self.deprecated(
                    declaration_start,
                    &annotations,
                    name_offset,
                    name_offset,
                ),
                binary_metadata: None,
                source_span: Some(Box::new(MethodSpan {
                    compact_constructor: compact,
                    record_delegates,
                    start: declaration_start,
                    first_parameter,
                    parameters: parameter_names.into(),
                    name: name_offset,
                    body: body_start,
                    end: parameter_semicolon.unwrap_or(self.words[self.pos - 1].0),
                    default_value,
                    throws: throws.into(),
                })),
                parameter_annotations: parameter_annotations.into(),
                annotations: annotations.into(),
                binary_signature: binary_signature.map(Into::into),
                override_site,
                exceptions: exceptions.into(),
                name,
                flags,
                params,
                final_params,
                ret: ty,
                body: if deferred {
                    Body::deferred()
                } else {
                    body.into()
                },
            });
        }
        if class.components.is_some() {
            self.duplicate_accessors(&class);
            if records::lower(&mut class, &mut static_init)?
                && let Some(component) = class.components.as_ref().unwrap().last()
                && component.varargs
                && let Type::Array(element, _) = &component.ty
                && !element.reifiable()
                && let Some(sites) = &class.hierarchy_sites
            {
                // javac's Check.checkVarargsMethodDecl for the implicit canonical constructor.
                self.warnings.events.push(crate::lint::Warning {
                    offset: sites.declaration,
                    kind: crate::lint::WarningKind::Varargs(
                        (**element).clone(), sites.declaration,
                        crate::lint::WarningScopes::declaration(&class.name, sites.declaration),
                    ),
                });
            }
        } else if !is_interface && !class.methods.iter().any(|m| m.name == "<init>") {
            class.methods.insert(
                0,
                Method {
                    deprecated: false,
                    binary_metadata: None,
                    source_span: None,
                    parameter_annotations: Default::default(),
                    annotations: Default::default(),
                    binary_signature: None,
                    override_site: None,
                    exceptions: Default::default(),
                    name: "<init>".into(),
                    flags: if is_enum || class.flags & ENUM != 0 {
                        PRIVATE
                    } else {
                        class.flags & (PUBLIC | PROTECTED | PRIVATE)
                    },
                    final_params: Names::default(),
                    params: vec![],
                    ret: Type::Void,
                    body: vec![].into(),
                },
            );
        }
        if is_enum {
            for m in class.methods.iter_mut().filter(|m| m.name == "<init>") {
                let visible = m.flags & (PUBLIC | PROTECTED);
                if visible != 0
                    && let Some(span) = m.source_span.as_deref()
                {
                    let modifier = if visible & PUBLIC != 0 {
                        "public"
                    } else {
                        "protected"
                    };
                    self.declaration_errors.push((
                        span.name,
                        DeclarationError::IllegalModifier(modifier.into()),
                    ));
                    m.flags &= !visible;
                }
            }
            enums::lower(&mut class, enum_body.constants, &mut static_init)?;
        }
        let asserts = std::mem::replace(&mut self.has_assertion, enclosing_assertion);
        if asserts && is_interface {
            static_init.insert(0, Stmt::AssertionStatus.at(class_start));
        } else if asserts {
            let top = self
                .imports
                .lexical_owners
                .first()
                .ok_or("missing assertion host")?;
            let enabled = Expr::Call(
                Some(Box::new(Expr::ClassLiteral(
                    Type::Object(top.clone().into()),
                    None,
                ))),
                "desiredAssertionStatus".into(),
                vec![],
                None,
                None,
            );
            class.fields.push(Field {
                offset: None,
                binary_signature: None,
                name: ASSERTIONS_DISABLED.into(),
                ty: Type::Boolean,
                flags: STATIC | FINAL | 0x1000,
                initializer: None,
                annotations: Default::default(),
                deprecated: false,
                constant: Default::default(),
            });
            static_init.insert(
                0,
                Stmt::InitStatic(
                    class.fields.len() - 1,
                    LocatedExpr::synthetic(Expr::Unary(
                        UnaryOp::Not,
                        Box::new(enabled),
                        OperatorSite::default(),
                    )),
                )
                .into(),
            );
        }
        if !static_init.is_empty()
            || class
                .fields
                .iter()
                .any(|f| f.flags & (STATIC | FINAL) == STATIC | FINAL)
        {
            class.methods.push(Method {
                deprecated: false,
                binary_metadata: None,
                source_span: None,
                parameter_annotations: Default::default(),
                annotations: Default::default(),
                binary_signature: None,
                override_site: None,
                exceptions: Default::default(),
                name: "<clinit>".into(),
                flags: STATIC,
                final_params: Names::default(),
                params: vec![],
                ret: Type::Void,
                body: static_init.into(),
            });
        }
        if class_strict {
            for method in &mut class.methods {
                // javac's Lower adds `$values` after MemberEnter set the class's strictfp.
                let lowered = method.flags & 0x1000 != 0 && method.name.starts_with("$values");
                if method.flags & ABSTRACT == 0 && !lowered {
                    method.flags |= STRICTFP;
                }
            }
        }
        self.strict_context = enclosing_strict;
        self.parameterized_context = enclosing_context;
        if let Some(sites) = &mut class.hierarchy_sites {
            sites.end = self.words[self.pos - 1].0;
        }
        let end = self.words[self.pos - 1].0;
        self.validate_type_annotations(first_use, class_depth, class_start, end);
        self.warnings
            .scope(&class.annotations, class_start..self.words[self.pos].0);
        self.generic_owners.pop();
        self.inner_depths.pop();
        self.class_order.pop();
        self.static_boundary = enclosing_boundary;
        Ok(class)
    }
    fn anchor_repeated_groups(&mut self, first: usize, pos: usize) {
        for group in &mut self.checks.repeated_groups[first..] {
            group.body_anchor.get_or_insert(pos);
        }
    }

    /// End of the current method body if it can be parsed later without affecting anything outside
    /// it. Classes affect naming and numbering, and annotations and `assert` also prevent deferral.
    /// This token-based estimate is checked by `Source::parse_bodies`.
    fn deferrable_body(&self, eager: bool) -> Option<usize> {
        self.deferrable_block(eager).filter(|&end| self.body_without_docs(end))
    }

    fn deferrable_block(&self, eager: bool) -> Option<usize> {
        if !self.source.defer_bodies
            || eager
            || self.in_local_class
            || self.block_depth != 0
            || self.initializer_depth != 0
            || !self.lambda_names.is_empty()
            || self.peek() != "{"
        {
            return None;
        }
        if let Some(end) = self.source.words.deferrable_block(self.pos) {
            return end;
        }
        let words = self.words;
        let mut depth = 0usize;
        let mut i = self.pos;
        loop {
            match words[i].1 {
                "{" => depth += 1,
                "}" => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(i + 1);
                    }
                }
                // `&` may introduce an intersection cast checked with the declarations.
                "" | "@" | "_" | "&" | "assert" | "interface" | "enum" | "record" => return None,
                "class" if words[i - 1].1 != "." => return None,
                ")" if words::grouped_qualifier(&words, i) => return None,
                "new" if words::anonymous_class(&words, i) => return None,
                _ => {}
            }
            i += 1;
        }
    }

    pub(in crate::syntax) fn member_block(&mut self) -> Result<Vec<Statement>> {
        let start = self.words[self.pos].0;
        let first = self.checks.repeated_groups.len();
        // javac's `TypeAnnotate` scans the body before attributing it.
        let lookup = self.lookup;
        self.lookup = lookup.body.unwrap_or(lookup);
        let body = self.with_annotation_anchor(Some(start), |p| {
            p.with_annotation_scan(Some(start + 1), Self::block)
        });
        self.lookup = lookup;
        let body = body?;
        self.anchor_repeated_groups(first, start);
        Ok(body)
    }

    fn record_constructor_body(&mut self) -> Result<(Vec<Statement>, bool)> {
        let outer = self.record_constructor.replace(RecordConstructor {
            class_depth: self.class_order.len(),
            lambda_depth: self.lambda_names.len(),
            first_is_this: None,
        });
        let body = self.member_block();
        let record = std::mem::replace(&mut self.record_constructor, outer).unwrap();
        let body = body?;
        let delegates = if self.source.compiler_release >= 22 {
            record.first_is_this == Some(true)
        } else {
            matches!(body.first().map(|s| &s.kind), Some(Stmt::This(_)))
        };
        Ok((body, delegates))
    }

    fn initializer_block(&mut self, is_static: bool) -> Result<Vec<Statement>> {
        let outer = self.initializer_lambda.replace(InitializerContext {
            is_static,
            written_static: false,
            outer_lambdas: self.lambda_names.len(),
            field: None,
        });
        let body = self.member_block()?;
        self.initializer_lambda = outer;
        Ok(body)
    }

    /// Before javac 24, classes in initializer lambdas were associated with `<clinit>` or the last
    /// constructor.
    pub(super) fn enclosing_member(&self) -> Option<(String, String)> {
        self.enclosing_method.clone().or_else(|| {
            let init = self.initializer_lambda?;
            if self.source.compiler_release >= 24 || (self.in_local_class && init.field.is_some()) {
                return None;
            }
            (self.lambda_names.len() > init.outer_lambdas).then(|| {
                if init.is_static {
                    ("<clinit>".into(), "()V".into())
                } else {
                    ("<init>".into(), String::new())
                }
            })
        })
    }

    pub(super) fn with_annotation_anchor<T>(
        &mut self,
        anchor: Option<usize>,
        parse: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        let previous = std::mem::replace(&mut self.annotation_anchor, anchor);
        let result = parse(self);
        self.annotation_anchor = previous;
        result
    }

    pub(in crate::syntax) fn with_annotation_scan<T>(
        &mut self,
        anchor: Option<usize>,
        parse: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        let previous = std::mem::replace(&mut self.annotation_scan, anchor);
        let result = parse(self);
        self.annotation_scan = previous;
        result
    }

    pub(in crate::syntax) fn expression_annotations(
        &mut self,
        annotations: &[Annotation],
        site: usize,
        dimensions: usize,
    ) {
        if let Some(scope) = self.annotation_scan {
            self.warnings
                .expression_annotations(annotations, scope, site, dimensions);
        }
    }
}
