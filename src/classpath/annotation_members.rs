use super::{Classes, Result};
use crate::classformat::{
    ElementVisitor, Reader, Slot, TargetSite, text, type_target, walk_element, walk_pairs,
};
use crate::hash::{HashMap, HashSet};
use crate::lint::Lint;

pub(super) struct BinaryAnnotations {
    pub owner: String,
    pub path: String,
    pub references: References,
}

#[derive(Default)]
pub(super) struct References {
    pub members: Vec<(String, String)>,
    pub nested: HashMap<String, (String, String)>,
}

impl References {
    fn names<'a>(&'a self, ty: &'a str, classes: &Classes<'_>) -> (String, String) {
        let mut owner = ty;
        let mut missing = ty;
        let mut names = Vec::new();
        while let Some((outer, simple)) = self.nested.get(owner) {
            if names.len() >= self.nested.len() {
                break;
            }
            names.push(simple.as_str());
            owner = outer;
            if classes.find(outer).ok().flatten().is_none() {
                missing = outer;
            }
        }
        let mut display = classes.display_name(owner, true);
        for name in names.iter().rev() {
            display.push('.');
            display.push_str(name);
        }
        (display, missing.replace('/', "."))
    }
}

struct Collect<'a, 'p> {
    pool: &'a [Slot<'p>],
    members: &'a mut Vec<(String, String)>,
}

impl ElementVisitor for Collect<'_, '_> {
    fn element(&mut self, ty: u16, name: u16) -> Result<()> {
        let descriptor = text(self.pool, ty)?;
        let ty = descriptor
            .strip_prefix('L')
            .and_then(|v| v.strip_suffix(';'))
            .ok_or("invalid annotation type")?;
        if !matches!(
            ty,
            "jdk/Profile+Annotation"
                | "sun/Proprietary+Annotation"
                | crate::lint::preview::SIGNATURE_ANNOTATION
                | "jdk/internal/ValueBased+Annotation"
        ) {
            self.members
                .push((ty.into(), text(self.pool, name)?.into_owned()));
        }
        Ok(())
    }
}

