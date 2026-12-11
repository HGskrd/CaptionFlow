use std::{sync::OnceLock, thread};

pub(super) const TILE: usize = 16;

// A group holds one original GGUF scale and offset per output channel.
// Transposing the integer codes lets adjacent SIMD lanes compute different outputs.
#[derive(Clone)]
pub(super) struct Group<const K: usize> {
    pub scale: [f32; TILE],
    pub offset: [f32; TILE],
    pub codes: [[i8; TILE]; K],
}
impl<const K: usize> Group<K> {
    pub fn zero() -> Self {
        Self {
            scale: [0.; TILE],
            offset: [0.; TILE],
            codes: [[0; TILE]; K],
        }
    }
}
pub(super) enum Panels {
    Float(Vec<f32>),
    Quant16(Vec<Group<16>>),
    Quant32(Vec<Group<32>>),
}
pub struct Linear {
    pub input: usize,
    pub output: usize,
    pub(super) panels: Panels,
}
fn expand<const K: usize>(groups: &[Group<K>], destination: &mut [f32]) {
    for (group, dst) in groups.iter().zip(destination.chunks_exact_mut(K * TILE)) {
        for (codes, row) in group.codes.iter().zip(dst.chunks_exact_mut(TILE)) {
            for j in 0..TILE {
                row[j] = group.scale[j] * f32::from(codes[j]) + group.offset[j];
            }
        }
    }
}
// A decoder step has one input row. Accumulate its quantized dot products in
// registers, applying the group's affine transform once per output channel.
fn decode_row<const K: usize>(groups: &[Group<K>], x: &[f32], mut sum: [f32; TILE]) -> [f32; TILE] {
    for (group, inputs) in groups.iter().zip(x.chunks_exact(K)) {
        let mut dot = [0.; TILE];
        let mut total = 0.;
        for (&v, codes) in inputs.iter().zip(&group.codes) {
            total += v;
            for j in 0..TILE {
                dot[j] += v * f32::from(codes[j]);
            }
        }
        for j in 0..TILE {
            sum[j] += group.scale[j] * dot[j] + group.offset[j] * total;
        }
    }
    sum
}

