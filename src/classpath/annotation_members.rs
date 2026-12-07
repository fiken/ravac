use super::{Classes, Reader, Result, Slot, text};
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
        let mut display = classes.qualified_name(owner);
        for name in names.iter().rev() {
            display.push('.');
            display.push_str(name);
        }
        (display, missing.replace('/', "."))
    }
}

fn collect<'a>(
    pool: &'a [Slot<'_>],
    members: &'a mut Vec<(String, String)>,
) -> impl FnMut(u16, u16) -> Result<()> + 'a {
    move |ty, name| {
        let descriptor = text(pool, ty)?;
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
            members.push((ty.into(), text(pool, name)?.into_owned()));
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
    let visit = &mut collect(pool, members);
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
    let visit = &mut collect(pool, members);
    for _ in 0..params {
        for list in lists.iter_mut().rev() {
            read_list(list, false, visit)?;
        }
    }
    Ok(())
}

fn read_list(
    r: &mut Reader<'_>,
    typed: bool,
    visit: &mut impl FnMut(u16, u16) -> Result<()>,
) -> Result<()> {
    for _ in 0..r.u2()? {
        if typed {
            let tag = r.u1()?;
            skip_type_target(r, tag)?;
        }
        let ty = r.u2()?;
        walk_values(r, ty, visit)?;
    }
    Ok(())
}

fn skip_type_target<'a>(r: &mut Reader<'a>, tag: u8) -> Result<(&'a [u8], bool)> {
    let size = match tag {
        0x00 | 0x01 | 0x16 => 1,
        0x10..=0x12 | 0x17 => 2,
        0x13..=0x15 => 0,
        tag => return Err(format!("invalid declaration type annotation target {tag}")),
    };
    let info = r.bytes(size)?;
    let path = usize::from(r.u1()?);
    r.bytes(2 * path)?;
    Ok((info, path == 0))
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
        let (info, root) = skip_type_target(&mut r, tag)?;
        let ty = usize::from(r.u2()?);
        if tag == u8::from(method)
            && root
            && pool
                .get(ty)
                .is_some_and(|s| identity_descriptor(s, historical))
        {
            let target = TypeTarget::Parameter {
                method,
                index: info[0],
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

pub(super) fn walk_values(
    r: &mut Reader<'_>,
    ty: u16,
    visit: &mut impl FnMut(u16, u16) -> Result<()>,
) -> Result<()> {
    for _ in 0..r.u2()? {
        visit(ty, r.u2()?)?;
        walk_element(r, visit)?;
    }
    Ok(())
}

pub(super) fn walk_element(
    r: &mut Reader<'_>,
    visit: &mut impl FnMut(u16, u16) -> Result<()>,
) -> Result<()> {
    match r.u1()? {
        b'e' => {
            r.bytes(4)?;
        }
        b'@' => {
            let ty = r.u2()?;
            walk_values(r, ty, visit)?;
        }
        b'[' => {
            for _ in 0..r.u2()? {
                walk_element(r, visit)?;
            }
        }
        b'B' | b'C' | b'D' | b'F' | b'I' | b'J' | b'S' | b'Z' | b's' | b'c' => {
            r.bytes(2)?;
        }
        tag => return Err(format!("unknown annotation element tag {tag}")),
    }
    Ok(())
}

fn failure_cause(bytes: &[u8], ty: &str, error: &str, raw: bool) -> Result<String> {
    let mut r = Reader(bytes);
    if r.u4().ok() != Some(0xcafebabe) {
        return Ok(if raw {
            "compiler.misc.illegal.start.of.class.file"
        } else {
            "illegal start of class file"
        }
        .into());
    }
    r.bytes(4)?;
    let pool = super::pool(&mut r)?;
    r.u2()?;
    let actual = super::pool_class(&pool, r.u2()?)?;
    if actual == ty {
        return Ok(error.into());
    }
    let actual = actual.replace('/', ".");
    Ok(if raw {
        format!("compiler.misc.class.file.wrong.class: {actual}")
    } else {
        format!("class file contains wrong class: {actual}")
    })
}

impl Classes<'_> {
    fn annotation_class_failure(&self, ty: &str, error: &str, raw: bool) -> String {
        let file = format!("{ty}.class");
        let detail = self.path.borrow_mut().read_class(ty, self.system_count, false, |bytes, entry| {
            let cause = failure_cause(bytes, ty, error, raw)?;
            if raw {
                let basename = file.rsplit('/').next().unwrap();
                Ok(format!("compiler.misc.bad.class.file.header: {basename}, ({cause})"))
            } else {
                let path = entry.map_or_else(|| file.clone(), |e| e.classfile_path(&file));
                Ok(format!("bad class file: {path}\n    {cause}\n    Please remove or make sure it appears in the correct subdirectory of the classpath."))
            }
        });
        detail.ok().flatten().unwrap_or_else(|| error.into())
    }

    pub fn report_annotation_members(&self, raw: bool, lint: &mut Lint) {
        if !self.lint_classfile {
            return;
        }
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
                        } else if raw {
                            format!("compiler.misc.class.file.not.found: {missing_name}")
                        } else {
                            format!("class file for {missing_name} not found")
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
                        let reason = reason.map_or_else(String::new, |r| format!(": {r}"));
                        let category = if self.compiler_level >= 25 {
                            "[classfile] "
                        } else {
                            ""
                        };
                        format!(
                            "{}: warning: {category}Cannot find annotation method '{name}()' in type '{simple}'{reason}",
                            binary.path
                        )
                    };
                    lint.preview.warnings.push(message);
                }
                lint.warning_count += 1;
            }
        }
    }
}
