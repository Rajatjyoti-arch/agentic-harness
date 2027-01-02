#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.11"
# dependencies = ["huggingface-hub>=1", "pyarrow", "numpy"]
# ///
"""The GAIA benchmark with one local model in three harnesses: Sahayak, OpenClaw and Odysseus.

  gaia.py setup          fetch the other two and the model
  gaia.py try            three easy questions of our own, to see that everything works. They don't count.
  gaia.py run            10 questions of GAIA (--first 165 for all). Goes on where it stopped.
  gaia.py table          the results so far
  gaia.py stop           stop what setup started

GAIA (https://huggingface.co/datasets/gaia-benchmark/GAIA) has 165 questions with public answers. Most
need research on the web, some come with a file. Its authors check answers with a program of theirs,
and so does this. They ask not to publish questions or answers, so the results only have the ids.

Everybody gets the same: the model, its window, the words of the request, the search server, a browser,
the time, and a new home for every question. The order of the questions comes from a checksum,
so nobody picks them, and the harnesses take turns in going first. The other two may do everything
without asking, so they run in containers. Sahayak runs as usual, in `auto` mode with its sandbox.
"""

import argparse
import contextlib
import hashlib
import http.client
import json
import os
import re
import secrets
import shutil
import subprocess
import sys
import time
import urllib.parse
import urllib.request
from pathlib import Path

HERE = Path(__file__).resolve().parent / ".rivals/gaia"
MODEL_PORT = 11500
MODEL_URL = f"http://127.0.0.1:{MODEL_PORT}"
SEARCH = "http://127.0.0.1:8080"
ODYSSEUS = "http://127.0.0.1:7011"
ODYSSEUS_CODE = "9077165da2f26c284d53bc51f5b1143ee913689e"
ODYSSEUS_IMAGE = "ghcr.io/odysseus-dev/odysseus:1.0.9-dev.f861093"
OPENCLAW_IMAGE = "ghcr.io/openclaw/openclaw:2026.12.22-browser"
NAMES = ["sahayak", "openclaw", "odysseus"]
WINDOW = 32768  # what fits on a card with 8 GB next to a model with 9 billion parameters
SCORER = "https://huggingface.co/spaces/gaia-benchmark/leaderboard/raw/main/scorer.py"
SCORER_SUM = "0d44c07f3046eec521697c22e3eaca8719cc81e422a8eaf32695c5f22bdac6e2"

# The words that GAIA's authors ask for, see https://huggingface.co/spaces/gaia-benchmark/leaderboard
REQUEST = """You are a general AI assistant. I will ask you a question. Report your thoughts, and finish your answer \
with the following template: FINAL ANSWER: [YOUR FINAL ANSWER]. YOUR FINAL ANSWER should be a number OR as few words \
as possible OR a comma separated list of numbers and/or strings. If you are asked for a number, don't use comma to \
write your number neither use units such as $ or percent sign unless specified otherwise. If you are asked for a \
string, don't use articles, neither abbreviations (e.g. for cities), and write the digits in plain text unless \
specified otherwise. If you are asked for a comma separated list, apply the above rules depending of whether the \
element to be put in the list is a number or a string.

"""

TRY = [
    {"id": "try-sum", "level": 0, "question": "How much is 17 times 23?", "answer": "391"},
    {"id": "try-file", "level": 0, "question": "Which fruit in the file costs the most?", "answer": "mango",
     "name": "prices.csv", "data": b"fruit,price\napple,3\nmango,9\npear,4\n"},
    {"id": "try-web", "level": 0, "answer": "2015",
     "question": "Search the web: in which year was version 1.0 of the programming language Rust released?"},
]


def run(*cmd, **more):
    return subprocess.run([str(c) for c in cmd], check=True, **more)


def call(url, data=None, timeout=60, method=None):
    """A request to one of our own servers. No proxy, whatever the settings of this computer say."""
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    kind = {"Content-Type": "application/json"} if (data or b"").startswith(b"{") else {}
    return opener.open(urllib.request.Request(url, data, kind, method=method), timeout=timeout)


def wait_for(url, seconds, what):
    end = time.time() + seconds
    while True:
        try:
            return call(url, timeout=5).read()
        except OSError as e:
            if time.time() > end:
                sys.exit(f"{what} doesn't answer at {url}: {e}")
            time.sleep(1)


# ---- the model

