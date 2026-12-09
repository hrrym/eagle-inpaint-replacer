"use strict";

const ui = Object.fromEntries(Array.from(document.querySelectorAll("[id]"), el => [el.id, el]));
const buttons = name => Array.from(document.querySelectorAll("button[data-" + name + "]"));
const medium = "nai-diffusion-5-full-medium-inpainting";
const maskThreshold = 128;
const maxQueuedGenerations = 5;

function feedback(message = "", error = false) {
  eirI18n.bind(ui.feedback, () => message);
  ui.feedback.classList.toggle("error", error);
}

function reportError(error) {
  if (error.code === "image_conflict" && items[index]) needsReload = true;
  feedback(error.message, true);
  if (ui.candidateDialog.open) ui.lightboxFeedback.textContent = error.message;
  if (ui.settingsDialog.open) ui.settingsFeedback.textContent = error.message;
  updateControls();
}

const layers = {
  paint: { canvas: ui.paint, size: 24, history: [] },
  mask: { canvas: ui.mask, size: 36, history: [] },
};
for (const layer of Object.values(layers)) {
  layer.context = layer.canvas.getContext("2d", { willReadFrequently: layer.canvas === ui.mask });
}
const original = ui.original.getContext("2d");
let tool = "mask";
let activeLayer = "mask";
let gesture = null;
let space = false;
let zoom = 1;
let pan = { x: 0, y: 0 };
let brushPointer = null;
let maskPng;
let maskPresent = false;

let folders = [];
let activeFolder = null;
let folderPage = { offset: 0, total: 0, next: false };
const folderPageSize = 50;
let items = [];
let foldersTruncated = false;
let folderId = "";
let index = -1;
let source = null;
let baseCandidate = null;
let selectionVersion = 0;
let folderSearchVersion = 0;
let itemRequestVersion = 0;
let folderSearchTimer;
let samples = 1;
let fullSteps = "14";
let fullSampler = "k_euler_ancestral";
let maxSamples = 4;
let quote = null;
let estimateVersion = 0;
let estimateTimer;
let status = null;
let appConfig = null;
let configVersion = 0;
let settingsPending = false;
let leaving = false;
let thumbnailObserver;
const thumbnailCacheLimit = 64;
const thumbnailCache = new Map();
const candidateUrls = new Map();
const pendingPreviews = new WeakSet();
let statusPending = false;
let statusRefresh = null;
let statusRefreshRequested = false;
let busy = false;
let generationActive = null;
let generationDrain = null;
const generationQueue = [];
let needsReload = false;
let results = [];
let candidateViews = [];
let baseFrame = null;
const beforeFrames = new Set();
let lightboxIndex = 0;
let lightboxView = null;
let lightboxOpener = null;

function identity() {
  return { folder_id: folderId, item_id: items[index].item_id };
}

function options() {
  return {
    model: ui.model.value, n_samples: samples, inpaint_strength: Number(ui.strength.value),
    crop: ui.crop.checked, steps: Number(ui.steps.value), scale: Number(ui.scale.value),
    sampler: ui.sampler.value,
  };
}

function updateControls() {
  const item = items[index];
  for (const control of [ui.search, ui.folders, ui.refreshFolders, ui.generationInputs]) control.disabled = busy;
  for (const button of ui.items.querySelectorAll("button")) button.disabled = busy;
  ui.previous.disabled = busy || index <= 0;
  ui.next.disabled = busy || index + 1 >= items.length;
  for (const control of [ui.tools, ui.layerActions, ui.fit, ui.zoomOut, ui.zoomIn, ui.loadPrompt]) {
    control.disabled = busy || !source;
  }
  ui.negative.disabled = ui.model.value === medium;
  ui.mediumHint.hidden = !ui.negative.disabled;
  ui.steps.disabled = ui.sampler.disabled = ui.negative.disabled;
  ui.folderPagePrevious.disabled = busy || folderPage.offset === 0;
  ui.folderPageNext.disabled = busy || !folderPage.next;
  ui.refreshStatus.disabled = busy || !!generationActive || statusPending || settingsPending;
  const safety = status ?? appConfig;
  ui.paid.disabled = busy || !!generationActive || settingsPending || statusPending || !safety || !!safety.generating;
  ui.clearPoolOnReplace.disabled = ui.paid.disabled || !appConfig;
  ui.dryRun.disabled = ui.paid.disabled;
  ui.reloadImage.hidden = !needsReload;
  ui.reloadImage.disabled = busy || !!gesture;
  ui.temporaryBase.hidden = !baseCandidate;
  ui.restoreEagleBase.disabled = busy || !!generationActive || !!gesture;
  ui.unlockCost.hidden = !safety?.cost_locked;
  ui.unlockCost.disabled = busy || !!generationActive || !!gesture || settingsPending || statusPending || !!safety?.generating;
  if (safety) {
    ui.paid.checked = safety.allow_paid;
    ui.dryRun.checked = safety.inpaint_dry_run;
  }
  ui.clearPoolOnReplace.checked = appConfig?.clear_pool_on_replace ?? true;
  ui.writeMode.textContent = !safety ? "" : safety.inpaint_dry_run ? t("settings.dry_run_active") : t("settings.write_active");
  const canWrite = !busy && !gesture && !settingsPending && !needsReload &&
    !!source && !!safety && !!appConfig?.backup_dir_configured;
  const canWriteIdle = canWrite && !generationActive;
  renderSettings();
  ui.undoFile.disabled = !canWriteIdle || !(item?.can_undo_previous ?? item?.has_backup);
  ui.undoOriginal.disabled = !canWriteIdle || !item?.has_backup;
  ui.applyBase.disabled = !canWrite || !baseCandidate ||
    (!!generationActive && generationActive.version !== selectionVersion);
  ui.before.disabled = results.length === 0;
  ui.candidateZoom.disabled = !results.some(candidate => candidate.region?.focusRect);
  const canEditPool = !busy && !generationActive && !gesture;
  ui.clearPool.disabled = !canEditPool || results.length === 0;
  const canUseBase = canEditPool && !needsReload && !!source;
  for (const { apply, useBase, remove, preview } of candidateViews) {
    apply.disabled = !canWriteIdle;
    useBase.disabled = !canUseBase;
    remove.disabled = !canEditPool;
    preview.disabled = !!generationActive;
  }
  ui.lightboxUseBase.disabled = !canUseBase || results.length === 0;
  ui.lightboxApply.disabled = !canWriteIdle || results.length === 0;
  const cost = quote?.estimated_anlas;
  ui.generate.disabled = busy || settingsPending || statusPending || needsReload || !!gesture || !source ||
    !maskPresent || cost === undefined || !status?.nai_configured || status.generating || status.cost_locked ||
    (generationActive && generationActive.version !== selectionVersion) || (cost > 0 && !status.allow_paid) ||
    generationQueue.length >= maxQueuedGenerations || !fitsAnlas(cost, reservedAnlas());
  const queued = generationQueue.length;
  eirI18n.bind(ui.generate, () => t(!generationActive ? "generation.generate"
    : queued ? "generation.running_queued" : "generation.running", { count: queued }));
  ui.cancelQueued.hidden = queued === 0;
  for (const button of buttons("samples")) {
    const value = Number(button.dataset.samples);
    button.disabled = value > maxSamples;
    button.setAttribute("aria-pressed", value === samples);
  }
  for (const button of buttons("undo")) button.disabled = !layers[button.dataset.undo].history.length;
  for (const button of buttons("clear")) {
    const history = layers[button.dataset.clear].history;
    button.disabled = !history.length || history.at(-1).clear;
  }
}

function folderOptions() {
  const entries = [new Option(t("library.select"), "")];
  const onPage = folders.find(folder => folder.id === folderId);
  activeFolder = onPage ?? (activeFolder?.id === folderId ? activeFolder : null);
  const options = activeFolder && !onPage ? [activeFolder, ...folders] : folders;
  for (const folder of options) {
    const path = folder.path;
    const label = folder.total_item_count == null ? path
      : t("library.folder_count", { path, count: folder.total_item_count });
    entries.push(new Option(label + " [" + folder.id + "]", folder.id));
  }
  ui.folders.replaceChildren(...entries);
  ui.folders.value = activeFolder?.id ?? "";
}

