# Releasing Querent

**Never press *Publish release* on GitHub. Only the script publishes.** A release that somebody has published by hand has its tag on a commit without the SHA-256 sums, so no plugin can install it. That version is lost, and the next one has to be released.

A release is the four programs on GitHub and the commit of the plugin that knows their sums. The tag `v0.1.0` is made last, on that commit, so that whoever installs the tag gets the matching program. Nothing is released until you type `yes` in step 8. Some things can be seen before: the build artifacts, for anybody who is signed in to GitHub, the attestation of what was built, and, once the script has asked, the branch `release-v<version>`.

You need the right to write to the repository, `git`, and GitHub's command [`gh`](https://cli.github.com), signed in with `gh auth login`.

## Once, before the first release

On github.com, in the repository and your account:

1. Turn on two-factor login for your account, best with a passkey.
2. **Settings → Rules → Rulesets**, two rules. In **both**, put yourself on the bypass list with "Always allow".
   - For tags `v*`: restrict creating, changing and deleting. Without your bypass, GitHub refuses the tag in step 8.
   - For `main`: no force push and no deletion, require a pull request, and require the status checks `linux` and `macos`. These are the names of the jobs; `check` is only the name of the workflow, and a rule that waits for `check` blocks every pull request. GitHub offers the names after the checks have run once. Without your bypass, step 8 can't move `main`.
3. **Settings → Actions → General:** workflow permissions "Read repository contents"; Actions may not create or approve pull requests; approval needed for workflows of all outside contributors; only actions made by GitHub, pinned to a full commit.
4. **Settings → General → Releases:** turn on immutable releases.
5. **Settings → Security:** private vulnerability reporting, Dependabot alerts, secret scanning with push protection.

## Each release

For the first release, `0.1.0`, skip steps 1 to 3: nothing changes.

1. On `main`, set `version` in `Cargo.toml`, such as `0.2.0`.
2. Run `cargo build`, which writes the version into `Cargo.lock`. The release is built with `--locked` and fails without this.
3. Run `scripts/check.sh`, commit `Cargo.toml` and `Cargo.lock`, and push `main`.
4. On GitHub, open **Actions** and wait until `check` is green.
5. There, choose the workflow `release`, then **Run workflow**, on `main`. It takes a while.
6. Under **Releases** there is now a draft named `v<version>: don't publish by hand, see docs/releasing.md`, with four packages and `SHA256SUMS`. If there are two drafts, delete both and go back to step 5. **Don't press *Publish release*.**
7. Don't push anything to `main` until step 8 is done. In your copy of the repository run these, and look at what they say:

   | Command | What you should see |
   |---|---|
   | `git switch main` | `Switched to branch 'main'`, or `Already on 'main'` |
   | `git pull` | `Already up to date.`, or the commits that you were missing |
   | `gh auth status` | `Logged in to github.com` with your account |

   Then run `python3 -I scripts/release-publish.py`. It checks the packages, shows the commit that it has made, and asks.
8. Read the difference before you answer. A good one changes exactly these, and nothing else:
   - `lua/querent/release.lua`: the `version` that you release, the number `requests`, and four lines of sums, one for each of the four targets.
   - `README.md`, in the first release only: the line of `vim.pack.add` gets a `version`, and the note "There is no release yet" goes.

   If anything else is there, don't type `yes`. Otherwise type `yes`. It publishes the draft, which creates the tag, and moves `main` to it. **This can't be taken back.**
9. In a Neovim, update the plugin and run `:Querent install` once.

## When something fails

- **The workflow fails:** no draft exists, or delete the one there is. Fix the cause, push, and run it again.
- **The script stops before the question,** or you answer something else than `yes`: nothing is released. Run it again. If it says that `main` or the draft has changed, or that a package isn't what the workflow has built, delete the draft and start at step 4.
- **GitHub refuses the tag** (`gh release edit` fails): the rule for `v*` doesn't let you through. Put yourself on its bypass list with "Always allow" and run the script again. Running it again without that fails the same way.
- **It fails after `yes`:** run it again. It sees what is done already and goes on.
- **A draft was published by hand,** or the script says "This version is lost": release the next version, from step 1.
- **A release is wrong:** don't change its files. Release the next version.
- **Never delete a published release.** With immutable releases, the name of its tag can never be used again.

Stopping in between may leave a branch `release-v<version>` behind. The next run removes it, or you can delete it.

## Appendix: trying it once in a throwaway repository

Nobody has run any of this on GitHub yet. Before the first real release, go through it once in a public repository of its own, which you delete afterwards. It is the only way to see how the rules, immutable releases and publishing work together.

**What to change**

1. Make an empty public repository, such as `querent-rehearsal`.
2. Clone Querent into a new folder, and let its only remote point to the new repository: `git remote set-url origin https://github.com/<you>/querent-rehearsal.git`, then `git push -u origin main`.
3. In that folder, check that `gh repo view --json nameWithOwner` names the rehearsal repository. The script releases to the repository that this names.
4. Make all the settings above in the new repository.

Neither the workflows nor the script need a change: both work on the repository that they are in. Then follow "Each release" from step 4.

Also try what should fail: raise the version, run the workflow again, press *Publish release* by hand, and run the script. It should say that the version is lost.

**What can't be tried there**

The plugin downloads from the real repository, so step 9 doesn't work by itself. One can point one Neovim at the rehearsal, after adding the plugin from that repository with `vim.pack.add`:

```vim
:lua require('querent.install').source = 'https://github.com/<you>/querent-rehearsal/releases/download'
:Querent install
```

That tries the download from GitHub and the check of the sum, but not the address that users will have.
