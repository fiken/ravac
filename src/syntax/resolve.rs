//! Name lookup in a compilation unit: imports, packages and type variables in scope.

use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ClassParameters {
    None,
    Enclosing,
    Declared,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PackageLookup {
    Simple,
    OnDemand,
    Qualified,
}

#[derive(Copy, Clone, PartialEq, Eq)]
pub enum HeaderPart {
    Superclass,
    Interfaces,
    Bounds,
}

/// Package root of an imported name, keyed by `on_demand`. Cache only answers independent of the
/// requesting package and the source packages.
pub type ImportRoots = std::cell::RefCell<HashMap<String, [Option<Option<u32>>; 2]>>;

pub struct Lookup<'a> {
    /// When entering implicit declarations, parse bodies for syntax without
    /// completing types used only inside those bodies.
    pub body: Option<&'a Lookup<'a>>,
    pub import_roots: &'a ImportRoots,
    pub historical_signatures: bool,
    pub verify_builtins: bool,
    pub bad_class: &'a dyn Fn(&str) -> bool,
    pub bad_sources: &'a HashMap<String, crate::classpath::BadSource>,
    pub print_type: &'a dyn Fn(&Type) -> String,
    pub arity: &'a dyn Fn(&str) -> Result<Option<usize>>,
    pub parameters: &'a dyn Fn(&str) -> Result<ClassParameters>,
    pub package_type: &'a dyn Fn(&str, PackageLookup) -> Result<Option<u16>>,
    pub has_package: &'a dyn Fn(&str) -> Result<bool>,
    pub check_package: &'a dyn Fn(&str) -> Result<()>,
    /// `check_package` for `import p.*`.
    pub check_import: &'a dyn Fn(&str) -> Result<()>,
    pub project: &'a dyn Fn(&Type, &str, Option<(&str, HeaderPart)>) -> Result<Option<Type>>,
    pub flags: &'a dyn Fn(&str) -> Result<Option<u16>>,
    pub superclass: &'a dyn Fn(&str) -> Result<Option<String>>,
    pub inner_depth: &'a dyn Fn(&str) -> Result<usize>,
    pub member: &'a MemberLookup<'a>,
    /// `member` for import names, resolved before the source classes' hierarchies.
    pub import_member: Option<&'a MemberLookup<'a>>,
    pub static_import_types: &'a dyn Fn(&str, &str, &str) -> Result<Vec<String>>,
}

impl Lookup<'_> {
    pub(super) fn import_member(&self) -> &MemberLookup<'_> {
        self.import_member.unwrap_or(self.member)
    }

    pub(super) fn qualified_type_flags(
        &self,
        from: &str,
        name: &str,
        path: &str,
        on_demand: bool,
    ) -> Result<Option<u16>> {
        self.qualified_type_flags_from(from, name, path, on_demand, &Default::default())
    }

    /// Set `varies` if the answer may depend on `from` or the source packages.
    fn qualified_type_flags_from(
        &self,
        from: &str,
        name: &str,
        path: &str,
        on_demand: bool,
        varies: &std::cell::Cell<bool>,
    ) -> Result<Option<u16>> {
        let Some(flags) = (self.package_type)(name, PackageLookup::Qualified)? else {
            return Ok(None);
        };
        let access = (self.check_package)(name.rsplit_once('/').unwrap().0);
        if flags & PUBLIC == 0 || access.is_err() {
            varies.set(true);
        }
        // An inaccessible class does not shadow a visible package of the same name.
        if (name != path || on_demand) && (access.is_err() || !import_accessible(flags, name, from))
        {
            if (self.has_package)(name)? {
                return Ok(None);
            }
            for prefix in Imports::package_prefixes(path).filter(|p| p.len() > name.len()) {
                if (self.package_type)(prefix, PackageLookup::Qualified)?.is_some() {
                    return Ok(None);
                }
            }
        }
        // A class in a package that its module hides is not found: `invisible_package`.
        Ok(access.is_ok().then_some(flags))
    }
}

/// javac's `Resolve.lookupInvisibleSymbol` for a qualified name that resolves to no type: the
/// index of the `/` after the package of a class, possibly nested, that its module hides.
pub(crate) fn invisible_package(
    name: &str,
    check_package: &dyn Fn(&str) -> Result<()>,
    class: &dyn Fn(&str) -> Result<bool>,
) -> Result<Option<usize>> {
    let slashes = name.match_indices('/').take_while(|_| !name.contains('$'));
    for (i, (slash, _)) in slashes.enumerate() {
        let flat = name[slash..].replace('/', "$");
        if check_package(&name[..slash]).is_err()
            && class(&format!("{}/{}", &name[..slash], &flat[1..]))?
        {
            return Ok(Some(i));
        }
    }
    Ok(None)
}

