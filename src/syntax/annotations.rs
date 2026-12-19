use super::*;
use crate::annotation::{DefaultSite, ValueSite};

pub(super) fn after_annotation(words: &[(usize, &str)], mut pos: usize) -> Option<usize> {
    let words = words::Tokens(words);
    pos += 1;
    if !identifier(words[pos].1) {
        return None;
    }
    pos += 1;
    while words[pos].1 == "." && identifier(words[pos + 1].1) {
        pos += 2;
    }
    if words[pos].1 == "(" {
        let mut depth = 0usize;
        loop {
            match words.get(pos)?.1 {
                "(" => depth += 1,
                ")" => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(pos + 1);
                    }
                }
                _ => {}
            }
            pos += 1;
        }
    }
    Some(pos)
}

#[derive(Default)]
pub(super) struct ModifierAnnotations {
    pub(super) parsed: Vec<Annotation>,
    pub(super) deferred: Vec<usize>,
}

pub(super) fn after_modifiers(words: &[(usize, &str)], mut pos: usize) -> usize {
    let words = words::Tokens(words);
    loop {
        match words[pos].1 {
            "abstract" | "public" | "protected" | "private" | "final" | "strictfp" | "static"
            | "native" | "synchronized" | "volatile" | "transient" | "sealed" | "default" => {
                pos += 1
            }
            "non"
                if words
                    .get(pos + 1..pos + 3)
                    .is_some_and(|s| s[0].1 == "-" && s[1].1 == "sealed") =>
            {
                pos += 3
            }
            "@" => match after_annotation(&words, pos) {
                Some(next) => pos = next,
                None => return pos,
            },
            _ => return pos,
        }
    }
}

