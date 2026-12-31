# Releasing Querent

A release is the four programs on GitHub and the commit of the plugin that knows their SHA-256 sums. The tag `v0.1.0` is made last, on that commit, so that whoever installs the tag gets the matching program. Nothing is public until step 8.

You need the right to write to the repository, `git`, and GitHub's command [`gh`](https://cli.github.com), signed in with `gh auth login`.

## Once, before the first release

On github.com, in the repository and your account:

1. Turn on two-factor login for your account, best with a passkey.
2. **Settings → Rules → Rulesets:** a rule for tags `v*`, so that only you can create, change or delete them. A rule for `main`: no force push and no deletion, and changes by others only through a pull request with a green `check`. Put yourself on the list of those who may bypass it, or step 8 can't move `main`.
3. **Settings → Actions → General:** workflow permissions "Read repository contents"; Actions may not create or approve pull requests; approval needed for workflows of all outside contributors; only actions made by GitHub, pinned to a full commit.
4. **Settings → General → Releases:** turn on immutable releases.
5. **Settings → Security:** private vulnerability reporting, Dependabot alerts, secret scanning with push protection.

## Each release

1. On `main`, set `version` in `Cargo.toml`, such as `0.2.0`. For the first release it is `0.1.0` already.
2. Run `cargo build`, which writes the version into `Cargo.lock`. The release is built with `--locked` and fails without this.
3. Run `scripts/check.sh`, commit `Cargo.toml` and `Cargo.lock`, and push `main`.
4. On GitHub, open **Actions** and wait until `check` is green.
5. There, choose the workflow `release`, then **Run workflow**, on `main`. It takes a while.
6. Under **Releases** there is now a draft `v<version>` with four packages and `SHA256SUMS`. If there are two drafts, delete both and go back to step 5. Don't publish it by hand.
7. Don't push anything to `main` until step 8 is done. In your copy of the repository run `python3 -I scripts/release-publish.py`. It checks the packages, shows the commit that it has made, and asks.
8. Read the difference: the version, the four sums, and in the first release the lines of the README. Type `yes`. It publishes the draft, which creates the tag, and moves `main` to it. **This can't be taken back.**
9. In a Neovim, update the plugin and run `:Querent install` once.

## When something fails

- **The workflow fails:** no draft exists, or delete the one there is. Fix the cause, push, and run it again.
- **The script stops before the question,** or you answer something else than `yes`: nothing is public. Run it again. If it says that `main` has moved or that GitHub can't say that the workflow has built a package, delete the draft and start at step 4.
- **It fails after `yes`:** run it again. It sees what is done already and goes on.
- **A release is wrong:** don't change its files. Release the next version.

Publishing may leave a branch `release-v<version>` behind if you stop in between. The next run removes it, or you can delete it.
