//! A service can reject input over HTTP or in a successful stream. Only a
//! rejection before output starts is eligible for a new model request.
use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rejection {
    Other,
    RequestOption,
    Edit,
    ToolPairs,
    Reasoning,
    Image,
    ContextFull,
    UsageLimit,
}

// Match a diagnostic on an indexed message, not e.g. tools[0].input_schema.
fn history_schema(detail: &str) -> bool {
    detail
        .split(|c: char| c.is_whitespace() || c == ':')
        .any(|field| {
            let field = field.strip_suffix(".content").unwrap_or(field);
            let Some(rest) = field
                .strip_prefix("messages")
                .or_else(|| field.strip_prefix("input"))
            else {
                return false;
            };
            let index = rest
                .strip_prefix('.')
                .or_else(|| rest.strip_prefix('[')?.strip_suffix(']'));
            index.is_some_and(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()))
        })
        && [
            "missing field",
            "invalid type",
            "unknown variant",
            "unknown field",
        ]
        .iter()
        .any(|s| detail.contains(s))
}

impl Rejection {
    fn classify(status: Option<u16>, code: &str, param: &str, message: &str) -> Self {
        if code == "subscription_sharing_usage_limit_exceeded" {
            return Self::UsageLimit;
        }
        let detail = format!("{code} {param} {message}")
            .to_ascii_lowercase()
            .replace('`', "");
        if detail.contains("effort")
            || [
                "invalid api key",
                "unknown model",
                "model not found",
                "unsupported model",
                "invalid model",
                "invalid temperature",
                "unsupported parameter",
                "invalid parameter",
                "invalid request signature",
                "invalid authentication",
                "unauthorized",
                "thinking.type",
                "reasoning.summary",
            ]
            .iter()
            .any(|s| detail.contains(s))
            || matches!(
                code,
                "model_not_found"
                    | "invalid_api_key"
                    | "unsupported_parameter"
                    | "authentication_error"
                    | "permission_error"
                    | "invalid_prompt"
                    | "insufficient_quota"
                    | "quota_exceeded"
                    | "usage_limit_reached"
                    | "billing_hard_limit_reached"
                    | "content_policy_violation"
            )
            || matches!(
                param.split(['.', '[']).next(),
                Some(
                    "model"
                        | "thinking"
                        | "reasoning"
                        | "tools"
                        | "max_tokens"
                        | "max_output_tokens"
                        | "temperature"
                        | "parallel_tool_calls"
                        | "stream_options"
                )
            )
        {
            return Self::RequestOption;
        }
        if crate::compaction::overflow(status, code, message) {
            return Self::ContextFull;
        }
        // None means a late error: generated content or steering may already exist.
        if !matches!(status, Some(200 | 400 | 422)) {
            return Self::Other;
        }
        let validation = status == Some(400)
            || status == Some(200) && matches!(code, "validation_error" | "invalid_request_error");
        if validation
            && [
                "no tool call found for function call output",
                "no tool output found for function call",
                "tool_use ids were found without tool_result blocks",
                "must be followed by tool messages responding to each",
                "number of function response parts",
                "not the same number of function calls and responses",
            ]
            .iter()
            .any(|s| detail.contains(s))
        {
            return Self::ToolPairs;
        }
        if status == Some(422) && history_schema(&detail) {
            return Self::Edit;
        }
        let message = message
            .trim()
            .trim_end_matches(['.', '!'])
            .to_ascii_lowercase();
        if detail.contains("input_image image_url normalization error")
            || detail.contains("invalid_image")
            || detail.contains("invalid image")
            || (detail.contains("image data")
                && ["invalid", "valid image", "decode"]
                    .iter()
                    .any(|s| detail.contains(s)))
            || (code == "invalid_request_error"
                && matches!(
                    message.as_str(),
                    "could not process image" | "could not process the image"
                ))
            || (status != Some(200)
                && detail
                    .split(|c: char| !c.is_alphanumeric())
                    .any(|w| matches!(w, "image" | "vision" | "multimodal"))
                && !detail.contains("temporarily unavailable"))
        {
            return Self::Image;
        }
        if validation {
            if ["encrypted", "reasoning", "thinking", "signature", "thought"]
                .iter()
                .any(|word| detail.contains(word))
                && [
                    "invalid",
                    "rejected",
                    "malformed",
                    "verify",
                    "verified",
                    "mismatch",
                    "decrypt",
                    "expired",
                    "corrupt",
                ]
                .iter()
                .any(|word| detail.contains(word))
            {
                return Self::Reasoning;
            }
            if status == Some(400) {
                return Self::Edit;
            }
        }
        Self::Other
    }
}

impl ApiError {
    pub fn rejects_edit(&self) -> bool {
        matches!(self.kind, Rejection::Edit | Rejection::ToolPairs)
            || (self.status == Some(400)
                && matches!(self.kind, Rejection::Image | Rejection::Reasoning))
    }
}

impl Model {
    pub(super) fn api_error(&self, label: &str, status: Option<u16>, error: &Value) -> ApiError {
        let message = error["message"]
            .as_str()
            .or_else(|| error.as_str())
            .or_else(|| error["code"].as_str())
            .unwrap_or("request rejected");
        let code = error["code"]
            .as_str()
            .or_else(|| error["type"].as_str())
            .unwrap_or_default();
        let kind = Rejection::classify(
            status,
            code,
            error["param"].as_str().unwrap_or_default(),
            message,
        );
        let detail: String = self.redact(message.to_owned()).chars().take(512).collect();
        let message = match kind {
            Rejection::UsageLimit => {
                "Usage limit reached on your ChatGPT plan · manage usage: https://chatgpt.com/settings/usage".to_owned()
            }
            Rejection::ContextFull => {
                let window = self.config.context_window
                    .map(|w| format!(" ({w} tokens)"))
                    .unwrap_or_default();
                format!("context too large for the model window{window} · /context to edit or /new to start fresh · {detail}")
            }
            _ => format!("{label}: {detail}"),
        };
        ApiError {
            status,
            kind,
            code: code.into(),
            retry_after: None,
            transient_stream: false,
            message,
        }
    }
}
