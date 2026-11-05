// Screenshot real pages from the preview server.
// Usage: NODE_PATH=/tmp/ma3shot/node_modules node shoot.mjs <outdir> <path>... [--anon] [--mobile] [--lang=en-US]
import { createRequire } from "node:module";
const require = createRequire(import.meta.url);
const puppeteer = require(process.env.NODE_PATH ? `${process.env.NODE_PATH}/puppeteer-core` : "puppeteer-core");

const BASE = "http://127.0.0.1:8090";
const args = process.argv.slice(2);
const out = args.shift();
const anon = args.includes("--anon");
const mobile = args.includes("--mobile");
const user = (args.find((a) => a.startsWith("--user=")) || "--user=hct").slice(7);
const lang = (args.find((a) => a.startsWith("--lang=")) || "--lang=zh-CN").slice(7);
const paths = args.filter((a) => !a.startsWith("--"));

const browser = await puppeteer.launch({
  executablePath: "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
  headless: "new",
});
const page = await browser.newPage();
await page.setViewport(mobile ? { width: 390, height: 844, deviceScaleFactor: 2, isMobile: true } : { width: 1440, height: 900 });
const errors = [];
page.on("console", (m) => { if (m.type() === "error") errors.push(m.text()); });
page.on("pageerror", (e) => errors.push(String(e)));

if (!anon) {
  await page.goto(`${BASE}/auth/local?next=/home`);
  await page.type("#username", user);
  await page.type("#password", "previewpass123");
  await Promise.all([page.waitForNavigation(), page.click("button[type=submit]")]);
}
for (const p of paths) {
  const url = `${BASE}${p}${p.includes("?") ? "&" : "?"}lang=${lang}`;
  errors.length = 0;
  const res = await page.goto(url, { waitUntil: "networkidle0" });
  const name = (p.replace(/[^a-z0-9]+/gi, "_").replace(/^_|_$/g, "") || "root") + (anon ? "_anon" : user !== "hct" ? `_${user}` : "") + (mobile ? "_m" : "") + (lang === "en-US" ? "_en" : "");
  await page.screenshot({ path: `${out}/${name}.png`, fullPage: true });
  console.log(res.status(), p, `${out}/${name}.png`, errors.length ? `CONSOLE ERRORS: ${errors.join(" | ")}` : "");
}
await browser.close();
