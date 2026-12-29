---
title: Internals
description: What hanko writes, runs and stores, in detail.
sidebar:
  order: 4
---

This page is for anyone who works on the code or wants to know exactly what happens. You do not need it to use hanko.

In the code, a folder you set up is called a `Profile`. That is where names such as `profiles.json` and `<profile id>` come from.

## Files and what they do

| File | Contents |
|---|---|
| `crates/hanko-core/src/hanko.rs` | `Hanko`: every operation of the command and the app (save, activate, remove, adopt, sign in, check, wrappers, uninstall). Writes run under a lock on `<data folder>/.lock`, so the two never write at the same time. |
| `crates/hanko-core/src/profiles.rs` | Data model, validation, `profiles.json` |
| `crates/hanko-core/src/gitconfig.rs` | Identity file and marked block, adopting rules, default identity, backups |
| `crates/hanko-core/src/native.rs` | Reads `~/.gitconfig`: rules inside and outside the block, identities in the included files |
| `crates/hanko-core/src/forge.rs` | Shared model (`Forge`, `AuthStatus`, …), checks a token with the server (`curl`) |
| `crates/hanko-core/src/keychain.rs` | The tokens of the folders in the keychain |
| `crates/hanko-core/src/glab.rs` | glab: status and logout of the global sign-in, the settings of a folder |
| `crates/hanko-core/src/reuse.rs` | Reusing the sign-in of another folder or the global one |
| `crates/hanko-core/src/setup.rs` | Setting up a new folder: order of the steps, reuse of the key, undoing. `hanko add` and the app both use it |
| `crates/hanko-core/src/gh.rs` | gh: status (JSON) and logout of the global sign-in |
| `crates/hanko-core/src/cliscope.rs` | glab/gh per folder: config folders, `folders.tsv`, `https/` (lets Git use the sign-ins over https), links in `~/.local/bin` |
| `crates/hanko-core/src/wrapper.rs` | What runs when you type `gh` or `glab`: the script, finding the folder, all checks, starting the real program |
| `crates/hanko-core/src/migrate.rs` | Moves sign-ins from hanko 0.7 and older to the folders' own keychain entries |
| `crates/hanko-core/src/ssh.rs` | Lists and creates keys, copies the public key (`pbcopy`) |
| `crates/hanko-core/src/checks.rs` | `hanko check` |
| `crates/hanko-core/src/companions.rs` | `hanko link`/`unlink` and the automatic assignment of mate companions |
| `crates/hanko-core/src/instance.rs` | One window per data folder: the lock `app.lock`; a second start brings the window to the front through `app.sock` |
| `crates/hanko-core/src/uninstall.rs` | Preview and removal for `hanko uninstall` |
| `crates/hanko-core/src/update.rs` | Looks for a newer version (remembered in `update.json`; the wrappers start this once a day with the hidden `hanko shell look`), blocks the wrappers with the file `blocked` if this one is not safe, and upgrades through Homebrew |
| `crates/hanko-core/src/paths.rs` | `~` expansion, finding programs (`/opt/homebrew/bin`, …) |
| `crates/hanko-cli/src/lib.rs` | The `hanko` command (clap), with text or `--json` output |
| `src-tauri/src/main.rs` | The `hanko` that ships: the command, with the window behind `hanko app` |
| `src-tauri/src/lib.rs` | Tauri commands, each a call to `Hanko` (`list_profiles`, `save_profile`, `set_up_folder`, `delete_profile`, `apply_git_config`, `auth_status`, `auth_login`, `auth_logout`, `run_checks`, `git_overview`, `adopt_rule`, `set_global_identity`, `global_logins`, `global_logout`, `wrapper_*`, `uninstall_*`, `update_hint`, plus `list_ssh_keys`, `ssh_key_exists`, `generate_ssh_key`, `give_new_ssh_key`, `copy_public_key`, `open_token_page`). For the `auth_*` commands, the folder's `forge` decides between GitLab and GitHub. |
| `src/` | React interface: shadcn/ui (Base UI, Nova preset), Tailwind v4, Geist and Geist Mono, motion for animations |
| `src/App.tsx` | Frame: fixed header, main screen, sheets |
| `src/NewFolder.tsx` | Guided setup of a new folder, with progress for each step |
| `src/FoundDetail.tsx` | A folder you set up yourself: its current state, and adopting it |
| `src/ProfileDetail.tsx` | A folder's details: status with actions, settings, technical details |
| `src/pages/` | Folders (main screen) and technical details (`~/.gitconfig` rules) |
| `src/components/wrapper-setup.tsx` | Sets up and removes the glab/gh wrappers |
| `src/components/token-form.tsx` | Token input: the value stays in the field and is cleared on submit |
| `src/dev-mock.ts` | Sample data for the browser preview, not in the production bundle |
| `scripts/` | `package.sh` builds and packs a release, `licenses.ts` collects the licenses of the bundled packages, `formula.sh` writes the Homebrew formula, `bump.sh` sets the version, `changelog.sh` prints the notes of a version, `try.sh` tries the current code |

