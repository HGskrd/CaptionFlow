pub(super) fn is_cjk(c: char) -> bool {
    matches!(
        c as u32,
        0x3040..=0x30FF | 0x3400..=0x9FFF | 0xF900..=0xFAFF
    )
}

pub(super) fn is_sentence_terminator(c: char) -> bool {
    matches!(c, '.' | '!' | '?' | '…' | '。' | '！' | '？' | '؟')
}

pub(super) fn is_phrase_terminator(c: char) -> bool {
    matches!(c, '.' | '!' | '?' | ';' | ':' | '。' | '！' | '？' | '؟')
}

/// Split text into display words while preserving trailing spaces and splitting CJK ideographs.
pub(crate) fn tokenize_words(text: &str) -> Vec<String> {
    if text.trim().is_empty() {
        return Vec::new();
    }
    let mut words = Vec::new();
    let mut current = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c.is_whitespace() {
            if !current.is_empty() {
                current.push(c);
                while chars.peek().is_some_and(|next| next.is_whitespace()) {
                    current.push(chars.next().unwrap());
                }
                words.push(std::mem::take(&mut current));
            }
            continue;
        }
        if is_cjk(c) {
            if !current.is_empty() {
                words.push(std::mem::take(&mut current));
            }
            current.push(c);
            // Keep trailing CJK/ASCII punctuation and whitespace attached to this character.
            while let Some(&next) = chars.peek() {
                if next.is_whitespace() {
                    current.push(chars.next().unwrap());
                    while chars.peek().is_some_and(|w| w.is_whitespace()) {
                        current.push(chars.next().unwrap());
                    }
                    break;
                }
                if !next.is_alphanumeric() && !is_cjk(next) && next != '\'' && next != '’' {
                    current.push(chars.next().unwrap());
                } else {
                    break;
                }
            }
            words.push(std::mem::take(&mut current));
        } else {
            current.push(c);
        }
    }
    if !current.is_empty() {
        words.push(current);
    }
    words
}

pub(super) fn alignment_key(word: &str) -> String {
    word.trim()
        .trim_matches(|c: char| !c.is_alphanumeric())
        .to_lowercase()
}

pub(super) fn levenshtein_alignment(old: &[String], new: &[String]) -> Vec<(usize, usize)> {
    let a: Vec<String> = old.iter().map(|w| alignment_key(w)).collect();
    let b: Vec<String> = new.iter().map(|w| alignment_key(w)).collect();
    let m = a.len();
    let n = b.len();
    let mut costs = vec![0usize; (m + 1) * (n + 1)];
    let stride = n + 1;
    for i in 0..=m {
        costs[i * stride] = i;
    }
    for (j, cost) in costs.iter_mut().take(n + 1).enumerate() {
        *cost = j;
    }
    for i in 1..=m {
        for j in 1..=n {
            let sub = costs[(i - 1) * stride + (j - 1)] + usize::from(a[i - 1] != b[j - 1]);
            let del = costs[(i - 1) * stride + j] + 1;
            let ins = costs[i * stride + (j - 1)] + 1;
            costs[i * stride + j] = sub.min(del).min(ins);
        }
    }
    let mut steps = Vec::with_capacity(m.max(n));
    let (mut i, mut j) = (m, n);
    while i > 0 || j > 0 {
        if i > 0
            && j > 0
            && costs[i * stride + j]
                == costs[(i - 1) * stride + (j - 1)] + usize::from(a[i - 1] != b[j - 1])
        {
            steps.push((1, 1));
            i -= 1;
            j -= 1;
        } else if i > 0 && costs[i * stride + j] == costs[(i - 1) * stride + j] + 1 {
            steps.push((1, 0));
            i -= 1;
        } else {
            steps.push((0, 1));
            j -= 1;
        }
    }
    steps.reverse();
    steps
}
