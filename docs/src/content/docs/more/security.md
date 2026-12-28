---
title: Security
description: How hanko handles tokens, input and files.
sidebar:
  order: 1
---

## The path of a token

1. **Input:** a password field in the app or hidden input in the terminal. The field is cleared when you submit it.
2. **Check:** curl asks the server who the token belongs to. The token goes to curl through **stdin**.
3. **Storage** in the **macOS keychain**, also through stdin: by glab for GitLab, by hanko for GitHub (`security -i`).

The token never appears in a program argument, a file or a log, and hanko overwrites its buffer with zeros afterwards.

gh receives the folder's token in the environment variable `GH_TOKEN`, as gh intends. Only you and root can read that environment, and
both can access the keychain anyway.

## Token check

Before glab or gh saves anything and before hanko changes a sign-in, hanko asks the server:

| | Endpoint |
|---|---|
| GitLab | `https://<host>/api/v4/user`, then `https://<host>/api/v4/personal_access_tokens/self` for the permissions |
| GitHub | `https://api.github.com/user` or `https://api.<name>.ghe.com/user` |

curl uses only HTTPS, follows no redirects and ignores your `.curlrc`. If the server rejects the token (401, 403, missing permissions),
nothing has changed, including the global sign-in. For classic GitHub tokens, hanko also checks the scopes `repo` and `read:org`.

:::note[Why check first?]
Given an invalid token, glab 1.135 exits with code 0 and saves it anyway. With the check, a rejected token never reaches glab.
:::

## Input

hanko validates all input. Paths cannot contain control characters, double quotes, backslashes or wildcards. The path of an SSH key
cannot contain spaces or single quotes either. Host names can contain only `[a-z0-9.-]` and cannot
start with `-`. Emails cannot contain invisible characters. This prevents anyone from injecting entries into your gitconfig or extra program arguments.

Text from repos, servers and tools is cleaned before hanko prints it. Invisible characters become visible, for example as `<U+200B>`, so that
one email cannot look like another. If a path contains such characters, hanko does not suggest a command with it.

## SSH

`hanko check` does not trust any server on first contact (`StrictHostKeyChecking=yes`) and writes nothing to `~/.ssh/known_hosts`.
hanko includes the published host keys for github.com and gitlab.com. On the way through a jump host, your own SSH settings
count, as for Git.

## The app

- The frontend has **no access to the shell, the file system or the opener**. The Tauri capability allows only hanko's own commands and
  moving the window.
- A strict **Content Security Policy** allows only hanko's own scripts, styles, fonts and images, with IPC as the only connection.
  `object-src`, `base-uri`, `form-action` and `frame-ancestors` are set to `'none'`.
- The app loads no external content.

## Updates

To tell you about a new version, hanko reads its public Homebrew formula from `raw.githubusercontent.com`, at most once a day. This happens
only when you run `hanko` or `hanko status` in a terminal, or open the app. Scripts, `--json` and `--offline` never trigger it. The request
contains nothing about you, your folders or your version, but GitHub sees your IP address, as with any request.

hanko never installs anything by itself. To turn the look off, set `HANKO_NO_UPDATE_CHECK=1`. `hanko upgrade` still asks.

### If your version is not safe

The formula can name the oldest version without a serious security problem. If hanko sees that yours is older, it blocks its wrappers:
`gh` and `glab` stop with an error that names `hanko upgrade`, also in scripts and for coding agents. Git over `https` gets no token from hanko
either. After the update, everything works again. If you update with `brew upgrade`, run `hanko` or `hanko upgrade --check` once afterwards.
If there are two copies of hanko on your Mac, the version that wrote the wrappers counts.

- The wrappers themselves never go online. hanko learns about the problem only when it looks for a new version, as described above. If only
  scripts and agents use hanko on a Mac, run `hanko upgrade --check` there from time to time.
- Git over SSH and commits do not go through hanko and keep working.
- This protects you from an old version, not from a program that wants to get around it: it can start the real `gh` directly.

## Files

- hanko writes files atomically and under a lock, so the terminal and the app never write at the same time.
- hanko makes a backup before every change to `~/.gitconfig`, an adopted identity file or a shell file. Of `~/.gitconfig`, only the newest
  one stays.
- `profiles.json` contains no tokens or other secrets.