async function loadFolders({ refresh = false, offset = 0 } = {}) {
  const version = ++folderSearchVersion;
  const query = ui.search.value.trim();
  try {
    const data = await eirIpc.invoke("get_folders", { query, refresh, offset, limit: folderPageSize });
    if (version !== folderSearchVersion) return false;
    folders = data.folders;
    folderPage = { offset: data.offset ?? 0, total: data.matched_count ?? folders.length, next: data.truncated };
    folderOptions();
    eirI18n.bind(ui.folderHint, () => folderPage.total ? t("library.page", {
      first: folderPage.offset + 1, last: folderPage.offset + folders.length, total: folderPage.total,
    }) : t("library.no_folders"));
    updateControls();
    return true;
  } catch (error) {
    if (version === folderSearchVersion) eirI18n.bind(ui.folderHint, () =>
      t("library.folder_error", { message: eirIpc.message(error) }));
    return false;
  }
}

function touchThumbnail(target, entry) {
  if (thumbnailCache.has(target)) thumbnailCache.delete(target);
  thumbnailCache.set(target, entry);
}

function evictThumbnails() {
  if (thumbnailCache.size <= thumbnailCacheLimit) return;
  for (const [target, entry] of thumbnailCache) {
    if (thumbnailCache.size <= thumbnailCacheLimit) break;
    if (entry.visible) continue;
    target.removeAttribute("src");
    URL.revokeObjectURL(entry.url);
    entry.url = "";
    thumbnailCache.delete(target);
  }
}

function releaseThumbnails() {
  thumbnailObserver?.disconnect();
  thumbnailObserver = undefined;
  for (const [target, entry] of thumbnailCache) {
    target.removeAttribute("src");
    URL.revokeObjectURL(entry.url);
    entry.url = "";
  }
  thumbnailCache.clear();
}

async function loadThumbnail(target, entry, observer) {
  entry.pending = true;
  try {
    const blob = await eirIpc.itemImage(entry.key, true);
    if (leaving || observer !== thumbnailObserver || !entry.visible) return;
    entry.url = URL.createObjectURL(blob);
    target.src = entry.url;
    touchThumbnail(target, entry);
    evictThumbnails();
  } catch {
    // Keep the item selectable when Eagle cannot supply a thumbnail.
  } finally {
    entry.pending = false;
  }
}

function renderItems() {
  releaseThumbnails();
  const entries = new Map();
  const observer = new IntersectionObserver(changes => {
    if (leaving || observer !== thumbnailObserver) return;
    for (const { target, isIntersecting } of changes) {
      const entry = entries.get(target);
      entry.visible = isIntersecting;
      if (isIntersecting) {
        if (entry.url) touchThumbnail(target, entry);
        else if (!entry.pending) loadThumbnail(target, entry, observer);
      } else if (entry.url) {
        evictThumbnails();
      }
    }
  }, { root: ui.items });
  thumbnailObserver = observer;
  const list = document.createDocumentFragment();
  items.forEach((item, position) => {
    const row = document.createElement("li");
    const button = document.createElement("button");
    button.type = "button";
    button.className = "item";
    button.title = item.name;
    button.setAttribute("aria-pressed", position === index);
    const thumbnail = new Image();
    thumbnail.alt = "";
    entries.set(thumbnail, {
      key: { folder_id: folderId, item_id: item.item_id },
      visible: false, pending: false, url: "",
    });
    const label = document.createElement("span");
    const name = document.createElement("span");
    name.className = "item-name";
    name.textContent = item.name;
    label.append(name);
    if (item.can_undo_previous ?? item.has_backup) {
      const badge = document.createElement("span");
      badge.className = "badge";
      badge.setAttribute("data-item-edited", "");
      badge.textContent = t("library.edited");
      label.append(badge);
    }
    button.append(thumbnail, label);
    button.addEventListener("click", () => selectImage(position));
    row.append(button);
    list.append(row);
  });
  ui.items.replaceChildren(list);
  for (const thumbnail of entries.keys()) observer.observe(thumbnail);
  eirI18n.bind(ui.itemCount, () => t(foldersTruncated ? "library.image_count_partial" : "library.image_count",
    { count: items.length.toLocaleString(eirI18n.language) }));
}

async function loadItems(id, preferredItem, refresh = false, keepPool = false) {
  const version = ++itemRequestVersion;
  const previousShelf = keepPool ? { items, foldersTruncated, index } : null;
  folderId = id;
  folderOptions();
  items = [];
  foldersTruncated = false;
  renderItems();
  await selectImage(-1, true, keepPool);
  if (!id) return;
  eirI18n.bind(ui.itemCount, () => t("library.loading_items"));
  try {
    const data = await eirIpc.invoke("list_items", { folder_id: id, refresh });
    if (version !== itemRequestVersion) return;
    items = data.items;
    foldersTruncated = data.folders_truncated === true;
    renderItems();
    const position = items.findIndex(item => item.item_id === preferredItem);
    await selectImage(items.length ? Math.max(0, position) : -1, true, keepPool && position >= 0);
    if (!items.length && !foldersTruncated) eirI18n.bind(ui.canvasHint, () => t("library.empty"));
  } catch (error) {
    if (version !== itemRequestVersion) return;
    if (previousShelf) {
      ({ items, foldersTruncated } = previousShelf);
      renderItems();
      await selectImage(previousShelf.index, true, true);
      if (version !== itemRequestVersion) return;
    }
    eirI18n.bind(ui.itemCount, () => t("library.item_error"));
    feedback(error.message, true);
  }
}

function clearResults(discard = false) {
  if (discard) discardCandidateIds(results.map(candidate => candidate.candidate_id));
  closeLightbox();
  results = [];
  candidateViews = [];
  releaseResultUrls();
  ui.before.checked = false;
  ui.candidates.replaceChildren();
  eirI18n.bind(ui.charge, () => "");
}

function releaseResultUrls() {
  for (const url of candidateUrls.values()) URL.revokeObjectURL(url);
  candidateUrls.clear();
  releaseBeforeFrames(true);
}

function releaseBeforeFrames(all = false) {
  for (const frame of beforeFrames) {
    if (!all && results.some(candidate => candidate.frame === frame)) continue;
    URL.revokeObjectURL(frame.url);
    frame.url = "";
    beforeFrames.delete(frame);
  }
}

function discardCandidateIds(ids) {
  if (!ids.length) return Promise.resolve();
  if (generationActive?.version === selectionVersion) {
    for (const id of ids) generationActive.discard.add(id);
    return Promise.resolve();
  }
  return eirIpc.invoke("discard_candidates", { candidate_ids: ids }).catch(error => reportError(error));
}

function removeResults(removed) {
  const selected = lightboxView && results[lightboxIndex];
  if (selected && removed.has(selected.candidate_id)) closeLightbox();
  results = results.filter(candidate => {
    if (!removed.has(candidate.candidate_id)) return true;
    const url = candidateUrls.get(candidate);
    if (url) URL.revokeObjectURL(url);
    candidateUrls.delete(candidate);
    return false;
  });
  if (lightboxView) lightboxIndex = results.indexOf(selected);
  releaseBeforeFrames();
}

async function discardResults(candidates) {
  if (busy || generationActive || gesture) return;
  const removed = new Set(candidates.map(candidate => candidate.candidate_id));
  await withBusy(async () => {
    const ids = [...removed].filter(id => id !== baseCandidate?.candidate_id);
    if (ids.length) await eirIpc.invoke("discard_candidates", { candidate_ids: ids });
    removeResults(removed);
    renderCandidates();
    if (results.length === 0) ui.before.checked = false;
  });
}

function resetLayers(width, height) {
  for (const layer of Object.values(layers)) {
    layer.history = [];
    layer.canvas.width = width;
    layer.canvas.height = height;
  }
  maskPresent = false;
  maskPng = undefined;
}

function resetEditor() {
  resetLayers(1, 1);
  baseFrame = null;
  ui.original.width = 1;
  ui.original.height = 1;
  gesture = null;
  ui.viewport.classList.remove("panning");
  ui.imageStack.hidden = true;
  ui.canvasHint.hidden = false;
  brushPointer = null;
  updateBrushCursor();
}

function hasStrokes() {
  return Object.values(layers).some(layer => layer.history.length);
}

function unsavedWork() {
  const work = [];
  if (baseCandidate) work.push(t("discard.base"));
  if (hasStrokes()) work.push(t("discard.strokes"));
  if (results.length) work.push(t("discard.candidates"));
  return work;
}

function confirmDiscard(action = "discard.reopen") {
  if (gesture) return false;
  const work = unsavedWork();
  if (!work.length) return true;
  const list = new Intl.ListFormat(eirI18n.language).format(work);
  return window.confirm(t("discard.confirm", { work: list, action: t(action) }));
}

