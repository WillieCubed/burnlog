#!/usr/bin/env node
const { execFileSync, spawnSync } = require("node:child_process");
const crypto = require("node:crypto");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const https = require("node:https");

const VERSION = require("../package.json").version;
const MAX_REDIRECTS = 5;

function targetTriple() {
  const plat = os.platform();
  const arch = os.arch();
  if (plat === "darwin" && arch === "arm64") return { triple: "aarch64-apple-darwin", ext: "tar.gz", bin: "burnlog" };
  if (plat === "darwin" && arch === "x64") return { triple: "x86_64-apple-darwin", ext: "tar.gz", bin: "burnlog" };
  if (plat === "linux" && arch === "x64") return { triple: "x86_64-unknown-linux-gnu", ext: "tar.gz", bin: "burnlog" };
  if (plat === "win32" && arch === "x64") return { triple: "x86_64-pc-windows-msvc", ext: "zip", bin: "burnlog.exe" };
  console.error(`burnlog: unsupported platform ${plat}-${arch}`);
  process.exit(1);
}

function getWithRedirects(url, onResponse, redirects = 0) {
  return new Promise((resolve, reject) => {
    const req = https.get(url, (res) => {
      if (res.statusCode >= 300 && res.statusCode < 400 && res.headers.location) {
        res.resume();
        if (redirects >= MAX_REDIRECTS) {
          return reject(new Error(`too many redirects fetching ${url}`));
        }
        let nextUrl;
        try {
          nextUrl = new URL(res.headers.location, url);
        } catch {
          return reject(new Error(`invalid redirect URL ${res.headers.location}`));
        }
        if (nextUrl.protocol !== "https:") {
          return reject(new Error(`refusing non-HTTPS redirect to ${nextUrl.toString()}`));
        }
        return getWithRedirects(nextUrl.toString(), onResponse, redirects + 1).then(resolve, reject);
      }
      if (res.statusCode !== 200) {
        res.resume();
        return reject(new Error(`HTTP ${res.statusCode} fetching ${url}`));
      }
      onResponse(res, resolve, reject);
    });
    req.on("error", reject);
  });
}

function download(url, dest) {
  return getWithRedirects(url, (res, resolve, reject) => {
    const file = fs.createWriteStream(dest);
    let settled = false;
    const fail = (err) => {
      if (settled) return;
      settled = true;
      file.destroy();
      fs.rmSync(dest, { force: true });
      reject(err);
    };
    file.on("error", fail);
    res.on("error", fail);
    res.pipe(file);
    file.on("finish", () => {
      file.close((err) => {
        if (err) return fail(err);
        if (!settled) {
          settled = true;
          resolve();
        }
      });
    });
  });
}

function downloadText(url) {
  return getWithRedirects(url, (res, resolve, reject) => {
    const chunks = [];
    res.on("data", (chunk) => chunks.push(chunk));
    res.on("end", () => resolve(Buffer.concat(chunks).toString("utf8")));
    res.on("error", reject);
  });
}

function parseSha256(raw) {
  const token = raw.trim().split(/\s+/)[0] || "";
  if (!/^[0-9a-fA-F]{64}$/.test(token)) {
    throw new Error("invalid SHA-256 checksum file");
  }
  return token.toLowerCase();
}

function verifySha256(filePath, expectedHex) {
  const actualHex = crypto.createHash("sha256").update(fs.readFileSync(filePath)).digest("hex");
  const expected = Buffer.from(expectedHex, "hex");
  const actual = Buffer.from(actualHex, "hex");
  if (!crypto.timingSafeEqual(expected, actual)) {
    throw new Error(`checksum mismatch (expected ${expectedHex}, got ${actualHex})`);
  }
}

async function ensureBinary() {
  const { triple, ext, bin } = targetTriple();
  const cacheDir = path.join(os.homedir(), ".cache", "burnlog", "bin", `v${VERSION}`);
  const binPath = path.join(cacheDir, bin);
  if (fs.existsSync(binPath)) return binPath;
  fs.mkdirSync(cacheDir, { recursive: true });
  const archive = path.join(cacheDir, `burnlog.${ext}`);
  const url = `https://github.com/WillieCubed/burnlog/releases/download/v${VERSION}/burnlog-v${VERSION}-${triple}.${ext}`;
  try {
    await download(url, archive);
    const expectedHex = parseSha256(await downloadText(`${url}.sha256`));
    verifySha256(archive, expectedHex);
  } catch (err) {
    fs.rmSync(archive, { force: true });
    throw err;
  }
  try {
    if (ext === "zip") {
      execFileSync(
        "powershell",
        [
          "-NoProfile",
          "-NonInteractive",
          "-Command",
          "Expand-Archive -Force -LiteralPath $env:BURNLOG_ARCHIVE -DestinationPath $env:BURNLOG_DEST",
        ],
        {
          stdio: "inherit",
          env: {
            ...process.env,
            BURNLOG_ARCHIVE: archive,
            BURNLOG_DEST: cacheDir,
          },
        }
      );
    } else {
      execFileSync("tar", ["-xzf", archive, "-C", cacheDir], { stdio: "inherit" });
    }
  } catch {
    fs.rmSync(archive, { force: true });
    console.error("burnlog: failed to extract release archive");
    process.exit(1);
  }
  fs.unlinkSync(archive);
  if (ext !== "zip") fs.chmodSync(binPath, 0o755);
  return binPath;
}

ensureBinary()
  .then((binPath) => {
    const res = spawnSync(binPath, process.argv.slice(2), { stdio: "inherit" });
    process.exit(res.status ?? 1);
  })
  .catch((err) => {
    console.error(`burnlog: ${err.message}`);
    process.exit(1);
  });
