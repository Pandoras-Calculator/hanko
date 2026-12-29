---
title: Commands
description: Every hanko command and its options.
sidebar:
  order: 1
---

Every command accepts `--json` for machine-readable output and `--help` for help; `hanko help add` works, too. Wherever a command expects `<folder>`, you can use the
short name (`work`), the path, or the last part of the path if only one folder has it. Quote paths with spaces: `hanko add "~/code/My Projects" …`.

The exit code is `0` for success, `1` for an error or a failed check, and `2` for wrong usage. See
[Scripts and JSON](../json/) for the output with `--json`.

```sh
hanko                                   # all folders with identity, SSH key and sign-in
hanko which                             # which identity applies here?
hanko add ~/code/work --email you@work.example --new-key --gitlab gitlab.work.example
hanko login work                        # enter the glab/gh token for this folder
hanko check work                        # check email, SSH and sign-in
hanko edit work --email new@work.example   # change a folder; an active folder stays active
hanko rules                             # all rules in ~/.gitconfig
hanko adopt ~/code/client               # adopt a rule of your own
hanko link work ~/.mate/companions/x    # give another folder the same identity and sign-in
hanko global set --name "Mara Lind" --email mara@example.org
hanko shell install                     # glab/gh per folder in the terminal
hanko app                               # open the app
hanko upgrade                           # install the newest version
```

## Overview

### `hanko` / `hanko status`

Shows all folders with identity, SSH key and sign-in, followed by the identity that applies everywhere else.

| Option | |
|---|---|
| `--offline` | Skip asking glab/gh for the sign-in status and skip the look for a new version (faster) |

