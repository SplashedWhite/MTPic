import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, readFileSync, readdirSync, realpathSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const OUTPUT = path.join(ROOT, "THIRD_PARTY_NOTICES.txt");
const TARGET = "x86_64-pc-windows-msvc";
const LICENSE_FILE = /^(?:licen[cs]e|copying|copyright|unlicense)(?:[._-].*)?$/i;

const mit = (copyright) => `MIT License

${copyright}

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.`;

const NSIS_NOTICE = `NSIS zlib/libpng license

Copyright (C) 1999-2026 Contributors

This software is provided 'as-is', without any express or implied warranty.
In no event will the authors be held liable for any damages arising from the
use of this software.

Permission is granted to anyone to use this software for any purpose,
including commercial applications, and to alter it and redistribute it
freely, subject to the following restrictions:

1. The origin of this software must not be misrepresented; you must not claim
   that you wrote the original software. If you use this software in a
   product, an acknowledgment in the product documentation would be
   appreciated but is not required.
2. Altered source versions must be plainly marked as such, and must not be
   misrepresented as being the original software.
3. This notice may not be removed or altered from any source distribution.`;

const hash = (value) => createHash("sha256").update(value).digest("hex");
const normalize = (value) => value.replace(/^\uFEFF/, "").replace(/\r\n?/g, "\n").trim();
const compare = (a, b) => a.name.localeCompare(b.name, "en") || a.version.localeCompare(b.version, "en");

function cargoMetadata() {
  try {
    return JSON.parse(execFileSync(process.env.CARGO || "cargo", [
      "metadata", "--format-version", "1", "--locked", "--filter-platform", TARGET
    ], {
      cwd: ROOT,
      encoding: "utf8",
      maxBuffer: 64 * 1024 * 1024,
      stdio: ["ignore", "pipe", "inherit"]
    }));
  } catch (cause) {
    throw new Error("无法读取 Cargo 依赖元数据。请确认 Windows MSVC Rust 工具链和依赖已安装。", { cause });
  }
}

function cargoPackages(metadata) {
  const manifest = path.normalize(path.join(ROOT, "src-tauri", "Cargo.toml")).toLowerCase();
  const app = metadata.packages.find((pkg) => path.normalize(pkg.manifest_path).toLowerCase() === manifest);
  if (!app) throw new Error("Cargo workspace 中没有找到 src-tauri/Cargo.toml。");

  const nodes = new Map(metadata.resolve.nodes.map((node) => [node.id, node]));
  const workspace = new Set(metadata.workspace_members);
  const visited = new Set();
  const queue = [app.id];
  while (queue.length) {
    const id = queue.shift();
    if (visited.has(id)) continue;
    visited.add(id);
    for (const dependency of nodes.get(id)?.deps || []) {
      if (dependency.dep_kinds.some((kind) => kind.kind === null || ["normal", "build"].includes(kind.kind))) {
        queue.push(dependency.pkg);
      }
    }
  }

  return metadata.packages
    .filter((pkg) => visited.has(pkg.id) && !workspace.has(pkg.id))
    .map((pkg) => ({
      name: pkg.name,
      version: pkg.version,
      license: pkg.license || (pkg.license_file ? `SEE ${pkg.license_file}` : ""),
      authors: pkg.authors || [],
      repository: pkg.repository || pkg.homepage || "",
      source: `https://crates.io/crates/${encodeURIComponent(pkg.name)}/${encodeURIComponent(pkg.version)}`,
      archive: `https://crates.io/api/v1/crates/${encodeURIComponent(pkg.name)}/${encodeURIComponent(pkg.version)}/download`,
      directory: path.dirname(pkg.manifest_path),
      explicitLicense: pkg.license_file || ""
    }))
    .sort(compare);
}

const manifestPath = (name, parent = ROOT) => path.join(parent, "node_modules", ...name.split("/"), "package.json");

function resolveNodeDependency(pkg, dependency) {
  let modules = pkg.directory;
  for (let index = 0; index < (pkg.name.startsWith("@") ? 2 : 1); index += 1) modules = path.dirname(modules);
  for (const candidate of [path.join(modules, ...dependency.split("/"), "package.json"), manifestPath(dependency)]) {
    if (existsSync(candidate)) return realpathSync(candidate);
  }
  return "";
}

function npmLicense(pkg) {
  if (typeof pkg.license === "string") return pkg.license;
  return (pkg.licenses || []).map((entry) => typeof entry === "string" ? entry : entry.type).filter(Boolean).join(" OR ");
}

