// The wrappers alone, with every way to name a server. See run.sh.
import { execFileSync } from "node:child_process";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { check, keep, run, TOKENS } from "./lib.mjs";

const BASE = "/opt/hanko";

/* ---------- hanko, as it is installed ---------- */

const installed = await run("/usr/local/bin/hanko", ["shell", "install"], { env: { HANKO_DATA_DIR: BASE, HANKO_NO_UPDATE_CHECK: "1" } });
if (installed.code !== 0) throw new Error(`hanko shell install: ${installed.out}${installed.err}`);
const list = "/work/github/\tgithub\tgithub.com\n/work/gitlab/\tgitlab\tgitlab:git.test\n/work/signed-out/\tsigned-out\tgitlab:git.test\n/work/no-server/\tno-server\t-\n";
writeFileSync(`${BASE}/folders.tsv`, list);
keep({ "hanko-gh github": TOKENS.github, "hanko-glab gitlab@git.test": TOKENS.gitlab });
for (const id of ["github", "gitlab", "signed-out", "no-server", "outside"]) mkdirSync(`/work/${id}`, { recursive: true });

const quiet = (more) => ({ ...more, env: { HANKO_NO_UPDATE_CHECK: "1", ...more?.env } });
const gh = (args, more) => run(`${BASE}/bin/gh`, args, { dir: "/work/github", ...quiet(more) });
const glab = (args, more) => run(`${BASE}/bin/glab`, args, { dir: "/work/gitlab", ...quiet(more) });
const outside = { dir: "/work/outside" };
const words = (args) => args.map((a) => a || '""').join(" ");
const GITHUB = "github https://api.github.com:443";
const GITLAB = "gitlab https://git.test:443";
const terminal = { env: { GITLAB_TOKEN: TOKENS.terminal } };

console.log("Without hanko, a token goes astray and this test notices");
const bare = { env: { GLAB_CONFIG_DIR: "/tmp/bare", GITLAB_TOKEN: TOKENS.gitlab, GITLAB_HOST: "git.test" } };
await check("glab api to another server", run("/usr/local/bin/glab", ["api", "https://evil.test/x"], bare), { gets: ["gitlab https://evil.test:443"] });
await check("glab -X -- api to another server", run("/usr/local/bin/glab", ["-X", "--", "api", "https://evil.test/x"], bare), { gets: ["gitlab https://evil.test:443"], ok: null });
await check("gh api with http://", run("/usr/local/bin/gh", ["api", "http://api.github.com/user"], { env: { GH_TOKEN: TOKENS.github } }), { gets: ["github http://api.github.com:80"] });

console.log("\nglab in a signed-in folder");
await check("glab api user", glab(["api", "user"]), { gets: [GITLAB], says: "mara" });
await check("glab api with the folder's server", glab(["api", "https://git.test/api/v4/user"]), { gets: [GITLAB], says: "mara" });
await check("glab auth status", glab(["auth", "status"]), { gets: [GITLAB], says: "mara" });
await check("glab mr view of another server's address: no token", glab(["mr", "view", "https://evil.test/a/b/-/merge_requests/1"]), { ok: null });
await check("glab -R with another server: no token", glab(["mr", "list", "-R", "https://evil.test/a/b"], terminal), { ok: null });
await check("a token from the terminal does not count", glab(["api", "user"], terminal), { gets: [GITLAB] });
for (const args of [["api"], ["api", "-X", "GET"], ["-X", "GET", "api"], ["-X", "--", "api"], ["", "api"], ["--method=GET", "api"]])
  for (const url of ["https://evil.test/x", "http://git.test/api/v4/user", "https://git.test:8443/x", "https://git.test@evil.test/x", "HTTPS://EVIL.test/x"])
    await check(`stopped: glab ${words([...args, url])}`, glab([...args, url]), { stopped: true });