impl Parser<'_> {
    /// javac's `MemberEnter` queues parameter annotations before the method's own, and
    /// `TypeAnnotate` reaches type parameter annotations last.
    pub(super) fn queue_method_annotations(
        &mut self,
        start: usize,
        formals: std::ops::Range<usize>,
        parameters: std::ops::Range<usize>,
    ) {
        for site in self.checks.annotations.iter_mut().rev() {
            if site.offset < start {
                break;
            }
            if site.nested || site.in_body || site.offset > parameters.end {
                continue;
            }
            let part = if parameters.contains(&site.offset) {
                2
            } else if formals.contains(&site.offset) {
                5
            } else {
                4
            };
            site.queue = (start, part);
        }
        // `signature` completes classes named in type parameters, then in parameters, then in the
        // result type.
        self.slot_signature_refs(start, |offset| {
            Some(if formals.contains(&offset) {
                1
            } else if parameters.contains(&offset) {
                2
            } else {
                3
            })
        });
    }

    /// Places the classes named in a member's signature from `start` in the Annotate queue: a
    /// class completed there queues its own annotations at that slot.
    pub(super) fn slot_signature_refs(&mut self, start: usize, part: impl Fn(usize) -> Option<u8>) {
        for issue in self.checks.enter_issues.iter().rev() {
            let offset = issue.offset;
            if offset < start {
                break;
            }
            if issue.phase == missing::Phase::Declaration
                && let Some(part) = part(offset)
            {
                self.checks.ref_slots.entry(offset).or_insert((start, part));
            }
        }
        for &(_, offset, _) in self.checks.signature_refs.iter().rev() {
            if offset < start {
                break;
            }
            if let Some(part) = part(offset) {
                self.checks.ref_slots.entry(offset).or_insert((start, part));
            }
        }
    }

    pub(super) fn discard_index_annotations(&mut self) -> Result<()> {
        let mut parser = self.source.parser(self.lookup, &|_, _, _| Ok(()));
        parser.pos = self.pos;
        parser.package.clone_from(&self.package);
        parser.imports.clone_from(&self.imports);
        let result = parser.type_annotations(TypeTarget::Declared);
        self.pos = parser.pos;
        self.syntax_error = parser.syntax_error;
        for (offset, error) in parser.declaration_errors {
            if error.syntax() {
                self.report_syntax_error(offset, error);
            }
        }
        result.map(|_| ())
    }

    pub(super) fn anchor_variable_groups(&mut self, annotations: &[Annotation], pos: usize) {
        if self.checks.repeated_groups.is_empty() {
            return;
        }
        let Some(start) = annotations.iter().filter_map(|a| a.offset).min() else {
            return;
        };
        for group in self
            .checks
            .repeated_groups
            .iter_mut()
            .rev()
            .take_while(|g| g.offset >= start)
        {
            if annotations.iter().any(|a| a.offset == Some(group.offset)) {
                group.body_anchor.get_or_insert(pos);
            }
        }
    }

    pub(super) fn variable_annotations(
        &mut self,
        items: &[Annotation],
        name: &str,
        kind: &'static str,
        typed: bool,
    ) {
        self.anchor_variable_groups(items, self.words[self.pos - 1].0);
        self.warnings
            .check_deprecated_annotation(items, self.words[self.pos - 1].0, "variable");
        self.checks
            .variables
            .extend(
                items
                    .iter()
                    .filter(|a| a.type_use.is_none())
                    .filter_map(|a| {
                        Some(AnnotatedVariable {
                            name_offset: self.words[self.pos - 1].0,
                            offset: a.offset?,
                            name: name.into(),
                            kind,
                            typed,
                        })
                    }),
            );
    }
    fn annotation(
        &mut self,
        preceding: &[Annotation],
        target: Option<TypeTarget>,
        nested: bool,
    ) -> Result<Annotation> {
        use crate::annotation::{ArgumentSite, UseSite};
        let offset = self.words[self.pos - 1].0;
        let start = self.pos;
        let mut name_offset = self.words[self.pos].0;
        let mut name = self.name()?;
        while self.take(".") {
            name_offset = self.words[self.pos - 1].0;
            name.push('/');
            name.push_str(&self.name()?);
        }
        let type_variable = self.pos == start + 1 && self.type_variables.contains_key(&name);
        let issues = self.checks.enter_issues.len();
        let name = if type_variable {
            name
        } else {
            self.named_type(start, &name, &[], None)?
        };
        // javac looks up signature type annotations with the type and declaration annotations in
        // `Annotate`.
        for issue in &mut self.checks.enter_issues[issues..] {
            issue.mark_annotation(target.is_none());
        }
        let anchor = self.annotation_anchor;
        let mut values = vec![];
        let mut arguments = vec![];
        if self.take("(") && !self.take(")") {
            loop {
                let mut offset = self.words[self.pos].0;
                let named = identifier(self.peek()) && self.words[self.pos + 1].1 == "=";
                let key = if named {
                    let name = self.name()?;
                    self.need("=")?;
                    Some(name)
                } else {
                    None
                };
                let mut value_offset = self.words[self.pos].0;
                let value_issues = self.checks.enter_issues.len();
                let target_list = name == "java/lang/annotation/Target"
                    && key.as_deref().is_none_or(|k| k == "value");
                let (value, site) = self.with_annotation_scan(None, |p| {
                    p.annotation_value_at(&mut value_offset, target_list)
                })?;
                // javac attributes a declaration annotation's class literals in `Annotate`.
                if target.is_none() {
                    for issue in &mut self.checks.enter_issues[value_issues..] {
                        if issue.phase == super::missing::Phase::Declaration
                            && issue.anchor.is_some()
                        {
                            issue.phase = super::missing::Phase::AnnotationValue;
                        }
                    }
                }
                if !named {
                    offset = value_offset;
                }
                values.push((key.as_deref().unwrap_or("value").to_owned(), value));
                arguments.push(ArgumentSite {
                    offset,
                    name: key,
                    value: site,
                });
                if self.take(")") {
                    break;
                }
                if !self.take(",") {
                    let err = self.expected(&[")"]);
                    if !self.recover_syntax_error() {
                        return Err(err);
                    }
                    break;
                }
                if self.peek() == ")" {
                    self.declaration_errors
                        .push((self.words[self.pos].0, DeclarationError::MissingExpression));
                    self.pos += 1;
                    break;
                }
            }
        }
        if arguments.len() > 1 && arguments.iter().any(|arg| arg.name.is_none()) {
            values = values
                .into_iter()
                .zip(&arguments)
                .filter_map(|(value, arg)| arg.name.as_ref().map(|_| value))
                .collect();
        }
        values.shrink_to_fit();
        arguments.shrink_to_fit();
        let bare_array = arguments
            .iter()
            .any(|arg| matches!(arg.value, ValueSite::Array { new_type: None, .. }));
        let group = preceding.first().and_then(|a| a.offset).unwrap_or(offset);
        let repeated = preceding.iter().any(|a| a.name == name);
        if repeated
            && self
                .checks
                .repeated_groups
                .last()
                .is_none_or(|g| g.offset != group)
        {
            self.checks
                .repeated_groups
                .push(crate::annotation::RepeatedGroup {
                    offset: group,
                    body_anchor: None,
                });
        }
        let scope = self.shared_lexical_class();
        self.checks.annotations.push(UseSite {
            offset,
            name_offset,
            group,
            type_position: target.is_some(),
            erroneous_qualifier: false,
            nested,
            scope,
            in_body: self.block_depth > 0,
            static_field: false,
            parameters: (self.block_depth > 0).then(|| self.body_names.iter().cloned().collect()),
            type_variable,
            depth: self.attribution_depth(),
            class: self.class_order.last().copied().unwrap_or(0),
            queue: (offset, 2),
            validated: None,
            body_scoping: None,
            repeated,
            name: super::shared_name(&name),
            arguments,
        });
        if let Some(anchor) = anchor {
            for issue in &mut self.checks.enter_issues[issues..] {
                if issue.phase == super::missing::Phase::Body {
                    issue.anchor.get_or_insert(anchor);
                }
            }
        }
        Ok(Annotation {
            offset: Some(offset),
            type_use: target.map(|target| TypeUse {
                target,
                path: vec![],
            }),
            from_component: false,
            bare_array,
            inner_depth: 0,
            name,
            values,
        })
    }
    pub(super) fn lexical_class(&self) -> Option<String> {
        self.imports.lexical_owners.last().cloned()
    }
    /// Like `lexical_class`, with annotations in the same class sharing the name.
    fn shared_lexical_class(&mut self) -> Option<Rc<str>> {
        let current = self.imports.lexical_owners.last()?;
        if self.scope_name.as_deref() != Some(current.as_str()) {
            self.scope_name = Some(current.as_str().into());
        }
        self.scope_name.clone()
    }
    pub(super) fn annotation_value_at(
        &mut self,
        offset: &mut usize,
        target_list: bool,
    ) -> Result<(Value, ValueSite)> {
        *offset = self.words[self.pos].0;
        if self.take("{") {
            let empty = self.take(",");
            let mut values = vec![];
            let mut items = vec![];
            while !empty && self.peek() != "}" {
                let mut site = 0;
                let (value, item) = self.annotation_value_at(&mut site, false)?;
                if target_list
                    && let Value::Member(_, name) = &value
                    && values
                        .iter()
                        .any(|other| matches!(other, Value::Member(_, n) if n == name))
                {
                    self.declaration_errors
                        .push((site, DeclarationError::RepeatedAnnotationTarget));
                }
                values.push(value);
                items.push(item);
                if !self.take(",") {
                    break;
                }
            }
            if !self.take("}") {
                let error = if self.peek().is_empty() {
                    DeclarationError::PrematureEof
                } else {
                    DeclarationError::MissingAnnotationElementValue
                };
                let err = self.syntax_failure(self.previous_end(), error);
                if !self.recover_syntax_error() {
                    return Err(err);
                }
            }
            let site = ValueSite::Array {
                offset: *offset,
                new_type: None,
                items,
            };
            return Ok((Value::Array(values), site));
        }
        if self.take("@") {
            let annotation = self.annotation(&[], None, true)?;
            let site = ValueSite::Annotation(self.checks.annotations.len() - 1);
            return Ok((Value::Annotation(Box::new(annotation)), site));
        }
        if self.peek() == "new" {
            return self.annotation_creation(offset);
        }
        let outer = self.annotation_literal_errors.replace(vec![]);
        let issues = self.checks.enter_issues.len();
        let expr = if self.checks.header_reads.is_some() {
            let reads = self.checks.header_reads.take();
            let result = self.expr_at(0, offset);
            self.checks.header_reads = reads;
            result
        } else {
            self.expr_at(0, offset)
        };
        let errors = std::mem::replace(&mut self.annotation_literal_errors, outer).unwrap();
        let expr = std::rc::Rc::new(expr?);
        let site = ValueSite::Expression(*offset, expr.clone(), errors.into_boxed_slice());
        if let Expr::ClassLiteral(ty, end) = expr.as_ref() {
            for issue in &mut self.checks.enter_issues[issues..] {
                if issue.phase == super::missing::Phase::Declaration {
                    issue.anchor = *end;
                }
            }
            return Ok((Value::Class(ty.descriptor()), site));
        }
        if let Some((qualifier, member)) = crate::constant::member(&expr) {
            let qualifier = qualifier.map(|q| self.qualified(&q)).transpose()?;
            if let Some(name) = &qualifier
                && let Expr::Field(base, _, _) = expr.as_ref()
                && let Some(pos) = base.member_offset()
            {
                self.warnings.use_type(name, pos);
            }
            return Ok((Value::Member(qualifier, member.into()), site));
        }
        let value = match crate::constant::evaluate(&expr, &|_| Ok(None))? {
            Some(value) => value.into(),
            None => Value::Expression(expr),
        };
        Ok((value, site))
    }
    /// Instance creation is never a valid element value. Skip it to avoid building, for example, an
    /// anonymous class without an enclosing class.
    fn annotation_creation(&mut self, offset: &usize) -> Result<(Value, ValueSite)> {
        let start = *offset;
        self.pos += 1;
        let type_offset = self.words[self.pos].0;
        let mut angles = 0usize;
        loop {
            match self.peek() {
                "" => break,
                "<" => angles += 1,
                ">" => angles = angles.saturating_sub(1),
                ">>" => angles = angles.saturating_sub(2),
                ">>>" => angles = angles.saturating_sub(3),
                "[" | "(" | "{" | "," | ")" | "}" if angles == 0 => break,
                _ => {}
            }
            self.pos += 1;
        }
        let invalid = |parser: &mut Self| {
            let offset = if parser.peek() == "[" {
                parser.words[parser.pos].0
            } else {
                start
            };
            parser.skip_annotation_value();
            Ok((Value::Array(vec![]), ValueSite::Invalid(offset)))
        };
        if self.peek() != "[" {
            return invalid(self);
        }
        while self.peek() == "[" {
            self.skip_balanced();
        }
        let items = if self.peek() == "{" {
            match self.annotation_value_at(&mut 0, false)? {
                (value, ValueSite::Array { items, .. }) => Some((value, items)),
                _ => None,
            }
        } else {
            Some((Value::Array(vec![]), vec![]))
        };
        match items {
            Some((value, items)) if matches!(self.peek(), "," | ")" | "}" | ";") => {
                let site = ValueSite::Array {
                    offset: start,
                    new_type: Some(type_offset),
                    items,
                };
                Ok((value, site))
            }
            _ => invalid(self),
        }
    }
    fn skip_balanced(&mut self) {
        let mut depth = 0usize;
        while let Some(&(_, token)) = self.words.get(self.pos)
            && !token.is_empty()
        {
            self.pos += 1;
            match token {
                "(" | "[" | "{" => depth += 1,
                ")" | "]" | "}" => depth = depth.saturating_sub(1),
                _ => {}
            }
            if depth == 0 {
                break;
            }
        }
    }
    fn skip_annotation_value(&mut self) {
        while let Some(&(_, token)) = self.words.get(self.pos) {
            match token {
                "," | ")" | "}" | ";" | "" => break,
                "(" | "[" | "{" => self.skip_balanced(),
                _ => self.pos += 1,
            }
        }
    }
    pub(super) fn declaration_annotations(
        &mut self,
        annotations: &mut ModifierAnnotations,
    ) -> Result<()> {
        if self.peek() != "@" || self.annotation_declaration() {
            return Ok(());
        }
        let start = self.pos;
        let decl = after_modifiers(&self.words, self.pos);
        let generic = self.words[decl].1 == "<"
            || matches!(self.words[decl].1, "class" | "interface" | "record")
                && self.words.get(decl + 2).is_some_and(|w| w.1 == "<");
        if generic {
            while self.peek() == "@"
                && let Some(next) = after_annotation(&self.words, self.pos)
            {
                annotations.deferred.push(self.pos);
                self.pos = next;
            }
        }
        self.extend_annotations(&mut annotations.parsed)?;
        // javac's `annotationFieldValue` selects expression mode without restoring it.
        if self.words[start..self.pos]
            .windows(2)
            .any(|w| w[0].1 == "(" && !matches!(w[1].1, ")" | "@"))
        {
            self.expression_mode = true;
        }
        Ok(())
    }

    pub(super) fn resolve_modifier_annotations(
        &mut self,
        sites: &[usize],
        values: &mut Vec<Annotation>,
    ) -> Result<()> {
        if sites.is_empty() {
            return Ok(());
        }
        let resume = self.pos;
        let mut annotations = Vec::with_capacity(sites.len() + values.len());
        for &start in sites {
            self.pos = start + 1;
            let annotation = self.annotation(&annotations, None, false);
            self.pos = resume;
            annotations.push(annotation?);
        }
        annotations.append(values);
        *values = annotations;
        Ok(())
    }
    pub(super) fn scoping_annotations(
        &mut self,
        start: usize,
        ty: &Type,
        annotations: &mut [Annotation],
        modifiers: bool,
    ) -> Result<()> {
        if annotations.is_empty() {
            return Ok(());
        }
        let mut leaf = ty;
        while let Type::Array(element, _) = leaf {
            leaf = element;
        }
        let Some(binary) = leaf.declared_name() else {
            return Ok(());
        };
        // A modifier may also be a type annotation. Its type path starts at
        // the first name written, so @A Inner and @A Outer.Inner differ.
        let mut record_depth = |depth: usize| {
            for annotation in annotations.iter_mut().filter(|a| a.type_use.is_none()) {
                annotation.inner_depth = u16::try_from(depth).unwrap_or(u16::MAX);
            }
        };
        let first_end = self.type_arguments_end(start + 1).unwrap_or(start + 1);
        if first_end >= self.pos || self.words[first_end].1 != "." {
            if modifiers && binary.contains('$') {
                record_depth(self.inner_type_depth(binary)?);
            }
            return Ok(());
        }
        // javac's error type for a missing member has no enclosing type.
        let missing_leaf = (self.lookup.flags)(binary)?.is_none();
        if missing_leaf
            && (modifiers
                || !binary
                    .rsplit_once(['$', '/'])
                    .map(|(outer, _)| (self.lookup.flags)(outer))
                    .transpose()?
                    .is_some_and(|flags| flags.is_some()))
        {
            return Ok(());
        }
        let mut segments = vec![(start, start)];
        let mut dot = first_end;
        while dot < self.pos && self.words[dot].1 == "." {
            let name = self.after_annotations(dot + 1);
            segments.push((dot, name));
            dot = self.type_arguments_end(name + 1).unwrap_or(name + 1);
        }
        let depth = if missing_leaf {
            0
        } else {
            self.inner_type_depth(binary)?
        };
        if modifiers {
            record_depth(depth.saturating_sub(segments.len() - 1));
        }
        let scoping = segments.len().saturating_sub(1 + depth);
        let leaf_dot = segments.last().map(|&(dot, _)| dot);
        let name_offset = self.words[start].0;
        // javac attributes an annotated leading package name as a type before checking scoping.
        let leading_missing = !modifiers
            && scoping > 0
            && annotations
                .iter()
                .any(|a| a.type_use.is_some() && a.offset.is_some_and(|o| o < name_offset))
            && (self.lookup.flags)(&self.qualified(self.words[start].1)?)?.is_none();
        let known_issues = self.checks.enter_issues.len();
        if leading_missing {
            self.missing_annotated_qualifier(start, self.words[start].1, &[])?;
        }
        for &(select, token) in segments[..scoping].iter().rev() {
            let begin = if select == start {
                0
            } else {
                self.words[select].0
            };
            let end = self.words[token].0;
            let group: Vec<_> = annotations
                .iter()
                .filter(|a| {
                    a.type_use.is_none() == modifiers
                        && a.offset.is_some_and(|o| begin <= o && o < end)
                })
                .cloned()
                .collect();
            if group.is_empty() {
                continue;
            }
            if leading_missing && select == start {
                return Ok(());
            }
            if self.checks.enter_issues[..known_issues]
                .iter()
                .any(|issue| {
                    issue.unresolved()
                        && segments.iter().any(|&(dot, _)| {
                            issue.offset == self.words[dot].0
                                && !(missing_leaf && Some(dot) == leaf_dot)
                        })
                })
            {
                return Ok(());
            }
            let offset = if modifiers {
                let &(last_dot, last_name) = segments.last().unwrap();
                if self.words[last_name + 1].1 == "<" {
                    self.words[last_name + 1].0
                } else if self.words[last_dot + 1].1 == "@" {
                    self.words[last_dot + 1].0
                } else {
                    self.words[last_dot].0
                }
            } else {
                self.words[select].0
            };
            self.checks
                .scoping_annotations
                .push(crate::annotation::ScopingAnnotations {
                    ty: crate::annotation::ScopingType::Resolved(leaf.clone()),
                    offset,
                    annotations: group,
                    modifiers,
                    dropped: annotations.iter().filter_map(|a| a.offset).collect(),
                });
            break;
        }
        Ok(())
    }

    pub(super) fn annotations(&mut self) -> Result<Vec<Annotation>> {
        let mut annotations = vec![];
        self.extend_annotations(&mut annotations)?;
        Ok(annotations)
    }
    pub(super) fn extend_annotations(&mut self, annotations: &mut Vec<Annotation>) -> Result<()> {
        self.read_annotations(annotations, None)
    }
    pub(super) fn read_annotations(
        &mut self,
        annotations: &mut Vec<Annotation>,
        target: Option<TypeTarget>,
    ) -> Result<()> {
        while self.peek() == "@" && !self.annotation_declaration() {
            self.pos += 1;
            if annotations.capacity() == 0 {
                annotations.reserve_exact(1);
            }
            annotations.push(self.annotation(annotations, target, false)?);
        }
        Ok(())
    }
    pub(super) fn annotation_declaration(&self) -> bool {
        self.peek() == "@" && self.words[self.pos + 1].1 == "interface"
    }

    pub(super) fn annotation_element_modifiers(
        &mut self,
        offset: usize,
        flags: u16,
        default_method: bool,
    ) {
        let invalid = [
            (PRIVATE, "private"),
            (PROTECTED, "protected"),
            (STATIC, "static"),
            (FINAL, "final"),
            (0x20, "synchronized"),
            (VOLATILE, "volatile"),
            (TRANSIENT, "transient"),
            (NATIVE, "native"),
            (STRICTFP, "strictfp"),
        ];
        let names: Vec<_> = invalid
            .iter()
            .filter_map(|(bit, word)| (flags & bit != 0).then_some(*word))
            .chain(default_method.then_some("default"))
            .collect();
        self.declaration_errors
            .push((offset, DeclarationError::IllegalModifier(names.join(","))));
    }

    pub(super) fn annotation_element(
        &mut self,
        ty: &Type,
        type_offset: usize,
        offset: usize,
    ) -> Result<Element> {
        let scalar = match ty {
            Type::Array(component, _) => component.as_ref(),
            other => other,
        };
        let legal = match scalar {
            Type::Object(name) if name == "java/lang/String" || name == "java/lang/Class" => true,
            Type::Object(name) => {
                (self.lookup.flags)(name)?.is_none_or(|f| f & (ANNOTATION | ENUM) != 0)
            }
            Type::Parameterized(name, _) => name == "java/lang/Class",
            _ => scalar.numeric() || *scalar == Type::Boolean,
        };
        if !legal {
            self.declaration_errors
                .push((type_offset, DeclarationError::AnnotationMemberType));
        }
        let default = if self.take("default") {
            let (value, site) = self.annotation_value_at(&mut 0, false)?;
            self.checks.annotation_defaults.push(DefaultSite {
                scope: self.lexical_class(),
                class: self.class_order.last().copied().unwrap_or(0),
                ty: ty.clone(),
                value: site,
            });
            ElementDefault::Source(value)
        } else {
            ElementDefault::Required
        };
        Ok(Element {
            offset: Some(offset),
            descriptor: ty.descriptor(),
            default,
        })
    }
}
