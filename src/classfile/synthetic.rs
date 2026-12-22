use super::{ClassGen, Code, attribute, count, u2};
use crate::classpath::Classes;
use crate::syntax::{Class, FINAL, Result, STATIC, SYNTHETIC};
use indexmap::{IndexMap, IndexSet};
use std::path::{Path, PathBuf};

/// When javac's `Lower` reaches a switch: by its end, as it translates the operands first. Before
/// JDK 24, `LambdaToMethod` had moved lambda bodies to the end of the class.
#[derive(Clone, Copy, Ord, PartialOrd, Eq, PartialEq)]
pub(crate) struct Site {
    class_end: usize,
    lambda: usize,
    end: usize,
    start: usize,
}

impl Site {
    pub(crate) fn new(switch: &crate::syntax::Switch) -> Self {
        Self {
            class_end: switch.end,
            lambda: 0,
            end: switch.end,
            start: switch.offset,
        }
    }
}

pub(crate) struct Helper {
    pub name: String,
    enums: IndexMap<String, MappedEnum>,
    constructor_tag: bool,
    /// javac's `Lower.assertionsDisabledClass`: holds `$assertionsDisabled` for interfaces, set
    /// up at the first `assert`.
    assertions: Option<usize>,
    settled: bool,
}

struct MappedEnum {
    field: String,
    constants: IndexSet<String>,
    first_use: Option<Site>,
    switches: Vec<(Site, Vec<String>)>,
    /// The final key by provisional key, if they differ.
    keys: Option<Vec<i32>>,
}

/// A switch on the keys of `$SwitchMap$`.
#[derive(Clone)]
pub(super) struct EnumSwitch {
    owner: String,
    site: Site,
    labels: Vec<String>,
}

pub(super) enum Use {
    EnumMap { owner: String, site: Site },
    EnumSwitch(EnumSwitch),
    Constructor { owner: String, index: usize },
}

impl Code {
    pub(crate) fn load_enum_map(&mut self, field: u16, owner: &str, site: Site) {
        self.helper_uses.push((
            self.position(),
            Use::EnumMap {
                owner: owner.into(),
                site,
            },
        ));
        self.indexed(0xb2, field, 1);
    }

    /// Notes that the next instruction switches on the provisional keys of `labels`.
    pub(crate) fn enum_switch(&mut self, owner: &str, site: Site, labels: &[(usize, String)]) {
        let labels = labels.iter().map(|(_, label)| label.clone()).collect();
        let owner = owner.into();
        let usage = Use::EnumSwitch(EnumSwitch { owner, site, labels });
        self.helper_uses.push((self.position(), usage));
    }

    pub(crate) fn constructor_access(&mut self, owner: &str, index: usize) {
        self.helper_uses.push((
            self.position(),
            Use::Constructor {
                owner: owner.into(),
                index,
            },
        ));
        self.op(0x01, 1);
    }
}

impl ClassGen {
    pub(crate) fn retain_helper_uses(
        &mut self,
        methods: &mut [Option<Code>],
        class: &Class,
        classes: &Classes<'_>,
    ) -> Result<()> {
        if self.enum_map.is_none() && classes.target_level >= 11 {
            return Ok(());
        }
        let mut has_map = false;
        let synthetic = self
            .synthetic_methods
            .iter_mut()
            .chain(&mut self.access_methods)
            .map(|(_, code)| code);
        let class_end = class.hierarchy_sites.as_ref().map(|s| s.end);
        let class_end = class_end.filter(|_| classes.compiler_level < 24);
        for (i, code) in methods.iter_mut().chain(synthetic).enumerate() {
            let Some(code) = code else { continue };
            if code.helper_uses.is_empty() {
                continue;
            }
            code.compact()?;
            let host = classes.nest_host(class)?;
            let mut helpers = classes.synthetic_helpers.borrow_mut();
            let lambda = code.lambda_site.and(class_end);
            let reached = |site: Site| match lambda {
                Some(class_end) => Site { class_end, lambda: i + 1, ..site },
                None => site,
            };
            for (pc, usage) in code.helper_uses.drain(..) {
                match usage {
                    Use::EnumSwitch(switch) => {
                        let enums = &mut helpers.get_mut(&host.name).unwrap().enums;
                        let mapped = enums.get_mut(&switch.owner).unwrap();
                        mapped.switches.push((reached(switch.site), switch.labels.clone()));
                        code.enum_switches.push((pc, switch));
                    }
                    Use::EnumMap { owner, site } => {
                        let mapped = helpers
                            .get_mut(&host.name)
                            .unwrap()
                            .enums
                            .get_mut(&owner)
                            .unwrap();
                        let site = reached(site);
                        mapped.first_use = Some(mapped.first_use.map_or(site, |old| old.min(site)));
                        has_map = true;
                    }
                    Use::Constructor { owner, index } => {
                        let owner = classes.get(&owner)?;
                        let mut calls = owner.protected_calls.borrow_mut();
                        calls[index].used = true;
                        if let Some(helper) = helpers.get_mut(&host.name)
                            && calls[index].bridge.params.last().is_some_and(|(_, t)| {
                                t.class_name().as_deref() == Some(&helper.name)
                            })
                        {
                            helper.constructor_tag = true;
                        }
                    }
                }
            }
        }
        if !has_map {
            self.enum_map = None;
        }
        Ok(())
    }
}

