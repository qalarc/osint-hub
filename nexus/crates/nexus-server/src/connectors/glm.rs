//! GLM connector — the model behind NEXUS: one general chat turn (`chat`),
//! and the investigation story built on it.
//! OpenAI-compatible chat completions at {GLM_API_BASE} (default api.z.ai),
//! model glm-5.3-flash; falls back to the local ollama model. Operator-instance
//! feature (key never on public demo).

use crate::config::ConnectorCfg;
use serde_json::{json, Value};

pub fn key_present(cfg: &ConnectorCfg) -> bool {
    cfg.glm_api_key.as_deref().map(|k| !k.is_empty()).unwrap_or(false)
}

fn base(cfg: &ConnectorCfg) -> String {
    cfg.glm_api_base.trim_end_matches('/').to_string()
}

/// Configured reasoning effort, "high" when none is set.
pub fn default_effort(cfg: &ConnectorCfg) -> String {
    if cfg.glm_reasoning_effort.is_empty() {
        "high".to_string()
    } else {
        cfg.glm_reasoning_effort.clone()
    }
}

/// glm-5.3 family REQUIRES thinking enabled (disabling is rejected by z.ai);
/// depth is controlled via reasoning_effort. Other models: omit entirely.
fn thinking_params(model: &str, effort: &str) -> Value {
    if model.starts_with("glm-5.3") {
        json!({"thinking": {"type": "enabled"}, "reasoning_effort": effort})
    } else {
        json!({})
    }
}

pub struct Story {
    pub blurb: String,
    pub story_md: String,
}

/// One turn. `effort` and `model` empty mean "the configured one".
pub struct Chat<'a> {
    pub system: &'a str,
    pub user: &'a str,
    pub max_tokens: u32,
    pub temperature: f32,
    pub effort: &'a str,
    pub model: &'a str,
    /// Ask for a JSON object on both routes; locally this schema enforces it.
    pub json_schema: Option<Value>,
}

