---
title: glab and gh per folder
description: Keep the GitLab and GitHub command-line tools signed in only where they belong.
sidebar:
  order: 3
---

Normally, signing in to `glab` or `gh` applies everywhere. hanko signs both in per folder.
**Outside your folders, nothing is signed in.**

## How it works

1. Every folder has its own config folders in
   `~/Library/Application Support/io.github.timosg.hanko/cli/<profile id>/{gh,glab}` (`GH_CONFIG_DIR` and `GLAB_CONFIG_DIR`).
   They contain **no tokens**. Those are in the macOS keychain.
2. Wrappers in `…/io.github.timosg.hanko/bin/{gh,glab}` look up the current folder (`pwd -P`) in `folders.tsv`, innermost first, set the
   matching config folder and start the real program. `gh` also gets the folder's token (see below).
   In a [worktree](../worktrees-companions/), the main repo's folder counts.
3. Outside your folders, the wrappers point to a config folder without a sign-in, and they refuse `auth login`.
   They also refuse `gh auth token` and `gh auth git-credential`, because gh would otherwise return the token of any remaining global sign-in.
4. Links in `~/.local/bin` (`gh`, `glab`, `hanko`) put the wrappers in your `PATH`. Your shell files stay unchanged, and hanko never
   overwrites files there that are not its own.

hanko creates the links only when you run `hanko shell install` or click **Set up** in the app. `hanko shell remove` deletes
them again.

### If another gh comes first

`~/.local/bin` must come before Homebrew in your `PATH`. hanko checks this in real shells, including the way scripts and coding agents
start them (`zsh -lc`, `bash -lc`), and names the shells where the order is wrong. You can then fix the order yourself, or have hanko write
a marked block to `~/.zshenv`, `~/.zprofile`, `~/.zshrc` and `~/.profile` (and to `~/.bash_profile` or `~/.bash_login` if they exist):

```sh
hanko shell install --shell-files
```

If you set `ZDOTDIR`, zsh reads `.zprofile` and `.zshrc` from another folder, where hanko writes nothing. Put this at the end of both files yourself:
`export PATH="$HOME/.local/bin:$PATH"`.

hanko creates `<file>.bak-<timestamp>` first. `hanko shell install` removes the block that earlier versions wrote to `~/.zshrc` as soon as
the links are enough.

Calling a tool by its full path (`/opt/homebrew/bin/gh`) always bypasses hanko. You then get the global sign-in, if there still is one.
`hanko global` shows it, and `hanko global logout` removes it.

## Tokens set in the terminal

If your terminal sets a variable such as `GITLAB_TOKEN` or `GH_TOKEN`, for example in `~/.zshrc`, it does not count in a folder that is signed
in: the wrappers use only the folder's token. Otherwise you would work with another account, and `glab` would send that token to the
folder's server. The same goes for variables of `glab` that lead to another server or turn off a protection, such as `GITLAB_API_HOST` or `GLAB_SKIP_TLS_VERIFY`. In folders without
a sign-in and outside your folders, `glab` and `gh` use the variables as usual.

## Git over https

For a repo with an `https` address, Git needs a token instead of the SSH key. In a folder that is signed in, Git asks hanko's wrapper and gets
the token of the folder, also in editors and other apps. This applies only to the folder's server. Outside the folder, nothing changes.

- hanko sets this up when you sign in, and takes it back when you sign out or run `hanko shell remove`. Folders you signed in to before the
  wrappers were there get it with `hanko shell install`.
- If an address names a user, as in `https://max@github.com/…`, the account of the folder still counts.
- Git no longer asks for a sign-in stored on your Mac there. So the token must be allowed to push. The page that hanko opens for a new token
  has the right permissions selected. On GitLab, `api` or `write_repository` is enough.
- A GitLab token that can only read, for example with `read_api`, is fine for `glab`. Git then keeps the sign-in it used before.
- A folder inside a signed-in one can be without a sign-in for that server. There, Git also uses what is stored on your Mac.
- If the server cannot be reached when hanko sets this up, for example without a VPN, the next `hanko` that reaches it does it.
  `GITLAB_TOKEN` from your terminal does not count there in the meantime either.
- If you add a `credential.helper` to `~/.gitconfig` later, for example with `gh auth setup-git`, it can come before the folder's sign-in, or
  get its token to keep. `hanko check` says so, and `hanko activate` moves hanko's block below it. If a rule of your own is in between, move the helper above the block yourself.

## Sign in

```sh
hanko login work
```

1. hanko asks the server who the token belongs to. If the server rejects it, nothing changes.
2. The token goes into the keychain: through glab for GitLab, in an entry of the folder's own for GitHub.
3. hanko removes any **global** sign-in for the same server, because it would apply everywhere.

## Switch accounts

To use another account in a folder that is already signed in, sign in again. You don't have to sign out first:

