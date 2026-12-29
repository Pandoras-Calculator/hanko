---
title: Development
description: Run hanko from source, test it and publish a release.
sidebar:
  order: 3
---

## Get started

```sh
bun install
bun run app                       # run the app from source, with hot reload
bun run dev                       # open the interface in a browser, with sample data
bun run tauri build               # → target/release/hanko, command and app in one file
cargo run -p hanko-cli -- status  # run the command from source
cargo test --workspace            # Rust tests, with real git in a temporary HOME
```

Before a release, try the app once with an empty test home and once with your own folders:

```sh
scripts/try.sh                    # empty test home, deleted afterwards
scripts/try.sh --real             # your real folders, after a backup
scripts/try.sh --restore          # back to how it was before
```

The backup does not cover tokens in the keychain: if you sign in or out while testing, that stays.

Some tests need the network and the keychain, so they run only on request. They check that invalid tokens are rejected:

```sh
GIM_TEST_HOST=gitlab.com cargo test -p hanko-core glab::tests -- --ignored
cargo test -p hanko-core gh::tests -- --ignored
```

With a separate `HOME` and data folder, you can try the command without touching your real configuration:

```sh
HOME=$(mktemp -d) HANKO_DATA_DIR=/tmp/hanko-test cargo run -p hanko-cli -- add ~/code/x --email a@example.org --name A
```

Every pull request runs the tests, clippy and the build, plus `cargo audit` and `bun audit`. The two audits also run every week and before
every release, and so does the search for secrets.

CI uses fixed versions, so a new compiler or Bun never gets into a release unnoticed. Bun's version is `packageManager` in `package.json` (keep
the one in `docs/package.json` the same), Rust's is in `ci.yml` and `release.yml`. Raise them by hand.

### hanko with the real gh and glab

The tests above use stand-ins for `gh` and `glab`. This one uses the real ones in a small Linux VM, with
[microsandbox](https://github.com/superradcompany/microsandbox) on a Mac with Apple silicon. It tries the wrappers alone, and then the `hanko` command
from the setup through sign-in, commits and Git over https to the uninstall:

```sh
brew install microsandbox                          # once
rustup target add aarch64-unknown-linux-musl       # once
bun run e2e
```

The VM has no network. A server inside it plays GitHub, GitLab and a foreign server, and notes which of them gets a token. All tokens are made up.
`e2e/run.sh` pins the versions of `gh` and `glab` with their checksums; the first run downloads them and the image of the VM. The keychain of the Mac is a
stand-in there. Not part of it: the app, SSH and sign-ins on the real servers. Try these with `scripts/try.sh`.

It does not run in CI. The hook for `git push` (see below) runs it on `main` if the code of hanko changed.

### Search for secrets

Two tools look for tokens and keys committed by mistake: [secretlint](https://github.com/secretlint/secretlint) in the current files,
[betterleaks](https://github.com/betterleaks/betterleaks) in the whole history of the current branch. Neither sends what it finds anywhere.

```sh
brew install betterleaks          # once; secretlint comes with bun install
bun run secrets                   # both, or secrets:files and secrets:history
install -m 755 .githooks/pre-push .git/hooks/pre-push   # once per clone, and again when the hook changes
```

The last line runs both before every push, and the VM test above when the code changes. On other branches than `main` the hook only searches the
history: the rest would run code of that branch, which can be somebody else's. Do not set `core.hooksPath` to `.githooks`. Then a branch could bring
its own hooks, and Git would run them as soon as you check it out. If you did: `git config --unset core.hooksPath`.

If one finds a real secret, revoke it first: deleting the line does not remove it from the history. If the value is made up, for example in a
test, add exactly that value to `.secretlintrc.json` and its fingerprint to `.betterleaksignore`.

## Project layout

hanko is a Cargo workspace with three crates:

| Crate | |
|---|---|
| `crates/hanko-core` | Everything hanko does, without an interface: gitconfig, folders, SSH, glab/gh, checks, uninstalling |
| `crates/hanko-cli` | The `hanko` command (clap), with text or `--json` output |
| `src-tauri` | The `hanko` that ships: the command, plus the app behind `hanko app` |

The interface in `src/` uses React 19, Tailwind v4, Base UI and motion. [Internals](../internals/) lists what each file does.

## Releases

Describe changes under "Unreleased" in `CHANGELOG.md` as you make them. For a release, set the version, commit, wait for the tests on `main`,
then push the matching tag:

```sh
scripts/bump.sh 0.8.0             # version in all files, and the heading in the changelog
git commit -am "chore: Version 0.8.0" && git push origin main
git tag v0.8.0 && git push origin v0.8.0
```

In Claude Code, `/release` takes you through all steps, including the Homebrew tap and this site.

`.github/workflows/release.yml` runs the tests, checks the dependencies for known vulnerabilities and builds for Apple silicon and Intel. It
then creates the release with the text from `CHANGELOG.md`, the archives, a provenance attestation and the Homebrew formula. If the audit finds a vulnerability or
the search finds a secret, or the tag is not on `main`, there is no release.

Two settings on GitHub make sure that nobody else can publish. Without them, everyone with write access can:

- Under *Settings → Rules → Rulesets*, a tag ruleset for `v*` that restricts creating, updating and deleting tags to you.
- Under *Settings → Environments*, the environment `release` with yourself as a *required reviewer* and only `v*` tags allowed.

### Update the Homebrew tap

hanko looks for new versions in the tap, not in the releases. Users see a release only once its formula is there.

If a release fixes a serious security problem, set `minimum_safe` in `scripts/formula.sh` to its version before you tag it. Older versions
then [block gh and glab](../../cli/commands/#hanko-upgrade-update) until people update. That stops their work, so use it only for problems such as a leaked token.

Without further setup, copy `hanko.rb` from the release to `Formula/` in `Pandoras-Calculator/homebrew-tap`. To have the workflow do this, set up a
deploy key once:

1. Create a key pair: `ssh-keygen -t ed25519 -N "" -f tap_key`.
2. Add `tap_key.pub` to the tap repo as a *deploy key* with write access.
3. In `Pandoras-Calculator/hanko`, create the environment `homebrew-tap` under *Settings → Environments*. Add yourself as a *required reviewer* and
   allow only `v*` tags.
4. Save the contents of `tap_key` there as the secret `TAP_DEPLOY_KEY`. As a repo secret, every workflow would get it without approval.

## This documentation

The site is in `docs/` and built with [Astro](https://astro.build) and [Starlight](https://starlight.astro.build).

```sh
cd docs
bun install
bun run dev       # http://localhost:4321/hanko/
bun run build     # → docs/dist
```

Publish the site on GitHub Pages after a release, so that it matches the version people can install: `gh workflow run docs.yml`. In the repo, *Settings → Pages → Source* must be set
to "GitHub Actions".
