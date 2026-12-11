//! Reader for the single checksummed Nano Q4_K_M checkpoint used by the installer.
use super::math::{Group, Linear, Panels, TILE};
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
            let count: usize = dims.iter().product();
            let raw = data.get(base + offset..).ok_or("Invalid GGUF offset")?;
            let output = *dims.last().ok_or("Missing matrix dimensions")?;
            if kind != 0 {
                w.dense
                    .insert(name, quantized(raw, kind, count / output, output)?);
                continue;
            }
            let values: Vec<_> = raw
                .get(..count * 4)
                .ok_or("Truncated float weights")?
                .chunks_exact(4)
                .map(|v| f32::from_le_bytes(v.try_into().unwrap()))
                .collect();
            let pointwise =
                name == "enc.pre_encode.conv.3.weight" || name == "enc.pre_encode.conv.6.weight";
            if pointwise {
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
// Pack the GGUF codes directly. No model-sized array of floats is allocated.
fn pack<const K: usize>(
    raw: &[u8],
    input: usize,
    output: usize,
    block_size: usize,
    block_width: usize,
    fill: impl Fn(&[u8], usize, usize, &mut Group<K>),
) -> Result<Vec<Group<K>>, String> {
    let rows = raw
        .get(..input / block_width * block_size * output)
        .ok_or("Truncated quantized weights")?;
    let groups_per_row = input / K;
    let mut groups = vec![Group::zero(); groups_per_row * output / TILE];
    for (r, row) in rows
        .chunks_exact(input / block_width * block_size)
        .enumerate()
    {
        let panel = (r / TILE) * groups_per_row;
        for (block, bytes) in row.chunks_exact(block_size).enumerate() {
            for g in 0..block_width / K {
                fill(
                    bytes,
                    g,
                    r % TILE,
                    &mut groups[panel + block * (block_width / K) + g],
                );
            }
        }
    }
    Ok(groups)
}
fn quantized(raw: &[u8], kind: u32, input: usize, output: usize) -> Result<Linear, String> {
    let panels = match kind {
        8 => Panels::Quant32(pack(raw, input, output, 34, 32, |b, _, ch, tile| {
            tile.scale[ch] = half(b);
            for (row, &v) in tile.codes.iter_mut().zip(&b[2..]) {
                row[ch] = v as i8;
            }
        })?),
        12 | 13 => Panels::Quant32(pack(
            raw,
            input,
            output,
            if kind == 12 { 144 } else { 176 },
            256,
            |b, g, ch, tile| {
                let s = &b[4..16];
                let (scale, min) = if g < 4 {
                    (s[g] & 63, s[g + 4] & 63)
                } else {
                    (
                        (s[g + 4] & 15) | ((s[g - 4] >> 6) << 4),
                        (s[g + 4] >> 4) | ((s[g] >> 6) << 4),
                    )
                };
                tile.scale[ch] = half(b) * scale as f32;
                tile.offset[ch] = -half(&b[2..]) * min as f32;
                let qs = if kind == 12 { &b[16..] } else { &b[48..] };
                for (i, row) in tile.codes.iter_mut().enumerate() {
                    let mut q = (qs[(g / 2) * 32 + i] >> (4 * (g % 2))) & 15;
                    if kind == 13 {
                        q |= ((b[16 + i] >> g) & 1) << 4;
                    }
                    row[ch] = q as i8;
                }
            },
        )?),
        14 => Panels::Quant16(pack(raw, input, output, 210, 256, |b, g, ch, tile| {
            tile.scale[ch] = half(&b[208..]) * (b[192 + g] as i8 as f32);
            for (i, row) in tile.codes.iter_mut().enumerate() {
                let k = g * 16 + i;
                let half_block = k / 128;
                let quarter = k % 128 / 32;
                let lane = k % 32;
                let lo =
                    (b[half_block * 64 + (quarter % 2) * 32 + lane] >> (4 * (quarter / 2))) & 15;
                let hi = (b[128 + half_block * 32 + lane] >> (2 * quarter)) & 3;
                row[ch] = (lo + 16 * hi) as i8 - 32;
            }
        })?),
        _ => return Err(format!("Unsupported weight type {kind}")),
    };
    Ok(Linear {
        input,
        output,
        panels,
    })
}
