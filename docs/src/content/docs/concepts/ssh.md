---
title: SSH keys
description: A separate key for each folder, created and checked by hanko.
sidebar:
  order: 2
---

Every folder can have its own SSH key. hanko adds it to the identity file:

```ini
[core]
	sshCommand = ssh -i ~/.ssh/id_ed25519_work -o IdentitiesOnly=yes
```

With `IdentitiesOnly=yes`, ssh offers only this key instead of trying every key in the agent. That way you do not end up on your work
server with your private account.

One exception: if `~/.ssh/config` names an `IdentityFile` for the server, or for all servers with `Host *`, ssh offers that key,
too: after the folder's key, or even before it if the agent has it. If the server lets you in with the other key, Git works with that account.
`hanko check` fails then and names the key that was used.

If `~/.ssh/config` uses `ControlMaster`, ssh keeps connections open and uses them again without looking at the key. Two folders with different
keys on one server then share an account, and `hanko check` does not notice. To turn it off for the server, put this at the top of the file. `Host *` at the end keeps the lines below it working for all servers:

```ini title="~/.ssh/config"
Host gitlab.work.example
  ControlPath none
Host *
```

## New keys

- hanko creates **ed25519** keys in `~/.ssh/id_ed25519_<short name>`.
- **hanko never overwrites an existing key.**
- New keys have **no passphrase**, because hanko could not pass one to `ssh-keygen` safely. Anyone who copies the file can use it to
  sign in. The terminal and the app therefore show you how to set a passphrase and store it in the keychain:

```sh
ssh-keygen -p -f ~/.ssh/id_ed25519_work
ssh-add --apple-use-keychain ~/.ssh/id_ed25519_work
```

```ini title="~/.ssh/config"
Host *
  UseKeychain yes
  AddKeysToAgent yes
```

## Reuse a key

Use `--ssh-key <path>` with `hanko add`, or pick a key in the app. The app lists the keys in `~/.ssh` and those of your other folders, and
accepts any other path. On a Git server, a key belongs to exactly one account, so a second account on the same server needs its own key.

If an app such as 1Password keeps the private key, save its public key as a file and use that one, for example
`--ssh-key ~/.ssh/work.pub`. ssh then gets the private key from the SSH agent of the app.

The path of a key cannot contain spaces, because Git passes it to a shell. The folder itself can.

## Repos with an https address

Git uses the key only for addresses like `git@host:team/api.git`. For `https://…`, it uses the [sign-in of the folder](../glab-gh/#git-over-https),
if there is one and `hanko shell install` is set up.

Otherwise, Git takes another sign-in, maybe of another account, such as one stored on your Mac. To use the key instead, give the repo an SSH address:

```sh
git remote set-url origin git@gitlab.work.example:team/api.git
```

## How hanko checks the connection

`hanko check` runs `ssh -T git@<host>` with the folder's key, using `BatchMode=yes` and `StrictHostKeyChecking=yes`. If most repos in
the folder reach the server on another port or as `ssh.<host>`, hanko uses that address:

- hanko **does not trust any server on first contact** and writes nothing to `~/.ssh/known_hosts`.
- For **github.com** and **gitlab.com**, hanko includes the published ed25519 host keys, also for
  `ssh.github.com` and `altssh.gitlab.com` on port 443.
- Other servers must already be in `~/.ssh/known_hosts`. If one is missing, hanko explains how to verify and confirm its fingerprint.
- With a **jump host**, your own SSH settings count on the way there, as for Git. hanko never answers a question for you.

## Adopted rules with their own sshCommand

If your own rule already has a `core.sshCommand` with extra options such as `-o ProxyJump=…`, changing the key replaces only the path and
keeps the other options. hanko cannot safely rewrite relative key paths or paths with quotes or variables such as `$HOME`. It shows such
rules with a note but does not adopt them.
