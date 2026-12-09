const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const { join } = require("node:path");
const { test } = require("node:test");
const vm = require("node:vm");

const localization = readFileSync(join(__dirname, "../frontend/i18n.js"), "utf8");
const adapter = readFileSync(join(__dirname, "../frontend/ipc.js"), "utf8");
const script = readFileSync(join(__dirname, "../frontend/inpaint.js"), "utf8");
const html = readFileSync(join(__dirname, "../frontend/index.html"), "utf8");
const pngBytes = Uint8Array.of(0x89, 0x50, 0x4e, 0x47).buffer;

class Element {
  constructor(tag, id) {
    this.tag = tag;
    this.id = id;
    this.children = [];
    this.handlers = {};
    this.classList = { add() {}, remove() {}, toggle() {} };
    this.dataset = {};
    this.style = {};
    this.attributes = {};
    this.draws = [];
    this.checked = false;
    this.value = "";
  }

  addEventListener(name, callback) { this.handlers[name] = callback; }
  append(...children) { this.children.push(...children.flatMap(child => child.tag === "fragment" ? child.children : [child])); }
  replaceChildren(...children) { this.children = []; this.append(...children); }
  querySelectorAll(tag) {
    return this.children.flatMap(child => [...(child.tag === tag ? [child] : []), ...child.querySelectorAll(tag)]);
  }
  setAttribute(name, value) { this.attributes[name] = value; }
  setPointerCapture() {}
  removeAttribute(name) { delete this[name]; }
  scrollIntoView() {}
  getContext() { return { drawImage: (...args) => this.draws.push(args), getImageData: () => ({ data: this.pixels }) }; }
  showModal() { this.open = true; }
  close() { this.open = false; }
  focus() { this.focused = true; }
  getBoundingClientRect() { return { left: 10, top: 10, right: 100, bottom: 100 }; }
  toDataURL() { return "data:image/png;base64,cG5n"; }
}

async function setup(initialConfig) {
  const ui = Object.fromEntries(Array.from(html.matchAll(/<(\w+)\b[^>]*\sid="([^"]+)"/g),
    ([, tag, id]) => [id, new Element(tag, id)]));
  ui.strength.value = "0.65";
  ui.steps.value = "14";
  ui.scale.value = "4";
  ui.sampler.value = "k_euler_ancestral";
  ui.candidateZoom.checked = /id="candidateZoom"[^>]*\bchecked\b/.test(html);
  ui.original.toBlob = callback => callback(new Blob(["fake PNG"]));
  const document = new Element("document");
  document.documentElement = new Element("html");
  document.querySelectorAll = selector => selector === "[id]" ? Object.values(ui) : [];
  document.createElement = tag => new Element(tag);
  document.createDocumentFragment = () => new Element("fragment");
  const window = new Element("window");
  const confirmations = [];
  window.confirm = message => { confirmations.push(message); return false; };
  const requests = [];
  const responders = new Map();
  const connection = {
    ok: true, nai_configured: true, anlas_balance: 100,
    request_anlas_cap: 20, session_anlas_cap: 100, session_anlas_spent: 0,
  };
  responders.set("get_folders", { ok: true, folders: [] });
  responders.set("get_nai_status", connection);
  responders.set("discard_candidates", { ok: true });
  responders.set("get_app_config", initialConfig ?? { ok: true, backup_dir_configured: true, ...connection });
  let onClose;
  window.__TAURI__ = {
    core: {
      async invoke(command, envelope) {
        const body = envelope.args && JSON.parse(JSON.stringify(envelope.args));
        requests.push({ command, body });
        const id = body?.candidate_id ?? body?.item_id;
        let reply = responders.get(command + ":" + id) ?? responders.get(command);
        if (typeof reply === "function") reply = await reply();
        if (reply?.httpStatus) throw { status: reply.httpStatus, code: reply.code, message: reply.message };
        if (reply instanceof ArrayBuffer) return reply;
        if (command === "get_candidate_image") return pngBytes;
        if (command === "choose_backup_dir" && (reply == null || typeof reply === "string")) return reply ?? null;
        if (!reply) throw { status: 404, message: "Missing mock response" };
        return { ...reply };
      },
    },
    window: { getCurrentWindow: () => ({
      async onCloseRequested(handler) { onClose = handler; return () => {}; },
    }) },
  };
  const observers = [];
  const revoked = [];
  const urls = class extends URL {
    static revokeObjectURL(url) { revoked.push(url); URL.revokeObjectURL(url); }
  };
  const context = vm.createContext({
    document, window, URL: urls, ArrayBuffer, Blob,
    navigator: { languages: ["en"] },
    fetch: async path => ({ ok: true, json: async () => JSON.parse(readFileSync(join(__dirname, "../frontend", path))) }),
    crypto: require("node:crypto").webcrypto,
    Option: class extends Element { constructor(text, value) { super("option"); this.textContent = text; this.value = value; } },
    Image: class extends Element { constructor() { super("img"); } },
    ResizeObserver: class { observe() {} },
    IntersectionObserver: class {
      constructor(callback) { this.callback = callback; observers.push(this); this.targets = new Set(); }
      observe(target) { this.targets.add(target); }
      unobserve(target) { this.targets.delete(target); }
      disconnect() { this.targets.clear(); }
    },
    setTimeout: () => 0, clearTimeout: () => {},
  });
  // WebView2 reserves window.ipc for its native message transport.
  Object.defineProperty(context, "ipc", { value: {}, configurable: false });
  new vm.Script(localization, { filename: "i18n.js" }).runInContext(context);
  new vm.Script(adapter, { filename: "ipc.js" }).runInContext(context);
  new vm.Script(script, { filename: "inpaint.js" }).runInContext(context);
  const run = command => vm.runInContext(command, context);
  await run("startup");
  return { ui, context, run, window, document, confirmations, requests, responders, connection,
    close: event => onClose(event), observers, revoked };
}

test("keyboard and thumbnail clicks ask before discarding and cancellation preserves the editor", async () => {
  const app = await setup();
  app.run(`items = [
    {item_id:"left"}, {item_id:"current"}, {item_id:"right"}
  ]; index = 1; renderItems(); results = [{candidate_id:"paid"}]; renderCandidates();`);
  const keydown = app.document.handlers.keydown;
  for (const key of ["a", "d", "ArrowLeft", "ArrowRight"]) {
    keydown({ key, target: { closest: () => null }, preventDefault() {} });
  }
  assert.equal(app.confirmations.length, 4);
  assert.match(app.confirmations[0], /unapplied candidates/);
  assert.equal(app.run("index"), 1);
  assert.equal(app.run("results[0].candidate_id"), "paid");
  assert.equal(app.ui.candidates.children.length, 1);

  app.run("results = []; layers.paint.history.push({}); layers.mask.history.push({});");
  await app.ui.items.querySelectorAll("button")[2].handlers.click();
  assert.match(app.confirmations[4], /unsaved strokes/);
  assert.equal(app.run("layers.paint.history.length + layers.mask.history.length"), 2);
  assert.equal(app.run("index"), 1);

  app.window.confirm = () => true;
  await app.ui.items.querySelectorAll("button")[2].handlers.click();
  assert.equal(app.run("index"), 2);
  assert.equal(app.run("layers.paint.history.length + layers.mask.history.length"), 0);
});

test("mask presence rejects alpha 127 and accepts alpha 128", async () => {
  const { run, ui } = await setup();
  run("source = {width: 1, height: 1};");
  ui.mask.pixels = Uint8ClampedArray.from([65, 135, 255, 127]);
  assert.equal(run("updateMask(); maskPresent"), false);
  ui.mask.pixels[3] = 128;
  assert.equal(run("updateMask(); maskPresent"), true);
});

test("mask bounds use the inclusive alpha cutoff and focus crops clamp at image edges", async () => {
  const { run, ui } = await setup();
  const setAlpha = (x, y, alpha) => { ui.mask.pixels[4 * (y * 800 + x) + 3] = alpha; };
  const readRegion = code => JSON.parse(run("JSON.stringify(" + code + ")"));
  ui.mask.pixels = new Uint8ClampedArray(800 * 600 * 4);
  setAlpha(3, 599, 127);
  assert.equal(run("findMaskBbox(ui.mask.pixels, 800, 600)"), null);
  setAlpha(780, 0, 128);
  setAlpha(799, 9, 255);
  run("const bbox = findMaskBbox(ui.mask.pixels, 800, 600);");
  assert.deepEqual(readRegion("bbox"), { x: 780, y: 0, w: 20, h: 10 });
  assert.deepEqual(readRegion("makeFocusRect(bbox, 800, 600)"), { x: 544, y: 0, w: 256, h: 256 });
  assert.deepEqual(readRegion("makeFocusRect({x: 290, y: 200, w: 180, h: 40}, 800, 600)"),
    { x: 200, y: 40, w: 360, h: 360 });
  assert.deepEqual(readRegion("makeFocusRect({x: 0, y: 590, w: 5, h: 10}, 90, 600)"),
    { x: 0, y: 344, w: 90, h: 256 });
  assert.deepEqual(readRegion("makeFocusRect({x: 0, y: 0, w: 64, h: 48}, 64, 48)"),
    { x: 0, y: 0, w: 64, h: 48 });
});