async function decodeSource(blob) {
  if (typeof createImageBitmap === "function") {
    try {
      return await createImageBitmap(blob, {
        imageOrientation: "none", colorSpaceConversion: "none", premultiplyAlpha: "none",
      });
    } catch (error) {
      if (error.name !== "TypeError" && error.name !== "NotSupportedError") throw error;
      return createImageBitmap(blob, { imageOrientation: "none" });
    }
  }
  const url = URL.createObjectURL(blob);
  try {
    return await new Promise((resolve, reject) => {
      const image = new Image();
      image.onload = () => resolve(image);
      image.onerror = () => reject(new Error(t("image.decode_error")));
      image.src = url;
    });
  } finally {
    URL.revokeObjectURL(url);
  }
}

function drawBase(image) {
  ui.original.width = image.width;
  ui.original.height = image.height;
  original.drawImage(image, 0, 0);
  baseFrame = null;
}

async function switchBase(blob, candidate) {
  const image = await decodeSource(blob);
  try {
    if (image.width !== source.width || image.height !== source.height) {
      throw new Error(t("image.base_dimensions"));
    }
    drawBase(image);
  } finally {
    image.close?.();
  }
  const previous = baseCandidate;
  const detached = previous && !results.includes(previous);
  baseCandidate = candidate;
  resetLayers(source.width, source.height);
  cancelQueued();
  closeLightbox();
  if (!candidate) clearResults(true);
  if (detached && previous !== candidate) {
    await discardCandidateIds([previous.candidate_id]);
  }
  setTool("mask");
  scheduleEstimate();
  ui.viewport.focus({ preventScroll: true });
}

function useCandidateAsBase(candidate) {
  if (!source || generationActive || needsReload || !results.includes(candidate)) return;
  return withBusy(async () => {
    await switchBase(await eirIpc.candidateImage(candidate.candidate_id), candidate);
  });
}

async function selectImage(position, force = false, keepPool = false) {
  if (!force && (busy || position < 0 || position >= items.length || position === index ||
      !confirmDiscard("discard.switch_image"))) return;
  cancelQueued();
  if (!keepPool) {
    if (baseCandidate && !results.includes(baseCandidate)) discardCandidateIds([baseCandidate.candidate_id]);
    clearResults(true);
  }
  const version = ++selectionVersion;
  index = position;
  const item = items[index];
  source = null;
  baseCandidate = null;
  needsReload = false;
  resetEditor();
  feedback();
  eirI18n.bind(ui.imageTitle, () => item?.name || t("editor.title"));
  eirI18n.bind(ui.dimensions, () => "");
  eirI18n.bind(ui.canvasHint, () => t(item ? "image.loading" : "editor.select_image"));
  const rows = ui.items.querySelectorAll("button");
  rows.forEach((button, row) => button.setAttribute("aria-pressed", row === index));
  rows[index]?.scrollIntoView({ block: "nearest", container: "nearest" });
  scheduleEstimate();
  if (!item) return;
  try {
    const blob = await eirIpc.itemImage(identity());
    const hash = await crypto.subtle.digest("SHA-256", await blob.arrayBuffer());
    if (version !== selectionVersion) return;
    const image = await decodeSource(blob);
    try {
      if (version !== selectionVersion) return;
      if (image.width * image.height > 3 * 1024 * 1024) throw new Error(t("error.image_too_large"));
      const { width, height } = image;
      drawBase(image);
      resetLayers(width, height);
      const sha = Array.from(new Uint8Array(hash), byte => byte.toString(16).padStart(2, "0")).join("");
      source = { width, height, sha, blob };
    } finally {
      image.close?.();
    }
    const size = { width: source.width, height: source.height };
    eirI18n.bind(ui.dimensions, () => t(item.lossy_on_apply ? "image.jpeg_size" : "image.size", size));
    maxSamples = ui.crop.checked || source.width * source.height <= 1024 * 1024 ? 4 : 1;
    samples = Math.min(samples, maxSamples);
    ui.imageStack.hidden = false;
    ui.canvasHint.hidden = true;
    fitImage();
    scheduleEstimate();
  } catch (error) {
    if (version !== selectionVersion) return;
    ui.canvasHint.textContent = error.message;
    updateControls();
  }
}

function layoutImage() {
  if (!source) return;
  const fit = Math.min(ui.viewport.clientWidth / source.width, ui.viewport.clientHeight / source.height);
  ui.imageStack.style.width = source.width * fit * zoom + "px";
  ui.imageStack.style.height = source.height * fit * zoom + "px";
  ui.imageStack.style.transform = "translate(-50%, -50%) translate(" + pan.x + "px, " + pan.y + "px)";
  updateBrushCursor();
}

function fitImage() {
  zoom = 1;
  pan = { x: 0, y: 0 };
  layoutImage();
}

function changeZoom(factor, anchor) {
  if (!source || busy || gesture) return;
  const next = Math.min(8, Math.max(1, zoom * factor));
  if (next === 1) return fitImage();
  const ratio = next / zoom;
  const viewport = ui.viewport.getBoundingClientRect();
  const x = anchor ? anchor.clientX - viewport.left - ui.viewport.clientLeft - ui.viewport.clientWidth / 2 : 0;
  const y = anchor ? anchor.clientY - viewport.top - ui.viewport.clientTop - ui.viewport.clientHeight / 2 : 0;
  pan = { x: x - (x - pan.x) * ratio, y: y - (y - pan.y) * ratio };
  zoom = next;
  layoutImage();
}

function setTool(name) {
  if (gesture) return;
  tool = name;
  if (name !== "eraser") activeLayer = name === "mask" ? "mask" : "paint";
  for (const button of buttons("tool")) button.setAttribute("aria-pressed", button.dataset.tool === name);
  ui.imageStack.dataset.tool = name;
  updateBrush();
}

function updateBrush() {
  ui.brush.value = layers[activeLayer].size;
  ui.brushLabel.textContent = t(activeLayer === "mask" ? "editor.mask_brush" : "editor.paint_brush");
  ui.brushValue.value = ui.brush.value + " px";
  updateBrushCursor();
}

function changeBrush(size) {
  layers[activeLayer].size = Math.max(1, Math.min(256, size));
  updateBrush();
}

function point(event, rect = ui.imageStack.getBoundingClientRect()) {
  return { x: (event.clientX - rect.left) * source.width / rect.width,
    y: (event.clientY - rect.top) * source.height / rect.height };
}

function inside(p) {
  return p.x >= 0 && p.y >= 0 && p.x < source.width && p.y < source.height;
}

function updateBrushCursor() {
  ui.brushCursor.hidden = true;
  if (!source || !brushPointer || tool === "picker" || space || gesture?.pan || brushPointer.altKey) return;
  const viewport = ui.viewport.getBoundingClientRect();
  const x = brushPointer.clientX - viewport.left - ui.viewport.clientLeft;
  const y = brushPointer.clientY - viewport.top - ui.viewport.clientTop;
  if (x < 0 || y < 0 || x >= ui.viewport.clientWidth || y >= ui.viewport.clientHeight) return;
  const rect = ui.imageStack.getBoundingClientRect();
  if (!inside(point(brushPointer, rect))) return;
  const size = (gesture?.stroke?.size ?? layers[activeLayer].size) * rect.width / source.width;
  Object.assign(ui.brushCursor.style, { left: x + "px", top: y + "px", width: size + "px", height: size + "px" });
  ui.brushCursor.dataset.eraser = tool === "eraser";
  ui.brushCursor.hidden = false;
}

function pickColor(p) {
  const x = Math.floor(p.x), y = Math.floor(p.y);
  const pixel = document.createElement("canvas");
  pixel.width = pixel.height = 1;
  const context = pixel.getContext("2d");
  context.drawImage(ui.original, x, y, 1, 1, 0, 0, 1, 1);
  context.drawImage(ui.paint, x, y, 1, 1, 0, 0, 1, 1);
  const rgb = Array.from(context.getImageData(0, 0, 1, 1).data).slice(0, 3);
  ui.color.value = "#" + rgb.map(value => value.toString(16).padStart(2, "0")).join("");
}

function drawSegment(context, stroke, p, previous) {
  context.save();
  context.globalCompositeOperation = stroke.erase ? "destination-out" : "source-over";
  context.fillStyle = context.strokeStyle = stroke.color;
  context.lineCap = "round";
  context.lineWidth = stroke.size;
  context.beginPath();
  if (previous && (previous.x !== p.x || previous.y !== p.y)) {
    context.moveTo(previous.x, previous.y);
    context.lineTo(p.x, p.y);
    context.stroke();
  } else if (!previous) {
    context.arc(p.x, p.y, stroke.size / 2, 0, Math.PI * 2);
    context.fill();
  }
  context.restore();
}

