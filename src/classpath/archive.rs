use super::Result;
use std::{
    collections::HashMap,
    fs::File,
    io::{self, BufReader, Read, Seek, SeekFrom},
    path::Path,
};
use zip::ZipArchive;

// The ZIP reader seeks to its current position for each central directory entry.
pub(super) struct ArchiveReader {
    file: BufReader<File>,
    position: u64,
}

impl Read for ArchiveReader {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let n = self.file.read(bytes)?;
        self.position += n as u64;
        Ok(n)
    }
}

impl Seek for ArchiveReader {
    fn seek(&mut self, target: SeekFrom) -> io::Result<u64> {
        if let SeekFrom::Start(target) = target
            && let Ok(delta) = i64::try_from(i128::from(target) - i128::from(self.position))
        {
            self.file.seek_relative(delta)?;
            self.position = target;
        } else {
            self.position = self.file.seek(target)?;
        }
        Ok(self.position)
    }

    fn stream_position(&mut self) -> io::Result<u64> {
        Ok(self.position)
    }
}

pub(super) struct Archive {
    pub(super) zip: ZipArchive<ArchiveReader>,
    versions: HashMap<Box<str>, (i32, usize)>,
}

impl Archive {
    pub(super) fn open(path: &Path, target: u8) -> Result<Self> {
        let file = File::open(path).map_err(|e| e.to_string())?;
        let mut zip = ZipArchive::new(ArchiveReader {
            file: BufReader::new(file),
            position: 0,
        })
        .map_err(|e| e.to_string())?;
        let mut versions = HashMap::default();
        if target != 0
            && let Some(index) = zip.index_for_name("META-INF/MANIFEST.MF")
        {
            let mut manifest = Vec::new();
            zip.by_index(index)
                .map_err(|e| e.to_string())?
                .read_to_end(&mut manifest)
                .map_err(|e| e.to_string())?;
            if multi_release(&manifest) {
                for (index, path) in zip.file_names().enumerate() {
                    let Some((version, name)) = path
                        .strip_prefix("META-INF/versions/")
                        .and_then(|p| p.split_once('/'))
                    else {
                        continue;
                    };
                    let Ok(version) = version.parse::<i32>() else {
                        continue;
                    };
                    if version <= i32::from(target)
                        && (name.ends_with(".class") || name.ends_with(".java"))
                    {
                        let slot = versions
                            .entry(Box::<str>::from(name))
                            .or_insert((version, index));
                        if version > slot.0 {
                            *slot = (version, index);
                        }
                    }
                }
            }
        }
        Ok(Self { zip, versions })
    }

    pub(super) fn index(&self, name: &str) -> Option<usize> {
        self.versions
            .get(name)
            .map(|v| v.1)
            .or_else(|| self.zip.index_for_name(name))
    }

    pub(super) fn names(&self) -> impl Iterator<Item = &str> {
        self.zip
            .file_names()
            .chain(self.versions.keys().map(AsRef::as_ref))
    }
}

fn multi_release(mut input: &[u8]) -> bool {
    const KEY: &[u8] = b"Multi-Release: ";
    let mut value = Vec::new();
    let mut selected = false;
    let mut enabled = false;
    while let Some(end) = input.iter().position(|b| matches!(b, b'\r' | b'\n')) {
        let (line, rest) = input.split_at(end);
        input = rest.strip_prefix(b"\r\n").unwrap_or(&rest[1..]);
        if line.is_empty() {
            break;
        }
        if let Some(part) = line.strip_prefix(b" ") {
            if selected {
                value.extend_from_slice(part);
            }
        } else {
            selected = line
                .get(..KEY.len())
                .is_some_and(|key| key.eq_ignore_ascii_case(KEY));
            if selected {
                value.clear();
                value.extend_from_slice(&line[KEY.len()..]);
            }
        }
        if selected && !input.starts_with(b" ") {
            enabled = value.eq_ignore_ascii_case(b"true");
        }
    }
    enabled
}
