import { appHome, exec, readTextFile } from "herdr";

const RELEASE = "https://github.com/nrf110/herdr-sql/releases";
const CACHE = "sql.update-check.v2";
const DAY = 24 * 60 * 60 * 1000;

export function version(value) {
  const match = /^v?(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/.exec(String(value).trim());
  return match ? match.slice(1).join(".") : null;
}

export function newer(latest, installed) {
  const a = version(latest), b = version(installed);
  if (!a || !b) return false;
  const left = a.split(".").map(Number), right = b.split(".").map(Number);
  for (let i = 0; i < 3; i++) if (left[i] !== right[i]) return left[i] > right[i];
  return false;
}

async function latestRelease() {
  const result = await exec("curl", ["-fsSL", "--connect-timeout", "5", "--max-time", "15", "-o", "/dev/null", "-w", "%{url_effective}", `${RELEASE}/latest`], {timeout:20000});
  if (result.code !== 0) throw Error(result.stderr || "Release check failed");
  const url = result.stdout.trim();
  if (!url.startsWith(`${RELEASE}/tag/`)) throw Error("No stable release returned by GitHub");
  return url.slice(`${RELEASE}/tag/`.length);
}

export async function checkUpdate(force, storage = localStorage, request = latestRelease) {
  const installed = version(await readTextFile(`${appHome()}/mods/sql/.version`) || "");
  if (!installed) return { installed: null, latest: null };
  let cached;
  try { cached = JSON.parse(storage.getItem(CACHE) || "null"); } catch {}
  const now = Date.now();
  if (!force && cached && now >= cached.checked && now - cached.checked < DAY) {
    return { installed, latest: version(cached.latest), error: cached.error || "" };
  }
  storage.setItem(CACHE, JSON.stringify({ checked: now, latest: cached?.latest || null }));
  try {
    const latest = version(await request());
    if (!latest) throw new Error("No stable release returned by GitHub");
    storage.setItem(CACHE, JSON.stringify({ checked: now, latest }));
    return { installed, latest, fresh:true };
  } catch (error) {
    const text = error?.message || String(error);
    storage.setItem(CACHE, JSON.stringify({ checked: now, latest: cached?.latest || null, error: text }));
    return { installed, latest: version(cached?.latest), error: text };
  }
}
