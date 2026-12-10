//! Steps of one compilation round: headers, parsing, Enter, the body loop and the report.

pub mod headers;
pub mod write;

use crate::classpath::Classes;
use crate::hash::HashMap;
use crate::syntax::{self, Declaration, PackageLookup, Result};
use std::cell::Cell;

/// Classes the source files declare, for lookups before the class table is bound.
pub struct Declared<'d> {
    pub flags: HashMap<&'d str, &'d Declaration>,
    /// The file declaring each class.
    pub files: HashMap<&'d str, usize>,
    /// The file being parsed.
    pub parsing: Cell<usize>,
}

impl<'d> Declared<'d> {
    pub fn new(declarations: &'d [Vec<Declaration>]) -> Self {
        Self {
            flags: declarations
                .iter()
                .flatten()
                .map(|d| (d.name.as_str(), d))
                .collect(),
            files: declarations
                .iter()
                .enumerate()
                .flat_map(|(file, decls)| decls.iter().map(move |d| (d.name.as_str(), file)))
                .collect(),
            parsing: Cell::new(0),
        }
    }

    pub fn type_flags(&self, classes: &Classes, name: &str) -> Result<Option<u16>> {
        if let Some(&value) = self.flags.get(name) {
            Ok((value.flags & syntax::SYNTHETIC == 0).then_some(value.flags))
        } else if let Some(flags) = classes.local_member_flags(name) {
            Ok(Some(flags))
        } else {
            Ok(classes.find(name)?.map(|c| c.flags))
        }
    }

    pub fn inner_depth(&self, classes: &Classes, name: &str) -> Result<usize> {
        let mut name = name;
        let mut depth = 0;
        while let Some(decl) = self.flags.get(name) {
            let Some(owner) = decl
                .owner
                .as_deref()
                .filter(|_| decl.flags & syntax::STATIC == 0)
            else {
                return Ok(depth);
            };
            depth += 1;
            name = owner;
        }
        Ok(depth + classes.inner_type_depth(name)?)
    }

    pub fn package_type(
        &self,
        classes: &Classes,
        name: &str,
        mode: PackageLookup,
    ) -> Result<Option<u16>> {
        if let Some(d) = self.flags.get(name) {
            Ok((d.owner.is_none() && d.flags & syntax::SYNTHETIC == 0).then_some(d.flags))
        } else {
            classes.package_type_flags(name, mode)
        }
    }

    /// javac's import phase completes no source class, so their supertypes contribute members
    /// only once the class completed with an earlier file.
    pub fn import_visible(&self, o: &str, n: &str, found: Option<String>) -> Option<String> {
        found.filter(|member| {
            member
                .strip_prefix(o)
                .and_then(|tail| tail.strip_prefix('$'))
                == Some(n)
                || self.files.get(o).is_none_or(|&f| f < self.parsing.get())
        })
    }
}
