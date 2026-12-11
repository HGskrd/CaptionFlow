// Included as a child of history so serialized segment internals stay private.
use super::*;

fn stamp(seconds: f64, sep: char) -> String {
    let ms = (seconds * 1000.).round() as u64;
    format!(
        "{:02}:{:02}:{:02}{sep}{:03}",
        ms / 3600000,
        ms / 60000 % 60,
        ms / 1000 % 60,
        ms % 1000
    )
}

impl Transcript {
    pub fn timed(&self) -> bool {
        !self.segments.is_empty()
            && self.segments.iter().all(|u| {
                matches!(u.audio_range,Some([a,b]) if a>=0. && b.is_finite() && b>a)
                    && u.original.is_some()
            })
    }
    pub fn export(&self, ext: &str) -> io::Result<String> {
        if ext == "json" {
            return Ok(serde_json::to_string_pretty(self)?);
        }
        let mut out = String::new();
        if matches!(ext, "vtt" | "srt") {
            if !self.timed() {
                return Err(io::Error::other(
                    "No complete audio timing for this session.",
                ));
            }
            let sep = if ext == "vtt" {
                out.push_str("WEBVTT\n\n");
                '.'
            } else {
                ','
            };
            for (i, u) in self.segments.iter().enumerate() {
                let [a, b] = u.audio_range.unwrap();
                out.push_str(&format!(
                    "{}\n{} --> {}\n",
                    i + 1,
                    stamp(a, sep),
                    stamp(b, sep)
                ));
                if let Some(id) = &u.speaker {
                    out.push_str(&format!("Speaker {id}: "));
                }
                for c in u.original.iter().chain(u.translations.values()) {
                    let line = c.text.split_whitespace().collect::<Vec<_>>().join(" ");
                    out.push_str(
                        &line
                            .replace('&', "&amp;")
                            .replace('<', "&lt;")
                            .replace('>', "&gt;"),
                    );
                    out.push('\n');
                }
                out.push('\n');
            }
        } else if ext == "md" && !self.segments.is_empty() {
            for u in &self.segments {
                if let Some([a, _]) = u.audio_range {
                    out.push_str(&format!("**{}** ", stamp(a, '.')));
                }
                if let Some(id) = &u.speaker {
                    out.push_str(&format!("**Speaker {id}** "));
                }
                if let Some(c) = &u.original {
                    out.push_str(&c.text);
                }
                out.push_str("\n\n");
                for (lang, c) in &u.translations {
                    out.push_str(&format!("> **{lang}** {}\n\n", c.text));
                }
            }
        } else {
            out.push_str(&self.original);
            for (lang, text) in &self.translations {
                out.push_str(&format!("\n\n{lang}\n{text}"));
            }
        }
        Ok(out)
    }
}
