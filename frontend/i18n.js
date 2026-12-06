"use strict";

const eirI18n = (() => {
  const storageKey = "eir.language";
  const attributes = ["title", "placeholder", "aria-label"];
  const catalogs = new Map();
  const bindings = new Map();
  let languages = [];
  let language = "en";

  function t(key, params = {}) {
    const localized = catalogs.get(language);
    const english = catalogs.get("en");
    const template = localized?.[key] ?? english?.[key] ?? key;
    return template.replace(/\{([a-zA-Z][\w]*)\}/g, (placeholder, name) =>
      Object.hasOwn(params, name) ? String(params[name]) : placeholder);
  }

  function apply() {
    document.documentElement.lang = language;
    for (const element of document.querySelectorAll("[data-i18n]")) {
      element.textContent = t(element.dataset.i18n);
    }
    for (const attribute of attributes) {
      const key = "data-i18n-" + attribute;
      for (const element of document.querySelectorAll("[" + key + "]")) {
        element.setAttribute(attribute, t(element.getAttribute(key)));
      }
    }
    for (const [element, render] of bindings) element.textContent = render();
  }

  function bind(element, render) {
    bindings.set(element, render);
    element.textContent = render();
  }

  async function load(resource) {
    const response = await fetch("locales/" + resource + ".json");
    if (!response.ok) throw new Error("Could not load locale " + resource);
    return response.json();
  }

  function preferredLanguage(saved, preferences) {
    if (languages.some(entry => entry.id === saved)) return saved;
    for (const preference of preferences) {
      const tag = preference.toLowerCase();
      const exact = languages.find(entry => entry.id.toLowerCase() === tag);
      if (exact) return exact.id;
      const base = tag.split("-")[0];
      const regional = languages.find(entry => entry.id.toLowerCase().split("-")[0] === base);
      if (regional) return regional.id;
    }
    return "en";
  }

  async function select(id, persist = true) {
    if (!languages.some(entry => entry.id === id)) return false;
    if (!catalogs.has(id)) {
      try {
        catalogs.set(id, await load(id));
      } catch {
        return false;
      }
    }
    language = id;
    if (persist) {
      try { localStorage.setItem(storageKey, id); } catch { /* Storage can be unavailable. */ }
    }
    apply();
    return true;
  }

  async function initialize() {
    const [index, english] = await Promise.all([load("index"), load("en")]);
    languages = index;
    catalogs.set("en", english);
    let saved;
    try { saved = localStorage.getItem(storageKey); } catch { /* Use browser preferences. */ }
    if (!await select(preferredLanguage(saved, navigator.languages ?? []), false)) apply();
  }

  return { t, bind, initialize, select, get language() { return language; }, get languages() { return languages; } };
})();

const t = eirI18n.t;
