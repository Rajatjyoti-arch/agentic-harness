"""Lets a harness that only speaks Google's Gemini API use any OpenAI-style model server.

gemini.py COMMAND... starts a translator for the server at $URL and runs the command with $URL
pointing to the translator. It needs about 20 MB, which count as RAM of the harness.
"""

import concurrent.futures
import http.server
import json
import os
import subprocess
import sys
import threading
import urllib.error
import urllib.request

URL, MODEL = os.environ["URL"], os.environ["MODEL"]


def lower_types(v):
    """Google writes "STRING" where a JSON schema says "string"."""
    if isinstance(v, dict):
        return {k: x.lower() if k == "type" and isinstance(x, str) else lower_types(x) for k, x in v.items()}
    return [lower_types(x) for x in v] if isinstance(v, list) else v


def text_of(content):
    return "\n".join(p["text"] for p in content.get("parts", []) if p.get("text") and not p.get("thought"))


def result_of(response):
    for key in ("output", "result", "content"):
        if len(response) == 1 and isinstance(response.get(key), str):
            return response[key]
    return json.dumps(response, ensure_ascii=False)


def to_openai(g):
    msgs, open_ids = [], {}
    system = g.get("systemInstruction") or g.get("system_instruction")
    if system:
        msgs.append({"role": "system", "content": text_of(system)})
    for c in g.get("contents", []):
        calls = []
        for p in c.get("parts", []):
            if r := p.get("functionResponse"):
                waiting = open_ids.get(r["name"], [])
                call_id = r.get("id") or (waiting.pop(0) if waiting else "call_0")
                msgs.append({"role": "tool", "tool_call_id": call_id, "content": result_of(r.get("response", {}))})
            if f := p.get("functionCall"):
                call_id = f.get("id") or f"call_{len(msgs)}_{len(calls)}"
                open_ids.setdefault(f["name"], []).append(call_id)
                args = json.dumps(f.get("args") or {}, ensure_ascii=False)
                calls.append({"id": call_id, "type": "function", "function": {"name": f["name"], "arguments": args}})
        if calls:
            msgs.append({"role": "assistant", "content": text_of(c), "tool_calls": calls})
        elif text_of(c):
            msgs.append({"role": "assistant" if c.get("role") == "model" else "user", "content": text_of(c)})
    body = {"model": MODEL, "messages": msgs, "stream": True, "stream_options": {"include_usage": True}}
    tools = []
    for t in g.get("tools") or []:
        for f in t.get("functionDeclarations") or t.get("function_declarations") or []:
            params = f.get("parameters") or f.get("parametersJsonSchema") or {"type": "object", "properties": {}}
            about = {"name": f["name"], "description": f.get("description", ""), "parameters": lower_types(params)}
            tools.append({"type": "function", "function": about})
    if tools:
        body["tools"] = tools
    settings = g.get("generationConfig") or {}
    body |= {new: settings[old] for old, new in (("temperature", "temperature"), ("topP", "top_p")) if old in settings}
    return body


class Translator(http.server.BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def reply(self, status, value):
        self.start(status, "application/json")
        self.wfile.write(json.dumps(value).encode())

    def start(self, status, kind):
        self.send_response(status)
        self.send_header("content-type", kind)
        self.end_headers()

    def body(self):
        if self.headers.get("transfer-encoding") != "chunked":
            return self.rfile.read(int(self.headers.get("content-length") or 0))
        data = b""
        while size := int(self.rfile.readline(), 16):
            data += self.rfile.read(size)
            self.rfile.readline()
        self.rfile.readline()
        return data

    def do_GET(self):
        self.reply(200, {"models": []})

    def do_POST(self):
        raw = self.body()
        if "enerateContent" not in self.path:
            return self.reply(200, {"totalTokens": len(raw) // 4})
        ask = json.dumps(to_openai(json.loads(raw or b"{}"))).encode()
        request = urllib.request.Request(URL + "/v1/chat/completions", ask, {"content-type": "application/json"})
        with concurrent.futures.ThreadPoolExecutor(1) as other:
            coming = other.submit(urllib.request.build_opener(urllib.request.ProxyHandler({})).open, request, timeout=7200)
            stream, started = "stream" in self.path, False
            while concurrent.futures.wait([coming], timeout=30).not_done:
                # A model that is still reading. Google's servers never take that long to begin, so
                # the harness would give up without a sign of life.
                if stream and not started:
                    self.start(200, "text/event-stream")
                    started = True
                if stream:
                    empty = {"candidates": [{"index": 0, "content": {"role": "model", "parts": [{"text": ""}]}}]}
                    self.wfile.write(b"data: " + json.dumps(empty).encode() + b"\r\n\r\n")
                    self.wfile.flush()
            try:
                up = coming.result()
            except urllib.error.HTTPError as e:
                why = e.read().decode("utf-8", "replace")[:800]
                return self.reply(e.code, {"error": {"code": e.code, "message": why, "status": "INVALID_ARGUMENT"}})
        if not started:
            self.start(200, "text/event-stream" if stream else "application/json")
        self.answer(up, stream)

    def answer(self, up, stream):
        said, calls, use, why = [], {}, {}, "STOP"

        def send(parts, last=False):
            candidate = {"index": 0, "content": {"role": "model", "parts": parts}}
            value = {"candidates": [candidate], "modelVersion": MODEL}
            if last:
                candidate["finishReason"] = why
                value["usageMetadata"] = {
                    "promptTokenCount": use.get("prompt_tokens", 0),
                    "candidatesTokenCount": use.get("completion_tokens", 0),
                    "totalTokenCount": use.get("total_tokens", 0),
                    "cachedContentTokenCount": (use.get("prompt_tokens_details") or {}).get("cached_tokens", 0),
                }
            data = json.dumps(value, ensure_ascii=False).encode()
            self.wfile.write(b"data: " + data + b"\r\n\r\n" if stream else data)
            self.wfile.flush()

        for line in up:
            if not line.startswith(b"data:") or b"[DONE]" in line:
                continue
            event = json.loads(line[5:])
            use = event.get("usage") or use
            for choice in event.get("choices") or []:
                delta = choice.get("delta") or {}
                if choice.get("finish_reason") == "length":
                    why = "MAX_TOKENS"
                for t in delta.get("tool_calls") or []:
                    call = calls.setdefault(t.get("index", 0), {"id": t.get("id"), "name": "", "args": ""})
                    call["name"] += (t.get("function") or {}).get("name") or ""
                    call["args"] += (t.get("function") or {}).get("arguments") or ""
                if delta.get("content"):
                    said.append(delta["content"])
                    if stream:
                        send([{"text": delta["content"]}])
        end = [{"text": "".join(said)}] if said and not stream else []
        for call in calls.values():
            try:
                args = json.loads(call["args"] or "{}")
            except ValueError:
                args = {}
            # Newer versions refuse a call without a signature.
            end.append({"functionCall": {"id": call["id"], "name": call["name"], "args": args}, "thoughtSignature": "c2tpcA=="})
        send(end or [{"text": ""}], last=True)


server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Translator)
threading.Thread(target=server.serve_forever, daemon=True).start()
env = dict(os.environ, URL=f"http://127.0.0.1:{server.server_port}")
sys.exit(subprocess.run(sys.argv[1:], env=env).returncode)