def start_model(model):
    """An Ollama of our own, so that the settings are the same for all and yours stay as they are."""
    with contextlib.suppress(OSError):
        call(f"{MODEL_URL}/api/version", timeout=3)
        return
    env = os.environ | {
        "OLLAMA_HOST": f"127.0.0.1:{MODEL_PORT}", "OLLAMA_CONTEXT_LENGTH": str(WINDOW), "OLLAMA_NUM_PARALLEL": "1",
        "OLLAMA_FLASH_ATTENTION": "1", "OLLAMA_KV_CACHE_TYPE": "q8_0", "OLLAMA_KEEP_ALIVE": "1h"}
    with open(HERE / "ollama.log", "w") as log:
        p = subprocess.Popen(["ollama", "serve"], env=env, stdout=log, stderr=log, start_new_session=True)
    (HERE / "ollama.pid").write_text(str(p.pid))
    wait_for(f"{MODEL_URL}/api/version", 30, "Ollama")


def check_model(model):
    """Loads the model and says whether the card holds all of it."""
    ask = {"model": model, "prompt": "Hello", "stream": False, "options": {"num_predict": 1}}
    call(f"{MODEL_URL}/api/generate", json.dumps(ask).encode(), timeout=900).read()
    m = next(m for m in json.load(call(f"{MODEL_URL}/api/ps"))["models"] if model in (m["name"], m["name"].split(":")[0]))
    # Its own count of what is on the card is wrong on computers without one.
    layers = re.findall(r"offloaded (\d+)/(\d+) layers", (HERE / "ollama.log").read_text(errors="replace"))
    on, of = layers[-1] if layers else ("none", "the")
    print(f"{model}: {m['size'] / 1e9:.1f} GB with a window of {m.get('context_length')}, {on} of {of} layers on the graphics card")
    if on != of:
        print("  The rest is on the processor, which is much slower. Close what else uses the card, or look at ollama.log.")


# ---- the harnesses: each takes a folder and a request and returns its answer

def sahayak(job, request, model, seconds, log):
    home = new(job.parent / "home")
    (home / "config.json").write_text(json.dumps({"search_url": f"{SEARCH}/search?q="}))
    cmd = ["sahayak", "-p", "--mode", "auto", "--url", MODEL_URL, "--model", model, "--ctx", WINDOW, "--", request]
    return program(cmd, seconds, log, cwd=job, env=os.environ | {"SAHAYAK_HOME": str(home)})


def openclaw(job, request, model, seconds, log):
    home = new(job.parent / "home")
    shutil.copytree(HERE / "openclaw", home, dirs_exist_ok=True, symlinks=True)
    settings = json.loads((home / "openclaw.json").read_text())
    can = json.load(call(f"{MODEL_URL}/api/show", json.dumps({"model": model}).encode())).get("capabilities", [])
    sees = ["text", "image"] if "vision" in can else ["text"]
    about = {"id": model, "name": model, "input": sees, "contextTokens": WINDOW, "params": {"num_ctx": WINDOW}}
    settings["agents"] = {"defaults": {"model": {"primary": f"ollama/{model}"}}}
    settings["models"] = {"providers": {"ollama": {
        "baseUrl": MODEL_URL, "apiKey": "ollama-local", "api": "ollama", "timeoutSeconds": 1800, "models": [about]}}}
    (home / "openclaw.json").write_text(json.dumps(settings))
    name = f"gaia-openclaw-{secrets.token_hex(4)}"
    cmd = [*container(name, home), "-v", f"{job}:/job", "-w", "/job", OPENCLAW_IMAGE, "openclaw", "agent", "exec",
           "--config", "/home/node/.openclaw/openclaw.json", "--cwd", "/job", request]
    try:
        return program(cmd, seconds, log)
    finally:
        subprocess.run(["docker", "rm", "-f", name], capture_output=True)


def container(name, home):
    # On the network of this computer, because that is where the model and the search server are.
    # shortcut: it could reach other things in your network too. A network of its own once that matters.
    return ["docker", "run", "--rm", "--name", name, "--network", "host", "--user", f"{os.getuid()}:{os.getgid()}",
            "-e", "HOME=/home/node", "-e", f"SEARXNG_BASE_URL={SEARCH}", *os.environ.get("GAIA_DOCKER", "").split(),
            "-v", f"{home}:/home/node/.openclaw"]