```sh
hanko login work                             # with a new token
hanko login work --from shop                 # with the account of the folder "shop"
```

In the app, open the folder and click **Switch account**. This changes only the `glab` or `gh` account. Name, email and
SSH key stay as they are; change those with `hanko edit`.

On GitLab, all folders on the same server share one account. Sign out of the other folders on that server first, otherwise hanko refuses.

## Reuse a sign-in

A folder can use a sign-in you already have, from another folder or from glab/gh's global configuration:

```sh
hanko login shop --from work                 # same account as in the folder "work"
hanko login shop --from global               # the global sign-in
hanko login shop --from global:mara-work     # one of several global gh accounts
hanko add ~/code/shop --email you@shop.example --ssh-key ~/.ssh/id_ed25519_work --login-from work
```

In the app, **New folder** lists them in step 4, and an existing folder lists those on its server when you sign in or
switch accounts. hanko checks the token with the server as usual. The original sign-in
stays, including a global one.

:::caution[Remove the original with hanko]
To remove the global sign-in later, use `hanko global logout`, which keeps the folder signed in. Don't use the tools' own logout:

- `gh auth logout` can revoke the token of a browser sign-in on the server, and the folder's copy stops working too.
- `glab auth logout` deletes the one keychain entry that all folders on that server share.
:::

If a folder is itself named `global`, use its path as the source, and `global:<account>` for the global sign-in.

:::note[Browser sign-ins that expire]
glab and gh keep renewing some browser sign-ins, and a copy of such a token soon stops working. hanko refuses to reuse those. Create a
token for the folder instead.
:::

## GitHub: several organizations

Fine-grained tokens and SSO approvals apply per organization. On GitHub, **every folder therefore has its own token**, even within one
account. Create a subfolder for each organization. The inner folder wins:

```sh
hanko add ~/code/github/org-a --email you@org-a.example --github
hanko login org-a

hanko add ~/code/github/org-b --email you@org-b.example --github
hanko login org-b
```

```text
~/code/github/         →  your private token
~/code/github/org-a/   →  token for organization A
~/code/github/org-b/   →  token for organization B
```

The wrapper passes the token to gh as `GH_TOKEN`. That is why `gh auth status` shows "(GH_TOKEN)" as the source.

gh sends this token to GitHub only. `gh api` would also send it unencrypted to an address with `http://`, or to another port. The wrapper stops
both, and any command that names `github.localhost`, where gh does not use https. If a command names another server and you have a global sign-in for it, gh uses that one.
`hanko global` shows it, and `hanko global logout` removes it.

hanko works with github.com and servers that end in `.ghe.com`. It does not support GitHub Enterprise Server, the version that companies run
on a server of their own.

## When the wrappers stop

In a folder that is signed in, its token may only go to the folder's server, over https. The wrappers stop with a message that begins with
`hanko: Stopped` before anything is sent if

- `glab api` or `gh api` gets a whole address of another server or port, or one with `http://`. A path such as `user` always works.
- an alias stands for `api`, and hanko cannot tell where it leads. Use `glab api` or `gh api` itself.
- a setting in the folder's glab or gh leads to another server or turns off a protection, such as `api_host`, `api_protocol` or
  `skip_tls_verify`. The message has the command that removes it. `glab config` and `gh config` always work, if `config` is the first word after the name.
- hanko cannot read a setting or an alias for sure, because it is there twice or not written as `name: value` in a line of its own. gh and glab
  themselves always write it that way.
- the `pager`, `editor` or `browser` of gh is a program that hanko does not know: gh would hand it the token. If you want it, set it in the
  terminal instead, for example as `GH_PAGER`.
- glab's settings name a server without a sign-in, because glab could then use the token of another folder. Run `hanko` to put that right.

hanko checks the same settings before it asks glab or gh itself, for example for `hanko status`. If a wrong
setting is in the entry of the folder's GitLab server, signing in again removes it. Remove any other one yourself, with the command in the
message: hanko does not sign you in before that, and changes nothing in the settings.

This protects you from mistakes and from repos that try to lead a command elsewhere. It cannot protect you from a program that you start
yourself and that wants the token, such as a gh extension or an alias that runs a shell.

## GitLab: settings inside a repo

glab also reads `.git/glab-cli/config.yml` of the current repo. An unpacked archive can bring such a file and name another server for your
token there. The wrapper therefore stops if the file contains anything but harmless settings such as `git_protocol`. If the file is yours,
move the settings to `glab config set --global` and delete it.

## GitLab: shared keychain entries

glab stores one token per server, not per folder. Signing out therefore deletes it only when no other folder uses it, and neither does your
global glab sign-in. If your shell files set `XDG_CONFIG_HOME` to a folder that the app does not know, the token stays.

:::caution[Limit on GitLab]
All folders on the **same GitLab server** share one account. hanko rejects a token for a different account instead of silently switching
the other folder.
:::