impl<'a> Chat<'a> {
    pub fn new(system: &'a str, user: &'a str) -> Self {
        Self { system, user, max_tokens: 4000, temperature: 0.2, effort: "", model: "", json_schema: None }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Usage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
}

impl Usage {
    pub fn add(&mut self, other: &Usage) {
        self.prompt_tokens += other.prompt_tokens;
        self.completion_tokens += other.completion_tokens;
        self.total_tokens += other.total_tokens;
    }
}

pub struct Reply {
    pub content: String,
    pub usage: Usage,
    /// false = answered by the local ollama model
    pub remote: bool,
}

/// One chat turn: the remote model when a key is configured, else — or after
/// a quota/auth failure — the local ollama model. `glm_allow_local` off means
/// no fallback, so a failure is a failure.
pub async fn chat(http: &reqwest::Client, cfg: &ConnectorCfg, req: &Chat<'_>) -> Result<Reply, String> {
    let model = if req.model.is_empty() { cfg.glm_model.clone() } else { req.model.to_string() };
    let effort = if req.effort.is_empty() { default_effort(cfg) } else { req.effort.to_string() };
    let messages = json!([
        {"role": "system", "content": req.system},
        {"role": "user", "content": req.user},
    ]);

    let mut last = String::from("no route worked");
    if key_present(cfg) {
        let key = cfg.glm_api_key.as_deref().unwrap_or("");
        let mut body = json!({
            "model": model,
            "messages": messages,
            "temperature": req.temperature,
            "max_tokens": req.max_tokens,
        });
        if req.json_schema.is_some() {
            body["response_format"] = json!({"type": "json_object"});
        }
        if let Value::Object(map) = thinking_params(&model, &effort) {
            for (k, v) in map {
                body[k] = v;
            }
        }
        // z.ai spells its endpoint two ways; a failure on one is retried on
        // the other. A base on another host is used as configured — nothing
        // else is tried behind its back.
        let mut bases = vec![base(cfg)];
        if bases[0].starts_with("https://api.z.ai/") {
            bases.push("https://api.z.ai/api/coding/paas/v4".into());
            bases.push("https://api.z.ai/api/paas/v4".into());
        }
        for b in &bases {
            let url = format!("{b}/chat/completions");
            let resp = http
                .post(&url)
                .timeout(std::time::Duration::from_secs(120))
                .bearer_auth(key)
                .json(&body)
                .send()
                .await;
            match resp {
                Ok(r) if r.status().is_success() => {
                    let v: Value = r.json().await.map_err(|e| format!("bad GLM JSON: {e}"))?;
                    let message = v
                        .get("choices")
                        .and_then(|c| c.get(0))
                        .and_then(|c| c.get("message"))
                        .cloned()
                        .unwrap_or(Value::Null);
                    return Ok(Reply { content: content_of(&message), usage: usage_of(&v), remote: true });
                }
                Ok(r) => {
                    let status = r.status();
                    let text = r.text().await.unwrap_or_default();
                    if matches!(status.as_u16(), 429 | 401 | 403) {
                        last = format!("remote GLM unavailable (HTTP {status}) — trying next/local");
                        continue; // try next base, then local fallback
                    }
                    last = format!("{b} -> HTTP {status}: {}", text.chars().take(160).collect::<String>());
                }
                Err(e) => last = format!("{b}: {e}"),
            }
        }
    }

    // local fallback
    if !cfg.glm_allow_local {
        return Err(format!(
            "remote GLM unavailable ({last}); the local fallback is off on this instance"
        ));
    }
    let model = if cfg.glm_local_model.is_empty() {
        "glm-4.7-flash:32k".to_string()
    } else {
        cfg.glm_local_model.clone()
    };
    let mut body = json!({
        "model": model,
        "messages": messages,
        "stream": false,
        "options": {"temperature": req.temperature},
    });
    if let Some(schema) = &req.json_schema {
        body["format"] = schema.clone();
    }
    // ollama drops idle keep-alive connections when it swaps models; reqwest
    // doesn't retry non-idempotent POSTs on a dead pooled connection — so on a
    // send error, retry once with a FRESH client (no pool).
    let mut attempt = 0;
    let resp = loop {
        attempt += 1;
        let client = if attempt == 1 {
            http.clone()
        } else {
            reqwest::Client::builder()
                .user_agent("nexus/0.1")
                .build()
                .map_err(|e| format!("client build: {e}"))?
        };
        match client
            .post("http://127.0.0.1:11434/api/chat")
            .timeout(std::time::Duration::from_secs(300))
            .json(&body)
            .send()
            .await
        {
            Ok(r) => break r,
            Err(e) if attempt == 1 => {
                tracing::debug!("local GLM send retry after: {e}");
            }
            Err(e) => {
                return Err(format!(
                    "remote GLM failed ({last}); local GLM ({model}) unreachable: {e}"
                ))
            }
        }
    };
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(format!(
            "remote GLM failed ({last}); local GLM HTTP {status}: {}",
            text.chars().take(160).collect::<String>()
        ));
    }
    let v: Value = serde_json::from_str(&text).map_err(|e| format!("bad local GLM JSON: {e}"))?;
    let content = v
        .get("message")
        .and_then(|m| m.get("content"))
        .and_then(|c| c.as_str())
        .unwrap_or("")
        .to_string();
    Ok(Reply { content, usage: usage_of(&v), remote: false })
}

/// The text of a chat message. `content` may be a plain string OR typed
/// blocks ([{type:"thinking"...},{type:"text",text:...}]): concatenate the
/// text blocks, ignore the thinking ones. A message with no content falls
/// back to its reasoning.
fn content_of(message: &Value) -> String {
    match message.get("content") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(blocks)) => blocks
            .iter()
            .filter(|b| b.get("type").and_then(|t| t.as_str()) == Some("text"))
            .filter_map(|b| b.get("text").and_then(|x| x.as_str()))
            .collect::<Vec<_>>()
            .join(""),
        Some(_) => String::new(),
        None => message.get("reasoning_content").and_then(|c| c.as_str()).unwrap_or("").to_string(),
    }
}

/// Tokens spent, from either API's shape.
fn usage_of(v: &Value) -> Usage {
    let n = |x: &Value, k: &str| x.get(k).and_then(|t| t.as_u64()).unwrap_or(0);
    if let Some(u) = v.get("usage") {
        return Usage { prompt_tokens: n(u, "prompt_tokens"), completion_tokens: n(u, "completion_tokens"), total_tokens: n(u, "total_tokens") };
    }
    // ollama: prompt_eval_count / eval_count
    let p = n(v, "prompt_eval_count");
    let c = n(v, "eval_count");
    Usage { prompt_tokens: p, completion_tokens: c, total_tokens: p + c }
}