function updateMask() {
  maskPng = undefined;
  const data = layers.mask.context.getImageData(0, 0, source.width, source.height).data;
  maskPresent = false;
  for (let i = 3; i < data.length; i += 4) {
    if (data[i] >= maskThreshold) {
      maskPresent = true;
      break;
    }
  }
  if (ui.crop.checked) scheduleEstimate();
}

function beginGesture(event) {
  if (!source || busy || gesture || ![0, 1].includes(event.button)) return;
  ui.viewport.focus({ preventScroll: true });
  if (event.button === 1 || space) {
    gesture = { id: event.pointerId, pan: true, x: event.clientX - pan.x, y: event.clientY - pan.y };
    ui.viewport.classList.add("panning");
  } else {
    const p = point(event);
    if (!inside(p)) return;
    if (tool === "picker" || event.altKey) {
      pickColor(p);
      event.preventDefault();
      return;
    }
    const layer = layers[activeLayer];
    const stroke = { size: layer.size, color: activeLayer === "mask" ? "#4587ff" : ui.color.value,
      erase: tool === "eraser", points: [p] };
    layer.history.push(stroke);
    gesture = { id: event.pointerId, layer: activeLayer, stroke };
    drawSegment(layer.context, stroke, p);
  }
  ui.viewport.setPointerCapture(event.pointerId);
  event.preventDefault();
  updateBrushCursor();
  updateControls();
}

function moveGesture(event) {
  if (event.pointerType === "mouse" || event.pointerType === "pen") brushPointer = event;
  updateBrushCursor();
  if (gesture?.id !== event.pointerId) return;
  if (gesture.pan) {
    pan = { x: event.clientX - gesture.x, y: event.clientY - gesture.y };
    layoutImage();
    return;
  }
  const { stroke, layer } = gesture;
  const p = point(event);
  drawSegment(layers[layer].context, stroke, p, stroke.points.at(-1));
  stroke.points.push(p);
}

function endGesture(event) {
  if (gesture?.id !== event.pointerId) return;
  const level = gesture.layer;
  gesture = null;
  ui.viewport.classList.remove("panning");
  if (event.type === "pointercancel") brushPointer = null;
  updateBrushCursor();
  if (level === "mask") updateMask();
  updateControls();
}

function changeHistory(name, clear) {
  if (!source || gesture || busy) return;
  const layer = layers[name];
  if (!layer.history.length || (clear && layer.history.at(-1).clear)) return;
  if (clear) layer.history.push({ clear: true });
  else layer.history.pop();
  const lastClear = layer.history.findLastIndex(entry => entry.clear);
  layer.context.clearRect(0, 0, source.width, source.height);
  for (const stroke of layer.history.slice(lastClear + 1)) {
    stroke.points.forEach((p, i) => drawSegment(layer.context, stroke, p, stroke.points[i - 1]));
  }
  if (name === "mask") updateMask();
  updateControls();
}

function png(canvas) {
  return canvas.toDataURL("image/png").split(",", 2)[1];
}

function maskPayload() {
  // Send the native-resolution mask. The backend expands only the NovelAI mask to 8px blocks,
  // using the exact painted boundary for the final Eagle candidate.
  maskPng ??= png(ui.mask);
  return maskPng;
}

function findMaskBbox(data, width, height) {
  let left = width;
  let top = height;
  let right = -1;
  let bottom = -1;
  for (let i = 3; i < data.length; i += 4) {
    if (data[i] < maskThreshold) continue;
    const pixel = (i - 3) / 4;
    const x = pixel % width;
    const y = Math.floor(pixel / width);
    left = Math.min(left, x);
    top = Math.min(top, y);
    right = Math.max(right, x);
    bottom = y;
  }
  return right < 0 ? null : { x: left, y: top, w: right - left + 1, h: bottom - top + 1 };
}

function makeFocusRect(bbox, width, height) {
  if (!bbox) return null;
  const side = Math.max(256, 2 * Math.max(bbox.w, bbox.h));
  const w = Math.min(side, width);
  const h = Math.min(side, height);
  const x = Math.max(0, Math.min(width - w, Math.floor(bbox.x + (bbox.w - w) / 2)));
  const y = Math.max(0, Math.min(height - h, Math.floor(bbox.y + (bbox.h - h) / 2)));
  return { x, y, w, h };
}

function showEstimate(result) {
  const cost = result.estimated_anlas;
  ui.estimate.dataset.paid = cost > 0;
  eirI18n.bind(ui.estimate, () => {
    const terms = t(cost === 0 ? "estimate.opus" : result.opus_discount ? "estimate.discount" : "estimate.no_discount");
    const parts = [t("estimate.summary", { cost, terms, width: result.width, height: result.height, samples: result.max_n_samples })];
    if (cost > 0 && status && !status.allow_paid) parts.push(t("estimate.paid"));
    if (status && !fitsAnlas(cost, reservedAnlas())) parts.push(t("estimate.budget"));
    return parts.join(" · ");
  });
}

function scheduleEstimate() {
  const version = ++estimateVersion;
  clearTimeout(estimateTimer);
  quote = null;
  ui.estimate.dataset.paid = false;
  eirI18n.bind(ui.estimate, () => t(!source ? "estimate.select"
    : ui.crop.checked && !maskPresent ? "estimate.mask" : "estimate.checking"));
  updateControls();
  if (!source || (ui.crop.checked && !maskPresent)) return;
  if (!ui.steps.value || !ui.scale.value || ui.steps.validity?.valid === false || ui.scale.validity?.valid === false) {
    eirI18n.bind(ui.estimate, () => t("error.invalid_generation_settings"));
    return;
  }
  const input = options();
  estimateTimer = setTimeout(async () => {
    try {
      // Quote one sample first to find the server's limit when a crop changes size.
      const body = { ...identity(), ...input };
      if (input.crop) body.mask_png = maskPayload();
      const first = await eirIpc.invoke("estimate_inpaint", { ...body, n_samples: 1 });
      if (version !== estimateVersion) return;
      maxSamples = first.max_n_samples;
      samples = Math.min(input.n_samples, maxSamples);
      const result = samples === 1 ? first : await eirIpc.invoke("estimate_inpaint", { ...body, n_samples: samples });
      if (version !== estimateVersion) return;
      quote = result;
      showEstimate(result);
    } catch (error) {
      if (version !== estimateVersion) return;
      eirI18n.bind(ui.estimate, () => t("estimate.error", { message: eirIpc.message(error) }));
      if (error.code === "image_conflict") reportError(error);
    }
    updateControls();
  }, 200);
}

function refreshStatus() {
  statusRefreshRequested = true;
  return statusRefresh ??= drainStatusRefreshes();
}

async function drainStatusRefreshes() {
  statusPending = true;
  try {
    updateControls();
    while (statusRefreshRequested) {
      statusRefreshRequested = false;
      await readStatus();
    }
  } finally {
    statusRefresh = null;
    statusPending = false;
    updateControls();
  }
}

async function readStatus() {
  try {
    const result = await eirIpc.invoke("get_nai_status");
    if (statusRefreshRequested) return;
    status = result;
    ui.connection.dataset.ok = status.nai_configured && !status.cost_locked;
    eirI18n.bind(ui.connection, () => t(status.cost_locked ? "connection.locked"
      : status.generating ? "connection.generating"
        : status.nai_configured ? "connection.ok" : "connection.unconfigured"));
    ui.balance.textContent = status.anlas_balance ?? "—";
    eirI18n.bind(ui.usage, () => status.is_opus && status.usage != null
      ? (status.opus_quota_exhausted ? t("connection.depleted", { usage: status.usage }) : status.usage + "%") : "—");
    if (quote) showEstimate(quote);
  } catch (error) {
    if (statusRefreshRequested) return;
    status = null;
    ui.connection.dataset.ok = false;
    eirI18n.bind(ui.connection, () => t("connection.error"));
    ui.balance.textContent = "—";
    eirI18n.bind(ui.usage, () => "—");
    await loadConfig({ keepBackupInput: true });
    if (!statusRefreshRequested) reportError(error);
  }
}

async function withBusy(action) {
  if (busy || gesture) return;
  busy = true;
  feedback();
  if (ui.candidateDialog.open) ui.lightboxFeedback.textContent = "";
  if (ui.settingsDialog.open) ui.settingsFeedback.textContent = "";
  updateControls();
  try {
    await action();
  } catch (error) {
    reportError(error);
  } finally {
    busy = false;
    updateControls();
  }
}

function changeSetting(control, field, confirmation) {
  if (control.disabled || gesture) {
    updateControls();
    return;
  }
  const checked = control.checked;
  if (confirmation && !window.confirm(confirmation)) {
    updateControls();
    return;
  }
  return withBusy(async () => {
    const updated = await eirIpc.invoke("update_nai_settings", { [field]: checked });
    mergeSafety(updated);
    if (field === "clear_pool_on_replace") return;
    await refreshStatus();
    if (quote) showEstimate(quote);
  });
}

