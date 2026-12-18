use super::{Entry, Unreadable, module_error};
use crate::classformat::{Reader, Slot, pool, text};
use crate::hash::{HashMap, HashSet};
use crate::messages::{self, diag, frag};
use crate::syntax::Result;
use std::collections::BTreeSet;

#[derive(Default)]
pub(crate) struct ModuleOptions {
    pub roots: Vec<String>,
    pub limit: Option<String>,
    pub exports: Vec<String>,
    /// Ordered `--patch-module module=path[:path...]` entries.
    pub patches: Vec<String>,
    /// Module selected by a source file under a patch path.
    pub patch_reader: Option<String>,
    /// `--add-reads module=other[,other...]`.
    pub reads: Vec<String>,
    pub module_source_path: Option<crate::module::source_path::ModuleSourcePath>,
    pub(super) siblings: Vec<Descriptor>,
    pub(super) forward_modules: HashSet<String>,
    pub staged: std::rc::Rc<super::StagedModules>,
    pub module_output: Option<std::path::PathBuf>,
    pub module_path: Vec<std::path::PathBuf>,
    /// Explicit pre-module platform for target 8, including an empty path.
    pub boot_path: Vec<std::path::PathBuf>,
    pub boot_path_pos: Option<usize>,
    pub xboot_path_pos: Option<usize>,
    pub upgrade_path: Vec<std::path::PathBuf>,
    /// The named module the sources belong to, with the modules it requires.
    pub module: Option<(String, Vec<String>)>,
    /// Targets 9 and 10, where `java.se` stands for the `java.*` modules among the roots.
    pub legacy_roots: bool,
    pub suppress_option_warnings: bool,
}

/// Splits the `module=path[:path...]` argument to `--patch-module`.
fn patch(option: &str) -> (&str, &str) {
    option.split_once('=').unwrap_or((option, ""))
}

impl ModuleOptions {
    pub fn explicit_boot_path(&self) -> bool {
        self.boot_path_pos.is_some() || self.xboot_path_pos.is_some()
    }

    /// A sibling can be a graph root, a source of implicit types, or both.
    pub fn select_siblings(&mut self, current: &str, jobs: &[crate::module::source_path::Selection]) {
        let mut later = false;
        for job in jobs {
            if job.name == current {
                later = true;
                continue;
            }
            // Explicit modules are roots even if only their binary descriptor is current.
            if !job.implicit {
                self.roots.push(job.name.clone());
            }
            // Earlier modules can still have unrequested sources. A later
            // explicit source module can be reached through --add-reads.
            if job.implicit || !later || (job.unit.is_some() && !self.reads.is_empty()) {
                self.forward_modules.insert(job.name.clone());
            }
            if let Some(unit) = &job.unit {
                self.add_sibling_descriptor(unit);
            }
        }
    }

    fn add_sibling_descriptor(&mut self, unit: &crate::module::ModuleUnit) {
        let (name, requires) = unit.dependences();
        let mut desc = Descriptor { name, requires, ..Descriptor::default() };
        for r in &unit.declaration.requires {
            if r.transitive {
                desc.transitive.push(r.module.name.clone());
            }
        }
        for export in &unit.declaration.exports {
            let package = export.package.name.replace('.', "/");
            desc.export_order.push(package.clone());
            desc.packages.insert(package.clone());
            if export.targets.is_empty() {
                desc.exports.insert(package);
            } else {
                let targets = export.targets.iter().map(|t| t.name.clone()).collect();
                desc.qualified.push((package, targets));
            }
        }
        self.siblings.push(desc);
    }

    pub fn set_graph_option(&mut self, option: &str, value: &str) -> Result<()> {
        match option {
            "--limit-modules" => self.limit = Some(value.to_owned()),
            "--add-modules" => self.roots.push(value.to_owned()),
            "--add-exports" => self.exports.push(value.to_owned()),
            "--add-reads" => self.reads.push(value.to_owned()),
            "--patch-module" => self.patches.push(value.to_owned()),
            "--upgrade-module-path" => self.upgrade_path = std::env::split_paths(value).collect(),
            "-p" | "--module-path" => self.module_path = std::env::split_paths(value).collect(),
            _ => return Err(format!("unsupported option '{option}'")),
        }
        Ok(())
    }

    /// Like javac's singleModuleOverride, a patch only selects a module when
    /// compiling sources in the patch itself.
    pub fn patch_for_sources(&self, inputs: &[std::path::PathBuf]) -> Option<String> {
        let mut matches = self.patches.iter().filter_map(|option| {
            let (name, paths) = patch(option);
            let roots: Vec<_> = std::env::split_paths(paths)
                .filter_map(|p| p.canonicalize().ok())
                .collect();
            inputs.iter().filter_map(|p| p.canonicalize().ok())
                .any(|p| roots.iter().any(|root| p.starts_with(root)))
                .then_some(name)
        });
        let name = matches.next()?;
        matches.next().is_none().then(|| name.to_owned())
    }

