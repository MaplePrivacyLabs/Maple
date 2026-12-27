//! The host's structured tool output is available on demand. Do not copy
//! full inputs, nested reports, or command lists into every transcript frame.
use crate::tasks::TimelineItem;
use serde_json::Value;

#[derive(Clone, uniffi::Record)]
pub struct ToolReport {
    pub title: String,
    pub status: Option<String>,
    pub input: Option<String>,
    pub result: Option<String>,
    pub omitted_images: u32,
    pub delegation: Option<Box<Delegation>>,
    pub operations: Vec<String>,
    pub shortened: bool,
    pub thinking: bool,
}

#[derive(Clone, uniffi::Record)]
pub struct Delegation {
    pub provider: String,
    pub model: Option<String>,
    pub status: String,
    pub text: String,
    pub error: Option<String>,
    pub commands: Vec<String>,
    pub files: Vec<String>,
    pub todos: Vec<String>,
    pub tools: Vec<String>,
    pub turns: u32,
}

fn list(value: &Value, mut project: impl FnMut(&Value) -> Option<String>) -> Vec<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(&mut project)
        .collect()
}

impl Delegation {
    fn from_value(value: &Value) -> Option<Self> {
        let get = |key: &str| value.get(key)?.as_str().map(String::from);
        Some(Self {
            provider: get("provider")?,
            model: get("model"),
            status: get("status")?,
            text: get("text").unwrap_or_default(),
            error: get("error"),
            commands: list(&value["commands"], |v| {
                Some(format!(
                    "{} · {}",
                    v["status"].as_str()?,
                    v["command"].as_str()?
                ))
            }),
            files: list(&value["fileChanges"], |v| {
                Some(format!("{} · {}", v["kind"].as_str()?, v["path"].as_str()?))
            }),
            todos: list(&value["todos"], |v| {
                Some(format!(
                    "{} {}",
                    if v["completed"].as_bool()? {
                        "✓"
                    } else {
                        "○"
                    },
                    v["text"].as_str()?
                ))
            }),
            tools: value["toolCounts"]
                .as_object()
                .into_iter()
                .flatten()
                .filter_map(|(name, count)| Some(format!("{name} × {}", count.as_u64()?)))
                .collect(),
            turns: value["turns"]
                .as_u64()
                .and_then(|v| v.try_into().ok())
                .unwrap_or(0),
        })
    }
}

pub(super) fn tool_title(item: &TimelineItem) -> Option<&str> {
    item.title
        .as_deref()
        .filter(|s| !s.is_empty() && *s != "assistant")
        .or_else(|| item.label.as_ref()?["name"].as_str())
}

impl From<&TimelineItem> for ToolReport {
    fn from(item: &TimelineItem) -> Self {
        let output = item.output.as_ref().unwrap_or(&Value::Null);
        let contents = output["content"].as_array().into_iter().flatten();
        let python = item.label.as_ref().and_then(|label| label["name"].as_str()) == Some("python")
            && item
                .input
                .as_ref()
                .is_some_and(|obj| obj.get("code").is_some());
        let operations = output["structuredContent"]["phoneCalls"]
            .as_array()
            .filter(|_| python)
            .into_iter()
            .flatten()
            .take(64)
            .filter_map(|v| {
                v.as_str()
                    .filter(|s| s.len() < 80 && s.starts_with("maple."))
                    .map(str::to_owned)
            })
            .collect();
        Self {
            title: if python {
                "Python".into()
            } else {
                tool_title(item).unwrap_or_default().to_owned()
            },
            operations,
            status: item.status.clone(),
            input: item.input.as_ref().and_then(|v| {
                if python {
                    v["code"].as_str().map(str::to_owned)
                } else {
                    serde_json::to_string_pretty(v).ok()
                }
            }),
            result: output["text"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .map(String::from)
                .or_else(|| item.text.clone().filter(|s| !s.trim().is_empty()))
                .or_else(|| {
                    let body = contents
                        .clone()
                        .filter(|it| it["type"] == "text")
                        .filter_map(|it| it["text"].as_str())
                        .collect::<Vec<_>>()
                        .join("\n");
                    (!body.is_empty()).then_some(body)
                }),
            omitted_images: contents
                .filter(|it| it["type"] == "image" && it["dataOmitted"] == true)
                .count() as u32,
            delegation: Delegation::from_value(&output["structuredContent"]["mapleExternalAgent"])
                .map(Box::new),
            shortened: item.truncated.is_some(),
            thinking: matches!(item.item_type.as_str(), "thinking" | "reasoning"),
        }
    }
}