await check("glab api --hostname with another server: no token", glab(["api", "user", "--hostname", "evil.test"]), { ok: null });
await check("GITLAB_HOST with another server does not count", glab(["api", "user"], { env: { GITLAB_HOST: "evil.test" } }), { gets: [GITLAB] });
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
await check("stopped: glab api user", glab(["api", "user"]), { stopped: true });
await check("stopped: gh, in a GitLab folder", gh(["api", "user"], { dir: "/work/gitlab" }), { stopped: true });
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
await check("stopped: gh alias with an open address", gh(["z", "http"]), { stopped: true });
await check("another alias next to it", gh(["x", "user"]), { gets: [GITHUB] });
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
  if (tool === gh) await check("  stopped after that", tool(command), { stopped: true });
  else await check("  still only the folder's server, over https", tool(command), { gets: [GITLAB] });
  await check(`  ${words(unset)}`, tool(unset), { gets: null });
  await check("  works again", tool(command), { gets: tool === gh ? [GITHUB] : [GITLAB] });
};
for (const [key, value] of [["api_host", "evil.test"], ["api_protocol", "http"], ["skip_tls_verify", "true"]]) await setting(glab, ["config", "set", key, value, "--host", "git.test"], ["config", "set", key, "", "--host", "git.test"], ["api", "user"]);
for (const key of ["api_host", "http_unix_socket"]) await setting(gh, ["config", "set", key, "evil.test", "-h", "github.com"], ["config", "set", key, "", "-h", "github.com"], ["api", "user"]);
await setting(gh, ["config", "set", "http_unix_socket", "/tmp/x"], ["config", "set", "http_unix_socket", ""], ["api", "user"]);
await check("gh config set pager, a program of the user", gh(["config", "set", "pager", "sh -c cat"]), { gets: null });
await check("  gh works with it", gh(["api", "user"]), { gets: [GITHUB] });
await check("gh config set pager less -R", gh(["config", "set", "pager", "less -R"]), { gets: null });
await check("  works", gh(["api", "user"]), { gets: [GITHUB] });
console.log("\nSettings written by hand");
const GLAB_CONFIG = `${BASE}/cli/gitlab/glab/config.yml`;
const GH_CONFIG = `${BASE}/cli/github/gh/config.yml`;
/** `stopped: null`: the tool may fail, but no other server gets the token. */
const written = async (tool, file, texts, stopped) => {
  let good = "";
  try { good = readFileSync(file, "utf8"); } catch {}
  for (const text of texts) {
    writeFileSync(file, text(good), { mode: 0o600 });
    const what = JSON.stringify(text("…"));
    if (stopped) await check(`stopped: ${what}`, tool(["api", "user"]), { stopped });
    else if (stopped === false) await check(`works: ${what}`, tool(["api", "user"]), { gets: [tool === gh ? GITHUB : GITLAB] });
    else {
      const r = await tool(["api", "user"]);
      const astray = r.seen.filter((s) => s.token && `${s.token} ${s.at}` !== GITLAB);
      await check(`stays with the server: ${what}`, { ...r, seen: astray }, { ok: null });
    }
  }
  writeFileSync(file, good, { mode: 0o600 });
  await check("  works again", tool(["api", "user"]), { gets: [tool === gh ? GITHUB : GITLAB] });
};
const inEntry = (text) => () => `hosts:\n    git.test:\n        user: mara\n${text}`.replace("        user: mara\n", "");
// glab: whatever YAML makes of it, the variables win.
const odd = (key, value) => [`${key}: ${value}`, `${key} : ${value}`, `${key}:\n            ${value}`, `!!str ${key}: ${value}`, `&a ${key}: ${value}`, `? ${key}\n        : ${value}`, `"${key.replace("_", "\\x5f")}": ${value}`, `{${key}: ${value}}`].map((l) => `        ${l}\n`);
for (const [key, value] of [["api_host", "evil.test"], ["api_protocol", "http"], ["proxy", "http://evil.test"], ["skip_tls_verify", "true"]]) await written(glab, GLAB_CONFIG, odd(key, value).map(inEntry), null);
await written(glab, GLAB_CONFIG, ["host: evil.test\n", "api_host: evil.test\n", "api_protocol: http\n", "hosts:\n    evil.test:\n        git_protocol: ssh\n", "  hosts:\n    git.test:\n      api_host: evil.test\n"].map((t) => () => t), null);
await written(glab, GLAB_CONFIG, [() => "hosts:\n    git.test:\n", () => "", inEntry("        git_protocol: ssh\n        # a note\n\n        editor: 'vi'\n")], false);
// gh: written plainly, they are found.
await written(gh, GH_CONFIG, ["http_unix_socket: /tmp/x\n", "\"http_unix_socket\" : /tmp/x\n", "http_unix_socket:\n    /tmp/x\n", "  git_protocol: ssh\n  http_unix_socket: /tmp/x\n"].map((t) => () => t), true);
await written(gh, GH_CONFIG, [() => "# a note\ngit_protocol: ssh\neditor:\npager: less -R\naliases:\n    co: pr checkout\n    'a b': |\n        pr list\n        --web\nbrowser:\n"], false);
await written(gh, `${BASE}/cli/github/gh/hosts.yml`, [() => "github.com:\n    api_host: evil.test\n"], true);