    /// For explicit files on a module source path, javac walks up to the
    /// nearest patch root. Later mappings replace earlier ones for that root.
    pub fn patch_owners(&self) -> HashMap<std::path::PathBuf, String> {
        let mut owners = HashMap::default();
        for option in &self.patches {
            let (name, paths) = patch(option);
            for path in std::env::split_paths(paths) {
                if let Ok(root) = path.canonicalize() {
                    owners.insert(root, name.to_owned());
                }
            }
        }
        owners
    }

    pub fn patches_for(&self, module: &str) -> Vec<std::path::PathBuf> {
        self.patches.iter()
            .map(|option| patch(option))
            .filter(|(name, _)| *name == module)
            .flat_map(|(_, paths)| std::env::split_paths(paths))
            .collect()
    }

    /// Directories and archives that patch modules, in argument order.
    pub fn patch_paths(&self) -> Result<Vec<std::path::PathBuf>> {
        let mut paths = vec![];
        for option in &self.patches {
            let (module, path) = patch(option);
            if module.is_empty() || path.is_empty() {
                return Err(format!("invalid --patch-module value: '{option}'"));
            }
            paths.extend(std::env::split_paths(path));
        }
        Ok(paths)
    }
}

#[derive(Default)]
pub(super) struct Descriptor {
    pub name: String,
    pub version: Option<String>,
    pub requires: Vec<String>,
    transitive: Vec<String>,
    pub exports: HashSet<String>,
    /// All `exports` directives' packages in declaration order.
    export_order: Vec<String>,
    /// Packages exported to named modules only.
    qualified: Vec<(String, Vec<String>)>,
    pub packages: HashSet<String>,
    resolution: u16,
    /// A plain JAR on the module path: exports every package and reads every module.
    pub automatic: bool,
    pub deprecated: Option<bool>,
    /// Why the descriptor cannot be read.
    unreadable: Option<Unreadable>,
}

impl Descriptor {
    pub(super) fn unreadable(name: String, file: Unreadable) -> Self {
        Self {
            name,
            unreadable: Some(file),
            ..Self::default()
        }
    }

    pub(super) fn read(entry: &mut Entry) -> Result<Self> {
        let bytes = entry
            .read("module-info.class", "classes/module-info.class")?
            .ok_or("missing module-info.class")?;
        Self::decode(&bytes)
    }

    pub(super) fn automatic(name: String, packages: HashSet<String>) -> Self {
        let mut export_order: Vec<_> = packages.iter().cloned().collect();
        export_order.sort_unstable();
        Self {
            name,
            exports: packages.clone(),
            export_order,
            packages,
            automatic: true,
            ..Self::default()
        }
    }

    pub(super) fn decode(bytes: &[u8]) -> Result<Self> {
        let mut r = Reader(bytes);
        if r.u4()? != 0xcafebabe {
            return Err("invalid module-info header".into());
        }
        r.u2()?;
        if r.u2()? < 53 {
            return Err("expected module class file version 53 or newer".into());
        }
        let constants = pool(&mut r)?;
        let symbol = |slot, module| -> Result<String> {
            let index = match (constants.get(usize::from(slot)), module) {
                (Some(Slot::Module(i)), true) | (Some(Slot::Package(i)), false) => *i,
                _ => return Err("invalid module-info constant".into()),
            };
            Ok(text(&constants, index)?.into_owned())
        };
        if r.u2()? != 0x8000 {
            return Err("expected ACC_MODULE".into());
        }
        r.u2()?;
        if r.bytes(8)? != [0; 8] {
            return Err("invalid module-info declaration".into());
        }
        let mut desc = Descriptor::default();
        for _ in 0..r.u2()? {
            let attribute = text(&constants, r.u2()?)?;
            let len = r.u4()? as usize;
            let mut data = Reader(r.bytes(len)?);
            match attribute.as_ref() {
                "Module" => {
                    desc.name = symbol(data.u2()?, true)?;
                    data.u2()?;
                    desc.version = match data.u2()? {
                        0 => None,
                        index => Some(text(&constants, index)?.into_owned()),
                    };
                    for _ in 0..data.u2()? {
                        let required = symbol(data.u2()?, true)?;
                        if data.u2()? & crate::classfile::ACC_TRANSITIVE != 0 {
                            desc.transitive.push(required.clone());
                        }
                        desc.requires.push(required);
                        data.u2()?;
                    }
                    for _ in 0..data.u2()? {
                        let package = symbol(data.u2()?, false)?;
                        data.u2()?;
                        let targets = (0..data.u2()?)
                            .map(|_| symbol(data.u2()?, true))
                            .collect::<Result<Vec<_>>>()?;
                        desc.export_order.push(package.clone());
                        if targets.is_empty() {
                            desc.exports.insert(package.clone());
                        } else {
                            desc.qualified.push((package.clone(), targets));
                        }
                        desc.packages.insert(package);
                    }
                }
                "ModulePackages" => {
                    for _ in 0..data.u2()? {
                        desc.packages.insert(symbol(data.u2()?, false)?);
                    }
                }
                "ModuleResolution" => desc.resolution = data.u2()?,
                "Deprecated" => { desc.deprecated.get_or_insert(false); }
                "RuntimeVisibleAnnotations" => {
                    if let Some(marker) = super::marker_annotation(
                        data.0, &constants, "java/lang/Deprecated", "forRemoval",
                    )? {
                        desc.deprecated = Some(!marker.values.is_empty());
                    }
                }
                _ => {}
            }
        }
        if desc.name.is_empty() {
            return Err("missing Module attribute".into());
        }
        Ok(desc)
    }
}

