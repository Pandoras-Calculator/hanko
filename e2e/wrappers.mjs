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
const words = (args) => args.map((a) => a || '""').join(" ");
const GITHUB = "github https://api.github.com:443";
const GITLAB = "gitlab https://git.test:443";
const terminal = { env: { GITLAB_TOKEN: TOKENS.terminal } };

const login = await glab(["auth", "login", "--hostname", "git.test", "--git-protocol", "ssh", "--stdin"], { input: TOKENS.gitlab });
if (login.code !== 0) throw new Error(`glab auth login: ${login.out}${login.err}`);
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
