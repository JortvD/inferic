use inferic_protocol::benchmark::{CORPUS_SEED, Group};
use serde_json::{Value, json};

#[derive(Clone, Copy)]
pub enum Fixture {
    Text,
    Tool,
    Screenshot,
    Solo,
    Cached,
    Repo,
    Context16K,
    Context48K,
    Mixed,
}

impl Fixture {
    pub fn id(self) -> &'static str {
        match self {
            Self::Text => "short_text",
            Self::Tool => "tool_arguments",
            Self::Screenshot => "screenshot",
            Self::Solo => "sustained_decode",
            Self::Cached => "cached_tool_followup",
            Self::Repo => "uncached_repository",
            Self::Context16K => "context_16k",
            Self::Context48K => "context_48k",
            Self::Mixed => "prefill_during_decode",
        }
    }

    pub fn group(self) -> Group {
        match self {
            Self::Cached | Self::Repo | Self::Mixed => Group::Concurrent,
            Self::Context16K | Self::Context48K => Group::LongContext,
            _ => Group::Solo,
        }
    }

    pub fn controlled(self) -> bool {
        !matches!(self, Self::Text | Self::Tool | Self::Screenshot)
    }

    pub fn request(self, salt: &str, index: u32, warming: bool, scales: (usize, usize)) -> Value {
        let tool = json!({"type":"function","name":"read_file","description":"Read the requested path.",
            "parameters":{"type":"object","properties":{"path":{"type":"string"}}, "required":["path"],"additionalProperties":false}});
        let role = |role, content| json!({"role":role,"content":content});
        let write = "Generate a long Rust regression test with many assertions about this repository. Continue for at least 300 tokens.";
        let status = "Reply exactly with READY.";
        let mut body = json!({});
        let input = match self {
            Self::Text => json!(status),
            Self::Tool => {
                body["tools"] = json!([tool]);
                body["tool_choice"] = json!({"type":"function","name":"read_file"});
                json!("Call read_file with path src/lib.rs.")
            }
            Self::Screenshot => json!([role(
                "user",
                json!([
                    {"type":"input_image","image_url":"", "detail":"auto"},
                    {"type":"input_text","text":"Reply with one word naming the dominant color."}
                ])
            )]),
            Self::Solo => json!(write),
            Self::Cached => {
                body["tools"] = json!([tool]);
                body["tool_choice"] = json!("none");
                let starter = "Read src/lib.rs and inspect the retry policy.\n";
                let details = repo(300);
                json!([
                    role("developer", json!(details)),
                    role("user", json!(starter)),
                    {"type":"function_call","call_id":"call_fixture","name":"read_file","arguments":"{\"path\":\"src/lib.rs\"}"},
                    {"type":"function_call_output","call_id":"call_fixture","output":"pub const RETRIES: u32 = 3;"},
                    role("user", json!(if warming { "Check the file." } else { write }))
                ])
            }
            Self::Repo => json!(format!("{}\n{write}", repo(400))),
            Self::Context16K => json!(format!("{}\n{write}", repo(scales.0))),
            Self::Context48K => json!(format!("{}\n{write}", repo(scales.1))),
            Self::Mixed if index == 0 => json!(write),
            Self::Mixed => json!(format!("{}\n{write}", repo(scales.0))),
        };
        body["input"] = input;
        if matches!(self, Self::Screenshot) {
            body["input"][0]["content"][0]["image_url"] = json!(format!(
                "data:image/png;base64,{}",
                "iVBORw0KGgoAAAANSUhEUgAAAUAAAADACAIAAAD6NS2RAAAC/UlEQVR4nO3csaldVxRFUfXgBiQHQqkLU18qwKAKVIVDt6HA8UsE7/mjvSZ/wCjgwlkzORzuh0+f/wKiPpx/AfAyAUOYgCFMwBAmYAgTMIS9ZcB/f//RdX4S8AIBC5gwAQuYMAELmDCXWBAmYAgTMIQJGMIEDGEChjABQ9jbBPztzy/A7ydgCBMwhAkYwgQMYQKGMAFDmIAhTMAQJmAIEzCECRjCBAxhAoYwAUOYgCFMwBAmYAgTMIQJGMIEDGEChjABQ5iAIUzAECZgCBMwhAkYwgQMYQKGsPuAf/77DzvOF8lTBMyD80XyFAHz4HyRPEXAPDhfJE8RMA/OF8lT7gMGXiZgCBMwhAkYwgQMYQKGMAFDmIAhTMAQJmAIEzCECRjC7gM+f75Py3kzUwRMzHkzUwRMzHkzU+4DBl4mYAgTMIQJGMIEDGEChjABQ5iAIUzAECZgCLsP+PxpHv/f+Y7fLQHzBs53/G4JmDdwvuN36z5g4GUChjABQ5iAIUzAECZgCBMwhAkYwgQMYQKGMAFDmIAhTMAQJmAIEzCECRjCBAxhAoYwAUOYgCFMwBAmYAgTMIQJGMIEDGEChjABQ5iAIUzAECZgCBMwhB0H/PWPj/zC+T4YJ+Bp5/tgnICnne+DcQKedr4Pxgl42vk+GCfgaef7YJyAp53vg3ECnna+D8YJeNr5Phgn4Gnn+2CcgKed74NxAp52vg/GCXja+T4YJ+Bp5/tgnICnne+DcQKedr4Pxgl42vk+GCfgaef7YJyAp53vg3ECnna+D8b5qR2ECRjCBAxhAoYwAUOYgCFMwBAmYAgTMIQJGMIEDGEChjABQ5iAIUzAECZgCBMwhAkYwgQMYQKGMAFDmIAhTMAQJmAIEzCECRjCBAxhAoYwAUOYgCFMwBAmYAgTMIQJGMIEDGEChjABQ5iAIUzAECZgCBMwhAkYwgQMYQKGMAFDmIAhTMAQJmAIEzCECRjCBAxhAoYwAUOYgCFMwBAmYAgTMIQJGMIEDGEChrD/AJrWuXraSU2TAAAAAElFTkSuQmCC"
            ));
        }
        body["model"] = json!("inferic");
        body["stream"] = json!(true);
        body["store"] = json!(false);
        body["reasoning"] = json!({"effort":"none"});
        body["temperature"] = json!(0);
        body["seed"] = json!(CORPUS_SEED + index as u64);
        body["inferic_prefix"] = json!([]);
        body["cache_salt"] = json!(salt);
        body["max_output_tokens"] = json!(if warming {
            64
        } else if self.controlled() {
            if matches!(self, Self::Mixed) && index == 0 {
                384
            } else {
                192
            }
        } else {
            96
        });
        body["ignore_eos"] = json!(self.controlled() && !warming);
        body
    }
}