#[derive(Clone, Default)]
pub struct Imports {
    pub(super) file: crate::parallel::Inherited<FileImports>,
    pub(super) lexical_owners: Vec<String>,
    pub(super) local_types: Vec<LocalType>,
    pub(super) local_scope: usize,
}

#[derive(Clone)]
pub(super) struct LocalType {
    /// An inner class declared in a lambda whose enclosing instance will
    /// only be known once the lambda body is compiled.
    pub(super) inner_in_lambda: bool,
    pub(super) simple: String,
    pub(super) binary: String,
    pub(super) owner_depth: usize,
    pub(super) interface: bool,
    /// A class with an enclosing instance of a generic class, which javac's isReifiable sees
    /// through allparams unless the type is raw.
    pub(super) generic_outer: Option<bool>,
}

#[derive(Clone)]
pub(super) struct TypeVariable {
    pub(super) bound: VariableBound,
    pub(super) owner_depth: usize,
    pub(super) local_count: usize,
    pub(super) class_parameter: bool,
    pub(super) bounds_known: bool,
}

impl TypeVariable {
    pub(super) fn behind_static_boundary(&self, boundary: usize) -> bool {
        self.class_parameter && self.owner_depth < boundary
    }
}

#[derive(Default, PartialEq)]
pub(super) struct FileImports {
    pub(super) base_imports: Option<std::sync::Arc<[String]>>,
    /// Sorted by name hash, then name.
    pub(super) singles: Vec<imports::Single>,
    pub(super) static_members: HashMap<String, Vec<String>>,
    pub(super) static_wildcards: Vec<String>,
    pub(super) on_demand: Vec<OnDemand>,
    /// Top-level classes of the file, when it has single static imports.
    pub(super) top_level: Vec<String>,
}

#[derive(PartialEq)]
pub(super) enum OnDemand {
    Package(String),
    Type(String),
    Static(String),
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum ImportPhase {
    Enter,
    Attr,
}

/// Finds a member type of a class, also an inherited one.
pub(crate) type MemberLookup<'a> =
    dyn Fn(&str, &str) -> std::result::Result<Option<String>, TypeLookupError> + 'a;

pub(crate) enum TypeLookupError {
    Ambiguous(String, [String; 2]),
    Other(String),
}

impl From<String> for TypeLookupError {
    fn from(error: String) -> Self {
        Self::Other(error)
    }
}

impl From<TypeLookupError> for String {
    fn from(error: TypeLookupError) -> Self {
        match error {
            TypeLookupError::Ambiguous(name, _) => format!("reference to {name} is ambiguous"),
            TypeLookupError::Other(text) => text,
        }
    }
}

pub fn statically_importable(flags: u16, declaring: &str, package: &str) -> bool {
    flags & STATIC != 0 && import_accessible(flags, declaring, package)
}

pub(super) fn import_accessible(flags: u16, declaring: &str, package: &str) -> bool {
    flags & PRIVATE == 0
        && (flags & PUBLIC != 0 || declaring.rsplit_once('/').map_or("", |p| p.0) == package)
}

impl Imports {
    pub(super) fn contains_local(&self, binary: &str) -> bool {
        self.local_types.iter().any(|local| local.binary == binary)
    }

    /// Whether an array of `ty` is a generic array creation, like javac's `isReifiable`.
    pub(super) fn generic_array(&self, ty: &Type) -> bool {
        if !ty.reifiable() {
            return true;
        }
        let mut element = ty;
        while let Type::Array(inner, _) = element {
            element = inner;
        }
        let (binary, parameterized) = match element {
            Type::Object(binary) => (binary, false),
            Type::Parameterized(binary, _) => (binary, true),
            _ => return false,
        };
        self.local_types.iter().any(|local| {
            local.binary == *binary
                && local
                    .generic_outer
                    .is_some_and(|generic| parameterized || !generic)
        })
    }

    /// Classes whose member types the file imports, which javac completes with the imports.
    pub fn type_import_owners(&self) -> Vec<&str> {
        let mut owners: Vec<_> = self
            .file
            .on_demand
            .iter()
            .filter_map(|d| match d {
                OnDemand::Type(name) => Some(name.as_str()),
                _ => None,
            })
            .collect();
        let mut singles: Vec<_> = self
            .file
            .singles
            .iter()
            .filter_map(|s| s.member_owner())
            .collect();
        singles.sort_unstable();
        for (_, owner) in singles {
            if !owners.contains(&owner) {
                owners.push(owner);
            }
        }
        owners
    }

