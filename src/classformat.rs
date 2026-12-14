//! Reading the class file format: shared by the class path, the class writer and the output.
use crate::syntax::Result;
use std::borrow::Cow;

pub(crate) struct Reader<'a>(pub(crate) &'a [u8]);

impl<'a> Reader<'a> {
    pub(crate) fn bytes(&mut self, n: usize) -> Result<&'a [u8]> {
        let (head, tail) = self.0.split_at_checked(n).ok_or("truncated class file")?;
        self.0 = tail;
        Ok(head)
    }
    pub(crate) fn u1(&mut self) -> Result<u8> {
        Ok(self.bytes(1)?[0])
    }
    pub(crate) fn u2(&mut self) -> Result<u16> {
        Ok(u16::from_be_bytes(self.bytes(2)?.try_into().unwrap()))
    }
    pub(crate) fn u4(&mut self) -> Result<u32> {
        Ok(u32::from_be_bytes(self.bytes(4)?.try_into().unwrap()))
    }
    pub(crate) fn skip_attributes(&mut self) -> Result<()> {
        for _ in 0..self.u2()? {
            self.bytes(2)?;
            let len = self.u4()? as usize;
            self.bytes(len)?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Slot<'a> {
    Other,
    Float(u32),
    Double(u64),
    Utf(&'a [u8]),
    Class(u16),
    Package(u16),
    Module(u16),
    String(u16),
    Int(i32),
    Long(i64),
}

pub(crate) fn pool<'a>(r: &mut Reader<'a>) -> Result<Vec<Slot<'a>>> {
    read_pool(r, Slot::Other, |slot, _| slot)
}

pub(crate) fn read_pool<'a, T: Copy>(
    r: &mut Reader<'a>,
    unused: T,
    entry: impl Fn(Slot<'a>, &'a [u8]) -> T,
) -> Result<Vec<T>> {
    let count = usize::from(r.u2()?);
    let mut slots = vec![unused];
    while slots.len() < count {
        let start = r.0;
        let slot = match r.u1()? {
            1 => {
                let n = r.u2()?;
                Slot::Utf(r.bytes(n.into())?)
            }
            3 => Slot::Int(r.u4()? as i32),
            7 => Slot::Class(r.u2()?),
            8 => Slot::String(r.u2()?),
            4 => Slot::Float(r.u4()?),
            9..=12 | 17 | 18 => {
                r.bytes(4)?;
                Slot::Other
            }
            5 => Slot::Long(i64::from_be_bytes(r.bytes(8)?.try_into().unwrap())),
            6 => Slot::Double(u64::from_be_bytes(r.bytes(8)?.try_into().unwrap())),
            15 => {
                r.bytes(3)?;
                Slot::Other
            }
            19 => Slot::Module(r.u2()?),
            20 => Slot::Package(r.u2()?),
            16 => {
                r.bytes(2)?;
                Slot::Other
            }
            tag => return Err(format!("unknown constant pool tag {tag}")),
        };
        slots.push(entry(slot, start));
        if matches!(slot, Slot::Long(_) | Slot::Double(_)) {
            slots.push(unused);
        }
    }
    Ok(slots)
}

pub(crate) fn text<'a>(pool: &[Slot<'a>], index: u16) -> Result<Cow<'a, str>> {
    let Some(Slot::Utf(s)) = pool.get(usize::from(index)) else {
        return Err("invalid UTF-8 constant index".into());
    };
    use crate::syntax::unicode;
    if let Ok(text) = cesu8::from_java_cesu8(s)
        && !unicode::has_reserved(&text)
    {
        return Ok(text);
    }
    // Modified UTF-8 can encode isolated UTF-16 surrogates.
    let mut units = Vec::new();
    let mut start = 0;
    for (i, bytes) in s.windows(3).enumerate() {
        if let [0xed, b @ 0xa0..=0xbf, c @ 0x80..=0xbf] = *bytes {
            let prefix = cesu8::from_java_cesu8(&s[start..i]).map_err(|e| e.to_string())?;
            units.extend(prefix.encode_utf16());
            units.push(0xd800 | (u16::from(b & 31) << 6) | u16::from(c & 63));
            start = i + 3;
        }
    }
    let tail = cesu8::from_java_cesu8(&s[start..]).map_err(|e| e.to_string())?;
    units.extend(tail.encode_utf16());
    let mut text = String::with_capacity(s.len());
    for ch in char::decode_utf16(units) {
        match ch {
            Ok(ch) => unicode::push_scalar(&mut text, ch),
            Err(e) => text.push(unicode::surrogate_char(e.unpaired_surrogate())),
        }
    }
    Ok(Cow::Owned(text))
}

