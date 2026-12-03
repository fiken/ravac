use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::sync_channel;
use std::thread;

use crate::syntax::Result;

struct PendingClass<'a> {
    dest: &'a Path,
    temp: PathBuf,
    published: bool,
}

impl<'a> PendingClass<'a> {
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

impl Drop for PendingClass<'_> {
    fn drop(&mut self) {
        if !self.published {
            let _ = fs::remove_file(&self.temp);
        }
    }
}

pub fn write_classes(files: &[(PathBuf, Vec<u8>)]) -> Result<()> {
    let stage = || {
        let mut next_id = 0;
        files.iter().map(move |(path, bytes)| {
            PendingClass::stage(path, bytes, &mut next_id)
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
