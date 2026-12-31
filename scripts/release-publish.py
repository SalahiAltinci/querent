#!/usr/bin/env python3
"""Publishes the draft that the release workflow has made. See docs/releasing.md.

    python3 -I scripts/release-publish.py [version]

The version is the one of Cargo.toml on main, if it isn't given. It downloads the packages from the
draft, checks that the workflow has built them and that their SHA-256 sums are those of the draft,
writes them into lua/querent/release.lua, shows the difference, commits, pushes this commit as a
branch, and asks. After "yes" it publishes the draft with this commit as its target, which creates
the tag there, and moves main to it. It needs `git` and the GitHub command `gh`, signed in.

Whatever fails, run it again: it goes on from what it finds on GitHub. It doesn't touch the files
that you work on.
"""

import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile

TARGETS = [
    "aarch64-apple-darwin",
    "x86_64-apple-darwin",
    "aarch64-unknown-linux-musl",
    "x86_64-unknown-linux-musl",
]
PACKAGES = ["querent-%s.tar.gz" % target for target in TARGETS]
SUMS = "SHA256SUMS"
WORKFLOW = ".github/workflows/release.yml"
INSTALL_LINE = re.compile(r"(<!-- install-line -->\n).*?(<!-- /install-line -->)", re.DOTALL)
NOT_YET = re.compile(r"<!-- no-release-yet -->\n.*?<!-- /no-release-yet -->\n\n?", re.DOTALL)
FOLLOWING = """The `version` line keeps you on releases, each of which has its finished program.

```lua
vim.pack.add({
  { src = 'https://github.com/SalahiAltinci/querent', version = vim.version.range('*') },
})
```
"""


class Stop(Exception):
    pass


