pub(crate) mod source;

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::sync_channel;
use std::thread;

use crate::syntax::Result;

struct PendingFile<'a> {
    dest: &'a Path,
    temp: PathBuf,
    published: bool,
}

impl<'a> PendingFile<'a> {
    fn stage(dest: &'a Path, bytes: &[u8], next_id: &mut u64) -> io::Result<Self> {
        fs::create_dir_all(dest.parent().unwrap())?;
        loop {
            let temp = dest.with_extension(format!("class.{}.{next_id}.tmp", std::process::id()));
            *next_id += 1;
            let mut file = match File::create_new(&temp) {
                Ok(file) => file,
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(err),
            };
            let pending = Self {
                dest,
                temp,
                published: false,
            };
            let result = file.write_all(bytes);
            drop(file);
            result?;
            return Ok(pending);
        }
    }

    fn publish(mut self) -> Result<()> {
        fs::rename(&self.temp, self.dest)
            .map_err(|err| format!("{}: {err}", self.dest.display()))?;
        self.published = true;
        Ok(())
    }
}

impl Drop for PendingFile<'_> {
    fn drop(&mut self) {
        if !self.published {
            let _ = fs::remove_file(&self.temp);
        }
    }
}

pub fn write_files(files: &[(PathBuf, Vec<u8>)]) -> Result<()> {
    let stage = || {
        let mut next_id = 0;
        files.iter().map(move |(path, bytes)| {
            PendingFile::stage(path, bytes, &mut next_id)
                .map_err(|err| format!("{}: {err}", path.display()))
        })
    };
    thread::scope(|scope| {
        if files.len() >= 64 {
            let (sender, receiver) = sync_channel(1);
            let producer = move || {
                for pending in stage() {
                    let failed = pending.is_err();
                    if sender.send(pending).is_err() || failed {
                        break;
                    }
                }
            };
            if thread::Builder::new().spawn_scoped(scope, producer).is_ok() {
                for pending in receiver {
                    pending?.publish()?;
                }
                return Ok(());
            }
        }
        for pending in stage() {
            pending?.publish()?;
        }
        Ok(())
    })
}

/// Som javacs `--debug=dumpmodifiers=cfim`: flaggene klassen, feltene, metodene og
/// InnerClasses-oppføringene har i den skrevne klassefilen.
pub fn dump_modifiers(kinds: &str, name: &str, bytes: &[u8]) -> Result<String> {
    let mut r = Reader { bytes, pos: 8 };
    let mut utf = vec![None; usize::from(r.u2()?)];
    let mut index = 1;
    while index < utf.len() {
        let tag = r.u1()?;
        match tag {
            1 => {
                let len = usize::from(r.u2()?);
                utf[index] = Some(String::from_utf8_lossy(r.take(len)?).into_owned());
            }
            3 | 4 | 9 | 10 | 11 | 12 | 17 | 18 => r.pos += 4,
            5 | 6 => {
                r.pos += 8;
                index += 1;
            }
            7 | 8 | 16 | 19 | 20 => r.pos += 2,
            15 => r.pos += 3,
            _ => return Err(format!("unknown constant pool tag {tag}")),
        }
        index += 1;
    }
    let text = |i: u16| {
        utf.get(usize::from(i))
            .cloned()
            .flatten()
            .unwrap_or_default()
    };
    let mut out = String::new();
    let mut line = |kind: &str, name: &str, flags: u16| {
        out.push_str(&format!("{kind}  {name}\n---{}\n", flag_names(flags)));
    };
    let access = r.u2()?;
    if kinds.contains('c') {
        line("\nCLASSFILE", name, access);
    }
    r.pos += 4;
    let interfaces = usize::from(r.u2()?);
    r.pos += 2 * interfaces;
    for (kind, label, mask) in [('f', "FIELD", 0xfff), ('m', "METHOD", 0xfff & !0xc0)] {
        for _ in 0..r.u2()? {
            let flags = r.u2()?;
            let member = r.u2()?;
            r.pos += 2;
            r.skip_attributes()?;
            if kinds.contains(kind) {
                line(label, &text(member), flags & mask);
            }
        }
    }
    for _ in 0..r.u2()? {
        let attribute = text(r.u2()?);
        let len = r.u4()? as usize;
        let end = r.pos + len;
        if attribute == "InnerClasses" && kinds.contains('i') {
            for _ in 0..r.u2()? {
                r.pos += 4;
                let inner = r.u2()?;
                let flags = r.u2()?;
                line("INNERCLASS", &text(inner), flags);
            }
        }
        r.pos = end;
    }
    Ok(out)
}

fn flag_names(flags: u16) -> String {
    const NAMES: [&str; 12] = [
        "PUBLIC",
        "PRIVATE",
        "PROTECTED",
        "STATIC",
        "FINAL",
        "SUPER",
        "VOLATILE",
        "TRANSIENT",
        "NATIVE",
        "INTERFACE",
        "ABSTRACT",
        "STRICTFP",
    ];
    NAMES
        .iter()
        .enumerate()
        .filter(|(bit, _)| flags & (1 << bit) != 0)
        .map(|(_, name)| format!(" {name}"))
        .collect()
}

struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl Reader<'_> {
    fn take(&mut self, len: usize) -> Result<&[u8]> {
        let slice = self
            .bytes
            .get(self.pos..self.pos + len)
            .ok_or("truncated class file")?;
        self.pos += len;
        Ok(slice)
    }
    fn u1(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn u2(&mut self) -> Result<u16> {
        let b = self.take(2)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }
    fn u4(&mut self) -> Result<u32> {
        let b = self.take(4)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn skip_attributes(&mut self) -> Result<()> {
        for _ in 0..self.u2()? {
            self.pos += 2;
            let len = self.u4()? as usize;
            self.pos += len;
        }
        Ok(())
    }
}