/// Why a package cannot be used from the compiled sources.
enum Hidden {
    NotExported,
    /// Exported, but only to other modules.
    NotExportedTo,
    NotRead,
}

/// What a module declaration needs to know about another observable module.
pub(crate) struct ModuleFacts {
    pub version: Option<String>,
    pub automatic: bool,
    pub deprecated: Option<bool>,
    requires: Vec<String>,
    transitive: Vec<String>,
    /// Packages exported to the sources' module.
    exports: Vec<String>,
}

/// What `import module` finds for a module name.
pub enum ModuleImport {
    NotFound,
    Found {
        packages: Vec<String>,
        /// The sources' module does not read the imported one: its name, or `None` for the
        /// unnamed module.
        unread: Option<Option<String>>,
    },
}

pub(super) struct ModulePatch {
    pub roots: Vec<std::path::PathBuf>,
    pub packages: HashSet<String>,
    pub staged: Vec<std::path::PathBuf>,
    pub output: Option<std::path::PathBuf>,
}

#[derive(Default)]
pub(crate) struct SystemModules {
    pub(super) forward_roots: Vec<(std::path::PathBuf, HashSet<String>)>,
    source_path: Option<crate::module::source_path::ModuleSourcePath>,
    internal_annotation_readers: HashSet<String>,
    pub base_exports: Option<std::sync::Arc<[String]>>,
    pub warnings: BTreeSet<String>,
    /// javac's errors, with their keys, for the modules of `--add-modules` that do not exist and
    /// the resolved modules that cannot be read.
    pub errors: Vec<(&'static str, String)>,
    /// The named module the sources belong to. Without one they are in the unnamed module.
    reader: Option<String>,
    hidden: HashMap<String, (String, Hidden)>,
    /// Only patches of the module whose declaration is being compiled.
    pub(super) patching_source: bool,
    pub(super) own_patches: HashSet<std::path::PathBuf>,
    pub(super) binary_patches: Vec<ModulePatch>,
    patch_exports: Vec<(Vec<std::path::PathBuf>, HashSet<String>)>,
    observable: HashMap<String, ModuleFacts>,
    /// Present on the module paths, but excluded by --limit-modules.
    excluded: HashSet<String>,
    resolved: HashSet<String>,
    /// The module of each package, kept when a named module is compiled.
    owners: HashMap<String, String>,
    /// The module exporting each package visible to the sources.
    exporters: HashMap<String, String>,
    /// The unnamed module keeps its own view of exports when compiling
    /// a named module that reads classes from the class path.
    unnamed_exports: Option<HashSet<String>>,
    /// Modules read by the named module being compiled.
    reads: Option<HashSet<String>>,
}

impl SystemModules {
    pub(super) fn resolve(
        entries: &mut [Entry],
        located: Vec<Descriptor>,
        options: ModuleOptions,
        raw: bool,
    ) -> Result<Self> {
        let descriptors = entries
            .iter_mut()
            .map(|entry| {
                Descriptor::read(entry).map_err(|e| format!("{}: {e}", entry.path.display()))
            })
            .collect::<Result<Vec<_>>>()?;
        Self::from_descriptors(descriptors, located, options, raw)
    }

