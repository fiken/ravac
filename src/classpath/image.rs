//! Reader for the JDK runtime image `lib/modules` (the jimage format).
//!
//! JDKs linked without JMOD files (JEP 493, for example Temurin 24 and later)
//! only ship this image, so the system classes are read from it directly.
//! The index is read once; class bytes are read on demand with positioned reads.

use super::Result;
use crate::hash::HashSet;
use std::collections::BTreeMap;
use std::fs::File;
use std::sync::{Arc, OnceLock};
use std::path::{Path, PathBuf};

const MAGIC: u32 = 0xcafe_dada;
const HEADER: usize = 7 * 4;
const HASH_SEED: u32 = 0x0100_0193;

const ATTRIBUTE_END: u8 = 0;
const ATTRIBUTE_MODULE: u8 = 1;
const ATTRIBUTE_PARENT: u8 = 2;
const ATTRIBUTE_BASE: u8 = 3;
const ATTRIBUTE_EXTENSION: u8 = 4;
const ATTRIBUTE_OFFSET: u8 = 5;
const ATTRIBUTE_COMPRESSED: u8 = 6;
const ATTRIBUTE_UNCOMPRESSED: u8 = 7;

pub(crate) struct Image {
    path: PathBuf,
    file: File,
    redirect: Vec<i32>,
    offsets: Vec<u32>,
    locations: Vec<u8>,
    strings: Vec<u8>,
    content_start: u64,
    contents: OnceLock<Result<Contents>>,
}

#[derive(Default)]
struct Location {
    module: u64,
    parent: u64,
    base: u64,
    extension: u64,
    offset: u64,
    compressed: u64,
    uncompressed: u64,
}

/// Modules in the image with the packages that contain classes.
pub(super) type Contents = BTreeMap<String, Arc<HashSet<String>>>;

fn read_at(file: &File, offset: u64, bytes: &mut [u8]) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileExt;
        file.read_exact_at(bytes, offset)
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileExt;
        let mut done = 0;
        while done < bytes.len() {
            match file.seek_read(&mut bytes[done..], offset + done as u64)? {
                0 => return Err(std::io::ErrorKind::UnexpectedEof.into()),
                n => done += n,
            }
        }
        Ok(())
    }
}

fn hash(name: &[u8], seed: u32) -> u32 {
    let mut h = seed;
    for &b in name {
        h = h.wrapping_mul(HASH_SEED) ^ u32::from(b);
    }
    h & 0x7fff_ffff
}

/// The image of the JDK in `JAVA_HOME`, opened once for the class path and the messages.
pub(crate) fn java_home() -> Option<&'static Arc<Image>> {
    static IMAGE: OnceLock<Option<Arc<Image>>> = OnceLock::new();
    IMAGE
        .get_or_init(|| {
            let home = PathBuf::from(std::env::var_os("JAVA_HOME")?);
            Image::open(&home.join("lib/modules")).ok().map(Arc::new)
        })
        .as_ref()
}

