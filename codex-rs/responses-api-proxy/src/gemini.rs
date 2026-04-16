use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Read};
use std::sync::{OnceLock, RwLock};

/// Global cache for Gemini "thought signatures".
///
/// Gemini uses these signatures to link a model's reasoning (thought) to a subsequent
/// tool call. Because the proxy processes requests and responses in separate threads
/// and streams, we store these signatures globally so they can be injected into
/// the next outgoing request for a given call ID.
///
/// Uses `OnceLock` for thread-safe lazy initialization and `RwLock` to allow
/// concurrent reads while ensuring exclusive access for writes.
fn thought_signatures() -> &'static RwLock<HashMap<String, String>> {
    static SIGNATURES: OnceLock<RwLock<HashMap<String, String>>> = OnceLock::new();
    SIGNATURES.get_or_init(|| RwLock::new(HashMap::new()))
}

pub fn translate_request(req: Value) -> Value {
    let mut messages: Vec<Value> = Vec::new();

    // 1. Map instructions to system message
    if let Some(instructions) = req.get("instructions").and_then(|v| v.as_str()) {
        if !instructions.is_empty() {
            messages.push(json!({
                "role": "system",
                "content": instructions
            }));
        }
    }

    // 2. Map input items to messages
    if let Some(inputs) = req.get("input").and_then(|v| v.as_array()) {
        for input in inputs {
            if let Some(msg_type) = input.get("type").and_then(|v| v.as_str()) {
                if msg_type == "message" {
                    let role = input.get("role").and_then(|v| v.as_str()).unwrap_or("user");

                    // Map content array
                    let content = if let Some(contents) =
                        input.get("content").and_then(|v| v.as_array())
                    {
                        let mut final_content = Vec::new();
                        for c in contents {
                            if let Some(c_type) = c.get("type").and_then(|v| v.as_str()) {
                                match c_type {
                                    "input_text" | "output_text" => {
                                        if let Some(text) = c.get("text").and_then(|v| v.as_str()) {
                                            final_content.push(json!({
                                                "type": "text",
                                                "text": text
                                            }));
                                        }
                                    }
                                    "input_image" => {
                                        if let Some(url) =
                                            c.get("image_url").and_then(|v| v.as_str())
                                        {
                                            final_content.push(json!({
                                                "type": "image_url",
                                                "image_url": { "url": url }
                                            }));
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                        json!(final_content)
                    } else {
                        json!([])
                    };

                    messages.push(json!({
                        "role": role,
                        "content": content
                    }));
                } else if msg_type == "function_call" || msg_type == "custom_tool_call" {
                    let call_id = input
                        .get("call_id")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default();
                    let name = input
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default();
                    let arguments = input
                        .get("arguments")
                        .or_else(|| input.get("input"))
                        .and_then(|v| v.as_str())
                        .unwrap_or_default();

                    let mut tool_call = json!({
                        "id": call_id,
                        "type": "function",
                        "function": {
                            "name": name,
                            "arguments": arguments
                        }
                    });

                    let mut merged = false;
                    if let Some(last) = messages.last_mut() {
                        if last.get("role").and_then(|v| v.as_str()) == Some("assistant") {
                            if let Some(obj) = last.as_object_mut() {
                                if !obj.contains_key("tool_calls") {
                                    obj.insert("tool_calls".to_string(), json!([]));
                                }
                                if let Some(tool_calls) =
                                    obj.get_mut("tool_calls").and_then(|v| v.as_array_mut())
                                {
                                    if let Ok(sigs) = thought_signatures().read() {
                                        if let Some(sig) = sigs.get(call_id) {
                                            if let Some(tool_call_obj) = tool_call.as_object_mut() {
                                                tool_call_obj.insert(
                                                    "extra_content".to_string(),
                                                    json!({
                                                        "google": {
                                                            "thought_signature": sig
                                                        }
                                                    }),
                                                );
                                            }
                                        }
                                    }

                                    tool_calls.push(tool_call.clone());
                                    merged = true;
                                }
                            }
                        }
                    }

                    if !merged {
                        if let Ok(sigs) = thought_signatures().read() {
                            if let Some(sig) = sigs.get(call_id) {
                                if let Some(tool_call_obj) = tool_call.as_object_mut() {
                                    tool_call_obj.insert(
                                        "extra_content".to_string(),
                                        json!({
                                            "google": {
                                                "thought_signature": sig
                                            }
                                        }),
                                    );
                                }
                            }
                        }

                        messages.push(json!({
                            "role": "assistant",
                            "content": null,
                            "tool_calls": [tool_call]
                        }));
                    }
                } else if msg_type == "function_call_output"
                    || msg_type == "custom_tool_call_output"
                {
                    let call_id = input
                        .get("call_id")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default();
                    let output = input.get("output");

                    let content_text = if let Some(Value::String(s)) = output {
                        s.clone()
                    } else if let Some(val) = output {
                        val.to_string()
                    } else {
                        String::new()
                    };

                    messages.push(json!({
                        "role": "tool",
                        "tool_call_id": call_id,
                        "content": content_text
                    }));
                }
            }
        }
    }

    let mut chat_req = json!({
        "model": req.get("model").unwrap_or(&json!("gemini-3-flash-preview")),
        "messages": messages,
    });

    if let Some(stream) = req.get("stream") {
        chat_req["stream"] = stream.clone();
    }

    if let Some(tools) = req.get("tools").and_then(|v| v.as_array()) {
        let mut chat_tools = Vec::new();
        for tool in tools {
            // Codex Responses API sometimes puts the function fields right at the root of the tool object
            if tool.get("name").is_some() {
                let mut function_obj = json!({});
                if let Some(name) = tool.get("name") {
                    function_obj["name"] = name.clone();
                }
                if let Some(desc) = tool.get("description") {
                    function_obj["description"] = desc.clone();
                }
                if let Some(params) = tool.get("parameters") {
                    function_obj["parameters"] = params.clone();
                }
                chat_tools.push(json!({
                    "type": "function",
                    "function": function_obj
                }));
            } else if let Some(t_type) = tool.get("type").and_then(|v| v.as_str()) {
                if t_type == "function" {
                    chat_tools.push(tool.clone());
                } else if t_type == "web_search" {
                    // Gemini has its own google search grounding but it's not exposed via standard tools API like this.
                    // Ignore non-function tools for now to prevent 400 errors.
                }
            }
        }
        chat_req["tools"] = json!(chat_tools);
    }

    if let Some(tool_choice) = req.get("tool_choice") {
        chat_req["tool_choice"] = tool_choice.clone();
    }

    chat_req
}

pub fn translate_sse_event_with_extraction(
    event_line: &str,
    extracted_text: &mut String,
    last_tool_call_id: &mut Option<String>,
    emitted_tool_call_ids: &mut std::collections::HashSet<String>,
) -> Option<String> {
    if !event_line.starts_with("data: ") {
        if event_line.trim().is_empty() {
            return None;
        }
        return Some(event_line.to_string());
    }

    let data_str = &event_line[6..];
    if data_str.trim() == "[DONE]" {
        return Some("data: [DONE]".to_string());
    }

    let Ok(chat_event) = serde_json::from_str::<Value>(data_str) else {
        return Some(event_line.to_string());
    };

    let choices = chat_event.get("choices").and_then(|v| v.as_array());
    let mut responses_events = Vec::new();

    if let Some(choices) = choices {
        for choice in choices {
            if let Some(delta) = choice.get("delta") {
                let mut chunk_thought_sig = None;
                if let Some(extra) = delta.get("extra_content").and_then(|v| v.as_object()) {
                    if let Some(google) = extra.get("google").and_then(|v| v.as_object()) {
                        if let Some(sig) = google.get("thought_signature").and_then(|v| v.as_str())
                        {
                            chunk_thought_sig = Some(sig.to_string());
                        }
                    }
                }

                if let Some(content) = delta.get("content").and_then(|v| v.as_str()) {
                    if !content.is_empty() {
                        extracted_text.push_str(content);
                        responses_events.push(json!({
                            "type": "response.output_text.delta",
                            "delta": content
                        }));
                    }
                }
                if let Some(tool_calls) = delta.get("tool_calls").and_then(|v| v.as_array()) {
                    for tc in tool_calls {
                        if let Some(func) = tc.get("function") {
                            let call_id = tc.get("id").and_then(|v| v.as_str()).unwrap_or_default();
                            let name = func
                                .get("name")
                                .and_then(|v| v.as_str())
                                .unwrap_or_default();
                            let arguments = func
                                .get("arguments")
                                .and_then(|v| v.as_str())
                                .unwrap_or_default();

                            if !call_id.is_empty() {
                                *last_tool_call_id = Some(call_id.to_string());
                                if !emitted_tool_call_ids.contains(call_id) {
                                    emitted_tool_call_ids.insert(call_id.to_string());
                                }
                            }

                            if let Some(extra) = tc.get("extra_content").and_then(|v| v.as_object())
                            {
                                if let Some(google) =
                                    extra.get("google").and_then(|v| v.as_object())
                                {
                                    if let Some(sig) =
                                        google.get("thought_signature").and_then(|v| v.as_str())
                                    {
                                        chunk_thought_sig = Some(sig.to_string());
                                    }
                                }
                            }

                            responses_events.push(json!({
                                "type": "response.output_item.done",
                                "item": {
                                    "type": "function_call",
                                    "name": name,
                                    "arguments": arguments,
                                    "call_id": call_id
                                }
                            }));
                        }
                    }
                }

                if let Some(sig) = chunk_thought_sig {
                    if let Some(last_id) = last_tool_call_id.as_ref() {
                        if let Ok(mut sigs) = thought_signatures().write() {
                            sigs.insert(last_id.clone(), sig);
                        }
                    }
                }
            }
        }
    }

    if responses_events.is_empty() {
        return None;
    }

    let mut result = String::new();
    for (i, ev) in responses_events.iter().enumerate() {
        result.push_str("data: ");
        result.push_str(&ev.to_string());
        if i < responses_events.len() - 1 {
            result.push_str("\n\n");
        }
    }

    Some(result)
}

pub struct GeminiSseAdapter<R: Read> {
    reader: BufReader<R>,
    buffer: Vec<u8>,
    header_yielded: bool,
    footer_yielded: bool,
    response_id: String,
    item_added_yielded: bool,
    // Accumulate the full text for output_item.done
    full_text: String,
    last_tool_call_id: Option<String>,
    emitted_tool_call_ids: std::collections::HashSet<String>,
}

impl<R: Read> GeminiSseAdapter<R> {
    pub fn new(inner: R) -> Self {
        Self {
            reader: BufReader::new(inner),
            buffer: Vec::new(),
            header_yielded: false,
            footer_yielded: false,
            item_added_yielded: false,
            full_text: String::new(),
            last_tool_call_id: None,
            emitted_tool_call_ids: std::collections::HashSet::new(),
            response_id: format!(
                "resp_gemini_{}",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_millis()
            ),
        }
    }
}

impl<R: Read> Read for GeminiSseAdapter<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            if !self.buffer.is_empty() {
                let to_copy = std::cmp::min(buf.len(), self.buffer.len());
                buf[..to_copy].copy_from_slice(&self.buffer[..to_copy]);
                self.buffer.drain(..to_copy);
                return Ok(to_copy);
            }

            if !self.header_yielded {
                let header = format!(
                    "data: {{\"type\": \"response.created\", \"response\": {{\"id\": \"{}\"}}}}\n\n",
                    self.response_id
                );
                self.buffer.extend_from_slice(header.as_bytes());
                self.header_yielded = true;
                continue;
            }

            let mut line = String::new();
            match self.reader.read_line(&mut line) {
                Ok(0) => {
                    if !self.footer_yielded {
                        if self.item_added_yielded {
                            let done_event = format!(
                                "data: {{\"type\": \"response.output_item.done\", \"item\": {{\"id\": \"item_{}\", \"type\": \"message\", \"role\": \"assistant\", \"content\": [{{\"type\": \"output_text\", \"text\": {} }}]}}}}\n\n",
                                self.response_id,
                                serde_json::to_string(&self.full_text).unwrap()
                            );
                            self.buffer.extend_from_slice(done_event.as_bytes());
                        }

                        let footer = format!(
                            "data: {{\"type\": \"response.completed\", \"response\": {{\"id\": \"{}\"}}}}\n\n",
                            self.response_id
                        );
                        self.buffer.extend_from_slice(footer.as_bytes());
                        self.footer_yielded = true;
                        continue;
                    }
                    return Ok(0);
                }
                Ok(_) => {
                    let trimmed = line.trim_end_matches('\n').trim_end_matches('\r');
                    let mut text_content = String::new();

                    if let Some(translated) = translate_sse_event_with_extraction(
                        trimmed,
                        &mut text_content,
                        &mut self.last_tool_call_id,
                        &mut self.emitted_tool_call_ids,
                    ) {
                        if !self.item_added_yielded && !text_content.is_empty() {
                            let added_event = format!(
                                "data: {{\"type\": \"response.output_item.added\", \"item\": {{\"id\": \"item_{}\", \"type\": \"message\", \"role\": \"assistant\", \"content\": [{{\"type\": \"output_text\", \"text\": \"\"}}]}}}}\n\n",
                                self.response_id
                            );
                            self.buffer.extend_from_slice(added_event.as_bytes());
                            self.item_added_yielded = true;
                        }

                        self.full_text.push_str(&text_content);
                        self.buffer.extend_from_slice(translated.as_bytes());
                        self.buffer.extend_from_slice(b"\n\n");
                    }
                }
                Err(e) => return Err(e),
            }
        }
    }
}
