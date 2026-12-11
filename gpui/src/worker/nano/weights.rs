//! Reader for the single checksummed Nano Q4_K_M checkpoint used by the installer.
use super::math::Linear;
use std::{collections::HashMap, io::Cursor};

type Bytes<'a> = Cursor<&'a [u8]>;
fn take<'a>(c: &mut Bytes<'a>, n: usize) -> Result<&'a [u8], String> {
    let pos = c.position() as usize;
    let end = pos.checked_add(n).ok_or("GGUF size overflow")?;
    let part = c.get_ref().get(pos..end).ok_or("Truncated GGUF")?;
    c.set_position(end as u64);
    Ok(part)
}
fn u32le(c: &mut Bytes<'_>) -> Result<u32, String> {
    Ok(u32::from_le_bytes(take(c, 4)?.try_into().unwrap()))
}
fn size(c: &mut Bytes<'_>) -> Result<usize, String> {
    usize::try_from(u64::from_le_bytes(take(c, 8)?.try_into().unwrap())).map_err(|e| e.to_string())
}
fn string(c: &mut Bytes<'_>) -> Result<String, String> {
    let len = size(c)?;
    String::from_utf8(take(c, len)?.to_vec()).map_err(|e| e.to_string())
}
fn skip(c: &mut Bytes<'_>, kind: u32, count: usize) -> Result<(), String> {
    let width: usize = match kind {
        0 | 1 | 7 => 1,
        2 | 3 => 2,
        4..=6 => 4,
        10..=12 => 8,
        8 => {
            for _ in 0..count {
                let n = size(c)?;
                take(c, n)?;
            }
            return Ok(());
        }
        9 if count == 1 => {
            let elem = u32le(c)?;
            let n = size(c)?;
            if elem == 9 {
                return Err("Nested GGUF array".into());
            }
            return skip(c, elem, n);
        }
        _ => return Err("Unknown GGUF metadata type".into()),
    };
    take(
        c,
        width.checked_mul(count).ok_or("Invalid metadata length")?,
    )?;
    Ok(())
}
pub struct Weights {
    pub dense: HashMap<String, Linear>,
    pub small: HashMap<String, Vec<f32>>,
    pub tokens: Vec<String>,
}
impl Weights {
    // Caller authenticates the exact checkpoint before interpreting tensor shapes.
    pub fn parse(data: &[u8]) -> Result<Self, String> {
        let mut c = Cursor::new(data);
        if take(&mut c, 4)? != b"GGUF" || u32le(&mut c)? != 3 {
            return Err("Expected GGUF v3".into());
        }
        let nt = size(&mut c)?;
        let nk = size(&mut c)?;
        let mut tokens = Vec::new();
        for _ in 0..nk {
            let key = string(&mut c)?;
            let kind = u32le(&mut c)?;
            if key == "tokenizer.ggml.tokens" {
                if kind != 9 || u32le(&mut c)? != 8 {
                    return Err("Invalid Nano vocabulary".into());
                }
                for _ in 0..size(&mut c)? {
                    tokens.push(string(&mut c)?);
                }
            } else {
                skip(&mut c, kind, 1)?;
            }
        }
        let mut entries = Vec::new();
        for _ in 0..nt {
            let name = string(&mut c)?;
            let ndim = u32le(&mut c)?;
            let dims = (0..ndim)
                .map(|_| size(&mut c))
                .collect::<Result<Vec<_>, _>>()?;
            entries.push((name, dims, u32le(&mut c)?, size(&mut c)?));
        }
        let base = (c.position() as usize).next_multiple_of(32);
        let mut w = Self {
            dense: HashMap::new(),
            small: HashMap::new(),
            tokens,
        };
        for (name, dims, kind, offset) in entries {
            // Only the optional timestamp heads use these tensors.
            if name.starts_with("ts.") {
                continue;
            }
            let count = dims.iter().product();
            let raw = data.get(base + offset..).ok_or("Invalid GGUF offset")?;
            let values = unpack(raw, kind, count)?;
            let pointwise =
                name == "enc.pre_encode.conv.3.weight" || name == "enc.pre_encode.conv.6.weight";
            if kind != 0 || pointwise {
                let output = *dims.last().ok_or("Missing matrix dimensions")?;
                w.dense
                    .insert(name, Linear::from_rows(&values, count / output, output));
            } else {
                w.small.insert(name, values);
            }
        }
        Ok(w)
    }
}
fn half(b: &[u8]) -> f32 {
    let bits = u16::from_le_bytes([b[0], b[1]]);
    let sign = if bits >> 15 == 0 { 1.0 } else { -1.0 };
    let exp = (bits >> 10) & 31;
    let mant = (bits & 1023) as f32;
    if exp == 0 {
        sign * mant * (1.0 / 16777216.0)
    } else {
        sign * (1.0 + mant / 1024.0) * f32::from_bits(((exp as u32) + 112) << 23)
    }
}
// GGUF groups adjacent values in 32-element subblocks (16 for Q6_K).
fn unpack(raw: &[u8], kind: u32, count: usize) -> Result<Vec<f32>, String> {
    let (size, lanes) = match kind {
        0 => (4, 1),
        8 => (34, 32),
        12 => (144, 256),
        13 => (176, 256),
        14 => (210, 256),
        _ => return Err(format!("Unsupported weight type {kind}")),
    };
    let raw = raw.get(..count / lanes * size).ok_or("Truncated weights")?;
    let mut vals = Vec::with_capacity(count);
    for b in raw.chunks_exact(size) {
        if kind == 0 {
            vals.push(f32::from_le_bytes(b.try_into().unwrap()));
            continue;
        }
        if kind == 8 {
            let d = half(b);
            vals.extend(b[2..].iter().map(|&x| d * (x as i8 as f32)));
            continue;
        }
        if kind == 14 {
            let d = half(&b[208..]);
            for i in 0..256 {
                let half_block = i / 128;
                let quarter = i % 128 / 32;
                let lane = i % 32;
                let lo =
                    (b[half_block * 64 + (quarter % 2) * 32 + lane] >> (4 * (quarter / 2))) & 15;
                let hi = (b[128 + half_block * 32 + lane] >> (2 * quarter)) & 3;
                let q = (lo + 16 * hi) as i32 - 32;
                vals.push(d * (b[192 + i / 16] as i8 as f32) * q as f32);
            }
            continue;
        }
        let d = half(b);
        let m = half(&b[2..]);
        let s = &b[4..16];
        let qs = if kind == 12 { &b[16..] } else { &b[48..] };
        for group in 0..8 {
            let (scale, min) = if group < 4 {
                (s[group] & 63, s[group + 4] & 63)
            } else {
                (
                    (s[group + 4] & 15) | ((s[group - 4] >> 6) << 4),
                    (s[group + 4] >> 4) | ((s[group] >> 6) << 4),
                )
            };
            for lane in 0..32 {
                let mut q = (qs[(group / 2) * 32 + lane] >> (4 * (group % 2))) & 15;
                if kind == 13 {
                    q |= ((b[16 + lane] >> group) & 1) << 4;
                }
                vals.push(d * scale as f32 * q as f32 - m * min as f32);
            }
        }
    }
    Ok(vals)
}