test("source bitmap requests no color conversion and retries unsupported decode options", async () => {
  const { context, run } = await setup();
  const calls = [];
  context.createImageBitmap = async (_blob, options) => {
    calls.push({ ...options });
    if (calls.length === 1) throw new TypeError("unsupported decode options");
    return "bitmap";
  };
  assert.equal(await run("decodeSource({})"), "bitmap");
  assert.deepEqual(calls, [
    { imageOrientation: "none", colorSpaceConversion: "none", premultiplyAlpha: "none" },
    { imageOrientation: "none" },
  ]);
});

test("load prompt prefers structured NovelAI metadata over the compatibility field", async () => {
  const { run, ui, responders, requests } = await setup();
  run('items = [{item_id:"current"}]; index = 0; source = {sha:"hash"};');
  responders.set("get_item_metadata:current", {
    sha256: "hash", orig_prompt: "old parameters", prompt: "garden\ncharacter", negative_prompt: "blur",
  });
  await ui.loadPrompt.handlers.click();
  assert.equal(ui.prompt.value, "garden\ncharacter");
  assert.equal(ui.negative.value, "blur");
  assert.deepEqual(requests.at(-1), {
    command: "get_item_metadata", body: { folder_id: "", item_id: "current" },
  });
});

test("load prompt clears an empty NovelAI negative prompt while Medium keeps the control disabled", async () => {
  const { run, ui, responders } = await setup();
  run('items = [{item_id:"current"}]; index = 0; source = {sha:"hash"};');
  ui.negative.value = "previous negative";
  ui.model.value = "nai-diffusion-5-full-medium-inpainting";
  ui.model.handlers.change();
  responders.set("get_item_metadata:current", { sha256: "hash", prompt: "garden", negative_prompt: "" });
  await ui.loadPrompt.handlers.click();
  assert.equal(ui.prompt.value, "garden");
  assert.equal(ui.negative.value, "");
  assert.equal(ui.negative.disabled, true);
  ui.model.value = "nai-diffusion-5-full-inpainting";
  ui.model.handlers.change();
  assert.equal(ui.negative.disabled, false);
  assert.equal(ui.negative.value, "");
});

test("load prompt strips the A1111 trailer in legacy metadata", async () => {
  const { run, ui, responders } = await setup();
  run('items = [{item_id:"current"}]; index = 0; source = {sha:"hash"};');
  for (const [orig_prompt, positive, negative] of [
    ["one\r\ntwo\r\nNegative prompt: blur\r\nsmudge\r\n  Steps: 20, Seed: 42", "one\r\ntwo", "blur\r\nsmudge"],
    ["one\nSteps: uphill\n\tSteps: 20, Seed: 42", "one\nSteps: uphill", ""],
    ['{"prompt":"one","uc":"","negative_prompt":"ignored"}', "one", ""],
  ]) {
    responders.set("get_item_metadata:current", { sha256: "hash", orig_prompt });
    await ui.loadPrompt.handlers.click();
    assert.equal(ui.prompt.value, positive);
    assert.equal(ui.negative.value, negative);
  }
});

test("load prompt reports missing prompts and preserves the editor fields", async () => {
  const { run, ui, responders } = await setup();
  run('items = [{item_id:"current"}]; index = 0; source = {sha:"hash"};');
  ui.prompt.value = "draft";
  ui.negative.value = "draft negative";
  responders.set("get_item_metadata:current", { sha256: "hash", orig_prompt: null, prompt: null });
  await ui.loadPrompt.handlers.click();
  assert.equal(ui.feedback.textContent, "The original image has no embedded prompt.");
  assert.equal(ui.prompt.value, "draft");
  assert.equal(ui.negative.value, "draft negative");
});

test("a temporary base protects navigation and restoring redraws the opened Eagle image", async () => {
  const { ui, run, context, document, window, confirmations, requests, responders } = await setup();
  const eagle = Uint8Array.of(0xff, 0xd8, 1, 2).buffer;
  const candidate = pngBytes;
  responders.set("get_item_image:current", eagle);
  responders.set("get_candidate_image:one", candidate);
  const bitmaps = [];
  context.createImageBitmap = async (blob, options) => {
    assert.equal(options.colorSpaceConversion, "none");
    const bitmap = { blob, width: 64, height: 48, close() {} };
    bitmaps.push(bitmap);
    return bitmap;
  };
  await run(`items = [{item_id:"left"}, {item_id:"current"}, {item_id:"right"}];
    renderItems(); selectImage(1);`);
  const sha = run("source.sha");
  run(`results = [{candidate_id:"one"}]; renderCandidates();
    setTool("paint"); layers.paint.history.push({}); layers.mask.history.push({});
    maskPresent = true; maskPng = "old mask";`);
  const useBase = ui.candidates.children[0].querySelectorAll("button")[1];
  assert.equal(useBase.textContent, "Use as base image");
  await useBase.handlers.click();
  assert.equal(ui.original.draws.at(-1)[0], bitmaps[1]);
  assert.deepEqual(await bitmaps[1].blob.arrayBuffer(), candidate);
  assert.equal(ui.temporaryBase.hidden, false);
  assert.equal(ui.viewport.focused, true);
  assert.equal(ui.candidates.children.length, 1);
  assert.equal(ui.applyBase.disabled, false);
  assert.equal(run("layers.paint.history.length + layers.mask.history.length"), 0);
  assert.equal(run("maskPresent"), false);
  assert.equal(run("maskPng"), undefined);
  assert.equal(run("tool"), "mask");
  assert.equal(run("source.sha"), sha);

  for (const key of ["a", "d"]) {
    document.handlers.keydown({ key, target: { closest: () => null }, preventDefault() {} });
  }
  await ui.items.querySelectorAll("button")[2].handlers.click();
  assert.equal(confirmations.length, 3);
  for (const confirmation of confirmations) assert.match(confirmation, /temporary base/);
  assert.equal(run("index"), 1);
  assert.equal(run("baseCandidate.candidate_id"), "one");

  run('layers.mask.history.push({}); maskPresent = true; maskPng = "new mask";');
  await ui.restoreEagleBase.handlers.click();
  assert.match(confirmations.at(-1), /unsaved strokes/);
  assert.equal(run("layers.mask.history.length"), 1);

  run('layers.mask.history = []; results = [{candidate_id:"new"}]; renderCandidates();');
  await ui.restoreEagleBase.handlers.click();
  assert.match(confirmations.at(-1), /unapplied candidates/);
  assert.equal(run("results[0].candidate_id"), "new");

  run("layers.mask.history.push({});");
  await ui.restoreEagleBase.handlers.click();
  assert.match(confirmations.at(-1), /Return to the Eagle original\?[\s\S]*discard .*unsaved strokes, and unapplied candidates/);
  assert.equal(ui.original.draws.at(-1)[0], bitmaps[1]);
  assert.equal(ui.temporaryBase.hidden, false);
  assert.equal(run("baseCandidate.candidate_id"), "one");
  assert.equal(run("layers.mask.history.length"), 1);
  assert.equal(run("maskPng"), "new mask");
  assert.equal(run("results[0].candidate_id"), "new");

  window.confirm = () => true;
  await ui.restoreEagleBase.handlers.click();
  assert.equal(ui.original.draws.at(-1)[0], bitmaps[2]);
  assert.deepEqual(await bitmaps[2].blob.arrayBuffer(), eagle);
  assert.equal(ui.temporaryBase.hidden, true);
  assert.equal(ui.candidates.children.length, 0);
  assert.equal(run("layers.mask.history.length"), 0);
  assert.equal(run("maskPresent"), false);
  assert.equal(run("maskPng"), undefined);
  assert.equal(run("source.sha"), sha);
  assert.equal(run("baseCandidate"), null);
  assert.deepEqual(requests.filter(request => request.command === "get_item_image").map(request => request.body),
    [{ folder_id: "", item_id: "current", thumb: false }]);

  run(`results = [{candidate_id:"one"}]; renderCandidates();`);
  await ui.candidates.children[0].querySelectorAll("button")[1].handlers.click();
  window.confirm = () => assert.fail("a clean temporary base can be reset immediately");
  await ui.restoreEagleBase.handlers.click();
  assert.equal(ui.temporaryBase.hidden, true);
});

