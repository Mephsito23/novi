//! Transcript edit metadata. Token estimates use the same request as compaction.
use serde_json::Value;

pub struct Size {
    pub items: usize,
    pub bytes: usize,
    pub images: u64,
}

impl Size {
    pub fn measure(items: &[Value], bytes: usize) -> Self {
        Self {
            items: items.len(),
            bytes,
            images: items.iter().map(images).sum(),
        }
    }
}

fn images(value: &Value) -> u64 {
    match value {
        Value::Array(a) => a.iter().map(images).sum(),
        Value::Object(_)
            if matches!(
                value["type"].as_str(),
                Some("input_image" | "image" | "image_url")
            ) =>
        {
            1
        }
        Value::Object(map) => map.values().map(images).sum(),
        _ => 0,
    }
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
    fn edit_counts_images_without_counting_payload_as_text() {
        let items = [json!({"role":"user","content":"hello中文"})];
        let usage = crate::compaction::Usage::new("model", "", &items, 10000);
        let image = json!({"content":[{"type":"input_image","image_url":"A".repeat(50000)}]});
        let edited = [items[0].clone(), image];
        assert_eq!(Size::measure(&edited, 0).images, 1);
        assert_eq!(
            crate::compaction::context_tokens("model", "", &edited, Some(&usage)),
            11200
        );
    }
}
