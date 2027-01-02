# Sahayak

An AI agent for your terminal that works with your own API key: Claude, GPT, Gemini, DeepSeek, Grok,
Mistral, Groq, or hundreds of models through OpenRouter. It runs commands, edits files, reads the web,
drives a browser, talks to MCP servers, and splits big jobs between several agents. It is one 6 MB program
that needs about 8 MB of RAM, without Node or Python. Models on your own computer work too.

Every answer is checked against what really ran. If the model claims something that no tool showed,
Sahayak tells you.

![Sahayak fixes a failing test and adds up a column of a CSV file](docs/demo.gif)

That is a real session with a small local model, `qwen3.5:4b`, on a processor without a graphics card. Waiting is played
twelve times faster; the times under the answers are the real ones. In the second question the model first adds
up all rows. Sahayak notices that only Pune was asked for, and the model puts it right.

## Install on Arch Linux

```bash
sudo pacman -S --needed base-devel git rust bubblewrap chromium
git clone https://github.com/Rajatjyoti-arch/agentic-harness.git
cd agentic-harness/sahayak/packaging
makepkg -si
```

`bubblewrap` is the sandbox and `chromium` is for the browser. Both are optional. On other Linux
systems: `cargo install --path sahayak`.

## Connect a model

```bash
sahayak connect
```

It asks which provider, takes your key, checks it, and shows the models that the key can use. The next
`sahayak` works with the one you chose. In one line, or for a script:

```bash
sahayak connect openrouter deepseek          # shows what has that in its name
echo "$KEY" | sahayak connect openai gpt-NAME
sahayak connect https://api.example.com/v1   # any other server that speaks like OpenAI
sahayak --model anthropic/claude-NAME        # another model, only this time
sahayak --effort high                        # let it think more
```

While talking, `/model NAME` goes on with another model, also one from another provider
(`/model openai/gpt-NAME`). Under each answer stands what it took: time, tokens read, reused and written, and
with OpenRouter the price.

**Long tasks.** The whole window of the model is used, 1,000,000 tokens where it has them, and a task may take
hundreds of steps. It keeps a plan that you can see. Before the window is full, the model writes down what it
needs (your conditions, what is done and why, what is open) and goes on with that. When a task has used up
`"task_tokens"` (now 2,000,000 new tokens; reused ones count a tenth, written ones five times), Sahayak asks
you whether to go on. With `-p` it ends there and says what it has done, so that nobody wakes up to a bill.

A key that is already in `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `GEMINI_API_KEY`, `DEEPSEEK_API_KEY`,
`OPENROUTER_API_KEY`, `XAI_API_KEY`, `MISTRAL_API_KEY` or `GROQ_API_KEY` is used from there. One that you type
is saved in `~/.sahayak/keys.json`, which only you can read. Keys go to their provider and nowhere else: the
model never sees them, and commands that it runs don't get them, except in the mode `full`.

Each model is talked to in its maker's own way, so it keeps what it has thought between two steps, and the
part of a conversation that was sent before is paid at the lower price for that where the provider has one.

**New, so be careful:** this follows the providers' documentation and is tested against servers that answer the
same way. It hasn't been tried with a real paid key yet.

### A model on your own computer

Choose `local` in `sahayak connect`. With [Ollama](https://ollama.com), get one first:

```bash
ollama pull qwen3.5:4b
```

Of the older Qwen, take `qwen3:4b-instruct`. The plain `qwen3:4b` always reasons at length before it answers,
which on a laptop means minutes of waiting. llama.cpp, LM Studio and any other server with an
OpenAI-style API work too: `sahayak --url http://127.0.0.1:8080 --model NAME`.

## What is different

**It sends little.** The fixed instructions are about 700 tokens and never change. With an API you pay for
them at every step; a local model has to read them, which it does while you type your first question.
Extra tools (browser, swarm, MCP tools, skills) are described only when they fit what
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

**It notices a sum of too much.** Asked for the orders from Pune, small models sometimes add up all cities, and
the number looks like any other. Sahayak compares your words with what is in the table, and sends that back.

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
`/model NAME` changes the model, `/compact` shortens a long conversation, `/new` starts over, Ctrl-C stops a task. Start a message with "remember" to have something noted for
all later conversations. A file `AGENTS.md` in a folder is read when you start there.

