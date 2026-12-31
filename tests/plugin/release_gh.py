#!/usr/bin/env python3
"""Stands in for `gh` in the tests of scripts/release-publish.py. What "GitHub" has is in the folder
that FAKE_GITHUB names: github.json, the files of the release in `assets`, and the repository in
`origin.git`."""

import json
import os
import shutil
import subprocess
import sys

folder = os.environ["FAKE_GITHUB"]
assets = os.path.join(folder, "assets")
with open(os.path.join(folder, "github.json")) as file:
    state = json.load(file)
arguments = sys.argv[1:]


def git(*more, stdin=None):
    command = ["git", "-C", os.path.join(folder, "origin.git")] + list(more)
    return subprocess.run(command, check=True, text=True, input=stdin, stdout=subprocess.PIPE).stdout.strip()


def option(name):
    return arguments[arguments.index(name) + 1]


def save():
    with open(os.path.join(folder, "github.json"), "w") as file:
        json.dump(state, file)


def fail(message):
    print(message, file=sys.stderr)
    sys.exit(1)


if arguments[:2] == ["repo", "view"]:
    print("someone/querent")
elif arguments[:1] == ["api"]:
    for release in state["releases"]:
        print(json.dumps(dict(release, assets=sorted(os.listdir(assets)))))
elif arguments[:2] == ["release", "download"]:
    for name in os.listdir(assets):
        shutil.copy(os.path.join(assets, name), option("--dir"))
elif arguments[:2] == ["attestation", "verify"]:
    expected = [
        "--repo", "someone/querent",
        "--signer-workflow", "someone/querent/.github/workflows/release.yml",
        "--source-ref", "refs/heads/main",
        "--source-digest", state["releases"][0]["target_commitish"],
        "--deny-self-hosted-runners",
    ]
    if arguments[3:] != expected:
        fail("not what was expected: %s" % arguments[3:])
    if os.path.basename(arguments[2]) == state.get("unattested"):
        fail("no attestation found")
elif arguments[:2] == ["release", "edit"]:
    if state.get("edit_fails"):
        fail("HTTP 502")
    if "--draft=false" not in arguments:
        fail("not what was expected")
    release = state["releases"][0]
    release["draft"] = False
    release["target_commitish"] = option("--target")
    git("update-ref", "refs/tags/" + arguments[2], option("--target"))
    if state.get("main_moves"):
        blob = git("hash-object", "-w", "--stdin", stdin="something else")
        entries = git("ls-tree", "main") + "\n100644 blob %s\telsewhere\n" % blob
        tree = git("mktree", stdin=entries)
        commit = git("commit-tree", tree, "-p", "main", "-m", "Elsewhere")
        git("update-ref", "refs/heads/main", commit)
    save()
else:
    fail("the stand-in does not know: %s" % arguments)