## Data model

Folders are stored in `~/Library/Application Support/io.github.timosg.hanko/profiles.json`, without tokens or other secrets.
The file has a version, so that a later hanko can change its format safely:

```json
{ "version": 2, "folders": [ … ] }
```

If the version is newer than hanko knows, hanko changes nothing and asks you to update. If the file is a bare list,
hanko reads it and writes the versioned format with the next change.

```ts
// one entry of "folders"
type Profile = {
  id: string; name: string; directory: string;
  gitUserName: string; gitUserEmail: string;
  sshKeyPath?: string;
  forge?: "gitlab" | "github";
  forgeHost?: string;   // on GitHub, defaults to github.com
  configFile?: string;  // adopted file; otherwise ~/.gitconfig-<name>
  linked?: string[];    // more folders, through `hanko link` or automatic (mate companions)
};
```

Profiles in the old format with `gitlabHost` are converted when they are loaded (`forge: "gitlab"`).

hanko used to be called git-identity-manager. It still recognizes the marker `# >>> git-identity-manager >>>` and the header
`# Managed by git-identity-manager`, and replaces them the next time it writes the file. It does not write just to replace them.

## Writing to ~/.gitconfig

[What is in ~/.gitconfig](../../concepts/gitconfig/) and [Adopt existing rules](../../concepts/existing-rules/) cover the basics. In addition:

- When you save an active folder, hanko rewrites its identity file and the block. When you remove the folder, both entries go away.
- Every [additional folder](../../concepts/worktrees-companions/) gets its own rule in the block, with the same identity file.
  `companions.json` records which assignments hanko made itself. Only those are checked again when the active folders change.

## What `hanko check` tests

The test repo is the folder itself or the nearest repo in it, up to three levels deep. Repos in a folder inside it that has its own rule do not
count, a repo that sets `user.email` itself only if there is no other, and worktrees come after the main repos. These run there:

- `git config` for name, email and SSH command (also in every other repo of the folder)
- `ssh -T git@<host>` with the folder's key (`BatchMode`, `StrictHostKeyChecking=yes`)
- a request to the server with the folder's token: who does it belong to?

## Tokens

- Every folder has its own entry in the keychain, written through `security -i`: service `hanko-gh` with the profile ID as
  account, or `hanko-glab` with `<profile ID>@<server>`, so that a GitLab token is never found for another server. The two services are
  separate because hanko 0.7 knows only the first one, and must not send a GitLab token to GitHub.
- hanko checks every token with the server first, and asks the server again for `hanko status`. It does not start glab or gh for that.
- Classic GitHub tokens need `repo` and `read:org`. `write:org` and `admin:org` include `read:org`.
- glab has one keychain entry per server, and gh one per server and account, whatever their configuration. hanko uses them only for the global sign-in.
- `gh auth logout` revokes the token of a browser sign-in on the server. If a folder uses the same token, hanko adds `--no-revoke`.
- hanko reads the global status of gh as JSON: `gh auth status --hostname <host> --json hosts`.
- For its own calls, hanko removes variables such as `GH_TOKEN` and `GITLAB_TOKEN` from your environment. They would distort the status.
- If a sign-in cannot be deleted when you remove or change a folder, hanko shows a warning. A folder whose token cannot be deleted
  keeps its server.

