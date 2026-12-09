use super::{Definition, ElementDefault, Retention, UseSite};
use crate::classpath::Classes;
use crate::hash::HashMap;
use crate::syntax::{Class, Result};

impl Retention {
    fn name(self) -> &'static str {
        match self {
            Self::Source => "SOURCE",
            Self::Class => "CLASS",
            Self::Runtime => "RUNTIME",
        }
    }
}

fn compatible_targets(repeated: &Definition, container: &Definition) -> bool {
    const DECLARATIONS: [&str; 10] = [
        "PACKAGE",
        "TYPE",
        "FIELD",
        "METHOD",
        "CONSTRUCTOR",
        "ANNOTATION_TYPE",
        "LOCAL_VARIABLE",
        "PARAMETER",
        "MODULE",
        "RECORD_COMPONENT",
    ];
    let includes = |target: &str| {
        repeated.targets.as_ref().map_or_else(
            || DECLARATIONS.contains(&target),
            |targets| targets.contains(target),
        )
    };
    let permits = |target: &str| {
        includes(target)
            || (target == "ANNOTATION_TYPE" && includes("TYPE"))
            || (matches!(target, "TYPE" | "ANNOTATION_TYPE" | "TYPE_PARAMETER")
                && includes("TYPE_USE"))
    };
    match &container.targets {
        Some(targets) => targets.iter().all(|t| permits(t)),
        None => DECLARATIONS.into_iter().all(permits),
    }
}

fn message(raw: bool, kind: &str, args: String) -> String {
    if raw {
        format!("compiler.err.invalid.repeatable.annotation.{kind}: {args}")
    } else {
        format!("invalid @Repeatable container ({kind}): {args}")
    }
}

fn value_error(
    classes: &Classes<'_>,
    repeated: &Class,
    container: &Class,
    raw: bool,
) -> Option<String> {
    let value = container
        .methods
        .iter()
        .find(|m| m.name == "value" && m.params.is_empty());
    let Some(value) = value else {
        return Some(message(
            raw,
            "no.value",
            classes.qualified_name(&container.name),
        ));
    };
    if value.ret.descriptor() == format!("[L{};", repeated.name) {
        return None;
    }
    let ret = crate::diagnostics::print_types(classes, std::slice::from_ref(&value.ret));
    Some(message(
        raw,
        "value.return",
        format!(
            "{}, {ret}, {}[]",
            classes.qualified_name(&container.name),
            classes.qualified_name(&repeated.name)
        ),
    ))
}

fn required_extra<'a>(container: &'a Class, def: &Definition) -> Option<&'a str> {
    container
        .methods
        .iter()
        .rev()
        .map(|m| m.name.as_str())
        .find(|&n| {
            n != "value"
                && def
                    .elements
                    .get(n)
                    .is_some_and(|e| matches!(e.default, ElementDefault::Required))
        })
}

pub fn check_containers(
    units: &[Class],
    classes: &Classes<'_>,
    raw: bool,
    mut report: impl FnMut(usize, usize, String),
) -> Result<()> {
    for (unit, repeated) in units.iter().enumerate() {
        let Some(def) = &repeated.definition else {
            continue;
        };
        let (Some(offset), Some(name)) = (def.repeatable_offset, &def.container) else {
            continue;
        };
        let Some(container) = classes.find(name)? else {
            continue;
        };
        let cn = || classes.qualified_name(name);
        let rn = || classes.qualified_name(&repeated.name);
        let Some(cd) = &container.definition else {
            // javac's Annotate rejects the value unless it is an Annotation.
            if classes.is_subtype(name, "java/lang/annotation/Annotation")? {
                report(unit, offset, format!("{} is not an annotation type", cn()));
            }
            continue;
        };
        let error = if let Some(error) = value_error(classes, repeated, container, raw) {
            error
        } else if cd.retention < def.retention {
            message(
                raw,
                "retention",
                format!(
                    "{}, {}, {}, {}",
                    cn(),
                    cd.retention.name(),
                    rn(),
                    def.retention.name()
                ),
            )
        } else if def.documented && !cd.documented {
            message(raw, "not.documented", format!("{}, {}", cn(), rn()))
        } else if def.inherited && !cd.inherited {
            message(raw, "not.inherited", format!("{}, {}", cn(), rn()))
        } else if !compatible_targets(def, cd) {
            message(raw, "incompatible.target", format!("{}, {}", cn(), rn()))
        } else if let Some(key) = required_extra(container, cd) {
            message(raw, "elem.nondefault", format!("{}, {key}()", cn()))
        } else {
            continue;
        };
        report(unit, offset, error);
    }
    Ok(())
}

pub(super) fn check_groups(
    uses: &[UseSite],
    order: &[super::RepeatedGroup],
    sites: &HashMap<usize, super::targets::Site<'_>>,
    classes: &Classes<'_>,
    raw: bool,
    mut report: impl FnMut(&UseSite, Option<usize>, usize, String),
) -> Result<()> {
    let mut groups: HashMap<_, Vec<&UseSite>> = order
        .iter()
        .map(|group| (group.offset, Vec::new()))
        .collect();
    if groups.is_empty() {
        return Ok(());
    }
    for site in uses {
        if let Some(group) = groups.get_mut(&site.group) {
            group.push(site)
        }
    }
    for key in order {
        let Some(group) = groups.remove(&key.offset) else {
            continue;
        };
        for first in group.iter().filter(|s| !s.repeated) {
            if !group.iter().any(|s| s.repeated && s.name == first.name) {
                continue;
            }
            let Some(repeated) = classes.find(&first.name)? else {
                continue;
            };
            let Some(def) = &repeated.definition else {
                continue;
            };
            let mut report = |offset, message| report(first, key.body_anchor, offset, message);
            let occurrences = || group.iter().filter(|s| s.name == first.name);
            let rn = || classes.qualified_name(&first.name);
            let Some(container_name) = &def.container else {
                for s in occurrences() {
                    if def.repeatable_offset.is_some() {
                        report(
                            s.offset,
                            if raw {
                                format!("compiler.err.invalid.repeatable.annotation: {}", rn())
                            } else {
                                format!("invalid @Repeatable on {}", rn())
                            },
                        );
                    } else if s.repeated {
                        report(
                            s.offset,
                            if raw {
                                format!(
                                    "compiler.err.duplicate.annotation.missing.container: {}",
                                    rn()
                                )
                            } else {
                                format!("@{} is not repeatable", rn())
                            },
                        );
                    }
                }
                continue;
            };
            let Some(container) = classes.find(container_name)? else {
                continue;
            };
            if let Some(error) = value_error(classes, repeated, container, raw) {
                for s in occurrences() {
                    report(s.offset, error.clone())
                }
                continue;
            }
            let Some(cd) = &container.definition else {
                continue;
            };
            if let Some(place) = super::targets::placement(first, sites)
                && let Some(error) = place.check(cd, container_name, true, raw, classes)
            {
                report(first.offset, error);
            }
            if required_extra(container, cd).is_some() {
                report(
                    first.offset,
                    if raw {
                        format!(
                            "compiler.err.duplicate.annotation.invalid.repeated: {}",
                            rn()
                        )
                    } else {
                        format!("container for @{} requires additional values", rn())
                    },
                );
            }
            if **container_name != *first.name
                && let Some(explicit) = group.iter().find(|s| *s.name == **container_name)
            {
                report(
                    explicit.offset,
                    message(
                        raw,
                        "repeated.and.container.present",
                        classes.qualified_name(container_name),
                    ),
                );
            }
        }
    }
    Ok(())
}
