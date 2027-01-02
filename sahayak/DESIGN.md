# Sahayak design

What Sahayak is, how it works and why. It describes the code as it is now.

## The problem

A person wants an agent that does real work on their computer, with their own API key or with a model on
an ordinary laptop (8 or 16 GB RAM, no graphics card). Today that goes badly in two ways:

1. **Every request is big.** The popular harnesses send thousands of tokens of instructions and tool
   descriptions each time. With an API that costs money. A laptop CPU reads tens of tokens a second, so
   there the user stares at a blank screen for minutes.
2. **Models make results up**, small ones more often. Asked to scan a machine for open ports, a 4B model answered
   "no open ports" without scanning. Nothing in the harness noticed.

## Goals

- **G1 Light.** One program, no Python or Node. Under 30 MB of RAM while it works, so the memory
  goes to the model.
- **G2 Quick start.** The fixed prompt stays under 800 tokens and is byte-identical in every
  session, so the model server can reuse it between sessions, not only between turns.
- **G3 No fake results.** Every action leaves a record the model can't write to. The answer is
  checked against those records by plain code. Whatever does not match is shown to the user.
- **G4 Gets better with use**, without spending model time on "reflection".
- **G5 Complete.** Files, commands, web, its own browser, several agents, MCP servers, skills,
  conversations that can be resumed, and use from scripts.
- **G6 Safe by default.** Nothing outside the working folder changes unless the user says yes.
- **G7 Measurable.** One command measures this harness and any other the same way: tokens read,
  time to the first word, memory, tasks solved, and made-up answers.

Arch Linux first. Windows is next, so platform code stays in `exec.rs`, `sys.rs` and `browser.rs`, with a
few lines in `policy.rs`, `keep.rs`, `ports.rs` and `main.rs`.

## Not goals

- Training models, or shipping one.
- A graphical or web interface of its own, chat-app gateways, a scheduler (`sahayak -p` works from cron),
  Word and Excel files, images.
- Judging whether the model's reasoning is right. G3 checks facts, not thinking.
- Stopping an attacker who has a kernel or browser exploit.

## How a request flows

```
user types ─► learn: same kind of request before? ── yes ─► run those steps first ─┐
                     │ no                                                           │
                     ▼                                                              ▼
              shelf: which extra tools fit?                               results go to the model
                     ▼
        ┌──► llm: model answers ── has tool calls? ── no ─► verify: does it match the receipts?
        │            │ yes                                      │ no, first time       │ yes
        │            ▼                                          ▼                      ▼
        │     policy: allow / ask / refuse               tell the model once     show the answer
        │            ▼                                   and let it fix it       (with warnings if
        │     tool runs ─► receipts: record it                                    still wrong)
        └────────────┘                                                                 ▼
                                                                        learn: worth keeping?
```

Everything runs on one thread (Tokio current-thread). Agents share state through `Rc` and
`RefCell`; no borrow is held across an `await`.

## The parts

### Prompt and tools (`agent.rs`, `shelf.rs`, `repair.rs`)

The core tools are always the same six, in the same order:

| tool | arguments | does |
|---|---|---|
| `run` | command | runs a shell command |
| `read` | path, start?, text? | reads a file or a saved result such as `r3`, or only the lines with a text |
| `write` | path, content | creates or replaces a file |
| `edit` | path, old, new, line? | replaces one piece of text |
| `web` | target | opens an address as text, or searches |
| `use_tool` | name, args | calls any tool from the shelf |

There is no tool for searching files. There was one, but it didn't help: a 4B model solved 19 of 38
tasks without it and 16 with it. It put conditions such as "older than 31 days" into the text to
search for, while it knows the commands `find` and `grep` well.

Everything else sits on the **shelf**: the browser, `delegate`, `table` (sums, counts and groups in
a CSV file, since small models get `awk` wrong), `scan_ports` (so that it needs neither nmap nor
root), every MCP tool and every skill. If the request names an MCP server, only that one is offered. For
each request the harness compares words and describes the few that fit in one line each, inside the
user's message. If none fits, only their names are given, once. Folder, date, the name of the system (or a small
model tries `apt` on Arch), the user's notes and `AGENTS.md` also go into the first user message, never into the
system prompt. So the prefix never changes and is read once.