test("lightbox base selection survives a failed download and sends the chosen base with the Eagle hash", async () => {
  const { ui, run, context, requests, responders } = await setup();
  context.createImageBitmap = async () => ({ width: 64, height: 64, close() {} });
  await new Promise(setImmediate);
  run(`folderId = "fixture"; items = [{item_id:"target"}]; index = 0;
    source = {width: 64, height: 64, sha: "eagle-hash"};
    results = [1, 2].map(i => ({candidate_id:"choice-" + i}));
    renderCandidates();`);
  ui.candidates.children[0].querySelectorAll("button")[0].handlers.click();
  ui.lightboxNext.handlers.click();
  responders.set("get_candidate_image:choice-2", { httpStatus: 410 });
  await ui.lightboxUseBase.handlers.click();
  assert.equal(ui.candidateDialog.open, true);
  assert.match(ui.lightboxFeedback.textContent, /expired/);
  assert.equal(ui.candidates.children.length, 2);
  assert.equal(ui.temporaryBase.hidden, true);
  responders.set("get_candidate_image:choice-2", pngBytes);
  ui.lightboxBefore.checked = true;
  await ui.lightboxBefore.handlers.change();
  assert.match(ui.lightboxPreview.children[0].src, /^blob:/);
  await ui.lightboxUseBase.handlers.click();
  assert.equal(ui.candidateDialog.open, false);
  assert.equal(run("baseCandidate.candidate_id"), "choice-2");
  assert.deepEqual(requests.at(-1), { command: "get_candidate_image", body: { candidate_id: "choice-2" } });
  assert.equal(requests.some(request => request.command === "apply_candidate"), false);

  responders.set("estimate_inpaint", { ok: true, estimated_anlas: 0, max_n_samples: 4 });
  responders.set("generate_inpaint", {
    ok: true, candidates: [{ candidate_id: "final" }], actual_anlas: 0,
  });
  ui.mask.pixels = new Uint8ClampedArray(64 * 64 * 4);
  ui.mask.pixels[3] = 128;
  await run("updateMask(); quote = {estimated_anlas: 0}; updateControls(); generate();");
  const { body } = requests.find(request => request.command === "generate_inpaint");
  assert.equal(body.base_candidate_id, "choice-2");
  assert.equal(body.expected_sha256, "eagle-hash");
  assert.equal(body.mask_png, "cG5n");
  assert.equal(Object.hasOwn(body, "image_png"), false);
  assert.equal(Object.hasOwn(body, "underpaint_png"), false);
  assert.equal(ui.temporaryBase.hidden, false);

  run("layers.paint.history.push({});");
  await run("quote = {estimated_anlas: 0}; updateControls(); generate();");
  assert.equal(requests.filter(request => request.command === "generate_inpaint").at(-1).body.underpaint_png, "cG5n");

  responders.set("generate_inpaint", { httpStatus: 410, ok: false });
  await run("quote = {estimated_anlas: 0}; updateControls(); generate();");
  assert.match(ui.feedback.textContent, /expired.*Return to the Eagle original/);
  assert.equal(ui.temporaryBase.hidden, false);
});

test("candidate generation and apply controls survive a failed Before encode", async () => {
  const { run, ui, responders } = await setup();
  responders.set("estimate_inpaint", { ok: true, estimated_anlas: 0, width: 64, height: 64, max_n_samples: 4 });
  responders.set("generate_inpaint", {
    ok: true, candidates: [{ candidate_id: "new" }], actual_anlas: 0,
  });
  ui.original.toBlob = callback => callback(null);
  ui.mask.pixels = new Uint8ClampedArray(64 * 64 * 4);
  ui.mask.pixels[3] = 128;
  await new Promise(setImmediate);
  await run(`items = [{item_id:"target"}]; index = 0; source = {width: 64, height: 64, sha: "mock"};
    maskPresent = true; quote = {estimated_anlas: 0}; updateControls(); generate();`);
  assert.equal(ui.candidates.children.length, 1);
  ui.before.checked = true;
  await ui.before.handlers.change();
  assert.equal(ui.before.checked, false);
  assert.equal(run("results[0].candidate_id"), "new");
  assert.match(ui.candidates.querySelectorAll("img")[0].src, /^blob:/);
  assert.equal(ui.candidates.querySelectorAll("button").at(-1).disabled, false);
});

test("generation snapshots the mask region and the candidate previews crop Before and After at native size", async () => {
  const { run, ui, responders } = await setup();
  responders.set("estimate_inpaint", { ok: true, estimated_anlas: 0, max_n_samples: 4 });
  responders.set("generate_inpaint", {
    ok: true, candidates: [{ candidate_id: "one" }], actual_anlas: 0,
  });
  ui.mask.pixels = new Uint8ClampedArray(384 * 512 * 4);
  ui.mask.pixels[4 * (384 * 487 + 30) + 3] = 128;
  await new Promise(setImmediate);
  await run(`items = [{item_id:"target"}]; index = 0; source = {width: 384, height: 512, sha: "mock"};
    updateMask(); quote = {estimated_anlas: 0}; updateControls(); generate();`);
  ui.mask.pixels.fill(0);
  run("updateMask()");
  assert.deepEqual(JSON.parse(run("JSON.stringify(results[0].region)")), {
    maskBbox: { x: 30, y: 487, w: 1, h: 1 }, focusRect: { x: 0, y: 256, w: 256, h: 256 },
  });

  const [image] = ui.candidates.querySelectorAll("img");
  const [canvas] = ui.candidates.querySelectorAll("canvas");
  const finishImage = () => {
    Object.assign(image, { complete: true, naturalWidth: 384, naturalHeight: 512 });
    image.handlers.load();
  };
  assert.equal(ui.candidateZoom.checked, true);
  finishImage();
  assert.deepEqual(canvas.draws[0], [image, 0, 256, 256, 256, 0, 0, 256, 256]);
  assert.equal(canvas.hidden, false);
  image.complete = false;
  ui.before.checked = true;
  await ui.before.handlers.change();
  assert.match(image.src, /^blob:/);
  finishImage();
  assert.deepEqual(canvas.draws[1], canvas.draws[0]);
  assert.equal(canvas.attributes["aria-label"], "Candidate 1, before");
  ui.candidateZoom.checked = false;
  ui.candidateZoom.handlers.change();
  assert.equal(canvas.hidden, true);
  assert.equal(image.hidden, false);
  run("clearResults()");
});

function prepareGeneration({ run, ui, responders }, cost = 0) {
  responders.set("estimate_inpaint", { ok: true, estimated_anlas: cost, max_n_samples: 4 });
  ui.mask.pixels = new Uint8ClampedArray(64 * 64 * 4);
  ui.mask.pixels[3] = 128;
  run(`folderId = "folder"; items = [{item_id:"current"}, {item_id:"other"}]; index = 0;
    source = {width: 64, height: 64, sha: "mock"};
    updateMask(); quote = {estimated_anlas: ${cost}}; updateControls();`);
}

function generated(id, actual = 0, retained) {
  return { ok: true, candidates: [{ candidate_id: id }], actual_anlas: actual, retained_candidate_ids: retained };
}

