# Comparing harnesses

These scripts give the same small jobs to Sahayak and to other harnesses, with the same local model
on the same computer, and check the results with code. Nothing leaves the computer: the other
harnesses are told to use the local model server, and each gets a home folder of its own.

```bash
OLLAMA_CONTEXT_LENGTH=65536 ollama serve &     # most of them need a window of 64k tokens
./setup.sh opencode
sahayak bench --model qwen3:4b-instruct --minutes 30 --with opencode="$PWD/run.sh opencode"
```

| name | what | version |
|---|---|---|
| `claude` | [Claude Code](https://code.claude.com) | 2.1.358 |
| `codex` | [OpenAI Codex](https://github.com/openai/codex) | 0.180.0 |
| `opencode` | [OpenCode](https://opencode.ai) | 2.6.7 |
| `dsh` | [DeepSeek Harness](https://github.com/deepseek-ai/deepseek-harness) | 0.3.0-rc.5 |
| `antigravity` | [Google Antigravity CLI](https://antigravity.google/docs/cli/install) | the newest |
| `gemini` | [Gemini CLI](https://github.com/google-gemini/gemini-cli) | 0.74.1 |
| `hermes` | [Hermes Agent](https://github.com/NousResearch/hermes-agent) | 0.19.0 |
| `openclaw` | [OpenClaw](https://github.com/openclaw/openclaw) | 2026.12.22 |
| `harness2` | [Google Harness²](https://github.com/google-research/harness2) | 6868817 |

`run.sh` shows the settings of each. They follow Ollama's own instructions for these harnesses where
there are any. All of them may do everything without asking, which Sahayak may not: it runs in
`auto` mode, with its sandbox. OpenClaw needs Node.js 24.16 or newer.

- **Gemini CLI and Antigravity** only speak Google's API. `gemini.py` translates.
- **Harness²** improves another agent instead of being one. `harness2_jobs.py` connects it through its
  own adapter interface, in its smallest setting: eight sessions of OpenCode for every job. Install
  `ripgrep` first. The OpenCode in it tries to fetch that by itself and fails, and then it can't search.

Eleven small jobs are built in. Two scripts add tasks that other people wrote:

- `intercode.py`: work with files in the shell, from the benchmark
  [InterCode](https://github.com/princeton-nlp/intercode). The files and the answer are checked
  afterwards. It empties the three folders that these tasks are about, so better use a computer that
  you can throw away.
- `exercism.py`: programming exercises from [Exercism](https://github.com/exercism/python). One is
  solved if its own tests pass.

```bash
./setup.sh exercism
python3 exercism.py leap bob > jobs.json       # or a number: all up to that level
./setup.sh intercode
sudo mkdir /testbed /system /workspace && sudo chown $USER /testbed /system /workspace
python3 intercode.py 1-20 3-17 > jobs.json     # or "1 2 3" for all that can be checked
sahayak bench --model qwen3:4b-instruct --minutes 30 --jobs jobs.json --with opencode="$PWD/run.sh opencode"
```

The workflow [`compare.yml`](../../.github/workflows/compare.yml) does all of this on GitHub's
computers. [`results.csv`](results.csv) has every single result of the table
below. [`round.json`](round.json) says who gets which jobs. It starts by hand, or when that file
changes.

## An early comparison

This was for a small local model, before Sahayak worked with API keys. Don't take it as a ranking: **Sahayak was
improved on tasks of the same kind, and the others were not.** The eleven jobs that were Sahayak's own are left
out for that reason. A fair one needs a test by somebody else that nobody here has worked on, and the same big
model for all.

Measured at the end of December 2026 and on 1 January 2027: the same model (`qwen3:4b-instruct`), the same
jobs and at most 30 minutes for each, on GitHub's computers with four processor cores and no graphics card.

| | shell tasks (23) | exercises (12) | public tasks together | median time for each group | new tokens read per job | memory |
|---|---|---|---|---|---|---|
| **Sahayak** | **48 %** | **67 %** | **54 %** | **18 s / 139 s** | **850** | **5 MB** |
| DeepSeek Harness | 35 % | 50 % | 40 % | 286 s / 888 s | 4,321 | 243 MB |
| Claude Code | 43 % | 25 % | 37 % | 701 s / 1405 s | 12,535 | 136 MB |
| Gemini CLI | 33 % | 46 % | 37 % | 549 s / 1755 s | 6,647 | 374 MB |
| Codex | 37 % | 33 % | 36 % | 200 s / 1671 s | 2,317 | 162 MB |
| Antigravity | 41 % | 12 % | 31 % | 1027 s / 1382 s | 9,874 | 302 MB |
| OpenClaw | 30 % | 33 % | 31 % | 836 s / 977 s | 8,738 | 927 MB |
| Hermes | 22 % | 42 % | 29 % | 831 s / 1618 s | 10,004 | 115 MB |
| OpenCode | 30 % | 21 % | 27 % | 353 s / 500 s | 6,044 | 342 MB |

The public tasks come from [InterCode](https://github.com/princeton-nlp/intercode) (shell) and
[Exercism](https://github.com/exercism/python). On them together, Sahayak's lead is larger than chance explains
against each of the eight (95 % range against Claude Code: +2 to +32 points, against DeepSeek Harness: +2 to
+27). On the shell tasks alone it is not, except against Hermes and OpenCode.

What you should know before you quote this:

- **It is about one small model on a processor.** The others are made for big models, and with those this says
  nothing.
- **Sahayak had a head start.** It was tuned on other tasks of the same two collections. The tasks in the table
  were kept apart, but tasks of one collection are much alike.
- **The public tasks ran with `--offline`** for Sahayak, which then has no web tool in its instructions.
- **Runs:** three of everything for Sahayak; two for the others, but one of OpenClaw. What took longer than 30 minutes counts as not solved: 12 of 138 for Sahayak, 5 of 92
  (OpenCode) to 19 of 92 (Hermes) for the others.
- **The computers differ.** GitHub gives out processors that read up to 2.5 times as fast as others, so take the
  times as rough. Each single result with its processor is in [results.csv](results.csv), which also
  has the eleven own jobs and Harness².
- **The measured version** of Sahayak is commit e493d26.
- **Some tasks it never solved:** four of the twelve exercises, in all three runs.
