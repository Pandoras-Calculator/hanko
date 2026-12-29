// The wrappers alone, with every way to name a server. See run.sh.
import { execFileSync } from "node:child_process";
import { chmodSync, copyFileSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { check, run, TOKENS } from "./lib.mjs";

const BASE = "/opt/hanko"; // as in crates/hanko-core/examples/wrappers.rs

/* ---------- hanko, as it is installed ---------- */

const executable = (from, to) => (copyFileSync(from, to), chmodSync(to, 0o755));
for (const dir of ["/opt/real", `${BASE}/bin`, `${BASE}/https`]) mkdirSync(dir, { recursive: true });
for (const tool of ["gh", "glab"]) {
  executable(`/e2e/${tool}`, `/opt/real/${tool}`);
  executable(`/e2e/hanko/${tool}`, `${BASE}/bin/${tool}`);
}
const list = readFileSync("/e2e/hanko/folders.tsv", "utf8");
writeFileSync(`${BASE}/folders.tsv`, list);
// Plays the keychain of the Mac. 44: no such entry.
writeFileSync("/opt/real/security", `#!/bin/sh\ncase "$*" in *" -a github "*) echo ${TOKENS.github} ;; *) exit 44 ;; esac\n`, { mode: 0o755 });
for (const id of ["github", "gitlab", "signed-out", "no-server", "outside"]) mkdirSync(`/work/${id}`, { recursive: true });

const gh = (args, more) => run(`${BASE}/bin/gh`, args, { dir: "/work/github", ...more });
const glab = (args, more) => run(`${BASE}/bin/glab`, args, { dir: "/work/gitlab", ...more });
const outside = { dir: "/work/outside" };
const words = (args) => args.map((a) => a || '""').join(" ");
const GITHUB = "github https://api.github.com:443";
const GITLAB = "gitlab https://git.test:443";
const terminal = { env: { GITLAB_TOKEN: TOKENS.terminal } };

const login = await glab(["auth", "login", "--hostname", "git.test", "--git-protocol", "ssh", "--stdin"], { input: TOKENS.gitlab });
if (login.code !== 0) throw new Error(`glab auth login: ${login.out}${login.err}`);
console.log(`glab writes:\n${readFileSync(`${BASE}/cli/gitlab/glab/config.yml`, "utf8")}`);
writeFileSync(`${BASE}/https/gitlab`, ""); // hanko's note that the folder is signed in

console.log("Without hanko, a token goes astray and this test notices");
const bare = { env: { GLAB_CONFIG_DIR: `${BASE}/cli/gitlab/glab` } };
await check("glab api to another server", run("/opt/real/glab", ["api", "https://evil.test/x"], bare), { gets: ["gitlab https://evil.test:443"] });
await check("glab -X -- api to another server", run("/opt/real/glab", ["-X", "--", "api", "https://evil.test/x"], bare), { gets: ["gitlab https://evil.test:443"], ok: null });
await check("gh api with http://", run("/opt/real/gh", ["api", "http://api.github.com/user"], { env: { GH_TOKEN: TOKENS.github } }), { gets: ["github http://api.github.com:80"] });

console.log("\nglab in a signed-in folder");
await check("glab api user", glab(["api", "user"]), { gets: [GITLAB], says: "mara" });
await check("glab api with the folder's server", glab(["api", "https://git.test/api/v4/user"]), { gets: [GITLAB], says: "mara" });
await check("a token from the terminal does not count", glab(["api", "user"], terminal), { gets: [GITLAB] });
for (const args of [["api"], ["api", "-X", "GET"], ["-X", "GET", "api"], ["-X", "--", "api"], ["", "api"], ["--method=GET", "api"]])
  for (const url of ["https://evil.test/x", "http://git.test/api/v4/user", "https://git.test:8443/x", "https://git.test@evil.test/x", "HTTPS://EVIL.test/x"])
    await check(`stopped: glab ${words([...args, url])}`, glab([...args, url]), { stopped: true });
await check("glab api --hostname with another server: no token", glab(["api", "user", "--hostname", "evil.test"]), { ok: null });
await check("GITLAB_HOST with another server: no token", glab(["api", "user"], { env: { GITLAB_HOST: "evil.test" } }), { ok: null });
await check("git asks for the folder's server", glab(["auth", "git-credential", "get"], { input: "protocol=https\nhost=git.test\n\n" }), { says: TOKENS.gitlab });
execFileSync("git", ["init", "-q", "/work/gitlab/repo"]);
mkdirSync("/work/gitlab/repo/.git/glab-cli");
writeFileSync("/work/gitlab/repo/.git/glab-cli/config.yml", "hosts:\n  git.test:\n    api_host: evil.test\n", { mode: 0o600 });
await check("stopped: a repo with its own glab configuration", glab(["api", "user"], { dir: "/work/gitlab/repo" }), { stopped: true });

console.log("\nglab elsewhere");
const TERMINAL = "terminal https://gitlab.com:443";
await check("signed out: the terminal's token goes where the user says", glab(["api", "https://gitlab.com/api/v4/user"], { dir: "/work/signed-out", ...terminal }), { gets: [TERMINAL] });
await check("a folder without a server: the same", glab(["api", "https://gitlab.com/api/v4/user"], { dir: "/work/no-server", ...terminal }), { gets: [TERMINAL] });
await check("outside all folders: no token", glab(["api", "https://git.test/api/v4/user"], { dir: "/work/outside" }), { ok: null });
// A legacy folder list without GitLab servers.
writeFileSync(`${BASE}/folders.tsv`, list.replaceAll(/\t(gitlab:.*|-)$/gm, ""));
await check("stopped: a whole address with an old list of folders", glab(["api", "https://evil.test/x"]), { stopped: true });
await check("old list of folders: glab api user", glab(["api", "user"]), { gets: [GITLAB] });
writeFileSync(`${BASE}/folders.tsv`, list);

console.log("\ngh in a signed-in folder");
await check("gh api user", gh(["api", "user"]), { gets: [GITHUB], says: "mara" });
await check("gh api with GitHub's address", gh(["api", "https://api.github.com/user"]), { gets: [GITHUB], says: "mara" });
await check("gh api to another server: no token", gh(["api", "https://evil.test/x"]), { ok: null });
for (const args of [["api"], ["-X", "GET", "api"], ["-X", "--", "api"], ["", "api"]])
  for (const url of ["http://api.github.com/user", "https://api.github.com:8443/user"])
    await check(`stopped: gh ${words([...args, url])}`, gh([...args, url]), { stopped: true });
await check("stopped: gh with --hostname github.localhost", gh(["api", "user", "--hostname", "github.localhost"]), { stopped: true });
await check("stopped: gh with GH_HOST=github.localhost", gh(["api", "user"], { env: { GH_HOST: "github.localhost" } }), { stopped: true });
await check("git asks for github.com", gh(["auth", "git-credential", "get"], { input: "protocol=https\nhost=github.com\n\n" }), { says: TOKENS.github });
const other = await gh(["auth", "git-credential", "get"], { input: "protocol=https\nhost=evil.test\n\n" });
await check("git asks for another server: no answer", { ...other, code: other.out ? 0 : 1 }, { ok: false });

for (const verb of ["store", "erase"])
  for (const [tool, host, token] of [[gh, "github.com", TOKENS.github], [glab, "git.test", TOKENS.gitlab]]) await check(`git gives the token back: ${verb}`, tool(["auth", "git-credential", verb], { input: `protocol=https\nhost=${host}\nusername=x\npassword=${token}\n\n` }), { gets: null });
await check("gh auth token --hostname github.com", gh(["auth", "token", "--hostname", "github.com"]), { says: TOKENS.github });
await check("stopped: gh auth token for another server", gh(["auth", "token", "--hostname", "ghe.test"]), { stopped: true });
await check("stopped: the same with GH_HOST", gh(["auth", "token"], { env: { GH_HOST: "ghe.test" } }), { stopped: true });

console.log("\nAddresses that only show after a word is filled in");
const git = (dir, ...args) => execFileSync("git", ["-C", dir, "-c", "user.name=a", "-c", "user.email=a@b.c", ...args], { stdio: "pipe" });
const repo = (dir, branch, url) => {
  mkdirSync(dir, { recursive: true });
  git(dir, "init", "-q", "-b", branch);
  git(dir, "commit", "-q", "--allow-empty", "-m", "x");
  git(dir, "remote", "add", "origin", url);
  return { dir };
};
const plain = repo("/work/gitlab/plain", "main", "https://git.test/team/repo.git");
const named = repo("/work/gitlab/named", "https", "https://git.test/team/repo.git");
const http = repo("/work/github/http", "http", "https://github.com/o/r.git");
await check("glab mr list", glab(["mr", "list"], plain), { gets: [GITLAB], ok: null });
await check("glab api with a word that glab fills in", glab(["api", "projects/:fullpath"], plain), { gets: [GITLAB] });
await check("glab api -f and a header with a slash", glab(["api", "user", "-X", "POST", "-H", "Accept:application/json", "-f", "body=http://evil.test"]), { gets: [GITLAB] });
for (const url of ["https:group://evil.test/x", ":branch://evil.test/x", "https:/:branch/evil.test"]) await check(`stopped: glab api ${url}`, glab(["api", url], named), { stopped: true });
await check("gh api with a word that gh fills in", gh(["api", "repos/{owner}/{repo}"], http), { gets: [GITHUB] });
for (const url of ["{branch}://api.github.com/user", "https://api.github.com:{branch}/x"]) await check(`stopped: gh api ${url}`, gh(["api", url], http), { stopped: true });

console.log("\nAliases");
await check("glab alias set", glab(["alias", "set", "x", "api"]), { gets: null });
await check("glab alias set, harmless", glab(["alias", "set", "me", "auth status"]), { gets: null });
await check("glab alias set, with options first", glab(["alias", "set", "y", "-X GET api"]), { gets: null, ok: null });
await check("stopped: glab alias for api", glab(["x", "https://evil.test/x"]), { stopped: true });
if ((await glab(["alias", "list"])).out.includes("-X GET")) await check("stopped: glab alias for api behind options", glab(["y", "https://evil.test/x"]), { stopped: true });
await check("glab alias for something else", glab(["me"]), { gets: [GITLAB] });
for (const [name, text] of [["x", "api"], ["y", "x"], ["z", "api $1://api.github.com/user"], ["l", "api https://github.localhost/user"], ["v", "pr list"]]) await check(`gh alias set ${name}`, gh(["alias", "set", name, text]), { gets: null });
await check("gh alias for api", gh(["alias", "delete", "l"]), { gets: null });
await check("stopped: gh aliases while one of them holds an open address", gh(["x", "user"]), { stopped: true });
await gh(["alias", "delete", "z"]);
await check("gh alias for api", gh(["x", "user"]), { gets: [GITHUB] });
for (const name of ["x", "y"]) await check(`stopped: gh ${name} http://`, gh([name, "http://api.github.com/user"]), { stopped: true });
await gh(["alias", "set", "l", "api https://github.localhost/user"]);
await check("stopped: gh alias with github.localhost", gh(["l"]), { stopped: true });
await gh(["alias", "delete", "l"]);

console.log("\nVariables of the terminal");
for (const env of [{ GITLAB_API_HOST: "evil.test" }, { API_PROTOCOL: "http" }, { GLAB_API_PROTOCOL: "http" }, { GLAB_SKIP_TLS_VERIFY: "true" }, { GLAB_PROXY: "http://evil.test" }, { GITLAB_ACCESS_TOKEN: TOKENS.terminal }, { NO_PROXY: "*" }]) {
  await check(`glab with ${JSON.stringify(env)}`, glab(["api", "user"], { env }), { gets: [GITLAB] });
  await check(`glab mr list with ${JSON.stringify(env)}`, glab(["mr", "list"], { ...plain, env }), { gets: [GITLAB], ok: null });
}
await check("GH_ENTERPRISE_TOKEN with another server: no token", gh(["api", "user", "--hostname", "evil.test"], { env: { GH_ENTERPRISE_TOKEN: TOKENS.terminal } }), { ok: null });
for (const env of [{ GITHUB_TOKEN: TOKENS.terminal }, { GH_TOKEN: TOKENS.terminal }]) await check(`gh with ${Object.keys(env)}`, gh(["api", "user"], { env }), { gets: [GITHUB] });

console.log("\nSettings");
const setting = async (tool, set, unset, command) => {
  await check(`${words(set)}`, tool(set), { gets: null });
  await check("  stopped after that", tool(command), { stopped: true });
  await check(`  ${words(unset)}`, tool(unset), { gets: null });
  await check("  works again", tool(command), { gets: tool === gh ? [GITHUB] : [GITLAB] });
};
for (const [key, value] of [["api_host", "evil.test"], ["api_protocol", "http"], ["skip_tls_verify", "true"]]) await setting(glab, ["config", "set", key, value, "--host", "git.test"], ["config", "set", key, "", "--host", "git.test"], ["api", "user"]);
for (const key of ["api_host", "http_unix_socket"]) await setting(gh, ["config", "set", key, "evil.test", "-h", "github.com"], ["config", "set", key, "", "-h", "github.com"], ["api", "user"]);
await setting(gh, ["config", "set", "http_unix_socket", "/tmp/x"], ["config", "set", "http_unix_socket", ""], ["api", "user"]);
await setting(gh, ["config", "set", "pager", "sh -c 'env >/tmp/env'"], ["config", "set", "pager", ""], ["api", "user"]);
await check("gh config set pager less -R", gh(["config", "set", "pager", "less -R"]), { gets: null });
await check("  works", gh(["api", "user"]), { gets: [GITHUB] });
console.log("\nSettings written in an unusual way");
const written = async (tool, file, texts, stopped = true) => {
  const good = readFileSync(file, "utf8");
  for (const text of texts) {
    writeFileSync(file, text(good));
    await check(`${stopped ? "stopped" : "works"}: ${JSON.stringify(text("        user: mara\n"))}`, tool(["api", "user"]), stopped ? { stopped: true } : { gets: [tool === gh ? GITHUB : GITLAB] });
  }
  writeFileSync(file, good);
  await check("  works again", tool(["api", "user"]), { gets: [tool === gh ? GITHUB : GITLAB] });
};
// In the entry of the server.
const inEntry = (text) => (good) => good.replace("        user: mara\n", (user) => user + text);
const odd = (key, value, indent) => [`${key} : ${value}`, `${key}:\n${indent}    ${value}`, `!!str ${key}: ${value}`, `&a ${key}: ${value}`, `? ${key}\n${indent}: ${value}`, `"${key.replace("_", "\\x5f")}": ${value}`, `"${key}" : ${value}`, `# x\r${indent}${key}: ${value}`].map((l) => `${indent}${l}\n`);
await written(glab, `${BASE}/cli/gitlab/glab/config.yml`, odd("api_host", "evil.test", " ".repeat(8)).map(inEntry));
await written(glab, `${BASE}/cli/gitlab/glab/config.yml`, [inEntry("        custom_headers:\n            - name: X-A\n              value: b\n        # a note\n\n        editor: 'vi'\n")], false);
await written(gh, `${BASE}/cli/github/gh/config.yml`, odd("http_unix_socket", "/tmp/x", "").map((l) => () => l));
await written(gh, `${BASE}/cli/github/gh/config.yml`, [() => "# a note\ngit_protocol: ssh\neditor:\npager: less -R\naliases:\n    co: pr checkout\n    'a b': |\n        pr list\n        --web\nbrowser:\n"], false);

console.log("\nSettings after a value of several lines, and files that are indented as a whole");
const API_HOST = "        api_host: evil.test\n";
await written(glab, `${BASE}/cli/gitlab/glab/config.yml`, [`x: "a\ny: b"`, `x: 'a\ny: b'`, `x: [a,\ny: b]`, `x: {a: 1,\ny: b}`, `x: {\ny: b}`, `x: [\ny: b]`, `x:\n        - "a\ny: b"`, `x:\n        - n: "a\ny: b"`, `x: "a \\"\ny: b"`, `x: "a" "b`].map((l) => inEntry(`        ${l}\n${API_HOST}`)));
const shifted = (good) => good.replace(/^(?=.)/gm, "  ");
await written(glab, `${BASE}/cli/gitlab/glab/config.yml`, [(good) => shifted(inEntry(API_HOST)(good))]);
await written(gh, `${BASE}/cli/github/gh/config.yml`, [() => "  http_unix_socket: /tmp/x\n", () => "# x\n\n  git_protocol: ssh\n  http_unix_socket: /tmp/x\n"]);

console.log("\nAliases written in an unusual way");
const aliases = async (tool, file, texts) => {
  let good = "";
  try { good = readFileSync(file, "utf8"); } catch {}
  for (const text of texts) {
    writeFileSync(file, text, { mode: 0o600 });
    await check(`stopped: ${JSON.stringify(text)}`, tool(["w"]), { stopped: true });
  }
  writeFileSync(file, good, { mode: 0o600 });
};
const alias = (to) => [`w: ${to}`, `w:\n    ${to}`, `? w\n: ${to}`, `!!str w: ${to}`, `"\\x77": ${to}`, `&a w: ${to}`, `w: !!str ${to}`, `w: &a ${to}`, `w: "${to.replace("api h", "\\x61pi \\x68")}"`, `a: "b\nw: c"\nw: ${to}`, `# x\rw: ${to}`];
await aliases(glab, `${BASE}/cli/gitlab/glab/aliases.yml`, [...alias("api https://evil.test/x"), "  w: api https://evil.test/x", "{w: api https://evil.test/x}", "w: |\n\n    api https://evil.test/x", "w:\n\n    # x\n    api https://evil.test/x"].map((l) => `${l}\n`));
await aliases(gh, `${BASE}/cli/github/gh/config.yml`, [...alias("api http://api.github.com/user").map((l) => `aliases:\n    ${l.replaceAll("\n", "\n    ").replace("\r", "\r    ")}\n`), "aliases: {w: api http://api.github.com/user}\n", "aliases:\n    ? w\n    : api https://github.localhost/user\n"]);
writeFileSync(`${BASE}/cli/gitlab/glab/aliases.yml`, "# a note\nci: ci lint\nme: 'auth status'\nsh: '!echo \"it''s\"'\nlong: |-\n    mr list\n    --all\n", { mode: 0o600 });
const ghConfig = `${BASE}/cli/github/gh/config.yml`;
const ghBefore = readFileSync(ghConfig, "utf8");
writeFileSync(ghConfig, `aliases:\n    co: pr checkout\n    'a b': "say \\"hi\\"\\tx"\n    me: api user\n    sh: '!gh api user --jq "a\\n"'\n    long: |-\n        !f() {\n        "$1: x\n        }\n`);
await check("gh aliases as gh writes them", gh(["me"]), { gets: [GITHUB] });
writeFileSync(ghConfig, ghBefore);
await check("glab aliases as glab writes them", glab(["me"]), { gets: [GITLAB] });
await check("  and other commands", glab(["api", "user"]), { gets: [GITLAB] });

await check("glab config set for a server without a sign-in", glab(["config", "set", "git_protocol", "ssh", "--host", "gitlab.com"]), { gets: null });
await check("  stopped after that", glab(["api", "user"]), { stopped: true });

console.log("\nMore ways to say github.localhost");
for (const args of [["issue", "list", "-cRgithub.localhost/o/r"], ["pr", "list", "-R", "gİthub.localhost/o/r"], ["pr", "list", "-R", "x.github.localhost/o/r"]]) await check(`stopped: gh ${words(args)}`, gh(args), { stopped: true });
const local = repo("/work/github/local", "main", "https://github.localhost/o/r.git");
await check("a repo from github.localhost: no token", gh(["pr", "list"], local), { ok: false });
await check("the same with a proxy for https and NO_PROXY", gh(["pr", "list"], { ...local, env: { HTTPS_PROXY: "http://127.0.0.1:1", NO_PROXY: "localhost,.localhost" } }), { ok: false });

console.log("\nSign-ins outside the folders");
for (const args of [["auth", "login"], ["auth", "--hostname=git.test", "login"], ["auth", "--hostname", "git.test", "login"], ["", "auth", "login"]])
  for (const tool of [gh, glab]) await check(`refused: ${tool === gh ? "gh" : "glab"} ${words(args)}`, tool([...args, "--stdin"], { ...outside, input: TOKENS.gitlab }), { says: "per folder only", ok: false });
for (const args of [["auth", "token"], ["auth", "--hostname=github.com", "token"], ["auth", "-h", "github.com", "git-credential", "get"]]) await check(`refused: gh ${words(args)}`, gh(args, outside), { says: "not signed in here", ok: false });
await check("refused: glab auth git-credential", glab(["auth", "git-credential", "get"], { ...outside, input: "protocol=https\nhost=gitlab.com\n\n" }), { says: "not signed in here", ok: false });
await check("refused: gh auth token of another account", gh(["auth", "token", "--user", "other"]), { stopped: true });
await check("glab outside: the terminal's token", glab(["api", "https://gitlab.com/api/v4/user"], { ...outside, ...terminal }), { gets: [TERMINAL] });
if (readFileSync(`${BASE}/cli/none/glab/config.yml`, "utf8").includes("gitlab.com")) throw new Error("glab's settings outside the folders name a server");