    /// Builds the module graph from the system modules and the modules `located` on the module path.
    pub(super) fn from_descriptors(
        system: Vec<Descriptor>,
        located: Vec<Descriptor>,
        mut options: ModuleOptions,
        raw: bool,
    ) -> Result<Self> {
        let binary_patch = options.patch_reader.is_some();
        if let Some(name) = options.patch_reader.take() {
            let target = system.iter().chain(&located).find(|d| d.name == name);
            if let Some(desc) = target.filter(|d| !d.automatic) {
                // Read both the patched module's own classes and its dependencies.
                let mut reads = desc.requires.clone();
                reads.push(name.clone());
                options.module = Some((name, reads));
            } else {
                // Resolve automatic modules as roots and diagnose missing targets.
                options.roots.push(name);
            }
        }
        let reader = options.module.as_ref().map(|(name, _)| name.as_str());
        let mut errors = Vec::new();
        let roots = options.roots.iter().flat_map(|arg| arg.split(','));
        if reader.is_some() && roots.clone().any(|name| name == "ALL-MODULE-PATH") {
            let key = "compiler.err.addmods.all.module.path.invalid";
            errors.push((key, messages::error_line(raw, key, &[])));
        }
        // --limit-modules makes the named modules and their dependencies
        // observable. Explicit additions can still bring other modules in.
        let mut limited = HashSet::default();
        if let Some(limit) = &options.limit {
            let names = limit.split(',').filter(|n| !n.is_empty());
            let mut closure: Vec<_> = names.map(str::to_owned).collect();
            limited.insert("java.base".to_owned());
            while let Some(name) = closure.pop() {
                if !limited.insert(name.clone()) {
                    continue;
                }
                if let Some((_, requires)) = options.module.as_ref().filter(|(own, _)| own == &name) {
                    closure.extend(requires.iter().cloned());
                } else if let Some(desc) = system.iter().chain(&located).find(|d| d.name == name) {
                    closure.extend(desc.requires.iter().cloned());
                } else if !options.module.as_ref().is_some_and(|(own, requires)| {
                    limit.split(',').any(|n| n == own) && requires.contains(&name)
                }) {
                    // The source module reports missing dependencies at their directives.
                    let key = "compiler.err.module.not.found";
                    errors.push((key, messages::error_line(raw, key, &[&name])));
                }
            }
        }
        let observable = |d: &&Descriptor| options.limit.is_none() || limited.contains(&d.name);
        let mut pending = vec!["java.base".to_owned()];
        match &options.module {
            Some((_, requires)) => pending.extend(requires.iter().cloned()),
            None => {
                // javac's `Modules.setupAllModules`.
                let java_se = system.iter().filter(observable).any(|d| d.name == "java.se");
                let java_se = options.legacy_roots.then_some(java_se);
                pending.extend(java_se.filter(|found| *found).map(|_| "java.se".to_owned()));
                let root = |d: &&Descriptor| match java_se {
                    None => !d.exports.is_empty(),
                    Some(true) => !d.exports.is_empty() && !d.name.starts_with("java."),
                    Some(false) => true,
                };
                let roots = system.iter().filter(root).filter(|d| d.resolution & 1 == 0);
                pending.extend(roots.map(|d| d.name.clone()));
            }
        }
        if options.limit.is_some() {
            // Patching puts the reader itself in pending alongside its
            // dependencies. The limit only applies to its dependencies.
            pending.retain(|name| limited.contains(name) || reader == Some(name.as_str()));
        }
        for root in roots {
            match root {
                "" => continue,
                "ALL-SYSTEM" => pending.extend(system.iter().filter(observable).map(|d| d.name.clone())),
                "ALL-MODULE-PATH" => pending.extend(located.iter().filter(observable).map(|d| d.name.clone())),
                // The source module is already a root. Its binary namesake
                // must not introduce a second set of dependencies.
                _ if reader == Some(root) => continue,
                _ if system.iter().chain(&located).any(|d| d.name == root) => {
                    pending.push(root.into())
                }
                _ => {
                    let key = "compiler.err.module.not.found";
                    errors.push((key, messages::error_line(raw, key, &[&root])));
                }
            }
        }
        // Explicit roots themselves become observable, but their dependencies
        // must already be within the limit.
        if options.limit.is_some() {
            limited.extend(pending.iter().cloned());
        }
        let mut descriptors: HashMap<_, _> =
            system.into_iter().map(|d| (d.name.clone(), d)).collect();
        for desc in located {
            // As with classes, the first occurrence of a module wins.
            descriptors.entry(desc.name.clone()).or_insert(desc);
        }
        let mut resolved = HashSet::default();
        while let Some(name) = pending.pop() {
            if resolved.insert(name.clone())
                && let Some(desc) = descriptors.get(&name)
            {
                if let Some(file) = &desc.unreadable {
                    let message = module_error::unreadable(&name, file, raw);
                    errors.push(("compiler.err.cant.access", message));
                }
                pending.extend(desc.requires.iter().cloned());
            }
        }
        descriptors.retain(|_, d| d.unreadable.is_none());
        let automatic = |name: &String| descriptors.get(name).is_some_and(|d| d.automatic);
        let all_automatic = || descriptors.values().filter(|d| d.automatic);
        // One automatic module in the graph pulls in all other automatic modules.
        if resolved.iter().any(automatic) {
            resolved.extend(all_automatic().map(|d| d.name.clone()));
        }
        resolved.retain(|name| descriptors.contains_key(name));
        if options.limit.is_some() {
            resolved.retain(|name| limited.contains(name));
        }
        let added: Vec<_> = options.reads.iter()
            .filter_map(|option| option.split_once('='))
            .filter(|(module, _)| Some(*module) == reader)
            .flat_map(|(_, targets)| targets.split(','))
            .collect();
        let unnamed = added.contains(&"ALL-UNNAMED");
        let reads = options.module.as_ref().map(|(_, requires)| {
            // In javac's transitive readability walk the unnamed module
            // leads to every resolved module, without adding new roots.
            if unnamed {
                return resolved.clone();
            }
            let mut pending = requires.clone();
            pending.extend(added.iter().map(|name| (*name).to_owned()));
            pending.push("java.base".into());
            let mut reads = HashSet::default();
            while let Some(module) = pending.pop() {
                if resolved.contains(&module)
                    && reads.insert(module.clone())
                    && let Some(desc) = descriptors.get(&module)
                {
                    pending.extend(desc.transitive.iter().cloned());
                }
            }
            if reads.iter().any(automatic) {
                reads.extend(all_automatic().map(|d| d.name.clone()));
            }
            reads
        });
        let mut warnings = BTreeSet::new();
        let incubating: BTreeSet<_> = descriptors
            .values()
            .filter(|d| resolved.contains(&d.name) && d.resolution & 8 != 0)
            .map(|d| d.name.as_str())
            .collect();
        if !incubating.is_empty() {
            let names = incubating.into_iter().collect::<Vec<_>>().join(",");
            let key = "compiler.warn.incubating.modules";
            warnings.insert(messages::warning_line(raw, None, key, &[&names]));
        }
        let own = reader.unwrap_or("ALL-UNNAMED");
        let own_patches: HashSet<_> = reader.into_iter()
            .flat_map(|name| options.patches_for(name)).collect();
        let patch_exports = options
            .patches
            .iter()
            .filter_map(|option| {
                let (name, paths) = patch(option);
                let module = descriptors.get(name)?;
                if module.automatic {
                    return None;
                }
                let roots = std::env::split_paths(paths)
                    .filter_map(|p| p.canonicalize().ok())
                    .collect();
                let packages = module
                    .exports
                    .iter()
                    .chain(module.qualified.iter().map(|(package, _)| package))
                    .cloned()
                    .collect();
                Some((roots, packages))
            })
            .collect();
        let mut internal_annotation_readers: HashSet<_> = descriptors
            .get("java.base")
            .into_iter()
            .flat_map(|d| &d.qualified)
            .filter(|(pkg, _)| pkg == "jdk/internal/javac")
            .flat_map(|(_, targets)| targets.iter().cloned())
            .collect();
        // Save the unqualified exports before --add-exports mutates the
        // descriptors for the source module.
        let mut unnamed_owners = BTreeSet::new();
        let mut unnamed_exports = reader.map(|_| {
            let mut packages = HashSet::default();
            for desc in descriptors.values().filter(|d| resolved.contains(&d.name)) {
                for package in &desc.exports {
                    packages.insert(package.clone());
                    if binary_patch && unnamed {
                        unnamed_owners.insert((package.clone(), desc.name.clone()));
                    }
                }
            }
            packages
        });
        for export in &options.exports {
            let Some((package, targets)) = export.split_once('=') else {
                return Err(format!("invalid --add-exports: {export}"));
            };
            let Some((owner, package)) = package.split_once('/') else {
                return Err(format!("invalid --add-exports: {export}"));
            };
            if owner.is_empty() || package.is_empty() || targets.is_empty() {
                return Err(format!("invalid --add-exports: {export}"));
            }
            let missing = std::iter::once(owner)
                .chain(
                    targets
                        .split(',')
                        .filter(|t| *t != "ALL-UNNAMED"),
                )
                .filter(|m| Some(*m) != reader && !resolved.contains(*m));
            for module in missing.filter(|_| !options.suppress_option_warnings) {
                let key = "compiler.warn.module.for.option.not.found";
                let args: [&dyn std::fmt::Display; 2] = [&"--add-exports", &module];
                warnings.insert(messages::warning_line(raw, None, key, &args));
            }
            if owner == "java.base" && package == "jdk.internal.javac" {
                internal_annotation_readers.extend(targets.split(',').map(str::to_owned));
            }
            if let Some(exports) = &mut unnamed_exports
                && targets.split(',').any(|t| t == "ALL-UNNAMED")
                && resolved.contains(owner)
                && descriptors.get(owner).is_some_and(|d| d.packages.contains(&package.replace('.', "/")))
            {
                let package = package.replace('.', "/");
                if binary_patch && unnamed {
                    unnamed_owners.insert((package.clone(), owner.to_owned()));
                }
                exports.insert(package);
            }
            if targets.split(',').any(|t| t == own)
                && let Some(desc) = descriptors.get_mut(owner)
            {
                let package = package.replace('.', "/");
                if desc.packages.contains(&package) && desc.exports.insert(package.clone())
                    && !desc.export_order.contains(&package)
                {
                    desc.export_order.push(package);
                }
            }
        }
        // Sources compiled as part of a patched module see all its packages.
        let patched: HashSet<_> = options
            .patches
            .iter()
            .map(|p| patch(p).0)
            .filter(|name| reader.is_some_and(|module| module == *name))
            .collect();
        let mut hidden = HashMap::default();
        let mut visible = HashMap::default();
        let mut excluded = HashSet::default();
        let mut observable = HashMap::default();
        let mut owners = HashMap::default();
        let mut base_exports = None;
        for desc in descriptors.into_values() {
            if reader.is_some() || desc.name == "jdk.unsupported" {
                owners.extend(desc.packages.iter().map(|p| (p.clone(), desc.name.clone())));
            }
            let read = reads.as_ref().unwrap_or(&resolved).contains(&desc.name);
            let patched = patched.contains(desc.name.as_str());
            let qualified: HashSet<_> = desc
                .qualified
                .iter()
                .filter(|(_, targets)| targets.iter().any(|t| Some(t.as_str()) == reader))
                .map(|(package, _)| package.as_str())
                .collect();
            for package in &desc.packages {
                let exports = patched
                    || desc.exports.contains(package)
                    || qualified.contains(package.as_str());
                if read && exports {
                    visible.insert(package.clone(), desc.name.clone());
                } else {
                    let reason = if !read {
                        Hidden::NotRead
                    } else if desc.qualified.iter().any(|(p, _)| p == package) {
                        Hidden::NotExportedTo
                    } else {
                        Hidden::NotExported
                    };
                    hidden.insert(package.clone(), (desc.name.clone(), reason));
                }
            }
            if desc.name == "java.base" {
                let mut packages: Vec<_> = desc.exports.iter().cloned().collect();
                packages.sort_unstable_by(|left, right| right.cmp(left));
                base_exports = Some(packages.into());
            }
            let exports: Vec<_> = desc
                .export_order
                .iter()
                .filter(|p| desc.exports.contains(*p) || qualified.contains(p.as_str()))
                .cloned()
                .collect();
            if options.limit.is_some() && !limited.contains(&desc.name) && !resolved.contains(&desc.name) {
                excluded.insert(desc.name);
                continue;
            }
            observable.insert(
                desc.name,
                ModuleFacts {
                    version: desc.version,
                    automatic: desc.automatic,
                    deprecated: desc.deprecated,
                    requires: desc.requires,
                    transitive: desc.transitive,
                    exports,
                },
            );
        }
        // A package exported by a readable module remains visible if another module has the same
        // package.
        hidden.retain(|package, _| !visible.contains_key(package));
        // Keep the owner of visible packages before dropping patched modules from
        // exporters. Only the module providing a package can override its classes.
        let binary_patches = options.patches.iter().filter_map(|option| {
            let (module, paths) = patch(option);
            if !resolved.contains(module) {
                return None;
            }
            let packages = visible.iter()
                .filter(|(_, owner)| owner.as_str() == module)
                .map(|(package, _)| package.clone())
                .collect();
            let sibling = options.module_source_path.as_ref().is_some_and(|layout| layout.contains_module(module));
            Some(ModulePatch {
                roots: std::env::split_paths(paths).collect(),
                packages,
                staged: options.staged.paths(module).filter(|_| sibling).collect(),
                output: options.module_output.as_ref().filter(|_| sibling).map(|root| root.join(module)),
            })
        }).collect();
        // Cycles introduced by --add-reads are legal. Restrict lookups
        // in a later module to its exports to the current reader.
        let mut forward_roots = Vec::new();
        if let Some(layout) = &options.module_source_path {
            for name in std::mem::take(&mut options.forward_modules) {
                let packages: HashSet<_> = visible.iter()
                    .filter(|(_, owner)| **owner == name)
                    .map(|(package, _)| package.clone()).collect();
                if !packages.is_empty() {
                    let roots = options.patches_for(&name).into_iter().chain(layout.roots(&name));
                    forward_roots.extend(roots.map(|p| (p, packages.clone())));
                }
            }
        }
        let mut graph = Self {
            forward_roots,
            source_path: options.module_source_path,
            reader: reader.map(str::to_owned),
            hidden,
            binary_patches,
            patching_source: !binary_patch && !own_patches.is_empty(),
            own_patches,
            patch_exports,
            warnings,
            errors,
            observable,
            excluded,
            resolved,
            owners,
            internal_annotation_readers,
            unnamed_exports,
            base_exports,
            reads,
            exporters: visible
                .into_iter()
                .filter(|(_, module)| !patched.contains(module.as_str()))
                .collect(),
        };
        // With a binary descriptor there is no source declaration on which
        // to check split packages introduced by additional read edges.
        if binary_patch && !added.is_empty() && graph.errors.is_empty()
            && let Some(name) = reader
        {
            // Qualified exports can differ between the reader and the
            // unnamed module. Test the two sets independently.
            for ((package, first), (next, second)) in unnamed_owners.iter().zip(unnamed_owners.iter().skip(1)) {
                if package == next {
                    let key = "compiler.err.package.clash.from.requires.in.unnamed";
                    let package = package.replace('/', ".");
                    graph.errors.push((key, messages::error_line(raw, key, &[&package, first, second])));
                }
            }
            for (package, first, second) in graph.clashes(&[]) {
                let key = "compiler.err.package.clash.from.requires";
                graph.errors.push((key, messages::error_line(raw, key, &[&name, &package, &first, &second])));
            }
        }
        Ok(graph)
    }

