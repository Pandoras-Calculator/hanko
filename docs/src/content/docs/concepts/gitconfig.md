---
title: What is in ~/.gitconfig
description: includeIf rules, identity files and backups.
sidebar:
  order: 1
---

hanko uses a feature that Git has had since version 2.13: **conditional includes**. A rule `includeIf "gitdir:<folder>/"` includes another
file only when the repo is inside that folder.

## The hanko block

```ini title="~/.gitconfig"
[user]
	name = Mara Lind
	email = mara@example.org
# >>> hanko >>>
[includeIf "gitdir:~/code/work/"]
    path = ~/.gitconfig-work
[includeIf "gitdir:~/code/oss/"]
    path = ~/.gitconfig-oss
[includeIf "gitdir:/"]
    path = "~/Library/Application Support/io.github.timosg.hanko/https/folders"
# <<< hanko <<<
```

- hanko writes **only between** `# >>> hanko >>>` and `# <<< hanko <<<`. For the rest of the file there are just
  [two exceptions](#outside-the-block).
- The last rule lets Git use the sign-ins of the folders [over https](../glab-gh/#git-over-https). It stays the same when you sign in or out,
  and Git skips it as long as the file does not exist.
- If the block is missing, hanko adds it **at the end**, so that it takes precedence over earlier entries.
- Git takes the last value. If a `[user]` section, `core.sshCommand` or an `[include]` with an identity ends up below the block, for
  example through `git config --global`, it would apply in every folder. hanko then shows the folders as not active. `hanko activate`
  moves the block below it. Your own lines stay as they are. If one of your own rules in between would lose its effect, hanko moves nothing
  and names the rule and the setting. Then move the setting above the block by hand, or [adopt the rule](../existing-rules/) first.
- For **nested folders**, the inner one comes later and wins. If that would override a rule outside the block,
  [hanko refuses](../existing-rules/#nested-folders).
- If one of the two markers is missing, hanko stops instead of guessing.
- If `~/.gitconfig` is a **symlink**, for example into your dotfiles, hanko writes to its target.

## The identity file

```ini title="~/.gitconfig-work"
# Managed by hanko (profile "work"). Changes here are overwritten.
[user]
	name = "Mara Lind"
	email = "mara@work.example"
[core]
	sshCommand = ssh -i ~/.ssh/id_ed25519_work -o IdentitiesOnly=yes
```

An existing `~/.gitconfig-<short name>` without this header is not hanko's file, and hanko never overwrites it.

## Backups

Before every change, hanko creates `~/.gitconfig.bak-<YYYYMMDD-HHMMSS>`. If nothing changes, it writes nothing and makes no backup.

Only the newest one stays: your file as it was before your last change that worked. When hanko links a mate companion by itself, that backup stays. hanko deletes its older ones, but no copy with another name. To
keep a state for longer, copy the file yourself, for example to `~/.gitconfig.mine`.
hanko always writes a temporary file first and then renames it, so even a crash does not leave a half-written file.

## Outside the block

Only two actions change `~/.gitconfig` outside the block. You start both yourself, and both make a backup first:

1. **Setting the default identity** (`hanko global set`) writes `[user]` with `git config --file`. A new
   section goes above all rules for folders. If another file sets the identity and Git reads it later, hanko says so and changes nothing.
2. **Adopting a rule of your own** (`hanko adopt`) removes the old section and moves it into the block.