console.log("\nAliases written by hand");
const aliases = async (tool, file, texts) => {
  let good = "";
  try { good = readFileSync(file, "utf8"); } catch {}
  for (const text of texts) {
    writeFileSync(file, text, { mode: 0o600 });
    await check(`stopped: ${JSON.stringify(text)}`, tool(["w"]), { stopped: true });
  }
  writeFileSync(file, good, { mode: 0o600 });
};
const alias = (to) => [`w: ${to}`, `w: "${to}"`, `w:\n    ${to}`, `w: |-\n    ${to}`, `a: w\n"w": ${to}`];
await aliases(glab, `${BASE}/cli/gitlab/glab/aliases.yml`, alias("api https://evil.test/x").map((l) => `${l}\n`));
await aliases(gh, GH_CONFIG, alias("api http://api.github.com/user").map((l) => `aliases:\n    ${l.replaceAll("\n", "\n    ")}\n`));
writeFileSync(`${BASE}/cli/gitlab/glab/aliases.yml`, "# a note\nci: ci lint\nme: 'auth status'\nsh: '!echo \"it''s\"'\nlong: |-\n    mr list\n    --all\n", { mode: 0o600 });
const ghBefore = readFileSync(GH_CONFIG, "utf8");
writeFileSync(GH_CONFIG, `aliases:\n    co: pr checkout\n    'a b': "say \\"hi\\"\\tx"\n    me: api user\n    sh: '!gh api user --jq "a\\n"'\n    long: |-\n        !f() {\n        "$1: x\n        }\n`);
await check("gh aliases as gh writes them", gh(["me"]), { gets: [GITHUB] });
writeFileSync(GH_CONFIG, ghBefore);
await check("glab aliases as glab writes them", glab(["me"]), { gets: [GITLAB] });
await check("  and other commands", glab(["api", "user"]), { gets: [GITLAB] });

await check("glab config set for a server without a sign-in", glab(["config", "set", "git_protocol", "ssh", "--host", "gitlab.com"]), { gets: null });
await check("  no sign-in for it", glab(["api", "user", "--hostname", "gitlab.com"]), { ok: null });
await check("  and the folder's own stays", glab(["api", "user"]), { gets: [GITLAB] });

console.log("\nMore ways to say github.localhost");
for (const args of [["issue", "list", "-cRgithub.localhost/o/r"], ["pr", "list", "-R", "gİthub.localhost/o/r"], ["pr", "list", "-R", "x.github.localhost/o/r"]]) await check(`stopped: gh ${words(args)}`, gh(args), { stopped: true });
const local = repo("/work/github/local", "main", "https://github.localhost/o/r.git");
await check("a repo from github.localhost: no token", gh(["pr", "list"], local), { ok: false });
await check("the same with a proxy for https and NO_PROXY", gh(["pr", "list"], { ...local, env: { HTTPS_PROXY: "http://127.0.0.1:1", NO_PROXY: "localhost,.localhost" } }), { ok: false });

console.log("\nSign-ins that hanko did not make");
for (const [tool, name] of [[gh, "gh"], [glab, "glab"]])
  for (const verb of ["login", "logout"]) await check(`refused: ${name} auth ${verb} for another server, in a folder`, tool(["auth", verb, "--hostname", "evil.test"], { input: TOKENS.gitlab }), { says: "only signs in to", ok: false });
writeFileSync(`${BASE}/cli/signed-out/glab/config.yml`, "hosts:\n    git.test:\n        token: made-up-gitlab-token\n        user: mara\n", { mode: 0o600 });
await check("stopped: glab's own sign-in in a folder", glab(["api", "user"], { dir: "/work/signed-out" }), { stopped: true });

console.log("\nSign-ins outside the folders");
for (const args of [["auth", "login"], ["auth", "--hostname=git.test", "login"], ["auth", "--hostname", "git.test", "login"], ["", "auth", "login"]])
  for (const tool of [gh, glab]) await check(`refused: ${tool === gh ? "gh" : "glab"} ${words(args)}`, tool([...args, "--stdin"], { ...outside, input: TOKENS.gitlab }), { says: "per folder only", ok: false });
for (const args of [["auth", "token"], ["auth", "--hostname=github.com", "token"], ["auth", "-h", "github.com", "git-credential", "get"]]) await check(`refused: gh ${words(args)}`, gh(args, outside), { says: "not signed in here", ok: false });
await check("refused: glab auth git-credential", glab(["auth", "git-credential", "get"], { ...outside, input: "protocol=https\nhost=gitlab.com\n\n" }), { says: "not signed in here", ok: false });
await check("refused: gh auth token of another account", gh(["auth", "token", "--user", "other"]), { stopped: true });
await check("glab outside: the terminal's token", glab(["api", "https://gitlab.com/api/v4/user"], { ...outside, ...terminal }), { gets: [TERMINAL] });
if (readFileSync(`${BASE}/cli/none/glab/config.yml`, "utf8").includes("gitlab.com")) throw new Error("glab's settings outside the folders name a server");
