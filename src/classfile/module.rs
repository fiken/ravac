//! Encodes `module-info.class` (JVMS 4.7.25).

use super::{Constant, ConstantPool, attribute, count, u2};
use crate::classpath::{Classes, SystemModules};
use crate::module::Services;
use crate::syntax::Result;
use crate::syntax::module::{ModuleDeclaration, PackageDirective};

const ACC_OPEN: u16 = 0x0020;
pub(crate) const ACC_TRANSITIVE: u16 = 0x0020;
const ACC_STATIC_PHASE: u16 = 0x0040;
const ACC_MODULE: u16 = 0x8000;
const ACC_MANDATED: u16 = 0x8000;

pub(crate) struct ModuleOutput<'a> {
    pub target: u8,
    pub coverage_source: Option<i128>,
    /// The `SourceFile` attribute, unless debug information is off.
    pub source_file: Option<&'a str>,
    /// `--module-version`.
    pub version: Option<&'a str>,
    pub annotations: Option<&'a crate::syntax::Class>,
}

impl ConstantPool {
    fn module(&mut self, name: &str) -> u16 {
        let index = self.utf(name);
        self.add(Constant::Module(index))
    }

    fn package(&mut self, name: &str) -> u16 {
        let index = self.utf(&name.replace('.', "/"));
        self.add(Constant::Package(index))
    }
}

fn packages(
    out: &mut Vec<u8>,
    pool: &mut ConstantPool,
    directives: &[PackageDirective],
) -> Result<()> {
    count(out, directives.len())?;
    for directive in directives {
        u2(out, pool.package(&directive.package.name));
        u2(out, 0);
        count(out, directive.targets.len())?;
        for target in &directive.targets {
            u2(out, pool.module(&target.name));
        }
    }
    Ok(())
}

pub(crate) fn encode_module(
    module: &ModuleDeclaration,
    services: &Services,
    modules: &SystemModules,
    classes: &Classes<'_>,
    output: ModuleOutput<'_>,
) -> Result<Vec<u8>> {
    let mut pool = ConstantPool::default();
    let this = pool.class("module-info");
    let mut attributes = vec![];
    let mut attribute_count = 1;
    if let Some(file) = output.source_file {
        let file = pool.utf(file);
        attribute(
            &mut attributes,
            pool.utf("SourceFile"),
            file.to_be_bytes().to_vec(),
        )?;
        attribute_count += 1;
    }
    if let Some(id) = output.coverage_source {
        attribute_count += super::coverage_ids(&mut attributes, &mut pool, id)?;
    }
    if let Some(host) = output.annotations {
        let (n, data) = super::annotations::encode(
            &host.annotations,
            super::annotations::Site::Module,
            &mut pool,
            super::annotations::AnnotationScope::new(host, crate::syntax::STATIC),
            classes,
        )?;
        attribute_count += n;
        attributes.extend(data);
    }
    let mut data = vec![];
    u2(&mut data, pool.module(&module.name));
    u2(&mut data, if module.open { ACC_OPEN } else { 0 });
    u2(&mut data, output.version.map_or(0, |v| pool.utf(v)));
    // Like javac, ravac records the version of each module it compiled against.
    let version_index = |pool: &mut ConstantPool, name: &str| {
        let version = modules.module(name).and_then(|m| m.version.as_deref());
        version.map_or(0, |v| pool.utf(v))
    };
    let implicit_base = module.name != "java.base"
        && !module.requires.iter().any(|r| r.module.name == "java.base");
    count(
        &mut data,
        module.requires.len() + usize::from(implicit_base),
    )?;
    if implicit_base {
        u2(&mut data, pool.module("java.base"));
        u2(&mut data, ACC_MANDATED);
        u2(&mut data, version_index(&mut pool, "java.base"));
    }
    for requires in &module.requires {
        let name = &requires.module.name;
        u2(&mut data, pool.module(name));
        let transitive = if requires.transitive {
            ACC_TRANSITIVE
        } else {
            0
        };
        let static_phase = if requires.static_phase {
            ACC_STATIC_PHASE
        } else {
            0
        };
        u2(&mut data, transitive | static_phase);
        u2(&mut data, version_index(&mut pool, name));
    }
    packages(&mut data, &mut pool, &module.exports)?;
    packages(&mut data, &mut pool, &module.opens)?;
    count(&mut data, services.uses.len())?;
    for service in &services.uses {
        u2(&mut data, pool.class(service));
    }
    count(&mut data, services.provides.len())?;
    for (service, implementations) in &services.provides {
        u2(&mut data, pool.class(service));
        count(&mut data, implementations.len())?;
        for implementation in implementations {
            u2(&mut data, pool.class(implementation));
        }
    }
    attribute(&mut attributes, pool.utf("Module"), data)?;
    let mut referenced = vec![];
    pool.referenced_classes(0..pool.items.len(), false, &mut referenced);
    let mut seen = crate::hash::HashSet::default();
    let mut nested = vec![];
    // Looking up `module-info` would request it from the source path and restart the build.
    for name in referenced.iter().filter(|n| *n != "module-info") {
        super::enter_inner(name, classes, &mut seen, &mut nested);
    }
    attribute_count += super::write_inner_classes(&mut attributes, &mut pool, nested, None)?;

    let mut result = vec![0xca, 0xfe, 0xba, 0xbe, 0, 0, 0, output.target + 44];
    pool.write(&mut result)?;
    u2(&mut result, ACC_MODULE);
    u2(&mut result, this);
    // No superclass, interfaces, fields or methods.
    result.extend([0; 8]);
    u2(&mut result, attribute_count);
    result.extend(attributes);
    Ok(result)
}
