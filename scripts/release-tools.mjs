#!/usr/bin/env node
// Release helpers shared by build-mac.sh, build-windows.ps1 and
// sign-and-publish.ps1. Plain Node (no dependencies), so it runs anywhere the
// UI builds.
//
//   node scripts/release-tools.mjs sign   <key-file> <app-version> <file>...
//   node scripts/release-tools.mjs verify [--pubkey <b64>|--conf <tauri.conf.json>] <file>...
//   node scripts/release-tools.mjs scan   [--forbid <text>]... <file>...
//   node scripts/release-tools.mjs sha256 <file>...
//   node scripts/release-tools.mjs latest-json --tag vX.Y.Z --base-url <url> --out <file> <dir>
//
// sign: the private key is read from the key file and handed only to the
// signing child process through its environment; it is never printed, never
// put on a command line and never set in the caller's shell. stdin is closed,
// so a key that unexpectedly needs a password fails instead of hanging at a
// "Password:" prompt. (On Windows, PowerShell drops variables set to "", which
// is why `tauri build` asks for a password there even with
// TAURI_SIGNING_PRIVATE_KEY_PASSWORD="": Node keeps the empty value.)
//
// verify: checks a Tauri updater signature (minisign, Ed25519 over BLAKE2b-512)
// against the public key the app ships with, the same check the updater does.
//
// scan: fails if any file contains a local path (home directory, user name in
// a path, the repository path) as ASCII or UTF-16, in either slash style, any
// letter case. A .gz file is scanned compressed and decompressed (tar headers
// carry user names).