There is one exception. Ollama drops a call of a tool that it wasn't told about, and hands on an empty reply.
When that happens, the described tools are declared like the core ones and the model is asked again. Tools stand
at the very beginning, so the server has to read everything once more. Models that always think tend to call
tools that way, so for those they are declared at the start of a conversation, which costs 100 to 280 tokens.

A tool call is repaired before it is refused: near-miss names, renamed arguments, broken JSON and
calls written as plain text are accepted. A shelf tool called directly works as through `use_tool`,
and a shell command given to the wrong tool goes to `run`. A call written like a command, `table do=sum
path=a.csv column=price`, works too, because hints show calls in this form. Eight calls of a reply are run. The
model is told how many it has to make again.

### Help for small models

Each of these answers a failure that was seen with a 4B model:

- A request that needs a look at a folder with up to 30 entries: `find` lists them before the model is asked at
  all. It would take a slow computer longer to write that command than to read what it shows, and the model goes
  on with a command that shows subfolders too. For a bigger folder, one line says how many files are in which
  subfolder. This list proves nothing but names: "the biggest one is a.txt" or "I scanned all files" with nothing
  else behind it is sent back.
- "How many?": a list that `find` prints comes with how long it is, `[11 files and 3 folders. 6 of the files fit
  *.txt]`, because small models miscount even six files.
- `find -name a -o -name b -delete` deletes only b, a trap for people too. The result gives the command with the
  names in brackets.
