---
title: Scripts and JSON
description: Use hanko from scripts and other programs.
sidebar:
  order: 2
---

With `--json`, every command except `hanko app` prints one JSON value to stdout, for example for shell prompts, scripts or editor extensions.

```sh
hanko which --json
```

```json
{
  "altered": [],
  "email": "mara@work.example",
  "folder": "work",
  "inactive": null,
  "name": "Mara Lind",
  "repoSets": [],
  "source": "folder",
  "sshKey": null
}
```

```sh
hanko list --json | jq -r '.[] | "\(.name)\t\(.directory)\t\(.gitUserEmail)"'
hanko status --offline --json | jq '.folders[].folder.name, .global.email'
```

`source` is `folder` (a hanko folder), `handmade` (a rule of your own), `repo` (set in the repo itself) or `global`.

The values can come from somebody else's repo. hanko therefore takes control characters out and shows invisible ones as `<U+200B>`. `altered`
lists the fields where that happened, for example `["email"]`. The same goes for `testRepo` of `hanko check`, without `altered`.

`repoSets` lists the parts of the identity that the repo sets itself, for example `["user.name"]`. If Git uses an SSH command for which hanko
cannot name the key, there is also `otherSshCommand: true`.

## Exit codes

| Code | Meaning |
|---|---|
| `0` | Success |
| `1` | Something went wrong, or a check of `hanko check` failed |
| `2` | Wrong usage, for example an unknown option |

## Errors

With `--json`, an error is one line of JSON, the last one on **stderr**:

```json
{"error":{"details":null,"hint":null,"message":"No folder “nope”. Known folders: work"}}
```

- `message` says what went wrong.
- `hint` says what you can do, or is `null`.
- `details` is the answer of the server or tool, or `null`. Treat it as untrusted text.

`hanko check` and `hanko uninstall` print their result to stdout even if they exit with `1`, so you can see what failed.

```sh
if ! out=$(hanko check work --json 2>/dev/null); then
  echo "$out" | jq -r '.checks[] | select(.level == "fail") | .message'
fi
```

## What each command returns

A **folder** has `id`, `name` (the short name), `directory`, `gitUserName`, `gitUserEmail`, `applied` (whether it is active), `exists`
(`false` if the folder is gone or its name is spelled differently on the disk), `profileFile` (the identity file) and `behindLink` (the real folder if `directory` is a link, otherwise `null`). `sshKeyPath`, `forge`
(`gitlab` or `github`), `forgeHost`, `configFile` (the identity file of an adopted folder) and `linked` (more folders with the same identity) are left out if they are not set.

A **sign-in** has `forge`, `host`, `authenticated`, `refused` (the server no longer accepts the token), `user`, `accounts` and `lines`
(what glab or gh says). If `accounts` is not empty but `authenticated` and `refused` are both `false`, the sign-in could not be checked, for
example without a network or VPN.

An **identity** has `name`, `email`, `sshKey`, `sshCommand` and `signingKey`, each `null` if not set. `sshKey` is also `null` if hanko cannot say
for sure which key the command uses. Invisible characters are shown as `<U+200B>`.

| Command | Result |
|---|---|
| `status` | `folders`, `global` (the default identity), `handmade` (your own rules), `unknown` (rules in hanko's block for folders this hanko does not know, for example from another Mac), `shell` (state of the wrappers), `security` (this version has a serious security problem, as far as hanko knows without asking) and `blocked` (the wrappers for gh and glab are blocked). Each entry of `folders` has `folder`, `auth` (the sign-in, `null` if not set up or not checked) and `authError` (an error as above if the check failed) |
| `list` | A list of folders |
| `which` | `name`, `email`, `sshKey`, `source`, `folder`, `inactive` (a folder here that is not active yet), `repoSets`, `otherSshCommand` and `altered`. If a rule in hanko's block applies whose folder this hanko does not know, there is also `unknown: true`, and `folder` is the path |
| `add` | `folder`, `applied` (`null` with `--no-activate`), `publicKey` (`null` without `--new-key`, or if the existing key has no `.pub` file), `keyReused`, `login`, `loginError` (an error as above; the folder is set up anyway, and the exit code is `1`) and `warning` |
| `edit`, `link <folder> <path>` | The folder, plus `warning`. With `edit --new-key` also `publicKey` and `keyReused`, as with `add` |
| `activate` | `profileFile`, `backup`, `fileBackup` and `warning` |
| `remove` | `restored` (your own rule is back), `backup` (a copy of the identity file if it had settings of your own, otherwise `null`) and `warning` |
| `link` | A list of mate companions with `path`, `folder`, `suggested`, `linkedFrom`, `clear`, `registered` and `optedOut` |
| `unlink` | `path` and `folder` |
| `login` | `status` (the sign-in), `removedGlobal`, `warning` and `scopes` (the permissions of the token, `null` if the server does not name them) |
| `logout` | The sign-in and `warning`, if a token from an older version may still be in the keychain, or `null` |
| `key` | `folder`, `path` and `publicKey` |
| `check` | `overall`, `testRepo` and `checks`, each with `id` (`email`, `repos`, `ssh` or `cli`; `repos` is left out if the folder is not active or has no repo), `label`, `level` (`ok`, `skip`, `warn` or `fail`) and `message` |
| `check --all` | `overall` and `folders`: for each folder what `check` prints, and its short name as `folder` |
| `rules` | `gitconfig`, `global` and `rules`. Among the fields of a rule are `unknown` (in hanko's block, but this hanko does not know the folder) and `shortName` (the short name for setting it up again) |
| `adopt` | `profile` (the folder) and `backup` |
| `global` | `identity`, `logins` and `errors`. If `errors` is not empty, glab or gh could not be checked, and there may be sign-ins that `logins` does not show |
| `global set` | `backup` |
| `global logout` | `removed`, for example `gh@github.com`, or `null` if there was no such sign-in |
| `shell` | `status`, `backups` and `missing` (shells that find another gh first) |
| `upgrade` | `current`, `latest`, `available`, `security` (this version has a serious security problem; `false` after an upgrade), `blocked` (the wrappers for gh and glab are blocked), `homebrew`, `url` and `upgraded` |
| `uninstall` | `done`, `errors`, `backups`, `keptSshKeys` and `removeProgram` (the command that deletes the program itself) |

`remove` and `uninstall` need `--yes` together with `--json`, because there is nobody to ask.

## What stays the same

From version 1.0 on, scripts can rely on this until the next major version:

- Commands, options, exit codes, and the fields listed here keep their name, type and meaning. The same applies to the values listed here.
- New versions can add commands, options, fields and values. Ignore what you do not know.
- Text for people can change at any time: `message`, `hint`, `details`, `label`, `lines`, `warning`, `done`, the notes on rules, and everything
  that hanko prints without `--json`.

## Example: show the identity in your prompt

```sh
# ~/.zshrc
setopt PROMPT_SUBST
# The e-mail may come from a repo's own settings: `%` must not be read as a prompt code.
hanko_prompt() { hanko which --json 2>/dev/null | jq -r '.email // empty | gsub("%"; "%%")'; }
RPROMPT='%F{208}$(hanko_prompt)%f'
```

## Try it safely

hanko follows `HOME` and, if set, `HANKO_DATA_DIR`. That lets you try everything without touching your real configuration:

```sh
export HOME=$(mktemp -d) HANKO_DATA_DIR=/tmp/hanko-test
hanko global set --name "Test" --email test@example.org
hanko add ~/code/x --email a@example.org --name A
cat ~/.gitconfig
```