/// Callbacks from `walk_pairs` and `walk_element`, in the order of the bytes.
pub(crate) trait ElementVisitor {
    /// A constant pool index: an annotation type, an element name or a value.
    fn index(&mut self, _index: u16) -> Result<()> {
        Ok(())
    }
    /// The number of element-value pairs or array values that follow.
    fn count(&mut self, _count: u16) {}
    fn tag(&mut self, _tag: u8) {}
    /// An element name, before its value, with the type of its annotation.
    fn element(&mut self, _annotation: u16, _name: u16) -> Result<()> {
        Ok(())
    }
    fn unknown_tag(&self, tag: u8) -> String {
        format!("unknown annotation element tag {tag}")
    }
}

/// The element-value pairs of an annotation of type `annotation`.
pub(crate) fn walk_pairs(
    r: &mut Reader<'_>,
    annotation: u16,
    visit: &mut impl ElementVisitor,
) -> Result<()> {
    let count = r.u2()?;
    visit.count(count);
    for _ in 0..count {
        let name = r.u2()?;
        visit.element(annotation, name)?;
        visit.index(name)?;
        walk_element(r, visit)?;
    }
    Ok(())
}

/// An annotation: its type, then its element-value pairs.
pub(crate) fn walk_annotation(r: &mut Reader<'_>, visit: &mut impl ElementVisitor) -> Result<()> {
    let annotation = r.u2()?;
    visit.index(annotation)?;
    walk_pairs(r, annotation, visit)
}

pub(crate) fn walk_element(r: &mut Reader<'_>, visit: &mut impl ElementVisitor) -> Result<()> {
    let tag = r.u1()?;
    visit.tag(tag);
    match tag {
        b'e' => {
            visit.index(r.u2()?)?;
            visit.index(r.u2()?)?;
        }
        b'@' => walk_annotation(r, visit)?,
        b'[' => {
            let count = r.u2()?;
            visit.count(count);
            for _ in 0..count {
                walk_element(r, visit)?;
            }
        }
        b'B' | b'C' | b'D' | b'F' | b'I' | b'J' | b'S' | b'Z' | b's' | b'c' => {
            visit.index(r.u2()?)?;
        }
        tag => return Err(visit.unknown_tag(tag)),
    }
    Ok(())
}

/// Visits nothing, to skip an element value or the pairs of an annotation.
pub(crate) struct Skip;

impl ElementVisitor for Skip {}

/// Where a type annotation appears, which limits its targets.
#[derive(Clone, Copy)]
pub(crate) enum TargetSite {
    /// A class, field, method or record component.
    Declaration,
    /// A method, in `Runtime*TypeAnnotations` copied to a bridge.
    Method,
    Code,
}

/// The `target_info` and `type_path` of a type annotation whose target type is `tag`.
pub(crate) struct TypeTarget<'a> {
    pub info: &'a [u8],
    /// The path entries, without their count.
    pub path: &'a [u8],
}

pub(crate) fn type_target<'a>(
    r: &mut Reader<'a>,
    tag: u8,
    site: TargetSite,
) -> Result<TypeTarget<'a>> {
    let size = match (site, tag) {
        (TargetSite::Declaration, 0x00 | 0x01 | 0x16) | (TargetSite::Method, 0x01 | 0x16) => 1,
        (TargetSite::Declaration, 0x10..=0x12 | 0x17) | (TargetSite::Method, 0x12 | 0x17) => 2,
        (TargetSite::Declaration, 0x13..=0x15) | (TargetSite::Method, 0x14 | 0x15) => 0,
        (TargetSite::Code, 0x40 | 0x41) => {
            let table = r.0.get(..2).ok_or("truncated class file")?;
            2 + 6 * usize::from(u16::from_be_bytes([table[0], table[1]]))
        }
        (TargetSite::Code, 0x42..=0x46) => 2,
        (TargetSite::Code, 0x47..=0x4b) => 3,
        _ => {
            let site = match site {
                TargetSite::Declaration => "declaration",
                TargetSite::Method => "method",
                TargetSite::Code => "Code",
            };
            return Err(format!("invalid {site} type annotation target {tag}"));
        }
    };
    let info = r.bytes(size)?;
    let length = usize::from(r.u1()?);
    let path = r.bytes(2 * length)?;
    Ok(TypeTarget { info, path })
}