import { spawnSync } from 'node:child_process';
import { createHash, createPublicKey, verify as edVerify } from 'node:crypto';
import { existsSync, readFileSync, statSync, writeFileSync } from 'node:fs';
import { homedir, userInfo } from 'node:os';
import { basename, dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { gunzipSync } from 'node:zlib';
import { readdirSync } from 'node:fs';

const here = dirname(fileURLToPath(import.meta.url));
const repo = resolve(here, '..');

function die(msg) {
  console.error(`error: ${msg}`);
  process.exit(1);
}

function takeOpt(args, name, multi = false) {
  const out = [];
  for (let i = 0; i < args.length; ) {
    if (args[i] === name) {
      if (i + 1 >= args.length) die(`${name} needs a value`);
      out.push(args[i + 1]);
      args.splice(i, 2);
    } else i++;
  }
  return multi ? out : out.at(-1);
}

// ---------------------------------------------------------------- sign

function findTauriCli() {
  // Prefer the CLI next to the files being built (build dir), else this repo's.
  const candidates = [
    process.env.TAURI_CLI_JS,
    join(process.cwd(), 'ui/node_modules/@tauri-apps/cli/tauri.js'),
    join(repo, 'ui/node_modules/@tauri-apps/cli/tauri.js'),
  ].filter(Boolean);
  const found = candidates.find((p) => existsSync(p));
  if (!found) die('Tauri CLI not found: run `npm ci` in ui/ first');
  return found;
}

function sign(args) {
  const [keyFile, appVersion, ...files] = args;
  if (!keyFile || !appVersion || files.length === 0) die('usage: sign <key-file> <app-version> <file>...');
  if (!existsSync(keyFile)) die(`key file not found: ${keyFile}`);
  const key = readFileSync(keyFile, 'utf8').trim();
  const tauri = findTauriCli();
  const env = { ...process.env, TAURI_SIGNING_PRIVATE_KEY: key, TAURI_SIGNING_PRIVATE_KEY_PASSWORD: '' };
  delete env.TAURI_SIGNING_PRIVATE_KEY_PATH;
  for (const file of files) {
    if (!existsSync(file)) die(`not found: ${file}`);
    const r = spawnSync(process.execPath, [tauri, 'signer', 'sign', '--app-version', appVersion, file], {
      env,
      stdio: ['ignore', 'pipe', 'pipe'],
      timeout: 120_000,
      encoding: 'utf8',
    });
    if (r.status !== 0 || !existsSync(`${file}.sig`)) {
      // stderr of the signer never contains the key; stdout only the signature.
      die(`signing ${basename(file)} failed (exit ${r.status}${r.error ? `, ${r.error.message}` : ''}):\n${r.stderr}`);
    }
    console.log(`signed  ${basename(file)}.sig`);
  }
}

// ---------------------------------------------------------------- verify

function pubkeyFromConf(confPath) {
  const conf = JSON.parse(readFileSync(confPath, 'utf8'));
  const pk = conf?.plugins?.updater?.pubkey;
  if (!pk) die(`no plugins.updater.pubkey in ${confPath}`);
  return pk;
}

function minisignLines(b64) {
  return Buffer.from(b64.trim(), 'base64').toString('utf8').split(/\r?\n/);
}

function blake2b512(buf) {
  return createHash('blake2b512').update(buf).digest();
}

function verifyOne(file, pubkeyB64) {
  const pkLines = minisignLines(pubkeyB64);
  const pk = Buffer.from(pkLines[1], 'base64');
  if (pk.length !== 42 || pk.subarray(0, 2).toString() !== 'Ed') throw new Error('bad public key');
  const keyId = pk.subarray(2, 10);
  const publicKey = createPublicKey({
    key: Buffer.concat([Buffer.from('302a300506032b6570032100', 'hex'), pk.subarray(10)]),
    format: 'der',
    type: 'spki',
  });

  const sigFile = `${file}.sig`;
  if (!existsSync(sigFile)) throw new Error('no .sig file');
  const lines = minisignLines(readFileSync(sigFile, 'utf8'));
  const sig = Buffer.from(lines[1], 'base64');
  if (sig.length !== 74) throw new Error('bad signature format');
  const alg = sig.subarray(0, 2).toString();
  if (!sig.subarray(2, 10).equals(keyId)) throw new Error('signed with a different key');
  const data = readFileSync(file);
  const message = alg === 'ED' ? blake2b512(data) : alg === 'Ed' ? data : null;
  if (!message) throw new Error(`unknown algorithm ${alg}`);
  if (!edVerify(null, message, publicKey, sig.subarray(10))) throw new Error('signature does not match the file');

  const tcPrefix = 'trusted comment: ';
  if (!lines[2]?.startsWith(tcPrefix)) throw new Error('missing trusted comment');
  const trusted = lines[2].slice(tcPrefix.length);
  const globalSig = Buffer.from(lines[3], 'base64');
  if (!edVerify(null, Buffer.concat([sig.subarray(10), Buffer.from(trusted)]), publicKey, globalSig))
    throw new Error('trusted comment signature invalid');
  return trusted;
}

function verify(args) {
  const pubkey = takeOpt(args, '--pubkey');
  const conf = takeOpt(args, '--conf') ?? join(repo, 'crates/gui/tauri.conf.json');
  const version = takeOpt(args, '--version');
  const pk = pubkey ?? pubkeyFromConf(conf);
  if (args.length === 0) die('usage: verify [--pubkey b64|--conf file] [--version X.Y.Z] <file>...');
  let bad = 0;
  for (const file of args) {
    try {
      const trusted = verifyOne(file, pk);
      // Signatures bound to a version (tauri signer --app-version) must match it.
      const signedVersion = /(?:^|\t)version:([^\t]+)/.exec(trusted)?.[1];
      if (version && signedVersion && signedVersion !== version)
        throw new Error(`signed for version ${signedVersion}, expected ${version}`);
      if (version && !signedVersion) console.warn(`note    ${basename(file)}.sig is not bound to a version`);
      console.log(`valid   ${basename(file)}.sig  (${trusted.replace(/\t/g, ', ')})`);
    } catch (e) {
      console.error(`INVALID ${basename(file)}.sig: ${e.message}`);
      bad++;
    }
  }
  if (bad) process.exit(1);
}

// ---------------------------------------------------------------- scan

function lowerAscii(buf) {
  const out = Buffer.from(buf);
  for (let i = 0; i < out.length; i++) {
    const c = out[i];
    if (c >= 65 && c <= 90) out[i] = c + 32;
  }
  return out;
}

function variants(text) {
  const v = new Set();
  const t = text.replace(/[\\/]+$/, '');
  if (t.length < 4) return v;
  for (const s of [t, t.replace(/\\/g, '/'), t.replace(/\//g, '\\'), t.replace(/\\/g, '\\\\')]) v.add(s.toLowerCase());
  return v;
}

function defaultForbidden() {
  const list = [homedir(), repo, process.cwd()];
  const user = userInfo().username;
  if (user && user.length >= 2) {
    list.push(`/Users/${user}/`, `\\Users\\${user}\\`, `/home/${user}/`);
  }
  for (const k of ['CARGO_HOME', 'RUSTUP_HOME', 'USERPROFILE', 'HOME', 'TMPDIR', 'TEMP']) {
    if (process.env[k]) list.push(process.env[k]);
  }
  return list;
}

function scanBuffer(buf, needles) {
  const hay = lowerAscii(buf);
  const hits = [];
  for (const n of needles) {
    for (const enc of ['latin1', 'utf16le']) {
      const at = hay.indexOf(Buffer.from(n, enc));
      if (at >= 0) hits.push({ needle: n, enc, at });
    }
  }
  return hits;
}

function listFiles(p) {
  if (statSync(p).isDirectory()) return readdirSync(p).flatMap((e) => listFiles(join(p, e)));
  return [p];
}

function scan(args) {
  const extra = takeOpt(args, '--forbid', true);
  if (args.length === 0) die('usage: scan [--forbid text]... <file|dir>...');
  const needles = new Set();
  for (const f of [...defaultForbidden(), ...extra]) for (const v of variants(f)) needles.add(v);
  let bad = 0;
  let count = 0;
  for (const file of args.flatMap(listFiles)) {
    count++;
    const raw = readFileSync(file);
    const parts = [['', raw]];
    if (file.endsWith('.gz')) {
      try {
        parts.push([' (decompressed)', gunzipSync(raw)]);
      } catch {}
    }
    for (const [label, buf] of parts) {
      const hits = scanBuffer(buf, needles);
      for (const h of hits) {
        // Show where, not the matched local path itself.
        console.error(`LOCAL PATH in ${basename(file)}${label}: ${h.enc} at byte ${h.at} (pattern length ${h.needle.length})`);
        bad++;
      }
    }
  }
  if (bad) die(`${bad} local path(s) found in built files; do not publish them`);
  console.log(`clean   ${count} file(s): no local paths (${needles.size} patterns, ASCII + UTF-16)`);
}

// ---------------------------------------------------------------- sha256

function sha256(args) {
  for (const file of args) {
    const h = createHash('sha256').update(readFileSync(file)).digest('hex');
    console.log(`${h}  ${basename(file)}`);
  }
}

// ---------------------------------------------------------------- latest.json

function latestJson(args) {
  const tag = takeOpt(args, '--tag');
  const baseUrl = takeOpt(args, '--base-url');
  const out = takeOpt(args, '--out');
  const notes = takeOpt(args, '--notes') ?? `HashHeater ${tag}`;
  const [dir] = args;
  if (!tag || !baseUrl || !out || !dir) die('usage: latest-json --tag vX.Y.Z --base-url URL --out FILE DIR');
  const files = readdirSync(dir);
  const pick = (re) => {
    const f = files.find((n) => re.test(n));
    if (!f) return null;
    if (!files.includes(`${f}.sig`)) die(`${f} has no .sig`);
    return { signature: readFileSync(join(dir, `${f}.sig`), 'utf8').trim(), url: `${baseUrl}${f}` };
  };
  const mac = pick(/_universal\.app\.tar\.gz$/);
  const platforms = {
    'windows-x86_64': pick(/-setup\.exe$/),
    // The universal app serves both Mac CPU types.
    'darwin-aarch64': mac,
    'darwin-x86_64': mac,
    'linux-x86_64': pick(/\.AppImage$/),
  };
  const doc = {
    version: tag.replace(/^v/, ''),
    notes,
    pub_date: new Date().toISOString().replace(/\.\d{3}Z$/, 'Z'),
    platforms: Object.fromEntries(Object.entries(platforms).filter(([, v]) => v)),
  };
  if (Object.keys(doc.platforms).length === 0) die('no updater bundles found');
  writeFileSync(out, JSON.stringify(doc, null, 2) + '\n');
  console.log(`latest.json: ${Object.keys(doc.platforms).join(', ')}`);
}

// ----------------------------------------------------------------

const [cmd, ...rest] = process.argv.slice(2);
const commands = { sign, verify, scan, sha256, 'latest-json': latestJson };
if (!commands[cmd]) die(`unknown command ${cmd ?? ''}; one of ${Object.keys(commands).join(', ')}`);
commands[cmd](rest);
