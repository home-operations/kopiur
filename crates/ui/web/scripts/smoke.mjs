// Browser smoke test for the console, against a running one with real data:
//
//   mise run ui-smoke            # KOPIUR_SMOKE_URL, default http://127.0.0.1:5173
//
// jsdom has no layout, so the unit tests cannot see a clipped popover, a page
// that scrolls sideways or a request that fails. This opens every page and one row
// of every list and fails on any console error, failed request,
// endless skeleton, sideways overflow or missing title, then walks the flows
// that have broken before. It is read-only: every request that is not a GET is
// blocked here and recorded, so it is safe on any cluster.
//
// The browser is KOPIUR_SMOKE_CHROMIUM, else `chromium` on PATH, else the one
// `playwright-core install chromium` puts in Playwright's cache.
import { execFileSync } from "node:child_process";
import { chromium } from "playwright-core";

const BASE = (process.env.KOPIUR_SMOKE_URL ?? "http://127.0.0.1:5173").replace(/\/$/, "");
const PARALLEL = 8;
const PAGES = [
  "/",
  "/topology",
  "/repositories",
  "/maintenance",
  "/replications",
  "/snapshots",
  "/browse",
  "/restores",
  "/policies",
  "/schedules",
  "/doctor",
  "/gates",
];
// Every list whose rows open a drawer.
const LISTS = [
  "/repositories",
  "/maintenance",
  "/replications",
  "/snapshots",
  "/restores",
  "/policies",
  "/schedules",
];
const SIZES = [
  { width: 1440, height: 900 },
  { width: 390, height: 844 },
];

function browserPath() {
  if (process.env.KOPIUR_SMOKE_CHROMIUM) return process.env.KOPIUR_SMOKE_CHROMIUM;
  try {
    return execFileSync("sh", ["-c", "command -v chromium"], { encoding: "utf8" }).trim();
  } catch {
    return undefined;
  }
}

const browser = await chromium.launch({ executablePath: browserPath() });
const failures = [];
let checks = 0;

/** One check in a fresh page. `body` gets the page and a list of blocked writes. */
async function check(name, viewport, body) {
  checks += 1;
  const context = await browser.newContext({ viewport });
  const page = await context.newPage();
  page.setDefaultTimeout(10_000);
  const problems = [];
  const writes = [];
  page.on("console", (m) => {
    if (m.type() === "error") problems.push(`console error: ${m.text().slice(0, 300)}`);
  });
  page.on("pageerror", (e) => problems.push(`uncaught: ${e.message}`));
  page.on("response", (r) => {
    if (r.status() >= 400) problems.push(`${r.status()} ${r.url().replace(BASE, "")}`);
  });
  await page.route("**/api/**", (route) => {
    const request = route.request();
    if (request.method() === "GET") return route.continue();
    writes.push({ url: request.url().replace(BASE, ""), body: request.postDataJSON() });
    return route.fulfill({ status: 204 });
  });
  try {
    await body(page, writes);
  } catch (error) {
    problems.push(String(error.message).split("\n").slice(0, 3).join(" "));
  }
  for (const problem of new Set(problems)) {
    failures.push(`${name} @${viewport.width}: ${problem}`);
  }
  await context.close();
}

function assert(condition, message) {
  if (!condition) throw new Error(message);
}

async function open(page, path) {
  await page.goto(BASE + path, { waitUntil: "domcontentloaded" });
  await settled(page);
}

async function settled(page) {
  await page.locator("#main h1").first().waitFor({ timeout: 10_000 });
  await page.waitForFunction(() => document.querySelector(".skeleton") === null, null, {
    timeout: 10_000,
  });
}

async function fits(page) {
  const over = await page.evaluate(
    () => document.documentElement.scrollWidth - document.documentElement.clientWidth,
  );
  assert(over <= 1, `the page scrolls sideways by ${over}px`);
}

async function openFirstRow(page) {
  await page.locator("#main a.row-link").first().click();
  await page.locator(".side-panel__foot, .side-panel [role=tab], .drawer__head").first().waitFor();
  await settled(page);
}

const jobs = [];
const job = (name, viewport, body) => jobs.push(() => check(name, viewport, body));