def odysseus(job, request, model, seconds, log):
    end = time.time() + seconds
    servers = f"{ODYSSEUS}/api/model-endpoints"
    if not (known := json.load(call(servers))):
        call(servers, form({"name": "gaia", "base_url": f"{MODEL_URL}/v1"})).read()
        known = json.load(call(servers))
    # It believes that the window is as large as the model allows, unless it is told.
    window = {"endpoint_id": known[0]["id"], "model": model, "settings": {"num_ctx": WINDOW}}
    call(f"{ODYSSEUS}/api/model-customizations", json.dumps(window).encode(), method="PUT").read()
    chat = {"name": "gaia", "endpoint_id": known[0]["id"], "model": model, "skip_validation": "true", "rag": "false"}
    session = json.load(call(f"{ODYSSEUS}/api/session", form(chat)))["id"]
    # Its containers see the folder under another name.
    place = f"/host/workspace/{job.relative_to(HERE / 'work')}"
    turn = {"message": request, "session": session, "mode": "agent", "cwd": place, "workspace": place,
            "allow_bash": "true", "allow_web_search": "true"}
    try:
        return talk(turn, end, log)
    finally:  # or it would go on with the model while the next harness has its turn
        with contextlib.suppress(OSError):
            call(f"{ODYSSEUS}/api/chat/stop/{session}", b"").read()


def talk(turn, end, log):
    """Sends a request to Odysseus, says yes to whatever it asks, and returns its last answer."""
    answer, more = "", {}
    with open(log, "w") as out:
        while True:
            wanted, text = None, ""
            with call(f"{ODYSSEUS}/api/chat_stream", form(turn | more), timeout=max(1, end - time.time())) as r:
                for line in r:
                    if time.time() > end:
                        raise TimeoutError
                    line = line.decode(errors="replace")
                    out.write(line)
                    if not line.startswith("data:") or line[5:].strip() == "[DONE]":
                        continue
                    with contextlib.suppress(ValueError):
                        e = json.loads(line[5:])
                        if not isinstance(e, dict):
                            continue
                        if e.get("type") == "final_response":
                            text = e.get("content") or text
                        elif isinstance(e.get("delta"), str) and not e.get("thinking"):
                            text += e["delta"]
                        wanted = find(e, "approval_id") or wanted
            answer = text or answer
            if not wanted:
                return answer
            more = {"tool_approval_id": wanted, "tool_approval_decision": "approve"}


def find(event, key):
    for v in [event, *event.values()]:
        if isinstance(v, dict) and v.get(key):
            return v[key]


def form(fields):
    return urllib.parse.urlencode(fields).encode()


def program(cmd, seconds, log, **more):
    with open(log, "w") as err:
        p = subprocess.Popen([str(c) for c in cmd], stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=err,
                             text=True, errors="replace", start_new_session=True, **more)
        try:
            out = p.communicate(timeout=seconds)[0]
        except subprocess.TimeoutExpired:
            os.killpg(p.pid, 15)
            with contextlib.suppress(subprocess.TimeoutExpired):
                p.communicate(timeout=20)
            with contextlib.suppress(ProcessLookupError):
                os.killpg(p.pid, 9)
            raise TimeoutError from None
        err.write(f"\n---- answer, exit {p.returncode}\n{out}")
    return out


def new(folder):
    shutil.rmtree(folder, ignore_errors=True)
    folder.mkdir(parents=True)
    return folder


# ---- the questions

def gaia():
    import pyarrow.parquet
    from huggingface_hub import snapshot_download
    from huggingface_hub.errors import HfHubHTTPError, LocalTokenNotFoundError

    try:
        d = snapshot_download("gaia-benchmark/GAIA", repo_type="dataset", allow_patterns="2023/validation/*", token=True,
                              local_dir=HERE / "questions")
    except (HfHubHTTPError, LocalTokenNotFoundError) as e:
        sys.exit(f"Can't get the questions. Accept the terms on https://huggingface.co/datasets/gaia-benchmark/GAIA "
                 f"and sign in with `uvx hf auth login`.\n{e}")
    rows = pyarrow.parquet.read_table(f"{d}/2023/validation/metadata.parquet").to_pylist()
    out = []
    for r in rows:
        q = {"id": r["task_id"], "level": int(r["Level"]), "question": r["Question"], "answer": r["Final answer"]}
        if r["file_name"]:
            q |= {"name": r["file_name"], "data": Path(d, "2023/validation", r["file_name"]).read_bytes()}
        out.append(q)
    return sorted(out, key=lambda q: hashlib.sha256(q["id"].encode()).digest())


