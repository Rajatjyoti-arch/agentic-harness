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
computers. [`results.csv`](results.csv) has every single result of the table in the
[README](../README.md#results). [`round.json`](round.json) says who gets which jobs. It starts by hand, or when that file
changes.
