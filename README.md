# Lightweight Agentic Harness

**[Sahayak](sahayak/README.md)** is the complete agent for your own computer: one 5 MB program with
its own browser, agent swarm, MCP support and learning, made for small local models on ordinary
laptops. The library described below is the first version of the idea.

[![Sahayak fixes a failing test and adds up a column of a CSV file](sahayak/docs/demo.gif)](sahayak/README.md)

With the same 4B model on the same kind of computer it solved 54 % of 35 public tasks. The next best of eight
other harnesses solved 40 %. [The table, and what to know about it](sahayak/README.md#results)

A Rust runtime for testing whether a local coding model can repair a failing implementation under a fixed verifier. Ollama supplies model responses. The harness handles tool calls, command authorization, sandboxed execution and bounded repair attempts.

## How a repair is verified

```mermaid
flowchart LR
    Tests["Failing Rust tests"] --> Model["Local model through Ollama"]
    Model --> Tools["Typed file tools and command policy"]
    Tools --> Patch["Edit source files"]
    Patch --> Verify["Run the original tests in Bubblewrap"]
    Verify -->|"Diagnostics when tests fail"| Model
    Verify -->|"Tests pass"| Diff["Report the change and test hash"]
```

The demo starts with a broken Cargo fixture and records that its original tests fail. The model can edit `src/`. The harness reruns the existing tests, checks the test output and compares the test-file hash before and after the repair. A run doesn't end as done while they fail. When the agent has ended, the tests run once more without it, and only that decides between `REPAIRED` and `NOT REPAIRED`.

The model is told that the tests fail and what they print, nothing about the solution. These runs are saved with every message, tool call and the resulting diff:

| Model | Repaired | Traces |
|---|---|---|
| `qwen3:4b-instruct`, December 2026 | 3 of 3 | [1](docs/traces/live_qwen3_4b_instruct_run1.txt) · [2](docs/traces/live_qwen3_4b_instruct_run2.txt) · [3](docs/traces/live_qwen3_4b_instruct_run3.txt) |
| `Qwen3-4B-Instruct-2507-Abliterated`, November 2026 | 1 of 3 | [1](docs/traces/live_qwen3_4b_run1.txt) · [2](docs/traces/live_qwen3_4b_run2.txt), out of turns · [3](docs/traces/live_qwen3_4b_run3.txt), the model took too long |

Both use the same broken function, an addition that should be a subtraction. That shows that the loop works, not how much these models can repair.

## Run locally

Use Linux with a Rust toolchain that supports edition 2024. The live demo also needs Bubblewrap, a running Ollama server on port `11434`, and an installed model that supports tool calling. Rust has to be installed for the whole system, as with `pacman -S rust`: the sandbox hides your home folder, and with it a toolchain from rustup. The tests need no Ollama. They [run on Arch Linux](.github/workflows/library.yml) with every push.

```bash
git clone https://github.com/Rajatjyoti-arch/agentic-harness.git
cd agentic-harness
cargo test --locked
```

To run one live repair, set `MODEL` to an installed model name from `ollama list`.

```bash
MODEL='your-installed-tool-calling-model'
cargo run --locked --bin live_repair -- --model "$MODEL" --runs 1
```

Each run gets a new copy of the broken crate in the temporary folder and writes its trace to `docs/traces/`, named after the model. The exit code is 0 only if every run was repaired.

## Execution boundaries

- File tools enforce workspace paths and restrict edits to `src/`, which includes unit tests that are in there. The default command policy limits execution to approved Cargo and Rust compiler commands.
- Bubblewrap gives test commands a read-only workspace with writable source, an isolated network namespace and an empty home mount. The default policy denies command execution when Bubblewrap is unavailable.
- Timeouts and cancellation terminate the command process group. The verification loop limits repair retries.

The live evidence covers a small, dependency-free Rust fixture. Larger projects need a plan for offline dependencies and resource limits. The threat model covers those prerequisites and the limits of verifying tests from process output. [Threat model](docs/THREAT_MODEL.md)

The repair loop handles tool calls and test feedback. The policy and runner implement the command and execution boundaries. [Repair loop](src/loop.rs) · [Policy](src/policy.rs) · [Runner](src/exec.rs) · [Integration tests](tests/harness_tests.rs)