## Wrappers

`bin/gh` and `bin/glab` are scripts of a few lines that start `bin/hanko shell run <data folder> gh …`. `bin/hanko` is a link to hanko.
The scripts are not links themselves: if hanko were deleted, the shell would skip a link that leads nowhere and start the real gh without a word.
Everything else is in `wrapper.rs`:

- `gh` gets the token as `GH_TOKEN`. It sends that to GitHub only, so hanko checks what is left: the port, `http://`, `github.localhost`, and a few settings.
- `glab` gets the token as `GITLAB_TOKEN`, together with the server (`GITLAB_HOST`, `GITLAB_API_HOST`) and https (`API_PROTOCOL`). `GITLAB_URL` names the server
  for the program that `glab duo cli` starts. These variables win over all
  settings of glab. Only `glab api` can still ask another server, if it gets a whole address, so hanko checks that.
- `HTTP_PROXY` leads to an address without a proxy. So with a token, gh and glab send nothing unencrypted, even if a check misses something.
- glab says that nobody is signed in if its `config.yml` does not name the server. Without that file, it writes one that names gitlab.com. So hanko makes sure
  that the file names the folder's server and no other.
- The wrappers answer `auth git-credential` themselves. After a push or fetch, Git gives the token back; they pass nothing on.
- `auth login` and `auth logout` in a folder start `hanko login` and `hanko logout`, so gh and glab never store a token themselves. hanko accepts only
  options that mean the same there, and never repeats a value in a message, because it could be a token.
- They also answer `glab auth docker-helper get`, which Docker starts through `docker-credential-glab`: glab ignores `GITLAB_TOKEN` there. The registries
  are those in `container_registry_domains` of the folder's `config.yml`, otherwise glab's usual ones. `glab auth configure-docker` reads that file only,
  so hanko writes them there first.
- `folders.tsv` has a line for each folder: path, profile ID and server, on GitLab as `gitlab:<host>`, and `-` for none. If the server is missing, an older hanko wrote the
  list. The wrapper then stops, and `hanko` (without a command) writes it again.
- Outside your folders, the wrappers point to the config folder `cli/none`, which has no sign-in.
- In worktrees, they find the main repo with `git rev-parse --absolute-git-dir`. If it is not in any folder, the current path counts.
- The scripts name the version of hanko that last changed them. `hanko` and the app renew older ones, and leave newer ones alone. Only `hanko shell install`
  and `hanko upgrade` let the `hanko` command lead to another copy, or the app if it leads nowhere.
- After setup, hanko starts `zsh -lic`, `zsh -lc` and `bash -lc` and reports where another `gh` comes first.

## Git over https

- `https/<folder id>` sets an empty `credential.helper`, which takes out all others, and then the wrapper. `https/folders`
  includes these files with the same rules as `~/.gitconfig`, and hanko's block includes `https/folders`. So signing in and out leaves
  `~/.gitconfig` alone. A file is there only while the folder is signed in and the wrappers are set up.
  hanko writes it when you sign in, or later as soon as `hanko` or the app sees that the folder is signed in.
  If the token can only read, the file has no `credential` section.
- `https/back.<host>` is for folders inside a signed-in one without a sign-in for that server. Its helper asks `git credential` from `/`,
  where no rule for a folder counts.

## The app

- The webview can only call hanko's own commands and move the window (`core:window:allow-start-dragging`). This is set in `build.rs`
  (`AppManifest::commands`) and `capabilities/default.json`.
- The Content Security Policy allows `'unsafe-inline'` for `style-src`, because sonner, motion and Base UI insert `<style>` elements at
  runtime. The app loads no external content, and React escapes all values.
