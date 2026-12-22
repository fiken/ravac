use super::*;
use crate::annotation::{Annotation, ElementDefault, TypeTarget, Value};
use crate::syntax::SourceChecks;

const ELEMENT_TYPE: &str = "java/lang/annotation/ElementType";
const ANNOTATION: &str = "java/lang/annotation/Annotation";

#[derive(Default)]
struct Completion {
    order: HashMap<String, usize>,
    last: String,
}

impl Completion {
    fn read(&mut self, name: &str, classes: &Classes<'_>) -> Result<()> {
        let mut name = name;
        while classes.loaded(name).is_none() {
            if classes.source_class(name).is_none() && !classes.missing.contains(name) {
                let mut path = classes.path.borrow_mut();
                if let Some(sigs) = &mut path.signatures
                    && sigs.file_name(name)?.is_some()
                {
                    break;
                }
                let file = format!("{name}.class");
                if path
                    .class_entry(name, &file, &format!("classes/{file}"), classes.libraries.modules.get())?
                    .is_some()
                {
                    break;
                }
            }
            if classes.source_class(name).is_some() {
                return Ok(());
            }
            let Some((owner, _)) = name.rsplit_once(['$', '/']) else {
                return Ok(());
            };
            name = owner;
        }
        if !self.order.contains_key(name) {
            self.order.insert(name.into(), self.order.len());
            self.last.clear();
            self.last.push_str(name);
        }
        Ok(())
    }

    fn annotations(
        &mut self,
        items: &[Annotation],
        header: bool,
        classes: &Classes<'_>,
    ) -> Result<()> {
        for a in items {
            if header && a.type_use.is_none()
                || a.type_use
                    .as_ref()
                    .is_some_and(|u| !matches!(u.target, TypeTarget::Parameter { .. }))
            {
                self.read(&a.name, classes)?;
            }
        }
        Ok(())
    }

    fn ty(&mut self, ty: &Type, classes: &Classes<'_>) -> Result<()> {
        if let Type::Intersection(bounds) = ty {
            for t in bounds {
                self.ty(t, classes)?;
            }
        } else {
            let mut deps = Vec::new();
            super::header_order::type_dependencies(ty, &mut deps);
            for name in deps {
                self.read(name, classes)?;
            }
        }
        Ok(())
    }

    fn bounds(&mut self, signature: Option<&str>, classes: &Classes<'_>) -> Result<()> {
        if let Some(params) = signature.and_then(crate::signature::declaration_parameters) {
            for (_, ty) in params {
                if let Type::Variable(_, bound) = ty {
                    self.ty(&bound, classes)?;
                }
            }
        }
        Ok(())
    }

    fn enter(
        classes: &Classes<'_>,
        units: &[Class],
        origins: &[usize],
        checks: &[SourceChecks],
    ) -> Result<Self> {
        let mut result = Self::default();
        result.read("java/lang/Object", classes)?;
        let mut declarations: Vec<_> = units
            .iter()
            .zip(origins)
            .filter_map(|(c, &file)| {
                let site = c.hierarchy_sites.as_ref()?;
                (c.local.is_none() && c.anonymous.is_none()).then_some((file, site.declaration, c))
            })
            .collect();
        declarations.sort_by_key(|(file, position, _)| (*file, *position));
        let mut previous = None;
        for (file, _, c) in declarations {
            if previous != Some(file) {
                for name in c.imports.imported_types(checks.get(file)) {
                    result.read(name, classes)?;
                }
                previous = Some(file);
            }
            result.annotations(&c.annotations, true, classes)?;
            for base in c.parent.iter().chain(&c.interfaces) {
                result.read(base, classes)?;
            }
            result.bounds(c.signature.as_deref(), classes)?;
            for component in c.components.iter().flatten() {
                result.ty(&component.ty, classes)?;
            }
            let mut members: Vec<_> = c
                .fields
                .iter()
                .map(|f| (f.offset.unwrap_or(0), &f.ty, &f.annotations, None))
                .chain(c.methods.iter().map(|m| {
                    (
                        m.source_span.as_deref().map_or(usize::MAX, |s| s.start),
                        &m.ret,
                        &m.annotations,
                        Some(m),
                    )
                }))
                .collect();
            members.sort_by_key(|m| m.0);
            for (_, ty, annotations, method) in members {
                result.annotations(annotations, false, classes)?;
                if let Some(m) = method {
                    result.bounds(m.binary_signature.as_deref(), classes)?;
                    for (_, ty) in &m.params {
                        result.ty(ty, classes)?;
                    }
                }
                result.ty(ty, classes)?;
                if let Some(m) = method {
                    for e in &m.exceptions {
                        result.read(e, classes)?;
                    }
                }
            }
        }
        Ok(result)
    }

    fn defaults(&mut self, units: &[Class], classes: &Classes<'_>) -> Result<()> {
        for c in units {
            let Some(def) = &c.definition else { continue };
            for m in &c.methods {
                if let Some(ElementDefault::Source(Value::Class(d))) =
                    def.elements.get(&m.name).map(|e| &e.default)
                    && let Some(ty) = crate::classpath::value_type(&mut d.as_str())
                {
                    self.ty(&ty, classes)?;
                }
            }
        }
        Ok(())
    }
}

