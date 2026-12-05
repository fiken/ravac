use super::Result;
use std::{
    collections::HashMap,
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    path::Path,
    sync::Arc,
};
use zip::ZipArchive;

const BUFFER: usize = 8192;

// Posisjonert lesing med egen posisjon: etter fork deler prosessene filoffset.
// ZIP-leseren søker til gjeldende posisjon for hver oppføring i den sentrale katalogen.
pub(super) struct ArchiveReader {
    file: Arc<File>,
    position: u64,
    buffer: Box<[u8]>,
    start: u64,
    filled: usize,
}

impl ArchiveReader {
    fn new(file: File) -> Self {
        Self {
            file: Arc::new(file),
            position: 0,
            buffer: vec![0; BUFFER].into_boxed_slice(),
            start: 0,
            filled: 0,
        }
    }

    fn read_at(&self, bytes: &mut [u8], offset: u64) -> io::Result<usize> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::FileExt;
            self.file.read_at(bytes, offset)
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::FileExt;
            self.file.seek_read(bytes, offset)
        }
    }
}

impl Clone for ArchiveReader {
    fn clone(&self) -> Self {
        Self {
            file: self.file.clone(),
            position: self.position,
            buffer: vec![0; BUFFER].into_boxed_slice(),
            start: 0,
            filled: 0,
        }
    }
}

impl Read for ArchiveReader {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let buffered = self.position.wrapping_sub(self.start);
        if buffered >= self.filled as u64 {
            if bytes.len() >= BUFFER {
                let n = self.read_at(bytes, self.position)?;
                self.position += n as u64;
                return Ok(n);
            }
            let mut buffer = std::mem::take(&mut self.buffer);
            let filled = self.read_at(&mut buffer, self.position);
            self.buffer = buffer;
            self.start = self.position;
            self.filled = 0;
            self.filled = filled?;
        }
        let offset = (self.position - self.start) as usize;
        let n = bytes.len().min(self.filled - offset);
        bytes[..n].copy_from_slice(&self.buffer[offset..offset + n]);
        self.position += n as u64;
        Ok(n)
    }
}

impl Seek for ArchiveReader {
    fn seek(&mut self, target: SeekFrom) -> io::Result<u64> {
        let (base, delta) = match target {
            SeekFrom::Start(target) => (target, 0),
            SeekFrom::Current(delta) => (self.position, delta),
            SeekFrom::End(delta) => (self.file.metadata()?.len(), delta),
        };
        self.position = base
            .checked_add_signed(delta)
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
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
        let mut zip = ZipArchive::new(ArchiveReader::new(file)).map_err(|e| e.to_string())?;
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
