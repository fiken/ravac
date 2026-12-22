//! Declarations: compilation units, type headers and anonymous class bodies.

use super::*;

impl<'a> Parser<'a> {
    pub(in crate::syntax) fn compilation_unit(&mut self, mut prelude: Option<ImportPrelude>) -> Result<Vec<Class>> {
        let mut result = vec![];
        let annotated_package = loop {
            match self.imports_or_prelude(prelude.take()) {
                Ok(package) => break package,
                Err(_) if self.recover_syntax_error() => {
                    self.skip_top_level(true);
                    if !matches!(self.peek(), "import" | ";") {
                        break None;
                    }
                }
                Err(error) => return Err(error),
            }
        };
        for issue in &mut self.checks.enter_issues {
            issue.from_import = true;
        }
        if let Some(start) = annotated_package {
            let after_imports = self.pos;
            self.warnings.deferred_type_uses.push(Deferral::new(
                0..self.words[start].0,
                self.words[after_imports].0,
                0,
            ));
            self.pos = 0;
            let annotations = self.annotations()?;
            if self.pos != start {
                return Err("invalid package declaration".into());
            }
            self.warnings.check_deprecated_annotation(
                &annotations,
                self.words[start + 1].0,
                "package",
            );
            self.pos = after_imports;
            result.push(Class::package_info(
                &self.package,
                annotations,
                self.imports.clone(),
            ));
        }
        let imports = self.imports.clone();
        while !self.peek().is_empty() {
            if self.take(";") {
                continue;
            }
            if self
                .error_end
                .is_some_and(|end| self.words[self.pos].0 <= end)
            {
                // javac's `parseCompilationUnit` skips ahead after an error.
                self.skip_top_level(false);
                if self.peek().is_empty() {
                    break;
                }
            }
            self.imports.clone_from(&imports);
            self.type_variables.clear();
            let Some(mut class) = self.top_level_type()? else {
                continue;
            };
            class.nested = self.generated.iter().map(|c| c.name.clone()).collect();
            result.append(&mut self.generated);
            result.push(class);
        }
        if self.unnamed_member
            && let Some(offset) = self.source.package_offset()
        {
            let error = DeclarationError::UnnamedClassPackage(self.source.compiler_release);
            self.declaration_errors.push((offset, error));
        }
        imports
            .file
            .check_singles(&result, &mut self.checks.imports);
        sealed::infer_permits(&mut result)?;
        Ok(result)
    }

    /// javac 21's speculative `topLevelMethodOrFieldDeclaration`: `[<..>] [@A] (void | Type) name`
    /// followed by `(`, or by `=` or `;` for a field.
    fn top_level_member_start(&self) -> bool {
        let word = |i: usize| self.words.get(i).map_or("", |w| w.1);
        let mut i = self.pos;
        let generic = word(i) == "<";
        if generic {
            let Some(end) = self.type_arguments_end(i) else {
                return false;
            };
            i = end;
        }
        i = self.after_annotations(i);
        let void = word(i) == "void";
        if void || primitive_keyword(word(i)) {
            i += 1;
        } else if identifier(word(i)) {
            i = self.end_of_name_at(i);
        } else {
            return false;
        }
        if !void {
            i = self.type_expression_end(i).1;
        }
        identifier(word(i))
            && (word(i + 1) == "(" || !void && !generic && matches!(word(i + 1), "=" | ";"))
    }

    pub(super) fn skip_top_level(&mut self, before_types: bool) {
        loop {
            match self.peek() {
                ";" => {
                    self.pos += 1;
                    return;
                }
                "" | "@" | "class" | "enum" | "interface" | "public" | "final" | "abstract" => {
                    return;
                }
                "import" if before_types => return,
                _ => self.pos += 1,
            }
        }
    }
    pub(super) fn unexpected_top_level(&self) -> DeclarationError {
        if self.release >= 25 && self.source.package_offset().is_none() {
            DeclarationError::ExpectedTypeOrMember
        } else {
            DeclarationError::ExpectedTopLevel(self.release)
        }
    }
    pub(super) fn strictfp_warning(&mut self, offset: usize) {
        if self.release < 17 {
            return;
        }
        self.warnings.events.push(crate::lint::Warning {
            offset,
            kind: crate::lint::WarningKind::Strictfp,
        });
    }

