use super::{Class, Classes, INTERFACE, Method, Result, Type};
use crate::classformat::{ElementVisitor, Reader, TargetSite, pool, text, type_target, walk_pairs};
use crate::hash::HashSet;

/// The class that a lookup failed to find, and the offset where javac needs it if the error
/// comes from `unknown_class_at`.
pub fn unknown_class(error: &str) -> Option<(&str, Option<usize>)> {
    let (prefix, name) = error.rsplit_once("unknown class '")?;
    let offset = prefix.strip_suffix(": ").and_then(|p| p.rsplit(' ').next()?.parse().ok());
    Some((name.strip_suffix('\'')?, offset))
}

pub fn unknown_class_error(name: &str) -> String {
    format!("unknown class '{name}'")
}

pub fn unknown_class_at(name: &str, offset: usize) -> String {
    format!("{offset}: {}", unknown_class_error(name))
}

/// Adds the offset to an `unknown_class_error`, as a probe cannot report it.
pub fn locate(error: String, offset: Option<usize>) -> String {
    match (unknown_class(&error), offset) {
        (Some((name, None)), Some(offset)) => unknown_class_at(name, offset),
        _ => error,
    }
}

impl Classes<'_> {
    /// javac's `Types.asSuper` for classes. It completes the classes on its way, and the target
    /// unless it is found.
    pub(super) fn is_subtype_uncached(&self, source: &str, target: &str) -> Result<bool> {
        if target == "java/lang/Object" {
            return Ok(true);
        }
        self.find_super(source, target, &mut HashSet::default())
    }

    fn find_super<'a>(
        &'a self,
        name: &'a str,
        target: &str,
        seen: &mut HashSet<&'a str>,
    ) -> Result<bool> {
        crate::check_stack();
        if name == target {
            return Ok(true);
        }
        if !seen.insert(name) {
            return Ok(false);
        }
        let class = self.get(name).inspect_err(|_| self.missing_supertype.set(true))?;
        if let Some(parent) = &class.parent
            && self.find_super(parent, target, seen)?
        {
            return Ok(true);
        }
        match self.get(target) {
            Ok(target) if target.flags & INTERFACE != 0 => {}
            // Headers can ask for a guessed name.
            Err(error) if !self.recover_missing && self.hierarchy_bound() => return Err(error),
            _ => return Ok(false),
        }
        for parent in &class.interfaces {
            if self.find_super(parent, target, seen)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether javac fails to complete the class. It does so once only.
    pub fn unavailable(&self, name: &str) -> Result<bool> {
        Ok((self.find(name)?.is_none() || self.is_bad_class(name))
            && self.recovered_supers.get(name).is_none())
    }

    /// The first missing class among a class and its supertypes.
    pub fn missing_supertype_of(&self, name: &str) -> Result<Option<String>> {
        if name.is_empty() || name.starts_with('[') || self.recover_missing || self.whole_classes.borrow().contains(name) {
            return Ok(None);
        }
        let mut pending = vec![name];
        let mut seen = HashSet::default();
        let mut source = false;
        while let Some(name) = pending.pop() {
            if !seen.insert(name) {
                continue;
            }
            let Some(class) = self.find(name)?.filter(|_| !self.is_bad_class(name)) else {
                if self.unavailable(name)? {
                    return Ok(Some(name.to_owned()));
                }
                source = true;
                continue;
            };
            source |= !class.binary_on_class_path && !name.starts_with("java/");
            pending.extend(class.interfaces.iter().rev().map(String::as_str));
            pending.extend(class.parent.as_deref());
        }
        if !source {
            self.whole_classes.borrow_mut().insert(name.to_owned());
        }
        Ok(None)
    }

    /// The class that javac names, the enclosing one if that is missing too.
    pub fn missing_class_name<'n>(&self, name: &'n str) -> &'n str {
        let outer = name.match_indices('$').map(|(split, _)| &name[..split]);
        let absent = |outer: &&str| {
            !outer.is_empty() && !outer.ends_with('/') && matches!(self.find(outer), Ok(None))
        };
        match self.find(name) {
            Ok(None) => outer.into_iter().find(absent).unwrap_or(name),
            _ => name,
        }
    }

    /// The class of `ty` or of its elements, if it is missing.
    pub fn missing_class_of(&self, ty: &Type) -> Result<Option<String>> {
        let mut element = ty;
        while let Type::Array(t, _) = element {
            element = t;
        }
        match element.declared_name() {
            Some(name) if self.unavailable(name)? => Ok(Some(name.to_owned())),
            _ => Ok(None),
        }
    }

    /// The first missing class that `ty` mentions.
    pub fn missing_in_type(&self, ty: &Type) -> Result<Option<String>> {
        match ty {
            Type::Extends(ty) | Type::Super(ty) => return self.missing_in_type(ty),
            Type::Member(owner, member) => {
                let missing = self.missing_in_type(owner)?;
                return if missing.is_some() { Ok(missing) } else { self.missing_in_type(member) };
            }
            _ => {}
        }
        if let Some(name) = self.missing_class_of(ty)? {
            return Ok(Some(name));
        }
        for argument in ty.direct_arguments() {
            if let Some(name) = self.missing_in_type(argument)? {
                return Ok(Some(name));
            }
        }
        Ok(None)
    }

    /// Whether the parameters or type parameters of a class file's method mention a missing class.
    pub fn missing_in_signature(&self, method: &Method) -> Result<bool> {
        let key = std::ptr::from_ref(method) as usize;
        if let Some(known) = self.missing_signatures.borrow().get(&key) {
            return Ok(*known);
        }
        let mut missing = false;
        for (_, ty) in &method.params {
            missing |= self.missing_in_type(ty)?.is_some();
        }
        if let Some(signature) = &method.binary_signature
            && signature.contains('<')
        {
            for (_, bounds) in crate::signature::formals(signature).map(|(v, _)| v).into_iter().flatten() {
                for bound in bounds.into_iter().filter_map(|mut b| crate::signature::read_placeholders(&mut b)) {
                    missing |= self.missing_in_type(&bound)?.is_some();
                }
            }
            for ty in crate::signature::warning_parameters(signature).map(|(_, p)| p).into_iter().flatten() {
                missing |= self.missing_in_type(&ty)?.is_some();
            }
        }
        self.missing_signatures.borrow_mut().insert(key, missing);
        Ok(missing)
    }

    /// A missing annotation on a parameter type of a class file's method. javac prints these
    /// annotations since JDK 22.
    pub fn missing_parameter_annotation(&self, owner: &Class, method: &Method) -> Result<Option<String>> {
        struct Skip;
        impl ElementVisitor for Skip {}
        let Some(site) = method.binary_metadata.filter(|_| self.compiler_level >= 22) else {
            return Ok(None);
        };
        let names = self.read_binary(&owner.name, |bytes| {
            let mut r = Reader(bytes);
            r.bytes(8)?;
            let cp = pool(&mut r)?;
            let mut r = Reader(bytes.get(site.get()..).ok_or("missing method")?);
            r.bytes(6)?;
            let mut names = vec![];
            for _ in 0..r.u2()? {
                let attribute = text(&cp, r.u2()?)?;
                let length = r.u4()? as usize;
                let mut r = Reader(r.bytes(length)?);
                if !attribute.starts_with("Runtime") || !attribute.ends_with("TypeAnnotations") {
                    continue;
                }
                for _ in 0..r.u2()? {
                    let tag = r.u1()?;
                    type_target(&mut r, tag, TargetSite::Declaration)?;
                    let ty = r.u2()?;
                    walk_pairs(&mut r, ty, &mut Skip)?;
                    if tag == 0x16 {
                        let descriptor = text(&cp, ty)?;
                        names.extend(descriptor.strip_prefix('L').and_then(|d| d.strip_suffix(';')).map(str::to_owned));
                    }
                }
            }
            Ok(names)
        })?;
        for name in names.unwrap_or_default() {
            if self.unavailable(&name)? {
                return Ok(Some(self.missing_class_name(&name).to_owned()));
            }
        }
        Ok(None)
    }
}
