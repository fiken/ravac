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
        let modifier = if self.take("sealed") {
            Sealing::Sealed(vec![])
        } else if matches!(
            self.words.get(self.pos..self.pos + 3),
            Some([(i, "non"), (j, "-"), (k, "sealed")]) if *j == i + 3 && *k == j + 1
        ) {
            self.pos += 3;
            Sealing::NonSealed
        } else {
            return Ok(false);
        };
        self.require_feature("sealed.classes", start, 17);
        if !matches!(sealing, Sealing::Open) {
            return Err("conflicting sealed modifiers".into());
        }
        *sealing = modifier;
        Ok(true)
    }

    pub(super) fn permits_clause(&mut self, class: &mut Class, mut sealing: Sealing) -> Result<()> {
        if !matches!(sealing, Sealing::Open) && class.flags & (FINAL | ANNOTATION) != 0 {
            return Err("sealed modifier on final or annotation type".into());
        }
        if self.take("permits") {
            let Sealing::Sealed(names) = &mut sealing else {
                return Err("permits clause requires a sealed type".into());
            };
            loop {
                let start = self.pos;
                let name = self.type_name()?;
                if let Some(sites) = &mut class.hierarchy_sites {
                    sites
                        .permits
                        .push(self.type_tree_position(start, self.pos, false));
                }
                if names.contains(&name) {
                    return Err(format!("duplicate permitted subtype {name}"));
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
    for i in 0..classes.len() {
        let parent = &classes[i];
        if matches!(&parent.sealing, Sealing::Sealed(names) if names.is_empty()) {
            let names: Vec<_> = classes
                .iter()
                .filter(|c| c.anonymous.is_none() && c.directly_extends(&parent.name))
                .map(|c| c.name.clone())
                .collect();
            if names.is_empty() {
                return Err(format!("no permitted subtypes for {}", parent.name));
            }
            classes[i].sealing = Sealing::Sealed(names);
        }
    }
    Ok(())
}