    pub(in crate::syntax) fn deprecated(
        &mut self,
        start: usize,
        annotations: &[Annotation],
        offset: usize,
        end: usize,
    ) -> bool {
        if annotations.iter().any(Annotation::is_deprecated) {
            self.warnings
                .deprecated_scope(start..self.words[self.pos].0);
            return true;
        }
        if self.source.deprecated_docs.binary_search(&start).is_err() {
            return false;
        }
        self.warnings
            .deprecated_scope(start..self.words[self.pos].0);
        self.warnings.events.push(crate::lint::Warning {
            offset,
            kind: crate::lint::WarningKind::MissingDeprecatedAnnotation(end),
        });
        true
    }

    fn top_level_type(&mut self) -> Result<Option<Class>> {
        let first = self.pos;
        let start = self.words[self.pos].0;
        let mut annotations = annotations::ModifierAnnotations::default();
        let mut flags = 0;
        let mut sealing = Sealing::Open;
        loop {
            self.declaration_annotations(&mut annotations)?;
            if self.sealing_modifier(&mut sealing)? {
                continue;
            }
            if self.peek() == ILLEGAL_TOKEN {
                // javac's `modifiersOpt` takes an error token together with the token after it.
                self.pos += 1;
                self.pos += usize::from(!self.peek().is_empty());
                continue;
            }
            let flag = match self.peek() {
                "abstract" => ABSTRACT,
                "strictfp" => STRICTFP,
                "public" => PUBLIC,
                "final" => FINAL,
                "private" => PRIVATE,
                "protected" => PROTECTED,
                "static" => STATIC,
                "synchronized" => SYNCHRONIZED,
                "volatile" => VOLATILE,
                "transient" => TRANSIENT,
                "native" => NATIVE,
                _ => break,
            };
            if flags & flag != 0 {
                self.declaration_errors
                    .push((self.words[self.pos].0, DeclarationError::RepeatedModifier));
            }
            self.pos += 1;
            flags |= flag;
        }
        let word = self.peek();
        if word.is_empty() && self.source.eof_ends_modifiers() {
            return Ok(None);
        }
        let compiler = self.source.compiler_release;
        if (self.release == 21 || compiler >= 25)
            && self.source.unnamed_sites.is_empty()
            && !matches!(word, "class" | "interface" | "enum")
            && !(word == "record" && identifier_token(self.words[self.pos + 1].1))
            && self.top_level_member_start()
        {
            // javac parses the member into an unnamed class. Without one from the start, an
            // earlier syntax error has ended the class early, so the member is only checked.
            if compiler >= 25 {
                self.require_feature("implicit.classes", self.pos, 25);
            } else if !self.source.preview && !self.unnamed_member {
                self.declaration_errors.push((
                    self.words[self.pos].0,
                    DeclarationError::UnnamedClassPreview,
                ));
            }
            self.unnamed_member = true;
            self.pos = first;
            let mut member = Class::descriptor(
                "<unnamed>".into(),
                Some("java/lang/Object".into()),
                FINAL,
                vec![],
                self.imports.clone(),
            );
            member.local = None;
            self.single_member = true;
            // The scope lets the member declare classes, which are dropped with it.
            self.imports.lexical_owners.push(member.name.clone());
            self.class_members(member, "<unnamed>")?;
            self.generated.clear();
            return Ok(None);
        }
        if !matches!(word, "class" | "interface" | "enum" | "@")
            && !(word == "record" && identifier_token(self.words[self.pos + 1].1))
        {
            let offset = self.words[self.pos].0;
            if identifier_token(word) {
                self.pos += 1;
            }
            if self.peek().is_empty() {
                return Err(self.syntax_failure(offset, DeclarationError::PrematureEof));
            }
            self.report_syntax_error(offset, self.unexpected_top_level());
            self.skip_top_level(false);
            return Ok(None);
        }
        // javac's `checkFlags` reports every modifier the declaration kind rejects at once.
        let kind_flags = match word {
            "enum" => ABSTRACT | FINAL,
            "record" => ABSTRACT,
            _ => 0,
        };
        let illegal = flags & (!(ABSTRACT | STRICTFP | PUBLIC | FINAL) | kind_flags);
        if illegal != 0 {
            let names: Vec<_> = [
                (PRIVATE, "private"),
                (PROTECTED, "protected"),
                (STATIC, "static"),
                (FINAL, "final"),
                (SYNCHRONIZED, "synchronized"),
                (VOLATILE, "volatile"),
                (TRANSIENT, "transient"),
                (NATIVE, "native"),
                (ABSTRACT, "abstract"),
            ]
            .into_iter()
            .filter(|(flag, _)| illegal & flag != 0)
            .map(|(_, name)| name)
            .collect();
            // javac's class tree starts at `interface` in `@interface`.
            let at = self.pos + usize::from(self.peek() == "@");
            self.declaration_errors.push((
                self.words[at].0,
                DeclarationError::IllegalModifier(names.join(",")),
            ));
            flags &= !illegal;
        }
        self.type_declaration(start, None, flags, annotations, sealing)
            .map(Some)
    }

