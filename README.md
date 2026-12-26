# Lightweight Agentic Harness

**[Sahayak](sahayak/README.md)** is the complete agent for your own computer: one 4 MB program with
its own browser, agent swarm, MCP support and learning, made for small local models on ordinary
laptops. The library described below is the first version of the idea.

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

The demo starts with a broken Cargo fixture and records that its original tests fail. The model can edit `src/`. The harness reruns the existing tests, checks the test output and compares the test-file hash before and after the repair.

A saved Qwen3-4B run changed an incorrect addition to subtraction and passed all four existing tests. The trace includes the original failure, the tool calls and the resulting diff. [Recorded repair](docs/traces/live_qwen3_4b_run1.txt)

## Run locally

Use Linux with a Rust toolchain that supports edition 2024. The live demo also needs Bubblewrap, a running Ollama server on port `11434`, and an installed model that supports tool calling. The harness passed 35 integration tests in a fresh checkout without an Ollama model.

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

The executable recreates its fixture under `/tmp/live_qwen3_4b_run_1` and writes a trace under `docs/traces/`. Run the demo in a disposable checkout if you want to preserve the checked-in trace.

## Execution boundaries

- File tools enforce workspace paths and restrict edits to `src/`. The default command policy limits execution to approved Cargo and Rust compiler commands.
- Bubblewrap gives test commands a read-only workspace with writable source, an isolated network namespace and an empty home mount. The default policy denies command execution when Bubblewrap is unavailable.
- Timeouts and cancellation terminate the command process group. The verification loop limits repair retries.

The live evidence covers a small, dependency-free Rust fixture. Larger projects need a plan for offline dependencies and resource limits. The threat model covers those prerequisites and the limits of verifying tests from process output. [Threat model](docs/THREAT_MODEL.md)

The repair loop handles tool calls and test feedback. The policy and runner implement the command and execution boundaries. [Repair loop](src/loop.rs) · [Policy](src/policy.rs) · [Runner](src/exec.rs) · [Integration tests](tests/harness_tests.rs)