function createPreview(container) {
  const image = new Image();
  const canvas = document.createElement("canvas");
  canvas.setAttribute("role", "img");
  container.replaceChildren(image, canvas);
  let url;
  let rect;
  let drawnRect;
  function draw() {
    let cropped = false;
    if (rect && image.complete && image.naturalWidth >= rect.x + rect.w &&
        image.naturalHeight >= rect.y + rect.h) {
      if (drawnRect !== rect) {
        canvas.width = rect.w;
        canvas.height = rect.h;
        const context = canvas.getContext("2d");
        if (context) {
          context.drawImage(image, rect.x, rect.y, rect.w, rect.h, 0, 0, rect.w, rect.h);
          drawnRect = rect;
        }
      }
      cropped = drawnRect === rect;
    }
    image.hidden = cropped || (!!rect && !image.complete);
    canvas.hidden = !cropped;
  }
  image.addEventListener("load", draw);
  image.addEventListener("error", draw);
  return (nextUrl, label, nextRect) => {
    rect = nextRect;
    image.alt = label;
    canvas.setAttribute("aria-label", label);
    if (nextUrl !== url) {
      url = nextUrl;
      drawnRect = null;
      if (url) image.src = url;
      else image.removeAttribute("src");
    }
    draw();
  };
}

function showCandidate(view, position, before, zoomed) {
  const candidate = results[position];
  const showBefore = before && !!candidate.frame?.url;
  view(showBefore ? candidate.frame.url : candidateUrls.get(candidate),
    t(showBefore ? "candidate.before" : "candidate.after", { number: position + 1 }),
    zoomed ? candidate.region?.focusRect : null);
}

function renderCandidatePreviews() {
  for (const [i, { view }] of candidateViews.entries()) {
    showCandidate(view, i, ui.before.checked, ui.candidateZoom.checked);
  }
}

function renderCandidates() {
  const cards = [];
  candidateViews = results.map((candidate, i) => {
    const card = document.createElement("div");
    card.className = "candidate";
    const title = document.createElement("strong");
    const preview = document.createElement("button");
    preview.type = "button";
    preview.className = "candidate-preview";
    preview.setAttribute("aria-haspopup", "dialog");
    preview.addEventListener("click", () => openLightbox(i, preview));
    const view = createPreview(preview);
    const useBase = document.createElement("button");
    useBase.type = "button";
    useBase.addEventListener("click", () => useCandidateAsBase(candidate));
    const apply = document.createElement("button");
    apply.type = "button";
    apply.addEventListener("click", () => mutateFile("apply", { candidate_id: candidate.candidate_id }));
    const remove = document.createElement("button");
    remove.type = "button";
    remove.addEventListener("click", () => discardResults([candidate]));
    const actions = document.createElement("div");
    actions.className = "candidate-actions";
    actions.append(useBase, apply, remove);
    card.append(title, preview, actions);
    cards.push(card);
    return { view, apply, useBase, remove, title, preview };
  });
  ui.candidates.replaceChildren(...cards);
  translateCandidates();
  for (const candidate of results) loadCandidatePreview(candidate);
  if (ui.before.checked) updateBefore();
  updateControls();
}

function translateCandidates() {
  for (const [i, { title, preview, useBase, apply, remove }] of candidateViews.entries()) {
    title.textContent = t("candidate.number", { number: i + 1 });
    preview.setAttribute("aria-label", t("candidate.enlarge", { number: i + 1 }));
    useBase.textContent = t("candidate.use_base");
    apply.textContent = t("candidate.apply");
    remove.textContent = t("candidate.remove");
    remove.setAttribute("aria-label", t("candidate.remove_number", { number: i + 1 }));
  }
  renderCandidatePreviews();
  renderLightbox();
}

async function loadCandidatePreview(candidate) {
  if (candidateUrls.has(candidate) || pendingPreviews.has(candidate)) return;
  pendingPreviews.add(candidate);
  try {
    const blob = await eirIpc.candidateImage(candidate.candidate_id);
    if (leaving || !results.includes(candidate)) return;
    candidateUrls.set(candidate, URL.createObjectURL(blob));
    renderCandidatePreviews();
    renderLightbox();
  } catch (error) {
    if (!leaving && results.includes(candidate)) reportError(error);
  } finally {
    pendingPreviews.delete(candidate);
  }
}

function renderLightbox() {
  if (!lightboxView) return;
  const position = lightboxIndex;
  ui.lightboxTitle.textContent = t("candidate.position", { number: position + 1, total: results.length });
  ui.lightboxPrevious.disabled = position === 0;
  ui.lightboxNext.disabled = position === results.length - 1;
  ui.lightboxZoom.disabled = !results[position].region?.focusRect;
  showCandidate(lightboxView, position, ui.lightboxBefore.checked, ui.lightboxZoom.checked);
}

function openLightbox(position, opener) {
  if (gesture || generationActive || ui.candidateDialog.open || !results[position]) return;
  releaseSpace();
  lightboxIndex = position;
  lightboxOpener = opener;
  lightboxView = createPreview(ui.lightboxPreview);
  ui.lightboxZoom.checked = ui.candidateZoom.checked;
  ui.lightboxBefore.checked = ui.before.checked;
  ui.lightboxFeedback.textContent = "";
  ui.candidateDialog.showModal();
  updateBefore();
}

function closeLightbox() {
  if (!ui.candidateDialog.open) return;
  ui.candidateDialog.close();
  ui.lightboxPreview.replaceChildren();
  lightboxView = null;
  lightboxOpener.focus({ preventScroll: true });
  lightboxOpener = null;
}

function stepLightbox(offset) {
  const next = lightboxIndex + offset;
  if (!ui.candidateDialog.open || !results[next]) return;
  lightboxIndex = next;
  return updateBefore();
}

function handleLightboxKey(event) {
  if (event.isComposing || event.ctrlKey || event.metaKey || event.altKey) return;
  if (!["ArrowLeft", "ArrowRight", " ", "Escape"].includes(event.key)) return;
  event.preventDefault();
  if (event.repeat) return;
  if (event.key === "Escape") closeLightbox();
  else if (event.key === " ") {
    ui.lightboxBefore.checked = !ui.lightboxBefore.checked;
    updateBefore();
  } else stepLightbox(event.key === "ArrowLeft" ? -1 : 1);
}

function currentBeforeFrame() {
  baseFrame ??= {
    blob: new Promise(resolve => ui.original.toBlob(resolve)).catch(() => null),
    url: "",
  };
  return baseFrame;
}

async function updateBefore() {
  renderCandidatePreviews();
  renderLightbox();
  const requested = [...(ui.before.checked ? results : [])];
  if (lightboxView && ui.lightboxBefore.checked) requested.push(results[lightboxIndex]);
  const frames = new Set(requested.map(candidate => candidate.frame ??= currentBeforeFrame()));
  let failed = false;
  await Promise.all([...frames].map(async frame => {
    if (frame.url) return;
    const blob = await frame.blob;
    if (leaving || !results.some(candidate => candidate.frame === frame)) return;
    if (!blob) failed = true;
    else if (!frame.url) {
      frame.url = URL.createObjectURL(blob);
      beforeFrames.add(frame);
    }
  }));
  if (failed) {
    const visible = lightboxView && results[lightboxIndex];
    if (ui.before.checked) ui.before.checked = false;
    if (visible && frames.has(visible.frame)) ui.lightboxBefore.checked = false;
    const message = t("candidate.before_error");
    ui.lightboxFeedback.textContent = message;
    feedback(message, true);
  }
  renderCandidatePreviews();
  renderLightbox();
}

function reservedAnlas() {
  return generationQueue.reduce((total, job) => total + job.cost, generationActive?.cost ?? 0);
}

function fitsAnlas(cost, reserved) {
  return status?.anlas_balance != null && cost <= status.request_anlas_cap &&
    cost + reserved <= status.anlas_balance &&
    cost + reserved + status.session_anlas_spent <= status.session_anlas_cap;
}

function cancelQueued() {
  generationQueue.length = 0;
}