    pub(super) fn exports_internal_annotations_to(&self, module: Option<&str>) -> bool {
        self.internal_annotation_readers
            .contains(module.unwrap_or("ALL-UNNAMED"))
    }

    pub(super) fn patch_exports(&self, source: &std::path::Path) -> Option<&HashSet<String>> {
        if self.patch_exports.is_empty() {
            return None;
        }
        let source = source.canonicalize().ok()?;
        self.patch_exports
            .iter()
            .find(|(roots, _)| roots.iter().any(|root| source.starts_with(root)))
            .map(|(_, exports)| exports)
    }

    pub(crate) fn participates_in_preview(&self, owner: &str) -> bool {
        self.reader.as_deref().is_some_and(|reader| {
            owner
                .rsplit_once('/')
                .is_some_and(|(pkg, _)| self.package_owner(pkg) == Some(reader))
                || self.package_owner("jdk/internal/javac").is_some()
                    && !self.hidden.contains_key("jdk/internal/javac")
        })
    }

    pub fn excluded(&self, name: &str) -> bool {
        self.excluded.contains(name)
    }

    /// Qualified exports can name modules outside the resolved graph.
    pub fn known_target(&self, name: &str) -> bool {
        self.observable.contains_key(name) || self.excluded(name)
            || self.source_path.as_ref().is_some_and(|path| path.contains_module(name))
    }