function npmRepository(pkg) {
  const repository = typeof pkg.repository === "string" ? pkg.repository : pkg.repository?.url;
  return repository?.replace(/^git\+/, "").replace(/\.git$/, "") || pkg.homepage || "";
}

function nodePackages() {
  const root = JSON.parse(readFileSync(path.join(ROOT, "package.json"), "utf8"));
  const queue = Object.keys(root.dependencies || {}).map((name) => {
    const file = manifestPath(name);
    if (!existsSync(file)) throw new Error(`缺少前端依赖 ${name}。请先运行 pnpm install。`);
    return realpathSync(file);
  });
  const visited = new Set();
  const packages = [];

  while (queue.length) {
    const file = queue.shift();
    if (visited.has(file)) continue;
    visited.add(file);
    const manifest = JSON.parse(readFileSync(file, "utf8"));
    const record = {
      name: manifest.name,
      version: manifest.version,
      license: npmLicense(manifest),
      authors: manifest.author ? [typeof manifest.author === "string" ? manifest.author : manifest.author.name] : [],
      repository: npmRepository(manifest),
      source: `https://www.npmjs.com/package/${manifest.name}/v/${manifest.version}`,
      archive: "",
      directory: path.dirname(file),
      explicitLicense: ""
    };
    packages.push(record);
    const required = manifest.dependencies || {};
    const optional = manifest.optionalDependencies || {};
    for (const dependency of Object.keys({ ...required, ...optional })) {
      const resolved = resolveNodeDependency(record, dependency);
      if (resolved) queue.push(resolved);
      else if (!(dependency in optional)) throw new Error(`${manifest.name}@${manifest.version} 缺少依赖 ${dependency}。`);
    }
  }
  return packages.sort(compare);
}

function licenseFiles(pkg) {
  const files = new Set(
    readdirSync(pkg.directory, { withFileTypes: true })
      .filter((entry) => (entry.isFile() || entry.isSymbolicLink()) && LICENSE_FILE.test(entry.name))
      .map((entry) => path.join(pkg.directory, entry.name))
  );
  if (pkg.explicitLicense) {
    const file = path.isAbsolute(pkg.explicitLicense) ? pkg.explicitLicense : path.join(pkg.directory, pkg.explicitLicense);
    if (existsSync(file)) files.add(file);
  }
  return [...files].sort();
}

function licenseDocuments(packages) {
  const documents = new Map();
  for (const pkg of packages) {
    pkg.documents = [];
    for (const file of licenseFiles(pkg)) {
      const content = normalize(readFileSync(file, "utf8"));
      if (!content) continue;
      const id = hash(content).slice(0, 12);
      if (!documents.has(id)) documents.set(id, { id, content, filenames: new Set(), packages: new Set() });
      documents.get(id).filenames.add(path.basename(file));
      documents.get(id).packages.add(`${pkg.name}@${pkg.version}`);
      pkg.documents.push(id);
    }
    pkg.documents = [...new Set(pkg.documents)].sort();
  }
  return [...documents.values()].sort((a, b) => a.id.localeCompare(b.id));
}

function validate(packages, documents) {
  const missing = packages.filter((pkg) => !pkg.license);
  if (missing.length) throw new Error(`以下依赖缺少许可证元数据：${missing.map((pkg) => `${pkg.name}@${pkg.version}`).join(", ")}`);
  const corpus = documents.map((document) => document.content).join("\n").toLowerCase();
  for (const [id, marker] of [
    ["MIT", "permission is hereby granted, free of charge"],
    ["Apache-2.0", "apache license"],
    ["BSD-3-Clause", "redistribution and use in source and binary forms"],
    ["MPL-2.0", "mozilla public license"],
    ["Unicode-3.0", "unicode license v3"],
    ["Zlib", "this software is provided 'as-is'"],
    ["OFL-1.1", "sil open font license"]
  ]) {
    if (packages.some((pkg) => pkg.license.includes(id)) && !corpus.includes(marker)) {
      throw new Error(`没有找到 ${id} 的完整许可证文本。`);
    }
  }
}

function formatPackage(pkg) {
  const lines = [`- ${pkg.name}@${pkg.version}`, `  License: ${pkg.license}`, `  Source: ${pkg.source}`];
  if (pkg.repository && pkg.repository !== pkg.source) lines.push(`  Repository: ${pkg.repository}`);
  if (pkg.documents.length) lines.push(`  License documents: ${pkg.documents.join(", ")}`);
  else {
    lines.push("  License documents: upstream package contained no standalone license file;", "    its declared license text is included by another package below.");
    if (pkg.authors.filter(Boolean).length) lines.push(`  Upstream authors: ${pkg.authors.filter(Boolean).join(", ")}`);
  }
  return lines.join("\n");
}

