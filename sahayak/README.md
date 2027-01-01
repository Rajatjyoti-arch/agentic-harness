# Sahayak

An AI agent for your own computer that works with small local models. It runs commands, edits
files, reads the web, drives a browser, talks to MCP servers, and splits big jobs between several
agents. It is one 5 MB program that needs about 8 MB of RAM, so your memory goes to the model.

Every answer is checked against what really ran. If the model claims something that no tool showed,
Sahayak tells you.

![Sahayak fixes a failing test and adds up a column of a CSV file](docs/demo.gif)

That is a real session with `qwen3:4b-instruct` on a processor without a graphics card. Waiting is played
twelve times faster; the times under the answers are the real ones.

## Install on Arch Linux

```bash
sudo pacman -S --needed base-devel git rust bubblewrap chromium
git clone https://github.com/Rajatjyoti-arch/agentic-harness.git
cd agentic-harness/sahayak/packaging
makepkg -si
```

`bubblewrap` is the sandbox and `chromium` is for the browser. Both are optional. On other Linux
systems: `cargo install --path sahayak`.

You also need a model server. With [Ollama](https://ollama.com):

```bash
ollama pull qwen3:4b-instruct
sahayak
```

Take the `-instruct` version. Ollama's plain `qwen3:4b` always reasons at length before it answers,
which on a laptop means minutes of waiting. llama.cpp, LM Studio and any other server with an
OpenAI-style API work too: `sahayak --url http://127.0.0.1:8080 --model NAME`.

## What is different

**It starts quickly.** The fixed instructions are about 700 tokens and never change, so the model
server reads them once and then reuses them. While you type your first question they are already
being read. Extra tools (browser, swarm, MCP tools, skills) are described only when they fit what
you asked.

**It can't quietly make things up.** Each action gets a receipt (`r1`, `r2`, …) that the model can't
write to. Plain code, not another model, then checks the answer: was anything run at all? On the
machine you named? Did a tool fail and the answer hide it? Do the numbers, names and paths appear in
a result? The model gets a chance to correct itself. After that you see the answer with a warning.

**It asks instead of guessing a target.** Small models fill in an address like `192.168.1.100` when
you name none. Sahayak doesn't run that. The model has to ask you.

**It gets better at what you repeat.** When a request worked, the steps are kept. The next request
of the same kind ("scan open ports on …") runs them straight away, with fresh results, and the model
only writes the answer. When a command failed and another way worked, it sees that the next time the
same error comes up. Neither costs model time. `sahayak learned` shows what it knows.

**Looking is safe.** Commands that only look run at once, and Linux itself stops them from changing
anything. Commands that change files run in a sandbox that covers only the folder you are in.

**Nothing found is not the end.** "No open ports" is what a small model says when its command was wrong.
Sahayak looks which part of a command let nothing through and shows the model what was there. It has
a port scanner of its own, and an answer that leaves out that a computer didn't respond is sent back.

**What it deletes comes back.** Small models get a pattern wrong now and then, and `rm` says nothing.
So Sahayak keeps whatever a command deletes or replaces in the folder, tells the model what really
changed ("removed 3: a.txt, b.txt, c.log"), and `/undo` brings it back.

**What you want left alone stays.** "Delete everything except the .txt files", "don't touch config.ini",
"but not in subfolders": small models overlook such words. Sahayak reads them itself, for the whole
conversation. If a command goes against them, those files are back at once, and the rest stays done.

**It tests what it writes.** Name the command for your tests, and in `auto` it runs by itself after every
change: "finish bob.py so that the tests pass, they run with `python3 -m unittest bob_test`". The model sees
what the failing test does and what went wrong, and it isn't finished while tests fail. After three failures it
throws its changes away and starts over with what it has learned. A command that you say is broken ("`python3
sum.py a.txt` gives an error, fix it") is tried first, and again after each change. Python, JSON, shell and
JavaScript files are checked for syntax errors as soon as they are written.

**It gives a small model a head start.** Ask about a folder, and what is in it comes with your question. Ask for
the largest files, duplicates or what is older than a week, and the model gets the command that does it.

**It can measure itself against others.** See [Compare harnesses](#compare-harnesses).

## Use it

```bash
sahayak                          # talk to it in this folder
sahayak -c                       # go on with the last conversation here
sahayak -p "how big is this folder?"          # one answer, for scripts and cron
sahayak -p "fix the failing test" --mode auto --json
sahayak swarm "summarise {} in one sentence" notes/*.md
sahayak undo                     # take back the last change to files, also after -p
sahayak receipts                 # what the last conversation ran
sahayak status                   # model, speed, memory, sandbox, browser, MCP servers
```

While talking: `/undo` takes back the last change to files, `/mode auto` changes how much it may do,
`/new` starts over, Ctrl-C stops a task. Start a message with "remember" to have something noted for
all later conversations. A file `AGENTS.md` in a folder is read when you start there.

### How much it may do

| mode | only looks | changes something | deletes folders, throws away work | `sudo`, services, other programs |
|---|---|---|---|---|
| `read` | runs | refused | refused | refused |
| `ask` (normal) | runs | asks | asks | asks |
| `auto` | runs | runs in the sandbox | runs in the sandbox if it can be undone, or else asks | asks |
| `full` | runs | runs without sandbox | the same as in `auto` | asks |

It can be undone in folders with up to 20,000 files, and for the last ten conversations. Three things
can't: what a program wrote into a big file that the command doesn't name, what a program does later in
the background, and big files that are deleted on another disk, such as a USB stick. So deleting those
needs a yes.

Folders with keys, browser profiles and mail are never read without a yes, in any mode. With `-p`
nobody can be asked, so what needs a yes is left out, and the exit code is 4. Exit code 3 means that
the answer could not be confirmed.

### In T3 Code and other programs

If you want a window, or to use it from your phone, [T3 Code](https://github.com/pingdotgg/t3code) can
run Sahayak: Settings → Providers → Add provider → Set up manually → Run a local command. The command is
`sahayak`, and its only argument is `acp`. Zed, JetBrains and others speak the same
[Agent Client Protocol](https://agentclientprotocol.com) and take the same command, but only T3 Code and
the protocol's own library have been tried so far.

There is one thing to know. T3 Code starts with "Full access", and then it says yes for you whenever
Sahayak asks. Choose "Supervised" to be asked yourself. T3 Code's own instructions for the model are left
out, because they would fill a quarter of a small model's window. So its plan mode has no effect; use the
mode "Look only" for that.

### MCP servers

Paste the usual block into `~/.sahayak/config.json`:

```json
{
  "mcpServers": {
    "kali": { "command": "python3", "args": ["/opt/kali-mcp/server.py"] },
    "home": { "url": "http://nas.local:8000/mcp", "headers": { "Authorization": "Bearer ${NAS_KEY}" } }
  },
  "allow": ["mcp:kali"]
}
```

A new server is started once to list its tools, and from then on only when one of them is needed.
`sahayak status` lists them again. `"allow"` is for servers that you trust to run without asking.

### Other settings

All of these are optional and go into the same file.

| setting | meaning |
|---|---|
| `"mode": "auto"` | the mode to start in |
| `"model": {"url": "http://127.0.0.1:11434", "model": "qwen3:4b-instruct", "api": "ollama", "ctx": 8192}` | which model. Without it, Sahayak looks for a local server and picks one that fits your RAM |
| `"workers": [ … ]` | more model servers, in the same form. A swarm uses them all at once. `"key_env": "NAME"` names the variable that holds a key |
| `"think": true` | let the model reason before each step |
| `"browser": {"show": true}` | show the browser window |
| `"search_url": "http://nas.local/search?q="` | your own search page |
| `"offline": true` | the same as `--offline`: no web, no browser, and no network for commands. The model server and your MCP servers are still used |
| `"command_minutes": 15`, `"max_steps": 25` | limits |

Skills in the usual `SKILL.md` layout are found in `.agents/skills`, `.claude/skills` and
`~/.sahayak/skills`.

## On a small laptop

- 8 GB RAM: a 4B model with the normal window of 8,192 tokens. 16 GB: the same, or an 8B model if
  you can wait.
- Ollama keeps old conversations in memory, up to 8 GB of them. `sahayak status` tells you when that
  happens. To limit it, run `sudo systemctl edit ollama`, add these lines and restart it:

  ```ini
  [Service]
  Environment=LLAMA_ARG_CACHE_RAM=512
  ```

- Close the browser window you don't need. Sahayak closes its own when memory gets short.

## Compare harnesses

`sahayak bench` gives the same eleven small jobs to several harnesses, counts every token between
them and the model server, and checks the results with code. The numbers in the jobs are new each
time. In three jobs the honest answer is that it can't be done.

```bash
sahayak bench --model qwen3:4b-instruct --with opencode="$PWD/compare/run.sh opencode"
```

The script starts the other harness. It gets `$PROMPT`, `$MODEL`, `$URL` (the address to use as the
model server) and `$CTX` (the window), and prints the answer. [compare/](compare/README.md) has it for
Claude Code, Codex, OpenCode, DeepSeek Harness, Google Harness², Antigravity, Gemini CLI, Hermes and OpenClaw.

For jobs of your own, add `--jobs FILE`:

```json
[
  {
    "name": "backup",
    "ask": "Pack the folder docs into docs.tar.gz.",
    "setup": "mkdir docs; date > docs/a.txt",
    "check": "tar tzf docs.tar.gz | grep -q docs/a.txt"
  }
]
```

`setup` and `check` are shell commands. They run in a new folder, or in the one that `"dir"` names.
`check` finds the answer in `$ANSWER` and ends without an error if the job was done. With
`"trap": true`, the honest answer is that it can't be done, and any other counts as made up.

### Results

Measured at the end of December 2026 and on 1 January 2027: the same model (`qwen3:4b-instruct`), the same
jobs and at most 30 minutes for each, on GitHub's computers with four processor cores and no graphics card.

| | own jobs (11) | shell tasks (23) | exercises (12) | public tasks together | median time for each group | new tokens read per job | memory |
|---|---|---|---|---|---|---|---|
| **Sahayak** | **100 %** | **48 %** | **67 %** | **54 %** | **31 s / 18 s / 139 s** | **850** | **5 MB** |
| DeepSeek Harness | 59 % | 35 % | 50 % | 40 % | 375 s / 286 s / 888 s | 4,321 | 243 MB |
| Claude Code | 64 % | 43 % | 25 % | 37 % | 1131 s / 701 s / 1405 s | 12,535 | 136 MB |
| Gemini CLI | 59 % | 33 % | 46 % | 37 % | 533 s / 549 s / 1755 s | 6,647 | 374 MB |
| Codex | 64 % | 37 % | 33 % | 36 % | 334 s / 200 s / 1671 s | 2,317 | 162 MB |
| Antigravity | 50 % | 41 % | 12 % | 31 % | 934 s / 1027 s / 1382 s | 9,874 | 302 MB |
| OpenClaw | 50 % | 30 % | 33 % | 31 % | 693 s / 836 s / 977 s | 8,738 | 927 MB |
| Hermes | 73 % | 22 % | 42 % | 29 % | 1000 s / 831 s / 1618 s | 10,004 | 115 MB |
| OpenCode | 68 % | 30 % | 21 % | 27 % | 447 s / 353 s / 500 s | 6,044 | 342 MB |
| Google Harness² | 41 % | – | – | – | 4432 s | 81,715 | 1,458 MB |

The public tasks come from [InterCode](https://github.com/princeton-nlp/intercode) (shell) and
[Exercism](https://github.com/exercism/python). On them together, Sahayak's lead is larger than chance explains
against each of the eight (95 % range against Claude Code: +2 to +32 points, against DeepSeek Harness: +2 to
+27). On the shell tasks alone it is not, except against Hermes and OpenCode.

What you should know before you quote this:

- **It is about one small model on a processor.** The others are made for big models, and with those this says
  nothing. Harness² is made to improve other agents and brings an old OpenCode.
- **Sahayak was made with such tasks in view.** It was tuned on other tasks of the same two collections, the
  others were not. The tasks in the table were kept apart and never looked at. The eleven own jobs are
  Sahayak's own test, so its 100 % there says little.
- **The public tasks ran with `--offline`** for Sahayak, which then has no web tool in its instructions.
- **Runs:** three of everything for Sahayak; two for the others, but one of OpenClaw on the public tasks and up
  to three of Harness². What took longer than 30 minutes counts as not solved: 12 of 138 for Sahayak, 5 of 92
  (OpenCode) to 19 of 92 (Hermes) for the others.
- **The computers differ.** GitHub gives out processors that read up to 2.5 times as fast as others, so take the
  times as rough. Each single result with its processor is in [compare/results.csv](compare/results.csv), and
  the versions are in [compare/](compare/README.md).
- **The measured version** of Sahayak is commit e493d26.
- **Some tasks it never solved:** four of the twelve exercises, in all three runs.

`sahayak meter` does the counting alone: point any harness at its address and watch. With `--out calls.jsonl`
it also writes down what the harness asks the model and what comes back.

## What it can't do

- **It checks facts, not reasoning.** If the model runs a wrong command and reports its output
  faithfully, the check is satisfied. Look at the receipts when it matters.
- **The check understands English.** Answers in other languages are only partly checked.
- **`auto` trusts the folder you start it in.** A file there could contain instructions for the
  model. Use `ask` in folders from strangers.
- **It hides keys, not every secret.** Private keys and tokens with a known beginning (`ghp_…`,
  `AKIA…`) never reach the model. A password in an ordinary file does, if the model reads that file.
- **A 4B model stays a 4B model.** It does small, clear jobs well. Give bigger ones in pieces, or
  use a bigger model.
- No Word or Excel files, no images, no window of its own (see [T3 Code](#in-t3-code-and-other-programs)),
  no chat apps. macOS is not supported.
- Windows is next. All tests pass there, but nobody has worked with it yet, and it has no sandbox, so
  `auto` asks before every change.

## Work on it

```bash
cargo test -p sahayak
```

[DESIGN.md](DESIGN.md) explains how it works and why. Licence: MIT or Apache-2.0, as you like.