    /// Classes whose members the file imports statically, in a stable order.
    pub fn static_owners(&self) -> Vec<&str> {
        let mut members: Vec<_> = self
            .file
            .static_members
            .values()
            .flatten()
            .map(String::as_str)
            .collect();
        members.sort_unstable();
        let mut owners: Vec<_> = self
            .file
            .static_wildcards
            .iter()
            .map(String::as_str)
            .collect();
        for member in members {
            if !owners.contains(&member) {
                owners.push(member);
            }
        }
        owners
    }

    pub fn static_sources(&self, name: &str) -> [&[String]; 2] {
        [
            self.file
                .static_members
                .get(name)
                .map_or(&[], Vec::as_slice),
            &self.file.static_wildcards,
        ]
    }

    pub fn resolve(&self, package: &str, name: &str, lookup: &Lookup<'_>) -> Result<String> {
        Ok(self
            .resolve_qualified(package, name, lookup, None, ImportPhase::Enter)?
            .0)
    }

    pub(super) fn lexical_type(
        &self,
        name: &str,
        lookup: &Lookup<'_>,
        variable: Option<&TypeVariable>,
    ) -> std::result::Result<Option<String>, TypeLookupError> {
        let first = variable.map_or(0, |v| v.owner_depth);
        let locals = self
            .local_types
            .iter()
            .skip(variable.map_or(0, |v| v.local_count));
        let local = locals.rev().find(|t| t.simple == name);
        for (index, owner) in self.lexical_owners.iter().enumerate().skip(first).rev() {
            if let Some(t) = local
                && t.owner_depth > index
            {
                return Ok(Some(t.binary.clone()));
            }
            if index == first && variable.is_some_and(|v| v.class_parameter) {
                let direct = [owner, "$", name].concat();
                if (lookup.flags)(&direct)?.is_some() {
                    return Ok(Some(direct));
                }
            } else if let Some(member) = (lookup.member)(owner, name)? {
                return Ok(Some(member));
            }
        }
        Ok(local.map(|t| t.binary.clone()))
    }

    pub(crate) fn resolve_qualified(
        &self,
        package: &str,
        name: &str,
        lookup: &Lookup<'_>,
        qualifiers: Option<&mut Vec<String>>,
        phase: ImportPhase,
    ) -> std::result::Result<(String, bool), TypeLookupError> {
        if let Some((first, rest)) = name.split_once('/') {
            let (owner, visible) = self.resolve_qualified(package, first, lookup, None, phase)?;
            if visible {
                return Ok(
                    match Self::member_path(owner, rest, lookup.member, qualifiers)? {
                        Some(binary) => (binary, true),
                        None => (name.into(), false),
                    },
                );
            }
            return Self::binary_name(package, name, lookup, qualifiers);
        }
        if let Some(binary) = self.lexical_type(name, lookup, None)? {
            let top_level = binary
                .strip_prefix(package)
                .map(|b| b.trim_start_matches('/'))
                == Some(name);
            if phase == ImportPhase::Attr
                && top_level
                && let Some(imported) = self.file.static_type_clash(name, &binary)
            {
                return Err(TypeLookupError::Ambiguous(name.into(), [imported, binary]));
            }
            return Ok((binary, true));
        }
        let local = if package.is_empty() {
            name.to_owned()
        } else {
            [package, "/", name].concat()
        };
        if let Some(binary) = self.file.resolve_single(name, phase)? {
            if phase == ImportPhase::Attr
                && self.file.top_level.contains(&local)
                && let Some(imported) = self.file.static_type_clash(name, &local)
            {
                return Err(TypeLookupError::Ambiguous(name.into(), [imported, local]));
            }
            return Ok((binary, true));
        }
        let builtin = matches!(
            name,
            "String"
                | "System"
                | "Object"
                | "Class"
                | "Override"
                | "SuppressWarnings"
                | "Boolean"
                | "Integer"
                | "Long"
                | "IllegalArgumentException"
                | "Exception"
                | "IllegalStateException"
                | "RuntimeException"
                | "Throwable"
        );
        if (lookup.package_type)(&local, PackageLookup::Simple)?.is_some() {
            return Ok((local, true));
        }
        let mut found = None;
        let mut consider = |candidate: String| {
            if let Some(first) = found.take()
                && first != candidate
            {
                return Err(TypeLookupError::Ambiguous(name.into(), [first, candidate]));
            }
            found = Some(candidate);
            Ok(())
        };
        for import in self.file.on_demand.iter().rev() {
            match import {
                OnDemand::Package(prefix) => {
                    let binary = [prefix, "/", name].concat();
                    if (lookup.package_type)(&binary, PackageLookup::OnDemand)?
                        .is_some_and(|flags| flags & PUBLIC != 0)
                    {
                        consider(binary)?;
                    }
                }
                OnDemand::Type(owner) => {
                    let member = [owner, "$", name].concat();
                    if (lookup.flags)(&member)?
                        .is_some_and(|flags| import_accessible(flags, &member, package))
                        && (lookup.member)(owner, name)?.as_deref() == Some(&member)
                    {
                        consider(member)?;
                    }
                }
                OnDemand::Static(owner) => {
                    let mut members = (lookup.static_import_types)(owner, name, package)?;
                    // javac reverses the group's lookup order when sealing the import scope after
                    // Enter.
                    if phase == ImportPhase::Enter {
                        members.reverse();
                    }
                    for member in members {
                        consider(member)?;
                    }
                }
            }
        }
        let platform = ["java/lang/", name].concat();
        if builtin && !lookup.verify_builtins
            || (lookup.package_type)(&platform, PackageLookup::Simple)?
                .is_some_and(|flags| flags & PUBLIC != 0)
        {
            consider(platform)?;
        }
        if let Some(binary) = found {
            return Ok((binary, true));
        }
        let mut found = None;
        for prefix in self.file.base_imports.as_deref().unwrap_or_default() {
            let binary = [prefix, "/", name].concat();
            if (lookup.package_type)(&binary, PackageLookup::Simple)?
                .is_some_and(|flags| flags & PUBLIC != 0)
            {
                if let Some(previous) = found {
                    return Err(TypeLookupError::Ambiguous(name.into(), [previous, binary]));
                }
                found = Some(binary);
            }
        }
        Ok(match found {
            Some(binary) => (binary, true),
            None => (local, false),
        })
    }
    pub(super) fn member_path(
        mut owner: String,
        rest: &str,
        member: &MemberLookup<'_>,
        mut qualifiers: Option<&mut Vec<String>>,
    ) -> std::result::Result<Option<String>, TypeLookupError> {
        let start = qualifiers.as_ref().map_or(0, |q| q.len());
        for part in rest.split('/') {
            let Some(member) = member(&owner, part)? else {
                if let Some(qualifiers) = qualifiers {
                    qualifiers.truncate(start);
                }
                return Ok(None);
            };
            if let Some(qualifiers) = qualifiers.as_deref_mut() {
                qualifiers.push(owner);
            }
            owner = member;
        }
        Ok(Some(owner))
    }