/// Gives the switches of `class` the keys in the order of `Lower`. The whole nest is compiled.
pub(crate) fn settle_keys(
    class: &Class,
    classes: &Classes<'_>,
    pool: &mut ClassGen,
    methods: &mut [Option<Code>],
) -> Result<()> {
    if pool.enum_map.is_none() {
        return Ok(());
    }
    let host = classes.nest_host(class)?;
    let mut helpers = classes.synthetic_helpers.borrow_mut();
    let Some(helper) = helpers.get_mut(&host.name) else {
        return Ok(());
    };
    helper.settle();
    let synthetic = pool.synthetic_methods.iter_mut().map(|(_, code)| code);
    for code in methods.iter_mut().chain(synthetic).flatten() {
        let mut switches = vec![];
        for (pc, switch) in std::mem::take(&mut code.enum_switches) {
            let mapped = &helper.enums[&switch.owner];
            if let Some(keys) = &mapped.keys {
                let pairs = switch.labels.iter().map(|label| {
                    let new = mapped.constants.get_index_of(label).unwrap() as i32 + 1;
                    let old = keys.iter().position(|&key| key == new).unwrap() as i32 + 1;
                    (old, new)
                });
                switches.push((pc, pairs.collect()));
            }
        }
        if !switches.is_empty() {
            code.change_switch_keys(&switches)?;
        }
    }
    Ok(())
}

/// Places captured arguments in coverage ranges where `Lower` made the last map of an enum. The
/// whole nest is compiled.
pub(crate) fn settle_captures(
    class: &Class,
    classes: &Classes<'_>,
    pool: &mut ClassGen,
    methods: &mut [Option<Code>],
) -> Result<()> {
    if !classes.debug.coverage || !pool.has_captures(methods) {
        return Ok(());
    }
    let host = classes.nest_host(class)?;
    let helpers = classes.synthetic_helpers.borrow();
    let last = helpers
        .get(&host.name)
        .and_then(|helper| helper.enums.values().filter_map(|mapped| mapped.first_use).max());
    let coverage = host.source.as_ref().and_then(|source| source.coverage.as_ref());
    if let Some(site) = last
        && let Some((position, _)) = coverage.and_then(|c| c.range(site.start, site.start))
    {
        let synthetic = pool.synthetic_methods.iter_mut().map(|(_, code)| code);
        for code in methods.iter_mut().chain(synthetic).flatten() {
            code.place_captures(position);
        }
    }
    Ok(())
}

impl ClassGen {
    pub(crate) fn has_captures(&self, methods: &[Option<Code>]) -> bool {
        let synthetic = self.synthetic_methods.iter().map(|(_, code)| code);
        methods.iter().chain(synthetic).flatten().any(Code::has_captures)
    }
}

impl Helper {
    /// Numbers the constants by the first switch that `Lower` reaches with each.
    fn settle(&mut self) {
        if std::mem::replace(&mut self.settled, true) {
            return;
        }
        for mapped in self.enums.values_mut() {
            mapped.switches.sort_by_key(|(site, _)| *site);
            let mut constants: IndexSet<String> = IndexSet::default();
            constants.extend(std::mem::take(&mut mapped.switches).into_iter().flat_map(|(_, l)| l));
            constants.extend(mapped.constants.iter().cloned());
            if !constants.iter().eq(&mapped.constants) {
                let key = |name| constants.get_index_of(name).unwrap() as i32 + 1;
                mapped.keys = Some(mapped.constants.iter().map(key).collect());
                mapped.constants = constants;
            }
        }
    }

    pub fn new(host: &Class, classes: &Classes<'_>) -> Self {
        let name = (1..)
            .map(|i| format!("{}${i}", host.name))
            .find(|name| classes.source_class(name).is_none())
            .unwrap();
        Self {
            name,
            enums: Default::default(),
            constructor_tag: false,
            assertions: None,
            settled: false,
        }
    }

    pub(super) fn used(&self) -> bool {
        self.constructor_tag || self.has_enum_map() || self.assertions.is_some()
    }

    pub fn hold_assertion_status(&mut self, site: usize) {
        self.assertions.get_or_insert(site);
    }

