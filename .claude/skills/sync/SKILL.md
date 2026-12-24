---
name: sync
description: Check that everything tapehand says about itself (README, manual in docs/, tapehand.sh, spec, GitHub About box, release notes) matches the released program, fix what has drifted and open a pull request. Use after every release or version bump, before publishing the site, when the site or docs show an old version, flag or number, or when asked to sync, refresh or check the docs or the website, even if only one of them is named.
---

# Sync

People install the newest release, so that is what README, manual and site have to describe. `main` can be ahead of it: docs for something
that isn't released yet are right on `main` and wrong on the site, which is why the site takes its manual from the release.

## 1. Run the check

```sh
python .claude/skills/sync/check.py            # all of it, in seconds; or name some: check.py docs site
```

It downloads the newest release and the one before into `target/sync/`, checks their checksums and compares. It changes none of your files.
"couldn't" is not "ok": it says what is missing (often `pip install numpy`, or `pip install --require-hashes -r site/requirements.txt`; use a
virtual environment). "Look" is for you to read.

| Check | Compares | If it differs |
|---|---|---|
| `version` | `Cargo.toml` and `main` with the release | Usually nothing to fix: it tells you whether `main` is ahead |
| `changes` | Help and schemas of every command with those of the release before | Read what the docs say about those commands, see 2 |
| `docs` | Commands, flags, values, defaults and effect parameters in README and `docs/`, by asking the program | Fix the docs, unless `main` is ahead and they are right there |
| `settings` | `TAPEH_…` variables in docs and code | Fix the docs |
| `lists` | The pages in `docs/`, in `docs/README.md` (the site's menu) and in the README | Fix the lists |
| `page` | Numbers, waveforms and installer texts on `brand/install/index.html` | `brand/tools/page.py` makes the waveforms, and its header says how. The numbers in the text are typed: change them too, also in the page's `<h3>`s and in the drawing |
| `numbers` | Versions of tapehand where they get old | Write `<version>`, or link to the releases. A number there is wrong again after the next release |
| `site` | tapehand.sh with `main` and the release; says which manual is online | See 5 |
| `about` | The address in the About box; prints the description | Read it: is it still true? |
| `notes` | Whether somebody wrote the release notes | Write them, see 4 |

## 2. Read what the check can't see

It knows names, not meaning. It also can't tell whether the targets of `set`, the names after `--param` and the presets of `tapeh auto` in an
example are right, so look at those if they changed.

Find out what is different for users between the two releases. `git log --oneline <before>..<newest>` and the pull requests say what was meant to
change. **Then run both programs and compare what they print:** the commands that the changes touched, by hand and as MCP tools, with ordinary
and with odd input. That finds what nobody meant to change, which reading the diff doesn't. Read the diff only to explain a difference.

For each change that a user can notice, find the sentence that describes it, and check it against the program. Where to look:

- **README**: "What it can do", "What it can't do", "What an agent may do", the exit codes. A new feature often makes a "can't" untrue.
- **The page in `docs/`** about it: defaults and limits, what is refused, and what a report says.
- **SECURITY.md**: what we promise. If the program no longer keeps a promise, that is a bug, not a sentence to change. Tell the owner in private:
  nothing about it goes into a pull request, an issue, a commit or the release notes before it is fixed.
- **The spec**: only decisions, and lists of what is "not done" that is done by now. What it says about the past stays.
- **`brand/install/index.html`**: the systems, what the script does, what building from source takes.
- **AGENTS.md and `docs/development.md`**: folders, crates and commands that moved.
- **Measured levels in the README** hold as long as the sound does. If `git diff --stat <before>..<newest> -- corpus/expected` prints nothing,
  they do. If not, measure again as `brand/SOURCES.md` says.

If docs and program disagree, find out which one is wrong before you change the docs: the spec and the tests say what was meant. Don't
describe a bug as if it were a feature.

## 3. Fix it

On a branch from `main`, in the style of AGENTS.md. Fix what drifted, and leave what is only worded differently from how you would say it.
The text of the installer is in three places that have to agree: `install/install.*`, `brand/install/installer-output.txt` and the page.
Run the check again, and `sh site/build.sh`, which stops at a link that leads nowhere.

Then open a pull request that says what was out of date and how you checked it. **Ask the owner before merging it.**

## 4. What isn't in the repository

The About box and the release notes are public the moment they change, and no pull request shows them first. Show the owner the text and ask,
then use `gh repo edit` or `gh release edit <tag> --notes-file`; a published release can't change its files, but its notes can. Notes say what is
different for someone who uses tapehand, not which pull requests there were; `gh release view v0.1.0` is an example. Keep GitHub's list below
them. If they say that something is faster or smaller, measure it with both programs, or say where the number is from.

## 5. The site

- **After a release** the Release workflow starts the Site workflow, and the manual for that version goes online. Check that it did:
  `check.py site`. If it failed, `gh run list --workflow site.yml` has the reason.
- **In between**, a change to the page, the scripts or the site's looks goes online only by hand, and only if the owner says so:
  `gh workflow run site.yml --ref main`. The manual stays the released one.
- **If you corrected a page in `docs/`**, that isn't enough: add `-f manual=main`, now and each time until the next release, or the old text comes
  back. Do it only if `check.py version` finds nothing unreleased. Otherwise people read about things they don't have, and the correction has
  to wait for the release.

## Things that went wrong before

- The page said "for version 0.1.0" after 0.2.0 was out. Nothing on it changes with a release, so it can't name a version.
- On Windows, git changes line ends in the checkout, so files there differ from what the site serves. Compare with `git show main:<file>`, or let
  the check do it.
- GitHub starts no workflow for a release that a workflow made. That is why `release.yml` starts `site.yml` itself.
- Cloudflare added its own script to the page, but only for browsers. `site/check.sh` asks as a browser does.

## Don't

- Don't run `tapeh auto`, or `tapeh eval` without `--dry-run`: they start real Claude sessions on the owner's account.
- Don't try the install scripts for real: they replace the `tapeh` on this computer. `install/test.sh` and `install\test.ps1` use made-up ones.
- Don't make a tag or a release to get something online. That is the owner's decision.

## At the end

Tell the owner, briefly: what was out of date and is fixed, with the pull request; what needs their OK (merging, publishing, About box, notes);
what you couldn't check, and why. If everything matched, one sentence is enough.