function generate() {
  if (ui.generate.disabled || ui.candidateDialog.open || ui.settingsDialog.open) return;
  const cost = quote.estimated_anlas;
  const input = options();
  if (cost > 0 && !window.confirm(t("generation.confirm_paid", { cost, count: input.n_samples }))) return;
  try {
    const id = identity();
    const mask = maskPayload();
    const { width, height } = source;
    const maskBbox = findMaskBbox(layers.mask.context.getImageData(0, 0, width, height).data, width, height);
    const region = { maskBbox, focusRect: makeFocusRect(maskBbox, width, height) };
    const estimate = { ...id, ...input };
    if (input.crop) estimate.mask_png = mask;
    const body = { ...id, ...input, prompt: ui.prompt.value,
      negative_prompt: ui.negative.disabled ? "" : ui.negative.value,
      mask_png: mask, expected_sha256: source.sha, allow_paid: cost > 0, max_anlas: cost };
    if (layers.paint.history.length && !layers.paint.history.at(-1).clear) body.underpaint_png = png(ui.paint);
    if (baseCandidate) body.base_candidate_id = baseCandidate.candidate_id;
    generationQueue.push({ cost, body, estimate, version: selectionVersion, region,
      frame: currentBeforeFrame(), discard: new Set() });
    if (generationActive) updateControls();
    else return startGenerationDrain();
  } catch (error) {
    reportError(error);
  }
}

function startGenerationDrain() {
  const drain = drainGenerations();
  generationDrain = drain;
  return drain.finally(() => {
    if (generationDrain === drain) generationDrain = null;
  });
}

async function drainGenerations() {
  feedback();
  while (generationQueue.length && !busy && !leaving) {
    const job = generationQueue.shift();
    generationActive = job;
    updateControls();
    try {
      if (needsReload || !status?.nai_configured || status.generating || status.cost_locked ||
          !fitsAnlas(job.cost, reservedAnlas() - job.cost) || (job.cost > 0 && !status.allow_paid)) {
        throw new Error(t("generation.queue_budget"));
      }
      // The click approved an upper bound. Rust also checks the live price and balance.
      const current = await eirIpc.invoke("estimate_inpaint", job.estimate);
      if (job.version !== selectionVersion) continue;
      if (current.estimated_anlas > job.cost) throw new Error(eirIpc.message({ code: "estimate_increased" }));
      const reply = await eirIpc.invoke("generate_inpaint", job.body);
      if (job.version !== selectionVersion) {
        for (const candidate of reply.candidates) job.discard.add(candidate.candidate_id);
        continue;
      }
      if (reply.retained_candidate_ids) {
        const retained = new Set(reply.retained_candidate_ids);
        removeResults(new Set(results.filter(candidate => !retained.has(candidate.candidate_id))
          .map(candidate => candidate.candidate_id)));
      }
      results.push(...reply.candidates.map(candidate => ({ ...candidate, region: job.region, frame: job.frame })));
      renderCandidates();
      eirI18n.bind(ui.charge, () => reply.actual_anlas == null
        ? t("generation.actual_unknown") : t("generation.actual", { cost: reply.actual_anlas }));
      if (reply.warning?.code === "candidate_archive_failed") {
        feedback(t("generation.archive_error"), true);
      }
    } catch (error) {
      cancelQueued();
      if (job.version === selectionVersion) reportError(error);
    } finally {
      await refreshStatus();
      while (job.discard.size) {
        const candidate_ids = [...job.discard];
        job.discard.clear();
        await eirIpc.invoke("discard_candidates", { candidate_ids }).catch(error => reportError(error));
      }
      generationActive = null;
    }
  }
  scheduleEstimate();
}

async function mutateFile(operation, params) {
  const replacingBase = operation === "apply" && params.candidate_id === baseCandidate?.candidate_id;
  if (busy || gesture || (generationActive && (!replacingBase || generationActive.version !== selectionVersion)) ||
      settingsPending || !source || !(status ?? appConfig) || needsReload ||
      !appConfig?.backup_dir_configured) return;
  if (operation === "undo" && !confirmDiscard("discard.undo")) return;
  await withBusy(async () => {
    if (generationDrain) await generationDrain;
    if (needsReload) return;
    const id = identity();
    const reply = await eirIpc.invoke(operation === "apply" ? "apply_candidate" : "undo_item", { ...id, ...params });
    if (!reply.record.dry_run) {
      const keepPool = operation === "apply" && !(reply.pool_cleared ?? appConfig.clear_pool_on_replace ?? true);
      if (keepPool && baseCandidate && !results.includes(baseCandidate)) {
        await discardCandidateIds([baseCandidate.candidate_id]);
      }
      if (keepPool && reply.record.can_undo) {
        items[index].has_backup = items[index].can_undo_previous = true;
      }
      await loadItems(id.folder_id, id.item_id, true, keepPool);
    }
    const record = reply.record;
    const item = record.item_name + "." + record.item_ext;
    const key = operation === "apply" ? (record.dry_run ? "mutation.would_replace" : "mutation.replaced")
      : (record.dry_run ? "mutation.would_restore" : "mutation.restored");
    eirI18n.bind(ui.feedback, () => [
      t(key, { item, file: record.source_file }),
      record.history_cleanup_failed && t("mutation.history_warning"),
      record.thumbnail_refresh_failed && t("mutation.thumbnail_warning"),
    ].filter(Boolean).join(" "));
    ui.feedback.classList.toggle("error", false);
    await refreshStatus();
  });
  if (generationQueue.length) return startGenerationDrain();
}

function parseOriginalPrompt(text) {
  try {
    const metadata = JSON.parse(text);
    if (metadata && typeof metadata === "object" && !Array.isArray(metadata)) {
      const negative = [metadata.uc, metadata.negative_prompt].find(value => typeof value === "string");
      return [typeof metadata.prompt === "string" ? metadata.prompt.trim() : "", negative?.trim() ?? ""];
    }
  } catch (error) {
    if (!(error instanceof SyntaxError)) throw error;
  }
  const steps = /^[^\S\r\n]*Steps:[^\S\r\n]*\d/m.exec(text);
  const prompts = steps ? text.slice(0, steps.index) : text;
  const marker = /\r?\nNegative prompt:/i.exec(prompts);
  if (!marker) return [prompts.trim(), ""];
  return [prompts.slice(0, marker.index).trim(), prompts.slice(marker.index + marker[0].length).trim()];
}

async function loadPrompt() {
  if (!source || busy) return;
  const version = selectionVersion;
  try {
    const data = await eirIpc.invoke("get_item_metadata", identity());
    if (version !== selectionVersion || busy) return;
    if (data.sha256 !== source.sha) {
      throw Object.assign(new Error(t("error.image_conflict")), { code: "image_conflict" });
    }
    const [positive, negative] = typeof data.prompt === "string"
      ? [data.prompt, data.negative_prompt ?? ""]
      : parseOriginalPrompt(data.orig_prompt ?? "");
    if (!positive) throw new Error(t("image.no_prompt"));
    ui.prompt.value = positive;
    ui.negative.value = negative;
  } catch (error) {
    if (version === selectionVersion && !busy) reportError(error);
  }
}

ui.search.addEventListener("input", () => {
  clearTimeout(folderSearchTimer);
  ++folderSearchVersion;
  folderSearchTimer = setTimeout(() => loadFolders(), 250);
});
ui.refreshFolders.addEventListener("click", () => {
  if (busy || !confirmDiscard()) return;
  cancelQueued();
  clearTimeout(folderSearchTimer);
  const selected = items[index]?.item_id;
  return withBusy(async () => {
    if (await loadFolders({ refresh: true }) && folderId) await loadItems(folderId, selected, true);
  });
});
ui.folderPagePrevious.addEventListener("click", () =>
  loadFolders({ offset: Math.max(0, folderPage.offset - folderPageSize) }));
ui.folderPageNext.addEventListener("click", () =>
  loadFolders({ offset: folderPage.offset + folderPageSize }));
ui.folders.addEventListener("change", () => {
  if (confirmDiscard("discard.folder")) loadItems(ui.folders.value);
  else folderOptions();
});
ui.previous.addEventListener("click", () => selectImage(index - 1));
ui.next.addEventListener("click", () => selectImage(index + 1));

