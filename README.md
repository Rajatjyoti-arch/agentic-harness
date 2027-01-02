# Sahayak (सहायक)

**An AI agent for your terminal that shows proof of what it did.** One 6 MB program, about 8 MB of RAM, no Node
and no Python. Use your own API key (Claude, GPT, Gemini, DeepSeek, Grok, Mistral, Groq, OpenRouter) or a
model on your own computer.

![Sahayak fixes a failing test, then adds up a column of a CSV file](sahayak/docs/demo.gif)

A real session with `qwen3.5:4b` on a processor without a graphics card. Waiting is played twelve times faster. In the second
question the small model first adds up all rows. Sahayak notices that only Pune was asked for, and the model
puts it right.

## What it does

- **Every answer is checked against what really ran.** Each action gets a receipt that the model can't write to.
  Plain code then compares the answer with them, and you see a warning if something doesn't fit.
- **You can take everything back.** `/undo` also brings back files that a command deleted.
- **Commands run in a sandbox**, and those that only look can't change anything.
- **It has its own browser, several agents at once, MCP servers and skills**, and it learns what you repeat.
- **It links to your services.** `sahayak link` knows GitHub, Gmail, Notion, Obsidian, Blender and some twenty others,
  and takes any MCP server or web API.
- **You can speak to it**, in 75 languages and without the cloud, and reach it from your phone through Telegram.
- **It works in your editor** through the Agent Client Protocol: `sahayak acp`.

## Install on Arch Linux

```bash
sudo pacman -S --needed base-devel git rust bubblewrap chromium
git clone https://github.com/Rajatjyoti-arch/agentic-harness.git
cd agentic-harness/sahayak/packaging
makepkg -si
sahayak connect
```

`sahayak connect` asks for your provider and key, or finds the model on your computer. Everything else is in the
**[guide](sahayak/README.md)**.

## Where it stands

It is young. It is tested on Arch Linux and compiled for Windows with every push. The connections to paid providers
follow their documentation and are tested against servers that answer the same way, but not yet with a real paid key.
There is no independent benchmark yet that compares it with other agents.

## In this repository

| | |
|---|---|
| [sahayak/](sahayak/README.md) | the agent, with its [design](sahayak/DESIGN.md) |
| [docs/REPAIR_LIBRARY.md](docs/REPAIR_LIBRARY.md) | the first version: a library that tests whether a local model can repair code |

MIT or Apache-2.0, as you like.
