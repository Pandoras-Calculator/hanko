// hanko itself, from the setup to the uninstall. See run.sh.
import { chmodSync, copyFileSync, existsSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { check, run, TOKENS } from "./lib.mjs";

const HOME = "/home/mara";
const KEYCHAIN = "/var/keychain.json";
const ARGUMENTS = "/var/security.log";
mkdirSync(HOME);
for (const [from, to] of [["/e2e/gh", "gh"], ["/e2e/glab", "glab"], ["/e2e/hanko/hanko", "hanko"]]) {
  copyFileSync(from, `/usr/local/bin/${to}`);
  chmodSync(`/usr/local/bin/${to}`, 0o755);
}
// The tool for the keychain of the Mac, as far as hanko uses it. Notes its arguments, which other programs could read.
writeFileSync(KEYCHAIN, "{}");
writeFileSync("/usr/bin/security", `#!/usr/local/bin/node
const fs = require("node:fs");
let args = process.argv.slice(2);
fs.appendFileSync("${ARGUMENTS}", args.join(" ") + "\\n");
if (args[0] === "-i") args = fs.readFileSync(0, "utf8").trim().match(/"[^"]*"|\\S+/g);
const keys = JSON.parse(fs.readFileSync("${KEYCHAIN}", "utf8"));
const value = (flag) => args[args.indexOf(flag) + 1];
const id = value("-a");
if (args[0] === "add-generic-password") keys[id] = Buffer.from(value("-X"), "hex").toString();
else if (!(id in keys)) process.exit(44);
else if (args[0] === "delete-generic-password") delete keys[id];
else if (args.includes("-w")) console.log(keys[id]);
fs.writeFileSync("${KEYCHAIN}", JSON.stringify(keys));
`, { mode: 0o755 });

const env = { HOME, PATH: `${HOME}/.local/bin:/usr/local/bin:/usr/bin:/bin`, HANKO_NO_UPDATE_CHECK: "1", GIT_TERMINAL_PROMPT: "0" };
const at = (dir, command, args, more = {}) => run(command, args, { dir: `${HOME}/${dir}`, ...more, env: { ...env, ...more.env } });
const hanko = (args, more) => at("", "/usr/local/bin/hanko", args, more);
const keychain = () => Object.values(JSON.parse(readFileSync(KEYCHAIN, "utf8")));
/** Files in the home folder that hold `token`. */
const files = (token) => readdirSync(HOME, { recursive: true, withFileTypes: true }).filter((f) => f.isFile()).map((f) => `${f.parentPath}/${f.name}`).filter((f) => readFileSync(f, "latin1").includes(token));
const named = (text) => Object.entries(TOKENS).reduce((t, [name, token]) => t.replaceAll(token, `the ${name} token`), text);
const fact = (what, is, should) => check(what, { code: JSON.stringify(is) === JSON.stringify(should) ? 0 : 1, out: named(`is ${JSON.stringify(is)}, should be ${JSON.stringify(should)}`), err: "", seen: [] });
const GITLAB = "gitlab https://git.test:443";
const GITHUB = "github https://api.github.com:443";

console.log("\nhanko: set up");
const own = "[alias]\n\tst = status\n";
writeFileSync(`${HOME}/.gitconfig`, own);
for (const dir of ["work/a", "oss/b", "plain/c", "elsewhere"]) await run("git", ["init", "-q", `${HOME}/${dir}`]);
await check("hanko shell install", hanko(["shell", "install"]));
await check("hanko global set", hanko(["global", "set", "--name", "Mara", "--email", "mara@home.test"]));
await check("hanko add, GitLab", hanko(["add", "~/work", "--name", "Mara", "--email", "mara@work.test", "--gitlab", "git.test"]));
await check("hanko add, GitHub", hanko(["add", "~/oss", "--name", "Mara", "--email", "mara@oss.test", "--github"]));
await check("hanko add, no server", hanko(["add", "~/plain", "--name", "Mara", "--email", "mara@plain.test"]));
for (const [dir, email] of [["work/a", "mara@work.test"], ["oss/b", "mara@oss.test"], ["plain/c", "mara@plain.test"], ["elsewhere", "mara@home.test"]]) {
  await at(dir, "git", ["commit", "-q", "--allow-empty", "-m", "x"]);
  await check(`a commit in ~/${dir}`, at(dir, "git", ["log", "-1", "--format=%ae %ce"]), { says: `${email} ${email}` });
}

console.log("\nhanko: sign in");
await check("a refused token", hanko(["login", "work", "--token-stdin"], { input: TOKENS.refused }), { gets: ["refused https://git.test:443"], ok: false });
await fact("a refused token is saved nowhere", [keychain(), files(TOKENS.refused)], [[], []]);
await check("hanko login, GitLab", hanko(["login", "work", "--token-stdin"], { input: TOKENS.gitlab }), { gets: [GITLAB], says: "mara" });
await check("hanko login, GitHub", hanko(["login", "oss", "--token-stdin"], { input: TOKENS.github }), { gets: [GITHUB], says: "mara" });
await fact("the GitHub token is only in the keychain", [keychain(), files(TOKENS.github)], [[TOKENS.github], []]);
await check("hanko check, GitLab", hanko(["check", "work"]), { gets: [GITLAB], says: "mara" });
await check("hanko check, GitHub", hanko(["check", "oss"]), { gets: [GITHUB], says: "mara" });
await check("hanko", hanko([]), { gets: [GITLAB, GITHUB], says: "mara@work.test" });

console.log("\nhanko: work in the folders");
await check("glab in the GitLab folder", at("work/a", "glab", ["api", "user"]), { gets: [GITLAB], says: "mara" });
await check("gh in the GitHub folder", at("oss/b", "gh", ["api", "user"]), { gets: [GITHUB], says: "mara" });
await check("glab in the GitHub folder: no token", at("oss/b", "glab", ["api", "https://git.test/api/v4/user"]), { ok: null });
await check("gh in the GitLab folder: no token", at("work/a", "gh", ["api", "user"]), { ok: false });
await check("stopped: glab api with another server", at("work/a", "glab", ["api", "https://evil.test/x"]), { stopped: true });
const fetch = (dir, url) => at(dir, "git", ["ls-remote", url]);
await check("git over https, GitLab", fetch("work/a", "https://git.test/a/b.git"), { gets: [GITLAB], says: "refs/heads/main" });
await check("git over https, GitHub", fetch("oss/b", "https://github.com/a/b.git"), { gets: ["github https://github.com:443"], says: "refs/heads/main" });
await check("git over https with another server: no token", fetch("work/a", "https://evil.test/a/b.git"), { ok: false });
await check("git over https in another folder: no token", fetch("plain/c", "https://git.test/a/b.git"), { ok: false });

console.log("\nhanko: sign out and uninstall");
await check("hanko logout, GitLab", hanko(["logout", "work"]), { gets: [GITLAB] });
await fact("the GitLab token is gone", files(TOKENS.gitlab), []);
await check("glab after that: no token", at("work/a", "glab", ["api", "user"]), { ok: null });
await check("git over https after that: no token", fetch("work/a", "https://git.test/a/b.git"), { ok: false });
await check("hanko uninstall, still signed in to GitHub", hanko(["uninstall", "-y"]), { ok: true });
await fact("the keychain is empty", keychain(), []);
const config = readFileSync(`${HOME}/.gitconfig`, "utf8");
await fact("~/.gitconfig has the user's lines and nothing of hanko", [config.includes(own), /hanko|includeif/i.test(config)], [true, false]);
await fact("the wrappers are gone", ["gh", "glab"].map((t) => existsSync(`${HOME}/.local/bin/${t}`)), [false, false]);
await fact("no token was ever an argument of the keychain tool", Object.values(TOKENS).filter((t) => [t, Buffer.from(t).toString("hex")].some((x) => readFileSync(ARGUMENTS, "utf8").includes(x))), []);