for (const viewport of SIZES) {
  for (const path of PAGES) {
    job(path, viewport, async (page) => {
      await open(page, path);
      await fits(page);
      assert(/Kopiur$/.test(await page.title()), `title is "${await page.title()}"`);
    });
  }
  for (const path of LISTS) {
    job(`${path} drawer`, viewport, async (page) => {
      await open(page, path);
      const empty = (await page.locator("#main a.row-link").count()) === 0;
      assert(!empty, "no row to open: point this at a cluster with data (ui-dev-stack)");
      await openFirstRow(page);
      assert(page.url().includes("inspect="), "the open resource is not in the URL");
      for (const tab of await page.getByRole("tab").all()) {
        await tab.click();
        await settled(page);
      }
      await fits(page);
      await page.goBack();
      await page.waitForFunction(() => !location.search.includes("inspect="));
    });
  }
}

const [desktop, phone] = SIZES;

job("name filter survives a reload", desktop, async (page) => {
  await open(page, "/policies");
  const rows = page.locator("#main a.row-link");
  const all = await rows.count();
  await page.getByPlaceholder("Filter by name").fill("zz-none");
  await page.waitForFunction(() => location.search.includes("q="));
  assert((await rows.count()) === 0, "a name nothing matches still lists rows");
  await page.reload();
  await settled(page);
  assert((await rows.count()) === 0 && all > 0, "the filter was lost on reload");
});

job("restore asks before it writes", desktop, async (page, writes) => {
  await open(page, "/snapshots?phase=succeeded");
  const name = await page.locator("#main a.row-link").first().innerText();
  await openFirstRow(page);
  await page
    .locator(".side-panel__foot")
    .getByRole("button", { name: "Restore", exact: true })
    .click();
  const confirm = page.getByRole("button", { name: "Create the restore" });
  await page.getByLabel("Claim name").fill("smoke-claim");
  assert((await confirm.getAttribute("aria-disabled")) === "true", "overwrite was never asked");
  await page.getByRole("radio").first().click();
  await page.waitForFunction(
    (el) => el.getAttribute("aria-disabled") !== "true",
    await confirm.elementHandle(),
  );
  await confirm.click();
  await page.waitForTimeout(300);
  assert(writes.length === 1, `expected one request, saw ${writes.length}`);
  const sent = JSON.stringify(writes[0].body);
  assert(sent.includes("smoke-claim"), `the claim is not in the request: ${sent}`);
  assert(sent.includes(name.trim()), `the snapshot is not in the request: ${sent}`);
});

job("a failed refresh keeps the data", desktop, async (page) => {
  await open(page, "/policies");
  const before = await page.locator("#main a.row-link").count();
  await page.route("**/api/v1/policies**", (r) => r.abort());
  await page.evaluate(() => window.dispatchEvent(new Event("offline")));
  await page.evaluate(() => window.dispatchEvent(new Event("online")));
  await page.waitForTimeout(2_000);
  assert((await page.locator("#main a.row-link").count()) === before, "the rows disappeared");
});

job("the phone menu closes on navigation and stays closed on Back", phone, async (page) => {
  await open(page, "/policies");
  const nav = page.getByRole("link", { name: /^Snapshots/ }).first();
  assert(
    !(await nav.isVisible().catch(() => false)) || !(await inViewport(nav)),
    "menu starts open",
  );
  await page
    .getByRole("button", { name: /menu|navigation/i })
    .first()
    .click();
  await nav.click();
  await page.waitForURL("**/snapshots**");
  await page.waitForTimeout(400);
  assert(!(await inViewport(nav)), "the menu stayed open after navigating");
  await page.goBack();
  await page.waitForTimeout(400);
  assert(!(await inViewport(nav)), "the menu reopened on Back");
});

async function inViewport(locator) {
  const box = await locator.boundingBox().catch(() => null);
  return box !== null && box.x + box.width > 0 && (await locator.isVisible());
}

const queue = [...jobs];
await Promise.all(
  Array.from({ length: PARALLEL }, async () => {
    while (queue.length > 0) await queue.shift()();
  }),
);
await browser.close();

// The failed-refresh check causes its own network error on purpose.
const real = failures.filter((f) => !/keeps the data.*(ERR_FAILED|console error)/.test(f));
for (const failure of real.sort()) console.error(`FAIL ${failure}`);
console.log(`ui-smoke: ${checks} checks against ${BASE}, ${real.length} failures`);
process.exit(real.length === 0 ? 0 : 1);
