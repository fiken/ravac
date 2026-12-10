use super::{AnnotationScope, ClassGen, Constant, ConstantPool, annotations, attribute, u2};
use crate::classpath::{Classes, Reader, Slot, pool, text};
use crate::syntax::{Class, FINAL, Method, Result};

pub(super) enum BridgeAnnotations {
    Source { owner: String, method: usize },
    Binary(u16, Vec<u8>),
}

impl ConstantPool {
    fn binary_annotation_index(&mut self, constants: &[Slot<'_>], index: u16) -> Result<u16> {
        Ok(match constants.get(usize::from(index)) {
            Some(Slot::Utf(bytes)) => match cesu8::from_java_cesu8(bytes) {
                Ok(value) => self.utf(&value),
                Err(_) => self.add(Constant::RawUtf8(bytes.to_vec())),
            },
            Some(Slot::Int(v)) => self.int(*v),
            Some(Slot::Float(v)) => self.add(Constant::Float(*v)),
            Some(Slot::Long(v)) => self.add(Constant::Long(*v)),
            Some(Slot::Double(v)) => self.add(Constant::Double(*v)),
            _ => return Err("invalid annotation constant".into()),
        })
    }
}

impl ClassGen {
    pub(crate) fn copy_bridge_attributes(
        &mut self,
        bridge: &mut Method,
        owner: &Class,
        target: &Method,
        classes: &Classes<'_>,
    ) -> Result<()> {
        if !self.emitting {
            return Ok(());
        }
        let attributes = if let Some(site) = target.binary_metadata {
            let (count, bytes) = classes
                .read_binary(&owner.name, |bytes| {
                    binary_attributes(bytes, site.get(), target, bridge, self)
                })?
                .ok_or_else(|| format!("missing bridge target {}", owner.name))?;
            if count == 0 {
                return Ok(());
            }
            BridgeAnnotations::Binary(count, bytes)
        } else {
            if target.annotations.is_empty()
                && target.parameter_annotations.iter().all(Vec::is_empty)
            {
                return Ok(());
            }
            let method = owner
                .methods
                .iter()
                .position(|m| std::ptr::eq(m, target))
                .ok_or("missing bridge declaration")?;
            BridgeAnnotations::Source {
                owner: owner.name.clone(),
                method,
            }
        };
        self.bridge_annotations
            .insert((bridge.name.clone(), bridge.descriptor()), attributes);
        Ok(())
    }

    pub(super) fn write_bridge_annotations(
        &mut self,
        bridge: &Method,
        classes: &Classes<'_>,
    ) -> Result<(u16, Vec<u8>)> {
        match self
            .bridge_annotations
            .remove(&(bridge.name.clone(), bridge.descriptor()))
        {
            None => Ok((0, vec![])),
            Some(BridgeAnnotations::Binary(count, bytes)) => Ok((count, bytes)),
            Some(BridgeAnnotations::Source { owner, method }) => {
                let owner = classes.get(&owner)?;
                let target = &owner.methods[method];
                annotations::encode(
                    &target.annotations,
                    annotations::Site::Method(target),
                    self,
                    AnnotationScope::new(owner, target.flags),
                    classes,
                )
            }
        }
    }
}

fn binary_attributes(
    bytes: &[u8],
    site: usize,
    target: &Method,
    bridge: &mut Method,
    dest: &mut ConstantPool,
) -> Result<(u16, Vec<u8>)> {
    let mut r = Reader(bytes);
    r.bytes(8)?;
    let cp = pool(&mut r)?;
    let mut r = Reader(bytes.get(site..).ok_or("missing binary bridge method")?);
    r.u2()?;
    if text(&cp, r.u2()?)? != target.name || text(&cp, r.u2()?)? != target.descriptor() {
        return Err(format!(
            "classpath method changed while compiling: {}",
            target.name
        ));
    }
    let names = annotations::METHOD_ATTRIBUTES.as_flattened();
    let mut attributes = [None; 6];
    for _ in 0..r.u2()? {
        let attr_name = r.u2()?;
        let len = r.u4()? as usize;
        let bytes = r.bytes(len)?;
        let name = text(&cp, attr_name)?;
        let mut input = Reader(bytes);
        if name == "MethodParameters" {
            let n = usize::from(input.u1()?);
            if n != bridge.params.len() {
                return Err("invalid bridge parameter count".into());
            }
            for (name, _) in &mut bridge.params {
                let index = input.u2()?;
                if index != 0 {
                    *name = text(&cp, index)?.into_owned();
                }
                if input.u2()? & FINAL != 0 {
                    bridge.final_params.insert(name.clone());
                }
            }
            continue;
        }
        if let Some(index) = names.iter().position(|&n| n == name) {
            attributes[index] = Some(bytes);
        }
    }
    let mut data = Vec::new();
    let mut count = 0;
    for (&name, bytes) in names.iter().zip(attributes) {
        let Some(bytes) = bytes else { continue };
        let mut input = Reader(bytes);
        let mut out = Vec::with_capacity(bytes.len());
        if name.ends_with("ParameterAnnotations") {
            let params = input.u1()?;
            out.push(params);
            for _ in 0..params {
                copy_list(&mut input, &mut out, &cp, dest, false)?;
            }
        } else {
            copy_list(
                &mut input,
                &mut out,
                &cp,
                dest,
                name.ends_with("TypeAnnotations"),
            )?;
        }
        if !input.0.is_empty() {
            return Err("invalid method annotation attribute length".into());
        }
        attribute(&mut data, dest.utf(name), out)?;
        count += 1;
    }
    Ok((count, data))
}

fn copy_list(
    r: &mut Reader<'_>,
    out: &mut Vec<u8>,
    cp: &[Slot<'_>],
    dest: &mut ConstantPool,
    typed: bool,
) -> Result<()> {
    let n = r.u2()?;
    u2(out, n);
    for _ in 0..n {
        if typed {
            let tag = r.u1()?;
            out.push(tag);
            let size = match tag {
                0x01 | 0x16 => 1,
                0x12 | 0x17 => 2,
                0x14 | 0x15 => 0,
                _ => return Err(format!("invalid method type annotation target {tag}")),
            };
            out.extend(r.bytes(size)?);
            let path = r.u1()?;
            out.push(path);
            out.extend(r.bytes(2 * usize::from(path))?);
        }
        annotations::copy_annotation(r, out, &mut |i| dest.binary_annotation_index(cp, i))?;
    }
    Ok(())
}