def scorer():
    place = HERE / "scorer.py"
    if not place.exists():
        place.write_bytes(urllib.request.urlopen(SCORER, timeout=60).read())
    code = place.read_bytes()
    if hashlib.sha256(code).hexdigest() != SCORER_SUM:
        sys.exit(f"GAIA's program that checks answers isn't the one we know: look at {place}, then change SCORER_SUM.")
    names = {}
    exec(compile(code, str(place), "exec"), names)
    return names["question_scorer"]


def final(answer):
    """What comes after the last FINAL ANSWER, without the marks that some models put around it."""
    found = re.findall(r"FINAL ANSWER\**\s*:?\**\s*(.*)", answer or "", re.I)
    return found[-1].strip().strip("*`[]").strip() if found else None


@contextlib.contextmanager
def hidden():
    """Locks away the right answers and those of the others, so that no harness comes across them."""
    places = [p for p in (HERE / "questions", HERE / "done") if p.exists()]
    for p in places:
        p.chmod(0)
    try:
        yield
    finally:
        for p in places:
            p.chmod(0o700)


# ---- the commands

def setup(a):
    for need in ["ollama", "docker", "git", "sahayak"]:
        if not shutil.which(need):
            sys.exit(f"{need} isn't installed.")
    start_model(a.model)
    run("ollama", "pull", a.model, env=os.environ | {"OLLAMA_HOST": f"127.0.0.1:{MODEL_PORT}"})
    check_model(a.model)
    run("docker", "pull", "-q", OPENCLAW_IMAGE)
    home = new(HERE / "openclaw")
    plugin = f"@openclaw/searxng-plugin@{OPENCLAW_IMAGE.split(':')[1].split('-')[0]}"
    run(*container("gaia-openclaw-setup", home), OPENCLAW_IMAGE, "openclaw", "plugins", "install", plugin)
    settings = json.loads((home / "openclaw.json").read_text())
    settings["tools"] = {"web": {"search": {"provider": "searxng"}}}
    (home / "openclaw.json").write_text(json.dumps(settings))
    code = HERE / "odysseus"
    if not (code / "app.py").exists():
        new(code)
        run("git", "init", "-q", code)
        run("git", "-C", code, "fetch", "-q", "--depth", "1", "https://github.com/odysseus-dev/odysseus", ODYSSEUS_CODE)
        run("git", "-C", code, "checkout", "-q", "FETCH_HEAD")
    (HERE / "work").mkdir(exist_ok=True)
    files = ["docker-compose.yml", "docker/host-workspace.yml", "docker/host-network.yml", *a.compose]
    (code / ".env").write_text("\n".join([
        f"COMPOSE_FILE={':'.join(files)}", "COMPOSE_PROJECT_NAME=gaia", f"ODYSSEUS_IMAGE={ODYSSEUS_IMAGE}",
        f"ODYSSEUS_HOST_WORKSPACE_DIR={HERE / 'work'}", f"PUID={os.getuid() or 1000}", f"PGID={os.getgid() or 1000}",
        "AUTH_ENABLED=false", "ODYSSEUS_FIRST_TOKEN_TIMEOUT=0", "APP_BIND=127.0.0.1", "APP_PORT=7011", f"OLLAMA_BASE_URL={MODEL_URL}/v1", ""]))
    run("docker", "compose", "up", "-d", "odysseus", cwd=code)
    wait_for(f"{ODYSSEUS}/api/health", 180, "Odysseus")
    wait_for(f"{SEARCH}/healthz", 60, "The search server")
    print("Ready. Next: gaia.py try")


def stop(_):
    if (HERE / "odysseus/.env").exists():
        run("docker", "compose", "down", cwd=HERE / "odysseus")
    pid = HERE / "ollama.pid"
    if pid.exists():
        with contextlib.suppress(OSError):
            if b"ollama" in Path(f"/proc/{pid.read_text()}/cmdline").read_bytes():
                os.kill(int(pid.read_text()), 15)
        pid.unlink()