    pub fn module(&self, name: &str) -> Option<&ModuleFacts> {
        self.observable.get(name)
    }

    /// The named module being compiled.
    pub fn reader(&self) -> Option<&str> {
        self.reader.as_deref()
    }

    /// The module that holds `package`, known when a named module is compiled.
    pub fn package_owner(&self, package: &str) -> Option<&str> {
        self.owners.get(package).map(String::as_str)
    }

    /// The other module whose package `package` the sources would declare, like javac's
    /// `package.in.other.module` check in `Enter`.
    pub fn package_in_other_module(&self, package: &str) -> Option<&str> {
        let owner = self.exporters.get(package)?;
        (Some(owner.as_str()) != self.reader.as_deref()).then_some(owner)
    }

    /// The packages `import module name` imports on demand in javac's order
    /// (`TypeEnter.doModuleImport`).
    pub fn module_import(&self, name: &str) -> ModuleImport {
        if !self.observable.contains_key(name) {
            return ModuleImport::NotFound;
        }
        let read = match &self.reads {
            Some(reads) => reads.contains(name),
            None => self.resolved.contains(name),
        };
        let mut packages = Vec::new();
        let mut seen = HashSet::default();
        let mut pending = vec![name];
        while let Some(module) = pending.pop() {
            if !seen.insert(module) {
                continue;
            }
            let Some(facts) = self.observable.get(module) else {
                continue;
            };
            packages.extend(facts.exports.iter().cloned());
            pending.extend(facts.transitive.iter().map(String::as_str));
        }
        ModuleImport::Found {
            packages,
            unread: (!read).then(|| self.reader.clone()),
        }
    }