new ResizeObserver(layoutImage).observe(ui.viewport);
ui.fit.addEventListener("click", () => { if (!gesture) fitImage(); });
ui.restoreEagleBase.addEventListener("click", () => {
  if (ui.restoreEagleBase.disabled || !baseCandidate) return;
  if ((hasStrokes() || results.some(candidate => candidate !== baseCandidate)) &&
      !confirmDiscard("discard.restore_base")) return;
  return withBusy(() => switchBase(source.blob, null));
});
ui.zoomIn.addEventListener("click", () => changeZoom(1.25));
ui.zoomOut.addEventListener("click", () => changeZoom(1 / 1.25));
ui.viewport.addEventListener("wheel", event => {
  if (!source || event.deltaY === 0) return;
  event.preventDefault();
  brushPointer = event;
  changeZoom(event.deltaY < 0 ? 1.25 : 1 / 1.25, event);
}, { passive: false });
ui.viewport.addEventListener("pointerenter", moveGesture);
ui.viewport.addEventListener("pointerleave", () => {
  brushPointer = null;
  updateBrushCursor();
});
ui.viewport.addEventListener("pointerdown", beginGesture);
ui.viewport.addEventListener("pointermove", moveGesture);
for (const event of ["pointerup", "pointercancel", "lostpointercapture"]) {
  ui.viewport.addEventListener(event, endGesture);
}
for (const button of buttons("tool")) button.addEventListener("click", () => setTool(button.dataset.tool));
for (const button of buttons("undo")) button.addEventListener("click", () => changeHistory(button.dataset.undo, false));
for (const button of buttons("clear")) button.addEventListener("click", () => changeHistory(button.dataset.clear, true));
ui.brush.addEventListener("input", () => changeBrush(Number(ui.brush.value)));

document.addEventListener("keydown", event => {
  if (event.key === "F5" || ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "r")) {
    event.preventDefault();
    return;
  }
  if (ui.settingsDialog.open) return;
  if (ui.candidateDialog.open) {
    handleLightboxKey(event);
    return;
  }
  if (event.isComposing || event.altKey || busy || event.target.closest("input, textarea, select, [contenteditable]")) return;
  const key = event.key.toLowerCase();
  if (event.ctrlKey || event.metaKey) {
    if (key === "z" && !event.shiftKey && source) {
      event.preventDefault();
      changeHistory(activeLayer, false);
    }
    return;
  }
  if (["arrowleft", "a", "arrowright", "d"].includes(key)) {
    if (index === -1) return;
    event.preventDefault();
    if (!event.repeat) selectImage(index + (key === "arrowleft" || key === "a" ? -1 : 1));
    return;
  }
  if (!source || gesture) return;
  const shortcuts = { m: "mask", b: "paint", i: "picker", e: "eraser" };
  if (Object.hasOwn(shortcuts, key)) setTool(shortcuts[key]);
  else if (key === "[" || key === "]") changeBrush(layers[activeLayer].size + (key === "[" ? -4 : 4));
  else if (key === " " && !event.target.matches("button, a, summary")) {
    space = true;
    ui.viewport.classList.add("pan");
    updateBrushCursor();
  } else return;
  event.preventDefault();
});

function releaseSpace() {
  space = false;
  ui.viewport.classList.remove("pan");
  updateBrushCursor();
}
document.addEventListener("keyup", event => { if (event.code === "Space") releaseSpace(); });
window.addEventListener("blur", releaseSpace);

ui.model.addEventListener("change", () => {
  if (ui.model.value === medium) {
    fullSteps = ui.steps.value;
    fullSampler = ui.sampler.value;
    ui.steps.value = "14";
    ui.sampler.value = "k_euler_ancestral";
  } else {
    ui.steps.value = fullSteps;
    ui.sampler.value = fullSampler;
  }
  scheduleEstimate();
});
for (const control of [ui.steps, ui.scale, ui.sampler]) control.addEventListener("input", scheduleEstimate);
ui.crop.addEventListener("change", () => {
  maxSamples = ui.crop.checked || !source || source.width * source.height <= 1024 * 1024 ? 4 : 1;
  samples = Math.min(samples, maxSamples);
  scheduleEstimate();
});
for (const button of buttons("samples")) button.addEventListener("click", () => {
  samples = Number(button.dataset.samples);
  scheduleEstimate();
});
function setStrength(value) {
  ui.strength.value = value;
  ui.strengthValue.value = Number(value).toFixed(2);
  for (const button of buttons("strength")) {
    button.setAttribute("aria-pressed", Number(button.dataset.strength) === Number(value));
  }
  scheduleEstimate();
}
ui.strength.addEventListener("input", () => setStrength(ui.strength.value));
for (const button of buttons("strength")) button.addEventListener("click", () => setStrength(button.dataset.strength));
ui.loadPrompt.addEventListener("click", loadPrompt);
ui.refreshStatus.addEventListener("click", async () => {
  await refreshStatus();
  scheduleEstimate();
});
ui.paid.addEventListener("change", () => changeSetting(ui.paid, "allow_paid"));
ui.dryRun.addEventListener("change", () => changeSetting(ui.dryRun, "inpaint_dry_run",
  ui.dryRun.checked ? "" : t("settings.confirm_write")));
ui.generate.addEventListener("click", generate);
ui.generate.addEventListener("keydown", event => {
  if (event.repeat && (event.key === "Enter" || event.key === " ")) event.preventDefault();
});
ui.cancelQueued.addEventListener("click", () => {
  cancelQueued();
  updateControls();
});
ui.clearPool.addEventListener("click", () => discardResults(results));
ui.clearPoolOnReplace.addEventListener("change", () => changeSetting(ui.clearPoolOnReplace, "clear_pool_on_replace"));
ui.applyBase.addEventListener("click", () => {
  if (!ui.applyBase.disabled && baseCandidate) return mutateFile("apply", { candidate_id: baseCandidate.candidate_id });
});
ui.before.addEventListener("change", updateBefore);
ui.candidateZoom.addEventListener("change", renderCandidatePreviews);
ui.lightboxBefore.addEventListener("change", updateBefore);
ui.lightboxZoom.addEventListener("change", renderLightbox);
ui.lightboxPrevious.addEventListener("click", () => stepLightbox(-1));
ui.lightboxNext.addEventListener("click", () => stepLightbox(1));
ui.lightboxClose.addEventListener("click", closeLightbox);
ui.lightboxUseBase.addEventListener("click", () => {
  if (!ui.candidateDialog.open || ui.lightboxUseBase.disabled) return;
  return useCandidateAsBase(results[lightboxIndex]);
});
ui.candidateDialog.addEventListener("cancel", event => {
  event.preventDefault();
  closeLightbox();
});
ui.candidateDialog.addEventListener("click", event => {
  if (event.target !== ui.candidateDialog) return;
  // A click retargeted to the dialog can still land over its content (e.g. after a drag).
  const bounds = ui.candidateDialog.getBoundingClientRect();
  if (event.clientX < bounds.left || event.clientX >= bounds.right ||
      event.clientY < bounds.top || event.clientY >= bounds.bottom) closeLightbox();
});
ui.lightboxApply.addEventListener("click", () => {
  if (!ui.candidateDialog.open || ui.lightboxApply.disabled) return;
  const candidate = results[lightboxIndex];
  closeLightbox();
  return mutateFile("apply", { candidate_id: candidate.candidate_id });
});
ui.reloadImage.addEventListener("click", () => {
  if (busy || !needsReload || !confirmDiscard()) return;
  cancelQueued();
  return withBusy(() => loadItems(folderId, items[index].item_id, true));
});
function unlockCost(button) {
  if (button.disabled ||
      !window.confirm(t("settings.confirm_unlock"))) return;
  return withBusy(async () => {
    mergeSafety(await eirIpc.invoke("update_nai_settings", { unlock_cost_lock: true }));
    await refreshStatus();
    scheduleEstimate();
  });
}
ui.unlockCost.addEventListener("click", () => unlockCost(ui.unlockCost));
ui.settingsUnlock.addEventListener("click", () => unlockCost(ui.settingsUnlock));
ui.undoFile.addEventListener("click", () => mutateFile("undo", { mode: "previous", expected_sha256: source.sha }));
ui.undoOriginal.addEventListener("click", () => mutateFile("undo", { mode: "original", expected_sha256: source.sha }));

function renderSettings() {
  const safety = status ?? appConfig;
  const editable = !!appConfig && !busy && !generationActive && !settingsPending && !statusPending && !safety?.generating;
  const env = appConfig?.token_source === "env";
  ui.settingsButton.disabled = !!gesture;
  ui.tokenStatus.textContent = !appConfig ? "—" : env ? t("settings.env_token")
    : appConfig.token_configured ? t("settings.stored_token") : t("settings.not_configured");
  ui.tokenNotice.textContent = appConfig?.token_store_error ? eirIpc.message({ code: appConfig.token_store_error }) :
    (appConfig?.legacy_plaintext_token_present
      ? t("settings.plaintext_notice") : "");
  ui.tokenInput.disabled = ui.tokenSave.disabled = !editable || env;
  ui.tokenClear.disabled = !editable || appConfig?.token_source !== "keyring";
  ui.backupPath.disabled = ui.backupSave.disabled = ui.backupBrowse.disabled = !editable;
  ui.settingsEagleUrl.disabled = ui.sessionCap.disabled = ui.requestCap.disabled = ui.connectionSave.disabled = !editable;
  ui.language.disabled = busy || !!generationActive || settingsPending || !eirI18n.languages.length;
  ui.backupGuard.hidden = !appConfig || appConfig.backup_dir_configured;
  ui.backupGuard.textContent = t("settings.backup_guard");
  ui.backupStatus.textContent = appConfig?.backup_dir_restart_required ? t("settings.restart")
    : appConfig?.backup_dir_configured ? t("settings.configured") : t("settings.not_confirmed");
  ui.costState.textContent = !safety ? "—" : safety.cost_locked ? t("settings.locked") : t("settings.unlocked");
  ui.settingsUnlock.disabled = ui.unlockCost.disabled || ui.unlockCost.hidden;
  ui.settingsTest.disabled = !editable || !appConfig?.token_configured;
}

