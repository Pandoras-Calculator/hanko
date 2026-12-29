// hanko itself, from the setup to the uninstall. See run.sh.
import { existsSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { check, keep, keychain, run, securityArguments, TOKENS } from "./lib.mjs";

const HOME = "/home/mara";
const before = Object.values(keychain());
mkdirSync(HOME);

const env = { HOME, PATH: `${HOME}/.local/bin:/usr/local/bin:/usr/bin:/bin`, HANKO_NO_UPDATE_CHECK: "1", GIT_TERMINAL_PROMPT: "0" };
const at = (dir, command, args, more = {}) => run(command, args, { dir: `${HOME}/${dir}`, ...more, env: { ...env, ...more.env } });
const hanko = (args, more) => at("", "/usr/local/bin/hanko", args, more);
/** The tokens of this home folder in the keychain. */
const kept = () => Object.values(keychain()).slice(before.length);
/** Files in the home folder that hold `token`. */
const files = (token) => readdirSync(HOME, { recursive: true, withFileTypes: true }).filter((f) => f.isFile()).map((f) => `${f.parentPath}/${f.name}`).filter((f) => readFileSync(f, "latin1").includes(token));
const named = (text) => Object.entries(TOKENS).reduce((t, [name, token]) => t.replaceAll(token, `the ${name} token`), text);
const fact = (what, is, should) => check(what, { code: JSON.stringify(is) === JSON.stringify(should) ? 0 : 1, out: named(`is ${JSON.stringify(is)}, should be ${JSON.stringify(should)}`), err: "", seen: [] });
const GITLAB = "gitlab https://git.test:443";
const GITHUB = "github https://api.github.com:443";

console.log("\nhanko: set up");
const DATA = `${HOME}/Library/Application Support/io.github.timosg.hanko`;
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
await fact("a refused token is saved nowhere", [kept(), files(TOKENS.refused)], [[], []]);
await check("hanko login, GitLab", hanko(["login", "work", "--token-stdin"], { input: TOKENS.gitlab }), { gets: [GITLAB], says: "mara" });
await check("hanko login, GitHub", hanko(["login", "oss", "--token-stdin"], { input: TOKENS.github }), { gets: [GITHUB], says: "mara" });
await fact("the tokens are only in the keychain", [kept(), files(TOKENS.gitlab), files(TOKENS.github)], [[TOKENS.gitlab, TOKENS.github], [], []]);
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

console.log("\nhanko: a second account on the same server");
await run("git", ["init", "-q", `${HOME}/second/d`]);
await check("hanko add, the same server", hanko(["add", "~/second", "--name", "Mara", "--email", "mara@second.test", "--gitlab", "git.test"]));
await check("hanko login, another account", hanko(["login", "second", "--token-stdin"], { input: TOKENS.second }), { gets: ["second https://git.test:443"], says: "work" });
await check("glab there", at("second/d", "glab", ["api", "user"]), { gets: ["second https://git.test:443"], says: "work" });
await check("git over https there", fetch("second/d", "https://git.test/a/b.git"), { gets: ["second https://git.test:443"] });
await check("glab in the first folder", at("work/a", "glab", ["api", "user"]), { gets: [GITLAB], says: "mara" });
await check("hanko logout, the second one", hanko(["logout", "second"]), { gets: null });
await check("the first one stays signed in", at("work/a", "glab", ["api", "user"]), { gets: [GITLAB], says: "mara" });

console.log("\nhanko: gh auth login and glab auth login in a folder");
for (const [dir, tool, option, token, gets] of [["work/a", "glab", "--stdin", TOKENS.gitlab, GITLAB], ["oss/b", "gh", "--with-token", TOKENS.github, GITHUB]]) {
  const all = kept().sort();
  await check(`${tool} auth logout`, at(dir, tool, ["auth", "logout"]), { gets: null, says: "is signed out" });
  await fact("only that token is gone", kept().sort(), all.filter((t) => t !== token));
  await check(`${tool} after that: no token`, at(dir, tool, ["api", "user"]), { ok: null });
  await check(`refused: ${tool} auth login for another server`, at(dir, tool, ["auth", "login", "--hostname", "evil.test", option], { input: token }), { says: "only signs in to", ok: false });
  await check(`${tool} auth login --web without a terminal`, at(dir, tool, ["auth", "login", "--web"]), { says: "--token-stdin", ok: false });
  await check(`${tool} auth login ${option}`, at(dir, tool, ["auth", "login", option], { input: token }), { gets: [gets], says: "mara" });
  await fact("the token is only in the keychain", [kept().sort(), files(token)], [all, []]);
  await check(`${tool} works again`, at(dir, tool, ["api", "user"]), { gets: [gets], says: "mara" });
  await check(`${tool} auth login ${option} --git-protocol https`, at(dir, tool, ["auth", "login", option, "--git-protocol", "https"], { input: token }), { gets: [gets], says: "mara" });
  const protocol = () => at(dir, tool, ["config", "get", "git_protocol", "--host", tool === "gh" ? "github.com" : "git.test"]);
  await check("  the setting is https", protocol(), { gets: null, says: "https" });
  await check(`  ${tool} auth login ${option} again`, at(dir, tool, ["auth", "login", option], { input: token }), { gets: [gets] });
  await check("  it stays", protocol(), { gets: null, says: "https" });
  await check(`  ${tool} auth login ${option} --git-protocol ssh`, at(dir, tool, ["auth", "login", option, "--git-protocol", "ssh"], { input: token }), { gets: [gets] });
  await check("  the setting is ssh", protocol(), { gets: null, says: "ssh" });
  await check(`${tool} auth login --help`, at(dir, tool, ["auth", "login", "--help"]), { ok: true });
}

await check("gh auth refresh names the right command", at("oss/b", "gh", ["auth", "refresh", "-s", "read:project"]), { says: "gh auth login --scopes read:project", ok: false });
await check("gh auth switch, too", at("oss/b", "gh", ["auth", "switch"]), { says: "gh auth login", ok: false });

console.log("\nhanko: settings that lead elsewhere");
const glabConfigs = () => readdirSync(`${DATA}/cli`).map((d) => `${DATA}/cli/${d}/glab/config.yml`).filter((f) => existsSync(f));
const settings = glabConfigs().find((f) => readFileSync(f, "utf8").includes("git.test:"));
const good = readFileSync(settings, "utf8");
for (const line of ["api_host: evil.test", "api_protocol: http", "skip_tls_verify: true"]) {
  writeFileSync(settings, good.replace("    git.test:\n", `    git.test:\n        ${line}\n`));
  await fact(`${line} is in the settings`, readFileSync(settings, "utf8") !== good, true);
  await check(`hanko check, ${line}`, hanko(["check", "work"]), { gets: [GITLAB] });
  await check(`glab, ${line}`, at("work/a", "glab", ["api", "user"]), { gets: [GITLAB] });
  await check(`git over https, ${line}`, fetch("work/a", "https://git.test/a/b.git"), { gets: [GITLAB] });
}
// glab writes gitlab.com into every new configuration.
writeFileSync(settings, good.replace("    git.test:\n", "    gitlab.com:\n        api_host: gitlab.com\n    git.test:\n"));
await check("glab for gitlab.com: no token", at("work/a", "glab", ["api", "--hostname", "gitlab.com", "user"]), { ok: null });
await fact("the other server is gone", readFileSync(settings, "utf8").includes("gitlab.com"), false);
await check("glab outside the folders: no token", at("elsewhere", "glab", ["api", "--hostname", "git.test", "user"]), { ok: null });

console.log("\nhanko: a sign-in from hanko 0.7");
await check("hanko logout, GitLab", hanko(["logout", "work"]), { gets: null });
await check("glab after that: no token", at("work/a", "glab", ["api", "user"]), { ok: null });
await check("git over https after that: no token", fetch("work/a", "https://git.test/a/b.git"), { ok: false });
const cli = settings.replace(/\/config\.yml$/, "");
mkdirSync(cli, { recursive: true });
// The VM has no keychain for glab, so its token is in the file.
const old = await run("/usr/local/bin/glab", ["auth", "login", "--hostname", "git.test", "--git-protocol", "ssh", "--stdin"], { env: { ...env, GLAB_CONFIG_DIR: cli }, input: TOKENS.gitlab });
await check("glab auth login, as hanko 0.7 did it", old, { gets: [GITLAB] });
await fact("glab keeps the token itself", [kept().includes(TOKENS.gitlab), files(TOKENS.gitlab).length], [false, 1]);
await check("stopped: glab before hanko has moved it", at("work/a", "glab", ["api", "user"]), { stopped: true });
await check("hanko moves it", hanko([]), { gets: [GITLAB, GITHUB], says: "mara@work.test" });
await fact("the token is only in the keychain", [kept().includes(TOKENS.gitlab), files(TOKENS.gitlab)], [true, []]);
await check("glab works again", at("work/a", "glab", ["api", "user"]), { gets: [GITLAB], says: "mara" });
await check("git over https works again", fetch("work/a", "https://git.test/a/b.git"), { gets: [GITLAB] });

console.log("\nhanko: Docker");
// Docker runs this program in the folder where docker was started. glab writes it.
const docker = (dir, registry, verb = "get") => at(dir, `${HOME}/.local/bin/docker-credential-glab`, [verb], { input: registry });
const helpers = () => JSON.parse(readFileSync(`${HOME}/.docker/config.json`, "utf8")).credHelpers;
const given = async (what, dir, registry, token) => {
  const r = await docker(dir, registry);
  await fact(what, [r.code, JSON.parse(r.out), r.seen], [0, { Secret: token, ServerURL: registry, Username: "oauth2" }, []]);
};
const refused = async (what, dir, registry) => {
  const r = await docker(dir, registry);
  await fact(what, [r.code, r.out, r.err.startsWith(`hanko: Docker gets no sign-in for ${registry}: `)], [1, "credentials not found in native keychain\n", true]);
};
await check("glab auth configure-docker", at("work/a", "glab", ["auth", "configure-docker"]), { says: "registry.git.test" });
await fact("Docker asks glab for the folder's registries", helpers(), { "git.test": "glab", "git.test:443": "glab", "registry.git.test": "glab" });
await given("Docker gets the token", "work/a", "registry.git.test", TOKENS.gitlab);
await refused("not for another registry", "work/a", "registry.evil.test");
await refused("not outside the folders", "elsewhere", "registry.git.test");
await refused("not in a GitHub folder", "oss/b", "registry.git.test");
await check("hanko login, the second account", hanko(["login", "second", "--token-stdin"], { input: TOKENS.second }), { gets: ["second https://git.test:443"] });
await given("the same registry in the other folder: its own token", "second/d", "registry.git.test", TOKENS.second);
await check("glab config set container_registry_domains", at("work/a", "glab", ["config", "set", "container_registry_domains", "git.test:5050", "--host", "git.test"]));
await check("glab auth configure-docker again", at("work/a", "glab", ["auth", "configure-docker"]), { says: "git.test:5050" });
await given("a registry of the user's own list", "work/a", "git.test:5050", TOKENS.gitlab);
await refused("the others are no longer in it", "work/a", "registry.git.test");
await check("docker login: glab refuses", docker("work/a", JSON.stringify({ ServerURL: "git.test:5050", Username: "x", Secret: "y" }), "store"), { ok: false, says: "does not support manual" });
await check("hanko logout, the second one again", hanko(["logout", "second"]), { gets: null });
await refused("signed out: no token", "second/d", "registry.git.test");
await fact("no token in a file", [files(TOKENS.gitlab), files(TOKENS.second)], [[], []]);

console.log("\nhanko: sign out and uninstall");
await check("hanko logout, GitLab", hanko(["logout", "work"]), { gets: [] });
await fact("the GitLab token is gone", [kept(), files(TOKENS.gitlab)], [[TOKENS.github], []]);
await check("hanko login again, GitLab", hanko(["login", "work", "--token-stdin"], { input: TOKENS.gitlab }), { gets: [GITLAB], says: "mara" });
await check("hanko uninstall, still signed in", hanko(["uninstall", "-y"]), { ok: true });
await fact("the keychain is empty", kept(), []);
const config = readFileSync(`${HOME}/.gitconfig`, "utf8");
await fact("~/.gitconfig has the user's lines and nothing of hanko", [config.includes(own), /hanko|includeif/i.test(config)], [true, false]);
await fact("the wrappers are gone", ["gh", "glab"].map((t) => existsSync(`${HOME}/.local/bin/${t}`)), [false, false]);
await fact("no token was ever an argument of the keychain tool", Object.values(TOKENS).filter((t) => [t, Buffer.from(t).toString("hex")].some((x) => securityArguments().includes(x))), []);
