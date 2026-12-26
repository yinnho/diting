#!/usr/bin/env node
"use strict";

/**
 * Zero-dependency npx wrapper for Diting (https://github.com/yinnho/diting).
 *
 * Resolution order:
 *   1. `DITING_BIN` environment override (if set)
 *   2. Existing `diting` on PATH (unless `DITING_NPX_FORCE_DOWNLOAD=1`)
 *   3. Cached release binary under `~/.cache/diting/npx/<version>/<target>/`
 *   4. On-demand download + SHA-256 verification from GitHub Releases
 *
 * Mirrors `install.sh` target selection (macOS arm64, Linux x64 gnu/musl,
 * Linux arm64 musl, Windows x64). Zero npm runtime dependencies.
 */

const crypto = require("node:crypto");
const { execFileSync, spawn } = require("node:child_process");
const fs = require("node:fs");
const https = require("node:https");
const os = require("node:os");
const path = require("node:path");

const PKG = require("../package.json");
const REPO = "yinnho/diting";

function detectLinuxLibc() {
  const override = (process.env.DITING_LIBC || "").trim().toLowerCase();
  if (override === "musl" || override === "gnu") return override;
  try {
    const out = execFileSync("ldd", ["--version"], {
      encoding: "utf8",
      stdio: ["ignore", "pipe", "pipe"],
    });
    if (/musl/i.test(out)) return "musl";
    const first = out.split("\n")[0] || "";
    const m = first.match(/(\d+)\.(\d+)\s*$/);
    if (m) {
      const maj = Number(m[1]);
      const min = Number(m[2]);
      if (maj < 2 || (maj === 2 && min < 38)) return "musl";
    }
  } catch {
    // Fallback to static musl if `ldd` is missing or fails.
    return "musl";
  }
  return "gnu";
}

function resolveTarget() {
  const p = process.platform;
  const a = process.arch;
  if (p === "darwin" && a === "arm64") return "aarch64-apple-darwin";
  if (p === "linux" && a === "arm64") return "aarch64-unknown-linux-musl";
  if (p === "linux" && a === "x64") {
    return detectLinuxLibc() === "musl"
      ? "x86_64-unknown-linux-musl"
      : "x86_64-unknown-linux-gnu";
  }
  if (p === "win32" && a === "x64") return "x86_64-pc-windows-msvc";
  throw new Error(
    `No prebuilt Diting binary for ${p}/${a}. Build from source: cargo build --release -p diting-browser --features stealth,screenshot`
  );
}

function findOnPath() {
  if (process.env.DITING_NPX_FORCE_DOWNLOAD === "1") return null;
  const exe = process.platform === "win32" ? "diting.exe" : "diting";
  const selfDir = path.resolve(__dirname);
  for (const dir of (process.env.PATH || "").split(path.delimiter)) {
    if (!dir) continue;
    const candidate = path.join(dir, exe);
    if (path.resolve(dir) === selfDir) continue;
    try {
      const st = fs.statSync(candidate);
      if (st.isFile()) {
        // Avoid recursing into this JS wrapper when installed globally via npm.
        const head = Buffer.alloc(4);
        const fd = fs.openSync(candidate, "r");
        try {
          fs.readSync(fd, head, 0, 4, 0);
        } finally {
          fs.closeSync(fd);
        }
        if (head[0] === 0x23 && head[1] === 0x21) continue; // "#!" script
        return candidate;
      }
    } catch {
      // ignore missing/unreadable entries
    }
  }
  return null;
}

function cacheDir(version, target) {
  const base =
    process.env.XDG_CACHE_HOME ||
    (process.platform === "win32"
      ? process.env.LOCALAPPDATA || path.join(os.homedir(), "AppData", "Local")
      : path.join(os.homedir(), ".cache"));
  return path.join(base, "diting", "npx", version, target);
}

function downloadBuffer(url, redirects = 5) {
  return new Promise((resolve, reject) => {
    const req = https.get(
      url,
      { headers: { "User-Agent": `diting-npx/${PKG.version}` } },
      (res) => {
        if (
          res.statusCode &&
          res.statusCode >= 300 &&
          res.statusCode < 400 &&
          res.headers.location
        ) {
          res.resume();
          if (redirects <= 0) {
            return reject(new Error(`Too many redirects fetching ${url}`));
          }
          const next = new URL(res.headers.location, url).toString();
          return resolve(downloadBuffer(next, redirects - 1));
        }
        if (res.statusCode !== 200) {
          res.resume();
          return reject(new Error(`HTTP ${res.statusCode} fetching ${url}`));
        }
        const chunks = [];
        res.on("data", (c) => chunks.push(c));
        res.on("end", () => resolve(Buffer.concat(chunks)));
      }
    );
    req.on("error", reject);
  });
}

async function ensureBinary() {
  if (process.env.DITING_BIN) {
    return process.env.DITING_BIN;
  }
  const existing = findOnPath();
  if (existing) return existing;

  const target = resolveTarget();
  const versionRaw = (process.env.DITING_VERSION || PKG.version).replace(/^v/, "");
  const tag = `v${versionRaw}`;
  const dir = cacheDir(tag, target);
  const exeName = process.platform === "win32" ? "diting.exe" : "diting";
  const binPath = path.join(dir, exeName);

  if (fs.existsSync(binPath)) {
    return binPath;
  }

  const asset = `diting-${versionRaw}-${target}.tar.gz`;
  const ghPrefix = process.env.DITING_GH_PROXY || "";
  const baseUrl = `${ghPrefix}https://github.com/${REPO}/releases/download/${tag}`;

  process.stderr.write(`[diting] downloading ${tag} (${target})...\n`);
  const [tarBuf, shaBuf] = await Promise.all([
    downloadBuffer(`${baseUrl}/${asset}`),
    downloadBuffer(`${baseUrl}/${asset}.sha256`),
  ]);

  const expected = shaBuf.toString("utf8").trim().split(/\s+/)[0];
  const actual = crypto.createHash("sha256").update(tarBuf).digest("hex");
  if (!expected || expected.toLowerCase() !== actual.toLowerCase()) {
    throw new Error(
      `SHA-256 mismatch for ${asset}: expected ${expected}, got ${actual}`
    );
  }

  fs.mkdirSync(dir, { recursive: true });
  const tmpTar = path.join(dir, `${asset}.${process.pid}.tmp`);
  fs.writeFileSync(tmpTar, tarBuf);
  try {
    execFileSync("tar", ["-xzf", tmpTar, "-C", dir], { stdio: "inherit" });
  } finally {
    try {
      fs.unlinkSync(tmpTar);
    } catch {
      // ignore cleanup error
    }
  }

  if (!fs.existsSync(binPath)) {
    throw new Error(`Archive ${asset} did not contain ${exeName}`);
  }
  if (process.platform !== "win32") {
    fs.chmodSync(binPath, 0o755);
  }
  return binPath;
}

ensureBinary()
  .then((binPath) => {
    const child = spawn(binPath, process.argv.slice(2), {
      stdio: "inherit",
      env: process.env,
    });
    child.on("exit", (code, signal) => {
      if (signal) {
        process.kill(process.pid, signal);
      } else {
        process.exit(code ?? 0);
      }
    });
    child.on("error", (err) => {
      process.stderr.write(`[diting] failed to launch ${binPath}: ${err.message}\n`);
      process.exit(1);
    });
  })
  .catch((err) => {
    process.stderr.write(`[diting] ${err.message}\n`);
    process.exit(1);
  });