impl Linear {
    fn panel<'a>(&'a self, index: usize, scratch: &'a mut Vec<f32>) -> &'a [f32] {
        let n = self.input * TILE;
        match &self.panels {
            Panels::Float(p) => &p[index * n..][..n],
            Panels::Quant16(groups) => {
                scratch.resize(n, 0.);
                let len = self.input / 16;
                expand(&groups[index * len..][..len], scratch);
                scratch
            }
            Panels::Quant32(groups) => {
                scratch.resize(n, 0.);
                let len = self.input / 32;
                expand(&groups[index * len..][..len], scratch);
                scratch
            }
        }
    }
    pub fn from_rows(rows: &[f32], input: usize, output: usize) -> Self {
        assert_eq!(output % TILE, 0);
        let mut panels = vec![0.0; rows.len()];
        for (p, panel) in panels.chunks_exact_mut(input * TILE).enumerate() {
            for j in 0..TILE {
                let row = &rows[(p * TILE + j) * input..][..input];
                for (k, &v) in row.iter().enumerate() {
                    panel[k * TILE + j] = v;
                }
            }
        }
        Self {
            input,
            output,
            panels: Panels::Float(panels),
        }
    }
    pub fn embedding(&self, id: usize) -> Vec<f32> {
        let mut scratch = Vec::new();
        self.panel(id / TILE, &mut scratch)
            .chunks_exact(TILE)
            .map(|row| row[id % TILE])
            .collect()
    }
    pub fn apply(&self, x: &[f32], bias: Option<&[f32]>) -> Vec<f32> {
        let frames = x.len() / self.input;
        assert!(frames > 0 && frames * self.input == x.len());
        let panels = self.output / TILE;
        let mut tiles = vec![0.0; frames * self.output];
        static THREADS: OnceLock<usize> = OnceLock::new();
        let cores = *THREADS.get_or_init(|| {
            thread::available_parallelism()
                .map_or(1, usize::from)
                .min(8)
        });
        let workers = cores
            .min((frames * self.output * self.input).div_ceil(2_000_000))
            .min(panels);
        let work = |first: usize, slice: &mut [f32]| {
            let mut scratch = Vec::new();
            for (p, chunk) in slice.chunks_exact_mut(frames * TILE).enumerate() {
                let panel = p + first;
                let mut init = [0.; TILE];
                if let Some(b) = bias {
                    init.copy_from_slice(&b[panel * TILE..][..TILE]);
                }
                if frames == 1 {
                    match &self.panels {
                        Panels::Quant16(groups) => {
                            let n = self.input / 16;
                            chunk.copy_from_slice(&decode_row(&groups[panel * n..][..n], x, init));
                            continue;
                        }
                        Panels::Quant32(groups) => {
                            let n = self.input / 32;
                            chunk.copy_from_slice(&decode_row(&groups[panel * n..][..n], x, init));
                            continue;
                        }
                        Panels::Float(_) => {}
                    }
                }
                let weights = self.panel(panel, &mut scratch);
                let mut f = 0;
                while f + 4 <= frames {
                    let acc = product::<4>(weights, &x[f * self.input..], self.input, init);
                    chunk[f * TILE..(f + 4) * TILE].copy_from_slice(acc.as_flattened());
                    f += 4;
                }
                while f < frames {
                    let acc = product::<1>(weights, &x[f * self.input..], self.input, init);
                    chunk[f * TILE..(f + 1) * TILE].copy_from_slice(&acc[0]);
                    f += 1;
                }
            }
        };
        if workers == 1 {
            work(0, &mut tiles);
        } else {
            let group = panels.div_ceil(workers);
            thread::scope(|s| {
                for (i, part) in tiles.chunks_mut(group * frames * TILE).enumerate() {
                    let work = &work;
                    s.spawn(move || work(i * group, part));
                }
            });
        }
        if frames == 1 {
            return tiles;
        }
        let mut out = vec![0.; tiles.len()];
        for (p, tile) in tiles.chunks_exact(frames * TILE).enumerate() {
            for (frame, row) in tile.chunks_exact(TILE).enumerate() {
                out[frame * self.output + p * TILE..][..TILE].copy_from_slice(row);
            }
        }
        out
    }
}
// Contiguous output channels let LLVM vectorize multiply-adds on SSE2 and NEON.
// Four frames share each weight load during the acoustic encoder pass.
#[inline(always)]
fn product<const N: usize>(
    w: &[f32],
    x: &[f32],
    stride: usize,
    init: [f32; TILE],
) -> [[f32; TILE]; N] {
    let mut acc = [init; N];
    for (k, weights) in w.chunks_exact(TILE).enumerate() {
        for f in 0..N {
            let v = x[f * stride + k];
            for j in 0..TILE {
                acc[f][j] += v * weights[j];
            }
        }
    }
    acc
}
pub fn silu(x: f32) -> f32 {
    x / (1. + (-x).exp())
}
pub fn norm(x: &[f32], w: &[f32]) -> Vec<f32> {
    let mut out = x.to_vec();
    for row in out.chunks_exact_mut(w.len()) {
        let mean = row.iter().map(|v| v * v).sum::<f32>() / (w.len() as f32);
        let scale = (mean + 2.4414062e-10).sqrt().recip();
        for (v, g) in row.iter_mut().zip(w) {
            *v = (*v * scale) * g;
        }
    }
    out
}
pub fn residual(x: &mut [f32], y: Vec<f32>, scale: f32) {
    assert_eq!(x.len(), y.len());
    for (a, b) in x.iter_mut().zip(y) {
        *a += scale * b;
    }
}
pub fn rotate(x: &mut [f32], heads: usize, width: usize, start: usize) {
    for (t, row) in x.chunks_exact_mut(heads * width).enumerate() {
        for j in 0..width / 2 {
            let phase = (start + t) as f32 * 10000f32.powf(-2. * j as f32 / width as f32);
            let (s, c) = phase.sin_cos();
            for head in row.chunks_exact_mut(width) {
                let a = head[j];
                let b = head[j + width / 2];
                head[j] = a * c - b * s;
                head[j + width / 2] = a * s + b * c;
            }
        }
    }
}
// Decoder self-attention only passes past and current keys, so no causal mask is needed.
pub fn attention(
    q: &[f32],
    k: &[f32],
    v: &[f32],
    heads: usize,
    kv_heads: usize,
    width: usize,
) -> Vec<f32> {
    let count = k.len() / (width * kv_heads);
    let mut out = vec![0.; q.len()];
    let mut scores = vec![0.; count];
    let inv = (width as f32).sqrt().recip();
    for (i, query) in q.chunks_exact(width).enumerate() {
        let head = (i % heads) * kv_heads / heads;
        for (t, score) in scores.iter_mut().enumerate() {
            let key = &k[(t * kv_heads + head) * width..][..width];
            *score = query.iter().zip(key).map(|(a, b)| a * b).sum::<f32>() * inv;
        }
        let max = scores.iter().copied().fold(f32::NEG_INFINITY, f32::max);
        for s in &mut scores {
            *s = (*s - max).exp();
        }
        let total = scores.iter().sum::<f32>();
        let dest = &mut out[i * width..][..width];
        for (t, &s) in scores.iter().enumerate() {
            let w = s / total;
            for (o, &b) in dest.iter_mut().zip(&v[(t * kv_heads + head) * width..]) {
                *o += w * b;
            }
        }
    }
    out
}