function buildNotice(cargo, frontend, documents) {
  const mpl = cargo.filter((pkg) => pkg.license.includes("MPL-2.0"));
  return `MTPic THIRD-PARTY NOTICES
===========================

This file is generated by scripts/generate-third-party-notices.mjs.
Do not edit it manually. Regenerate it with: pnpm licenses:generate

Distribution target: ${TARGET}
Cargo.lock SHA-256: ${hash(readFileSync(path.join(ROOT, "Cargo.lock")))}
pnpm-lock.yaml SHA-256: ${hash(readFileSync(path.join(ROOT, "pnpm-lock.yaml")))}

MTPic itself is licensed separately under the MIT License in LICENSE. The
packages below retain their own copyrights and license terms. "OR" expressions
offer a license choice; "AND" expressions require all listed terms.

1. RUST/CARGO PACKAGES (${cargo.length})
================================

${cargo.map(formatPackage).join("\n\n")}

2. FRONTEND PACKAGES INCLUDED BY THE APPLICATION (${frontend.length})
=========================================================

This is the production dependency closure rooted at package.json dependencies.

${frontend.map(formatPackage).join("\n\n")}

3. MPL-2.0 SOURCE CODE AVAILABILITY
=======================================

MTPic contains the following unmodified MPL-2.0 components. Exact corresponding
source archives are available here. Modified MPL-covered files must remain
available under MPL-2.0.

${mpl.map((pkg) => `- ${pkg.name}@${pkg.version}\n  Source archive: ${pkg.archive}\n  Package page: ${pkg.source}`).join("\n\n")}

4. SPECIAL RUNTIME AND INSTALLER COMPONENTS
===============================================

Rust standard library
---------------------
License: MIT OR Apache-2.0 (MTPic relies on MIT)
Source: https://github.com/rust-lang/rust

${mit("Copyright (c) 2010 The Rust Project Developers")}

SQLite
------
The SQLite core compiled by rusqlite/libsqlite3-sys is dedicated to the public
domain. The Rust wrapper crates and their MIT texts appear in section 1.
Source and public-domain statement: https://www.sqlite.org/copyright.html

NSIS (Nullsoft Scriptable Install System)
-----------------------------------------
NSIS is primarily zlib/libpng licensed. Its LZMA module is CPL-1.0 with an
express static/dynamic linking exception; MTPic does not modify that module.
Complete terms and source: https://nsis.sourceforge.io/Docs/AppendixI.html

${NSIS_NOTICE}

nsis-tauri-utils
----------------
License: MIT OR Apache-2.0 (MTPic relies on MIT)
Source: https://github.com/tauri-apps/nsis-tauri-utils

${mit("Copyright (c) 2017 - Present Tauri Apps Contributors")}

5. UPSTREAM LICENSE DOCUMENTS
=================================

These documents are copied verbatim from installed upstream packages. Identical
documents appear once and use a 12-character SHA-256 identifier.

${documents.map((document) => `-------------------------------------------------------------------------------
License document: ${document.id}
Original filenames: ${[...document.filenames].sort().join(", ")}
Used by:
${[...document.packages].sort().map((pkg) => `  - ${pkg}`).join("\n")}

${document.content}`).join("\n\n")}
`;
}

function main() {
  const cargo = cargoPackages(cargoMetadata());
  const frontend = nodePackages();
  const documents = licenseDocuments([...cargo, ...frontend]);
  validate([...cargo, ...frontend], documents);
  const notice = buildNotice(cargo, frontend, documents);

  if (process.argv.includes("--check")) {
    if (!existsSync(OUTPUT) || normalize(readFileSync(OUTPUT, "utf8")) !== normalize(notice)) {
      throw new Error("THIRD_PARTY_NOTICES.txt 不是最新版本；请运行 pnpm licenses:generate。");
    }
    console.log("THIRD_PARTY_NOTICES.txt is up to date.");
  } else {
    writeFileSync(OUTPUT, notice, "utf8");
    console.log(`Generated THIRD_PARTY_NOTICES.txt: ${cargo.length} Cargo packages, ${frontend.length} frontend packages, ${documents.length} unique license documents.`);
  }
}

main();