function mergeSafety(updated) {
  if (appConfig) Object.assign(appConfig, updated);
  if (status) Object.assign(status, updated);
}

function fillConnectionSettings() {
  ui.settingsEagleUrl.value = appConfig?.eagle_url ?? "";
  ui.requestCap.value = appConfig?.request_anlas_cap ?? "";
  ui.sessionCap.value = appConfig?.session_anlas_cap ?? "";
}

async function loadConfig({ keepBackupInput = false } = {}) {
  const version = ++configVersion;
  try {
    const config = await eirIpc.invoke("get_app_config");
    if (version !== configVersion) return;
    appConfig = config;
    if (!keepBackupInput || !ui.settingsDialog.open) {
      ui.backupPath.value = config.backup_dir ?? "";
      fillConnectionSettings();
    }
  } catch (error) {
    if (version !== configVersion) return;
    ui.settingsFeedback.textContent = error.message;
    reportError(error);
  }
  updateControls();
}

async function saveConfig(command, args, refreshConnection = false) {
  if (settingsPending || busy) return;
  settingsPending = true;
  const version = ++configVersion;
  ui.settingsFeedback.textContent = "";
  updateControls();
  try {
    const config = await eirIpc.invoke(command, args);
    if (version !== configVersion) return;
    appConfig = config;
    if (command === "set_backup_dir") {
      ui.backupPath.value = config.backup_dir ?? "";
      if (folderId && config.backup_dir_configured && !config.backup_dir_restart_required) {
        const openedFolder = folderId;
        const data = await eirIpc.invoke("list_items", { folder_id: openedFolder, refresh: false });
        if (folderId === openedFolder) {
          const byId = new Map(data.items.map(item => [item.item_id, item]));
          for (const item of items) {
            const revision = byId.get(item.item_id);
            if (revision) {
              item.has_backup = revision.has_backup;
              item.can_undo_previous = revision.can_undo_previous;
            }
          }
          renderItems();
        }
      }
    }
    if (refreshConnection) {
      await refreshStatus();
      scheduleEstimate();
    }
  } catch (error) {
    ui.settingsFeedback.textContent = error.message;
  } finally {
    settingsPending = false;
    updateControls();
  }
}

function bindSettings() {
  ui.settingsButton.addEventListener("click", () => {
    if (gesture || ui.settingsDialog.open) return;
    releaseSpace();
    ui.settingsFeedback.textContent = "";
    fillConnectionSettings();
    if (appConfig?.eagle_url_restart_required) ui.settingsFeedback.textContent = t("settings.restart");
    ui.settingsDialog.showModal();
    if (!appConfig && !settingsPending) loadConfig();
  });
  ui.settingsClose.addEventListener("click", () => ui.settingsDialog.close());
  ui.settingsDialog.addEventListener("close", () => {
    ui.tokenInput.value = "";
    if (!settingsPending) ui.backupPath.value = appConfig?.backup_dir ?? "";
  });
  ui.tokenForm.addEventListener("submit", event => {
    event.preventDefault();
    if (ui.tokenSave.disabled) return;
    const token = ui.tokenInput.value.trim();
    ui.tokenInput.value = "";
    if (!/^pst-\S+$/.test(token)) {
      ui.settingsFeedback.textContent = t("error.invalid_token");
      return;
    }
    return saveConfig("set_nai_token", { token }, true);
  });
  ui.tokenClear.addEventListener("click", () => {
    if (ui.tokenClear.disabled || !window.confirm(t("settings.confirm_remove"))) return;
    ui.tokenInput.value = "";
    return saveConfig("clear_nai_token", undefined, true);
  });
  ui.language.addEventListener("change", async () => {
    const language = ui.language.value;
    ui.language.disabled = true;
    if (await eirI18n.select(language)) {
      folderOptions();
      for (const badge of ui.items.querySelectorAll("[data-item-edited]")) badge.textContent = t("library.edited");
      translateCandidates();
      updateBrush();
      ui.settingsFeedback.textContent = appConfig?.eagle_url_restart_required ? t("settings.restart") : "";
    } else {
      ui.language.value = eirI18n.language;
      ui.settingsFeedback.textContent = t("settings.language_error");
    }
    updateControls();
  });
  ui.backupBrowse.addEventListener("click", async () => {
    if (ui.backupBrowse.disabled) return;
    settingsPending = true;
    updateControls();
    try {
      const path = await eirIpc.invoke("choose_backup_dir", { title: t("settings.backup") });
      if (path && ui.settingsDialog.open) ui.backupPath.value = path;
    } catch (error) {
      ui.settingsFeedback.textContent = error.message;
    } finally {
      settingsPending = false;
      updateControls();
    }
  });
  ui.connectionForm.addEventListener("submit", async event => {
    event.preventDefault();
    if (ui.connectionSave.disabled) return;
    const request = Number(ui.requestCap.value);
    const session = Number(ui.sessionCap.value);
    if (![request, session].every(cap => Number.isSafeInteger(cap) && cap >= 0)) {
      ui.settingsFeedback.textContent = t("error.invalid_anlas_limits");
      return;
    }
    const currentRequest = appConfig.request_anlas_cap;
    const currentSession = appConfig.session_anlas_cap;
    const increased = request > currentRequest || session > currentSession;
    if (increased && !window.confirm(t("settings.confirm_anlas_increase", {
      currentRequest, currentSession, request, session,
    }))) return;
    const args = { eagle_url: ui.settingsEagleUrl.value.trim() };
    if (request !== currentRequest || session !== currentSession) {
      args.anlas_limits = { request, session };
      args.confirm_anlas_increase = increased;
    }
    settingsPending = true;
    updateControls();
    try {
      mergeSafety(await eirIpc.invoke("update_nai_settings", args));
      fillConnectionSettings();
      ui.settingsFeedback.textContent = t(appConfig?.eagle_url_restart_required ? "settings.restart" : "settings.saved");
      scheduleEstimate();
    } catch (error) {
      ui.settingsFeedback.textContent = error.message;
    } finally {
      settingsPending = false;
      updateControls();
    }
  });
  ui.backupForm.addEventListener("submit", event => {
    event.preventDefault();
    const backup_dir = ui.backupPath.value.trim();
    if (ui.backupSave.disabled || !backup_dir) return;
    return saveConfig("set_backup_dir", { backup_dir });
  });
  ui.settingsTest.addEventListener("click", async () => {
    if (ui.settingsTest.disabled) return;
    ui.settingsFeedback.textContent = "";
    await refreshStatus();
    scheduleEstimate();
    if (status?.nai_configured) ui.settingsFeedback.textContent = t("settings.connected");
  });
}

function bindExitProtection() {
  eirIpc.onCloseRequested(event => {
    if (busy || generationActive || settingsPending) {
      event.preventDefault();
      reportError(new Error(t("window.busy")));
      return;
    }
    if (!confirmDiscard("discard.close")) {
      event.preventDefault();
      return;
    }
    leaving = true;
    releaseThumbnails();
    releaseResultUrls();
  }).catch(error => reportError(new Error(error.message || t("window.guard_error"))));
  window.addEventListener("beforeunload", event => {
    if (leaving || !(busy || generationActive || settingsPending || gesture || unsavedWork().length)) return;
    event.preventDefault();
    event.returnValue = "";
  });
  window.addEventListener("pagehide", () => {
    leaving = true;
    releaseThumbnails();
    releaseResultUrls();
  });
}

bindSettings();
bindExitProtection();
const startup = eirI18n.initialize().then(() => {
  ui.language.replaceChildren(...eirI18n.languages.map(({ id, name }) => new Option(name, id)));
  ui.language.value = eirI18n.language;
}).catch(error => {
  console.error(error);
}).finally(() => {
  updateControls();
  loadFolders();
  loadConfig();
  refreshStatus();
});
