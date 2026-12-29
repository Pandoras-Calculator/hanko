# Changelog

While hanko is at 0.x, a new minor version can contain breaking changes.

## Unreleased

### Added

- `hanko status --json` has the new fields `security` and `blocked`.

### Changed

- `gh` and `glab` now also look for a new version of hanko, in the background and at most once a day. So scripts and coding agents notice, too,
  if your version is not safe. `HANKO_NO_UPDATE_CHECK=1` turns this off.

### Fixed

- hanko no longer damages a rule in its block of `~/.gitconfig` if you wrote it by hand and its folder contains `"` or `\`.
- Signing in no longer says that it removed a global GitLab sign-in if there was none.
- If `hanko login` stops because of a glab setting, the sign-in that the folder had stays.
- `hanko logout` and the app say so if the GitLab token stays in the keychain because glab may still use it. The usual
  `XDG_CONFIG_HOME="${XDG_CONFIG_HOME:-$HOME/.config}"` in a shell file no longer keeps it there. With `--json`, `logout` has the new field `warning`.
- Without a sign-in in the folder, `glab auth git-credential` works again with a token from the terminal, such as `GITLAB_TOKEN`.
- `hanko check` and `hanko activate` count a repo and its worktrees as one if they use the same settings.
- If `hanko adopt` fails and `~/.gitconfig` cannot be put back, the message now says so.
- `hanko which` shows characters that cannot be seen in a name as `<U+202E>` again, with the brackets.

### Security

- The glab wrapper also stops for settings at the top level of glab's file, such as `skip_tls_verify`, if you signed in with glab itself.
- The wrappers no longer skip their checks if `config` or `alias` is only the value of an option, as in `glab --input config api user`.
- hanko no longer names an SSH key if the command could start another program after it.
- `gh` and `glab` also stop if a setting such as `api_host` or `pager` is written in a way that hanko could not read, for example with its
  value in the next line. Before, hanko overlooked it, and the token could go to another server or program.
  The same goes for aliases.

## 0.7.1 – 2026-12-28

This version makes sign-ins stricter. In 0.7.0, some settings, aliases and addresses could send the token of a folder to another server.
Please update, and replace your token if you used such a setting.
Once hanko 0.7.0 notices this version, it blocks `gh` and `glab` until you run `hanko upgrade`.

### Added

- `hanko check` also looks at names and at every worktree. It names repos that it could not check.
- `hanko which` says if a repo replaces a part of the identity, and if Git uses an SSH command whose key hanko cannot name. With `--json`, these
  are the new fields `repoSets` and `otherSshCommand`. Folders have the new field `behindLink`.
- The app says if a folder is a link that Git does not follow, and shows an SSH command of your own.

### Changed

- In a folder that is signed in, `gh` and `glab` stop if an alias for `api` or a setting such as `api_host` could send the token elsewhere. The
  message says what to do. gh also stops if its `pager`, `editor` or `browser` is a program that hanko does not know. You can still set these in
  the terminal, for example with `GH_PAGER`.
- hanko no longer names an SSH key if it cannot say for sure which one the command uses. In `--json`, `sshKey` is then `null`.
- An SSH command in a repo without `IdentitiesOnly=yes` counts as different from the folder’s, because ssh may then use other keys.
- hanko does not adopt a rule whose name or email has invisible characters.

### Fixed

- `hanko uninstall` and `hanko remove` make a backup of identity files to which you added settings of your own. With `--json`, `remove` names it
  in the new field `backup`.
- A new short name keeps the permissions of the identity file.
- `hanko rm` keeps the file of an adopted rule in every case.
- `hanko link` and **Activate** in the app warn you about repos that set their own email.
- If a sign-out fails when you change the server of a folder, the old sign-in no longer stays with the folder.
- The form for a new folder clears the token when you switch between GitHub and GitLab.

### Security

- The token of a folder goes only to the server of that folder. Before, some addresses, aliases, settings and variables could send it to another
  one, also when hanko itself called `gh` or `glab`.
- `glab` no longer finds the GitLab token of one folder outside of it or in another folder.
- `gh auth token` no longer shows the token of another account or another server in a folder.
- `hanko check` no longer reports a working SSH connection if the server did not let you in.
- `hanko check` and `hanko which` no longer miss repos that hide their own name, email or SSH command.

### Hardening

- Names from repos, files and servers can no longer look like messages of hanko in the terminal.
- hanko deletes files in its data folder only if they are its own.

## 0.7.0 – 2026-12-28

### Added

- Give each folder on your Mac its own Git name, email and SSH key. Set it up in the app or from the terminal.
- Sign in to GitHub or GitLab per folder. `gh`, `glab` and Git over HTTPS use the folder’s account where supported.
- Run `hanko which` to see which identity applies, or `hanko check --all` to find repos that use a different email or SSH key.
- Use `--json` to read results in scripts.
