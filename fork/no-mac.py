#!/usr/bin/env python3
"""Starts an app build again when GitHub had no free Mac for it (.github/workflows/fork-build-again.yml).

    python3 -I fork/no-mac.py <run id>

GitHub gives a build up when it finds no Mac within 15 minutes. That run failed and its job never had a machine: no
runner, no step. Such a run is started again after ten minutes, at most MAX_TRIES tries in all, and only while it builds
the newest commit of `custom`. A build that ran and failed is left alone (the code or the script needs a look), and so
is one somebody cancelled.
"""

import json
import os
import subprocess
import sys
import time

MAX_TRIES = 5  # the first try and four more
PAUSE = 600  # seconds before the next try
LOOK = 60  # seconds between two looks at a run that waits for a Mac
REPO = os.environ["GITHUB_REPOSITORY"]


def api(path, *more):
    out = subprocess.run(["gh", "api", f"repos/{REPO}/{path}", *more], capture_output=True, text=True, check=False)
    if out.returncode != 0:
        sys.exit(f"::error::{path}: {out.stderr.strip()}")
    return json.loads(out.stdout or "{}")


def verdict(run, jobs, newest):
    """'' to start the run again, else the reason not to."""
    if run["conclusion"] != "failure":
        return f"it ended with {run['conclusion']}"
    if not jobs or any(j.get("runner_id") or j.get("steps") for j in jobs):
        return "it ran and failed; read its log"
    if run["head_sha"] != newest:
        return "custom has a newer commit, which has a build of its own"
    if run["run_attempt"] >= MAX_TRIES:
        return f"no Mac was free {MAX_TRIES} times; start it by hand later (Actions, Fork build, Re-run)"
    return ""


def look(run_id):
    return api(f"actions/runs/{run_id}"), api(f"actions/runs/{run_id}/jobs")["jobs"]


def main(run_id):
    while True:
        why = verdict(*look(run_id), api("commits/custom")["sha"])
        if not why:
            print(f"no Mac was free; the next try is in {PAUSE // 60} minutes", flush=True)
            time.sleep(PAUSE)
            why = verdict(*look(run_id), api("commits/custom")["sha"])
        if why:
            print(f"not started again: {why}")
            return
        api(f"actions/runs/{run_id}/rerun", "-X", "POST")
        print("started again", flush=True)
        time.sleep(LOOK)
        while (now := look(run_id))[0]["status"] != "completed":
            if any(j.get("runner_id") for j in now[1]):
                print("it has a Mac now")
                return
            time.sleep(LOOK)


if __name__ == "__main__":
    main(sys.argv[1])
