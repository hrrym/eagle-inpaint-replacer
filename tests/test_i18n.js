const assert = require("node:assert/strict");
const { readFileSync, readdirSync } = require("node:fs");
const { join } = require("node:path");
const { test } = require("node:test");
const vm = require("node:vm");

const frontend = join(__dirname, "../frontend");
const dir = join(frontend, "locales");
const read = id => JSON.parse(readFileSync(join(dir, id + ".json"), "utf8"));
const index = read("index");
const english = read("en");
const keys = Object.keys(english).sort();
const placeholders = value => Array.from(value.matchAll(/\{([a-zA-Z][\w]*)\}/g), match => match[1]).sort();

test("every locale is listed once and has the same keys and placeholders as English", () => {
  const ids = index.map(({ id, name }) => {
    assert.equal(Intl.getCanonicalLocales(id)[0], id);
    assert.equal(typeof name, "string");
    assert.ok(name.trim());
    return id;
  });
  assert.equal(new Set(ids).size, ids.length);
  for (const required of ["en", "ja", "zh-CN", "ko"]) assert.ok(ids.includes(required));
  assert.deepEqual(readdirSync(dir).filter(name => name.endsWith(".json")).sort(),
    [...ids, "index"].map(id => id + ".json").sort());
  for (const id of ids) {
    const catalog = read(id);
    assert.deepEqual(Object.keys(catalog).sort(), keys, id);
    for (const key of keys) {
      assert.equal(typeof catalog[key], "string", id + ": " + key);
      assert.ok(catalog[key].trim(), id + ": " + key);
      assert.deepEqual(placeholders(catalog[key]), placeholders(english[key]), id + ": " + key);
    }
  }
});

test("English contains every literal HTML, JavaScript, and Rust error key", () => {
  const html = readFileSync(join(frontend, "index.html"), "utf8");
  for (const [, key] of html.matchAll(/\bdata-i18n(?:-title|-placeholder|-aria-label)?="([^"]+)"/g)) {
    assert.ok(Object.hasOwn(english, key), key);
  }
  for (const script of ["inpaint.js", "ipc.js"]) {
    const source = readFileSync(join(frontend, script), "utf8");
    for (const [, key] of source.matchAll(/\bt\("([^"]+)"/g)) assert.ok(Object.hasOwn(english, key), key);
  }
  const rust = join(__dirname, "../src-tauri/src");
  for (const name of readdirSync(rust).filter(name => name.endsWith(".rs"))) {
    const source = readFileSync(join(rust, name), "utf8");
    for (const [, code] of source.matchAll(/AppError::coded\(\s*\d+,\s*"([^"]+)"/g)) {
      assert.ok(Object.hasOwn(english, "error." + code), name + ": " + code);
    }
  }
});

function fixture(saved, preferences, overrides = {}) {
  const attrs = new Map();
  const element = {
    dataset: { i18n: "settings.title" },
    getAttribute: key => ({
      "data-i18n-title": "image.next_key",
      "data-i18n-placeholder": "library.search_placeholder",
      "data-i18n-aria-label": "library.search",
    })[key],
    setAttribute: (key, value) => attrs.set(key, value),
  };
  const document = { documentElement: {}, querySelectorAll: () => [element] };
  const context = vm.createContext({
    document, navigator: { languages: preferences },
    localStorage: { getItem: () => saved, setItem: (_, id) => { saved = id; } },
    fetch: async path => {
      const id = path.match(/^locales\/(.+)\.json$/)[1];
      return { ok: true, json: async () => overrides[id] ?? read(id) };
    },
  });
  new vm.Script(readFileSync(join(frontend, "i18n.js"), "utf8")).runInContext(context);
  const i18n = vm.runInContext("eirI18n", context);
  return { i18n, document, element, attrs, stored: () => saved };
}

test("the saved language wins and live switching updates text and attributes", async () => {
  const app = fixture("ko", ["ja-JP"]);
  await app.i18n.initialize();
  assert.equal(app.document.documentElement.lang, "ko");
  assert.equal(app.element.textContent, read("ko")["settings.title"]);
  assert.equal(await app.i18n.select("ja"), true);
  const japanese = read("ja");
  assert.equal(app.stored(), "ja");
  assert.equal(app.document.documentElement.lang, "ja");
  assert.equal(app.element.textContent, japanese["settings.title"]);
  assert.equal(app.attrs.get("title"), japanese["image.next_key"]);
  assert.equal(app.attrs.get("placeholder"), japanese["library.search_placeholder"]);
  assert.equal(app.attrs.get("aria-label"), japanese["library.search"]);
});

test("browser languages and missing translations fall back to English", async () => {
  const app = fixture("unavailable", ["fr-CA", "zh-Hans-CN"], { "zh-CN": {} });
  await app.i18n.initialize();
  assert.equal(app.i18n.language, "zh-CN");
  assert.equal(app.i18n.t("generation.confirm_paid", { cost: 7, count: 2 }),
    "Generate 2 image(s) using up to 7 Anlas?");
  const fallback = fixture(null, ["fr-CA"]);
  await fallback.i18n.initialize();
  assert.equal(fallback.i18n.language, "en");
});

test("each locale renders the queued count and candidate removal label", async () => {
  const { i18n } = fixture(null, ["en"]);
  await i18n.initialize();
  for (const { id } of index) {
    assert.equal(await i18n.select(id), true);
    const catalog = read(id);
    assert.equal(i18n.t("generation.running_queued", { count: 5 }),
      catalog["generation.running_queued"].replace("{count}", "5"));
    assert.equal(i18n.t("candidate.remove_number", { number: 3 }),
      catalog["candidate.remove_number"].replace("{number}", "3"));
  }
});