def work(a, questions, results):
    right = scorer()
    start_model(a.model)
    check_model(a.model)
    wait_for(f"{ODYSSEUS}/api/health", 5, "Odysseus (run setup first)")
    wait_for(f"{SEARCH}/healthz", 5, "The search server (run setup first)")
    for left in (HERE / "work").iterdir():  # from a run that was stopped
        shutil.rmtree(left, ignore_errors=True)
    done = {(r["model"], r["id"], r["harness"]) for r in read(results)}
    for n, q in enumerate(questions):
        for name in NAMES[n % 3:] + NAMES[:n % 3]:
            if name not in a.only or (a.model, q["id"], name) in done:
                continue
            place = new(HERE / "work" / q["id"] / name)
            job = new(place / "job")
            request = REQUEST + q["question"]
            if "name" in q:
                request += f"\n\nThe file for this question is in the current folder: {q['name']}"
                (job / q["name"]).write_bytes(q["data"])
            job.chmod(0o777)  # Odysseus may have another user in its container
            log, answer, note = place / "log.txt", None, ""
            begin = time.time()
            try:
                with hidden():
                    answer = globals()[name](job, request, a.model, a.minutes * 60, log)
            except TimeoutError:
                note = "out of time"
            except (OSError, http.client.HTTPException, ValueError, KeyError) as e:  # one failure isn't the end of all
                note = f"{type(e).__name__}: {e}"
            said = final(answer)
            (place / "answer.txt").write_text(answer or "")
            ok = said is not None and check(right, said, q["answer"])
            note = note or ("" if said is not None else "no final answer")
            r = {"model": a.model, "id": q["id"], "level": q["level"], "harness": name, "right": ok,
                 "seconds": round(time.time() - begin), "note": note}
            with open(results, "a") as f:
                f.write(json.dumps(r) + "\n")
            place.rename(new(HERE / "done" / a.model.replace("/", "_") / q["id"] / name))
            print(f"{n + 1}/{len(questions)} {name:9} {'right' if ok else 'wrong'} {r['seconds']:5} s  {note}", flush=True)
    table(a, results)


def check(right, said, answer):
    with open(os.devnull, "w") as null, contextlib.redirect_stdout(null):
        return bool(right(said, answer))


def read(results):
    return [json.loads(line) for line in results.read_text().splitlines()] if results.exists() else []


def table(a, results=None):
    rows = [r for r in read(results or HERE / "results.jsonl") if r["model"] == a.model]
    sets = {n: {r["id"]: r for r in rows if r["harness"] == n} for n in NAMES}
    # Only what all of them have done, or the one that is behind had other questions.
    both = set.intersection(*(set(s) for n, s in sets.items() if s)) if rows else set()
    print(f"\n{a.model}, {len(both)} questions\n\n| harness | right | level 1 | level 2 | level 3 | out of time | minutes per question |")
    print("|---|---|---|---|---|---|---|")
    for n, s in sets.items():
        mine = [s[i] for i in both if i in s]
        if mine:
            part = [f"{sum(r['right'] for r in mine if r['level'] == x)}/{sum(r['level'] == x for r in mine)}" for x in (1, 2, 3)]
            good, late = sum(r["right"] for r in mine), sum(r["note"] == "out of time" for r in mine)
            minutes = sum(r["seconds"] for r in mine) / 60 / len(mine)
            print(f"| {n} | {good} ({100 * good / len(mine):.0f}%) | {' | '.join(part)} | {late} | {minutes:.1f} |")
    if 0 < len(both) < 100:
        print("\nToo few questions to say who is better: this only shows that it works and how long it takes.")


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("what", choices=["setup", "try", "run", "table", "stop"])
    p.add_argument("--first", type=int, default=10, help="how many questions, 165 at most")
    p.add_argument("--only", type=lambda s: s.split(","), default=NAMES, help="some of: " + ",".join(NAMES))
    p.add_argument("--model", default="qwen3.5:9b")
    p.add_argument("--minutes", type=float, default=20, help="the time for one question")
    p.add_argument("--compose", action="append", default=[], help="another Docker Compose file for Odysseus")
    a = p.parse_args()
    HERE.mkdir(parents=True, exist_ok=True)
    for p in (HERE / "questions", HERE / "done"):
        if p.exists():  # still locked if the computer went off during a question
            p.chmod(0o700)
    if a.what == "try":
        (HERE / "try.jsonl").unlink(missing_ok=True)
        work(a, TRY, HERE / "try.jsonl")
    elif a.what == "run":
        work(a, gaia()[:a.first], HERE / "results.jsonl")
    else:
        {"setup": setup, "table": table, "stop": stop}[a.what](a)


if __name__ == "__main__":
    main()