test("manual Generate clicks snapshot editable inputs and dispatch serially in FIFO order", async () => {
  const app = await setup();
  const { ui, run, responders, requests } = app;
  await new Promise(setImmediate);
  prepareGeneration(app);
  let completeFirst;
  responders.set("generate_inpaint", () => new Promise(resolve => { completeFirst = resolve; }));
  ui.prompt.value = "first prompt";
  const finished = ui.generate.handlers.click();
  await new Promise(setImmediate);
  assert.equal(typeof completeFirst, "function");

  ui.mask.pixels.fill(0);
  ui.mask.pixels[4 * (64 * 12 + 16) + 3] = 255;
  ui.mask.toDataURL = () => "data:image/png;base64,c2Vjb25k";
  ui.prompt.value = "second prompt";
  ui.scale.value = "7";
  run("updateMask()");
  ui.generate.handlers.click();
  ui.prompt.value = "later edits";
  ui.scale.value = "9";
  assert.equal(ui.generate.textContent, "Generating… (1 queued)");
  assert.equal(ui.cancelQueued.hidden, false);
  assert.equal(requests.filter(request => request.command === "generate_inpaint").length, 1);

  responders.set("generate_inpaint", generated("second", 0, ["first", "second"]));
  completeFirst(generated("first"));
  await finished;
  const posts = requests.filter(request => request.command === "generate_inpaint");
  assert.deepEqual(posts.map(({ body }) => [body.prompt, body.scale, body.mask_png]), [
    ["first prompt", 4, "cG5n"], ["second prompt", 7, "c2Vjb25k"],
  ]);
  assert.deepEqual(JSON.parse(run("JSON.stringify(results.map(candidate => candidate.region.maskBbox))")), [
    { x: 0, y: 0, w: 1, h: 1 }, { x: 16, y: 12, w: 1, h: 1 },
  ]);
  assert.equal(ui.candidates.children.length, 2);
  assert.equal(ui.cancelQueued.hidden, true);
  assert.equal(requests.filter(request => request.command === "get_candidate_image" && request.body.candidate_id === "first").length, 1);
  responders.set("generate_inpaint", generated("third", 0, ["second", "third"]));
  run("quote = {estimated_anlas: 0}; updateControls()");
  await ui.generate.handlers.click();
  assert.deepEqual(JSON.parse(run("JSON.stringify(results.map(candidate => candidate.candidate_id))")), ["second", "third"]);
  await ui.candidates.children[0].querySelectorAll("button").at(-1).handlers.click();
  assert.equal(run("results[0].candidate_id"), "third");
  await ui.clearPool.handlers.click();
  assert.equal(ui.candidates.children.length, 0);
  assert.deepEqual(requests.filter(request => request.command === "discard_candidates").map(({ body }) => body.candidate_ids),
    [["second"], ["third"]]);
});

test("the queue caps pending clicks and Cancel queued leaves the in-flight request alone", async () => {
  const app = await setup();
  const { ui, responders, requests } = app;
  await new Promise(setImmediate);
  prepareGeneration(app);
  let complete;
  responders.set("generate_inpaint", () => new Promise(resolve => { complete = resolve; }));
  const finished = ui.generate.handlers.click();
  await new Promise(setImmediate);
  for (let i = 0; i < 8; i++) ui.generate.handlers.click();
  assert.equal(ui.generate.textContent, "Generating… (5 queued)");
  assert.equal(ui.generate.disabled, true);
  ui.cancelQueued.handlers.click();
  assert.equal(ui.generate.textContent, "Generating…");
  assert.equal(ui.generate.disabled, false);
  complete(generated("only"));
  await finished;
  assert.equal(requests.filter(request => request.command === "generate_inpaint").length, 1);
});

test("a confirmed folder refresh cancels pending clicks even when the catalog fails", async () => {
  const app = await setup();
  const { ui, run, window, responders, requests } = app;
  await new Promise(setImmediate);
  prepareGeneration(app);
  run('layers.mask.history.push({})');
  let completeGeneration;
  responders.set("generate_inpaint", () => new Promise(resolve => { completeGeneration = resolve; }));
  const generation = ui.generate.handlers.click();
  await new Promise(setImmediate);
  ui.generate.handlers.click();
  assert.equal(run("generationQueue.length"), 1);

  await ui.refreshFolders.handlers.click();
  assert.equal(run("generationQueue.length"), 1);
  assert.equal(ui.cancelQueued.hidden, false);

  let completeRefresh;
  responders.set("get_folders", () => new Promise(resolve => { completeRefresh = resolve; }));
  window.confirm = () => true;
  const refresh = ui.refreshFolders.handlers.click();
  assert.equal(run("generationQueue.length"), 0);
  assert.equal(ui.cancelQueued.hidden, true);
  completeGeneration(generated("current"));
  await generation;
  completeRefresh({ httpStatus: 503 });
  await refresh;
  assert.equal(requests.filter(request => request.command === "generate_inpaint").length, 1);
  assert.equal(run("generationQueue.length"), 0);
  assert.equal(ui.cancelQueued.hidden, true);
  assert.equal(run("results[0].candidate_id"), "current");
});

test("reloading an image drops queued snapshots and discards a late result", async () => {
  const app = await setup();
  const { ui, run, context, responders, requests } = app;
  await new Promise(setImmediate);
  prepareGeneration(app);
  context.createImageBitmap = async () => ({ width: 64, height: 64 });
  responders.set("list_items", { items: [{ item_id: "current" }] });
  responders.set("get_item_image:current", pngBytes);
  let completeGeneration;
  responders.set("generate_inpaint", () => new Promise(resolve => { completeGeneration = resolve; }));
  const generation = ui.generate.handlers.click();
  await new Promise(setImmediate);
  ui.generate.handlers.click();
  assert.equal(run("generationQueue.length"), 1);

  run("needsReload = true; updateControls()");
  await ui.reloadImage.handlers.click();
  assert.equal(run("generationQueue.length"), 0);
  assert.equal(ui.cancelQueued.hidden, true);
  assert.equal(run("needsReload"), false);
  completeGeneration(generated("stale-result"));
  await generation;
  assert.equal(requests.filter(request => request.command === "generate_inpaint").length, 1);
  assert.equal(ui.candidates.children.length, 0);
  assert.deepEqual(requests.filter(request => request.command === "discard_candidates").at(-1).body.candidate_ids,
    ["stale-result"]);
});

test("paid clicks need individual consent and reserve the active and queued Anlas", async () => {
  const app = await setup();
  const { ui, run, connection, responders, requests, window } = app;
  Object.assign(connection, { allow_paid: true, anlas_balance: 10, request_anlas_cap: 4,
    session_anlas_cap: 15, session_anlas_spent: 4 });
  await run("refreshStatus()");
  prepareGeneration(app, 4);
  let complete;
  responders.set("generate_inpaint", () => new Promise(resolve => { complete = resolve; }));
  const consent = [];
  window.confirm = message => { consent.push(message); return consent.length !== 2; };
  const finished = ui.generate.handlers.click();
  await new Promise(setImmediate);
  ui.generate.handlers.click();
  assert.equal(run("generationQueue.length"), 0);
  ui.generate.handlers.click();
  assert.equal(run("generationQueue.length"), 1);
  assert.equal(run("reservedAnlas()"), 8);
  assert.equal(ui.generate.disabled, true);
  run("status.anlas_balance = 100; updateControls()");
  assert.equal(ui.generate.disabled, true);
  run("status.session_anlas_cap = 100; status.request_anlas_cap = 3; updateControls()");
  assert.equal(ui.generate.disabled, true);
  run("status.request_anlas_cap = 4; updateControls()");
  assert.equal(ui.generate.disabled, false);
  assert.equal(consent.length, 3);
  assert.match(consent[2], /up to 4 Anlas/);

  Object.assign(connection, { anlas_balance: 3, session_anlas_spent: 8 });
  complete(generated("paid", 4));
  await finished;
  assert.equal(requests.filter(request => request.command === "generate_inpaint").length, 1);
  assert.equal(ui.cancelQueued.hidden, true);
  assert.match(ui.feedback.textContent, /Queued generation stopped/);
});

test("an HTTP 429 clears every pending generation without a retry", async () => {
  const app = await setup();
  const { ui, responders, requests } = app;
  await new Promise(setImmediate);
  prepareGeneration(app);
  let complete;
  responders.set("generate_inpaint", () => new Promise(resolve => { complete = resolve; }));
  const finished = ui.generate.handlers.click();
  await new Promise(setImmediate);
  ui.generate.handlers.click();
  ui.generate.handlers.click();
  complete({ httpStatus: 429 });
  await finished;
  assert.equal(requests.filter(request => request.command === "generate_inpaint").length, 1);
  assert.equal(ui.cancelQueued.hidden, true);
  assert.match(ui.feedback.textContent, /rate limit/i);
});

test("changing Eagle items clears the old pool and rejects a late generation result", async () => {
  const app = await setup();
  const { ui, run, context, window, responders, requests } = app;
  context.createImageBitmap = async () => ({ width: 64, height: 64 });
  window.confirm = () => true;
  responders.set("get_item_image:other", pngBytes);
  await new Promise(setImmediate);
  prepareGeneration(app);
  run('results = [{candidate_id:"old-result"}]; renderCandidates()');
  let complete;
  responders.set("generate_inpaint", () => new Promise(resolve => { complete = resolve; }));
  const finished = ui.generate.handlers.click();
  await new Promise(setImmediate);
  ui.generate.handlers.click();
  await ui.next.handlers.click();
  assert.equal(run("index"), 1);
  assert.equal(ui.candidates.children.length, 0);
  assert.equal(ui.cancelQueued.hidden, true);
  complete(generated("late-result"));
  await finished;
  assert.equal(requests.filter(request => request.command === "generate_inpaint").length, 1);
  assert.deepEqual(requests.filter(request => request.command === "discard_candidates").flatMap(({ body }) => body.candidate_ids),
    ["old-result", "late-result"]);
  assert.equal(ui.candidates.children.length, 0);
});

