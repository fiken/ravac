use super::{Code, Pool, attribute, count, u2};
use crate::classpath::Classes;
use crate::syntax::{Class, FINAL, Result, STATIC, SYNTHETIC};
use indexmap::{IndexMap, IndexSet};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Ord, PartialOrd, Eq, PartialEq)]
pub(crate) struct Site {
    after_selector: usize,
    start: usize,
}

impl Site {
    pub(crate) fn new(switch: &crate::syntax::Switch) -> Self {
        Self {
            after_selector: switch.groups.first().map_or(switch.end, |g| g.offset),
            start: switch.offset,
        }
    }
}

pub(crate) struct EnumMap {
    pub name: String,
    enums: IndexMap<String, MappedEnum>,
}

struct MappedEnum {
    field: String,
    constants: IndexSet<String>,
    first_use: Option<Site>,
}

impl Code {
    pub(crate) fn load_enum_map(&mut self, field: u16, owner: &str, source: Site) {
        self.enum_reads
            .push((self.position(), source, owner.to_owned()));
        self.indexed(0xb2, field, 1);
    }
}

impl Pool {
    pub(crate) fn retain_enum_maps(
        &mut self,
        methods: &mut [Option<Code>],
        class: &Class,
        classes: &Classes<'_>,
    ) -> Result<()> {
        if self.enum_map.is_none() {
            return Ok(());
        }
        let host = classes.nest_host(class)?;
        let mut maps = classes.enum_maps.borrow_mut();
        let map = maps.get_mut(&host.name).unwrap();
        let mut any = false;
        let synthetic = self
            .synthetic_methods
            .iter_mut()
            .chain(&mut self.access_methods)
            .map(|(_, code)| code);
        for code in methods.iter_mut().chain(synthetic).flatten() {
            if code.enum_reads.is_empty() {
                continue;
            }
            code.compact()?;
            for (_, offset, owner) in code.enum_reads.drain(..) {
                let mapped = map.enums.get_mut(&owner).unwrap();
                mapped.first_use = Some(mapped.first_use.map_or(offset, |old| old.min(offset)));
                any = true;
            }
        }
        if !any {
            self.enum_map = None;
        }
        Ok(())
    }
}

impl EnumMap {
    pub fn new(host: &Class, classes: &Classes<'_>) -> Self {
        let name = (1..)
            .map(|i| format!("{}${i}", host.name))
            .find(|name| classes.source_class(name).is_none())
            .unwrap();
        Self {
            name,
            enums: Default::default(),
        }
    }

    pub(super) fn used(&self) -> bool {
        self.enums.values().any(|e| e.first_use.is_some())
    }

    pub fn field(&mut self, owner: &str) -> &str {
        if !self.enums.contains_key(owner) {
            let mut field = format!("$SwitchMap${}", owner.replace('/', "$"));
            while self.enums.values().any(|e| e.field == field) {
                field.push('$');
            }
            self.enums.insert(
                owner.into(),
                MappedEnum {
                    field,
                    constants: Default::default(),
                    first_use: None,
                },
            );
        }
        &self.enums[owner].field
    }
    pub fn keys(&mut self, owner: &str, labels: &[(usize, String)]) -> Vec<(i32, usize)> {
        let constants = &mut self.enums.get_mut(owner).unwrap().constants;
        labels
            .iter()
            .map(|(group, label)| {
                let (index, _) = constants.insert_full(label.clone());
                (index as i32 + 1, *group)
            })
            .collect()
    }