pub(super) fn read(
    attribute: &str,
    data: &[u8],
    pool: &[Slot<'_>],
    members: &mut Vec<(String, String)>,
) -> Result<()> {
    let mut r = Reader(data);
    let visit = &mut Collect { pool, members };
    match attribute {
        "RuntimeVisibleAnnotations" | "RuntimeInvisibleAnnotations" => {
            read_list(&mut r, false, visit)
        }
        "RuntimeVisibleTypeAnnotations" | "RuntimeInvisibleTypeAnnotations" => {
            read_list(&mut r, true, visit)
        }
        "AnnotationDefault" => walk_element(&mut r, visit),
        _ => Ok(()),
    }
}

pub(super) fn read_parameters(
    lists: &mut [Reader<'_>],
    pool: &[Slot<'_>],
    members: &mut Vec<(String, String)>,
) -> Result<()> {
    let params = lists[0].u1()?;
    for list in &mut lists[1..] {
        if list.u1()? != params {
            return Err("inconsistent parameter annotation count".into());
        }
    }
    let visit = &mut Collect { pool, members };
    for _ in 0..params {
        for list in lists.iter_mut().rev() {
            read_list(list, false, visit)?;
        }
    }
    Ok(())
}

fn read_list(r: &mut Reader<'_>, typed: bool, visit: &mut impl ElementVisitor) -> Result<()> {
    for _ in 0..r.u2()? {
        if typed {
            let tag = r.u1()?;
            type_target(r, tag, TargetSite::Declaration)?;
        }
        let ty = r.u2()?;
        walk_pairs(r, ty, visit)?;
    }
    Ok(())
}

pub(super) fn identity_descriptor(slot: &Slot<'_>, historical: bool) -> bool {
    matches!(slot, Slot::Utf(b"Ljdk/internal/RequiresIdentity;"))
        || historical
            && matches!(
                slot,
                Slot::Utf(b"Ljdk/internal/RequiresIdentity+Annotation;")
            )
}

fn identity_annotation(
    target: Option<crate::annotation::TypeUse>,
) -> crate::annotation::Annotation {
    crate::annotation::Annotation {
        offset: None,
        type_use: target,
        from_component: false,
        bare_array: false,
        inner_depth: 0,
        values: vec![],
        name: crate::lint::identity::MARKER.into(),
    }
}

pub(super) fn identity_type_parameters(
    data: &[u8],
    pool: &[Slot<'_>],
    historical: bool,
    method: bool,
    out: &mut Vec<crate::annotation::Annotation>,
) -> Result<()> {
    use crate::annotation::{TypeTarget, TypeUse};
    let mut r = Reader(data);
    for _ in 0..r.u2()? {
        let tag = r.u1()?;
        let target = type_target(&mut r, tag, TargetSite::Declaration)?;
        let (info, root) = (target.info, target.path.is_empty());
        let ty = usize::from(r.u2()?);
        if tag == u8::from(method)
            && root
            && pool
                .get(ty)
                .is_some_and(|s| identity_descriptor(s, historical))
        {
            let target = TypeTarget::Parameter {
                method,
                index: u16::from(info[0]),
            };
            out.push(identity_annotation(Some(TypeUse {
                target,
                path: vec![],
            })));
        }
        super::skip_annotation_values(&mut r)?;
    }
    Ok(())
}

pub(super) fn identity_parameters(
    data: &[u8],
    pool: &[Slot<'_>],
    historical: bool,
) -> Result<Vec<Vec<crate::annotation::Annotation>>> {
    let mut r = Reader(data);
    let count = usize::from(r.u1()?);
    let mut parameters = Vec::new();
    for index in 0..count {
        for _ in 0..r.u2()? {
            let ty = usize::from(r.u2()?);
            if pool
                .get(ty)
                .is_some_and(|s| identity_descriptor(s, historical))
            {
                parameters.resize_with(count, Vec::new);
                parameters[index].push(identity_annotation(None));
            }
            super::skip_annotation_values(&mut r)?;
        }
    }
    Ok(parameters)
}

fn failure_cause(bytes: &[u8], ty: &str, error: &str, raw: bool) -> Result<String> {
    let mut r = Reader(bytes);
    if r.u4().ok() != Some(0xcafebabe) {
        return Ok(crate::messages::diag!(raw, "compiler.misc.illegal.start.of.class.file")
        .into());
    }
    r.bytes(4)?;
    let pool = crate::classformat::pool(&mut r)?;
    r.u2()?;
    let actual = super::pool_class(&pool, r.u2()?)?;
    if actual == ty {
        return Ok(error.into());
    }
    let actual = actual.replace('/', ".");
    Ok(crate::messages::diag!(raw, "compiler.misc.class.file.wrong.class", actual))
}

impl Classes<'_> {
    fn annotation_class_failure(&self, ty: &str, error: &str, raw: bool) -> String {
        let file = format!("{ty}.class");
        let detail = self.path.borrow_mut().read_class(ty, self.platform(), false, |bytes, entry, _| {
            let cause = match bytes {
                Ok(bytes) => failure_cause(bytes, ty, error, raw)?,
                Err(file) => {
                    crate::messages::diag!(raw, "compiler.misc.unable.to.access.file", file.cause)
                }
            };
            let path = entry.map_or_else(|| file.clone(), |e| e.classfile_path(&file));
            if raw {
                let basename = file.rsplit('/').next().unwrap();
                let file = crate::diagnostics::plain::file(basename, &path);
                Ok(format!("compiler.misc.bad.class.file.header: {file}, ({cause})"))
            } else {
                Ok(crate::messages::msg!("compiler.misc.bad.class.file.header", path, cause))
            }
        });
        detail.ok().flatten().unwrap_or_else(|| error.into())
    }

    /// Whether `report_annotation_members` reports nothing for the binary classes recorded from
    /// `from` on. Loads the annotations, which can record more classes.
    pub(super) fn quiet_annotation_members(&self, from: usize) -> bool {
        let next = |i| self.annotation_members.borrow().get(i).cloned();
        (from..).map_while(next).all(|binary| {
            self.source_class(&binary.owner).is_some()
                || binary
                    .references
                    .members
                    .iter()
                    .all(|(ty, name)| self.has_annotation_member(ty, name))
        })
    }

    /// Whether the classes recorded since the last call have something to report. The parser calls
    /// this before the source classes are known, so those are left to `load_order_matters`.
    pub fn new_order_matters(&self, checked: &mut usize) -> bool {
        let next = |i: &usize| self.annotation_members.borrow().get(*i).cloned();
        while let Some(binary) = next(checked) {
            *checked += 1;
            if !self.headers.contains_key(&binary.owner)
                && binary.references.members.iter().any(|(ty, name)| {
                    !self.headers.contains_key(ty) && !self.has_annotation_member(ty, name)
                })
            {
                return true;
            }
        }
        false
    }

    fn has_annotation_member(&self, ty: &str, name: &str) -> bool {
        self.find(ty).ok().flatten().is_some_and(|class| {
            class.methods.iter().any(|m| m.name == *name && m.params.is_empty())
        })
    }

    /// Whether the round has something to report, or sources to compile, in the order classes
    /// were loaded.
    pub fn load_order_matters(&self) -> bool {
        if !self.quiet_annotation_members(0) || self.has_unknown_targets() {
            return true;
        }
        let noise = self.libraries.noise();
        noise.pending_sources
            + noise.preview_classes
            + noise.newer_classes
            + noise.bad_classes
            > 0
    }

    /// Returns whether a class file loaded before attribution has a warning.
    pub fn report_annotation_members(&self, raw: bool, lint: &mut Lint) -> bool {
        if !self.lint_classfile {
            return false;
        }
        let mut entered = false;
        let raw = raw && !crate::console::rich();
        let mut index = 0;
        let mut missing = HashSet::default();
        loop {
            let Some(binary) = self.annotation_members.borrow().get(index).cloned() else {
                break;
            };
            index += 1;
            if self.source_class(&binary.owner).is_some() {
                continue;
            }
            for (ty, name) in &binary.references.members {
                let found = self.find(ty);
                let class = found.as_ref().ok().copied().flatten();
                if class.is_some_and(|c| {
                    c.methods
                        .iter()
                        .any(|m| m.name == *name && m.params.is_empty())
                }) {
                    continue;
                }
                let reason = class.is_none() && missing.insert(ty.clone());
                let key = if reason {
                    "compiler.warn.annotation.method.not.found.reason"
                } else {
                    "compiler.warn.annotation.method.not.found"
                };
                lint.expected.report(Some(key));
                if lint.quiet {
                    continue;
                }
                if lint.warning_count < lint.warning_limit.0 {
                    let (owner, missing_name) = binary.references.names(ty, self);
                    let reason = if reason {
                        Some(if let Err(error) = found {
                            self.annotation_class_failure(ty, &error, raw)
                        } else {
                            crate::messages::diag!(raw, "compiler.misc.class.file.not.found", missing_name)
                        })
                    } else {
                        None
                    };
                    let message = if raw {
                        let file = binary.owner.rsplit('/').next().unwrap();
                        let reason = reason.map_or_else(String::new, |r| format!(", ({r})"));
                        format!("{file}.class:-:-: {key}: {owner}, {name}{reason}")
                    } else {
                        let simple = owner.rsplit('.').next().unwrap();
                        let category = (self.compiler_level >= 25).then_some("classfile");
                        let mut args: Vec<&dyn std::fmt::Display> = vec![&simple, name];
                        if let Some(reason) = &reason {
                            args.push(reason);
                        }
                        let warning = crate::lint::warn(false, category, key, &args);
                        format!("{}: {warning}", binary.path)
                    };
                    lint.preview.warnings.push(message);
                }
                lint.warning_count += 1;
                entered |= index <= self.entered_class_files.0;
            }
        }
        entered
    }
}