test("a promoted base can replace directly and a successful replacement can keep the pool", async () => {
  const { run, ui, context, requests, responders } = await setup();
  context.createImageBitmap = async () => ({ width: 64, height: 64 });
  responders.set("list_items", { httpStatus: 503 });
  responders.set("get_item_image:current", pngBytes);
  const record = { dry_run: false, can_undo: true, item_name: "fixture", item_ext: "png" };
  responders.set("apply_candidate", { ok: true, record, pool_cleared: false });
  await new Promise(setImmediate);
  await run(`folderId = "folder"; items = [{item_id:"current"}]; index = 0; source = {width:64,height:64,sha:"old"};
    results = [{candidate_id:"base"}, {candidate_id:"alternate"}]; renderCandidates();
    useCandidateAsBase(results[0]);`);
  assert.equal(ui.applyBase.disabled, false);
  await ui.applyBase.handlers.click();
  assert.equal(run("baseCandidate"), null);
  assert.notEqual(run("source.sha"), "old");
  assert.equal(ui.candidates.children.length, 2);
  assert.equal(ui.undoFile.disabled, false);
  assert.equal(requests.some(request => request.command === "generate_inpaint"), false);
  assert.deepEqual(requests.find(request => request.command === "apply_candidate").body, {
    item_id: "current", folder_id: "folder", candidate_id: "base",
  });

  responders.set("apply_candidate", { ok: true, record, pool_cleared: true });
  responders.set("list_items", { items: [{ item_id: "current", has_backup: true }] });
  await run("useCandidateAsBase(results[1])");
  await ui.applyBase.handlers.click();
  assert.equal(ui.candidates.children.length, 0);
});

test("replacing a promoted base waits for the active run and drops incompatible queued snapshots", async () => {
  const app = await setup();
  const { run, ui, context, requests, responders } = app;
  context.createImageBitmap = async () => ({ width: 64, height: 64 });
  responders.set("list_items", { items: [{ item_id: "current", has_backup: true }] });
  responders.set("get_item_image:current", pngBytes);
  responders.set("apply_candidate", { ok: true, pool_cleared: false,
    record: { dry_run: false, item_name: "fixture", item_ext: "png" } });
  await new Promise(setImmediate);
  prepareGeneration(app);
  run('baseCandidate = {candidate_id:"promoted"}; results = [baseCandidate]; renderCandidates()');
  let complete;
  responders.set("generate_inpaint", () => new Promise(resolve => { complete = resolve; }));
  const finished = ui.generate.handlers.click();
  await new Promise(setImmediate);
  ui.generate.handlers.click();
  const replaced = ui.applyBase.handlers.click();
  assert.equal(requests.filter(request => request.command === "apply_candidate").length, 0);
  complete(generated("new", 0, ["promoted", "new"]));
  await Promise.all([finished, replaced]);
  assert.deepEqual(requests.filter(request => ["generate_inpaint", "apply_candidate"].includes(request.command))
    .map(({ command }) => command), ["generate_inpaint", "apply_candidate"]);
  assert.equal(ui.cancelQueued.hidden, true);
  assert.equal(ui.candidates.children.length, 2);
  assert.equal(run("baseCandidate"), null);
});

test("the clear-on-replace toggle defaults on and saves its selection", async () => {
  const { ui, requests, responders } = await setup();
  await new Promise(setImmediate);
  assert.equal(ui.clearPoolOnReplace.checked, true);
  ui.settingsButton.handlers.click();
  responders.set("update_nai_settings", { ok: true, clear_pool_on_replace: false });
  ui.clearPoolOnReplace.checked = false;
  await ui.clearPoolOnReplace.handlers.change();
  assert.equal(ui.clearPoolOnReplace.checked, false);
  assert.deepEqual(requests.filter(request => request.command === "update_nai_settings").at(-1).body,
    { clear_pool_on_replace: false });
});

test("wheel zoom fixes the image pixel under the cursor and the brush follows zoom and pan", async () => {
  const { ui, run } = await setup();
  const viewport = { left: 11, top: 21, width: 402, height: 302 };
  Object.assign(ui.viewport, { clientLeft: 1, clientTop: 1, clientWidth: 400, clientHeight: 300,
    getBoundingClientRect: () => viewport });
  ui.imageStack.getBoundingClientRect = () => {
    const width = parseFloat(ui.imageStack.style.width), height = parseFloat(ui.imageStack.style.height);
    const { x, y } = run("pan");
    return { width, height, left: 212 - width / 2 + x, top: 172 - height / 2 + y };
  };
  run("source = {width:200, height:100}; fitImage()");
  let prevented = false;
  const pointer = { pointerType: "mouse", pointerId: 1, clientX: 112, clientY: 132,
    preventDefault() { prevented = true; } };
  const pixel = () => JSON.parse(run("JSON.stringify(point({clientX:112,clientY:132}))"));
  assert.deepEqual(pixel(), { x: 50, y: 30 });
  ui.viewport.handlers.pointermove(pointer);
  assert.equal(ui.brushCursor.style.width, "72px");
  ui.viewport.handlers.wheel({ ...pointer, deltaY: -1 });
  assert.equal(prevented, true);
  assert.deepEqual(pixel(), { x: 50, y: 30 });
  assert.equal(ui.brushCursor.hidden, false);
  assert.equal(ui.brushCursor.style.width, "90px");
  run('setTool("eraser"); changeBrush(20)');
  assert.equal(ui.brushCursor.style.width, "50px");
  assert.equal(ui.brushCursor.dataset.eraser, true);

  ui.viewport.handlers.pointerdown({ ...pointer, button: 1 });
  assert.equal(ui.brushCursor.hidden, true);
  const moved = { ...pointer, clientX: 132, clientY: 142 };
  ui.viewport.handlers.pointermove(moved);
  assert.deepEqual(JSON.parse(run("JSON.stringify(point({clientX:132,clientY:142}))")), { x: 50, y: 30 });
  ui.viewport.handlers.pointerup(moved);
  assert.equal(ui.brushCursor.hidden, false);
  assert.equal(ui.brushCursor.style.left, "120px");
  ui.viewport.handlers.wheel({ ...moved, deltaY: 1 });
  assert.equal(run("zoom"), 1);
  assert.deepEqual(JSON.parse(run("JSON.stringify(pan)")), { x: 0, y: 0 });
  assert.deepEqual(pixel(), { x: 50, y: 30 });
  ui.zoomIn.handlers.click();
  ui.viewport.handlers.pointerdown({ ...pointer, button: 1 });
  ui.viewport.handlers.pointermove(moved);
  ui.viewport.handlers.pointerup(moved);
  ui.zoomOut.handlers.click();
  assert.equal(run("zoom"), 1);
  assert.deepEqual(JSON.parse(run("JSON.stringify(pan)")), { x: 0, y: 0 });
  ui.viewport.handlers.pointerleave();
  assert.equal(ui.brushCursor.hidden, true);
  ui.fit.handlers.click();
  assert.deepEqual(pixel(), { x: 50, y: 30 });
});

