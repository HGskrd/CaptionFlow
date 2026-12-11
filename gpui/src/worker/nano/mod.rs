//! CaptionFlow's CPU inference path for the bundled Cohere Transcribe 2 Nano weights.
mod encoder;
mod math;
mod weights;

use math::{attention, norm, residual, rotate, silu};
use sha2::{Digest, Sha256};
use std::path::Path;
use weights::Weights;

impl Weights {
    fn linear(&self, path: &str, x: &[f32]) -> Vec<f32> {
        self.dense[&format!("{path}.weight")].apply(
            x,
            self.small.get(&format!("{path}.bias")).map(Vec::as_slice),
        )
    }
    fn normalized(&self, block: &str, layer: &str, x: &[f32]) -> Vec<f32> {
        norm(x, &self.small[&format!("{block}.{layer}.weight")])
    }
    fn ffn(&self, path: &str, x: &[f32]) -> Vec<f32> {
        let mut gate = self.linear(&format!("{path}.gate_proj"), x);
        let up = self.linear(&format!("{path}.up_proj"), x);
        for (g, u) in gate.iter_mut().zip(up) {
            *g = silu(*g) * u;
        }
        self.linear(&format!("{path}.down_proj"), &gate)
    }
}
struct Cache {
    audio_k: Vec<f32>,
    audio_v: Vec<f32>,
    text_k: Vec<f32>,
    text_v: Vec<f32>,
}
pub struct Recognizer {
    weights: Weights,
    language_id: usize,
}
impl Recognizer {
    pub fn load(path: &Path, language: &str) -> Result<Self, String> {
        let bytes = std::fs::read(path).map_err(|e| format!("Reading Nano weights: {e}"))?;
        let expected = crate::runtime_assets::CohereModel::Nano.weights().sha256;
        if format!("{:x}", Sha256::digest(&bytes)) != expected {
            return Err("Cohere Nano model checksum mismatch.".into());
        }
        let weights = Weights::parse(&bytes)?;
        let language_id = match language {
            "" | "auto" => 21,
            "ar" | "de" | "el" | "en" | "es" | "fr" | "it" | "ja" | "ko" | "nl" | "pl" | "pt"
            | "vi" | "zh" => {
                let token = format!("<|{language}|>");
                weights
                    .tokens
                    .iter()
                    .position(|v| v == &token)
                    .ok_or("Language missing from vocabulary")?
            }
            _ => return Err(format!("Unsupported speech language {language}")),
        };
        Ok(Self {
            weights,
            language_id,
        })
    }
    pub fn transcribe(&self, samples: &[f32]) -> Result<String, String> {
        if samples.len() < 320 {
            return Ok(String::new());
        }
        if samples.len() > 35 * 16000 {
            return Err("Nano audio segment exceeds 35 seconds.".into());
        }
        let w = &self.weights;
        let audio = encoder::encode(w, samples);
        let mut caches: Vec<_> = (0..4)
            .map(|i| {
                let att = format!("dec.blocks.{i}.cross_attn");
                let audio_k = w.normalized(&att, "k_norm", &w.linear(&format!("{att}.k"), &audio));
                Cache {
                    audio_k,
                    audio_v: w.linear(&format!("{att}.v"), &audio),
                    text_k: vec![],
                    text_v: vec![],
                }
            })
            .collect();
        let embeddings = &w.dense["dec.embed.token.weight"];
        let prompt = [13764, 7, 4, 5, 221, self.language_id];
        let mut token = prompt[0];
        let mut bytes = Vec::new();
        for pos in 0..511 {
            let mut x = embeddings.embedding(token);
            for (i, cache) in caches.iter_mut().enumerate() {
                let block = format!("dec.blocks.{i}");
                let att = format!("{block}.self_attn");
                let h = w.normalized(&block, "norm_self", &x);
                let mut q = w.normalized(&att, "q_norm", &w.linear(&format!("{att}.q"), &h));
                let mut k = w.normalized(&att, "k_norm", &w.linear(&format!("{att}.k"), &h));
                rotate(&mut q, 8, 128, pos);
                rotate(&mut k, 4, 128, pos);
                cache.text_k.extend(k);
                cache.text_v.extend(w.linear(&format!("{att}.v"), &h));
                let y = attention(&q, &cache.text_k, &cache.text_v, 8, 4, 128);
                residual(&mut x, w.linear(&format!("{att}.out"), &y), 1.);
                let att = format!("{block}.cross_attn");
                let h = w.normalized(&block, "norm_cross", &x);
                let q = w.normalized(&att, "q_norm", &w.linear(&format!("{att}.q"), &h));
                let y = attention(&q, &cache.audio_k, &cache.audio_v, 8, 8, 128);
                residual(&mut x, w.linear(&format!("{att}.out"), &y), 1.);
                let h = w.normalized(&block, "norm_ff", &x);
                residual(&mut x, w.ffn(&format!("{block}.ffn"), &h), 1.);
            }
            if let Some(&next) = prompt.get(pos + 1) {
                token = next;
                continue;
            }
            let logits = embeddings.apply(&norm(&x, &w.small["dec.final_norm.weight"]), None);
            token = logits
                .iter()
                .enumerate()
                .max_by(|a, b| a.1.total_cmp(b.1))
                .unwrap()
                .0;
            if token == 3 {
                break;
            }
            let piece = &w.tokens[token];
            if piece.starts_with("<|") || matches!(token, 0 | 2 | 4) {
                continue;
            }
            if let Some(byte) = piece
                .strip_prefix("<0x")
                .and_then(|s| s.strip_suffix('>'))
                .and_then(|s| u8::from_str_radix(s, 16).ok())
            {
                bytes.push(byte);
            } else {
                bytes.extend(piece.replace('▁', " ").bytes());
            }
        }
        Ok(String::from_utf8_lossy(&bytes).trim().to_owned())
    }
}