/// Generate an investigation story: {summary (≤40 words), story (markdown)}.
pub async fn story(
    http: &reqwest::Client,
    cfg: &ConnectorCfg,
    person_name: &str,
    digest: &str,
) -> Result<Story, String> {
    let system = "You are an investigation analyst writing for an OSINT workbench.         You receive verified findings (entity graph + evidence provenance) about a person.         Return STRICT JSON: {\"summary\": string, \"story\": string}.         summary: <=40 words, factual, hedge uncertainty.         story: markdown, H1 headline, sections (## What we can see, ## Cross-platform footprint, ## Reliability & caveats, ## Suggested next steps).         Every factual claim must reference the finding labels/evidence titles given.         Explicitly separate VERIFIED (linked evidence) from INFERRED (name-candidate noise).         Write directly about the person in third person — never mention the source material or the mechanics of this task.         No speculation about private life; this is due-diligence journalism support.";
    let user = format!(
        "Person: {person_name}\n\nVerified findings digest:\n{digest}\n\nWrite the summary and the story."
    );
    let reply = chat(
        http,
        cfg,
        &Chat {
            system,
            user: &user,
            max_tokens: 12000,
            temperature: 0.4,
            effort: "",
            model: "",
            json_schema: Some(json!({
                "type": "object",
                "properties": {"summary": {"type": "string"}, "story": {"type": "string"}},
                "required": ["summary", "story"],
            })),
        },
    )
    .await?;
    parse_story(&reply.content)
}

fn parse_story(content: &str) -> Result<Story, String> {
    let trimmed = content
        .trim()
        .trim_start_matches("```json")
        .trim_start_matches("```")
        .trim_end_matches("```")
        .trim();
    // 1. strict JSON
    if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
        if let Some(s) = extract(&v) {
            return Ok(s);
        }
    }
    // 2. find an embedded JSON object
    if let (Some(start), Some(end)) = (trimmed.find('{'), trimmed.rfind('}')) {
        if end > start {
            if let Ok(v) = serde_json::from_str::<Value>(&trimmed[start..=end]) {
                if let Some(s) = extract(&v) {
                    return Ok(s);
                }
            }
        }
    }
    // 3. graceful: prose output → whole text becomes the story, first sentence the blurb
    if trimmed.len() > 80 {
        let blurb: String = trimmed
            .split(['.', '\n'])
            .map(|s| s.trim())
            .find(|s| s.len() > 20)
            .map(|s| s.chars().take(200).collect::<String>())
            .unwrap_or_default();
        return Ok(Story {
            blurb,
            story_md: trimmed.to_string(),
        });
    }
    Err(format!(
        "GLM returned unusable content: {}",
        trimmed.chars().take(120).collect::<String>()
    ))
}

fn extract(v: &Value) -> Option<Story> {
    let blurb = v.get("summary").and_then(|s| s.as_str()).unwrap_or("").trim().to_string();
    let story = v.get("story").and_then(|s| s.as_str()).unwrap_or("").trim().to_string();
    if blurb.is_empty() || story.is_empty() {
        None
    } else {
        Some(Story { blurb, story_md: story })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_is_a_string_or_text_blocks() {
        assert_eq!(content_of(&json!({"content": "hi"})), "hi");
        assert_eq!(
            content_of(&json!({"content": [{"type": "thinking", "thinking": "…"}, {"type": "text", "text": "a"}, {"type": "text", "text": "b"}]})),
            "ab"
        );
        assert_eq!(content_of(&json!({"reasoning_content": "only reasoning"})), "only reasoning");
        assert_eq!(content_of(&json!({"content": [{"type": "image"}]})), "");
    }

    #[test]
    fn usage_from_either_api() {
        let u = usage_of(&json!({"usage": {"prompt_tokens": 36, "completion_tokens": 35, "total_tokens": 71}}));
        assert_eq!((u.prompt_tokens, u.completion_tokens, u.total_tokens), (36, 35, 71));
        let o = usage_of(&json!({"prompt_eval_count": 10, "eval_count": 4}));
        assert_eq!((o.prompt_tokens, o.completion_tokens, o.total_tokens), (10, 4, 14));
        assert_eq!(usage_of(&json!({})), Usage::default());
    }

    #[test]
    fn only_glm_5_3_models_are_asked_to_think() {
        assert_eq!(thinking_params("glm-5.3-flash", "medium")["reasoning_effort"], "medium");
        assert_eq!(thinking_params("glm-4.5-air", "medium"), json!({}));
    }
}