test("lightbox shortcuts stay within candidates and applying uses the currently visible candidate", async () => {
  const { ui, run, document, confirmations, requests, responders } = await setup();
  responders.set("apply_candidate", { ok: true, record: { dry_run: true, item_name: "fixture", item_ext: "png" } });
  await new Promise(setImmediate);
  run(`folderId = "fixture"; items = [{item_id:"left"}, {item_id:"current"}, {item_id:"right"}];
    index = 1; source = {width: 512, height: 768};
    const region = {focusRect: {x: 0, y: 0, w: 256, h: 256}};
    results = [1, 2, 3, 4].map(i => ({candidate_id: "test-" + i, region}));
    renderCandidates();`);
  await new Promise(setImmediate);
  const opener = ui.candidates.children[1].querySelectorAll("button")[0];
  opener.handlers.click();
  assert.equal(ui.candidateDialog.open, true);
  assert.equal(ui.lightboxZoom.checked, true);
  assert.equal(ui.lightboxTitle.textContent, "Candidate 2 / 4");
  const key = (key, options) => {
    let prevented = false;
    document.handlers.keydown({
      key, target: { closest: () => null }, preventDefault: () => { prevented = true; }, ...options,
    });
    return prevented;
  };
  ui.lightboxPreview.children[0].complete = true;
  ui.lightboxPreview.children[0].naturalWidth = 512;
  ui.lightboxPreview.children[0].naturalHeight = 768;
  ui.lightboxPreview.children[0].handlers.load();
  assert.equal(ui.lightboxPreview.children[1].hidden, false);
  ui.lightboxZoom.checked = false;
  ui.lightboxZoom.handlers.change();
  assert.equal(ui.lightboxPreview.children[0].hidden, false);
  assert.equal(ui.candidateZoom.checked, true);

  assert.equal(key("ArrowRight"), true);
  assert.equal(key("ArrowRight", { repeat: true }), true);
  assert.equal(ui.lightboxTitle.textContent, "Candidate 3 / 4");
  ui.lightboxNext.handlers.click();
  assert.equal(ui.lightboxNext.disabled, true);
  assert.equal(key("ArrowRight"), true);
  assert.equal(ui.lightboxTitle.textContent, "Candidate 4 / 4");
  for (const letter of ["a", "d", "b", "e"]) key(letter);
  key("ArrowLeft", { ctrlKey: true });
  assert.equal(ui.lightboxTitle.textContent, "Candidate 4 / 4");
  assert.equal(run("index"), 1);
  assert.equal(run("tool"), "mask");
  assert.deepEqual(confirmations, []);

  assert.equal(key(" "), true);
  assert.equal(key(" ", { repeat: true }), true);
  await new Promise(setImmediate);
  assert.equal(ui.lightboxBefore.checked, true);
  assert.match(ui.lightboxPreview.children[0].src, /^blob:/);
  assert.equal(run("space"), false);
  assert.equal(ui.before.checked, false);
  assert.equal(key("Escape"), true);
  assert.equal(ui.candidateDialog.open, false);
  assert.equal(opener.focused, true);
  assert.equal(key("ArrowRight"), true);
  assert.equal(confirmations.length, 1);
  assert.equal(run("index"), 1);

  opener.handlers.click();
  ui.candidateDialog.handlers.click({ target: ui.candidateDialog, clientX: 50, clientY: 50 });
  assert.equal(ui.candidateDialog.open, true);
  ui.candidateDialog.handlers.click({ target: ui.candidateDialog, clientX: 0, clientY: 0 });
  assert.equal(ui.candidateDialog.open, false);
  opener.handlers.click();
  ui.lightboxClose.handlers.click();
  assert.equal(ui.candidateDialog.open, false);
  opener.handlers.click();
  key("ArrowLeft");
  await ui.lightboxApply.handlers.click();
  assert.equal(ui.candidateDialog.open, false);
  assert.deepEqual(requests.filter(({ command }) => command === "apply_candidate"), [{
    command: "apply_candidate", body: { folder_id: "fixture", item_id: "current", candidate_id: "test-1" },
  }]);
  assert.equal(ui.feedback.textContent, "Dry run: would replace fixture.png.");
  run("clearResults()");
});

test("IPC errors surface localized recovery and cost unlock requires approval", async () => {
  const { run, ui, window, requests, responders, connection } = await setup();
  await new Promise(setImmediate);
  for (const [httpStatus, text] of [[401, /authentication/], [402, /Insufficient/], [429, /rate limit/], [504, /may have been charged/]]) {
    responders.set("error", { httpStatus });
    await assert.rejects(run("eirIpc.invoke('error')"), { message: text, status: httpStatus });
  }
  responders.set("error", { httpStatus: 409, code: "estimate_increased" });
  await run("folderId = 'F1'; items = [{item_id:'target'}]; index = 0; withBusy(() => eirIpc.invoke('error'));");
  assert.equal(ui.reloadImage.hidden, true);
  assert.match(ui.feedback.textContent, /estimate/);
  responders.set("error", { httpStatus: 409, code: "generation_busy" });
  await run("withBusy(() => eirIpc.invoke('error'));");
  assert.equal(ui.reloadImage.hidden, true);
  assert.match(ui.feedback.textContent, /in progress/);
  for (const [httpStatus, code, message] of [
    [409, "image_in_use", /in use or read-only/],
    [409, "mutation_busy", /An image write is in progress/],
    [400, "cost_locked", /Generation is locked/],
    [400, "paid_generation_required", /Enable paid generation/],
    [400, "anlas_budget_exceeded", /exceeds the Anlas limit/],
    [400, "prompt_too_long", /10,000 characters/],
    [400, "per_image_cost_exceeded", /cost per image/],
    [400, "invalid_sample_count", /Choose fewer images/],
    [410, "candidate_expired", /expired or was removed/],
  ]) {
    responders.set("error", { httpStatus, code, message: "English diagnostic" });
    await assert.rejects(run("eirIpc.invoke('error')"), { status: httpStatus, code, message });
    await run("withBusy(() => eirIpc.invoke('error'));");
    assert.match(ui.feedback.textContent, message);
    assert.equal(ui.reloadImage.hidden, true);
  }
  responders.set("error", { httpStatus: 409, code: "image_conflict" });
  await run("withBusy(() => eirIpc.invoke('error'));");
  assert.equal(ui.reloadImage.hidden, false);
  assert.match(ui.feedback.textContent, /Reopen/);

  connection.cost_locked = true;
  await run("refreshStatus()");
  assert.equal(ui.unlockCost.hidden, false);
  await ui.unlockCost.handlers.click();
  assert.equal(requests.some(request => request.command === "update_nai_settings"), false);
  window.confirm = () => true;
  responders.set("update_nai_settings", { ok: true });
  await ui.unlockCost.handlers.click();
  assert.deepEqual(requests.find(request => request.command === "update_nai_settings").body, { unlock_cost_lock: true });
  responders.set("list_items", { ok: true, items: [{ item_id: "target" }] });
  await ui.reloadImage.handlers.click();
  assert.equal(ui.reloadImage.hidden, true);
  assert.deepEqual(requests.at(-1), {
    command: "get_item_image", body: { folder_id: "F1", item_id: "target", thumb: false },
  });
});

test("raising either Anlas limit requires approval while lowering both saves directly", async () => {
  const { ui, window, requests, responders, confirmations, run } = await setup({
    ok: true, eagle_url: "http://localhost:41595", request_anlas_cap: 20, session_anlas_cap: 100,
  });
  ui.settingsButton.handlers.click();
  const submit = { preventDefault() {} };
  const updates = () => requests.filter(({ command }) => command === "update_nai_settings");

  ui.requestCap.value = "21";
  await ui.connectionForm.handlers.submit(submit);
  ui.requestCap.value = "20";
  ui.sessionCap.value = "101";
  await ui.connectionForm.handlers.submit(submit);
  assert.equal(updates().length, 0);
  assert.equal(confirmations.length, 2);
  assert.match(confirmations[0], /Per request: 20 → 21/);
  assert.match(confirmations[1], /Per session: 100 → 101/);

  window.confirm = () => true;
  responders.set("update_nai_settings", { request_anlas_cap: 20, session_anlas_cap: 101 });
  await ui.connectionForm.handlers.submit(submit);
  assert.deepEqual(updates().at(-1).body, {
    eagle_url: "http://localhost:41595", anlas_limits: { request: 20, session: 101 },
    confirm_anlas_increase: true,
  });
  window.confirm = () => { assert.fail("Lower limits must not require confirmation"); };
  responders.set("update_nai_settings", { request_anlas_cap: 15, session_anlas_cap: 75 });
  ui.requestCap.value = "15";
  ui.sessionCap.value = "75";
  await ui.connectionForm.handlers.submit(submit);
  assert.deepEqual(updates().at(-1).body.anlas_limits, { request: 15, session: 75 });
  assert.equal(updates().at(-1).body.confirm_anlas_increase, false);

  ui.settingsEagleUrl.value = "http://localhost:41596";
  await ui.connectionForm.handlers.submit(submit);
  assert.deepEqual(updates().at(-1).body, { eagle_url: "http://localhost:41596" });
  responders.set("error", { httpStatus: 410, code: "candidate_expired" });
  await assert.rejects(run("eirIpc.invoke('error', { base_candidate_id: 'temporary' })"),
    { code: "candidate_expired", message: /Return to the Eagle original/ });
});

