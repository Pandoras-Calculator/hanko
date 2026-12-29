# Changelog

While hanko is at 0.x, a new minor version can contain breaking changes.

## Unreleased

## 0.8.0 – 2026-12-29

GitLab folders now have a sign-in of their own, as GitHub folders do. hanko moves your sign-ins by itself, the first time you run `hanko` or open
the app.

This version is also stricter about where the token of a folder may go. Please update. If you used gh or glab in a folder with settings, aliases or
addresses that lead to another server, replace the token of that folder. Once hanko 0.7.0 notices this version, it blocks `gh` and `glab` until you
run `hanko upgrade`.

### Breaking

- If you signed in to a GitLab folder with glab in the browser, please sign in again: `hanko login`. glab keeps renewing such a token, so hanko cannot move it.
- In a folder, `gh auth login` and `glab auth login` now start hanko's sign-in: the page for a token opens and you paste it. `auth logout` signs
  out only this folder. A token in stdin works, too (`--with-token` or `--stdin`). The browser sign-in without a token is no longer possible.
- `gh` and `glab` need hanko to run in the terminal. If you delete hanko without `hanko uninstall`, they stop with a message.
- If you go back to hanko 0.7, sign in to your GitLab folders again.

### Added

- Folders on the same GitLab server can use different accounts.
- Docker can use the sign-in of a GitLab folder for its container registry. Run `glab auth configure-docker` in the folder once. Then `docker` gets
  the token of the folder it runs in, and only for the registries of that folder's server.
- `hanko login` has the new options `--scopes`, for more permissions on the page for a token, and `--git-protocol`. In a folder,
  `gh auth login` has them, too; `glab auth login` has `--git-protocol`.
- `gh auth refresh` and `gh auth switch` in a folder name the command that works there.
- `hanko check` also looks at names and at every worktree. It names repos that it could not check.
- `hanko which` says if a repo replaces a part of the identity, and if Git uses an SSH command whose key hanko cannot name. With `--json`, these
  are the new fields `repoSets` and `otherSshCommand`. Folders have the new field `behindLink`.
- The app says if a folder is a link that Git does not follow, and shows an SSH command of your own.
- `hanko status --json` has the new fields `security` and `blocked`.
- `hanko logout` and the app say so if a token from an older version may still be in the keychain. With `--json`, `logout` has the new field
  `warning`.

### Changed

- In a GitLab folder, `glab` always asks the folder's server, whatever its settings and variables say. If a command names another server, `glab`
  runs without a token.
- In a folder that is signed in, `gh` stops if a setting such as `api_host` leads to another server. The message says what to do.
- `gh` and `glab` now also look for a new version of hanko, in the background and at most once a day. So scripts and coding agents notice, too,
  if your version is not safe. `HANKO_NO_UPDATE_CHECK=1` turns this off.
- `hanko login --open` goes on and shows the address if the page cannot be opened.
- hanko no longer names an SSH key if it cannot say for sure which one the command uses, or if the command could also start another
  program. In `--json`, `sshKey` is then `null`.
- An SSH command in a repo without `IdentitiesOnly=yes` counts as different from the folder’s, because ssh may then use other keys.
- hanko does not adopt a rule whose name or email has invisible characters.

### Fixed

- Signing in again no longer sets the Git protocol of gh back to SSH.
- When hanko adopts a rule, it leaves all other lines of `~/.gitconfig` exactly as they are.
- `hanko uninstall` and `hanko remove` make a backup of identity files to which you added settings of your own. With `--json`, `remove` names it
  in the new field `backup`.
- A new short name keeps the permissions of the identity file.
- `hanko rm` keeps the file of an adopted rule in every case.
- `hanko link` and **Activate** in the app warn you about repos that set their own email.
- If a sign-out fails when you change the server of a folder, the old sign-in no longer stays with the folder.
- The form for a new folder clears the token when you switch between GitHub and GitLab.
- hanko no longer damages a rule in its block of `~/.gitconfig` if you wrote it by hand and its folder contains `"` or `\`.
- Signing in no longer says that it removed a global GitLab sign-in if there was none.
- If `hanko adopt` fails and `~/.gitconfig` cannot be put back, the message now says so.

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
