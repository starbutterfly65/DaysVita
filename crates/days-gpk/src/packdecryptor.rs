//! Pure Rust reader for the data-restoration stage used by the supported
//! Cross Days PackDecryptor.dll. Never loads or executes Windows code.
use std::io;

fn bad() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "PackDecryptor.dll 版本不支持或数据损坏",
    )
}
fn word(data: &[u8], at: usize) -> io::Result<u32> {
    Ok(u32::from_le_bytes(
        data.get(at..at.checked_add(4).ok_or_else(bad)?)
            .ok_or_else(bad)?
            .try_into()
            .unwrap(),
    ))
}

/// This profile describes the observed *algorithm*, not the resulting key.
/// Every extracted candidate must subsequently decode the player's own GPK.
/// Changing section placement is fine; unrelated protected DLLs are refused.
pub(super) fn restore_data(image: &[u8]) -> io::Result<Vec<u8>> {
    if image.get(..2) != Some(b"MZ") {
        return Err(bad());
    }
    let pe = word(image, 0x3c)? as usize;
    if pe > image.len().saturating_sub(248)
        || image.get(pe..pe + 4) != Some(b"PE\0\0")
        || image.get(pe + 4..pe + 6) != Some(&0x14cu16.to_le_bytes())
        || image.get(pe + 24..pe + 26) != Some(&0x10bu16.to_le_bytes())
    {
        return Err(bad());
    }
    let count = u16::from_le_bytes(image[pe + 6..pe + 8].try_into().unwrap()) as usize;
    let optional = u16::from_le_bytes(image[pe + 20..pe + 22].try_into().unwrap()) as usize;
    let entry = word(image, pe + 40)?;
    if !(1..=32).contains(&count) || optional < 96 || entry != 0x3f7058 {
        return Err(bad());
    }
    let table = pe.checked_add(24 + optional).ok_or_else(bad)?;
    let mut section = None;
    let mut boot = false;
    for index in 0..count {
        let at = table.checked_add(index * 40).ok_or_else(bad)?;
        let bytes = image.get(at..at + 40).ok_or_else(bad)?;
        let size = word(bytes, 8)?;
        let rva = word(bytes, 12)?;
        let length = word(bytes, 16)? as usize;
        let offset = word(bytes, 20)? as usize;
        if rva == 0x5000 && size == 0x47c && length == 0x8d {
            section = Some(
                image
                    .get(offset..offset.checked_add(length).ok_or_else(bad)?)
                    .ok_or_else(bad)?,
            );
        }
        if bytes.get(..5) == Some(b".boot") && rva == 0x3f7000 {
            let at = offset.checked_add((entry - rva) as usize).ok_or_else(bad)?;
            boot = image.get(at..at.checked_add(16).ok_or_else(bad)?)
                == Some(&[
                    0xe8, 0x4b, 0x01, 0x00, 0x00, 0x53, 0x89, 0xe3, 0x53, 0x8b, 0x73, 0x08, 0x8b,
                    0x7b, 0x10, 0xfc,
                ]);
        }
    }
    if !boot {
        return Err(bad());
    }
    let mut data = section.ok_or_else(bad)?.to_vec();
    // Reduced from an instruction trace of the protected initialization loop:
    // eax = ((input ^ 0x27fe5732) - 0x397566ae) - 0x54b8457f.
    // The trailing 1..3 bytes are not transformed by its dword loop.
    for block in data.as_chunks_mut::<4>().0 {
        let value = u32::from_le_bytes(*block);
        block.copy_from_slice(
            &(value ^ 0x27fe5732)
                .wrapping_sub(0x397566ae)
                .wrapping_sub(0x54b8457f)
                .to_le_bytes(),
        );
    }
    let restored = depack(&data, 512)?;
    if restored.len() != 512 {
        return Err(bad());
    }
    Ok(restored)
}