    pub(super) fn type_declaration(
        &mut self,
        start: usize,
        owner: Option<&str>,
        flags: u16,
        annotations: annotations::ModifierAnnotations,
        sealing: Sealing,
    ) -> Result<Class> {
        let offset = self.words[self.pos + usize::from(self.annotation_declaration())].0;
        let mut class = self.type_header(owner, None, flags, annotations)?;
        self.permits_clause(&mut class, sealing)?;
        self.header_boundary = None;
        if owner.is_some() && flags & STATIC != 0 {
            self.leave_static_header();
        }
        if owner.is_none() && class.name.contains('/') {
            let kind = if class.flags & (ANNOTATION | INTERFACE) == INTERFACE {
                "interface"
            } else if class.flags & (ANNOTATION | ENUM) == ENUM {
                "enum"
            } else if class.flags & ANNOTATION == 0 && class.components.is_some() {
                "record"
            } else {
                "class"
            };
            self.class_clash_issue(offset, class.name.clone(), kind);
        }
        self.defer_header_uses(start, offset, &class);
        let simple = class
            .member_name
            .as_deref()
            .unwrap_or_else(|| class.name.rsplit('/').next().unwrap())
            .to_owned();
        let docs = if class.implicitly_declared() {
            None
        } else {
            self.save_doc_comments(Some(start), self.words[self.pos].0)
        };
        let mut class = self.members(class, &simple)?;
        self.attach_doc_comments(docs, class.hierarchy_sites.as_ref().unwrap().declaration);
        class.hierarchy_sites.as_mut().unwrap().start = start;
        if class.enclosing.is_none() {
            self.warnings
                .top_levels
                .push((class.name.clone(), start..self.words[self.pos].0));
        }
        class.deprecated = self.deprecated(
            start,
            &class.annotations,
            offset,
            self.words[self.pos - 1].0,
        );
        Ok(class)
    }

    /// Follow javac's order: raw supertype names immediately, then annotation names, supertype
    /// arguments, bounds and finally annotation arguments.
    fn defer_header_uses(&mut self, start: usize, keyword: usize, class: &Class) {
        let index = |offset: usize| self.words.partition_point(|w| w.0 < offset);
        let body = self.pos;
        let formals = class
            .hierarchy_sites
            .as_ref()
            .map_or(0..0, |s| s.formals.clone());
        let span = |i: usize| self.words[i].0..self.words[i].0 + self.words[i].1.len();
        let mut deferrals = vec![];
        let mut depth = 0usize;
        let mut i = index(formals.end.max(keyword));
        while i < body {
            match self.words[i].1 {
                "<" => depth += 1,
                word if word.bytes().all(|b| b == b'>') => depth = depth.saturating_sub(word.len()),
                "extends" | "implements" | "permits" => {}
                word if depth == 0 && identifier(word) => {
                    deferrals.push(Deferral::new(span(i), start, 0))
                }
                _ => {}
            }
            i += 1;
        }
        for annotation in class.annotations.iter().filter_map(|a| a.offset) {
            let mut i = index(annotation) + 1;
            while identifier(self.words[i].1) || self.words[i].1 == "." {
                i += 1;
            }
            if self.words[i].1 != "(" {
                continue;
            }
            let open = i;
            let mut depth = 0usize;
            while i < body {
                match self.words[i].1 {
                    "(" => depth += 1,
                    ")" => depth -= 1,
                    _ => {}
                }
                if depth == 0 {
                    break;
                }
                i += 1;
            }
            deferrals.push(Deferral::new(
                self.words[open].0..self.words[i].0 + 1,
                start,
                4,
            ));
        }
        let anchor_body = self.words[body].0;
        deferrals.extend([
            Deferral::new(start..keyword, start, 1),
            Deferral::new(formals.clone(), start, 3),
            Deferral::new(formals.end.max(keyword)..anchor_body, start, 2),
        ]);
        self.warnings.deferred_type_uses.extend(deferrals);
    }