impl Image {
    pub(crate) fn open(path: &Path) -> Result<Self> {
        let error = |e: std::io::Error| format!("{}: {e}", path.display());
        let file = File::open(path).map_err(error)?;
        let mut header = [0; HEADER];
        read_at(&file, 0, &mut header).map_err(error)?;
        let word = |i: usize, big: bool| {
            let b = [
                header[i * 4],
                header[i * 4 + 1],
                header[i * 4 + 2],
                header[i * 4 + 3],
            ];
            if big {
                u32::from_be_bytes(b)
            } else {
                u32::from_le_bytes(b)
            }
        };
        let big_endian = match (word(0, false), word(0, true)) {
            (MAGIC, _) => false,
            (_, MAGIC) => true,
            _ => return Err(format!("{}: not a jimage file", path.display())),
        };
        let version = word(1, big_endian);
        if version >> 16 != 1 {
            return Err(format!(
                "{}: unsupported jimage version {}.{}",
                path.display(),
                version >> 16,
                version & 0xffff
            ));
        }
        let table = word(4, big_endian) as usize;
        let locations_size = word(5, big_endian) as usize;
        let strings_size = word(6, big_endian) as usize;
        let index_size = HEADER + table * 8 + locations_size + strings_size;
        let mut index = vec![0; index_size - HEADER];
        read_at(&file, HEADER as u64, &mut index).map_err(error)?;
        let words = |bytes: &[u8]| -> Vec<u32> {
            bytes
                .chunks_exact(4)
                .map(|c| {
                    let c = [c[0], c[1], c[2], c[3]];
                    if big_endian {
                        u32::from_be_bytes(c)
                    } else {
                        u32::from_le_bytes(c)
                    }
                })
                .collect()
        };
        let redirect = words(&index[..table * 4])
            .into_iter()
            .map(|w| w as i32)
            .collect();
        let offsets = words(&index[table * 4..table * 8]);
        let locations = index[table * 8..table * 8 + locations_size].to_vec();
        let strings = index[table * 8 + locations_size..].to_vec();
        Ok(Self {
            path: path.to_owned(),
            file,
            redirect,
            offsets,
            locations,
            strings,
            content_start: index_size as u64,
            contents: OnceLock::new(),
        })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    fn string(&self, offset: u64) -> Result<&[u8]> {
        let tail = usize::try_from(offset)
            .ok()
            .and_then(|o| self.strings.get(o..))
            .ok_or("invalid jimage string offset")?;
        let end = tail.iter().position(|&b| b == 0).unwrap_or(tail.len());
        Ok(&tail[..end])
    }

    fn location(&self, index: usize) -> Result<Location> {
        let start = *self.offsets.get(index).ok_or("invalid jimage location")? as usize;
        let mut bytes = self
            .locations
            .get(start..)
            .ok_or("invalid jimage location offset")?
            .iter();
        let mut location = Location::default();
        while let Some(&byte) = bytes.next() {
            let kind = byte >> 3;
            if kind == ATTRIBUTE_END {
                break;
            }
            let mut value = 0u64;
            for _ in 0..=(byte & 7) {
                value = value << 8 | u64::from(*bytes.next().ok_or("truncated jimage location")?);
            }
            match kind {
                ATTRIBUTE_MODULE => location.module = value,
                ATTRIBUTE_PARENT => location.parent = value,
                ATTRIBUTE_BASE => location.base = value,
                ATTRIBUTE_EXTENSION => location.extension = value,
                ATTRIBUTE_OFFSET => location.offset = value,
                ATTRIBUTE_COMPRESSED => location.compressed = value,
                ATTRIBUTE_UNCOMPRESSED => location.uncompressed = value,
                _ => return Err(format!("unknown jimage location attribute {kind}")),
            }
        }
        Ok(location)
    }

    /// Whether `location` is named `/module/parent/base.extension`.
    fn matches(&self, location: &Location, module: &str, member: &str) -> Result<bool> {
        let (parent, file) = member.rsplit_once('/').unwrap_or(("", member));
        let (base, extension) = file.rsplit_once('.').unwrap_or((file, ""));
        Ok(self.string(location.module)? == module.as_bytes()
            && self.string(location.parent)? == parent.as_bytes()
            && self.string(location.base)? == base.as_bytes()
            && self.string(location.extension)? == extension.as_bytes())
    }

    fn find(&self, module: &str, member: &str) -> Result<Option<Location>> {
        let len = self.redirect.len();
        if len == 0 {
            return Ok(None);
        }
        let name = format!("/{module}/{member}");
        let slot = self.redirect[hash(name.as_bytes(), HASH_SEED) as usize % len];
        let index = match slot {
            0 => return Ok(None),
            s if s < 0 => (-1 - s) as usize,
            s => hash(name.as_bytes(), s as u32) as usize % len,
        };
        let location = self.location(index)?;
        Ok(self.matches(&location, module, member)?.then_some(location))
    }

    pub(crate) fn contains(&self, module: &str, member: &str) -> Result<bool> {
        Ok(self.find(module, member)?.is_some())
    }

    pub(crate) fn read(&self, module: &str, member: &str) -> Result<Option<Vec<u8>>> {
        let Some(location) = self.find(module, member)? else {
            return Ok(None);
        };
        if location.compressed != 0 {
            return Err(format!(
                "{}: compressed resource /{module}/{member} is unsupported",
                self.path.display()
            ));
        }
        let mut bytes = vec![0; location.uncompressed as usize];
        read_at(&self.file, self.content_start + location.offset, &mut bytes)
            .map_err(|e| format!("{}: {e}", self.path.display()))?;
        Ok(Some(bytes))
    }

    /// Each source module gets a fresh class path over the same immutable index.
    pub(super) fn contents(&self) -> Result<&Contents> {
        self.contents.get_or_init(|| self.scan_contents()).as_ref().map_err(Clone::clone)
    }

    /// Lists the modules and their class packages. The image also holds the
    /// `/packages/...` and `/modules/...` directory entries of the jrt file
    /// system; those have no `module-info.class` and are left out.
    fn scan_contents(&self) -> Result<Contents> {
        let mut contents = BTreeMap::<String, HashSet<String>>::new();
        let mut modules = HashSet::default();
        let mut seen = HashSet::default();
        let mut class = None;
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        for index in 0..self.offsets.len() {
            let location = self.location(index)?;
            if class != Some(location.extension) {
                if self.string(location.extension)? != b"class" {
                    continue;
                }
                class = Some(location.extension);
            }
            let parent = self.string(location.parent)?;
            if parent.is_empty() && self.string(location.base)? == b"module-info" {
                modules.insert(text(self.string(location.module)?));
            }
            // Most classes share a module and package with an earlier class.
            if seen.insert((location.module, location.parent)) {
                contents
                    .entry(text(self.string(location.module)?))
                    .or_default()
                    .insert(text(parent));
            }
        }
        contents.retain(|module, _| modules.contains(module));
        Ok(contents.into_iter().map(|(name, packages)| (name, Arc::new(packages))).collect())
    }
}