    pub(super) fn resolved(&self, name: &str) -> bool {
        self.resolved.contains(name)
    }

    pub fn forward_source(&self, path: &std::path::Path) -> bool {
        self.forward_roots.iter().any(|(root, _)| path.starts_with(root))
    }

    pub fn foreign_patch_source(&self, path: &std::path::Path) -> Option<&std::path::Path> {
        self.binary_patches.iter().find_map(|patch| {
            patch.roots.iter().find(|root| {
                !self.own_patches.contains(*root)
                    && path.strip_prefix(root).ok().and_then(|p| p.parent())
                        .is_some_and(|p| patch.packages.contains(p.to_string_lossy().replace('\\', "/").as_str()))
            }).map(|root| root.as_path())
        })
    }

    pub(super) fn provides(&self, module: &str, package: &str) -> bool {
        self.exporters.get(package).is_none_or(|owner| owner == module)
    }

    /// Whether a module in the graph exports `package` to the sources.
    pub(super) fn exports(&self, package: &str) -> bool {
        self.exporters.contains_key(package)
    }

    /// Whether `package` is in modules that all hide it from the sources.
    pub(super) fn hides(&self, package: &str) -> bool {
        self.hidden.contains_key(package)
    }

    pub(super) fn hidden_from_class_path(&self, package: &str) -> bool {
        match &self.unnamed_exports {
            Some(exports) => self.owners.contains_key(package) && !exports.contains(package),
            None => self.hides(package),
        }
    }