    pub(in crate::syntax) fn in_supertype(&self) -> bool {
        self.header_context
            .as_ref()
            .is_some_and(|(_, p)| *p != HeaderPart::Bounds)
    }

    pub(in crate::syntax) fn type_header(
        &mut self,
        owner: Option<&str>,
        binary: Option<String>,
        mut flags: u16,
        modifiers: annotations::ModifierAnnotations,
    ) -> Result<Class> {
        // The header enters the class in javac's ordering. `members` completes it.
        let deferred = modifiers.deferred;
        let mut annotations = modifiers.parsed;
        self.enter_class_order();
        let mut definition = if self.annotation_declaration() {
            self.pos += 1;
            flags |= ANNOTATION;
            Some(Definition::from_annotations(&annotations)?)
        } else {
            None
        };
        let mut sites = HierarchySites {
            implicit_class: self.release >= 25
                && owner.is_none()
                && !self.source.unnamed_sites.is_empty(),
            strict_context: self.strict_context || (self.release < 17 && flags & STRICTFP != 0),
            declaration: self.words[self.pos].0,
            start: self.words[self.pos].0,
            ..Default::default()
        };
        self.supertype_anchor = sites.declaration;
        if flags & STRICTFP != 0 {
            self.strictfp_warning(self.words[self.pos].0);
            flags &= !STRICTFP;
        }
        let is_interface = self.take("interface");
        let is_enum = !is_interface && self.take("enum");
        let is_record = !is_interface && !is_enum && self.take("record");
        if is_record {
            self.require_feature("records", self.pos - 1, 16);
            if flags & ABSTRACT != 0 {
                self.declaration_errors.push((
                    self.words[self.pos - 1].0,
                    DeclarationError::IllegalModifier("abstract".into()),
                ));
                flags &= !ABSTRACT;
            }
            flags |= FINAL;
        } else if is_enum {
            let invalid = flags & !(PUBLIC | PRIVATE | PROTECTED | STATIC | ENUM);
            if invalid & !(ABSTRACT | FINAL) != 0 {
                return Err("invalid enum modifiers".into());
            }
            if invalid != 0 {
                let modifier = if invalid & ABSTRACT != 0 {
                    "abstract"
                } else {
                    "final"
                };
                self.declaration_errors.push((
                    self.words[self.pos - 1].0,
                    DeclarationError::IllegalModifier(modifier.into()),
                ));
                flags &= !invalid;
            }
            flags |= ENUM | FINAL;
        } else if is_interface {
            if flags & FINAL != 0 {
                self.declaration_errors.push((
                    self.words[self.pos - 1].0,
                    DeclarationError::ConflictingModifiers("interface", "final"),
                ));
                flags &= !FINAL;
            }
            flags |= INTERFACE | ABSTRACT;
        } else {
            self.need("class")?;
            if flags & (ABSTRACT | FINAL) == ABSTRACT | FINAL {
                self.declaration_errors.push((
                    self.words[self.pos - 1].0,
                    DeclarationError::ConflictingModifiers("abstract", "final"),
                ));
            }
        }
        let simple = if owner.is_none()
            && self.source.compiler_release >= 25
            && !self.source.unnamed_sites.is_empty()
        {
            let (offset, name) = self.words[self.pos];
            self.pos += 1;
            if !identifier(name) || name == "_" || !name.chars().skip(1).all(identifiers::part) {
                self.declaration_errors
                    .push((offset, DeclarationError::BadFileName(name.into())));
            }
            name.into()
        } else {
            self.declared_type_name()?
        };
        let local = binary.is_some();
        let name = binary.unwrap_or_else(|| match owner {
            Some(owner) => format!("{owner}${simple}"),
            None => format!("{}{simple}", self.package),
        });
        if let Some(definition) = &mut definition
            && self.peek() == "<"
        {
            definition.type_parameters = Some(self.words[self.pos + 1].0);
        }
        if flags & ENUM != 0 && self.peek() == "<" {
            // Like javac, report `<` for `<>` or the first type parameter otherwise.
            let (offset, first) = (self.words[self.pos].0, self.words[self.pos + 1]);
            let offset = if first.1 == ">" { offset } else { first.0 };
            let mut depth = 0usize;
            loop {
                match self.peek() {
                    "<" => depth += 1,
                    "" | "{" => return Err(self.expected(&[">"])),
                    token if token.bytes().all(|b| b == b'>') => {
                        depth = depth.saturating_sub(token.len())
                    }
                    _ => {}
                }
                self.pos += 1;
                if depth == 0 {
                    break;
                }
            }
            self.declaration_errors
                .push((offset, DeclarationError::EnumGeneric));
        }
        let header_start = self.header_errors.len();
        let missing_start = self.checks.enter_issues.len();
        // javac looks up the class's own annotations after supertypes and before bounds.
        let modifiers = annotations.iter().filter_map(|a| a.offset).min();
        let mut annotation_start = missing_start;
        while let Some(first) = modifiers
            && annotation_start > 0
            && (first..sites.declaration)
                .contains(&self.checks.enter_issues[annotation_start - 1].offset)
        {
            annotation_start -= 1;
            let class = self.class_order.last().copied().unwrap_or(0);
            self.checks.enter_issues[annotation_start].enter_header(class);
        }
        if let Some(first) = modifiers {
            let class = self.class_order.last().copied().unwrap_or(0);
            for site in self.checks.annotations.iter_mut().rev() {
                if site.offset < first {
                    break;
                }
                if site.offset < sites.declaration {
                    site.class = class;
                }
            }
        }
        let before_formals = self.checks.signature_refs.len();
        let formals_start = self.words[self.pos].0;
        if self.peek() == "<" {
            self.header_context = Some((name.clone(), HeaderPart::Bounds));
        }
        let class_formals = self.type_parameters(&name, false, &mut annotations)?;
        self.header_context = None;
        let bounds_end = self.checks.enter_issues.len();
        self.resolve_modifier_annotations(&deferred, &mut annotations)?;
        let issues = &mut self.checks.enter_issues;
        for issue in &mut issues[bounds_end..] {
            issue.enter_header(*self.class_order.last().unwrap());
        }
        let deferred_count = issues.len() - bounds_end;
        issues[missing_start..].rotate_right(deferred_count);
        let missing_start = missing_start + deferred_count;
        sites.formals = formals_start..self.words[self.pos].0;
        let bound_errors = self.header_errors.len() - header_start;
        sites.parameterized =
            !class_formals.is_empty() || (flags & STATIC == 0 && self.parameterized_context);
        let components = if is_record {
            self.imports.lexical_owners.push(name.clone());
            let component_start = self.checks.enter_issues.len();
            let start = self.words[self.pos].0;
            let header = self.header_boundary.take();
            let boundary = std::mem::replace(&mut self.static_boundary, self.generic_owners.len());
            let components = self.record_components(&name);
            self.static_boundary = boundary;
            self.header_boundary = header;
            let components = components?;
            if let Some(reads) = &mut self.checks.header_reads {
                reads
                    .components
                    .entry(name.clone())
                    .or_default()
                    .push(start..self.words[self.pos].0);
            }
            for issue in &mut self.checks.enter_issues[component_start..] {
                issue.record_owner(&name);
            }
            self.imports.lexical_owners.pop();
            Some(components)
        } else {
            None
        };
        let supertypes_start = self.checks.enter_issues.len();
        let supertype_words = self.pos;
        let refs_start = self.checks.signature_refs.len();
        let parent_type = if is_record {
            Type::Object("java/lang/Record".into())
        } else if is_enum {
            Type::Parameterized("java/lang/Enum".into(), vec![Type::Object(name.clone().into())])
        } else if !is_interface && self.take("extends") {
            if let Some((ty, site)) = self.supertype(&name, &mut annotations, u16::MAX)? {
                sites.parent = Some(site);
                ty
            } else {
                sites.invalid_parent = true;
                Type::Object("java/lang/Object".into())
            }
        } else {
            Type::Object("java/lang/Object".into())
        };
        let class_name = |t: &Type| match t {
            Type::Object(_) | Type::Parameterized(..) | Type::Member(..) => {
                Ok(t.class_name().unwrap().into_owned())
            }
            _ => Err("expected a class or interface type".to_owned()),
        };
        let parent = class_name(&parent_type)?;
        let mut signature = class_formals + &parent_type.signature();
        let mut generic = signature != parent_type.descriptor();
        let mut interfaces = vec![];
        if let Some(definition) = &mut definition {
            if self.take("extends") {
                let extended = self.supertype(&name, &mut annotations, 0)?;
                definition.supertype = extended
                    .as_ref()
                    .map(|(_, site)| site.application.unwrap_or(site.offset));
                definition.extended =
                    extended.and_then(|(ty, _)| ty.declared_name().map(Into::into));
                while self.take(",") {
                    self.supertype(&name, &mut annotations, 0)?;
                }
            }
            interfaces.push("java/lang/annotation/Annotation".into());
        } else if self.take(if is_interface {
            "extends"
        } else {
            "implements"
        }) {
            loop {
                let index = u16::try_from(interfaces.len()).map_err(|_| "too many interfaces")?;
                let Some((ty, site)) = self.supertype(&name, &mut annotations, index)? else {
                    if let Some(ty) = self.wildcard_supertype.take() {
                        sites.wildcard_interfaces.push((interfaces.len(), ty));
                    }
                    if !self.take(",") {
                        break;
                    }
                    continue;
                };
                let name = class_name(&ty)?;
                if interfaces.contains(&name) {
                    let offset = site.application.unwrap_or(site.offset);
                    if self.block_depth > 0 {
                        sites.repeated_interfaces.push(offset);
                    } else {
                        self.header_errors
                            .push((offset, DeclarationError::RepeatedInterface));
                    }
                }
                sites.interfaces.push(site);
                generic |= ty.signature() != ty.descriptor();
                signature.push_str(&ty.signature());
                interfaces.push(name);
                if !self.take(",") {
                    break;
                }
            }
        }
        sites.unresolved_supertype = self.checks.enter_issues[supertypes_start..]
            .iter()
            .any(|i| i.erroneous_type());
        self.header_errors[header_start..].rotate_left(bound_errors);
        // javac's HierarchyPhase resolves supertypes without their type arguments, then the
        // class's annotations, then HeaderPhase the type arguments and the bounds.
        let mut arguments = vec![];
        let mut depth = 0usize;
        for &(offset, word) in &self.words[supertype_words..self.pos] {
            match word {
                "<" => {
                    if depth == 0 {
                        arguments.push(offset..offset);
                    }
                    depth += 1;
                }
                ">" | ">>" | ">>>" => {
                    depth = depth.saturating_sub(word.len());
                    if depth == 0
                        && let Some(range) = arguments.last_mut()
                    {
                        range.end = offset;
                    }
                }
                _ => {}
            }
        }
        let issues = &mut self.checks.enter_issues;
        let supertypes: Vec<_> = issues.drain(supertypes_start..).collect();
        // Outermost argument ranges are disjoint and in source order.
        let in_argument = |offset: usize| {
            let i = arguments.partition_point(|range| range.end <= offset);
            arguments.get(i).is_some_and(|range| range.contains(&offset))
        };
        let (mut in_arguments, bases): (Vec<_>, Vec<_>) = supertypes
            .into_iter()
            .partition(|issue| in_argument(issue.offset));
        let self_selection = |issue: &super::super::missing::EnterIssue| {
            issue.missing_member().is_some_and(|(_, owner)| owner == name)
        };
        let cyclic = bases.iter().any(self_selection);
        if cyclic {
            // The first lookup must search the incomplete class hierarchy.
            // Its error type suppresses further lookups in type arguments.
            in_arguments.retain(|issue| !self_selection(issue));
        }
        // Use the same phase for missing types and for resolved types
        // that can cause another class to complete at the lookup site.
        use super::super::missing::HeaderStage;
        for issue in &mut issues[annotation_start..missing_start] {
            issue.header_stage = HeaderStage::Annotation;
        }
        for issue in &mut in_arguments {
            issue.header_stage = HeaderStage::Argument;
        }
        for issue in &mut issues[missing_start..] {
            issue.header_stage = HeaderStage::Bound;
        }
        for index in before_formals..refs_start {
            self.checks.delayed_refs.push((index, HeaderStage::Bound));
        }
        if !arguments.is_empty() {
            for index in refs_start..self.checks.signature_refs.len() {
                let offset = self.checks.signature_refs[index].1;
                if in_argument(offset) {
                    self.checks.delayed_refs.push((index, HeaderStage::Argument));
                }
            }
        }
        let annotations_end = missing_start;
        let after: Vec<_> = issues.drain(annotations_end..).collect();
        issues.extend(in_arguments);
        issues.extend(after);
        let tail: Vec<_> = issues.drain(annotation_start..).collect();
        issues.extend(bases);
        if cyclic {
            let label = if local {
                simple.clone()
            } else if let Some(owner) = owner {
                let outer = (self.lookup.print_type)(&Type::Object(owner.into()));
                format!("{outer}.{simple}")
            } else {
                name.replace('/', ".")
            };
            self.invalid_type_use(sites.declaration, DeclarationError::CyclicBound(label));
        }
        self.checks.enter_issues.extend(tail);
        self.imports.lexical_owners.push(name.clone());
        let explicit_parent = sites.parent.is_some();
        Ok(Class {
            declaration_type_cache: Default::default(),
            field_index: Default::default(),
            binary_on_class_path: false,
            binary_throws_parameters: vec![],
            source: None,
            outer_this: Default::default(),
            auxiliary: None,
            deprecated: false,
            hierarchy_sites: Some(Box::new(sites)),
            initializer_blocks: vec![],
            protected_calls: Default::default(),
            local: None,
            copied_captures: Default::default(),
            free_variable_order: Default::default(),
            sealing: Sealing::Open,
            anonymous: None,
            components,
            member_name: owner.map(|_| simple.clone()),
            enclosing: owner.map(str::to_owned),
            nested: vec![],
            annotations,
            signature: generic.then_some(signature),
            definition: definition.map(Box::new),
            parent: (name != "java/lang/Object" || explicit_parent).then_some(parent),
            interfaces,
            name,
            flags,
            imports: self.imports.clone(),
            fields: vec![],
            methods: vec![],
        })
    }

