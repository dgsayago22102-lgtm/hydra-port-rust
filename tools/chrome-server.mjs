// Standalone local HTTP server & webOS service bridge for running XuperTV in Google Chrome.
// Reuses the existing service modules (magis, proxy, dnsx, tvplus, netdiag, upstream, ffmpeg-relay)
// without modifying the webOS packaging or requiring `webos-service`.
import fs from "node:fs";
import http from "node:http";
import https from "node:https";
import { createRequire } from "node:module";
import os from "node:os";
import path from "node:path";
import { spawn, spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const require = createRequire(import.meta.url);
const Module = require("node:module");

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const rootDir = path.resolve(__dirname, "..");
const fidelityDir = path.join(rootDir, "webos", "fidelity");
const svcDir = path.join(
  rootDir,
  "webos",
  "services",
  "com.webosflux.xuptertv.fidelity.service"
);
const localTmpDir = path.join(os.tmpdir(), "xuper-local");
fs.mkdirSync(localTmpDir, { recursive: true });

const args = process.argv.slice(2);
const shouldOpenBrowser = args.includes("--open");
const explicitPort = args.find((a) => /^\d+$/.test(a));
const PORT = Number(explicitPort || process.env.PORT || 8920);
const HOST = process.env.HOST || "127.0.0.1";

function findWinGetFfmpeg(baseDir, depth = 0) {
  if (!baseDir || depth > 3) return "";
  try {
    const entries = fs.readdirSync(baseDir, { withFileTypes: true });
    for (const ent of entries) {
      const full = path.join(baseDir, ent.name);
      if (ent.isFile() && ent.name.toLowerCase() === "ffmpeg.exe") return full;
      if (ent.isDirectory()) {
        const found = findWinGetFfmpeg(full, depth + 1);
        if (found) return found;
      }
    }
  } catch {}
  return "";
}

// Detect desktop FFmpeg so Modo Fluido (fMP4 relay) works on Windows/macOS/Linux when available.
function detectDesktopFfmpeg() {
  const candidates = [];
  if (process.env.XUPER_FFMPEG) candidates.push(process.env.XUPER_FFMPEG);
  if (process.env.FFMPEG_PATH) candidates.push(process.env.FFMPEG_PATH);
  if (process.platform === "win32") {
    candidates.push(path.join(rootDir, "tools", "vendor", "ffmpeg.exe"));
    if (process.env.LOCALAPPDATA) {
      candidates.push(
        path.join(process.env.LOCALAPPDATA, "XuperTV", "runtime", "ffmpeg.exe")
      );
    }
    candidates.push("C:\\ffmpeg\\bin\\ffmpeg.exe");
    if (process.env.LOCALAPPDATA) {
      candidates.push(
        path.join(process.env.LOCALAPPDATA, "Microsoft", "WinGet", "Links", "ffmpeg.exe")
      );
      const wingetPkg = findWinGetFfmpeg(
        path.join(process.env.LOCALAPPDATA, "Microsoft", "WinGet", "Packages")
      );
      if (wingetPkg) candidates.push(wingetPkg);
    }
    const whereRes = spawnSync("where.exe", ["ffmpeg"], { encoding: "utf8" });
    if (whereRes.status === 0 && whereRes.stdout) {
      for (const line of whereRes.stdout.split(/\r?\n/)) {
        const trimmed = line.trim();
        if (trimmed) candidates.push(trimmed);
      }
    }
  } else {
    const whichRes = spawnSync("which", ["ffmpeg"], { encoding: "utf8" });
    if (whichRes.status === 0 && whichRes.stdout) {
      const trimmed = whichRes.stdout.trim();
      if (trimmed) candidates.push(trimmed);
    }
  }
  for (const bin of candidates) {
    try {
      if (!bin) continue;
      const probe = spawnSync(bin, ["-version"], {
        stdio: "ignore",
        timeout: 3000,
      });
      if (probe.status === 0) return bin;
    } catch {}
  }
  return "";
}

const desktopFfmpeg = detectDesktopFfmpeg();
if (desktopFfmpeg) {
  process.env.XUPER_FFMPEG = desktopFfmpeg;
}

// Redirect `/tmp/...` paths used by the webOS service modules to `os.tmpdir()/xuper-local/...`
// so Windows works seamlessly without modifying the core service modules.
function mapTmpPath(target) {
  if (typeof target === "string" && target.startsWith("/tmp/")) {
    return path.join(localTmpDir, target.slice(5));
  }
  return target;
}

const fsPatches = [
  "readFileSync",
  "writeFileSync",
  "appendFileSync",
  "existsSync",
  "statSync",
  "accessSync",
  "unlinkSync",
  "chmodSync",
  "createReadStream",
  "createWriteStream",
];
for (const fnName of fsPatches) {
  const orig = fs[fnName];
  if (typeof orig === "function") {
    fs[fnName] = function (p, ...rest) {
      return orig.call(fs, mapTmpPath(p), ...rest);
    };
  }
}

// Capture every Luna method registered by index.js via a lightweight `webos-service` shim.
const lunaHandlers = {};
const origLoad = Module._load;
Module._load = function (request, parent, isMain) {
  if (request === "webos-service") {
    return class WebOSServiceShim {
      constructor(name) {
        this.name = name;
        this.activityManager = {
          idleTimeout: 86400,
          create(_label, cb) {
            if (typeof cb === "function") cb({ returnValue: true });
          },
        };
      }
      register(methodName, handler) {
        lunaHandlers[String(methodName)] = handler;
      }
    };
  }
  return origLoad.call(this, request, parent, isMain);
};

const MIME_TYPES = {
  ".html": "text/html; charset=utf-8",
  ".js": "text/javascript; charset=utf-8",
  ".mjs": "text/javascript; charset=utf-8",
  ".css": "text/css; charset=utf-8",
  ".json": "application/json; charset=utf-8",
  ".png": "image/png",
  ".jpg": "image/jpeg",
  ".jpeg": "image/jpeg",
  ".webp": "image/webp",
  ".gif": "image/gif",
  ".svg": "image/svg+xml",
  ".ico": "image/x-icon",
  ".woff": "font/woff",
  ".woff2": "font/woff2",
  ".otf": "font/otf",
  ".ttf": "font/ttf",
  ".srt": "text/plain; charset=utf-8",
  ".vtt": "text/vtt; charset=utf-8",
};

function parseQueryValue(raw) {
  if (raw === "true") return true;
  if (raw === "false") return false;
  if (raw === "null") return null;
  if (raw === "undefined") return undefined;
  if (
    (raw.startsWith("{") && raw.endsWith("}")) ||
    (raw.startsWith("[") && raw.endsWith("]"))
  ) {
    try {
      return JSON.parse(raw);
    } catch {}
  }
  return raw;
}

function parsePayload(req, urlObj, bodyText) {
  let payload = {};
  if (urlObj.searchParams.has("q")) {
    try {
      const parsed = JSON.parse(urlObj.searchParams.get("q") || "{}");
      if (parsed && typeof parsed === "object") payload = parsed;
    } catch {}
  }
  for (const [k, v] of urlObj.searchParams.entries()) {
    if (k === "q") continue;
    payload[k] = parseQueryValue(v);
  }
  if (bodyText && req.method === "POST") {
    try {
      const parsedBody = JSON.parse(bodyText);
      if (parsedBody && typeof parsedBody === "object") {
        payload = { ...payload, ...parsedBody };
      }
    } catch {}
  }
  return payload;
}

function sendJson(res, status, data) {
  let json;
  try {
    json = JSON.stringify(data);
  } catch {
    json = '{"returnValue":false,"errorText":"respuesta no serializable"}';
  }
  if (res.writableEnded) return;
  res.writeHead(status, {
    "Content-Type": "application/json; charset=utf-8",
    "Content-Length": Buffer.byteLength(json),
    "Access-Control-Allow-Origin": "*",
    "Access-Control-Allow-Headers": "*",
    "Cache-Control": "no-store",
  });
  res.end(json);
}

function rewriteLocalUrl(urlStr) {
  if (typeof urlStr !== "string" || !urlStr) return urlStr;
  if (/^http:\/\/127\.0\.0\.1:8787\//i.test(urlStr)) {
    return urlStr.replace(/^http:\/\/127\.0\.0\.1:8787\//i, "/_relay/127.0.0.1:8787/");
  }
  return urlStr.replace(/^http:\/\/127\.0\.0\.1:\d+\/(media|hls|sub)\//i, "/$1/");
}

// Chrome cannot decode raw MPEG-TS VOD directly in `<video>`, whereas `proxy.js`
// already exposes a virtual HLS playlist (`/media/<token>/stream.m3u8`) via `ts-indexer.js`
// that `hls.js` plays natively in Chrome.
function adaptResponseForBrowser(methodName, data) {
  if (!data || typeof data !== "object") return data;
  if (
    methodName === "resolve" &&
    !data.isRelay &&
    !data.isHls &&
    typeof data.proxyPath === "string" &&
    /\/stream\.ts(?:[?#]|$)/i.test(data.proxyPath)
  ) {
    data.proxyPath = data.proxyPath.replace(/\/stream\.ts([?#]|$)/i, "/stream.m3u8$1");
    data.mime = "application/vnd.apple.mpegurl";
    data.isHls = true;
  }
  if (typeof data.proxyPath === "string") {
    data.proxyPath = rewriteLocalUrl(data.proxyPath);
  }
  if (Array.isArray(data.subtitles)) {
    data.subtitles = data.subtitles.map((sub) =>
      sub && typeof sub === "object" && typeof sub.url === "string"
        ? { ...sub, url: rewriteLocalUrl(sub.url) }
        : sub
    );
  }
  return data;
}

const GITHUB_UPDATE_OWNER = "dgsayago22102-lgtm";
const GITHUB_UPDATE_REPO = "hydra-port-rust";
const GITHUB_RELEASES_HTML = `https://github.com/${GITHUB_UPDATE_OWNER}/${GITHUB_UPDATE_REPO}/releases`;
const GITHUB_LATEST_API = `https://api.github.com/repos/${GITHUB_UPDATE_OWNER}/${GITHUB_UPDATE_REPO}/releases/latest`;
let cachedUpdateCheck = null;

function readCurrentAppVersion() {
  try {
    const cargo = fs.readFileSync(path.join(rootDir, "src-tauri", "Cargo.toml"), "utf8");
    const m = /^version\s*=\s*"([^"]+)"/m.exec(cargo);
    if (m && m[1]) return m[1].trim();
  } catch {}
  try {
    const ver = JSON.parse(fs.readFileSync(path.join(rootDir, "version.json"), "utf8"));
    if (ver && ver.version) return String(ver.version).trim();
  } catch {}
  return "3.1.97";
}

function parseSemVerTuple(raw) {
  const cleaned = String(raw || "")
    .trim()
    .replace(/^v/i, "")
    .split(/[-+]/)[0];
  const parts = cleaned.split(".");
  return [
    parseInt(parts[0], 10) || 0,
    parseInt(parts[1], 10) || 0,
    parseInt(parts[2], 10) || 0,
  ];
}

function isNewerSemVer(latest, current) {
  const a = parseSemVerTuple(latest);
  const b = parseSemVerTuple(current);
  for (let i = 0; i < 3; i++) {
    if (a[i] > b[i]) return true;
    if (a[i] < b[i]) return false;
  }
  return false;
}

function isAllowedGithubUrl(rawUrl) {
  try {
    const u = new URL(String(rawUrl || ""));
    if (u.protocol !== "https:") return false;
    const host = u.hostname.toLowerCase();
    return (
      host === "github.com" ||
      host === "api.github.com" ||
      host === "raw.githubusercontent.com" ||
      host.endsWith(".githubusercontent.com")
    );
  } catch {
    return false;
  }
}

function selectWindowsReleaseAsset(assets) {
  if (!Array.isArray(assets)) return null;
  let best = null;
  for (const asset of assets) {
    const name = String((asset && asset.name) || "").trim();
    const dl = String((asset && asset.browser_download_url) || "").trim();
    if (!name || !dl || !isAllowedGithubUrl(dl)) continue;
    const lower = name.toLowerCase();
    let score = 0;
    if (lower.endsWith("-setup.exe") || (lower.endsWith(".exe") && lower.includes("setup"))) {
      score = lower.includes("x64") || lower.includes("win") || lower.includes("hydra") ? 100 : 90;
    } else if (lower.endsWith(".exe") && !lower.includes("portable")) {
      score = 80;
    } else if (lower.endsWith(".msi")) {
      score = 70;
    } else if (lower.endsWith(".exe")) {
      score = 60;
    }
    if (!score) continue;
    const size = Number(asset.size) || 0;
    const digestRaw = String((asset && asset.digest) || "");
    let sha256 = "";
    if (digestRaw.startsWith("sha256:")) {
      const hex = digestRaw.slice(7).trim().toLowerCase();
      if (/^[0-9a-f]{64}$/.test(hex)) sha256 = hex;
    }
    if (!best || score > best.score) {
      best = { score, name, url: dl, size, sha256 };
    }
  }
  return best;
}

function fetchGithubJson(targetUrl, currentVersion, redirectsLeft = 5) {
  return new Promise((resolve, reject) => {
    if (!isAllowedGithubUrl(targetUrl)) {
      reject(new Error("URL fuera de dominios oficiales de GitHub"));
      return;
    }
    const req = https.get(
      targetUrl,
      {
        headers: {
          "User-Agent": `HydraPortWindows/${currentVersion}`,
          Accept: "application/vnd.github+json",
        },
        timeout: 15000,
      },
      (upRes) => {
        if (upRes.statusCode >= 300 && upRes.statusCode < 400 && upRes.headers.location) {
          upRes.resume();
          if (redirectsLeft <= 0) {
            reject(new Error("Demasiadas redirecciones desde GitHub Releases"));
            return;
          }
          const nextUrl = new URL(upRes.headers.location, targetUrl).toString();
          fetchGithubJson(nextUrl, currentVersion, redirectsLeft - 1).then(resolve, reject);
          return;
        }
        const chunks = [];
        upRes.on("data", (c) => chunks.push(c));
        upRes.on("end", () => {
          const text = Buffer.concat(chunks).toString("utf8");
          if (upRes.statusCode === 404) {
            resolve({ status: 404, data: null });
            return;
          }
          if (upRes.statusCode < 200 || upRes.statusCode >= 300) {
            reject(new Error(`GitHub respondió HTTP ${upRes.statusCode}`));
            return;
          }
          try {
            resolve({ status: upRes.statusCode, data: JSON.parse(text) });
          } catch (err) {
            reject(new Error(`Respuesta inválida de GitHub: ${err && err.message ? err.message : err}`));
          }
        });
      }
    );
    req.on("error", (err) => {
      reject(new Error(`No se pudo consultar GitHub Releases: ${err && err.message ? err.message : err}`));
    });
    req.on("timeout", () => {
      try { req.destroy(); } catch {}
      reject(new Error("Tiempo de espera agotado al consultar GitHub Releases"));
    });
  });
}

async function checkGithubReleaseUpdate(force) {
  const current = readCurrentAppVersion();
  if (!force && cachedUpdateCheck && Date.now() - cachedUpdateCheck.at < 300000) {
    return cachedUpdateCheck.data;
  }
  const res = await fetchGithubJson(GITHUB_LATEST_API, current);
  if (res.status === 404 || !res.data) {
    const empty = {
      returnValue: true,
      updateAvailable: false,
      currentVersion: current,
      latestVersion: current,
      downloadUrl: "",
      assetName: "",
      assetSize: 0,
      sha256: "",
      changelog: "",
      releaseDate: "",
      htmlUrl: GITHUB_RELEASES_HTML,
      noReleasesYet: true,
    };
    cachedUpdateCheck = { at: Date.now(), data: empty };
    return empty;
  }
  const rel = res.data;
  const tag = String(rel.tag_name || current).trim().replace(/^v/i, "");
  const latest = tag || current;
  const changelog = String(rel.body || "").trim();
  const releaseDate = String(rel.published_at || "").slice(0, 10);
  const htmlUrl = String(rel.html_url || GITHUB_RELEASES_HTML);
  const bestAsset = selectWindowsReleaseAsset(rel.assets);
  const downloadUrl = bestAsset ? bestAsset.url : "";
  const updateAvailable = Boolean(latest && isNewerSemVer(latest, current) && downloadUrl);
  const payload = {
    returnValue: true,
    updateAvailable,
    currentVersion: current,
    latestVersion: latest,
    downloadUrl,
    assetName: bestAsset ? bestAsset.name : "",
    assetSize: bestAsset ? bestAsset.size : 0,
    sha256: bestAsset ? bestAsset.sha256 : "",
    changelog,
    releaseDate,
    htmlUrl,
    noReleasesYet: false,
  };
  cachedUpdateCheck = { at: Date.now(), data: payload };
  return payload;
}

let cachedProxyMod = null;
function getProxyPort() {
  try {
    if (!cachedProxyMod) {
      cachedProxyMod = require(path.join(svcDir, "proxy.js"));
    }
    return cachedProxyMod && typeof cachedProxyMod.port === "function"
      ? Number(cachedProxyMod.port()) || 0
      : 0;
  } catch {
    return 0;
  }
}

function forwardLocalHttp(req, res, targetPort, targetPath, rewritePlaylistPort) {
  const fwdHeaders = { ...req.headers };
  delete fwdHeaders.host;
  delete fwdHeaders.connection;
  const upReq = http.request(
    {
      hostname: "127.0.0.1",
      port: targetPort,
      path: targetPath,
      method: req.method,
      headers: fwdHeaders,
    },
    (upRes) => {
      const ct = String(upRes.headers["content-type"] || "");
      const isPlaylist =
        rewritePlaylistPort &&
        (/\.m3u8(?:$|\?)/i.test(targetPath) || /mpegurl/i.test(ct));
      if (isPlaylist) {
        const chunks = [];
        upRes.on("data", (chunk) => chunks.push(chunk));
        upRes.on("end", () => {
          if (res.writableEnded) return;
          const prefixRe = new RegExp(`http://127\\.0\\.0\\.1:${rewritePlaylistPort}/`, "g");
          const body = Buffer.concat(chunks)
            .toString("utf8")
            .replace(prefixRe, "/");
          const outHeaders = { ...upRes.headers };
          delete outHeaders["transfer-encoding"];
          outHeaders["content-length"] = Buffer.byteLength(body);
          outHeaders["access-control-allow-origin"] = "*";
          res.writeHead(upRes.statusCode || 200, outHeaders);
          res.end(body);
        });
        return;
      }
      const outHeaders = { ...upRes.headers };
      outHeaders["access-control-allow-origin"] = "*";
      res.writeHead(upRes.statusCode || 200, outHeaders);
      upRes.pipe(res);
    }
  );
  upReq.on("error", (err) => {
    if (!res.headersSent && !res.writableEnded) {
      res.writeHead(502, { "Content-Type": "text/plain; charset=utf-8" });
      res.end((err && err.message) || "Upstream proxy error");
    } else if (!res.writableEnded) {
      res.end();
    }
  });
  req.on("close", () => {
    if (!res.writableFinished) {
      try {
        upReq.destroy();
      } catch {}
    }
  });
  if (req.method !== "GET" && req.method !== "HEAD") {
    req.pipe(upReq);
  } else {
    upReq.end();
  }
}

function serveStatic(req, res, pathname) {
  let relPath = pathname === "/" ? "/index.html" : pathname;
  if (relPath === "/favicon.ico") relPath = "/images/hydra-port-windows.png";
  if (
    relPath === "/images/logo-mark.png" &&
    !fs.existsSync(path.join(fidelityDir, "images", "logo-mark.png"))
  ) {
    relPath = "/images/hydra-port-windows.png";
  }
  try {
    relPath = decodeURIComponent(relPath);
  } catch {
    res.writeHead(400).end("Bad request");
    return true;
  }

  const filePath = path.resolve(fidelityDir, "." + relPath);
  if (
    filePath !== fidelityDir &&
    !filePath.startsWith(fidelityDir + path.sep)
  ) {
    res.writeHead(403).end("Forbidden");
    return true;
  }

  let stat;
  try {
    stat = fs.statSync(filePath);
  } catch {
    return false;
  }
  if (stat.isDirectory()) {
    const idx = path.join(filePath, "index.html");
    if (!fs.existsSync(idx)) return false;
    return serveFile(res, idx);
  }
  return serveFile(res, filePath);
}

function serveFile(res, filePath) {
  fs.readFile(filePath, (err, content) => {
    if (err) {
      res.writeHead(err.code === "ENOENT" ? 404 : 500).end("Error");
      return;
    }
    const ext = path.extname(filePath).toLowerCase();
    res.writeHead(200, {
      "Content-Type": MIME_TYPES[ext] || "application/octet-stream",
      "Content-Length": content.length,
      "Cache-Control": "no-store",
      "X-Content-Type-Options": "nosniff",
    });
    res.end(content);
  });
  return true;
}

const server = http.createServer((req, res) => {
  if (req.method === "OPTIONS") {
    res.writeHead(204, {
      "Access-Control-Allow-Origin": "*",
      "Access-Control-Allow-Methods": "GET, POST, OPTIONS",
      "Access-Control-Allow-Headers": "*",
    });
    res.end();
    return;
  }

  let urlObj;
  try {
    urlObj = new URL(req.url, `http://${HOST}:${PORT}`);
  } catch {
    return sendJson(res, 400, { returnValue: false, errorText: "url invalida" });
  }

  const pathname = urlObj.pathname || "/";
  const methodName = pathname.replace(/^\/+/, "").replace(/\/+$/, "");

  if (
    methodName === "checkUpdate" ||
    methodName === "updateStatus" ||
    methodName === "installUpdate" ||
    methodName === "invalidateLive"
  ) {
    const chunks = [];
    req.on("data", (c) => chunks.push(c));
    req.on("end", async () => {
      const bodyText = chunks.length ? Buffer.concat(chunks).toString("utf8") : "";
      const payload = parsePayload(req, urlObj, bodyText);
      if (methodName === "checkUpdate") {
        const force =
          payload.force === true ||
          payload.force === 1 ||
          payload.force === "1" ||
          payload.force === "true";
        try {
          const info = await checkGithubReleaseUpdate(force);
          sendJson(res, 200, info);
        } catch (err) {
          sendJson(res, 200, {
            returnValue: false,
            errorText: (err && err.message) || "Error al consultar GitHub Releases",
          });
        }
        return;
      }
      if (methodName === "updateStatus") {
        sendJson(res, 200, {
          returnValue: true,
          status: {
            phase: "idle",
            percent: 0,
            downloadedBytes: 0,
            totalBytes: 0,
            message: "",
            error: "",
            targetVersion: "",
          },
        });
        return;
      }
      if (methodName === "installUpdate") {
        sendJson(res, 200, {
          returnValue: false,
          errorText:
            "La descarga e instalación automática de actualizaciones (.exe / .msi) se ejecuta desde la aplicación de escritorio Hydra Port Windows.",
        });
        return;
      }
      sendJson(res, 200, { returnValue: true });
    });
    return;
  }

  if (methodName && Object.prototype.hasOwnProperty.call(lunaHandlers, methodName)) {
    const chunks = [];
    req.on("data", (c) => chunks.push(c));
    req.on("end", () => {
      const bodyText = chunks.length ? Buffer.concat(chunks).toString("utf8") : "";
      const payload = parsePayload(req, urlObj, bodyText);
      const handler = lunaHandlers[methodName];
      let finished = false;
      const timer = setTimeout(() => {
        if (!finished) {
          finished = true;
          sendJson(res, 504, {
            returnValue: false,
            errorText: `el servicio no respondió a ${methodName} a tiempo`,
          });
        }
      }, 30000);

      const msg = {
        payload,
        isSubscription: false,
        subscribe() {},
        respond(resp) {
          if (finished) return;
          if (
            methodName === "resolve" &&
            desktopFfmpeg &&
            resp &&
            resp.returnValue !== false &&
            !resp.isRelay &&
            !payload._autoSmooth &&
            typeof lunaHandlers.resolveSmooth === "function" &&
            (/\.ts(?:[?#]|$)/i.test(resp.url || "") ||
              /video\/mp2t/i.test(resp.mime || "") ||
              /hevc|h\.?265/i.test(resp.codec || ""))
          ) {
            const smoothPayload = {
              ...payload,
              _autoSmooth: true,
              forceRelay: true,
              playbackMode: "smooth",
              container: "mp4",
            };
            const smoothMsg = {
              payload: smoothPayload,
              isSubscription: false,
              subscribe() {},
              respond(sResp) {
                if (finished) return;
                finished = true;
                clearTimeout(timer);
                if (sResp && sResp.returnValue !== false) {
                  sendJson(res, 200, adaptResponseForBrowser("resolveSmooth", sResp));
                } else {
                  sendJson(res, 200, adaptResponseForBrowser(methodName, resp));
                }
              },
            };
            try {
              lunaHandlers.resolveSmooth(smoothMsg);
              return;
            } catch {}
          }
          finished = true;
          clearTimeout(timer);
          const body =
            resp && typeof resp === "object"
              ? adaptResponseForBrowser(methodName, resp)
              : { returnValue: true, value: resp };
          sendJson(res, 200, body);
        },
      };

      try {
        handler(msg);
      } catch (err) {
        if (!finished) {
          finished = true;
          clearTimeout(timer);
          sendJson(res, 500, {
            returnValue: false,
            errorText: (err && err.message) || String(err),
          });
        }
      }
    });
    return;
  }

  if (pathname.startsWith("/_relay/127.0.0.1:8787/")) {
    const relayPath = req.url.replace(/^\/_relay\/127\.0\.0\.1:8787/, "") || "/";
    forwardLocalHttp(req, res, 8787, relayPath, 0);
    return;
  }

  if (
    pathname.startsWith("/media/") ||
    pathname.startsWith("/hls/") ||
    pathname.startsWith("/sub/")
  ) {
    const proxyPort = getProxyPort();
    if (!proxyPort) {
      res.writeHead(503, { "Content-Type": "text/plain; charset=utf-8" });
      res.end("Media proxy not started");
      return;
    }
    forwardLocalHttp(req, res, proxyPort, req.url, proxyPort);
    return;
  }

  if (req.method === "GET" || req.method === "HEAD") {
    if (serveStatic(req, res, pathname)) return;
  }

  sendJson(res, 404, {
    returnValue: false,
    errorText: `Not found: ${pathname}`,
  });
});

function findWindowsBrowserExe(preferEdge = false) {
  const chromeCandidates = [
    path.join(process.env.ProgramFiles || "C:\\Program Files", "Google\\Chrome\\Application\\chrome.exe"),
    path.join(process.env["ProgramFiles(x86)"] || "C:\\Program Files (x86)", "Google\\Chrome\\Application\\chrome.exe"),
    path.join(process.env.LocalAppData || "", "Google\\Chrome\\Application\\chrome.exe"),
  ];
  const edgeCandidates = [
    path.join(process.env["ProgramFiles(x86)"] || "C:\\Program Files (x86)", "Microsoft\\Edge\\Application\\msedge.exe"),
    path.join(process.env.ProgramFiles || "C:\\Program Files", "Microsoft\\Edge\\Application\\msedge.exe"),
    path.join(process.env.LocalAppData || "", "Microsoft\\Edge\\Application\\msedge.exe"),
  ];
  const ordered = preferEdge
    ? [...edgeCandidates, ...chromeCandidates]
    : [...chromeCandidates, ...edgeCandidates];
  const found = ordered.find((p) => p && fs.existsSync(p));
  if (found) return found;
  for (const binName of preferEdge ? ["msedge.exe", "chrome.exe"] : ["chrome.exe", "msedge.exe"]) {
    const res = spawnSync("where.exe", [binName], { encoding: "utf8" });
    if (res.status === 0 && res.stdout) {
      const first = res.stdout.split(/\r?\n/).map((l) => l.trim()).find(Boolean);
      if (first && fs.existsSync(first)) return first;
    }
  }
  return "";
}

function openInChrome(url) {
  if (process.platform === "win32") {
    const preferEdge = args.includes("--edge");
    const appMode = args.includes("--app");
    const browserExe = findWindowsBrowserExe(preferEdge);
    if (browserExe) {
      const label = /msedge\.exe$/i.test(browserExe) ? "Microsoft Edge" : "Google Chrome";
      console.log(` Abriendo en ${label}${appMode ? " (modo ventana)" : ""}...`);
      const launchArgs = appMode ? [`--app=${url}`] : [url];
      spawn(browserExe, launchArgs, { detached: true, stdio: "ignore" }).unref();
      return;
    }
    spawn("cmd", ["/c", "start", "", url], { detached: true, stdio: "ignore" }).unref();
    return;
  }
  const cmd = process.platform === "darwin" ? "open" : "xdg-open";
  spawn(cmd, [url], { detached: true, stdio: "ignore" }).unref();
}

// Bind the unified port BEFORE requiring index.js so `startHttpApi()` inside index.js
// does not steal or conflict with our Chrome server.
server.on("error", (err) => {
  if (err && err.code === "EADDRINUSE" && !explicitPort) {
    console.warn(`[chrome-server] Puerto ${PORT} ocupado, buscando puerto libre...`);
    server.listen(0, HOST);
    return;
  }
  console.error("[chrome-server] Error al iniciar servidor:", err && err.message ? err.message : err);
  process.exit(1);
});

server.listen(PORT, HOST, () => {
  const actualPort = server.address().port;
  const appUrl = `http://${HOST}:${actualPort}`;
  require(path.join(svcDir, "index.js"));
  console.log("");
  console.log("==============================================================");
  console.log(` Hydra Launcher Local Server listo en: ${appUrl}`);
  console.log(` Metodos del servicio cargados: ${Object.keys(lunaHandlers).length}`);
  console.log(
    ` FFmpeg escritorio (Modo Fluido): ${
      desktopFfmpeg ? desktopFfmpeg : "no detectado (Modo Normal + hls.js activo)"
    }`
  );
  console.log("==============================================================");
  console.log("");
  if (shouldOpenBrowser) {
    openInChrome(appUrl);
  }
});