    /// Follow the readable modules in declaration order so diagnostics
    /// name both exporters in the same order as the requires clauses.
    pub fn clashes(&self, requires: &[crate::syntax::module::Requires]) -> Vec<(String, String, String)> {
        let mut pending = std::collections::VecDeque::from_iter(requires.iter().map(|r| r.module.name.as_str()));
        // Additional reads can introduce clashes too.
        if let Some(reads) = &self.reads {
            let mut added: Vec<_> = reads.iter().map(String::as_str).collect();
            added.sort_unstable();
            pending.extend(added);
        }
        let mut seen = HashSet::default();
        let mut exported = HashMap::default();
        let mut clashes = Vec::new();
        while let Some(name) = pending.pop_front() {
            if seen.insert(name) && let Some(module) = self.module(name) {
                pending.extend(module.transitive.iter().map(String::as_str));
                for package in &module.exports {
                    if let Some(previous) = exported.insert(package, name) {
                        clashes.push((package.replace('/', "."), previous.to_owned(), name.to_owned()));
                    }
                }
            }
        }
        clashes
    }

    /// Whether `target` is reachable from `from` through `requires` directives.
    pub fn requires(&self, from: &str, target: &str) -> bool {
        let mut seen = HashSet::default();
        let mut pending = vec![from];
        while let Some(module) = pending.pop() {
            if module == target {
                return true;
            }
            if seen.insert(module)
                && let Some(facts) = self.observable.get(module)
            {
                pending.extend(facts.requires.iter().map(String::as_str));
            }
        }
        false
    }

    pub fn inaccessible_package(&self, package: &str, raw: bool) -> Option<String> {
        let detail = self.access_reason(package, raw)?;
        let package = package.replace('/', ".");
        Some(diag!(raw, "compiler.err.package.not.visible", package, detail))
    }

    pub fn access_reason(&self, package: &str, raw: bool) -> Option<String> {
        let (owner, reason) = self.hidden.get(package)?;
        let package = package.replace('/', ".");
        let key = |detail: &str| format!("compiler.misc.not.def.access.{detail}");
        let detail = match (&self.reader, reason) {
            (Some(reader), Hidden::NotRead) => {
                frag!(raw, &key("does.not.read"), reader, package, owner)
            }
            (Some(reader), Hidden::NotExportedTo) => {
                frag!(raw, &key("not.exported.to.module"), package, owner, reader)
            }
            (Some(_), Hidden::NotExported) => frag!(raw, &key("not.exported"), package, owner),
            (None, Hidden::NotRead) => {
                frag!(raw, &key("does.not.read.from.unnamed"), package, owner)
            }
            (None, Hidden::NotExportedTo) => {
                frag!(
                    raw,
                    &key("not.exported.to.module.from.unnamed"),
                    package,
                    owner
                )
            }
            (None, Hidden::NotExported) => {
                frag!(raw, &key("not.exported.from.unnamed"), package, owner)
            }
        };
        Some(detail)
    }
}
