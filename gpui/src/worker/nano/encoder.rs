use super::{
    math::{attention, norm, residual, rotate, silu},
    weights::Weights,
};

fn spectrum(samples: &[f32], frame: usize, window: &[f32]) -> [f32; 257] {
    let mut real = [0f32; 512];
    let mut imag = [0f32; 512];
    // Center the 400-sample Hann window at this 10 ms frame. The 512-point
    // transform uses zero outside the recording.
    for (j, &win) in window.iter().enumerate() {
        let n = (frame * 160 + j) as isize - 200;
        if n >= 0 && (n as usize) < samples.len() {
            let i = n as usize;
            let sample = if i == 0 {
                samples[i]
            } else {
                samples[i] - 0.97 * samples[i - 1]
            };
            let reversed = ((j + 56) as u16).reverse_bits() >> 7;
            real[reversed as usize] = sample * win;
        }
    }
    let mut size = 2;
    while size <= 512 {
        for j in 0..size / 2 {
            let (s, c) = (-std::f32::consts::TAU * j as f32 / size as f32).sin_cos();
            for a in (j..512).step_by(size) {
                let b = a + size / 2;
                let re = real[b] * c - imag[b] * s;
                let im = real[b] * s + imag[b] * c;
                real[b] = real[a] - re;
                imag[b] = imag[a] - im;
                real[a] += re;
                imag[a] += im;
            }
        }
        size *= 2;
    }
    std::array::from_fn(|i| real[i] * real[i] + imag[i] * imag[i])
}
fn mel(w: &Weights, samples: &[f32]) -> Vec<f32> {
    let frames = samples.len() / 160;
    let mut x = vec![0.; frames * 128];
    let filters = &w.small["frontend.mel_filterbank"];
    for (t, row) in x.chunks_exact_mut(128).enumerate() {
        let power = spectrum(samples, t, &w.small["frontend.window"]);
        for (v, filter) in row.iter_mut().zip(filters.chunks_exact(257)) {
            let energy: f32 = filter.iter().zip(power.iter()).map(|(a, b)| a * b).sum();
            *v = (energy + 5.9604645e-8).ln();
        }
    }
    for f in 0..128 {
        let mean = (0..frames).map(|t| x[t * 128 + f] as f64).sum::<f64>() / frames as f64;
        let var = (0..frames)
            .map(|t| (x[t * 128 + f] as f64 - mean).powi(2))
            .sum::<f64>()
            / (frames - 1) as f64;
        let scale = (var.sqrt() + 1e-5).recip();
        for row in x.chunks_exact_mut(128) {
            row[f] = ((row[f] as f64 - mean) * scale) as f32;
        }
    }
    x
}
fn subsample(w: &Weights, mut x: Vec<f32>) -> Vec<f32> {
    let mut freq = 128;
    let mut times = x.len() / freq;
    for (stage, layer) in [0, 2, 5].into_iter().enumerate() {
        let path = format!("enc.pre_encode.conv.{layer}");
        let kernel = &w.small[&(path.clone() + ".weight")];
        let bias = &w.small[&(path + ".bias")];
        let input_channels = if stage == 0 { 1 } else { 256 };
        let nf = freq / 2;
        let nt = times.div_ceil(2);
        let mut y = vec![0.; nt * nf * 256];
        for t in 0..nt {
            for f in 0..nf {
                let row = &mut y[(t * nf + f) * 256..][..256];
                row.copy_from_slice(bias);
                for kt in 0..3 {
                    let Some(ti) = (2 * t + kt).checked_sub(1).filter(|&i| i < times) else {
                        continue;
                    };
                    for kf in 0..3 {
                        let Some(fi) = (2 * f + kf).checked_sub(1).filter(|&i| i < freq) else {
                            continue;
                        };
                        let source = &x[(ti * freq + fi) * input_channels..];
                        for (ch, o) in row.iter_mut().enumerate() {
                            *o += source[if stage == 0 { 0 } else { ch }]
                                * kernel[ch * 9 + kt * 3 + kf];
                        }
                    }
                }
            }
        }
        if stage != 0 {
            y = w.linear(&format!("enc.pre_encode.conv.{}", layer + 1), &y);
        }
        y.iter_mut().for_each(|v| *v = silu(*v));
        x = y;
        freq = nf;
        times = nt;
    }
    let mut flat = vec![0.; x.len()];
    for (row, dst) in x
        .chunks_exact(freq * 256)
        .zip(flat.chunks_exact_mut(freq * 256))
    {
        for f in 0..freq {
            for c in 0..256 {
                dst[c * freq + f] = row[f * 256 + c];
            }
        }
    }
    w.linear("enc.pre_encode.out", &flat)
}
pub(super) fn encode(w: &Weights, samples: &[f32]) -> Vec<f32> {
    let mut x = subsample(w, mel(w, samples));
    for n in 0..24 {
        let block = format!("enc.blocks.{n}");
        let h = w.normalized(&block, "norm_ff1", &x);
        residual(&mut x, w.ffn(&format!("{block}.ff1"), &h), 0.5);

        let h = w.normalized(&block, "norm_attn", &x);
        let att = format!("{block}.attn");
        let mut q = w.normalized(&att, "q_norm", &w.linear(&format!("{att}.linear_q"), &h));
        let mut k = w.normalized(&att, "k_norm", &w.linear(&format!("{att}.linear_k"), &h));
        let v = w.linear(&format!("{att}.linear_v"), &h);
        rotate(&mut q, 8, 96, 0);
        rotate(&mut k, 8, 96, 0);
        let y = attention(&q, &k, &v, 8, 8, 96);
        residual(&mut x, w.linear(&format!("{att}.linear_out"), &y), 1.);

        let conv = format!("{block}.conv");
        let h = w.normalized(&block, "norm_conv", &x);
        let gates = w.linear(&format!("{conv}.pointwise1"), &h);
        let mut glu = Vec::with_capacity(x.len());
        for row in gates.chunks_exact(1536) {
            for c in 0..768 {
                glu.push(row[c] / (1. + (-row[c + 768]).exp()));
            }
        }
        let kernel = &w.small[&format!("{conv}.depthwise.weight")];
        let bias = &w.small[&format!("{conv}.depthwise.bias")];
        let mean = &w.small[&format!("{conv}.bn.running_mean")];
        let variance = &w.small[&format!("{conv}.bn.running_var")];
        let gain = &w.small[&format!("{conv}.bn.weight")];
        let shift = &w.small[&format!("{conv}.bn.bias")];
        let mut y = vec![0.; glu.len()];
        let frames = y.len() / 768;
        for (t, row) in y.chunks_exact_mut(768).enumerate() {
            row.copy_from_slice(bias);
            for kt in 0..9 {
                let Some(i) = (t + kt).checked_sub(4).filter(|&i| i < frames) else {
                    continue;
                };
                for c in 0..768 {
                    row[c] += kernel[c * 9 + kt] * glu[i * 768 + c];
                }
            }
            for c in 0..768 {
                row[c] =
                    silu((row[c] - mean[c]) * gain[c] / (variance[c] + 1e-5).sqrt() + shift[c]);
            }
        }
        residual(&mut x, w.linear(&format!("{conv}.pointwise2"), &y), 1.);
        let h = w.normalized(&block, "norm_ff2", &x);
        residual(&mut x, w.ffn(&format!("{block}.ff2"), &h), 0.5);
    }
    w.linear("enc_dec_proj", &norm(&x, &w.small["enc.final_norm.weight"]))
}
