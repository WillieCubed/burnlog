#!/usr/bin/env node
const { spawnSync } = require("node:child_process");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const https = require("node:https");

const VERSION = require("../package.json").version;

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

function download(url, dest) {
  return new Promise((resolve, reject) => {
    https
      .get(url, (res) => {
        if (res.statusCode >= 300 && res.statusCode < 400 && res.headers.location) {
          return download(res.headers.location, dest).then(resolve, reject);
        }
        if (res.statusCode !== 200) {
          return reject(new Error(`HTTP ${res.statusCode} fetching ${url}`));
        }
        const file = fs.createWriteStream(dest);
        res.pipe(file);
        file.on("finish", () => file.close(resolve));
      })
      .on("error", reject);
  });
}

async function ensureBinary() {
  const { triple, ext, bin } = targetTriple();
  const cacheDir = path.join(os.homedir(), ".cache", "burnlog", "bin", `v${VERSION}`);
  const binPath = path.join(cacheDir, bin);
  if (fs.existsSync(binPath)) return binPath;
  fs.mkdirSync(cacheDir, { recursive: true });
  const archive = path.join(cacheDir, `burnlog.${ext}`);
  const url = `https://github.com/WillieCubed/burnlog/releases/download/v${VERSION}/burnlog-v${VERSION}-${triple}.${ext}`;
  await download(url, archive);
  const unpack = ext === "zip"
    ? spawnSync("powershell", ["-Command", `Expand-Archive -Force '${archive}' '${cacheDir}'`], { stdio: "inherit" })
    : spawnSync("tar", ["-xzf", archive, "-C", cacheDir], { stdio: "inherit" });
  if (unpack.status !== 0) {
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
