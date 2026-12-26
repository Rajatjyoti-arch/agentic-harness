"""Runs Google's Harness² on one job of `sahayak bench`, through its own adapter interface.

This is its smallest setting: k=1, "parallel" mode, OpenCode as the agent. OpenCode does the job,
two sessions each write it better instructions, both are tried, a third session combines them, the
result is tried, and a last session notes what was learned. The notes stay for the next jobs, as
the method wants it. Answer and files are those of the run that it selects.
"""

import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

from harness2 import config
from harness2.benchmarks.jobbench import OC_BASE_HARNESS, render_opencode_tree
from harness2.core.library import Library
from harness2.core.proposer import Proposer, _opencode_stdout
from harness2.core.schedule import run_task
from harness2.core.spec import BenchPrompts, BenchSpec, ChannelSpec
from harness2.substrate.opencode import OpencodeSubstrate, render_events

JOB = Path.cwd()


class Jobs:
    def __init__(self, start: Path):
        self.start = start
        self.substrate = OpencodeSubstrate()
        channel = ChannelSpec("opencode", config.IMPROVER_MODEL)
        self.spec = BenchSpec(
            name="jobs",
            runs_root=config.RUNS,
            install_mode="workspace_agents_md",
            prompts=BenchPrompts(
                work="Small everyday jobs on a Linux computer: finding things in files, changing files, "
                "and looking at ports, programs and web pages. The user reads one short answer."
            ),
            channels={"proposer": channel, "selector": channel},
        )

    def tasks(self, split="all"):
        return [JOB.name]

    def domain_of(self, task_id):
        return "linux"

    def task_prompt(self, task_id):
        return os.environ["PROMPT"]

    def task_files(self, task_id):
        return self.start

    def base_harness(self):
        return OC_BASE_HARNESS

    def validate_tree(self, tree):
        pass

    def execute(self, task_id, harness_dir, run_id, *, timeout=None):
        run = self.spec.runs_root / "tries" / run_id
        shutil.copytree(self.start, run / "work")
        install = self.substrate.materialise(harness_dir or self.base_harness(), self.spec, {})
        try:
            render_opencode_tree(install.staging_dir, run / "harness", {})
        finally:
            shutil.rmtree(install.staging_dir, ignore_errors=True)
        shutil.copytree(run / "harness", run / "work", dirs_exist_ok=True)
        argv = self.substrate.run_argv(self.task_prompt(task_id), run / "work", config.SOLVER_MODEL_OC)
        env = self.substrate.run_env(os.environ, run / "work")
        with open(run / "events.jsonl", "w") as out:
            subprocess.run(argv, cwd=run / "work", env=env, stdin=subprocess.DEVNULL, stdout=out, stderr=sys.stderr)
        # Its own instructions are no part of the result.
        for p in (run / "harness").iterdir():
            given = run / "work" / p.name
            shutil.rmtree(given, ignore_errors=True) if given.is_dir() else given.unlink(missing_ok=True)
        return run

    def deliverable_text(self, run):
        return _opencode_stdout((run / "events.jsonl").read_text())[0]

    def delivered(self, run):
        return bool(self.deliverable_text(run))

    def trajectory(self, run, *, obs_trunc):
        return render_events(run / "events.jsonl", obs_trunc=obs_trunc, max_chars=8_000_000)


def main():
    with tempfile.TemporaryDirectory() as tmp:
        start = Path(tmp) / "start"
        shutil.copytree(JOB, start)
        adapter = Jobs(start)
        runs = adapter.spec.runs_root
        prop = Proposer(adapter.spec.channels["proposer"], audit_dir=runs / "audit")
        notes = Library(root=runs / "library", domain="linux", surface=adapter.substrate.surface())
        task = f"{JOB.name}-{os.getpid()}"
        done = run_task(task, 1, adapter=adapter, prop=prop, runs_root=runs, modes=("agg",), library=notes)
        print("\n".join(done.errors), file=sys.stderr)
        chosen = done.selections.get("agg", {}).get("chosen_run_dir")
        if not chosen:
            sys.exit(1)
        work = Path(chosen) / "work"
        for p in sorted((p.relative_to(start) for p in start.rglob("*")), reverse=True):
            if not (work / p).exists():
                (JOB / p).rmdir() if (JOB / p).is_dir() else (JOB / p).unlink()
        shutil.copytree(work, JOB, dirs_exist_ok=True)
        print(adapter.deliverable_text(Path(chosen)))


if __name__ == "__main__":
    main()