    pub(super) fn has_enum_map(&self) -> bool {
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
                    switches: vec![],
                    keys: None,
                },
            );
        }
        &self.enums[owner].field
    }
    pub fn note_switch(&mut self, owner: &str, site: Site, labels: &[(usize, String)]) {
        let labels = labels.iter().map(|(_, label)| label.clone()).collect();
        self.enums.get_mut(owner).unwrap().switches.push((site, labels));
    }
    /// Provisional keys. `Lower` maps no constants for a `pruned` switch.
    pub fn keys(&mut self, owner: &str, labels: &[(usize, String)], pruned: bool) -> Vec<(i32, usize)> {
        if pruned {
            return labels.iter().zip(1..).map(|((group, _), key)| (key, *group)).collect();
        }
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
        let mut pool = ClassGen::default();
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
        count(&mut body, active.len() + usize::from(self.assertions.is_some()))?;
        let mut code = Code::default();
        if classes.debug.lines {
            code.mark_line(
                self.assertions
                    .and_then(|offset| host.source.as_ref()?.line(offset)),
            );
        }
        if self.assertions.is_some() {
            u2(&mut body, STATIC | FINAL | SYNTHETIC);
            u2(&mut body, pool.utf(crate::syntax::ASSERTIONS_DISABLED));
            u2(&mut body, pool.utf("Z"));
            u2(&mut body, 0);
            code.ldc(pool.class(&host.name));
            let status = pool.method("java/lang/Class", "desiredAssertionStatus", "()Z");
            code.indexed(0xb6, status, 0);
            let enabled = code.jump(0x9a, -1);
            code.op(0x04, 1);
            let done = code.jump(0xa7, -1);
            code.land(enabled, vec![])?;
            code.op(0x03, 1);
            code.land_value(done, &crate::syntax::Type::Boolean, vec![])?;
            let flag = pool.field(&self.name, crate::syntax::ASSERTIONS_DISABLED, "Z");
            code.indexed(0xb3, flag, -1);
        }
        // Lower prepends each map's field and initializer, so the initializers run from the last
        // map, while the fields keep the order javac entered them.
        let mut fields = vec![];
        for &(site, owner, mapped) in &active {
            if classes.debug.lines {
                code.mark_line(host.source.as_ref().and_then(|s| s.line(site.start)));
            }
            let field = &mapped.field;
            fields.push((pool.utf(field), pool.utf("[I")));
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
                code.store(
                    0,
                    &crate::syntax::Type::Object("java/lang/NoSuchFieldError".into()),
                )?;
                code.land(next, vec![])?;
            }
        }
        for (name, descriptor) in fields.into_iter().rev() {
            u2(&mut body, STATIC | FINAL | SYNTHETIC);
            u2(&mut body, name);
            u2(&mut body, descriptor);
            u2(&mut body, 0);
        }
        let initialized = !active.is_empty() || self.assertions.is_some();
        u2(&mut body, u16::from(initialized));
        if initialized {
            code.op(0xb1, 0);
            u2(&mut body, STATIC);
            u2(&mut body, pool.utf("<clinit>"));
            u2(&mut body, pool.utf("()V"));
            u2(&mut body, 1);
            attribute(
                &mut body,
                pool.utf("Code"),
                code.attribute(&mut pool, None, classes.debug.coverage)?,
            )?;
        }
        let mut source_attributes = Vec::new();
        let mut attr_count = 2 + u16::from(classes.target_level >= 11);
        if let Some(file) = host.source.as_ref().and_then(|s| s.file.as_deref()) {
            attribute(
                &mut source_attributes,
                pool.utf("SourceFile"),
                pool.utf(file).to_be_bytes().to_vec(),
            )?;
            attr_count += 1;
        }
        if let Some(info) = host.source.as_ref().and_then(|s| s.coverage.as_ref()) {
            attr_count += super::coverage_ids(&mut source_attributes, &mut pool, info.source_id)?;
        }
        u2(&mut body, attr_count);
        body.extend(source_attributes);
        let owner = pool.class(&host.name).to_be_bytes();
        attribute(
            &mut body,
            pool.utf("EnclosingMethod"),
            [owner, [0; 2]].concat(),
        )?;
        if classes.target_level >= 11 {
            attribute(&mut body, pool.utf("NestHost"), owner.to_vec())?;
        }
        let mut seen = crate::hash::HashSet::default();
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
        super::mark_preview(host, classes, &mut bytes);
        pool.write(&mut bytes)?;
        bytes.extend(body);
        Ok(bytes)
    }
}

pub(crate) fn constructor_tag(owner: &Class, classes: &Classes<'_>) -> Result<String> {
    let host = classes.nest_host(owner)?;
    for i in 1.. {
        let name = format!("{}${i}", host.name);
        match classes.source_class(&name) {
            Some(class) if class.anonymous.is_some() => return Ok(name),
            Some(_) => continue,
            None => {
                let mut helpers = classes.synthetic_helpers.borrow_mut();
                let helper = helpers
                    .entry(host.name.clone())
                    .or_insert_with(|| Helper::new(host, classes));
                return Ok(helper.name.clone());
            }
        }
    }
    unreachable!()
}

pub(super) fn inner_entry(entries: &mut Vec<u8>, class: u16) {
    u2(entries, class);
    entries.extend([0; 4]);
    u2(entries, STATIC | SYNTHETIC);
}

pub(crate) fn output(
    class: &Class,
    classes: &Classes<'_>,
    dest: &Path,
) -> Result<Option<(PathBuf, Vec<u8>)>> {
    classes
        .synthetic_helpers
        .borrow_mut()
        .get_mut(&class.name)
        .filter(|map| map.used())
        .map(|map| {
            map.settle();
            Ok((
                crate::output::class_path(dest, class, &map.name),
                map.encode(class, classes)?,
            ))
        })
        .transpose()
}
