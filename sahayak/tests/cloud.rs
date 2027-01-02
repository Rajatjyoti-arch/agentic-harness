//! The whole program against servers that answer as the documentation of Anthropic, OpenAI and
//! DeepSeek says, and that refuse what those refuse.

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};

const KEY: &str = "test-key-0123456789";

/// What a request had in it.
struct Asked {
    path: String,
    head: String,
    body: Value,
}

fn read(s: &TcpStream) -> Option<Asked> {
    let mut r = BufReader::new(s);
    let mut first = String::new();
    r.read_line(&mut first).ok()?;
    let (mut head, mut len) = (String::new(), 0);
    loop {
        let mut line = String::new();
        r.read_line(&mut line).ok()?;
        if line.trim().is_empty() {
            break;
        }
        let line = line.to_lowercase();
        if let Some(n) = line.strip_prefix("content-length:") {
            len = n.trim().parse().ok()?;
        }
        head += &line;
    }
    let mut body = vec![0; len];
    r.read_exact(&mut body).ok()?;
    Some(Asked { path: first.split(' ').nth(1)?.into(), head, body: serde_json::from_slice(&body).unwrap_or_default() })
}

/// A provider that answers each request with what `answer` makes of it: a status and a body.
fn provider(mut answer: impl FnMut(usize, &Asked) -> (u16, String) + Send + 'static) -> (String, Arc<Mutex<Vec<Asked>>>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", l.local_addr().unwrap());
    let seen: Arc<Mutex<Vec<Asked>>> = Arc::default();
    let log = seen.clone();
    std::thread::spawn(move || {
        for s in l.incoming() {
            let Ok(mut s) = s else { continue };
            let Some(asked) = read(&s) else { continue };
            let n = log.lock().unwrap().len();
            let (status, body) = answer(n, &asked);
            log.lock().unwrap().push(asked);
            let _ = write!(s, "HTTP/1.1 {status} X\r\nretry-after: 0\r\ncontent-length: {}\r\n\r\n{body}", body.len());
        }
    });
    (url, seen)
}