def run(command, cwd=None, check=True, shown=False):
    answer = subprocess.run(
        command,
        cwd=cwd,
        text=True,
        stdout=None if shown else subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    if check and answer.returncode != 0:
        raise Stop("`%s` failed: %s" % (" ".join(command), (answer.stderr or "").strip()))
    return answer


def output(command, cwd=None):
    return run(command, cwd).stdout.strip()


def read_sums(data):
    """The sums of the four packages, from exactly four lines as `sha256sum` writes them.

    What is in here ends up in a file of Lua code, so nothing else is let through."""
    try:
        text = data.decode("ascii")
    except UnicodeDecodeError:
        raise Stop("%s has something else than sums in it" % SUMS)
    if not text.endswith("\n"):
        raise Stop("%s is cut off" % SUMS)
    sums = {}
    for line in text[:-1].split("\n"):
        match = re.fullmatch(r"([0-9a-f]{64})  (\S+)", line)
        if not match or match.group(2) not in PACKAGES:
            raise Stop("%s has a line that is not the sum of a package: %r" % (SUMS, line[:100]))
        if match.group(2) in sums:
            raise Stop("%s names %s twice" % (SUMS, match.group(2)))
        sums[match.group(2)] = match.group(1)
    missing = [name for name in PACKAGES if name not in sums]
    if missing:
        raise Stop("%s has no sum for %s" % (SUMS, missing[0]))
    return sums


def release_lua(old, version, requests, sums):
    """The new release.lua, with the comment of the old one."""
    head = old[: old.index("return {")]
    lines = ["return {", "  version = '%s'," % version]
    lines.append("  --- `REQUESTS` in crates/protocol of that release.")
    lines.append("  requests = %d," % requests)
    lines.append("  --- By target, of the file `querent-<target>.tar.gz`.")
    lines.append("  sums = {")
    for target, name in zip(TARGETS, PACKAGES):
        lines.append("    ['%s'] = '%s'," % (target, sums[name]))
    lines += ["  },", "}"]
    return head + "\n".join(lines) + "\n"


def released_readme(text):
    """The README of a repository that has a release."""
    text = NOT_YET.sub("", text)
    return INSTALL_LINE.sub(lambda match: match.group(1) + FOLLOWING + match.group(2), text)


class GitHub:
    def __init__(self, root):
        self.root = root
        self.repo = output(["gh", "repo", "view", "--json", "nameWithOwner", "--jq", ".nameWithOwner"], root)

    def releases(self, tag):
        """The releases and drafts of a tag."""
        listed = output(
            [
                "gh", "api", "--paginate", "repos/%s/releases?per_page=100" % self.repo,
                "--jq", ".[] | {tag_name, draft, target_commitish, assets: [.assets[].name]}",
            ],
            self.root,
        )
        found = [json.loads(line) for line in listed.splitlines() if line]
        return [release for release in found if release["tag_name"] == tag]

    def download(self, tag, folder):
        run(["gh", "release", "download", tag, "--repo", self.repo, "--dir", folder], self.root)

    def verify(self, path, commit):
        """That the release workflow of this repository, on main, has built this file from this
        commit."""
        answer = run(
            [
                "gh", "attestation", "verify", path, "--repo", self.repo,
                "--signer-workflow", "%s/%s" % (self.repo, WORKFLOW),
                "--source-ref", "refs/heads/main", "--source-digest", commit,
                "--deny-self-hosted-runners",
            ],
            self.root,
            check=False,
        )
        if answer.returncode != 0:
            raise Stop(
                "GitHub can't say that the release workflow has built %s: %s\nDon't publish it. "
                "Delete the draft and run the workflow again."
                % (os.path.basename(path), answer.stderr.strip())
            )

    def publish(self, tag, commit):
        run(
            ["gh", "release", "edit", tag, "--repo", self.repo, "--target", commit, "--draft=false"],
            self.root,
        )


class Git:
    def __init__(self, root):
        self.root = root

    def __call__(self, *arguments, check=True):
        return run(["git"] + list(arguments), self.root, check)

    def commit_of(self, name):
        return self("rev-parse", "--verify", name + "^{commit}").stdout.strip()

    def show(self, commit, path):
        return self("show", "%s:%s" % (commit, path)).stdout

    def remote_tag(self, tag):
        listed = self("ls-remote", "origin", "refs/tags/" + tag).stdout.split()
        return listed[0] if listed else None

    def contains(self, branch, commit):
        return self("merge-base", "--is-ancestor", commit, branch, check=False).returncode == 0

    def fetch(self):
        self("fetch", "--quiet", "origin", "+refs/heads/main:refs/remotes/origin/main")

    def with_worktree(self, commit, work):
        """A worktree of its own, so that nothing changes what the user works on."""
        folder = tempfile.mkdtemp(prefix="querent-release-")
        try:
            self("worktree", "add", "--quiet", "--detach", folder, commit)
            try:
                return work(Git(folder))
            finally:
                self("worktree", "remove", "--force", folder, check=False)
        finally:
            shutil.rmtree(folder, ignore_errors=True)


def version_of(cargo_toml):
    match = re.search(r'^version = "([0-9]+\.[0-9]+\.[0-9]+)"$', cargo_toml, re.MULTILINE)
    if not match:
        raise Stop("Cargo.toml has no version such as 0.1.0")
    return match.group(1)


def release_commit(git, built, version, sums):
    """The commit on top of what was built that tells the plugin about the release."""
    client = git.show(built, "lua/querent/client.lua")
    requests = re.search(r"^M\.REQUESTS = ([0-9]+)$", client, re.MULTILINE)
    if not requests:
        raise Stop("lua/querent/client.lua has no number of requests")

    def write(tree):
        path = os.path.join(tree.root, "lua", "querent", "release.lua")
        with open(path, encoding="utf-8") as file:
            old = file.read()
        with open(path, "w", encoding="utf-8") as file:
            file.write(release_lua(old, version, int(requests.group(1)), sums))
        readme = os.path.join(tree.root, "README.md")
        with open(readme, encoding="utf-8") as file:
            text = file.read()
        with open(readme, "w", encoding="utf-8") as file:
            file.write(released_readme(text))
        tree("add", "--", "lua/querent/release.lua", "README.md")
        tree("commit", "--quiet", "--message", "Release v%s" % version)
        return tree.commit_of("HEAD")

    return git.with_worktree(built, write)


def move_main(git, tag, commit):
    """Brings the release commit to main, and tidies up. The release is published by now."""
    git.fetch()
    if not git.contains("origin/main", commit):
        if git.contains(commit, "origin/main"):
            pushed = commit
        else:

            def merge(tree):
                if tree("merge", "--no-edit", "--quiet", commit, check=False).returncode != 0:
                    raise Stop(
                        "%s is published, but main has moved and does not take the release commit "
                        "by itself. Run `git merge %s` on an up to date main, solve the conflicts, "
                        "and push." % (tag, tag)
                    )
                return tree.commit_of("HEAD")

            pushed = git.with_worktree("origin/main", merge)
        answer = git("push", "--quiet", "origin", "%s:refs/heads/main" % pushed, check=False)
        if answer.returncode != 0:
            raise Stop(
                "%s is published, but main could not be moved to it: %s\nRun this script again."
                % (tag, answer.stderr.strip())
            )
    git("push", "--quiet", "origin", "--delete", "release-" + tag, check=False)
    git.fetch()
    branch = git("symbolic-ref", "--short", "-q", "HEAD", check=False).stdout.strip()
    behind = branch == "main" and git("merge", "--ff-only", "--quiet", "origin/main", check=False).returncode != 0
    print("main has the release. Try `:Querent install` once.")
    if branch != "main" or behind:
        print("Your own main isn't updated: `git switch main`, then `git pull`.")


def publish(root, version):
    for program in ("git", "gh"):
        if not shutil.which(program):
            raise Stop("this needs the program `%s`" % program)
    git = Git(root)
    git.fetch()
    version = version or version_of(git.show("origin/main", "Cargo.toml"))
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", version):
        raise Stop("%r is not a version such as 0.1.0" % version)
    tag = "v" + version
    github = GitHub(root)
    found = github.releases(tag)
    if len(found) > 1:
        raise Stop(
            "there are %d releases or drafts for %s. Delete them all on GitHub and run the workflow "
            "again." % (len(found), tag)
        )
    if not found:
        raise Stop("there is no draft for %s. Run the workflow `release` on GitHub first." % tag)
    release = found[0]

    if not release["draft"]:
        commit = git.remote_tag(tag)
        if not commit:
            raise Stop("%s is published, but there is no tag of that name" % tag)
        git("fetch", "--quiet", "origin", "refs/tags/" + tag)
        print("%s is published already." % tag)
        return move_main(git, tag, commit)

    built = release["target_commitish"]
    if not re.fullmatch(r"[0-9a-f]{40}", built):
        raise Stop("the draft does not name the commit that was built. Delete it and run the workflow again.")
    if git.remote_tag(tag):
        raise Stop("there is a tag %s already, while the release is a draft" % tag)
    main = git.commit_of("origin/main")
    if main != built:
        raise Stop(
            "main has moved since the draft was built (built %s, main is %s). Delete the draft and "
            "run the workflow again." % (built[:12], main[:12])
        )
    if version_of(git.show(built, "Cargo.toml")) != version:
        raise Stop("Cargo.toml of the built commit has another version than %s" % version)
    if sorted(release["assets"]) != sorted(PACKAGES + [SUMS]):
        raise Stop("the draft should have the four packages and %s, and has: %s" % (SUMS, ", ".join(release["assets"])))

    with tempfile.TemporaryDirectory(prefix="querent-packages-") as folder:
        print("Downloading the packages of the draft ...")
        github.download(tag, folder)
        with open(os.path.join(folder, SUMS), "rb") as file:
            listed = read_sums(file.read())
        for name in PACKAGES:
            path = os.path.join(folder, name)
            github.verify(path, built)
            with open(path, "rb") as file:
                digest = hashlib.sha256(file.read()).hexdigest()
            if digest != listed[name]:
                raise Stop(
                    "%s of the draft has another sum than %s says. Don't publish it. Delete the "
                    "draft and run the workflow again." % (name, SUMS)
                )
            print("  %s  %s" % (digest, name))

    commit = release_commit(git, built, version, listed)
    print(git("show", "--stat", "--patch", commit).stdout)
    git("push", "--quiet", "--force", "origin", "%s:refs/heads/release-%s" % (commit, tag))
    print("The commit above is on GitHub as the branch release-%s. Nothing is published yet." % tag)
    print("Publishing %s can't be taken back: the tag and the files stay." % tag)
    try:
        answer = input("Type yes to publish it: ")
    except EOFError:
        answer = ""
    if answer.strip() != "yes":
        print("Not published. Run this again when you want to.")
        return 1

    git.fetch()
    if git.commit_of("origin/main") != built:
        raise Stop("main has moved while you were looking. Delete the draft and run the workflow again.")
    github.publish(tag, commit)
    if git.remote_tag(tag) != commit:
        raise Stop(
            "%s is published, but its tag is not on the release commit %s. Don't run anything "
            "else: look at the release and the tag on GitHub." % (tag, commit)
        )
    print("%s is published." % tag)
    return move_main(git, tag, commit)


def main(arguments):
    if len(arguments) > 1 or (arguments and arguments[0].startswith("-")):
        print(__doc__)
        return 2
    root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    try:
        return publish(root, arguments[0].lstrip("v") if arguments else None)
    except Stop as problem:
        print("Stopped: %s" % problem, file=sys.stderr)
        return 1
    except KeyboardInterrupt:
        print("\nStopped. Run this again to see how far it got and to go on.", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