struct Bits<'a> {
    input: &'a [u8],
    pos: usize,
    tag: u8,
    left: u8,
}
impl Bits<'_> {
    fn byte(&mut self) -> io::Result<u8> {
        let value = *self.input.get(self.pos).ok_or_else(bad)?;
        self.pos += 1;
        Ok(value)
    }
    fn bit(&mut self) -> io::Result<usize> {
        if self.left == 0 {
            self.tag = self.byte()?;
            self.left = 8;
        }
        self.left -= 1;
        Ok(((self.tag >> self.left) & 1) as usize)
    }
    fn gamma(&mut self) -> io::Result<usize> {
        let mut value: usize = 1;
        for _ in 0..24 {
            value = value
                .checked_mul(2)
                .and_then(|v| v.checked_add(self.bit().ok()?))
                .ok_or_else(bad)?;
            if self.bit()? == 0 {
                return Ok(value);
            }
        }
        Err(bad())
    }
}
fn copy(out: &mut Vec<u8>, offset: usize, len: usize, limit: usize) -> io::Result<()> {
    if offset == 0 || offset > out.len() || len > limit.saturating_sub(out.len()) {
        return Err(bad());
    }
    for _ in 0..len {
        out.push(out[out.len() - offset]);
    }
    Ok(())
}
/// Bounded aPLib decompressor (8-bit tags, gamma2 lengths and overlapping copy).
/// Input is data only: this does not implement x86 or execute DLL instructions.
fn depack(input: &[u8], limit: usize) -> io::Result<Vec<u8>> {
    let mut bits = Bits {
        input,
        pos: 0,
        tag: 0,
        left: 0,
    };
    let mut out = Vec::with_capacity(limit);
    if limit == 0 {
        return Err(bad());
    }
    out.push(bits.byte()?);
    let mut lwm = false;
    let mut previous = 0;
    loop {
        if bits.bit()? == 0 {
            if out.len() >= limit {
                return Err(bad());
            }
            out.push(bits.byte()?);
            lwm = false;
        } else if bits.bit()? == 0 {
            let coded = bits.gamma()?;
            let (offset, length) = if !lwm && coded == 2 {
                (previous, bits.gamma()?)
            } else {
                let high = coded.checked_sub(if lwm { 2 } else { 3 }).ok_or_else(bad)?;
                let offset = high
                    .checked_mul(256)
                    .and_then(|v| v.checked_add(bits.byte().ok()? as usize))
                    .ok_or_else(bad)?;
                let mut length = bits.gamma()?;
                if offset >= 32000 {
                    length += 1;
                }
                if offset >= 1280 {
                    length += 1;
                }
                if offset < 128 {
                    length += 2;
                }
                previous = offset;
                (offset, length)
            };
            copy(&mut out, offset, length, limit)?;
            lwm = true;
        } else if bits.bit()? == 0 {
            let value = bits.byte()?;
            let offset = (value >> 1) as usize;
            if offset == 0 {
                return Ok(out);
            }
            copy(&mut out, offset, 2 + (value as usize & 1), limit)?;
            previous = offset;
            lwm = true;
        } else {
            let mut offset = 0;
            for _ in 0..4 {
                offset = offset * 2 + bits.bit()?;
            }
            if offset != 0 {
                copy(&mut out, offset, 1, limit)?;
            } else {
                if out.len() >= limit {
                    return Err(bad());
                }
                out.push(0);
            }
            lwm = false;
        }
    }
}
#[cfg(test)]
pub(super) mod tests {
    use super::*;
    /// Construct a synthetic protected PE; contains no commercial DLL data.
    pub(crate) fn image(data: &[u8; 512]) -> Vec<u8> {
        struct Writer {
            bytes: Vec<u8>,
            tag: usize,
            left: u8,
        }
        impl Writer {
            fn bit(&mut self, value: bool) {
                if self.left == 0 {
                    self.tag = self.bytes.len();
                    self.bytes.push(0);
                    self.left = 8;
                }
                self.left -= 1;
                if value {
                    self.bytes[self.tag] |= 1 << self.left;
                }
            }
            fn gamma(&mut self, n: usize) {
                let high = usize::BITS - 1 - n.leading_zeros();
                for bit in (0..high).rev() {
                    self.bit(n & (1 << bit) != 0);
                    self.bit(bit != 0);
                }
            }
        }
        let mut w = Writer {
            bytes: vec![data[0]],
            tag: 0,
            left: 0,
        };
        let mut at = 1;
        let mut lwm = false;
        while at < data.len() {
            let run = data[at..]
                .iter()
                .take_while(|&&v| v == data[at - 1])
                .count();
            if run >= 4 {
                w.bit(true);
                w.bit(false);
                w.gamma(if lwm { 2 } else { 3 });
                w.bytes.push(1);
                w.gamma(run - 2);
                at += run;
                lwm = true;
            } else {
                w.bit(false);
                w.bytes.push(data[at]);
                at += 1;
                lwm = false;
            }
        }
        w.bit(true);
        w.bit(true);
        w.bit(false);
        w.bytes.push(0);
        assert!(w.bytes.len() <= 141);
        w.bytes.resize(141, 0);
        for block in w.bytes.as_chunks_mut::<4>().0 {
            let value = u32::from_le_bytes(*block);
            block.copy_from_slice(
                &(value.wrapping_add(0x54b8457f).wrapping_add(0x397566ae) ^ 0x27fe5732)
                    .to_le_bytes(),
            );
        }
        let mut pe = vec![0; 0x700];
        pe[..2].copy_from_slice(b"MZ");
        pe[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        pe[0x80..0x84].copy_from_slice(b"PE\0\0");
        pe[0x84..0x86].copy_from_slice(&0x14cu16.to_le_bytes());
        pe[0x86..0x88].copy_from_slice(&2u16.to_le_bytes());
        pe[0x94..0x96].copy_from_slice(&224u16.to_le_bytes());
        pe[0x98..0x9a].copy_from_slice(&0x10bu16.to_le_bytes());
        pe[0xa8..0xac].copy_from_slice(&0x3f7058u32.to_le_bytes());
        for (section, name, values) in [
            (0, b".data" as &[u8], [0x47c, 0x5000, 141, 0x400]),
            (1, b".boot", [0x26a000, 0x3f7000, 0x100, 0x600]),
        ] {
            let at = 0x178 + section * 40;
            pe[at..at + name.len()].copy_from_slice(name);
            for (i, value) in values.iter().enumerate() {
                pe[at + 8 + i * 4..at + 12 + i * 4].copy_from_slice(&(*value as u32).to_le_bytes());
            }
        }
        pe[0x400..0x48d].copy_from_slice(&w.bytes);
        pe[0x658..0x668].copy_from_slice(&[
            0xe8, 0x4b, 0x01, 0, 0, 0x53, 0x89, 0xe3, 0x53, 0x8b, 0x73, 8, 0x8b, 0x7b, 0x10, 0xfc,
        ]);
        pe
    }
    #[test]
    fn protected_data_round_trips_and_rejects_wrong_profile() {
        let mut data = [0u8; 512];
        for i in 0..48 {
            data[i + 28] = (i + 1) as u8;
        }
        let mut pe = image(&data);
        assert_eq!(restore_data(&pe).unwrap(), data);
        pe[0xa8] ^= 1;
        assert!(restore_data(&pe).is_err());
        for length in [0, 64, 128, 256, 512, 1024] {
            assert!(restore_data(&pe[..length]).is_err());
        }
    }
    // Synthetic bitstream, no DLL bytes or game keys. Includes overlap and
    // gamma-coded matches; the output cap is also enforced on literals.
    #[test]
    fn aplib_decodes_overlap_and_refuses_truncation_and_oversize() {
        // literal 'A', short match offset=1,len=3, literal 'B', terminator.
        let data = [b'A', 0b11001100, 3, b'B', 0];
        assert_eq!(depack(&data, 5).unwrap(), b"AAAAB");
        assert!(depack(&data, 4).is_err());
        assert!(depack(&data[..4], 5).is_err());
        assert!(depack(&[b'A', 0xc0, 8], 100).is_err());
        assert!(restore_data(b"not a PE").is_err());
    }
}