    pub(super) fn binary_name(
        package: &str,
        name: &str,
        lookup: &Lookup<'_>,
        qualifiers: Option<&mut Vec<String>>,
    ) -> std::result::Result<(String, bool), TypeLookupError> {
        let found = Self::package_path(name, lookup.member, qualifiers, |prefix| {
            Ok(lookup
                .qualified_type_flags(package, prefix, name, false)?
                .is_some())
        })?;
        Ok(match found {
            Some(binary) => (binary, true),
            None => (name.into(), false),
        })
    }

    fn package_prefixes(name: &str) -> impl Iterator<Item = &str> {
        name.match_indices('/')
            .map(|(pos, _)| &name[..pos])
            .chain([name])
            .skip(1)
    }

    /// `package_root` for the imported `path`, cached in `lookup.import_roots` when possible.
    pub(super) fn import_root<'p>(
        path: &'p str,
        from: &str,
        on_demand: bool,
        lookup: &Lookup<'_>,
    ) -> Result<Option<&'p str>> {
        let slot = usize::from(on_demand);
        if let Some(known) = lookup.import_roots.borrow().get(path).and_then(|r| r[slot]) {
            return Ok(known.map(|len| &path[..len as usize]));
        }
        let varies = std::cell::Cell::new(false);
        let root = Self::package_root(path, |candidate| {
            Ok(lookup
                .qualified_type_flags_from(from, candidate, path, on_demand, &varies)?
                .is_some())
        })?;
        if !varies.get() {
            let mut roots = lookup.import_roots.borrow_mut();
            roots.entry(path.to_owned()).or_default()[slot] = Some(root.map(|r| r.len() as u32));
        }
        Ok(root)
    }

    fn package_root(name: &str, root: impl Fn(&str) -> Result<bool>) -> Result<Option<&str>> {
        for prefix in Self::package_prefixes(name) {
            if root(prefix)? {
                return Ok(Some(prefix));
            }
        }
        Ok(None)
    }

    pub(super) fn package_path(
        name: &str,
        member: &MemberLookup<'_>,
        qualifiers: Option<&mut Vec<String>>,
        root: impl Fn(&str) -> Result<bool>,
    ) -> std::result::Result<Option<String>, TypeLookupError> {
        let Some(prefix) = Self::package_root(name, root)? else {
            return Ok(None);
        };
        match name.get(prefix.len() + 1..) {
            Some(rest) => Self::member_path(prefix.into(), rest, member, qualifiers),
            None => Ok(Some(prefix.into())),
        }
    }
}
