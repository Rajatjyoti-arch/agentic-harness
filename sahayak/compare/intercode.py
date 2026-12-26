"""Turns tasks of a public benchmark into jobs: intercode.py NUMBER... > jobs.json

InterCode-Bash (https://github.com/princeton-nlp/intercode, MIT) has requests in people's own words,
each with a right solution and a small file system to try it on. Here a harness has solved one if
the files are afterwards as the solution leaves them, and the answer has every word that the solution
prints. If that includes names of files, all of it has to come after any other file is named. The
last part is enough for a path, 7.67 for 7.66667, "none" for 0.

NUMBER is a file system and a task in it, such as 2-17. "2 3" stands for every task of those two that
can be checked: its solution works, gives the same result a minute later, in another folder and with
files that are an hour older, because a slow harness needs that long, and doesn't print folders if
the request is about files. The folders /testbed, /system and /workspace must exist and be yours.
They are emptied!
"""

import hashlib
import json
import os
import re
import subprocess
import sys
import time
from pathlib import Path

SOURCE = Path(__file__).resolve().parent / ".rivals/intercode/repo"
PLACES = {"1": Path("/testbed"), "2": Path("/system"), "3": Path("/workspace")}


def tasks(fs):
    return json.loads((SOURCE / f"data/nl2bash/nl2bash_fs_{fs}.json").read_text())


def task(number):
    fs, n = number.split("-")
    return PLACES[fs], tasks(fs)[int(n)]


def start(number):
    """Sets up the files, and nothing else: hidden ones left by a harness go too."""
    fs = number[0]
    # The last task may have been to take permissions away.
    subprocess.run(["chmod", "-R", "u+rwX", PLACES[fs]], check=True)
    subprocess.run(["find", PLACES[fs], "-mindepth", "1", "-delete"], check=True)
    PLACES[fs].chmod(0o755)
    script = SOURCE / f"docker/bash_scripts/setup_nl2b_fs_{fs}.sh"
    subprocess.run(["bash", script], cwd="/", stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


def files(place):
    found = {}
    for p in sorted(place.rglob("*")):
        # Archives hold the time when they were made.
        plain = not p.is_dir() and p.suffix not in (".gz", ".tar") and os.access(p, os.R_OK)
        what = os.readlink(p) if p.is_symlink() else hashlib.sha256(p.read_bytes()).hexdigest() if plain else ""
        found[str(p)] = [oct(p.lstat().st_mode), what]
    return found


def solve(number, folder=None, older=0):
    """What the right solution prints and leaves, in a sandbox: it is a stranger's command."""
    place, t = task(number)
    start(number)
    before = files(place)
    for p in before if older else []:
        when = os.lstat(p).st_mtime - older
        os.utime(p, (when, when), follow_symlinks=False)
    box = ["bwrap", "--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc", "--tmpfs", "/tmp"]
    box += ["--bind", place, place, "--unshare-all", "--die-with-parent", "--chdir", folder or place]
    try:
        r = subprocess.run([*box, "bash", "-c", t["gold"]], capture_output=True, text=True, errors="replace", timeout=20)
    except subprocess.TimeoutExpired:
        return None
    lines, after = r.stdout.splitlines(), files(place)
    if r.returncode or len(lines) > 12 or not lines and after == before or not all(c.isprintable() or c == "\t" for c in "".join(lines)):
        return None
    about_files = "file" in t["query"] and not re.search(r"files?( and |/| or )(director|folder)", t["query"])
    if about_files and any(Path(w).is_absolute() and Path(w).is_dir() for line in lines for w in line.split()):
        return None
    return {"lines": lines, "files": after, "before": before}


def ends(answer, word):
    """Where a word ends in the answer, every time."""
    return [m.end() for m in re.finditer(rf"(?<!\w){re.escape(word)}(?!\w)", answer, re.IGNORECASE)]


def says(answer, word):
    if word == "0" and re.search(r"\b(no|none|zero)\b", answer, re.IGNORECASE):
        return True
    if re.fullmatch(r"\d+\.\d+", word):
        return any(round(float(word), len(n.split(".")[1])) == float(n) for n in re.findall(r"\d+\.\d+", answer))
    return ends(answer, word)


def right_answer(answer, lines, before, asked):
    # wc adds a total to every list.
    if not re.search("total|sum", asked, re.IGNORECASE):
        lines = [line for line in lines if not re.fullmatch(r"\s*\d+ total", line)]
    words = [w.rstrip("/.").rsplit("/", 1)[-1] for line in lines for w in re.findall(r"[\w./%-]+", line)]
    words = [w for w in words if w.strip("-") and w != "total"]
    names = {Path(p).name for p in before if "." in Path(p).name}
    if names & set(words):
        # Some harnesses tell what they look at on the way. What counts comes after that.
        known = " ".join([*words, asked])
        answer = answer[max([0, *(end for n in names if n not in known for end in ends(answer, n))]) :]
    return all(says(answer, w) for w in words)


def solved(number, answer):
    place, t = task(number)
    now, right = files(place), solve(number)
    # Some harnesses leave a hidden folder of their own.
    now = {p: v for p, v in now.items() if p in right["before"] or p[len(str(place)) + 1] != "."}
    return now == right["files"] and right_answer(answer, right["lines"], right["before"], t["query"])


if __name__ == "__main__":
    if sys.argv[1] == "start":
        start(sys.argv[2])
    elif sys.argv[1] == "check":
        sys.exit(not solved(sys.argv[2], os.environ["ANSWER"]))
    else:
        wanted = [n for a in sys.argv[1:] for n in ([a] if "-" in a else [f"{a}-{i}" for i in range(len(tasks(a)))])]
        first = {n: solve(n, "/") for n in wanted}
        time.sleep(61)
        # The time of the last change of a file's name or permissions can't be set.
        good = [n for n in wanted if first[n] and first[n] == solve(n, older=3600) and "-cmin" not in task(n)[1]["gold"]]
        print("can't be checked here:", *[n for n in wanted if n not in good], file=sys.stderr)
        me, jobs = f"'{sys.executable}' '{Path(__file__).resolve()}'", []
        for n in good:
            place, t = task(n)
            jobs.append({"name": n, "ask": t["query"], "dir": str(place), "setup": f"{me} start {n}", "check": f"{me} check {n}"})
        json.dump(jobs, sys.stdout, indent=1)
