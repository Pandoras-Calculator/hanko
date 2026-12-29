// For the tests in the VM: one local server plays all servers and notes who gets which token.
import { execFileSync, spawn } from "node:child_process";
import { appendFileSync, chmodSync, copyFileSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import http from "node:http";
import https from "node:https";

const HOSTS = ["github.com", "api.github.com", "github.localhost", "api.github.localhost", "gitlab.com", "git.test", "evil.test"];
export const TOKENS = { github: "made-up-github-token", gitlab: "made-up-gitlab-token", second: "made-up-second-token", terminal: "made-up-terminal-token", refused: "made-up-refused-token" };

/* ---------- the servers ---------- */

appendFileSync("/etc/hosts", `\n127.0.0.1 ${HOSTS.join(" ")}\n`);
mkdirSync("/tmp/tls");
const openssl = (...args) => execFileSync("openssl", args, { cwd: "/tmp/tls", stdio: "pipe" });
openssl("req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "2", "-subj", "/CN=e2e", "-keyout", "key.pem", "-out", "cert.pem", "-addext", `subjectAltName=${HOSTS.map((h) => `DNS:${h}`).join(",")}`);

let seen = [];
const note = (scheme, port, host, path, all) => {
  // git and glab can send it as user name and password.
  all += [...all.matchAll(/basic ([\w+/=]+)/gi)].map((m) => atob(m[1])).join();
  const token = Object.keys(TOKENS).find((t) => all.includes(TOKENS[t]));
  seen.push({ at: `${scheme}://${(host ?? "?").replace(/:\d+$/, "").toLowerCase()}:${port}`, token, path });
};
/** Node refuses a request with a method such as `--`, but the token has arrived all the same. */
const refused = (scheme, port) => (err, socket) => {
  const all = err.rawPacket?.toString("latin1") ?? "";
  if (all) note(scheme, port, /^host: *(\S+)/im.exec(all)?.[1], all.split("\r\n")[0], all);
  socket.end("HTTP/1.1 400 Bad Request\r\nconnection: close\r\n\r\n");
};
/** What `git ls-remote` asks: a repo with one branch, for everyone who is signed in. */
function git(req, res) {
  if (!req.headers.authorization) return res.writeHead(401, { "www-authenticate": 'Basic realm="git"' }).end();
  const line = (text) => (text.length + 4).toString(16).padStart(4, "0") + text;
  res.writeHead(200, { "content-type": "application/x-git-upload-pack-advertisement" });
  res.end(`${line("# service=git-upload-pack\n")}0000${line(`${"a".repeat(40)} refs/heads/main\0\n`)}0000`);
}
function answer(scheme, port) {
  return (req, res) => {
    let body = "";
    req.on("data", (d) => (body += d));
    req.on("end", () => {
      note(scheme, port, req.headers.host, req.url, req.url + JSON.stringify(req.rawHeaders) + body);
      if (req.url.includes("/info/refs")) return git(req, res);
      if (seen.at(-1).token === "refused") return res.writeHead(401).end('{"message":"401 Unauthorized"}');
      res.setHeader("content-type", "application/json");
      res.setHeader("x-oauth-scopes", "repo, read:org");
      const name = seen.at(-1).token === "second" ? "work" : "mara";
      const me = { id: 1, login: name, username: name, name: "Mara", scopes: ["api", "write_repository"] };
      res.end(JSON.stringify(req.url.includes("graphql") ? { data: { viewer: { login: me.login } } } : me));
    });
  };
}
const tls = { key: readFileSync("/tmp/tls/key.pem"), cert: readFileSync("/tmp/tls/cert.pem") };
const listen = (server, port) => new Promise((done, fail) => server.on("error", fail).listen(port, "127.0.0.1", done));
await Promise.all([
  ...[443, 8443].map((p) => listen(https.createServer(tls, answer("https", p)).on("clientError", refused("https", p)), p)),
  listen(http.createServer(answer("http", 80)).on("clientError", refused("http", 80)), 80),
]);
// Everything in the VM trusts them, as a Mac trusts the real ones.
copyFileSync("/tmp/tls/cert.pem", "/usr/local/share/ca-certificates/e2e.crt");
execFileSync("update-ca-certificates", { stdio: "pipe" });

export function run(command, args, { dir = "/", env = {}, input = "" } = {}) {
  seen = [];
  return new Promise((done) => {
    const p = spawn(command, args, {
      cwd: dir,
      env: { PATH: "/usr/bin:/bin", HOME: "/root", NO_COLOR: "1", GH_NO_UPDATE_NOTIFIER: "1", GH_TELEMETRY: "false", GLAB_CHECK_UPDATE: "false", GLAB_SEND_TELEMETRY: "false", ...env },
      timeout: 20_000,
    });
    let [out, err] = ["", ""];
    p.stdout.on("data", (d) => (out += d));
    p.stderr.on("data", (d) => (err += d));
    p.stdin.on("error", () => {}).end(input);
    p.on("close", (code) => done({ code, out, err, seen: [...seen] }));
  });
}

/* ---------- the programs ---------- */

for (const tool of ["gh", "glab", "hanko"]) {
  copyFileSync(`/e2e/${tool}`, `/usr/local/bin/${tool}`);
  chmodSync(`/usr/local/bin/${tool}`, 0o755);
}
const KEYCHAIN = "/var/keychain.json";
const ARGUMENTS = "/var/security.log";
writeFileSync(KEYCHAIN, "{}");
writeFileSync(ARGUMENTS, "");
/** What is in the keychain, as `<service> <account>`: token. */
export const keychain = () => JSON.parse(readFileSync(KEYCHAIN, "utf8"));
export const keep = (entries) => writeFileSync(KEYCHAIN, JSON.stringify({ ...keychain(), ...entries }));
/** All arguments that the tool for the keychain ever got. Other programs could read them. */
export const securityArguments = () => readFileSync(ARGUMENTS, "utf8");
// That tool of the Mac, as far as hanko uses it. 44: no such entry.
writeFileSync("/usr/bin/security", `#!/usr/local/bin/node
const fs = require("node:fs");
let args = process.argv.slice(2);
fs.appendFileSync("${ARGUMENTS}", args.join(" ") + "\\n");
if (args[0] === "-i") args = fs.readFileSync(0, "utf8").trim().match(/"[^"]*"|\\S+/g);
const keys = JSON.parse(fs.readFileSync("${KEYCHAIN}", "utf8"));
const value = (flag) => args[args.indexOf(flag) + 1];
const id = value("-s") + " " + value("-a");
if (args[0] === "add-generic-password") keys[id] = Buffer.from(value("-X"), "hex").toString();
else if (!(id in keys)) process.exit(44);
else if (args[0] === "delete-generic-password") delete keys[id];
else if (args.includes("-w")) console.log(keys[id]);
if (args[0] !== "find-generic-password") fs.writeFileSync("${KEYCHAIN}", JSON.stringify(keys));
`, { mode: 0o755 });

/* ---------- the checks ---------- */

let [count, failed] = [0, 0];
/** `gets`: who may get a token, as `<token> <server>`, and each of them has to. `null`: the next check says. `stopped`, `ok`: `null` if it does not matter. */
export async function check(what, result, { gets = [], stopped = false, ok = !stopped, says } = {}) {
  const r = await result;
  const got = [...new Set(r.seen.filter((s) => s.token).map((s) => `${s.token} ${s.at}`))].sort();
  const wrong = [];
  if (gets && got.join() !== [...gets].sort().join()) wrong.push(`tokens went to [${got}], expected [${gets}]`);
  if (stopped !== null && stopped !== r.err.includes("hanko: Stopped")) wrong.push(stopped ? "hanko did not stop it" : "hanko stopped it");
  if (stopped && r.seen.length) wrong.push("a server was asked although hanko stopped it");
  if (ok !== null && ok !== (r.code === 0)) wrong.push(`exit code ${r.code}`);
  if (!Object.values(TOKENS).includes(says) && Object.values(TOKENS).some((t) => (r.out + r.err).includes(t))) wrong.push("the output shows a token");
  if (says && !(r.out + r.err).includes(says)) wrong.push(`the output does not contain ${says}`);
  count++;
  if (wrong.length) failed++;
  console.log(`${wrong.length ? "✗" : "✓"} ${what}${wrong.map((w) => `\n    ${w}`).join("")}`);
  if (wrong.length) console.log(`    output: ${(r.out + r.err).trim().slice(0, 600).replaceAll("\n", "\n    ")}\n    requests: ${JSON.stringify(r.seen)}`);
}

/** Prints the result and ends with it. */
export function finish() {
  console.log(`\n${count - failed} of ${count} passed`);
  process.exit(failed ? 1 : 0);
}
