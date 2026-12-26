"""Turns programming exercises into jobs: exercism.py NAME... > jobs.json

Exercism's Python track (https://github.com/exercism/python, MIT) has exercises with instructions, an
unfinished solution and tests. A harness has solved one if the original tests pass.

NAME is one of them, such as leap. A number stands for all exercises up to that level.
"""

import json
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

SOURCE = Path(__file__).resolve().parent / ".rivals/exercism/repo"


def files(name):
    """The names of what the user finishes and of the tests."""
    parts = json.loads((SOURCE / f"exercises/practice/{name}/.meta/config.json").read_text())["files"]
    return parts["solution"], [Path(t).stem for t in parts["test"]]


def start(name, folder):
    source = SOURCE / f"exercises/practice/{name}"
    for p in source.iterdir():
        if p.is_file():
            shutil.copy(p, folder)
    texts = [source / ".docs" / f for f in ("introduction.md", "instructions.md", "instructions.append.md")]
    (Path(folder) / "instructions.md").write_text("\n".join(t.read_text() for t in texts if t.exists()))


def passes(name, solution):
    """Tries the solution with the original tests, whatever has become of those in the folder."""
    with tempfile.TemporaryDirectory() as place:
        start(name, place)
        for f, text in solution.items():
            (Path(place) / f).write_text(text)
        test = [sys.executable, "-m", "unittest", *files(name)[1]]
        try:
            return subprocess.run(test, cwd=place, capture_output=True, timeout=60).returncode == 0
        except subprocess.TimeoutExpired:
            return False


def example(name):
    return {files(name)[0][0]: (SOURCE / f"exercises/practice/{name}/.meta/example.py").read_text()}


if __name__ == "__main__":
    if sys.argv[1] == "start":
        start(sys.argv[2], os.getcwd())
    elif sys.argv[1] == "check":
        there = [f for f in files(sys.argv[2])[0] if Path(f).exists()]
        sys.exit(not passes(sys.argv[2], {f: Path(f).read_text() for f in there}))
    else:
        known = json.loads((SOURCE / "config.json").read_text())["exercises"]["practice"]
        level = {e["slug"]: e["difficulty"] for e in known if e.get("status") != "deprecated"}
        names = [n for a in sys.argv[1:] for n in ([a] if a in level else sorted(n for n in level if level[n] <= int(a)))]
        me, jobs = f"'{sys.executable}' '{Path(__file__).resolve()}'", []
        for n in names:
            # Nothing can be checked with tests that pass without a solution, or that fail with the right one.
            if passes(n, {}) or not passes(n, example(n)):
                print("can't be checked here:", n, file=sys.stderr)
                continue
            solution, tests = files(n)
            ask = f"Read instructions.md and finish {' and '.join(solution)} so that the tests pass. They run with: python3 -m unittest {' '.join(tests)}"
            jobs.append({"name": n, "ask": ask, "setup": f"{me} start {n}", "check": f"{me} check {n}"})
        json.dump(jobs, sys.stdout, indent=1)
