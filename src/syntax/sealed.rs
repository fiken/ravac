use super::*;

pub enum Sealing {
    Open,
    NonSealed,
    Sealed(Vec<String>),
}

impl Parser<'_> {
    pub(super) fn sealing_modifier(&mut self, sealing: &mut Sealing) -> Result<bool> {
        let start = self.pos;
        if self.release < 17
            && self.peek() == "sealed"
            && self
                .words
                .get(start + 1)
                .is_some_and(|(_, next)| identifier(next) || matches!(*next, "[" | "<" | "." | "("))
        {
            return Ok(false);
        }
        let modifier = if self.peek() == "sealed" && self.allowed_after_sealing(start + 1, false) {
            self.pos += 1;
            Sealing::Sealed(vec![])
        } else if self.non_sealed_at(start) && self.allowed_after_sealing(start + 3, true) {
            self.pos += 3;
            Sealing::NonSealed
        } else {
            return Ok(false);
        };
        self.require_feature("sealed.classes", start, 17);
        match (&*sealing, &modifier) {
            (Sealing::Open, _) => *sealing = modifier,
            (Sealing::Sealed(_), Sealing::Sealed(_)) | (Sealing::NonSealed, Sealing::NonSealed) => {
                self.report_syntax_error(self.words[start].0, DeclarationError::RepeatedModifier);
            }
            _ => {
                self.sealing_conflict = true;
                *sealing = Sealing::Sealed(vec![]);
            }
        }
        Ok(true)
    }

    fn non_sealed_at(&self, at: usize) -> bool {
        matches!(
            self.words.get(at..at + 3),
            Some([(i, "non"), (j, "-"), (k, "sealed")]) if *j == i + 3 && *k == j + 1
        )
    }

    /// javac reports `sealed` or `non-sealed` before a local class and parses the class.
    pub(super) fn skip_local_sealing(&mut self) {
        let non_sealed = self.non_sealed_at(self.pos);
        if !non_sealed && self.peek() != "sealed" {
            return;
        }
        let next = self.pos + if non_sealed { 3 } else { 1 };
        let allowed = match self.words.get(next).map_or("", |w| w.1) {
            "@" => {
                non_sealed
                    || self
                        .words
                        .get(self.pos + 2)
                        .is_none_or(|w| w.1 != "interface")
            }
            "abstract" | "final" | "strictfp" | "class" | "interface" | "enum" => true,
            _ => false,
        };
        if allowed {
            let offset = self.words[self.pos].0;
            self.report_syntax_error(offset, DeclarationError::SealedLocalClass);
            self.pos = next;
        }
    }

    /// javac's `allowedAfterSealedOrNonSealed` for a member or top-level declaration.
    fn allowed_after_sealing(&self, next: usize, non_sealed: bool) -> bool {
        match self.words.get(next).map_or("", |w| w.1) {
            "@" => {
                non_sealed
                    || self
                        .words
                        .get(self.pos + 2)
                        .is_none_or(|w| w.1 != "interface")
            }
            "public" | "protected" | "private" | "abstract" | "static" | "final" | "strictfp"
            | "class" | "interface" | "enum" => true,
            "sealed" => true,
            _ => self.non_sealed_at(next),
        }
    }

    pub(super) fn permits_clause(&mut self, class: &mut Class, mut sealing: Sealing) -> Result<()> {
        let conflict = std::mem::take(&mut self.sealing_conflict);
        if !matches!(sealing, Sealing::Open) {
            if class.flags & ANNOTATION != 0 && matches!(sealing, Sealing::Sealed(_)) {
                return Err("sealed modifier on annotation type".into());
            }
            let modifier = if matches!(sealing, Sealing::Sealed(_)) {
                "sealed"
            } else {
                "non-sealed"
            };
            // javac's `Check.checkFlags` when entering the class.
            let error = if class.flags & ENUM != 0 {
                sealing = Sealing::Open;
                Some(DeclarationError::IllegalModifier(modifier.into()))
            } else if class.flags & FINAL != 0 {
                Some(DeclarationError::ConflictingModifiers("final", modifier))
            } else if conflict {
                Some(DeclarationError::ConflictingModifiers(
                    "sealed",
                    "non-sealed",
                ))
            } else {
                None
            };
            if let (Some(error), Some(sites)) = (error, &class.hierarchy_sites) {
                self.declaration_errors.push((sites.declaration, error));
            }
        }
        if self.peek() == "permits" && !matches!(sealing, Sealing::Sealed(_)) {
            let kind = if class.flags & INTERFACE != 0 {
                "interface"
            } else {
                "class"
            };
            self.report_syntax_error(
                self.words[self.pos].0,
                DeclarationError::PermitsWithoutSealed(kind),
            );
            sealing = Sealing::Sealed(vec![]);
        }
        if self.take("permits") {
            let Sealing::Sealed(names) = &mut sealing else {
                unreachable!();
            };
            loop {
                let start = self.pos;
                // Like supertypes, permitted subclasses resolve outside the class's members.
                let owner = self.imports.lexical_owners.pop();
                let name = self.type_name();
                self.imports.lexical_owners.extend(owner);
                let name = match name {
                    Ok(name) => name,
                    // javac's `qualident` reports the name and the class goes on.
                    Err(_) if self.recover_syntax_error() => break,
                    Err(error) => return Err(error),
                };
                if let Some(sites) = &mut class.hierarchy_sites {
                    sites
                        .permits
                        .push(self.type_tree_position(start, self.pos, false));
                }
                if let Some(reads) = &mut self.checks.header_reads {
                    reads
                        .permits
                        .entry(class.name.clone())
                        .or_default()
                        .push(name.clone());
                }
                names.push(name);
                if !self.take(",") {
                    break;
                }
            }
        }
        class.sealing = sealing;
        Ok(())
    }
}

impl Class {
    pub fn directly_extends(&self, parent: &str) -> bool {
        self.parent.as_deref() == Some(parent) || self.interfaces.iter().any(|n| n == parent)
    }
}

pub(super) fn infer_permits(classes: &mut [Class]) -> Result<()> {
    // Local and anonymous classes, and classes inside them, are never permitted implicitly.
    fn local<'a>(classes: &'a [Class], mut class: &'a Class) -> bool {
        loop {
            if class.local.is_some() || class.anonymous.is_some() {
                return true;
            }
            match class
                .enclosing
                .as_deref()
                .and_then(|e| classes.iter().find(|c| c.name == e))
            {
                Some(enclosing) => class = enclosing,
                None => return false,
            }
        }
    }
    let mut inferred = vec![];
    for (i, parent) in classes.iter().enumerate() {
        if matches!(&parent.sealing, Sealing::Sealed(names) if names.is_empty()) {
            let names: Vec<_> = classes
                .iter()
                .filter(|c| !local(classes, c) && c.directly_extends(&parent.name))
                .map(|c| c.name.clone())
                .collect();
            inferred.push((i, names));
        }
    }
    for (i, names) in inferred {
        classes[i].sealing = Sealing::Sealed(names);
    }
    Ok(())
}