pub const CORRECTNESS: &[(Fixture, u32)] = &[
    (Fixture::Text, 1),
    (Fixture::Tool, 1),
    (Fixture::Screenshot, 1),
];
pub const COMPACT: &[(Fixture, u32)] = &[
    (Fixture::Solo, 1),
    (Fixture::Cached, 2),
    (Fixture::Context16K, 1),
];
pub const FULL: &[(Fixture, u32)] = &[
    (Fixture::Solo, 1),
    (Fixture::Cached, 2),
    (Fixture::Cached, 4),
    (Fixture::Repo, 2),
    (Fixture::Repo, 4),
    (Fixture::Context16K, 1),
    (Fixture::Context48K, 1),
    (Fixture::Mixed, 2),
    (Fixture::Mixed, 4),
];

pub fn repo(lines: usize) -> String {
    use std::fmt::Write;
    let mut buffer = String::with_capacity(lines * 66);
    buffer.push_str("Synthetic repository context.\n");
    for index in 0..lines {
        let id = (CORPUS_SEED + index as u64 * 7919) % 1_000_003;
        writeln!(
            buffer,
            "fn regression_{index}() {{ assert_eq!(retry({id}), Ok({id})); }}"
        )
        .unwrap();
    }
    buffer
}

pub fn correct(
    fixture: Fixture,
    response: &Value,
    text: &str,
    tokens: u64,
    cap: u64,
    warm: bool,
) -> bool {
    match fixture {
        Fixture::Text => text.trim().eq_ignore_ascii_case("READY"),
        Fixture::Tool => response["output"].as_array().is_some_and(|output| {
            output.iter().any(|item| {
                item["type"] == "function_call"
                    && item["name"] == "read_file"
                    && item["arguments"]
                        .as_str()
                        .and_then(|s| serde_json::from_str::<Value>(s).ok())
                        .is_some_and(|args| args == json!({"path":"src/lib.rs"}))
            })
        }),
        Fixture::Screenshot => text.to_ascii_lowercase().contains("red"),
        _ if warm => tokens > 0 && response.is_object(),
        _ => tokens == cap && !text.trim().is_empty(),
    }
}
