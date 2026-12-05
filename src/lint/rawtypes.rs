use crate::annotation::Annotation;
use crate::classfile::AnnotationScope;
use crate::classpath::Classes;

pub(crate) struct RawAnnotation {
    pub depth: usize,
    pub annotation: Annotation,
    pub scope: Option<String>,
}

impl RawAnnotation {
    fn display(&self, classes: &Classes<'_>) -> Option<String> {
        let a = &self.annotation;
        let targets = classes
            .find(&a.name)
            .ok()??
            .definition
            .as_ref()?
            .targets
            .as_ref()?;
        if !targets.contains("TYPE_USE") {
            return None;
        }
        let scope = self
            .scope
            .as_ref()
            .and_then(|n| classes.find(n).ok().flatten())
            .map(|c| AnnotationScope::new(c, 0));
        Some(a.display(classes, scope))
    }
}

pub(super) fn message(
    classes: &Classes<'_>,
    name: &str,
    annotations: &[RawAnnotation],
    raw: bool,
) -> Option<String> {
    let mut class = classes.find(name).ok()??;
    let mut path = vec![class];
    while let Some(outer) = class
        .outer_instance()
        .filter(|_| class.member_name.is_some())
    {
        class = classes.find(outer).ok()??;
        path.push(class);
    }

    let mut usage = String::new();
    let mut declaration = String::new();
    let mut generic = false;
    for (depth, class) in path.into_iter().rev().enumerate() {
        let part = if depth == 0 {
            classes.qualified_name(&class.name)
        } else {
            usage.push('.');
            declaration.push('.');
            class.member_name.clone()?
        };
        let mut prefix = annotations
            .iter()
            .filter(|a| a.depth == depth)
            .filter_map(|a| a.display(classes))
            .peekable();
        if prefix.peek().is_some() {
            usage.push_str(&prefix.collect::<Vec<_>>().join(","));
            usage.push(' ');
        }
        usage.push_str(&part);
        declaration.push_str(&part);
        if let Some((params, _)) = class
            .signature
            .as_deref()
            .and_then(crate::signature::formals)
            && !params.is_empty()
        {
            generic = true;
            declaration.push('<');
            declaration.push_str(
                &params
                    .into_iter()
                    .map(|(name, _)| name)
                    .collect::<Vec<_>>()
                    .join(","),
            );
            declaration.push('>');
        }
    }
    generic.then(|| if raw {
        format!("compiler.warn.raw.class.use: {usage}, {declaration}")
    } else {
        format!("warning: [rawtypes] found raw type: {usage} (missing type arguments for {declaration})")
    })
}