fn events(all: &[Value]) -> String {
    all.iter().map(|e| format!("event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap_or("x"))).collect()
}

struct Place(PathBuf);

impl Place {
    fn new(config: &Value) -> Self {
        let base = std::env::temp_dir().join(format!("sahayak-cloud-{}", sahayak::sys::new_id()));
        std::fs::create_dir_all(base.join("home")).unwrap();
        std::fs::create_dir_all(base.join("work")).unwrap();
        std::fs::write(base.join("home/config.json"), config.to_string()).unwrap();
        std::fs::write(base.join("work/note.txt"), "the kettle costs 42 euros\n").unwrap();
        Self(base)
    }

    fn run(&self, args: &[&str], typed: &str) -> Output {
        let mut c = Command::new(env!("CARGO_BIN_EXE_sahayak"))
            .args(args)
            .current_dir(self.0.join("work"))
            .env("SAHAYAK_HOME", self.0.join("home"))
            .env("TEST_KEY", KEY)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        c.stdin.take().unwrap().write_all(typed.as_bytes()).unwrap();
        c.wait_with_output().unwrap()
    }

    fn ask(&self) -> String {
        self.ask_and_see().0
    }

    /// The answer, and what else is shown.
    fn ask_and_see(&self) -> (String, String) {
        let o = self.run(&["-p", "What does the kettle in note.txt cost?"], "");
        let (out, err) = (String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
        assert!(o.status.success(), "{out}\n{err}");
        (out.into_owned(), err.into_owned())
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn model(url: &str, api: &str) -> Value {
    json!({"model": {"url": url, "model": "big", "api": api, "key_env": "TEST_KEY", "ctx": 100_000, "effort": "low"}})
}

#[test]
fn claude_gets_its_thoughts_back_unchanged() {
    let usage = json!({"input_tokens": 10, "cache_read_input_tokens": 90, "cache_creation_input_tokens": 0});
    let start = json!({"type": "message_start", "message": {"usage": usage}});
    let (s, d, e) = ("content_block_start", "content_block_delta", "content_block_stop");
    let first = events(&[
        start.clone(),
        json!({"type": s, "index": 0, "content_block": {"type": "thinking", "thinking": "", "signature": ""}}),
        json!({"type": "ping"}),
        json!({"type": d, "index": 0, "delta": {"type": "thinking_delta", "thinking": "I have to "}}),
        json!({"type": d, "index": 0, "delta": {"type": "thinking_delta", "thinking": "look."}}),
        json!({"type": d, "index": 0, "delta": {"type": "signature_delta", "signature": "c2ln"}}),
        json!({"type": e, "index": 0}),
        json!({"type": s, "index": 1, "content_block": {"type": "tool_use", "id": "toolu_1", "name": "read", "input": {}}}),
        json!({"type": d, "index": 1, "delta": {"type": "input_json_delta", "partial_json": "{\"path\": \"no"}}),
        json!({"type": d, "index": 1, "delta": {"type": "input_json_delta", "partial_json": "te.txt\"}"}}),
        json!({"type": e, "index": 1}),
        json!({"type": s, "index": 2, "content_block": {"type": "tool_use", "id": "toolu_2", "name": "list", "input": {}}}),
        json!({"type": e, "index": 2}),
        json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"}, "usage": {"output_tokens": 20}}),
        json!({"type": "message_stop"}),
    ]);
    let second = events(&[
        start,
        json!({"type": s, "index": 0, "content_block": {"type": "text", "text": ""}}),
        json!({"type": d, "index": 0, "delta": {"type": "text_delta", "text": "The kettle costs 42 euros."}}),
        json!({"type": e, "index": 0}),
        json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 8}}),
        json!({"type": "message_stop"}),
    ]);
    // Busy at first, which is no reason to give up.
    let (url, seen) = provider(move |n, _| match n {
        0 => (529, json!({"type": "error", "error": {"type": "overloaded_error", "message": "Overloaded"}}).to_string()),
        1 => (200, first.clone()),
        _ => (200, second.clone()),
    });
    assert_eq!(Place::new(&model(&url, "anthropic")).ask().trim(), "The kettle costs 42 euros.");

    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 3);
    let (one, two) = (&seen[1], &seen[2]);
    assert!(one.path.ends_with("/v1/messages") && one.head.contains(&format!("x-api-key: {KEY}")), "{}", one.head);
    assert!(one.head.contains("anthropic-version: 20") && !one.head.contains("authorization"));
    // The newest models refuse a temperature.
    assert!(one.body["temperature"].is_null() && one.body["max_tokens"].as_u64() > Some(8000));
    assert_eq!(one.body["output_config"]["effort"], "low");
    assert!(one.body["tools"][0]["input_schema"].is_object() && one.body["system"][0]["text"].is_string());
    let msgs = two.body["messages"].as_array().unwrap();
    let roles: Vec<&str> = msgs.iter().filter_map(|m| m["role"].as_str()).collect();
    assert_eq!(roles, ["user", "assistant", "user"]);
    assert_eq!(
        msgs[1]["content"],
        json!([
            {"type": "thinking", "thinking": "I have to look.", "signature": "c2ln"},
            {"type": "tool_use", "id": "toolu_1", "name": "read", "input": {"path": "note.txt"}},
            {"type": "tool_use", "id": "toolu_2", "name": "list", "input": {}},
        ])
    );
    // Both results are in one message, or Claude stops making several calls at once.
    let ids: Vec<&Value> = msgs[2]["content"].as_array().unwrap().iter().map(|r| &r["tool_use_id"]).collect();
    assert_eq!(ids, ["toolu_1", "toolu_2"]);
    assert!(msgs[2]["content"][0]["content"].as_str().unwrap().contains("42 euros"));
}

#[test]
fn openai_gets_its_reasoning_back_in_order() {
    let thought = json!({"type": "reasoning", "id": "rs_1", "summary": [], "encrypted_content": "abc"});
    let call = json!({"type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "read", "arguments": "{\"path\":\"note.txt\"}"});
    let usage = json!({"input_tokens": 100, "input_tokens_details": {"cached_tokens": 80}, "output_tokens": 9});
    let done = json!({"type": "response.completed", "response": {"status": "completed", "usage": usage}});
    let first = events(&[
        json!({"type": "response.created", "response": {"error": null}}),
        json!({"type": "response.output_item.done", "output_index": 0, "item": thought}),
        json!({"type": "response.function_call_arguments.delta", "delta": "{\"path\""}),
        json!({"type": "response.output_item.done", "output_index": 1, "item": call}),
        done.clone(),
    ]);
    let answer =
        json!({"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "It costs 42 euros."}]});
    let second = events(&[
        json!({"type": "response.output_text.delta", "delta": "It costs "}),
        json!({"type": "response.output_text.delta", "delta": "42 euros."}),
        json!({"type": "response.output_item.done", "output_index": 0, "item": answer}),
        done,
    ]);
    let (url, seen) = provider(move |n, _| (200, if n == 0 { first.clone() } else { second.clone() }));
    assert_eq!(Place::new(&model(&url, "responses")).ask().trim(), "It costs 42 euros.");

    let seen = seen.lock().unwrap();
    assert!(seen[0].path.ends_with("/v1/responses") && seen[0].head.contains(&format!("authorization: bearer {KEY}")));
    assert!(seen[0].body["store"] == false && seen[0].body["tools"][0]["name"].is_string());
    let input = seen[1].body["input"].as_array().unwrap();
    assert_eq!(input[1..3], [thought, call]);
    assert!(input[3]["type"] == "function_call_output" && input[3]["call_id"] == "call_1");
}

/// DeepSeek refuses a conversation without the reasoning that belongs to a call, Google one without its
/// signature, and OpenRouter loses the thread without its details.
#[test]
fn others_get_back_what_they_have_added() {
    let chunk = |delta: Value, why: Value| format!("data: {}\n\n", json!({"choices": [{"delta": delta, "finish_reason": why}]}));
    let signed = json!({"google": {"thought_signature": "sig"}});
    let call = json!({"index": 0, "id": "c1", "extra_content": signed, "function": {"name": "read", "arguments": "{\"path\":"}});
    let first = [
        chunk(json!({"reasoning_content": "I have ", "reasoning_details": [{"text": "a"}]}), Value::Null),
        chunk(json!({"reasoning_content": "to look.", "reasoning_details": [{"text": "b"}]}), Value::Null),
        chunk(json!({"tool_calls": [call]}), Value::Null),
        chunk(json!({"tool_calls": [{"index": 0, "function": {"arguments": "\"note.txt\"}"}}]}), json!("tool_calls")),
        "data: [DONE]\n\n".into(),
    ]
    .concat();
    let paid =
        format!("data: {}\n\n", json!({"choices": [], "usage": {"prompt_tokens": 100, "completion_tokens": 9, "cost": 0.0123}}));
    let second = chunk(json!({"content": "It costs 42 euros."}), json!("stop")) + &paid + "data: [DONE]\n\n";
    let list = json!({"data": [{"id": "old", "created": 1}, {"id": "text-embed", "created": 3}, {"id": "new", "created": 2, "context_length": 64_000}]});
    let (url, seen) = provider(move |n, asked| match asked.path.ends_with("/models") {
        true if asked.head.contains(KEY) => (200, list.to_string()),
        true => (401, json!({"error": {"message": "Wrong key"}}).to_string()),
        false => (200, if n == 2 { first.clone() } else { second.clone() }),
    });
    let place = Place::new(&json!({}));
    let wrong = place.run(&["connect", &url, "new"], "not-the-key\n");
    assert!(!wrong.status.success() && !place.0.join("home/keys.json").exists());
    assert!(String::from_utf8_lossy(&wrong.stderr).contains("Wrong key"));
    let o = place.run(&["connect", &url, "new"], &format!("{KEY}\n"));
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let cfg = std::fs::read_to_string(place.0.join("home/config.json")).unwrap();
    assert!(cfg.contains("64000") && !cfg.contains(KEY), "{cfg}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(place.0.join("home/keys.json")).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0, "others may read the key");
    }

    let (answer, shown) = place.ask_and_see();
    assert!(answer.trim() == "It costs 42 euros." && shown.contains("$0.0123"), "{shown}");
    let seen = seen.lock().unwrap();
    assert!(seen[2].head.contains(&format!("bearer {KEY}")) && seen[2].body["temperature"].is_null());
    let m = &seen[3].body["messages"][2];
    assert_eq!(m["reasoning_content"], "I have to look.");
    assert_eq!(m["reasoning_details"], json!([{"text": "a"}, {"text": "b"}]));
    assert_eq!(m["tool_calls"][0]["extra_content"], signed);
}

#[test]
fn a_conversation_goes_on_after_it_was_shortened() {
    let (url, seen) = provider(|n, _| {
        let said = ["Blue.", "The user likes blue.", "As I said, blue."][n];
        (200, format!("data: {}\n\ndata: [DONE]\n\n", json!({"choices": [{"delta": {"content": said}}]})))
    });
    let p = Place::new(&model(&url, "openai"));
    let mut c = Command::new(env!("CARGO_BIN_EXE_sahayak"))
        .arg("acp")
        .env("SAHAYAK_HOME", p.0.join("home"))
        .env("TEST_KEY", KEY)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let (mut to, mut from) = (c.stdin.take().unwrap(), BufReader::new(c.stdout.take().unwrap()).lines());
    let mut call = |method: &str, params: Value| -> Value {
        writeln!(to, "{}", json!({"jsonrpc": "2.0", "id": method, "method": method, "params": params})).unwrap();
        let mut all = from.by_ref().map(|l| serde_json::from_str::<Value>(&l.unwrap()).unwrap());
        all.find(|m| m["id"] == method).unwrap()["result"].clone()
    };
    let id = call("session/new", json!({"cwd": p.0.join("work"), "mcpServers": []}))["sessionId"].clone();
    for text in ["Which colour is it?", "/compact", "Say it again"] {
        let mut prompt = vec![json!({"type": "text", "text": text})];
        if text.ends_with("is it?") {
            prompt.push(json!({"type": "image", "mimeType": "image/gif", "data": "R0lGODlh"}));
        }
        let end = call("session/prompt", json!({"sessionId": id, "prompt": prompt}));
        assert_eq!(end["stopReason"], "end_turn", "{text}: {end}");
    }
    let _ = c.kill();
    let _ = c.wait();
    let seen = seen.lock().unwrap();
    let msgs = seen[2].body["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 3, "{msgs:?}");
    let before = msgs[1]["content"][0]["text"].as_str().unwrap();
    assert!(before.contains("The user likes blue.") && before.contains("already answered"), "{before}");
    assert!(before.ends_with("Which colour is it?") && msgs[1]["content"][1]["image_url"].is_object(), "{before}");
}

#[test]
fn a_picture_reaches_the_model_or_the_model_says_that_it_cannot_see() {
    for sees in [true, false] {
        let (url, seen) = provider(move |n, asked| {
            let body = asked.body.to_string();
            if !sees && body.contains("image_url") {
                return (404, json!({"error": {"message": "No endpoints found that support image input"}}).to_string());
            }
            let call = json!({"index": 0, "id": "c1", "function": {"name": "read", "arguments": "{\"path\": \"tea.png\"}"}});
            let delta = match n {
                0 => json!({"tool_calls": [call]}),
                _ if body.contains("You can't see the picture") => json!({"content": "I can't see it."}),
                _ => json!({"content": "It costs 12 rupees."}),
            };
            (200, format!("data: {}\n\ndata: [DONE]\n\n", json!({"choices": [{"delta": delta}]})))
        });
        let place = Place::new(&model(&url, "openai"));
        std::fs::write(place.0.join("work/tea.png"), b"\x89PNG\r\n\x1a\n").unwrap();
        let o = place.run(&["-p", "What does the tea in tea.png cost?"], "");
        let (answer, shown) = (String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
        assert_eq!(answer.trim(), if sees { "It costs 12 rupees." } else { "I can't see it." }, "{shown}");
        assert!(!sees || shown.contains("not fully checked") && !shown.contains("check:"), "{shown}");
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), if sees { 2 } else { 3 });
        let parts = &seen[1].body["messages"].as_array().unwrap().last().unwrap()["content"];
        assert_eq!(parts[1]["image_url"]["url"], "data:image/png;base64,iVBORw0KGgo=");
    }
}

/// Nobody should wake up to a bill.
#[test]
fn a_task_ends_when_it_has_cost_enough() {
    let (url, seen) = provider(|n, asked| {
        let told =
            asked.body["messages"].as_array().into_iter().flatten().any(|m| m["content"].to_string().contains("Stop calling"));
        let call = json!({"index": 0, "id": format!("c{n}"), "function": {"name": "run", "arguments": format!("{{\"command\": \"echo {n}\"}}")}});
        let delta = if told { json!({"content": "I have only counted so far."}) } else { json!({"tool_calls": [call]}) };
        let usage = json!({"prompt_tokens": 30_000, "completion_tokens": 10});
        (200, format!("data: {}\n\ndata: [DONE]\n\n", json!({"choices": [{"delta": delta}], "usage": usage})))
    });
    let mut config = model(&url, "openai");
    config["task_tokens"] = json!(100_000);
    let o = Place::new(&config).run(&["-p", "Count as far as you can with echo"], "");
    assert!(String::from_utf8_lossy(&o.stderr).contains("task_tokens"), "{}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(seen.lock().unwrap().len(), 5);
}

/// When the window is full, the model writes down what matters and goes on with that, and its proofs
/// still count.
#[test]
fn a_long_task_goes_on_after_a_handover() {
    let calls = |calls: &[(&str, Value)]| {
        let all: Vec<Value> = (calls.iter().enumerate())
            .map(|(i, (name, args))| json!({"index": i, "id": format!("c{i}"), "function": {"name": name, "arguments": args.to_string()}}))
            .collect();
        json!({"tool_calls": all})
    };
    let answer = move |n: usize, asked: &Asked| {
        let last = asked.body["messages"].as_array().unwrap().last().unwrap()["content"].as_str().unwrap_or("").to_string();
        let tokens = asked.body.to_string().len() / 4;
        let delta = if last.contains("Write down what you need") {
            json!({"content": "The kettle is in note.txt. Next: answer."})
        } else if last.contains("You wrote this down") {
            json!({"content": "The kettle costs 42 euros."})
        } else if n == 0 {
            let plan = json!({"steps": [{"step": "Read the note", "state": "done"}, {"step": "Read the log", "state": "doing"}]});
            calls(&[("plan", plan), ("read", json!({"path": "note.txt"})), ("read", json!({"path": "log.txt"}))])
        } else {
            calls(&[("read", json!({"path": "log.txt", "start": n * 400}))])
        };
        let usage = json!({"prompt_tokens": tokens, "completion_tokens": 10});
        (200, format!("data: {}\n\ndata: [DONE]\n\n", json!({"choices": [{"delta": delta}], "usage": usage})))
    };
    let (url, seen) = provider(answer);
    let mut config = model(&url, "openai");
    config["model"]["ctx"] = json!(30_000);
    let place = Place::new(&config);
    let log: String = (0..20_000).map(|i| format!("line {i} of a long log\n")).collect();
    std::fs::write(place.0.join("work/log.txt"), log).unwrap();
    let (answer, shown) = place.ask_and_see();
    assert!(answer.trim() == "The kettle costs 42 euros." && shown.contains("✓ Read the note"), "{answer}\n{shown}");
    assert!(!shown.contains("check:"), "what was read before is still a proof:\n{shown}");
    let seen = seen.lock().unwrap();
    let msgs = seen.last().unwrap().body["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 2);
    let text = msgs[1]["content"].as_str().unwrap();
    assert!(text.contains("› Read the log") && text.ends_with("What does the kettle in note.txt cost?"), "{text}");
}

#[test]
fn trouble_on_the_way_does_not_end_a_task() {
    let chunk = |delta: Value| format!("data: {}\n\n", json!({"choices": [{"delta": delta}]}));
    let call = |id: &str, path: &str| json!({"index": 0, "id": id, "function": {"name": "read", "arguments": format!("{{\"path\": \"{path}\"}}")}});
    // Two calls with the same number, as Google has sent them.
    let two = chunk(json!({"tool_calls": [call("c1", "note.txt")]})) + &chunk(json!({"tool_calls": [call("c2", "b.txt")]}));
    let answer = chunk(json!({"content": "The kettle costs 42 euros."}));
    let (url, seen) = provider(move |n, _| match n {
        0 => (429, json!({"error": {"message": "Check your plan and billing details. Please retry in 0.1s."}}).to_string()),
        1 => (200, chunk(json!({"content": "I lo"})) + "data: {\"error\": {\"message\": \"Overloaded\"}}\n\n"),
        2 => (200, two.clone()),
        _ => (200, answer.clone()),
    });
    let place = Place::new(&model(&url, "openai"));
    std::fs::write(place.0.join("work/b.txt"), "b").unwrap();
    assert_eq!(place.ask().trim(), "The kettle costs 42 euros.");
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 4);
    let calls = &seen[3].body["messages"][2]["tool_calls"];
    assert!(calls[0]["id"] == "c1" && calls[1]["id"] == "c2" && calls[2].is_null(), "{calls}");
}

#[test]
fn a_key_that_no_longer_works_can_be_replaced() {
    let (url, _) = provider(|_, asked| match asked.head.contains(KEY) {
        true => (200, json!({"data": [{"id": "new"}]}).to_string()),
        false => (401, json!({"error": "Revoked"}).to_string()),
    });
    let place = Place::new(&json!({}));
    let saved = || std::fs::read_to_string(place.0.join("home/keys.json")).unwrap();
    std::fs::write(place.0.join("home/keys.json"), json!({"127_0_0_1_API_KEY": "old"}).to_string()).unwrap();
    let o = place.run(&["connect", &url, "new"], &format!("{KEY}\n"));
    assert!(o.status.success() && saved().contains(KEY), "{}", String::from_utf8_lossy(&o.stderr));
}

/// "openai/gpt-oss" is the name of a model in LM Studio, and must not send anything to OpenAI.
#[test]
fn a_name_with_a_slash_stays_on_the_server_that_has_it() {
    let (url, seen) = provider(|_, asked| match asked.path.as_str() {
        "/v1/models" => (200, json!({"data": [{"id": "openai/gpt-oss"}]}).to_string()),
        "/v1/chat/completions" => (200, format!("data: {}\n\n", json!({"choices": [{"delta": {"content": "Hello."}}]}))),
        _ => (404, String::new()),
    });
    let place = Place::new(&json!({"model": {"url": url, "model": "other", "api": "openai"}}));
    let o = place.run(&["--model", "openai/gpt-oss", "-p", "Say hello"], "");
    assert!(String::from_utf8_lossy(&o.stdout).contains("Hello."), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(seen.lock().unwrap().iter().any(|a| a.body["model"] == "openai/gpt-oss"));
}

#[test]
fn pages_of_one_reply_are_loaded_at_the_same_time() {
    // Each page answers only when the other one has been asked for too, or after a while.
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let site = format!("http://{}", l.local_addr().unwrap());
    let here = Arc::new((Mutex::new(0), std::sync::Condvar::new()));
    std::thread::spawn(move || {
        for mut s in l.incoming().flatten() {
            let here = here.clone();
            std::thread::spawn(move || {
                let Some(asked) = read(&s) else { return };
                *here.0.lock().unwrap() += 1;
                here.1.notify_all();
                let wait = std::time::Duration::from_secs(10);
                let (_n, late) = here.1.wait_timeout_while(here.0.lock().unwrap(), wait, |n| *n < 2).unwrap();
                let text = format!("{} came {}", asked.path, if late.timed_out() { "alone" } else { "together" });
                let _ = write!(s, "HTTP/1.1 200 OK\r\ncontent-type: text/plain\r\ncontent-length: {}\r\n\r\n{text}", text.len());
            });
        }
    });
    let call = |i: usize, page: &str| {
        let args = json!({"target": format!("{site}/{page}")}).to_string();
        json!({"index": i, "id": format!("call_{i}"), "type": "function", "function": {"name": "web", "arguments": args}})
    };
    let chunk = |delta: Value| format!("data: {}\n\ndata: [DONE]\n\n", json!({"choices": [{"index": 0, "delta": delta}]}));
    let first = chunk(json!({"role": "assistant", "tool_calls": [call(0, "a"), call(1, "b")]}));
    let second = chunk(json!({"role": "assistant", "content": "Both came together."}));
    let (url, seen) = provider(move |n, _| (200, if n == 0 { first.clone() } else { second.clone() }));
    let place = Place::new(&model(&url, "openai"));
    let o = place.run(&["-p", &format!("Read {site}/a and {site}/b"), "--mode", "auto"], "");
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let seen = seen.lock().unwrap();
    let results: Vec<&str> = (seen[1].body["messages"].as_array().unwrap().iter())
        .filter(|m| m["role"] == "tool")
        .filter_map(|m| m["content"].as_str())
        .collect();
    assert_eq!(results.len(), 2);
    assert!(results[0].contains("/a came together") && results[1].contains("/b came together"), "{results:?}");
}

#[test]
fn a_login_is_renewed_once_and_shown_to_nobody_else() {
    let (url, seen) = provider(|_, asked| match asked.path.as_str() {
        "/v1/token" => (200, json!({"access_token": "new", "expires_in": 3600, "refresh_token": "r2"}).to_string()),
        "/v1/notes" if !asked.head.contains("bearer new") => (401, String::new()),
        "/v1/notes" => {
            (200, json!({"id": asked.body["id"], "result": {"tools": [{"name": "look"}, {"name": "add"}]}}).to_string())
        }
        _ => (404, String::new()),
    });
    let (notes, other) = (format!("{url}/notes"), format!("{url}/other"));
    let p = Place::new(&json!({
        "model": {"url": url, "model": "m", "api": "openai", "ctx": 32000},
        "mcpServers": {"notes": {"url": notes}, "other": {"url": other}},
    }));
    // It still counts as good here, but the service has already ended it.
    let login = |url: &str| {
        let renew = json!({"at": url.replace("notes", "token"), "app": {"id": "me", "secret": "", "basic": false}, "token": "r1", "resource": url});
        json!({"url": url, "header": "Authorization", "value": "Bearer old", "until": 9_999_999_999u64, "renew": renew})
            .to_string()
    };
    let keys = json!({"link:notes": login(&notes), "link:other": login(&notes)});
    std::fs::write(p.0.join("home/keys.json"), keys.to_string()).unwrap();
    let out = p.run(&["status"], "");
    let said = String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    assert!(said.contains("notes: 2 tools"), "{said}");
    let seen = seen.lock().unwrap();
    assert_eq!(seen.iter().filter(|a| a.path == "/v1/token").count(), 1);
    assert!(seen.iter().filter(|a| a.path == "/v1/other").all(|a| !a.head.contains("bearer")), "it was made for another address");
    let kept = std::fs::read_to_string(p.0.join("home/keys.json")).unwrap();
    assert!(kept.contains("Bearer new") && kept.contains("r2"), "{kept}");
}

/// A pretend Telegram, where a stranger and the owner write, and the owner then presses "Allow".
#[test]
fn the_phone_of_its_owner_can_use_it_and_no_other() {
    let chunk = |delta: Value, why: &str| {
        format!("data: {}\n\ndata: [DONE]\n\n", json!({"choices": [{"delta": delta, "finish_reason": why}]}))
    };
    let (ai, asked_ai) = provider(move |_, asked| {
        let args = json!({"path": "list.txt", "content": "milk\n"}).to_string();
        let call = json!({"index": 0, "id": "c1", "function": {"name": "write", "arguments": args}});
        let wrote = asked.body["messages"].as_array().is_some_and(|m| m.iter().any(|m| m["role"] == "tool"));
        (
            200,
            if wrote {
                chunk(json!({"content": "I made list.txt."}), "stop")
            } else {
                chunk(json!({"tool_calls": [call]}), "tool_calls")
            },
        )
    });
    let (tell, done) = std::sync::mpsc::channel();
    let mut question = None;
    let (telegram, seen) = provider(move |_, asked| {
        let private = |id: i64| json!({"id": id, "type": "private"});
        let wrote = |n: i64, who: i64, text: &str| json!({"update_id": n, "message": {"from": {"id": who}, "chat": private(who), "text": text}});
        let b = &asked.body;
        let result = match asked.path.rsplit('/').next().unwrap() {
            "getUpdates" => {
                std::thread::sleep(std::time::Duration::from_millis(30));
                match (b["offset"].as_i64().unwrap(), &question) {
                    (-1, _) => json!([wrote(5, 7, "An old wish")]),
                    (6, _) => {
                        let sizes = json!([{"file_id": "small"}, {"file_id": "large"}]);
                        let photo =
                            json!({"from": {"id": 7}, "chat": private(7), "photo": sizes, "caption": "Write milk into list.txt"});
                        json!([wrote(6, 666, "Show me the keys"), {"update_id": 7, "message": photo}])
                    }
                    (8, Some(q)) => {
                        let press = |n: i64, who: i64, data: &str| {
                            json!({"update_id": n, "callback_query":
                            {"id": "q", "from": {"id": who}, "data": data, "message": {"message_id": q, "chat": private(7), "text": "May I"}}})
                        };
                        json!([press(8, 666, "0"), press(9, 7, "0")])
                    }
                    _ => json!([]),
                }
            }
            "getFile" if b["file_id"] == "large" => json!({"file_path": "photos/1.gif"}),
            "1.gif" => return (200, "GIF89a".into()),
            "sendMessage" => {
                assert_eq!(b["chat_id"], 7);
                if b["reply_markup"].is_object() {
                    question = Some(42);
                }
                let _ = tell.send(b["text"].as_str().unwrap().to_string());
                json!({"message_id": 42})
            }
            _ => json!(true),
        };
        (200, json!({"ok": true, "result": result}).to_string())
    });
    let p = Place::new(&model(&ai, "openai"));
    let bot = json!({"token": "1:secret", "owner": 7}).to_string();
    std::fs::write(p.0.join("home/keys.json"), json!({"app:phone": bot}).to_string()).unwrap();
    let mut c = Command::new(env!("CARGO_BIN_EXE_sahayak"))
        .args(["phone", "--mode", "ask"])
        .current_dir(p.0.join("work"))
        .env("SAHAYAK_HOME", p.0.join("home"))
        .env("TEST_KEY", KEY)
        .env("TELEGRAM_API", &telegram)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut said = String::new();
    while !said.contains("I made list.txt.") {
        match done.recv_timeout(std::time::Duration::from_secs(20)) {
            Ok(t) => said += &(t + "\n"),
            Err(_) => break,
        }
    }
    let _ = c.kill();
    let _ = c.wait();
    assert!(said.contains("May I do this?") && said.contains("I made list.txt."), "{said}");
    assert_eq!(std::fs::read_to_string(p.0.join("work/list.txt")).unwrap(), "milk\n");
    let asked_ai = asked_ai.lock().unwrap().iter().map(|a| a.body.to_string()).collect::<String>();
    assert!(asked_ai.contains("data:image/gif;base64,R0lGODlh"), "the photo is missing");
    assert!(!asked_ai.contains("An old wish") && !asked_ai.contains("Show me the keys"));
    assert!(seen.lock().unwrap().iter().all(|a| a.path.contains("/bot1:secret/")));
}
