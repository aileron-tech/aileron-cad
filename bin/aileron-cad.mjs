#!/usr/bin/env node
// Copyright (c) 2026 Aileron Technologies SAS
// SPDX-License-Identifier: AGPL-3.0-only OR LicenseRef-Aileron-Commercial
//
// Thin CLI launcher for Aileron CAD.
// Fetches and SHA-256-verifies the matching native Rust binary from GitHub Releases
// on first run, caches it locally, and executes it transparently.

import { createHash } from "node:crypto";
import { spawnSync } from "node:child_process";
import {
  chmodSync,
  existsSync,
  mkdirSync,
  readFileSync,
  renameSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { homedir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const REPO = "aileron-tech/aileron-cad";
const BIN_DIR = dirname(fileURLToPath(import.meta.url));
const PKG_PATH = resolve(BIN_DIR, "..", "package.json");

function readVersion() {
  const raw = readFileSync(PKG_PATH, "utf8");
  const parsed = JSON.parse(raw);
  if (typeof parsed.version !== "string" || parsed.version.length === 0) {
    throw new Error(`Invalid version in ${PKG_PATH}`);
  }
  return parsed.version;
}

function resolveTarget(platform, arch) {
  if (platform === "darwin" && arch === "arm64") {
    return { target: "aarch64-apple-darwin", ext: "tar.gz", exe: "aileron-cad" };
  }
  if (platform === "darwin" && arch === "x64") {
    return { target: "x86_64-apple-darwin", ext: "tar.gz", exe: "aileron-cad" };
  }
  if (platform === "linux" && arch === "x64") {
    return { target: "x86_64-unknown-linux-gnu", ext: "tar.gz", exe: "aileron-cad" };
  }
  if (platform === "win32" && arch === "x64") {
    return { target: "x86_64-pc-windows-msvc", ext: "zip", exe: "aileron-cad.exe" };
  }
  throw new Error(
    `Unsupported platform ${platform}/${arch}. Download a release or build from source at https://github.com/${REPO}/releases`
  );
}

function defaultCacheRoot() {
  if (process.env.AILERON_CAD_CACHE_DIR) {
    return process.env.AILERON_CAD_CACHE_DIR;
  }
  if (process.env.XDG_CACHE_HOME) {
    return join(process.env.XDG_CACHE_HOME, "aileron-cad");
  }
  return join(homedir(), ".cache", "aileron-cad");
}

function parseChecksum(sha256SumsText, archiveName) {
  for (const line of sha256SumsText.split(/\r?\n/)) {
    const trimmed = line.trim();
    if (!trimmed) continue;
    const match = /^([0-9a-fA-F]{64})\s+\*?(.+)$/.exec(trimmed);
    if (match && match[2].trim() === archiveName) {
      return match[1].toLowerCase();
    }
  }
  throw new Error(`Checksum entry for ${archiveName} not found in SHA256SUMS`);
}

async function fetchBuffer(url) {
  const response = await fetch(url, {
    redirect: "follow",
    headers: { "User-Agent": "aileron-cad-installer" },
  });
  if (!response.ok) {
    throw new Error(`Failed to download ${url} (HTTP ${response.status})`);
  }
  return Buffer.from(await response.arrayBuffer());
}

async function ensureBinary(version) {
  if (process.env.AILERON_CAD_BIN && existsSync(process.env.AILERON_CAD_BIN)) {
    return process.env.AILERON_CAD_BIN;
  }

  const { target, ext, exe } = resolveTarget(process.platform, process.arch);
  const tag = `v${version}`;
  const versionDir = join(defaultCacheRoot(), `${tag}-${target}`);
  const binPath = join(versionDir, exe);

  if (existsSync(binPath)) {
    return binPath;
  }

  const archiveName = `aileron-cad-${target}.${ext}`;
  const baseUrl = `https://github.com/${REPO}/releases/download/${tag}`;

  process.stderr.write(`[aileron-cad] Downloading ${archiveName} from GitHub Release ${tag}...\n`);
  const [sumsBuf, archiveBuf] = await Promise.all([
    fetchBuffer(`${baseUrl}/SHA256SUMS`),
    fetchBuffer(`${baseUrl}/${archiveName}`),
  ]);

  const expectedSha = parseChecksum(sumsBuf.toString("utf8"), archiveName);
  const actualSha = createHash("sha256").update(archiveBuf).digest("hex");
  if (actualSha !== expectedSha) {
    throw new Error(
      `SHA-256 mismatch for ${archiveName}: expected ${expectedSha}, got ${actualSha}`
    );
  }

  const parentDir = dirname(versionDir);
  mkdirSync(parentDir, { recursive: true });
  const stageDir = join(parentDir, `.stage-${process.pid}-${Date.now()}`);
  mkdirSync(stageDir, { recursive: true });

  try {
    const archivePath = join(stageDir, archiveName);
    writeFileSync(archivePath, archiveBuf);

    if (ext === "tar.gz") {
      const res = spawnSync("tar", ["-xzf", archivePath, "-C", stageDir], {
        stdio: "pipe",
        encoding: "utf8",
      });
      if (res.status !== 0) {
        throw new Error(`tar extraction failed: ${res.stderr || res.stdout}`);
      }
    } else {
      const res = spawnSync(
        "powershell",
        [
          "-NoProfile",
          "-Command",
          `Expand-Archive -Path '${archivePath}' -DestinationPath '${stageDir}' -Force`,
        ],
        { stdio: "pipe", encoding: "utf8" }
      );
      if (res.status !== 0) {
        throw new Error(`zip extraction failed: ${res.stderr || res.stdout}`);
      }
    }

    rmSync(archivePath, { force: true });
    const stagedBin = join(stageDir, exe);
    if (!existsSync(stagedBin)) {
      throw new Error(`Extracted archive did not contain ${exe}`);
    }
    if (process.platform !== "win32") {
      chmodSync(stagedBin, 0o755);
    }

    if (existsSync(versionDir)) {
      rmSync(stageDir, { recursive: true, force: true });
    } else {
      renameSync(stageDir, versionDir);
    }
  } catch (err) {
    rmSync(stageDir, { recursive: true, force: true });
    throw err;
  }

  return binPath;
}

async function main() {
  const version = readVersion();
  const binPath = await ensureBinary(version);
  const res = spawnSync(binPath, process.argv.slice(2), {
    stdio: "inherit",
    env: process.env,
  });
  if (res.error) {
    throw res.error;
  }
  process.exit(res.status ?? 1);
}

main().catch((err) => {
  process.stderr.write(`[aileron-cad] ${err instanceof Error ? err.message : String(err)}\n`);
  process.exit(1);
});