test("settings show only token status and protect ENV from changes", async () => {
  const { ui, run, responders, requests, window } = await setup({
    ok: true, token_configured: true, token_source: "env",
  });
  await ui.settingsButton.handlers.click();
  await new Promise(setImmediate);
  assert.equal(ui.settingsDialog.open, true);
  assert.equal(ui.tokenStatus.textContent, "Configured (environment variable)");
  assert.equal(ui.tokenInput.disabled, true);
  assert.equal(ui.tokenClear.disabled, true);

  const submit = { preventDefault() {} };
  await ui.tokenForm.handlers.submit(submit);
  assert.equal(requests.some(request => request.command === "set_nai_token"), false);

  responders.set("get_app_config", { ok: true, token_configured: false, token_source: "none" });
  await run("loadConfig()");
  assert.equal(ui.tokenStatus.textContent, "Not configured");
  ui.tokenInput.value = "invalid";
  await ui.tokenForm.handlers.submit(submit);
  assert.match(ui.settingsFeedback.textContent, /pst-/);
  assert.equal(ui.tokenInput.value, "");

  responders.set("set_nai_token", { ok: true, token_configured: true, token_source: "keyring" });
  ui.tokenInput.value = "pst-fixture";
  await ui.tokenForm.handlers.submit(submit);
  assert.equal(ui.tokenStatus.textContent, "Configured (Credential Manager)");
  assert.equal(ui.tokenInput.value, "");
  assert.deepEqual(requests.find(request => request.command === "set_nai_token").body, { token: "pst-fixture" });

  await ui.tokenClear.handlers.click();
  assert.equal(requests.some(request => request.command === "clear_nai_token"), false);
  window.confirm = () => true;
  responders.set("clear_nai_token", { ok: true, token_configured: false, token_source: "none" });
  await ui.tokenClear.handlers.click();
  assert.equal(ui.tokenStatus.textContent, "Not configured");
  ui.tokenInput.value = "pst-abandoned";
  ui.settingsDialog.handlers.close();
  assert.equal(ui.tokenInput.value, "");
});

test("backup confirmation enables writes and staged changes display restart status", async () => {
  const { ui, run, responders, requests } = await setup();
  responders.set("get_app_config", { ok: true, backup_dir_configured: false, cost_locked: true });
  responders.set("get_nai_status", { httpStatus: 401 });
  await ui.settingsButton.handlers.click();
  await new Promise(setImmediate);
  await run("refreshStatus()");
  run("items = [{item_id:'item', has_backup:true}]; index = 0; source = {sha:'fixture'}; updateControls();");
  assert.equal(ui.backupGuard.hidden, false);
  assert.equal(ui.undoOriginal.disabled, true);
  assert.equal(ui.costState.textContent, "Locked");

  const submit = { preventDefault() {} };
  const dir = "C:\\test-data\\backups";
  responders.set("set_backup_dir", { ok: true, backup_dir_configured: true, backup_dir: dir, cost_locked: true });
  ui.backupPath.value = dir;
  await ui.backupForm.handlers.submit(submit);
  assert.deepEqual(requests.find(request => request.command === "set_backup_dir").body, { backup_dir: dir });
  assert.equal(ui.backupGuard.hidden, true);
  assert.equal(ui.undoOriginal.disabled, false);

  responders.set("set_backup_dir", { ok: true, backup_dir_configured: true, backup_dir_restart_required: true });
  ui.backupPath.value = dir + "-next";
  await ui.backupForm.handlers.submit(submit);
  assert.match(ui.backupStatus.textContent, /after restart/);
});

test("close and reload guard drafts, paid candidates, temporary bases and operations in progress", async () => {
  const { ui, run, window, document, close, confirmations } = await setup();
  await new Promise(setImmediate);
  let prevented = false;
  const event = { preventDefault: () => { prevented = true; } };
  for (const [setupDraft, message] of [
    ["layers.mask.history = [{}]", /unsaved strokes/],
    ["results = [{candidate_id:'paid'}]", /unapplied candidates/],
    ["baseCandidate = {candidate_id:'temporary'}", /temporary base/],
  ]) {
    run("layers.mask.history = []; results = []; baseCandidate = null; " + setupDraft);
    prevented = false;
    close(event);
    assert.equal(prevented, true);
    assert.match(confirmations.at(-1), message);
  }
  prevented = false;
  window.handlers.beforeunload(event);
  assert.equal(prevented, true);
  assert.equal(event.returnValue, "");

  ui.settingsDialog.open = true;
  for (const key of ["F5", "r"]) {
    prevented = false;
    document.handlers.keydown({ ...event, key, ctrlKey: key === "r" });
    assert.equal(prevented, true);
  }

  window.confirm = () => true;
  run("busy = true;");
  prevented = false;
  close(event);
  assert.equal(prevented, true);
  assert.match(ui.feedback.textContent, /Wait for the current operation/);
  assert.equal(ui.settingsFeedback.textContent, ui.feedback.textContent);
  run("busy = false; settingsPending = true;");
  prevented = false;
  close(event);
  assert.equal(prevented, true);
  assert.match(ui.settingsFeedback.textContent, /Wait for the current operation/);
  run("settingsPending = false;");
  prevented = false;
  close(event);
  assert.equal(prevented, false);
  window.handlers.beforeunload(event);
  assert.equal(prevented, false);
});

test("thumbnails load lazily and thumbnail, candidate and Before URLs are revoked", async () => {
  const { ui, run, observers, requests, responders, revoked } = await setup();
  responders.set("get_item_image:thumb", pngBytes);
  run("folderId = 'folder'; items = [{item_id:'thumb'}]; renderItems();");
  const observer = observers.at(-1);
  const [thumbnail] = observer.targets;
  assert.equal(requests.some(request => request.command === "get_item_image"), false);
  observer.callback([{ target: thumbnail, isIntersecting: true }]);
  await new Promise(setImmediate);
  const thumbUrl = thumbnail.src;
  assert.match(thumbUrl, /^blob:/);
  assert.deepEqual(requests.at(-1).body, { folder_id: "folder", item_id: "thumb", thumb: true });
  assert.equal(observer.targets.size, 1);
  run("items = []; renderItems(); results = [{candidate_id:'one'}]; renderCandidates();");
  await new Promise(setImmediate);
  const [candidate] = ui.candidates.querySelectorAll("img");
  const candidateUrl = candidate.src;
  assert.match(candidateUrl, /^blob:/);
  ui.before.checked = true;
  await ui.before.handlers.change();
  const before = candidate.src;
  assert.notEqual(before, candidateUrl);
  run("clearResults();");
  assert.deepEqual(revoked, [thumbUrl, candidateUrl, before]);
});

test("thumbnail LRU cache reuses offscreen URLs, evicts oldest hidden over limit, and blocks late IPC", async () => {
  const { run, observers, requests, responders, revoked } = await setup();
  const nextTurn = () => new Promise(setImmediate);
  responders.set("get_item_image:thumb", pngBytes);
  run("folderId = 'folder'; items = [{item_id:'thumb'}]; renderItems();");
  const observer = observers.at(-1);
  const [thumbnail] = observer.targets;
  const intersect = (target, isIntersecting) => observer.callback([{ target, isIntersecting }]);

  // Within cache limit: scrolling offscreen keeps the Blob URL and scrolling back avoids IPC.
  intersect(thumbnail, true);
  await nextTurn();
  const first = thumbnail.src;
  assert.match(first, /^blob:/);
  intersect(thumbnail, false);
  assert.equal(thumbnail.src, first);
  assert.deepEqual(revoked, []);
  intersect(thumbnail, true);
  await nextTurn();
  assert.equal(thumbnail.src, first);
  assert.equal(requests.filter(request => request.command === "get_item_image").length, 1);

  // Folder switch revokes cached thumbnails and invalidates the old observer.
  run("items = []; renderItems();");
  intersect(thumbnail, true);
  assert.equal(thumbnail.src, undefined);
  assert.deepEqual(revoked, [first]);
  assert.equal(requests.filter(request => request.command === "get_item_image").length, 1);

  // Late IPC response after scrolling offscreen must not create or attach a Blob URL.
  let complete;
  responders.set("get_item_image:late", () => new Promise(resolve => { complete = resolve; }));
  run("items = [{item_id:'late'}]; renderItems();");
  const lateObserver = observers.at(-1);
  const [lateThumb] = lateObserver.targets;
  lateObserver.callback([{ target: lateThumb, isIntersecting: true }]);
  lateObserver.callback([{ target: lateThumb, isIntersecting: false }]);
  lateObserver.callback([{ target: lateThumb, isIntersecting: true }]);
  assert.equal(requests.filter(request => request.command === "get_item_image").length, 2);
  lateObserver.callback([{ target: lateThumb, isIntersecting: false }]);
  complete(pngBytes);
  await nextTurn();
  assert.equal(lateThumb.src, undefined);
  assert.deepEqual(revoked, [first]);

  // LRU eviction: keep visible items even if oldest, touch promotes MRU, evict oldest hidden over limit (64).
  responders.set("get_item_image", pngBytes);
  run("items = Array.from({length: 67}, (_, i) => ({item_id: 'item-' + i})); renderItems();");
  const lruObserver = observers.at(-1);
  const thumbs = Array.from(lruObserver.targets);
  const show = (i, visible) => lruObserver.callback([{ target: thumbs[i], isIntersecting: visible }]);

  // Keep item 0 visible throughout; load items 1..63 and scroll them offscreen.
  show(0, true);
  await nextTurn();
  const pinnedUrl = thumbs[0].src;
  assert.match(pinnedUrl, /^blob:/);
  for (let i = 1; i < 64; i++) {
    show(i, true);
    await nextTurn();
    show(i, false);
  }
  const oldestHiddenUrl = thumbs[1].src;
  const secondHiddenUrl = thumbs[2].src;
  assert.equal(revoked.length, 1);

  // Touch item 1 (scroll back in and out) so item 2 becomes the oldest hidden entry.
  show(1, true);
  show(1, false);

  // Loading item 64 exceeds 64 entries -> item 2 (oldest hidden) is evicted, item 0 (visible) and item 1 (MRU) stay.
  show(64, true);
  await nextTurn();
  assert.equal(thumbs[0].src, pinnedUrl);
  assert.equal(thumbs[1].src, oldestHiddenUrl);
  assert.equal(thumbs[2].src, undefined);
  assert.equal(revoked.at(-1), secondHiddenUrl);
  assert.equal(run("thumbnailCache.size"), 64);

  // Folder switch revokes all remaining 64 cached thumbnails.
  const revokedBeforeReset = revoked.length;
  run("items = []; renderItems();");
  assert.equal(revoked.length, revokedBeforeReset + 64);
  assert.equal(run("thumbnailCache.size"), 0);
});