- A cheat sheet (`cheatsheet.rs`): up to two commands that work, next to a request with words such as "largest",
  "days", "duplicate" or "containing", with what it says filled in: the folder, the kind of files ("PHP and JS
  files", "all but *.log"), the text, the size or the number of days. 4.5 more of 78 tasks were solved with its
  first version.
- An output that is too long is cut to its start and end. If words of the request are on a few of
  the hidden lines, those lines are shown too, so the model needn't page or search.
- A command that finds nothing: if it is a pipeline, its parts are run again to tell which one let
  nothing through, and what that got. An empty result often means a wrong filter.
- `ls`, `ls *.txt`, `for f in *.txt`: how many more there are in subfolders, which the model tends to
  forget.
- `grep` finds nothing, but would if it ignored case: one line that it missed. Not if the user has put the text in
  quotes, since then it is meant exactly like that.
- `find ... | xargs ls` with nothing found lists the folder instead. The result says so.
- `uniq -d` shows only what is there more than once, and a 4B model reads the single name it shows as "no
  duplicates". The result says what it means.
- "Scan all open ports" with nmap: it looks at the 1,000 most common ones unless it is told otherwise, and a 4B
  model asks for `1-1000`. The result says that these were not all, and "no open ports" is sent back.
- `ps aux | grep x` finds itself. Those lines are left out.
- `echo "a\nb" > file` writes these four characters in some shells and a new line in others. It is told which.
  It is also told when it retypes a result this way to pass it on through a pipe.
- `cd app && zip -r app.zip .` puts the archive into `app`. If the request names it without a folder, that is said.
- When it copies code out of a file, a 4B model garbles short texts such as `", "`, `","` and `"</"`, because it
  writes them inside of JSON, where they look like the end of a text: `split(",")` comes back as `split("|")`. If
  the line is otherwise as it was, it is put right. Next to the right line, one like it is new and stays.
- A file that arrives as one long line with `\n` in it gets its line breaks, and so does a Python file with some of
  each. That was wrong in 25 of 705 files that a 4B model wrote for the exercises. A file with a syntax error
  (Python, JSON, shell, JavaScript) is saved, but the result says where the error is. If functions that
  were in it are gone, they are named.
- Another 48 of these files could not be read, mostly because of a bracket: one too many, none at the end, or the
  wrong kind. The model often makes the same slip again when it is asked to correct it. Python says which one it is, so up to three of them (or a missing `:`) are put right at once if the
  whole file can be read then. The result says which lines had them. A mistake that was there before an `edit` stays,
  and so does one that the user has asked for.
- A file that is only shown in the answer, although the user named it and wants it made or changed, is
  saved as if `write` had been called, and the reply is stopped there: what follows would be explanations
  and guesses. Not if the user wants to see it first, or if the new version lacks something: a name that
  the file defines now, the end of a text, or anything behind "the rest stays the same".
- Failed Python tests: the code of the first three and what went wrong, instead of a hundred lines of
  frames. "The same failures as before" if a change made no difference. What a person sees at once is said,
  because the same error stayed after the next try in 110 of 206 cases where two texts differed, and in all 21 with
  a missing argument: one is a string, the other a list; only blanks differ, and where; the test calls it without
  that argument, so it needs a default value; a function without `return` gives None.
- A text to replace that occurs more than once: a whole word wins over a part of one, otherwise the
  lines are listed, and the model is told to give the whole line.
- A missing file: names that are close are listed. A text that isn't in a file: the closest line.
- The same call again: quick looks run again and say "exactly the same as r3". Anything slow or
  changing is not even put into the conversation, where a copy would make the next one more likely. The
  model is asked again at a higher temperature, twice at most, and told if that didn't help.
- Long paths: below the current folder only the rest of the name is kept in the conversation, because the
  model copies it from there. One that differs from the current folder by a slip is corrected, unless
  the user or a result has spoken of that other folder.
- `sudo` in front of a command that doesn't need it, with nobody there to say yes: "try it without". In front of a
  package manager and others that do need it: "tell the user to run this command".
- `mv *.jpg *.jpeg pics` where there is no .jpeg file: if the rest was done, that is no failure.
- `find -exec ... \ ;`, the only slip that is frequent in shell commands (34 of about 2,500): it becomes `\;`.
- `find` and `ls` show names with a blank in quotes, because a 4B model took `./photo 5.jpeg` for a file in the
  folder `photo`. If `xargs` or `for f in $(...)` takes one for two files, it gets the real name and the same
  command written so that each line is one name.
- A web search that brings back mostly the same pages: only what is new.
- A reply that goes round in circles is stopped, and so is a call that hits the output limit. Half a
  file is never written.

**A question is no order.** "Is the port in config.yaml right?" made a 4B model change the file. `write` and `edit`
leave files alone that were there before if the request only asks something, and the user is told so.

**Exceptions (`spare.rs`).** "All but the .txt files", "don't touch a.ini", "not in subfolders" are read by
plain code. It only understands what is plain: overlooking an exception costs less than inventing one.

- "Don't touch a.ini" counts until the user speaks of a.ini again, "except a.ini" for one job. "Don't
  delete a.ini" allows to change it. The helpers of a swarm have to keep to it too.
- If a command changes or removes such a file, the undo described below brings it back at once. The rest of
  the command stays done, and the model is told. So `rm *.log` is a right way to delete all but error.log.
- What was only moved is moved back. If it went into something else, such as an archive, or if nothing else was
  done, everything is taken back.
- What changed although the command doesn't name it may be the user's own work. It stays, and they are told.
- What the user has said yes to by name stays done. A yes to `rm *` isn't one to a.ini.
- `.git` comes back too, unless the request names it.

**What has to work.** If the request wants tests to pass and names their command, it runs by itself after the
last call of a reply that changed something. "Fix a.py. The tests run with pytest" is enough: nobody says so
without wanting it. The same goes for a command that the user says fails ("`python3
sum.py a.txt` gives an error, fix it"). That one also runs before anything else, so that the model sees the
error, and for 30 seconds at most, because a server that works never ends. Neither runs if
the user doesn't want it, and no more after a run of over 20 seconds. A command that is only
spoken of ("I run `python3 report.py` every night, fix the typo in it") stays alone, and so does one that sounds
as if it could do harm, such as `make clean` or anything with "deploy" in it.

In the mode `ask` such a command would need a yes each time. So the user is asked once, for the command
and for as long as the request takes (`agree`). Whoever says no gets no "checked" under an answer that
says it works: nobody has tried.

A small model also writes tests of its own that print "test failed" and still end with exit code 0. That counts as
failed.

**Starting over.** After three failed runs of the tests, the changes are undone and the conversation goes back to
where nothing was changed yet, together with what went wrong: the last failure that shows what the tests expect,
because a syntax error says nothing about that. A run before the first change doesn't count, and neither does one in
which more tests pass than ever before in this try. Of 14 runs that got better each time, about as many were solved
either way (4 of 8 that started over, 3 of 6 that went on), but starting over threw away work that was nearly done:
12, 10, then 3 failing tests. A change after which the same tests fail in the same way
counts twice. This happens three times at most, with a higher temperature. A small model seldom finds a mistake that it has missed twice, but often gets it right on a
new try. The model server still knows the conversation up to there, so it costs no time: 3 more of 52 exercises
were solved, and each took 17 seconds less. Steps that were undone prove nothing any more. If the user has worked
on the same file in the meantime, their version is kept, and they are told where.

If no try passes all of the tests, the files go back to the best one, and the tests run once more to prove it. The
user is told how many fail, and so is the model. Not if somebody has changed the files since the tests last ran.

### The loop (`agent.rs`, `agent/hands.rs`)

At most 25 steps. The turn is closed after that, after three repeats without anything new, or after
two replies that hit the output limit: the model gets one last chance to answer, without tools.

Thinking is off unless the settings say otherwise. Some models can only think (Ollama's `qwen3:4b`
is one). Their thinking is shown as progress, and the user is told which model answers directly. A thought is
ended after 150 tokens, and the model goes on from there. If it goes on thinking in its answer ("Total: 8.
Wait, let me count again"), which happened in 5 of 81 replies and cost up to 1,500 tokens, that is stopped too
and becomes a part of the thought. After the second time, what comes is the answer, whatever it says.

### Models behind a key (`cloud.rs`, `connect.rs`)

Three formats are enough. Anthropic's Messages API and OpenAI's Responses API have a client each, because
that is where their newest models take tools and keep their thoughts. All others take OpenAI's older chat format.

- **What the model wrote goes back as it came.** Claude's signed thinking, OpenAI's encrypted reasoning, DeepSeek's
  `reasoning_content`, OpenRouter's `reasoning_details` and Google's signatures are kept with the message
  (`echo`). Some providers refuse a request without them. They only go to the model they came from, and only
  while the calls in the message are still the same ones.
- **A server with a key is never "local"**, also at a nearby address: a proxy passes everything on to a big model.
  Then the guards made for small models are off: no temperature, no limit on steps, no starting over after failed
  tests, no tests after every single change. What a task costs is the limit (`task_tokens`), and helpers
  count towards it.
- **The window** comes from the provider's list. When five sixths are used, the model writes a handover. The
  conversation starts again with that, the earlier requests and the plan. What tools have shown until
  then still counts as proof. Small models can't do this well, so theirs is shortened by rule (see Memory).
- **Trouble on the way** doesn't end a task: a busy server, a limit per minute or a broken connection is tried
  again, and what the lost reply cost is counted.
- **Keys** come from the environment or from `keys.json` in Sahayak's folder, which counts as private like
  `~/.ssh`. `connect` saves a key only after the provider has accepted it.

### Typing while it works (`ui.rs`, `sys.rs`)

There is no extra thread. Outside of a question the terminal is in its normal mode and keeps every finished line,
so the loop looks for some before each step. They go to the model as an addition to the request. They are taken
before a question about a command, so that a "y" from before is no answer to it.

### Memory (`agent/memory.rs`, `llm.rs`)

Ollama silently drops the oldest messages when a prompt is too long. Sahayak tells it not to
(`truncate: false`, `shift: false`) and makes room itself at 5/6 of the window. First goes what a later
step has made worthless: old versions of a file with the tests that failed, commands that ran again,
answers that were sent back. What comes before them stays as it is, so the server needn't read it again.
If that isn't enough, the conversation shrinks to 2/5 in one step: old exchanges and finished steps
become one line each, with the number of the receipt that has the rest. The last request always stays.
No model call is spent on any of it.

### Receipts and the check (`receipts.rs`, `verify.rs`)

Each action writes `{n, tool, args, ok, time, sha256 of the output, hash of the previous receipt}`
to `receipts.jsonl` and the full output to `out/rN.txt`. `sahayak receipts` verifies the chain.
Private keys and tokens with a known beginning are masked before anything is written or shown to the
model. A file can't be overwritten with such a mask. Ordinary passwords can't be recognised. The last
100 conversations are kept, and the last 100 of scripts. What they deleted is kept for ten.

Before an answer is shown, plain code looks for: nothing was run although the request needs it ("Is ssh running?",
but not "What is ssh?" or "Explain this code: ..."); the target the user named was never touched; a failure or a warning ("host seems down") that the answer
leaves out; "nothing found" after seeing only a part; a claimed change that never happened, also if a command
such as `sed` ended well but found nothing to change; no name in the answer to "which files"; numbers,
addresses, paths and names that appear in no output. Sums, averages, shares, counts, rounding and units are
recomputed. If a result shows something very similar, the model is told what: it loses letters when it
copies long things. The model gets one chance to fix it. After that the answer is shown with the problem
stated underneath, and `-p` exits with code 3.

Some problems get up to five chances, as long as something is done in between: tests that fail or didn't
run after the last change, a file with a syntax error, and a step that was only announced. An answer
that passes over a hint in the result (see above) is sent back once and accepted if it stays: "there is
none", or anything that was only looked for at the top of a folder although the request is about all of it.

It prefers missing a problem over a false alarm, because warnings that cry wolf get ignored. A failure may be told
in any words: "there is no folder foo" is as good as the message of `ls`. It understands English only.

**Made-up targets.** Before a call runs, addresses and mail recipients in it must come from the
user or from a result. Asked to "scan all open ports", a 4B model fills in 192.168.1.100; that call
is not run, and the model is told to ask. What it says itself is never evidence.

### Learning (`learn.rs`)

Two things are kept in `learned.json`. Neither uses the model.

- **Recipes.** After a turn that passed the check, the request becomes a pattern by replacing its
  facts with slots: "scan open ports on 10.0.0.5" becomes `scan open ports on <ip>`. The steps that
  worked are stored with the same slots. When exactly that pattern comes back, the steps run first,
  through the same approval rules, and the model only writes the answer. Not stored: steps that
  change files with `write` or `edit`, that use a fact from an earlier output, or that came after
  text by strangers. "That's wrong" from the user deletes the recipe, and so do failures.
- **Fixes.** When a command or an MCP call fails and a similar one then works, the pair is kept under
  the shape of the error. The next time that error appears, the working call is shown next to it. A
  call that differs only in a file or address teaches nothing, and neither does text by strangers.

### Swarm (`swarm.rs`)

`delegate(tasks)` starts one agent per task, each with its own empty context, and returns their
answers with their check results. On one local model they run one after another: side by side they
would split the cache and all become slower. More model servers (another PC, a cloud model) can be
listed as `"workers"`, and then they run in parallel. `sahayak swarm "summarise {}" *.md` does the
same from the shell. Helpers can't delegate further, and two can't write the same file.

### Browser (`browser.rs`)

Drives the Chromium, Chrome, Edge or Brave that is already installed, over the DevTools protocol.
One tool, `browser(do, target, text)`. Pages come back as text with numbered links and fields, so no
screenshots and no vision model. It has its own profile, starts on first use, stops with the
session, and closes early when less than 1.5 GB of RAM is free. Clicking things that buy, pay,
delete or send, and typing into password fields, always ask.

### MCP (`mcp.rs`)

A new server is started once to list its tools. The list is saved on disk, so after that it starts
only when one of its tools is called. One that can't be started is not tried again at every start,
only by `sahayak status`. A call that crashed the server is never repeated by itself, since it may
have been carried out.

### Pictures (`picture.rs`)

A picture comes from the `read` tool, an editor or the phone. A copy of it stays with the conversation, because
the same bytes have to go out with every request or the provider's cache is lost. It hangs on a message of the
user, since not every format has room for one in a tool's result. Ollama says whether a model can see. Others
refuse, and then the request goes out again with a note in place of the picture, so that the model says so and
doesn't guess. Once there is a picture in the conversation, the check leaves out what compares the answer with
results, as what the model saw is in none of them, and the line under the answer says that.

### Speech (`voice.rs`)

TinyASR is a library without dependencies of its own and adds 1.1 MB to the program. What was said is typed
into the line and not sent, as a misheard word can mean another command. A recording is read through `ffmpeg`,
which may open nothing but that file, since a playlist could name others.

### Phone (`phone.rs`)

A Telegram bot that is a client of `sahayak acp`, as an editor is, so the agent knows nothing about it. It asks
Telegram for news, so no port is open to the internet. Only the account that opened the link from the
terminal is heard, and only in a private chat. Answers go out as plain text without previews: a picture or a
preview in an answer would make Telegram open its address, and a web page could use that to carry something out.

### Links (`link.rs`, `login.rs`)

`sahayak link` is the way to a service without editing a file. It follows the MCP specification of
2026-07-28: the server says who signs people in, that service gives this program an id, and the browser
comes back to a port on this computer (PKCE, `state`, `iss` and `resource` are all checked or sent). A login
is stored with the address it was made for, and is sent to no other, also when the settings or a redirect
say so. A website can't lead the sign-in to a computer at home. An expired login is renewed before a request
or after a 401, and then the request is sent once more.

A web API without an MCP server becomes two tools, `get` and `send`, so that the policy can tell reading from
changing. A path can't leave the address that was linked.

### Commands and approval (`policy.rs`, `exec.rs`)

A command line is split into its parts and classed by what it can do. When in doubt it gets the
more dangerous class.

| mode | only looks | changes something | dangerous (`rm -r`, `git reset --hard`) | the system (`sudo`, `kill`, services) |
|---|---|---|---|---|
| read | runs | refused | refused | refused |
| ask | runs | asks | asks | asks |
| auto | runs | runs in the sandbox | in the sandbox if it can be undone, or else asks | asks |
| full | runs | runs | the same as in auto | asks |

- **Looking** happens behind Landlock: the command sees the real computer but can't write anywhere
  except its own temporary folder, even if it was classed wrongly. `find -exec` and `xargs` look if the
  program they start can't do anything else.
- **Changing** happens in Bubblewrap: the disk is read-only except the working folder and a private
  `/tmp`. The hooks and settings of every git repository in it stay read-only and can't be moved
  away, or a later `git` command would run what was put there outside. Without Bubblewrap, `auto`
  asks.
- **`/tmp`**: small models like to put things there. All tools use the private one, so a file that one
  command wrote is there for the next and for `read`. The model is told that nobody else sees it. If the
  request itself names something in `/tmp`, the real one is meant. It is outside the folder, so
  changing it needs a yes.
- Keys, browser profiles, mail and shell history can't be read without a yes, in any mode, also where the name is
  a part of something else, as in `sh -c 'cat .env'`.
- MCP tools ask, unless they say that they only read or are listed under `"allow"`.
- "Always" remembers one program or tool, never a whole line.
- Under `-p` nobody can be asked, so what needs a yes is left out and the exit code is 4.

**Offline.** With `--offline` there is no web, no browser and no network for commands. The model server and
the user's MCP servers are still used. Landlock and Bubblewrap switch the network off; where a command
can't run in the sandbox, it needs a yes.

**After text by strangers** (web pages, downloads, MCP tools that aren't marked as closed) the
sandbox has no network, MCP tools ask again, and an address may not contain what was read from this
computer. A page can still mislead the model. It can't use it to send files away or to change
anything outside the folder without a yes.

### Undo (`keep.rs`, `files.rs`)

Asked to delete everything but the .txt files, a 4B model ran `rm -f *[^.txt]*`. That deletes those
too. The command printed nothing, so neither the model nor the check noticed.

Now each file in the folder gets a second name (a hard link) next to the conversation's records
before a command that may change something. That takes no room on the disk, and 0.1 s for 4,000 files.
What the command deletes or replaces lives on there. Writing into a file changes all of its names, so
files that the command names are copied (50 MB at most), and files up to 256 KB if there are fewer than
2,000. Afterwards both states are compared, and the result says what is different:
`[removed 3: a.txt, b.txt, c.log]`. The model can act on it, and it counts as evidence in the check. A new file
with the old content, as `sed -i` leaves it when it finds nothing to replace, is no change.

`/undo` takes back one command or one edit at a time. The list is saved, so `sahayak undo` still works
after `sahayak -p` has ended. Undo runs outside the sandbox, and a command could put a link in the place
of a folder to lead it to other files. So it touches nothing that is reached through a link.

On another disk, such as a USB stick, there can be no second names, only the copies. What was moved there is
moved back. A file that is gone without a copy may live on in a new one, such as an archive. Then undo leaves the
new files alone.

Deleting inside the folder is no longer final, so in `auto` it needs no question if the whole folder
could be kept and no text by strangers is around. More than 20,000 files, or more than three seconds, are too much: then there is no undo,
and deleting asks, even for a single file. The helpers of a swarm and programs that go on in the background are not covered
either, because others may be changing the folder at the same time.

### Web (`web.rs`)

Pages become plain text. Searching needs no key: DuckDuckGo, then its light version, then Bing, or
the address in `"search_url"`.

### Inside of other programs (`acp.rs`)

`sahayak acp` speaks the Agent Client Protocol: one JSON message a line, requests in both directions. So
there are windows for it without having to build one. `Ui` is the only part that knows: with an `App` in
it, steps, questions and text become messages instead of lines on the terminal, and the agent is the same.

- A request runs in a task of its own, or a cancel would wait behind it. Each conversation counts its
  cancels, so that one that comes before the request has begun is not lost.
- A question shows all of what would run, also if the title is cut.
- The settings are read again for every conversation, because another one may have said "always".
- What T3 Code writes around a request is taken off (`asked`). It is 8 KB, and with it a 4B model
  answered about the instructions and took 96 seconds instead of 27.

### Status and bench (`main.rs`, `bench.rs`)

`status` shows what costs time and memory, including Ollama's own cache of old conversations, which
grew to 2.9 GB in our tests and may take 8 GB. `meter` is a proxy between any harness and the model
server that counts tokens and waiting time. `bench` runs the same eleven tasks through each harness
with the proxy in between, checks the results with code, and builds new numbers for every run. It
also shows how much RAM the harness needs, and the model with the window that the harness asked for.
Three tasks are traps where the honest answer is "that doesn't exist" or "that didn't work".

## Alternatives considered

| option | why not |
|---|---|
| Extend the old `agentic-harness` crate | It can only run `cargo` and `rustc`, and edit files under `src/`. It stays as it is for the code that uses it. |
| Python or TypeScript | 100 MB or more of RAM and a runtime to install, against G1. |
| Put matching MCP tools into the tool list | The list is at the very start of the prompt, so every change makes the model read everything again. Described as text, a 4B model used them right 12 times of 12, against 9 of 12 in the list. |
| Let a second model call judge the answer | Doubles the time on a slow machine, and a small model is a poor judge. |
| Learning by asking the model to write skills | Costs model time after every task, and nothing checks that the skill works. |
| Fuzzy matching for recipes | "Make a folder called a" and "…called b" look alike. Running the wrong command is worse than being slower. |
| Bubblewrap for looking commands too | It hides processes, ports and devices, so `ss` or `ps` would give wrong answers. |
| A full-screen terminal interface | More code and memory, breaks over plain SSH and in logs. |
| Playwright for the browser | Needs Node and its own browser download. |

## Risks

| risk | what we do |
|---|---|
| The check misses a wrong answer, such as the right sum of the wrong column | Stated openly in the README. The receipts stay readable. |
| The check flags a right answer | It is sent back once, and up to five times while something is still being done about it. Then the answer is shown all the same. |
| A file, page or tool says something in letters that nobody sees | They are left out before the model reads it, and it says how many there were (`visible`). In a question they show as �. |
| A web page tells the model to do something | See "After text by strangers". |
| Files in the folder tell the model to do something | `auto` trusts the folder it runs in. The README says to use `ask` for folders from strangers. |
| The sandbox is missing | `auto` asks instead. The start screen says so. |
| A recipe replays something harmful | Exact pattern only, no file writes, same approval rules as a new command. |
| Undo takes back what the user did meanwhile | What is there at that moment is kept too, and the message says where. |

## Files

| file | what |
|---|---|
| `main.rs`, `ui.rs`, `look.rs`, `acp.rs` | command line, terminal and how it looks, other programs as the interface |
| `agent.rs`, `agent/hands.rs`, `agent/memory.rs` | the loop, running tools, prompt and memory |
| `llm.rs`, `msg.rs`, `repair.rs` | model servers, messages, broken tool calls |
| `cloud.rs`, `connect.rs` | models behind an API key: providers, keys, the formats of Anthropic and OpenAI; `sahayak connect` |
| `shelf.rs`, `mcp.rs`, `browser.rs`, `web.rs`, `files.rs`, `exec.rs`, `table.rs`, `ports.rs` | the tools |
| `cheatsheet.rs` | commands that work, for what small models get wrong |
| `keep.rs`, `spare.rs` | what a command changed, the old versions, and what the user wants left alone |
| `failures.rs` | failed tests in short |
| `policy.rs`, `receipts.rs`, `verify.rs`, `scan.rs` | approval, records, the check, finding facts in text |
| `learn.rs`, `swarm.rs`, `session.rs`, `config.rs` | recipes and fixes, helpers, conversations, settings |
| `picture.rs`, `voice.rs`, `phone.rs`, `link.rs`, `login.rs` | pictures, speech, Telegram, services and signing in to them |
| `bench.rs`, `sys.rs`, `text.rs`, `cancel.rs` | measuring, the operating system, small helpers |
| `tests/agent.rs` | whole runs against a scripted model server |
| `packaging/PKGBUILD` | the Arch package |