    pub(in crate::syntax) fn anonymous_class(
        &mut self,
        ty: Option<Type>,
        diamond: bool,
        enum_constant: bool,
        before_deferred: Option<usize>,
        class_offset: usize,
        first_argument: Option<usize>,
        mut annotations: Vec<Annotation>,
    ) -> Result<String> {
        let host = self
            .imports
            .lexical_owners
            .last()
            .ok_or("missing enclosing class")?
            .clone();
        let ordinal = self
            .generated
            .iter()
            .filter(|c| c.enclosing.as_ref() == Some(&host) && c.anonymous.is_some())
            .count()
            + 1;
        let pos = self.words[self.pos].0;
        if matches!(self.anonymous_order, AnonymousOrder::Pending) {
            self.anonymous_order = AnonymousOrder::Ready(self.anonymous_argument_order());
        }
        let ordinal = match &mut self.anonymous_order {
            AnonymousOrder::Collect(order) => {
                // A non-diamond creation enters its class before the deferred
                // constructor arguments, including for enum constant bodies.
                order.insert(before_deferred.unwrap_or(order.len()), (host.clone(), pos));
                ordinal
            }
            AnonymousOrder::Ready(map) => map.get(&pos).copied().unwrap_or(ordinal),
            _ => ordinal,
        };
        let nested = format!("{host}${ordinal}");
        let qualified = ty.is_none();
        let ty = ty
            .or_else(|| self.qualified_parents?.get(&nested)?.clone())
            .unwrap_or_else(|| Type::Object("java/lang/Object".into()));
        let name = ty
            .class_name()
            .ok_or("expected anonymous superclass")?
            .into_owned();
        // A local type enters the class table after the file is parsed. Until then a lookup
        // finds only a class file with its binary name.
        let local = self.imports.local_types.iter().find(|t| t.binary == name);
        let interface = !enum_constant
            && match local {
                Some(local) => local.interface,
                None => (self.lookup.flags)(&name)?.is_some_and(|f| f & INTERFACE != 0),
            };
        let leaf = vec![
            [1, 0];
            if enum_constant {
                0
            } else {
                self.inner_type_depth(&name)?
            }
        ];
        let depth = 1 + self.inner_depths.last().copied().unwrap_or(0);
        let new_annotations = annotations
            .iter()
            .filter(|a| {
                a.type_use.as_ref().is_some_and(|t| {
                    if qualified {
                        t.path.is_empty()
                    } else {
                        t.path == leaf
                    }
                })
            })
            .map(|a| {
                let mut a = a.clone();
                a.type_use = Some(TypeUse {
                    target: TypeTarget::New,
                    path: vec![[1, 0]; depth],
                });
                a
            })
            .collect();
        for annotation in &mut annotations {
            if let Some(type_use) = &mut annotation.type_use {
                if qualified {
                    type_use.path.splice(0..0, leaf.iter().copied());
                }
                type_use.target = TypeTarget::Supertype(if interface { 0 } else { u16::MAX });
            }
        }
        let (generic_parent, diamond_outer) = match ty {
            Type::Member(outer, _) if diamond && !qualified => (Default::default(), Some(outer)),
            Type::Parameterized(..) | Type::Member(..) => (ty.into(), None),
            _ => Default::default(),
        };
        // javac validates supertype annotations when entering the anonymous class.
        let body = self.words[self.pos].0;
        let header: HashSet<_> = annotations.iter().filter_map(|a| a.offset).collect();
        for site in &mut self.checks.annotations {
            if site.type_position && site.validated.is_none() && header.contains(&site.offset) {
                site.validated = Some(body);
            }
        }
        let enclosing_member = self.enclosing_member();
        let enclosing_method = self.enclosing_method.take();
        let initializer_lambda = self.initializer_lambda.take();
        let variables = self.type_variables.clone();
        let imports = self.imports.clone();
        self.imports.lexical_owners.push(nested.clone());
        let site = SupertypeSite {
            offset: class_offset,
            ..Default::default()
        };
        let mut sites = HierarchySites {
            strict_context: self.strict_context,
            parameterized: self.parameterized_context,
            in_static_field: initializer_lambda.is_some_and(|init| init.written_static),
            // javac positions a constant body at the constant name.
            start: class_offset,
            declaration: if enum_constant {
                class_offset
            } else {
                self.words[self.pos].0
            },
            ..Default::default()
        };
        if interface {
            sites.interfaces.push(site);
        } else if !enum_constant {
            sites.parent = Some(site);
        }
        let class = Class {
            declaration_type_cache: Default::default(),
            field_index: Default::default(),
            binary_on_class_path: false,
            binary_throws_parameters: vec![],
            source: None,
            outer_this: Default::default(),
            auxiliary: None,
            deprecated: false,
            hierarchy_sites: Some(Box::new(sites)),
            initializer_blocks: vec![],
            protected_calls: Default::default(),
            local: None,
            copied_captures: Default::default(),
            free_variable_order: Default::default(),
            sealing: Sealing::Open,
            anonymous: Some(Box::new(Anonymous {
                first_argument,
                qualified,
                diamond,
                generic_parent,
                probed_parent: Default::default(),
                diamond_outer,
                enclosing_method: if enum_constant {
                    None
                } else {
                    enclosing_member
                },
                lambda: self.lambda_names[self.class_lambdas..].last().map(|l| l.offset),
                new_annotations,
                ..Default::default()
            })),
            components: None,
            member_name: None,
            enclosing: Some(host.clone()),
            nested: vec![],
            name: nested.clone(),
            parent: Some(if interface {
                "java/lang/Object".into()
            } else {
                name.clone()
            }),
            interfaces: if interface { vec![name] } else { vec![] },
            signature: None,
            flags: if enum_constant { ENUM | FINAL } else { 0 },
            imports: self.imports.clone(),
            annotations,
            definition: None,
            fields: vec![],
            methods: vec![],
        };
        self.enter_class_order();
        self.discard_doc_comments();
        let class = self.members(class, "<anonymous>")?;
        self.imports = imports;
        self.type_variables = variables;
        self.generated.push(class);
        self.enclosing_method = enclosing_method;
        self.initializer_lambda = initializer_lambda;
        Ok(nested)
    }

    /// Type annotations validated during Attr. Check local and anonymous class signatures on class
    /// entry, and bodies after class attribution.
    pub(super) fn validate_type_annotations(
        &mut self,
        first: usize,
        class_depth: usize,
        start: usize,
        end: usize,
    ) {
        for site in &mut self.checks.annotations[first..] {
            let at = if site.depth > class_depth { end } else { start };
            if site.depth > 0 && site.type_position && site.validated.is_none() {
                site.validated = Some(at);
            }
            if site.depth > 0 && site.body_scoping.is_none() {
                site.body_scoping = Some(at);
            }
        }
    }

    /// Enclosing bodies and field initializers. javac attributes their contents in Attr.
    pub(crate) fn attribution_depth(&self) -> usize {
        self.block_depth + self.initializer_depth
    }

    fn enter_class_order(&mut self) {
        self.class_order.push(self.classes_entered);
        self.classes_entered += 1;
    }
}
