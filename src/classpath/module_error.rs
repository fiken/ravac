//! Class-file diagnostics when the output directory contains an unreadable module descriptor.
use crate::classformat::{Reader, read_pool};
use std::path::Path;

enum Cause {
    Magic,
    SuperClass,
    OldVersion(u16, u16),
    WrongVersion(u16, u16, u16),
    PoolIndex(u16, usize),
    PoolTag(u8, usize),
    NameMismatch(String),
}

impl Cause {
    fn message(&self, path: &Path, raw: bool) -> String {
        match (self, raw) {
            (Self::Magic, true) => "compiler.misc.illegal.start.of.class.file".into(),
            (Self::Magic, false) => "illegal start of class file".into(),
            (Self::SuperClass, true) => "compiler.misc.module.info.invalid.super.class".into(),
            (Self::SuperClass, false) => "module-info with invalid super class".into(),
            (Self::OldVersion(major, minor), true) => {
                format!("compiler.misc.anachronistic.module.info: {major}, {minor}")
            }
            (Self::OldVersion(major, minor), false) => {
                format!("module declaration found in version {major}.{minor} classfile")
            }
            (Self::WrongVersion(major, minor, max), true) => {
                format!("compiler.misc.wrong.version: {major}, {minor}, {max}, 0")
            }
            (Self::WrongVersion(major, minor, max), false) => {
                format!("class file has wrong version {major}.{minor}, should be {max}.0")
            }
            (Self::PoolIndex(index, size), true) => {
                format!("compiler.misc.bad.const.pool.index: module-info.class, {index}, {size}")
            }
            (Self::PoolIndex(index, size), false) => format!(
                "bad constant pool index in {}\n      index {index} is not within pool size {size}.",
                path.display()
            ),
            (Self::PoolTag(tag, offset), true) => {
                format!("compiler.misc.unexpected.const.pool.tag.at: {tag}, {offset}")
            }
            (Self::PoolTag(tag, offset), false) => {
                format!("unexpected constant pool tag: {tag} at {offset}")
            }
            (Self::NameMismatch(name), true) => {
                format!("compiler.misc.module.name.mismatch: {name}, <error>")
            }
            (Self::NameMismatch(name), false) => {
                format!("module name {name} does not match expected name <error>")
            }
        }
    }
}

pub(super) fn diagnostic(bytes: &[u8], path: &Path, latest: u8, raw: bool) -> Option<String> {
    let reason = cause(bytes, latest)?.message(path, raw);
    Some(if raw {
        format!(
            "- compiler.err.cant.access: <error>.module-info, (compiler.misc.bad.class.file.header: module-info.class, ({reason}))"
        )
    } else {
        format!(
            "error: cannot access module-info\n  bad class file: {}\n    {reason}\n    Please remove or make sure it appears in the correct subdirectory of the classpath.",
            path.display()
        )
    })
}

fn cause(bytes: &[u8], latest: u8) -> Option<Cause> {
    let mut r = Reader(bytes);
    if r.u4().ok()? != 0xcafebabe {
        return Some(Cause::Magic);
    }
    let minor = r.u2().ok()?;
    let major = r.u2().ok()?;
    if (major, minor) < (45, 3) {
        return Some(Cause::WrongVersion(major, minor, u16::from(latest) + 44));
    }
    let pool = read_pool(&mut r, &[][..], |_, raw| raw).ok()?;
    let flags = r.u2().ok()?;
    if flags & 0x8000 == 0 {
        return None;
    }
    if major < 53 {
        return Some(Cause::OldVersion(major, minor));
    }
    r.u2().ok()?;
    let super_class = r.u2().ok()?;
    let interfaces = r.u2().ok()?;
    r.bytes(usize::from(interfaces) * 2).ok()?;
    let mut invalid = flags != 0x8000 || super_class != 0 || interfaces != 0;
    for _ in 0..2 {
        let count = r.u2().ok()?;
        invalid |= count != 0;
        for _ in 0..count {
            r.bytes(6).ok()?;
            for _ in 0..r.u2().ok()? {
                r.u2().ok()?;
                let len = r.u4().ok()?;
                r.bytes(len as usize).ok()?;
            }
        }
    }
    if !invalid {
        return None;
    }

    // Name discovery rejected the header. Class completion reads the Module attribute
    // against the error module before it checks the superclass.
    let slot = |index: u16| {
        pool.get(usize::from(index))
            .copied()
            .filter(|raw| !raw.is_empty())
            .ok_or(Cause::PoolIndex(index, pool.len()))
    };
    let utf8 = |index: u16, indirect: bool| {
        let raw = slot(index)?;
        if raw[0] != 1 {
            let offset = bytes.len() - raw.len() + usize::from(!indirect);
            return Err(Cause::PoolTag(raw[0], offset));
        }
        let len = usize::from(u16::from_be_bytes([raw[1], raw[2]]));
        Ok(cesu8::from_java_cesu8(&raw[3..3 + len]).ok())
    };
    for _ in 0..r.u2().ok()? {
        let name = match utf8(r.u2().ok()?, false) {
            Ok(name) => name?,
            Err(cause) => return Some(cause),
        };
        let len = r.u4().ok()? as usize;
        let mut data = Reader(r.bytes(len).ok()?);
        match name.as_ref() {
            "Module" => {
                return match slot(data.u2().ok()?).and_then(|raw| {
                    let index = u16::from_be_bytes([raw[1], raw[2]]);
                    utf8(index, true)
                }) {
                    Ok(name) => Some(Cause::NameMismatch(name?.into_owned())),
                    Err(cause) => Some(cause),
                };
            }
            "SourceFile" => {
                if let Err(cause) = utf8(data.u2().ok()?, false) {
                    return Some(cause);
                }
            }
            _ => {}
        }
    }
    (super_class != 0).then_some(Cause::SuperClass)
}