impl Classes<'_> {
    fn diagnostic_classfile(&self, name: &str) -> Result<String> {
        if let Some(signatures) = &mut self.path.borrow_mut().signatures
            && let Some(file) = signatures.file_name(name)?
        {
            return Ok(format!("/{file}"));
        }
        Ok(format!("{}.class", name.rsplit('/').next().unwrap()))
    }

    /// Whether `report_unknown_targets` could report something.
    pub(super) fn has_unknown_targets(&self) -> bool {
        let names = self.unknown_target_classes.borrow().clone();
        if names.is_empty() {
            return false;
        }
        let Ok(Some(element_type)) = self.find(ELEMENT_TYPE) else {
            return true;
        };
        names.iter().filter(|name| self.source_class(name).is_none()).any(|name| {
            self.loaded(name).and_then(|class| class.definition.as_ref()).is_some_and(|def| {
                def.binary_target_checks
                    .iter()
                    .any(|t| !element_type.fields.iter().any(|f| &f.name == t))
            })
        })
    }

    pub fn report_unknown_targets(
        &self,
        start: usize,
        checks: &[SourceChecks],
        units: &[Class],
        origins: &[usize],
        raw: bool,
        lint: &mut crate::lint::Lint,
    ) -> Result<usize> {
        let raw = raw && !crate::console::rich();
        let count = self.unknown_target_classes.borrow().len();
        if start == count || lint.quiet && !lint.expected.active() {
            return Ok(count);
        }
        let element_type = self.get(ELEMENT_TYPE)?;
        let object_deprecated = self
            .get("java/lang/Object")?
            .methods
            .iter()
            .any(|m| m.deprecated);
        let names = self.unknown_target_classes.borrow();
        let unknown = |class: &str| {
            self.loaded(class)
                .unwrap()
                .definition
                .as_ref()
                .unwrap()
                .binary_target_checks
                .iter()
                .filter(|t| !element_type.fields.iter().any(|f| &f.name == *t))
        };
        let names: Vec<_> = names[start..count]
            .iter()
            .map(String::as_str)
            .filter(|n| self.source_class(n).is_none() && unknown(n).next().is_some())
            .collect();
        if names.is_empty() {
            return Ok(count);
        }

        // ClassReader decodes class file annotations first and @Target later when processing a
        // source use. Both warnings name the file whose read just finished.
        let mut completion = Completion::enter(self, units, origins, checks)?;
        let entered = completion.order.len();
        let mut used = HashSet::default();
        let mut metadata = Vec::new();
        let mut body = Vec::new();
        for site in checks.iter().flat_map(|c| &c.annotations) {
            if site.in_body {
                if names.contains(&&*site.name) && !body.contains(&&*site.name) {
                    body.push(&*site.name);
                }
                continue;
            }
            completion.read(&site.name, self)?;
            completion.read(ANNOTATION, self)?;
            if names.contains(&&*site.name) && used.insert(&*site.name) {
                metadata.push(&*site.name);
            }
        }
        completion.defaults(units, self)?;
        let mut enum_read = completion
            .order
            .get(ELEMENT_TYPE)
            .is_some_and(|pos| *pos < entered);
        let target_type = "java/lang/annotation/Target";
        let mut target_read = completion
            .order
            .get(target_type)
            .is_some_and(|pos| *pos < entered);
        // @Deprecated on Object.finalize and other declarations may complete Target and ElementType
        // before the member annotations.
        let mut queue = names;
        queue.sort_by_key(|n| completion.order.get(*n).copied().unwrap_or(usize::MAX));
        let mut warnings = Vec::new();
        let mut later = Vec::new();
        for name in queue {
            let early = completion.order.get(name).is_some_and(|pos| *pos < entered);
            if !early
                && (object_deprecated
                    || target_read
                    || completion.order.contains_key("java/lang/Deprecated"))
            {
                target_read = true;
                enum_read = true;
            }
            let file = if !enum_read {
                ELEMENT_TYPE
            } else if !target_read {
                target_type
            } else {
                name
            };
            enum_read = true;
            target_read = true;
            if completion.order.contains_key(name) {
                warnings.push((name, file.to_owned()));
            } else {
                later.push((name, file));
            }
        }
        warnings.extend(metadata.into_iter().map(|n| (n, completion.last.clone())));
        for (name, file) in later {
            warnings.push((name, file.to_owned()));
            completion.read(name, self)?;
            if body.contains(&name) && used.insert(name) {
                completion.read(ANNOTATION, self)?;
                warnings.push((name, completion.last.clone()));
            }
        }
        for name in body {
            if used.insert(name) {
                completion.read(ANNOTATION, self)?;
                warnings.push((name, completion.last.clone()));
            }
        }
        for (name, file) in warnings {
            for target in unknown(name) {
                let key = "compiler.warn.unknown.enum.constant";
                lint.expected.report(Some(key));
                if lint.quiet {
                    continue;
                }
                if lint.warning_count < lint.warning_limit.0 {
                    let message = if raw {
                        let file = self.diagnostic_classfile(&file)?;
                        format!("- {key}: {file}, java.lang.annotation.ElementType, {target}")
                    } else {
                        let args: [&dyn std::fmt::Display; 3] = [&"", &"ElementType", &target];
                        crate::lint::warn(false, None, key, &args)
                    };
                    lint.preview.warnings.push(lint.unpositioned(&message, raw));
                }
                lint.warning_count += 1;
            }
        }
        Ok(count)
    }
}