On Linux you can go on typing while it works. It hears what you end with Enter before its next step, such as
"and leave the tests alone". Commands such as `/undo` wait until it is done.

If your model can see, Sahayak can show it pictures: `What is wrong in shot.png?` It takes PNG, JPEG, GIF and
WebP up to 3.7 MB. What a model saw can't be checked against a program's output, so the line under the answer
says "not fully checked".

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
`sahayak`, and its only argument is `acp`. The same command works wherever the
[Agent Client Protocol](https://agentclientprotocol.com/get-started/clients) is spoken: Zed, JetBrains, and with an
extension VS Code, Neovim, Emacs, Sublime Text and Obsidian. Only T3 Code, [acpx](https://github.com/openclaw/acpx) and
the protocol's own library have been tried so far.

There is one thing to know. T3 Code starts with "Full access", and then it says yes for you whenever
Sahayak asks. Choose "Supervised" to be asked yourself. T3 Code's own instructions for the model are left
out, because they would fill a quarter of a small model's window. So its plan mode has no effect; use the
mode "Look only" for that.

### Speak to it

`/voice` listens to the microphone until you press Enter, and puts what you said on the line, where you can still
change it. `/voice hi` does it in Hindi; `"voice": "hi"` in the settings makes that the normal one.
`sahayak hear talk.mp3` writes down a recording, and in a conversation you can just name the file.

It happens on your computer with [TinyASR](https://github.com/dkaraush/tinyasr), Telegram's small speech model for
75 languages. A language is a download of 30-38 MB, once. On four cores of a server, 10 minutes of English took
34 seconds, and 115 MB of memory that is free again afterwards. English came out right; in Hindi, names and English
words went wrong. The microphone needs `parec` (package `libpulse`) or `arecord`, recordings need `ffmpeg`.

### From your phone

`sahayak phone` lets you talk to it from the Telegram app, in the folder where you start it. The first time it
tells you how to make a bot of your own, which takes a minute, and gives you a link to open on the phone. After
that it listens to you and to nobody else. You write, or send a voice message or a photo, see the steps, and get a
question with buttons before anything that the mode asks about. `/stop`, `/undo`, `/new` and `/mode` work there too.

The computer has to be on, and `sahayak phone` running. What you and it write goes through Telegram, which can
read it, so use it for nothing secret. What you wrote while it wasn't running is dropped. `sahayak unlink phone`
forgets the bot. It was tested with a pretend Telegram so far.

### Link GitHub, Gmail and the rest

`sahayak link` shows the services it knows. `sahayak link notion` opens the browser, you say yes there, and
the next conversation can use it.

| | how you sign in |
|---|---|
| `notion` `linear` `atlassian` `gitlab` `todoist` `airtable` `canva` `sentry` `vercel` `supabase` `cloudflare` `stripe` | in the browser, nothing to prepare |
| `github` | a token that you make there, for only the repositories you choose |
| `slack` | the token of an app that you make in your own workspace |
| `gmail` `calendar` `drive` | in the browser, after you have made a free app of your own at Google once. It tells you how |
| `x` | the same with an app at X, which may cost money |
| `huggingface` `context7` `deepwiki` | not at all |
| `obsidian` `blender` `serena` | programs on your computer. Serena finds and renames symbols in some 40 programming languages |
| `noca` | a skill for [NVIDIA's agent for whole desktops](https://github.com/NVIDIA/NOCA), which needs Docker and a virtual machine |

Everything else goes by its address, its command or its folder:

```bash
sahayak link home https://nas.local/mcp            # any MCP server; it finds out how to sign in
sahayak link kali -- python3 /opt/kali/server.py   # one that is a program
sahayak link api discord https://discord.com/api/v10   # any web API, as two tools: get and send
sahayak link skill anthropics/skills               # skills from GitHub or from a folder
sahayak link spotify                               # an unknown name is looked up in the public MCP list
sahayak unlink notion
```

If an API wants another word than `Bearer` before the key, type it with the key, such as `Bot abc` for Discord.

What only reads runs without a question, until it has read something that strangers wrote, such as a mail or a
web page. Sending, changing and deleting are asked about. To trust a whole service, add `"allow": ["mcp:notion"]`
to `~/.sahayak/config.json`. A login is kept in `keys.json`, which only you can read, and goes to the one address
it was made for. The model never sees it.

The settings are the usual block, so one from another program can be pasted into the same file:

```json
{
  "mcpServers": {
    "home": { "url": "http://nas.local:8000/mcp", "headers": { "Authorization": "Bearer ${NAS_KEY}" } }
  }
}
```

A new server is started once to list its tools, and from then on only when one of them is needed.
`sahayak status` lists them again. Signing in was tried with pretend services, and how to sign in was asked from all the
real ones, but nobody has signed in to those with an account yet.

### Other settings

All of these are optional and go into the same file.

| setting | meaning |
|---|---|
| `"mode": "auto"` | the mode to start in |
| `"model": {"url": …, "model": …, "api": …, "key_env": …, "ctx": …, "effort": …}` | which model. `sahayak connect` writes this. `"ctx"` is how many tokens of its window are used. Less is cheaper, because each step sends all of it again. `"api"` is `anthropic`, `responses` (OpenAI), `openai` (all that speak like its older interface) or `ollama` |
| `"workers": [ … ]` | more model servers, in the same form. A swarm uses them all at once. `"key_env"` names the variable that holds a key |
| `"voice": "hi"` | the language you speak to it; English if it isn't set |
| `"think": true` | let a local model reason before each step |
| `"browser": {"show": true}` | show the browser window |
| `"search_url": "http://nas.local/search?q="` | your own search page |
| `"offline": true` | the same as `--offline`: no web, no browser, and no network for commands. The model server and your MCP servers are still used |
| `"command_minutes": 15`, `"max_steps": 25`, `"task_tokens": 2000000` | limits. `max_steps` is for local models, `task_tokens` for those behind a key |

Skills in the usual `SKILL.md` layout are found in `.agents/skills`, `.claude/skills` and
`~/.sahayak/skills`.

## With a local model on a small laptop

**Which model.** The newer Qwen needs far less memory for a long conversation. Measured with Ollama 0.40, the
model and its window together:

| | 8,192 tokens | 32,768 tokens | 32,768 with the setting below |
|---|---|---|---|
| `qwen3:4b-instruct` | 4.3 GB | 7.9 GB | 5.7 GB |
| `qwen3.5:4b` | 4.0 GB | 4.8 GB | 4.3 GB |
| `qwen3.5:9b` | 6.5 GB | 7.4 GB | 6.9 GB |

With 8 GB RAM, take a 4B model. With 16 GB, the 9B one fits too, but without a graphics card it writes only
about half as fast. `"ctx"` in the settings or `--ctx 32768` sets the window.

**A graphics card.** Arch's `ollama` package uses only the processor, and doesn't say so. Install `ollama-cuda`
for an NVIDIA card or `ollama-rocm` for one from AMD as well. `sahayak status` shows whether the card
holds the model, a part of it, or nothing. Where there is a choice of installed models, Sahayak takes
the biggest one that fits into a card with 4 GB or more.

**Less memory.** Run `sudo systemctl edit ollama`, add these lines and restart it:

```ini
[Service]
Environment=OLLAMA_FLASH_ATTENTION=1 OLLAMA_KV_CACHE_TYPE=q8_0
Environment=LLAMA_ARG_CACHE_RAM=512
```

The first line stores the conversation in half the space. The second limits the old conversations that Ollama
keeps, which can be up to 8 GB. `sahayak status` tells you when that happens.

Close the browser window you don't need. Sahayak closes its own when memory gets short.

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
- **It is as good as its model.** A small local one does small, clear jobs well. Give it bigger ones in
  pieces, or link a big model.
- **Nobody has measured it with big models yet.** An [early comparison](compare/README.md#an-early-comparison)
  with a small local model says nothing about them.
- No Word or Excel files, no making of pictures, no window of its own (see
  [T3 Code](#in-t3-code-and-other-programs)), no chat app but Telegram. macOS is not supported.
- Windows is next. All tests pass there, but nobody has worked with it yet, and it has no sandbox, so
  `auto` asks before every change.

## Work on it

```bash
cargo test -p sahayak
```

[DESIGN.md](DESIGN.md) explains how it works and why. Licence: MIT or Apache-2.0, as you like.