    fn encode(&self, host: &Class, classes: &Classes<'_>) -> Result<Vec<u8>> {
        let mut pool = Pool::default();
        let mut body = vec![];
        u2(&mut body, SYNTHETIC | 0x20);
        let this = pool.class(&self.name);
        u2(&mut body, this);
        u2(&mut body, pool.class("java/lang/Object"));
        u2(&mut body, 0);
        let mut active: Vec<_> = self
            .enums
            .iter()
            .filter_map(|(owner, e)| Some((e.first_use?, owner, e)))
            .collect();
        active.sort_unstable_by_key(|&(offset, _, _)| std::cmp::Reverse(offset));
        count(&mut body, active.len())?;
        let mut code = Code::default();
        if classes.debug.lines {
            code.mark_line(
                active
                    .last()
                    .and_then(|(offset, _, _)| host.source.as_ref()?.line(offset.start)),
            );
        }
        for &(_, owner, mapped) in &active {
            let field = &mapped.field;
            u2(&mut body, STATIC | FINAL | SYNTHETIC);
            u2(&mut body, pool.utf(field));
            u2(&mut body, pool.utf("[I"));
            u2(&mut body, 0);
            let array = pool.field(&self.name, field, "[I");
            code.indexed(
                0xb8,
                pool.method(owner, "values", &format!("()[L{owner};")),
                1,
            );
            code.op(0xbe, 0);
            code.new_array("[I", &mut pool)?;
            code.indexed(0xb3, array, -1);
            let ordinal = pool.method(owner, "ordinal", "()I");
            let descriptor = format!("L{owner};");
            for (id, name) in mapped.constants.iter().enumerate() {
                let start = code.position();
                code.indexed(0xb2, array, 1);
                code.indexed(0xb2, pool.field(owner, name, &descriptor), 1);
                code.indexed(0xb6, ordinal, 0);
                code.integer(id as i32 + 1, &mut pool);
                code.op(0x4f, -3);
                let end = code.position();
                let next = code.jump(0xa7, 0);
                code.handler(start, end, "java/lang/NoSuchFieldError", vec![]);
                code.op(0x57, -1);
                code.land(next, vec![])?;
            }
        }
        code.op(0xb1, 0);
        u2(&mut body, 1);
        u2(&mut body, STATIC);
        u2(&mut body, pool.utf("<clinit>"));
        u2(&mut body, pool.utf("()V"));
        u2(&mut body, 1);
        attribute(&mut body, pool.utf("Code"), code.attribute(&mut pool)?)?;
        let source = host.source.as_ref().and_then(|s| s.file.as_deref());
        u2(
            &mut body,
            2 + u16::from(source.is_some()) + u16::from(classes.target_level >= 11),
        );
        if let Some(file) = source {
            attribute(
                &mut body,
                pool.utf("SourceFile"),
                pool.utf(file).to_be_bytes().to_vec(),
            )?;
        }
        let owner = pool.class(&host.name).to_be_bytes();
        attribute(
            &mut body,
            pool.utf("EnclosingMethod"),
            [owner, [0; 2]].concat(),
        )?;
        if classes.target_level >= 11 {
            attribute(&mut body, pool.utf("NestHost"), owner.to_vec())?;
        }
        let mut seen = std::collections::HashSet::new();
        let mut nested = vec![];
        for (_, name, _) in active {
            super::enter_inner(name, classes, &mut seen, &mut nested);
        }
        let mut inner = Vec::new();
        count(&mut inner, 1 + nested.len())?;
        for nested in nested {
            super::inner_class_entry(&mut inner, &mut pool, nested);
        }
        inner_entry(&mut inner, this);
        attribute(&mut body, pool.utf("InnerClasses"), inner)?;
        let mut bytes = vec![0xca, 0xfe, 0xba, 0xbe, 0, 0, 0, classes.target_level + 44];
        pool.write(&mut bytes)?;
        bytes.extend(body);
        Ok(bytes)
    }
}

pub(super) fn inner_entry(entries: &mut Vec<u8>, class: u16) {
    u2(entries, class);
    entries.extend([0; 4]);
    u2(entries, STATIC);
}

pub(crate) fn output(
    class: &Class,
    classes: &Classes<'_>,
    dest: &Path,
) -> Result<Option<(PathBuf, Vec<u8>)>> {
    classes
        .enum_maps
        .borrow()
        .get(&class.name)
        .filter(|map| map.used())
        .map(|map| {
            Ok((
                dest.join(format!("{}.class", map.name)),
                map.encode(class, classes)?,
            ))
        })
        .transpose()
}
