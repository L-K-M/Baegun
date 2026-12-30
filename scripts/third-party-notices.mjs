#!/usr/bin/env node
/**
 * Writes the notices of other people's work that the packages of Baegun carry:
 *
 *   src-tauri/THIRD-PARTY-NOTICES.txt
 *   src-tauri/RUST-STANDARD-LIBRARY-COPYRIGHT.html
 *
 * Usage:
 *   node scripts/third-party-notices.mjs           write both files
 *   node scripts/third-party-notices.mjs --check   exit with 1 when they would differ
 *
 * It reads:
 *   - Cargo.lock and the archives of its packages in the local cargo registry
 *     (`cargo fetch --locked` downloads every package, for every system),
 *   - the manifests and licence files of the npm packages that
 *     src-tauri/licenses/frontend.json names, in node_modules (`npm ci`),
 *   - the fonts of @lkmc/system7-ui, for their copyright lines,
 *   - src-tauri/licenses, for packages whose archive carries no licence text,
 *   - COPYRIGHT-library.html of the rustc on the path.
 *
 * Every package gets its licence texts, or one of the licences it declares
 * when its archive has none. It stops with the names of what it could not
 * find; nothing is left out quietly.
 */

import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { existsSync, readFileSync, readdirSync, statSync, writeFileSync } from 'node:fs';
import { extname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const ROOT = resolve(fileURLToPath(new URL('..', import.meta.url)));
const TAURI = join(ROOT, 'src-tauri');
const LICENSES = join(TAURI, 'licenses');
const NOTICES = join(TAURI, 'THIRD-PARTY-NOTICES.txt');
const STANDARD_LIBRARY = join(TAURI, 'RUST-STANDARD-LIBRARY-COPYRIGHT.html');
const CHECK = process.argv.includes('--check');
const RULE = '-'.repeat(78);

const fail = (message) => {
  console.error(`third-party-notices: ${message}`);
  process.exit(1);
};

const readJson = (path) => JSON.parse(readFileSync(path, 'utf8'));

// ---- licence texts ------------------------------------------------------------

const texts = new Map(); // key -> { content: string, users: string[] }

/** Keeps a licence text once, however many packages ship it. Returns its key. */
function keep(content) {
  const trimmed = content.replace(/\s+$/, '');
  const key = `L-${createHash('sha256').update(trimmed).digest('hex').slice(0, 12)}`;
  if (!texts.has(key)) texts.set(key, { content: trimmed, users: [] });
  return key;
}

function use(key, by) {
  texts.get(key).users.push(by);
  return key;
}

/** The files of a directory that hold a licence or a notice. */
function licenceFiles(directory) {
  const code = new Set(['.rs', '.c', '.h', '.hpp', '.cc', '.cpp', '.py', '.js', '.ts', '.toml', '.json', '.spdx', '.lock']);
  const name = /^(?:.*[-_.])?(?:licen[cs]es?|copying|unlicense|notice|copyright|patents)(?:[-_.0-9].*)?$/i;
  const files = [];
  for (const entry of readdirSync(directory).sort()) {
    const path = join(directory, entry);
    if (statSync(path).isFile()) {
      if (name.test(entry) && !code.has(extname(entry).toLowerCase())) files.push(entry);
    } else if (/^licen[cs]es$/i.test(entry)) {
      for (const inner of readdirSync(path).sort()) {
        if (statSync(join(path, inner)).isFile()) files.push(`${entry}/${inner}`);
      }
    }
  }
  return files;
}

// ---- Rust packages ------------------------------------------------------------

const cargoHome = process.env.CARGO_HOME || join(process.env.HOME, '.cargo');
const registry = join(cargoHome, 'registry', 'src');
if (!existsSync(registry)) fail(`no cargo registry at ${registry}; run \`cargo fetch --locked\` first`);
const registryRoots = readdirSync(registry).map((entry) => join(registry, entry));

function archive(name, version) {
  const directory = `${name}-${version}`;
  return registryRoots.map((root) => join(root, directory)).find((path) => existsSync(path)) ?? null;
}

function compare(left, right) {
  return left < right ? -1 : left > right ? 1 : 0;
}

function manifestField(manifest, field) {
  if (field === 'authors') {
    const block = /^authors\s*=\s*\[([\s\S]*?)\]/m.exec(manifest);
    return block ? [...block[1].matchAll(/"([^"]*)"/g)].map((match) => match[1]) : [];
  }
  return new RegExp(`^${field}\\s*=\\s*"([^"]*)"$`, 'm').exec(manifest)?.[1] ?? '';
}

function rustPackages() {
  const lock = readFileSync(join(ROOT, 'Cargo.lock'), 'utf8');
  const packages = [];
  let current;
  for (const line of lock.split('\n')) {
    if (line === '[[package]]') {
      current = {};
      packages.push(current);
    } else {
      const field = /^(name|version|source) = "(.+)"$/.exec(line);
      if (field && current) current[field[1]] = field[2];
    }
  }
  return packages
    .filter((item) => item.source?.startsWith('registry+'))
    .sort((left, right) => compare(left.name, right.name) || compare(left.version, right.version));
}

/**
 * Does the licence expression offer the plain Apache License 2.0 as one of its
 * choices? Older manifests join their choices with a slash instead of OR.
 */
function offersApache(licence) {
  const tokens = licence.split(/[\s/]+/);
  return tokens.some((token, index) => token === 'Apache-2.0' && tokens[index + 1] !== 'WITH');
}

function rustSection() {
  const overrides = readJson(join(LICENSES, 'overrides.json')).crates;
  const missing = [];
  const lines = [];
  for (const item of rustPackages()) {
    const id = `${item.name}-${item.version}`;
    const directory = archive(item.name, item.version);
    if (!directory) {
      missing.push(id);
      continue;
    }
    const manifest = readFileSync(join(directory, 'Cargo.toml'), 'utf8');
    const licence = manifestField(manifest, 'license') || manifestField(manifest, 'license-file') || '(none declared)';
    const authors = manifestField(manifest, 'authors');
    const override = overrides[id];
    const sources = []; // [label, content]
    let note = '';
    if (override) {
      for (const file of override.files) sources.push([file.replace(/^.*\//, ''), readFileSync(join(LICENSES, file), 'utf8')]);
      note = override.reason;
    } else {
      for (const file of licenceFiles(directory)) sources.push([file, readFileSync(join(directory, file), 'utf8')]);
      if (sources.length === 0) {
        if (!offersApache(licence)) {
          missing.push(`${id} (no licence text in its archive, and no Apache-2.0 among ${licence}; add it to src-tauri/licenses/overrides.json)`);
          continue;
        }
        sources.push(['the Apache License 2.0', readFileSync(join(LICENSES, 'standard', 'Apache-2.0.txt'), 'utf8')]);
        note = 'The archive of this package carries no licence text. It is used and distributed under the Apache License 2.0, one of the licences it declares.';
      }
    }
    const keys = sources.map(([label, content]) => use(keep(content), `${item.name} ${item.version} (${label})`));
    let line = `${item.name} ${item.version} - ${licence} - ${keys.map((key) => `[${key}]`).join(' ')}`;
    if (override && authors.length) line += ` - authors: ${authors.map((author) => author.replace(/\s*<.*?>$/, '')).join(', ')}`;
    lines.push(line);
    if (note) lines.push(`    ${note}`);
  }
  if (missing.length) fail(`no archive in the cargo registry for: ${missing.join(', ')}`);
  return lines;
}

// ---- the window ---------------------------------------------------------------

function frontendSection() {
  const frontend = readJson(join(LICENSES, 'frontend.json'));
  const modules = new Set();
  const missing = [];
  const lines = [];
  for (const item of frontend.packages) {
    const directory = join(ROOT, 'node_modules', ...item.name.split('/'));
    if (!existsSync(join(directory, 'package.json'))) {
      missing.push(item.name);
      continue;
    }
    const manifest = readJson(join(directory, 'package.json'));
    modules.add(item.name);
    let files = licenceFiles(directory).filter((file) => !file.endsWith('.spdx'));
    let origin = directory;
    if (files.length === 0 && item.licenceFilesFrom) {
      origin = archive(...splitCrate(item.licenceFilesFrom));
      if (!origin) {
        missing.push(`${item.licenceFilesFrom} (for ${item.name})`);
        continue;
      }
      files = licenceFiles(origin);
    }
    if (files.length === 0) {
      missing.push(`${item.name}@${manifest.version} (no licence text in node_modules; name a crate in licenceFilesFrom or add the text)`);
      continue;
    }
    const licence = typeof manifest.license === 'string' ? manifest.license : JSON.stringify(manifest.license ?? '(none declared)');
    const keys = files.map((file) => use(keep(readFileSync(join(origin, file), 'utf8')), `${item.name} ${manifest.version} (${file})`));
    lines.push(`${item.name} ${manifest.version} - ${licence} - ${keys.map((key) => `[${key}]`).join(' ')}`);
    if (item.note) lines.push(`    ${item.note}`);
  }
  if (missing.length) fail(`missing for the window: ${missing.join(', ')}`);
  compareWithSourceMaps(modules);
  return { lines, about: frontend.about };
}

function splitCrate(id) {
  const name = id.slice(0, id.lastIndexOf('-'));
  return [name, id.slice(name.length + 1)];
}

/** When a build with source maps is in build/, every package it names has to be in frontend.json. */
function compareWithSourceMaps(modules) {
  const maps = [];
  const walk = (directory) => {
    for (const entry of readdirSync(directory)) {
      const path = join(directory, entry);
      if (statSync(path).isDirectory()) walk(path);
      else if (entry.endsWith('.js.map')) maps.push(path);
    }
  };
  const output = join(ROOT, 'build', '_app');
  if (!existsSync(output)) return;
  walk(output);
  const found = new Set();
  for (const map of maps) {
    for (const source of JSON.parse(readFileSync(map, 'utf8')).sources) {
      const at = source.indexOf('node_modules/');
      if (at < 0) continue;
      found.add(source.slice(at + 'node_modules/'.length).replace(/^(@[^/]+\/[^/]+|[^/]+)\/.*$/, '$1'));
    }
  }
  const unexpected = [...found].filter((name) => !modules.has(name));
  if (unexpected.length) fail(`build/ has source maps that name packages missing from src-tauri/licenses/frontend.json: ${unexpected.join(', ')}`);
}

// ---- fonts --------------------------------------------------------------------

/** The name table of an OpenType font, as id -> text. */
function fontNames(bytes) {
  const names = new Map();
  const count = bytes.readUInt16BE(4);
  for (let index = 0; index < count; index += 1) {
    const entry = 12 + index * 16;
    if (bytes.toString('latin1', entry, entry + 4) !== 'name') continue;
    const table = bytes.readUInt32BE(entry + 8);
    const records = bytes.readUInt16BE(table + 2);
    const strings = table + bytes.readUInt16BE(table + 4);
    for (let record = 0; record < records; record += 1) {
      const at = table + 6 + record * 12;
      const platform = bytes.readUInt16BE(at);
      const id = bytes.readUInt16BE(at + 6);
      const length = bytes.readUInt16BE(at + 8);
      const start = strings + bytes.readUInt16BE(at + 10);
      const raw = bytes.subarray(start, start + length);
      names.set(id, platform === 3 || platform === 0 ? raw.swap16().toString('utf16le') : raw.toString('latin1'));
    }
  }
  return names;
}

function fontSection() {
  const directory = join(ROOT, 'node_modules', '@lkmc', 'system7-ui', 'dist', 'assets', 'fonts');
  const licence = readFileSync(join(LICENSES, 'fonts', 'OFL-1.1.txt'), 'utf8');
  const lines = ['The fonts of @lkmc/system7-ui. The package is in the public domain; its fonts keep their own licence.'];
  for (const file of readdirSync(directory).sort()) {
    if (!/\.(otf|ttf)$/i.test(file)) continue;
    const names = fontNames(readFileSync(join(directory, file)));
    const copyright = names.get(0)?.split(/[\n\r]/)[0];
    if (!copyright || !/open\s*font\s*license/i.test(names.get(13) ?? '')) fail(`${file}: its name table names no copyright or another licence than the Open Font License`);
    const key = use(
      keep(`${copyright}\n\nThis Font Software is licensed under the SIL Open Font License, Version 1.1.\nThis license is copied below, and is also available with a FAQ at:\nhttps://openfontlicense.org\n\n\n${licence}`),
      `${names.get(4) ?? names.get(1) ?? file} (${file})`,
    );
    lines.push(`${names.get(4) ?? names.get(1) ?? file} (${file}) - ${copyright} - SIL Open Font License 1.1 [${key}]`);
  }
  return lines;
}

// ---- assembly -----------------------------------------------------------------

/** A section with a rule under its heading. */
function section(name, count, body) {
  const heading = count === null ? name : `${name} (${count})`;
  return `${heading}\n${'-'.repeat(heading.length)}\n${body}`;
}

/** The lines that start an entry; the others continue one. */
function entryCount(lines) {
  return lines.filter((line) => !line.startsWith('    ')).length;
}

const baegun = readJson(join(TAURI, 'tauri.conf.json')).version;
const rustLines = rustSection();
const frontend = frontendSection();
const fontLines = fontSection();

const sysroot = execFileSync('rustc', ['--print', 'sysroot'], { encoding: 'utf8' }).trim();
const rustc = execFileSync('rustc', ['--version'], { encoding: 'utf8' }).trim();
const standardLibrarySource = join(sysroot, 'share', 'doc', 'rust', 'COPYRIGHT-library.html');
if (!existsSync(standardLibrarySource)) fail(`${standardLibrarySource} does not exist`);

const document = `Notices of other people's work in Baegun ${baegun}
${'='.repeat(47 + baegun.length)}

Baegun's own code is released into the public domain under the Unlicense;
the LICENSE file of the source has its text. Baegun contains the work of
other people under their own licences. This file carries the copyright
notices and licence texts that those licences ask to travel with the
program.

Contents
  1. The Rust standard library
  2. Rust packages
  3. The window
  4. Fonts
  Licence texts

The Rust packages are listed for all systems together, and they include
the tools that run only while building. A package for one system contains
only the parts that its build needs. The source code of every Rust package
is available at https://crates.io/crates/<name>/<version>; packages under
the Mozilla Public License 2.0 can be obtained there in Source Code Form.

${section('The Rust standard library', null, `The Rust standard library is in every Baegun program. It is licensed
under the Apache License 2.0 or the MIT license, with parts under the
Unicode license and under the Apache License 2.0 with the LLVM exception.
The complete notices of the toolchain that built this copy, ${rustc},
are in RUST-STANDARD-LIBRARY-COPYRIGHT.html next to this file. It is the
toolchain's COPYRIGHT-library.html, unchanged.`)}

${section('Rust packages', entryCount(rustLines), rustLines.join('\n'))}

${section('The window', entryCount(frontend.lines), `${frontend.about}\n\n${frontend.lines.join('\n')}`)}

${section('Fonts', entryCount(fontLines) - 1, fontLines.join('\n'))}

${section('Licence texts', texts.size)}
The texts are unchanged copies. Each is printed once, under a key that the
lists above name.

${[...texts.entries()].map(([key, { content, users }]) => `[${key}]
Used by: ${users.join(', ')}
${RULE}
${content}
${RULE}`).join('\n\n')}
`;
const standardLibrary = readFileSync(standardLibrarySource);

function publish(path, content) {
  const current = existsSync(path) ? readFileSync(path) : null;
  const next = Buffer.from(content);
  if (current && current.equals(next)) return false;
  if (CHECK) {
    console.error(`third-party-notices: ${path} is out of date`);
    process.exitCode = 1;
    return false;
  }
  writeFileSync(path, next);
  return true;
}

const wroteNotices = publish(NOTICES, document);
const wroteStandardLibrary = publish(STANDARD_LIBRARY, standardLibrary);
console.log(
  `${CHECK ? 'checked' : wroteNotices || wroteStandardLibrary ? 'written' : 'unchanged'}: THIRD-PARTY-NOTICES.txt ` +
    `${(Buffer.byteLength(document) / 1024).toFixed(0)} KB, ${texts.size} licence texts, ` +
    `RUST-STANDARD-LIBRARY-COPYRIGHT.html ${(standardLibrary.length / 1024).toFixed(0)} KB (${rustc})`,
);
