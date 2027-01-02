//! Conversation messages, and how each model server wants them written.

use crate::picture::load;
use serde::{Deserialize, Serialize};
use serde_json::ser::Formatter;
use serde_json::{Value, json};
use std::io::Write;
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Call {
    pub id: String,
    pub name: String,
    pub args: Value,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "lowercase")]
pub enum Msg {
    System {
        text: String,
    },
    User {
        text: String,
        /// Where the user's own words begin. Before that is what the harness added.
        #[serde(default)]
        skip: usize,
        /// Copies that the conversation keeps, see picture.rs.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        pictures: Vec<PathBuf>,
    },
    Assistant {
        text: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        calls: Vec<Call>,
        /// What a provider wants back as it was, see cloud.rs.
        #[serde(default, skip_serializing_if = "Value::is_null")]
        echo: Value,
    },
    Tool {
        id: String,
        name: String,
        text: String,
        /// Number of the receipt that holds the full output.
        #[serde(default)]
        receipt: u32,
    },
}

impl Msg {
    /// A message that the harness itself writes, such as a correction.
    pub fn automatic(text: String) -> Self {
        Msg::User { skip: text.len(), text, pictures: vec![] }
    }

    /// The user's own words, if this holds any.
    pub fn request(&self) -> Option<&str> {
        match self {
            Msg::User { text, skip, .. } => text.get(*skip..).filter(|t| !t.is_empty()),
            _ => None,
        }
    }

    pub fn text(&self) -> &str {
        match self {
            Msg::System { text } | Msg::User { text, .. } | Msg::Assistant { text, .. } | Msg::Tool { text, .. } => text,
        }
    }

    pub fn pictures(&self) -> &[PathBuf] {
        if let Msg::User { pictures, .. } = self { pictures } else { &[] }
    }

    /// For a model that can't see.
    pub fn blind(&self) -> Self {
        match self {
            Msg::User { text, skip, pictures } if !pictures.is_empty() => {
                let text = format!("{text}\n[You can't see the picture here, as this model takes none. Say so.]");
                Msg::User { text, skip: *skip, pictures: vec![] }
            }
            m => m.clone(),
        }
    }

    pub fn to_ollama(&self) -> Value {
        match self {
            Msg::System { text } => json!({"role": "system", "content": text}),
            Msg::User { text, pictures, .. } if !pictures.is_empty() => {
                let data: Vec<String> = pictures.iter().filter_map(|p| Some(load(p)?.1)).collect();
                json!({"role": "user", "content": text, "images": data})
            }
            Msg::User { text, .. } => json!({"role": "user", "content": text}),
            Msg::Assistant { text, calls, .. } if calls.is_empty() => {
                json!({"role": "assistant", "content": text})
            }
            Msg::Assistant { text, calls, .. } => json!({
                "role": "assistant",
                "content": text,
                "tool_calls": calls
                    .iter()
                    .map(|c| json!({"function": {"name": c.name, "arguments": c.args}}))
                    .collect::<Vec<_>>(),
            }),
            Msg::Tool { name, text, .. } => {
                json!({"role": "tool", "tool_name": name, "content": text})
            }
        }
    }

    pub fn to_openai(&self) -> Value {
        match self {
            Msg::Assistant { text, calls, .. } if !calls.is_empty() => json!({
                "role": "assistant",
                "content": text,
                "tool_calls": calls
                    .iter()
                    .map(|c| json!({
                        "id": c.id,
                        "type": "function",
                        "function": {"name": c.name, "arguments": c.args.to_string()},
                    }))
                    .collect::<Vec<_>>(),
            }),
            Msg::Tool { id, text, .. } => {
                json!({"role": "tool", "tool_call_id": id, "content": text})
            }
            Msg::User { text, pictures, .. } if !pictures.is_empty() => {
                let picture =
                    |(kind, data)| json!({"type": "image_url", "image_url": {"url": format!("data:{kind};base64,{data}")}});
                let parts = pictures.iter().filter_map(|p| load(p)).map(picture);
                let all: Vec<Value> = [json!({"type": "text", "text": text})].into_iter().chain(parts).collect();
                json!({"role": "user", "content": all})
            }
            other => other.to_ollama(),
        }
    }

    /// Calls and results as plain text, the way Qwen and Hermes models learned it.
    pub fn to_plain(&self) -> Value {
        match self {
            Msg::Assistant { text, calls, .. } if !calls.is_empty() => {
                let mut out = text.clone();
                for c in calls {
                    let call = spaced(&json!({"name": c.name, "arguments": c.args}));
                    out.push_str(&format!("\n<tool_call>\n{call}\n</tool_call>"));
                }
                json!({"role": "assistant", "content": if text.is_empty() { out.trim_start() } else { &out }})
            }
            Msg::Tool { text, .. } => json!({
                "role": "user",
                "content": format!("<tool_response>\n{text}\n</tool_response>"),
            }),
            other => other.to_ollama(),
        }
    }
}

/// JSON with blanks after : and , as Python writes it. That is what models have seen most, and what
/// they write themselves. A server that finds the same text again needn't read it again.
pub fn spaced(v: &Value) -> String {
    struct Blanks;
    impl Formatter for Blanks {
        fn begin_array_value<W: ?Sized + Write>(&mut self, w: &mut W, first: bool) -> std::io::Result<()> {
            w.write_all(if first { b"" } else { b", " })
        }
        fn begin_object_key<W: ?Sized + Write>(&mut self, w: &mut W, first: bool) -> std::io::Result<()> {
            w.write_all(if first { b"" } else { b", " })
        }
        fn begin_object_value<W: ?Sized + Write>(&mut self, w: &mut W) -> std::io::Result<()> {
            w.write_all(b": ")
        }
    }
    let mut out = vec![];
    let _ = v.serialize(&mut serde_json::Serializer::with_formatter(&mut out, Blanks));
    String::from_utf8(out).unwrap_or_default()
}

/// A tool as the model sees it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolDef {
    pub name: String,
    pub about: String,
    pub params: Value,
}

impl ToolDef {
    pub fn new(name: &str, about: &str, params: Value) -> Self {
        Self { name: name.into(), about: about.into(), params }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "type": "function",
            "function": {
                "name": self.name,
                "description": self.about,
                "parameters": self.params,
            }
        })
    }
}
