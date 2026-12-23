//! FreeHand runtime/agent.py text_size and estimate_tokens. This estimate is
//! only for the display between a transcript edit and the next model response.
use serde_json::Value;

const IMAGE_TOKENS: u64 = 1500;

#[derive(Default)]
pub struct Size {
    chars: u64,
    pub items: usize,
    pub bytes: usize,
    pub images: u64,
}

impl Size {
    pub fn measure(items: &[Value], bytes: usize) -> Self {
        let mut size = Self {
            items: items.len(),
            bytes,
            ..Self::default()
        };
        size.array(items);
        size
    }

    // Match json.dumps(..., ensure_ascii=False), including spaces after
    // separators. Do not serialize base64 payloads or allocate another copy.
    fn array(&mut self, items: &[Value]) {
        self.chars += 2 + 2 * items.len().saturating_sub(1) as u64;
        for value in items {
            self.value(value);
        }
    }
    fn value(&mut self, value: &Value) {
        match value {
            Value::Array(a) => self.array(a),
            Value::Object(obj) => {
                if let Some(kind @ ("input_image" | "image" | "image_url")) = value["type"].as_str()
                {
                    self.images += 1;
                    self.chars += 12 + kind.len() as u64; // {"type": "..."}
                    return;
                }
                self.chars += 2 + 2 * obj.len().saturating_sub(1) as u64;
                for (key, value) in obj {
                    self.chars += quoted_len(key) + 2;
                    self.value(value);
                }
            }
            Value::String(s) => self.chars += quoted_len(s),
            _ => self.chars += value.to_string().len() as u64,
        }
    }
    pub fn estimate(&self, tokens: u64, after: &Self) -> u64 {
        let text = tokens.saturating_sub(self.images * IMAGE_TOKENS);
        (text as f64 * after.chars as f64 / self.chars as f64
            + (after.images * IMAGE_TOKENS) as f64)
            .round_ties_even() as u64
    }
}

fn quoted_len(s: &str) -> u64 {
    2 + s
        .chars()
        .map(|c| match c {
            '"' | '\\' | '\n' | '\t' | '\r' | '\x08' | '\x0c' => 2,
            '\x00'..='\x1f' => 6,
            _ => 1,
        })
        .sum::<u64>()
}

// Match an image-only edit without copying or publishing image data. A short
// label and a new user message are allowed, but all previous text must remain.
pub fn viewed_images(before: &[Value], after: &[Value]) -> Option<Vec<Value>> {
    #[derive(PartialEq)]
    enum Part<'a> {
        Text(&'a str),
        Fields(Vec<(&'a str, &'a Value)>, bool),
    }
    fn flatten(items: &[Value]) -> (Vec<Part<'_>>, Vec<&str>) {
        let mut parts = Vec::new();
        let mut images = Vec::new();
        for item in items {
            let fields = item
                .as_object()
                .into_iter()
                .flatten()
                .filter(|(k, _)| *k != "content")
                .map(|(k, v)| (k.as_str(), v))
                .collect();
            parts.push(Part::Fields(fields, item["role"] == "user"));
            if let Some(text) = item["content"].as_str() {
                parts.push(Part::Text(text));
            }
            for part in item["content"].as_array().into_iter().flatten() {
                if let Some(url) = part["image_url"]
                    .as_str()
                    .filter(|_| part["type"] == "input_image")
                {
                    images.push(url);
                } else if let Some(text) = part["text"].as_str() {
                    parts.push(Part::Text(text));
                } else {
                    parts.push(Part::Fields(vec![("part", part)], false));
                }
            }
        }
        (parts, images)
    }
    let (old, had) = flatten(before);
    let (new, images) = flatten(after);
    let mut old = old.iter().peekable();
    let mut label = 0;
    for part in new {
        if old.next_if_eq(&&part).is_some() {
            continue;
        }
        match part {
            Part::Text(s) => label += s.chars().count(),
            Part::Fields(_, true) => (),
            _ => return None,
        }
    }
    if old.next().is_some() || label > 400 {
        return None;
    }
    let mut added = vec![];
    for url in images.into_iter().filter(|url| !had.contains(url)) {
        let (bytes, dimensions) = crate::attachments::image_info(url)?;
        let mut image = serde_json::json!({"kb":bytes/1024});
        if let Some((w, h)) = dimensions {
            image["w"] = w.into();
            image["h"] = h.into();
        }
        added.push(image);
    }
    (!added.is_empty()).then_some(added)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn edit_estimates_match_freehand_for_unicode_and_images() {
        let old = Size::measure(&[json!({"role":"user","content":"hello中文"})], 0);
        let new = Size::measure(&[json!({"role":"user","content":"short"})], 0);
        assert_eq!(old.estimate(10000, &new), 9500);
        let text = json!({"type":"message","role":"user","content":[{"type":"input_text","text":"x".repeat(4000)}]});
        let image = json!({"type":"message","role":"user","content":[{"type":"input_image","image_url":"A".repeat(5000)}]});
        let old = Size::measure(std::slice::from_ref(&text), 0);
        let new = Size::measure(&[text, image], 0);
        assert_eq!((old.chars, new.chars, new.images), (4086, 4161, 1));
        let first = old.estimate(10000, &new);
        assert_eq!(first, 11684);
        assert_eq!(new.estimate(first, &old), 10000);
    }
}