test("Undo confirms when either drawing or unapplied candidates would be discarded", async () => {
  const { ui, run, requests, confirmations, responders, window } = await setup();
  await new Promise(setImmediate);
  responders.set("undo_item", { ok: true, record: { dry_run: false, item_name: "fixture", item_ext: "png", source_file: "original.png" } });
  responders.set("list_items", { ok: true, items: [] });
  run(`folderId = "folder"; items = [{item_id:"item", has_backup:true}]; index = 0; source = {sha:"hash"};
    layers.paint.history = [{}]; updateControls();`);
  await ui.undoFile.handlers.click();
  assert.match(confirmations.at(-1), /unsaved strokes/);
  assert.equal(run("layers.paint.history.length"), 1);

  run(`layers.paint.history = []; results = [{candidate_id:"paid"}]; updateControls();`);
  await ui.undoOriginal.handlers.click();
  assert.match(confirmations.at(-1), /unapplied candidates/);
  assert.equal(run("results[0].candidate_id"), "paid");
  assert.equal(requests.some(request => request.command === "undo_item"), false);

  window.confirm = () => true;
  await ui.undoOriginal.handlers.click();
  assert.deepEqual(requests.find(request => request.command === "undo_item").body, {
    folder_id: "folder", item_id: "item", mode: "original", expected_sha256: "hash",
  });
  assert.equal(run("results.length"), 0);
});

test("overlapping status refreshes wait for the latest balance and cost lock", async () => {
  const { ui, run, responders, connection, requests } = await setup();
  await new Promise(setImmediate);
  let resolveFirst;
  let resolveLatest;
  const replies = [
    new Promise(resolve => { resolveFirst = resolve; }),
    new Promise(resolve => { resolveLatest = resolve; }),
  ];
  responders.set("get_nai_status", () => replies.shift());
  const initialRequests = requests.filter(request => request.command === "get_nai_status").length;
  const first = run("refreshStatus()");
  const afterGeneration = run("refreshStatus()");
  const afterSettings = run("refreshStatus()");
  assert.equal(first, afterGeneration);
  assert.equal(first, afterSettings);
  let finished = false;
  afterGeneration.then(() => { finished = true; });

  resolveFirst({ ...connection, anlas_balance: 98, cost_locked: false });
  await new Promise(setImmediate);
  assert.equal(requests.filter(request => request.command === "get_nai_status").length, initialRequests + 2);
  assert.equal(ui.balance.textContent, 100);
  assert.equal(run("statusPending"), true);
  assert.equal(finished, false);

  resolveLatest({ ...connection, anlas_balance: 94, cost_locked: true });
  await afterGeneration;
  assert.equal(ui.balance.textContent, 94);
  assert.equal(ui.unlockCost.hidden, false);
  assert.equal(run("statusPending"), false);
  assert.equal(finished, true);
});

test("generation controls switch to the server defaults for Medium and restore Full settings", async () => {
  const { ui, run } = await setup();
  ui.steps.value = "28";
  ui.scale.value = "5.5";
  ui.sampler.value = "k_dpmpp_2m";
  ui.model.value = "nai-diffusion-5-full-medium-inpainting";
  ui.model.handlers.change();
  assert.equal(ui.steps.value, "14");
  assert.equal(ui.sampler.value, "k_euler_ancestral");
  assert.equal(ui.steps.disabled, true);
  assert.equal(ui.mediumHint.hidden, false);
  ui.model.value = "nai-diffusion-5-full-inpainting";
  ui.model.handlers.change();
  assert.deepEqual(JSON.parse(run("JSON.stringify(options())")), {
    model: ui.model.value, n_samples: 1, inpaint_strength: 0.65, crop: false,
    steps: 28, scale: 5.5, sampler: "k_dpmpp_2m",
  });
  assert.equal(ui.steps.disabled, false);
});

test("the backup picker can be cancelled or confirmed through the existing backup command", async () => {
  const { ui, responders, requests } = await setup({ ok: true, backup_dir_configured: false });
  ui.settingsButton.handlers.click();
  ui.backupPath.value = "custom path";
  // The mock transport returns null for a cancelled native picker.
  responders.set("choose_backup_dir", null);
  await ui.backupBrowse.handlers.click();
  assert.equal(ui.backupPath.value, "custom path");
  const directory = "C:\\test-data\\backups";
  responders.set("choose_backup_dir", directory);
  await ui.backupBrowse.handlers.click();
  assert.equal(ui.backupPath.value, directory);
  assert.equal(ui.backupGuard.hidden, false);
  responders.set("set_backup_dir", { ok: true, backup_dir_configured: true, backup_dir: directory });
  await ui.backupForm.handlers.submit({ preventDefault() {} });
  assert.deepEqual(requests.find(request => request.command === "set_backup_dir").body, { backup_dir: directory });
  assert.equal(ui.backupGuard.hidden, true);
});

test("paging keeps the active folder selected and preserves the editor", async () => {
  const { ui, run, responders, requests } = await setup();
  responders.set("get_folders", {
    folders: [{ id: "first", path: "First" }], offset: 0, matched_count: 51, truncated: true,
  });
  responders.set("list_items", { items: [] });
  await run("loadFolders()");
  await run('loadItems("first")');
  run("layers.mask.history.push({});");
  responders.set("get_folders", {
    folders: [{ id: "last", path: "Last" }], offset: 50, matched_count: 51, truncated: false,
  });
  await ui.folderPageNext.handlers.click();
  assert.equal(ui.folders.value, "first");
  assert.equal(ui.folders.children[1].textContent, "First [first]");
  assert.equal(ui.folders.children[2].value, "last");
  assert.equal(run("layers.mask.history.length"), 1);
  assert.equal(requests.filter(({ command }) => command === "list_items").length, 1);
  assert.equal(requests.at(-1).body.offset, 50);
});

test("refresh reloads the selected shelf and labels partial results", async () => {
  const { ui, run, responders, requests } = await setup();
  responders.set("get_folders", { folders: [{ id: "parent", path: "Parent" }] });
  responders.set("list_items", { items: [], folders_truncated: true });
  await run("loadFolders()");
  await run('loadItems("parent")');
  const start = requests.length;

  await ui.refreshFolders.handlers.click();

  assert.deepEqual(requests.slice(start), [
    { command: "get_folders", body: { query: "", refresh: true, offset: 0, limit: 50 } },
    { command: "list_items", body: { folder_id: "parent", refresh: true } },
  ]);
  assert.equal(ui.itemCount.textContent, "Images shown: 0. Select a subfolder to see more.");
});