If a newer hanko is available, the last line says so. See [`hanko upgrade`](#hanko-upgrade-update) for what hanko asks and how to turn it off.

```txt title="One folder in the overview"
  ● work    ~/code/work/
            Mara Lind <mara@work.example>
            ● ~/.ssh/id_ed25519_work
            ○ glab · gitlab.work.example
```

### `hanko list` (`ls`)

Shows a short list of the folders hanko manages.

### `hanko which [path]`

Shows which identity applies at a path, or in the current folder if you leave it out. It also tells you whether the identity comes from a
hanko folder, a rule of your own, the repo itself or your default identity, and whether the repo replaces a part of it. Inside a repo, Git itself answers. Elsewhere, the last
matching rule counts.

## Manage folders

### `hanko add <folder>`

Sets up a folder and activates it right away.

| Option | |
|---|---|
| `--email <address>` | Email in commits (required) |
| `--name <name>` | Name in commits. Default: the name in a rule the folder already has in hanko's block, otherwise that of your default identity |
| `--short <name>` | Short name in hanko. Default: the name of the folder, with `-` for spaces and special characters (`My Projects` becomes `My-Projects`) |
| `--ssh-key <path>` | Use an existing SSH key |
| `--new-key` | Create a new key: `~/.ssh/id_ed25519_<short name>`. If this private key exists already, hanko uses it |
| `--gitlab [host]` | Use glab in this folder. Default: `gitlab.com`. You can also paste an address from the browser |
| `--github [host]` | Use gh in this folder. Default: `github.com` |
| `--login-from <source>` | Reuse an existing glab/gh sign-in: a folder, `global` or `global:<account>`. Uses that folder's server; with `global`, add `--gitlab` or `--github` |
| `--no-activate` | Save the folder without writing its rule to `~/.gitconfig` yet |

If the way to the folder leads through a symlink, hanko stores the real folder. Git goes by that one, so the identity applies either way.

If hanko's block already has a rule for the folder, for example because your `~/.gitconfig` came from another Mac, `hanko` shows the command
that sets it up again. The folder then keeps its identity file with all other settings in it, such as signing.

If creating the key or activating fails, hanko puts everything back as it was, so that you can repeat the same command. A newly created key stays and is reused on
the next try.

### `hanko edit <folder>`

Changes a folder. An active folder stays active, and hanko rewrites its identity file and rule. If that fails, hanko restores
`~/.gitconfig` and the identity files.

| Option | |
|---|---|
| `--name`, `--email`, `--short` | Same as for `add` |
| `--dir <path>` | Use a different folder |
| `--ssh-key <path>` / `--no-ssh-key` | Use a different key, or no key of its own |
| `--new-key` | Create a key for the folder, as with `add`. With `--json`, the result also has `publicKey` and `keyReused` |
| `--gitlab [host]` / `--github [host]` / `--no-login` | Change or remove the sign-in |

### `hanko activate <folder>`

Activates a folder you saved with `--no-activate`: hanko writes its rule to `~/.gitconfig`.
Also repairs a folder that is not active any more because something below hanko's block overrides it, or because its identity file is missing.
If that would take the effect from one of your own rules, hanko changes nothing and [says what to do](../../concepts/gitconfig/#the-hanko-block).

### `hanko remove <folder>` (`rm`)

Removes a folder from hanko. Its rule and identity file go away, and glab/gh is signed out for the folder. Your repos and SSH keys stay.
If you added settings of your own to the identity file, hanko makes a backup of it first.
If you had adopted the folder, your own rule comes back. `-y`/`--yes` skips the confirmation.

### `hanko link [<folder> <path>]`

Gives another folder the same identity and sign-in, wherever it is. If `<path>` already belongs to a different folder, it moves.

Without arguments, the command lists all mate companions with their folders and changes nothing. hanko assigns companions by itself when
the match is clear. See [Worktrees and companions](../../concepts/worktrees-companions/).

### `hanko unlink <path>`

Undoes that assignment, including an automatic one. hanko will not assign the companion by itself again, even if it had no folder yet.
Nothing changes on disk.

## Sign-in and keys

### `hanko login <folder>`

Signs in to glab or gh for this folder only. The token you enter stays hidden. Before glab or gh sees it, hanko asks the server who it
belongs to. If the server rejects the token, nothing changes.

| Option | |
|---|---|
| `--token-stdin` | Read the token from stdin, for example from a password manager |
| `--open` | Open the page for creating a token first |
| `--scopes <list>` | Fill in more permissions on that page, for example `workflow,read:project` |
| `--git-protocol <ssh\|https>` | What gh or glab uses for Git, for example to clone. The first sign-in sets SSH |
| `--from <source>` | [Reuse an existing sign-in](../../concepts/glab-gh/#reuse-a-sign-in) instead of a new token: a folder, `global` or `global:<account>` |

```sh
op read "op://Private/GitLab/token" | hanko login work --token-stdin
```

In the folder itself, [`gh auth login` and `glab auth login`](../../concepts/glab-gh/#sign-in-with-gh-auth-login) do the same.

### `hanko logout <folder>`

Signs out of glab or gh for this folder and deletes its token from the keychain. Other folders stay signed in.

### `hanko key [folder]`

Shows the folder's public key. Without a folder, it takes the one you are in. `--generate` creates the key at the path set for the folder,
and `--copy` copies the public key to the clipboard.

### `hanko check [folder]` (`doctor`)

Checks that everything in the folder works, by asking the tools themselves. Without a folder, it checks the one you are in.

- `git config user.email` in the folder or the first repo inside it
- The name, the email and the SSH key in all other repos and worktrees, up to three levels deep. If a repo sets its own (`user`, `author` or
  `committer` with `name` or `email`, or `core.sshCommand`), or a rule of
  your own does, Git does not use the folder's there, and hanko names the repo. This is a warning, so the exit code stays `0`
- Repos that could not be checked, and worktrees whose main repo is in another folder
- Whether the folder, its linked folders and the file of the SSH key exist
- The account of the sign-in, and the permissions of its token if the server names them
- Whether variables such as `GIT_AUTHOR_EMAIL` or `GIT_SSH_COMMAND` replace the identity in this terminal
- Whether `GIT_CONFIG_GLOBAL` makes Git read another file than `~/.gitconfig`. Then no folder has an effect
- `ssh -T git@<host>` with the folder's key (`BatchMode`, `StrictHostKeyChecking=yes`). Without a server set up, only if most
  repos in the folder that use SSH are on github.com or gitlab.com
- `glab auth status` or `gh auth status`

`hanko check --all` does this for every folder, for example after a macOS update. The exit code is `1` if a check fails in any of them.

## Existing configuration

### `hanko rules`

Shows all `includeIf` rules in `~/.gitconfig`, including your own.

```txt
~/.gitconfig
  hanko  gitdir:~/code/work/ → ~/.gitconfig-work
        Mara Lind · mara@work.example
```

### `hanko adopt <folder|condition>`

Adopts a rule you set up yourself. The name shown by `hanko` works, too, if only one folder has it. See [Adopt existing rules](../../concepts/existing-rules/).

### `hanko global`

Shows your default identity and any global glab/gh sign-ins.

- `hanko global set --name <name> --email <address>` sets the default identity (`[user]` in `~/.gitconfig`) and makes a backup first.
- `hanko global logout <gitlab|github> <host>` removes a global sign-in.

## Set up, open, remove

### `hanko shell [status|install|remove]`

Makes glab and gh in your terminal use the sign-in of the current folder. `install` creates wrappers and links in `~/.local/bin`, and
`remove` deletes them. `status` checks in real shells whether they are found. `install --shell-files` also adds a `PATH` line to the
startup files of zsh and bash. See [glab and gh per folder](../../concepts/glab-gh/).

### `hanko upgrade` (`update`)

Installs the newest version with Homebrew (`brew update`, then `brew upgrade` for hanko only) and renews the glab/gh wrappers if you use
them. If the app is open, close it and open it again afterwards. If you did not install hanko with Homebrew, the command changes nothing and
shows the release page. After a plain `brew upgrade`, `hanko` renews the wrappers the next time you run it, or `gh` and `glab` do it within a day.

To find new versions, hanko reads its public Homebrew formula from `raw.githubusercontent.com`, at most once a day: when you run `hanko` in a
terminal, open the app, or use `gh` or `glab` through hanko's wrappers, also in scripts and coding agents. The request contains nothing about you,
but GitHub sees your IP address. To turn this off, set `HANKO_NO_UPDATE_CHECK=1`.

If your version has a serious security problem, `gh` and `glab` stop with an error until you update. Commits and Git over SSH keep working.

| Option | |
|---|---|
| `--check` | Only look whether there is a newer version. Wrappers that are blocked or have to be are renewed all the same |

### `hanko uninstall`

Undoes everything hanko changed. SSH keys and backups stay. The command first shows what will happen and asks you to confirm. `-y` skips
the confirmation. See [Remove hanko](../../more/uninstall/).

### `hanko app`

Opens the [app](../../app/using-the-app/) in its own window. You can keep using the terminal right away, and the window stays open even if
you close the terminal. If the app is already open, it comes to the front. If it does not start, `--foreground` shows why.

| Option | |
|---|---|
| `--foreground` | Keep running in the terminal until you close the window, and show error messages |
