"use strict";

const eirIpc = (() => {
  function message({ status, code }, baseCandidate = false) {
    if (code === "candidate_expired" || status === 410) {
      return t(baseCandidate ? "error.expired_base" : "error.candidate_expired");
    }
    for (const key of [code && "error." + code, status && "error.status_" + status]) {
      if (key && t(key) !== key) return t(key);
    }
    return t("error.communication");
  }

  async function invoke(command, args) {
    try {
      return await window.__TAURI__.core.invoke(command, args === undefined ? {} : { args });
    } catch (failure) {
      const { status, code } = failure ?? {};
      throw Object.assign(new Error(message({ status, code }, !!args?.base_candidate_id)), { status, code });
    }
  }

  async function image(command, args) {
    const data = await invoke(command, args);
    if (!(data instanceof ArrayBuffer)) throw new Error(t("error.image_data"));
    const prefix = new Uint8Array(data, 0, Math.min(12, data.byteLength));
    let type = "";
    if (prefix[0] === 0x89 && prefix[1] === 0x50 && prefix[2] === 0x4e && prefix[3] === 0x47) {
      type = "image/png";
    } else if (prefix[0] === 0xff && prefix[1] === 0xd8) {
      type = "image/jpeg";
    } else if (String.fromCharCode(...prefix.slice(0, 4)) === "RIFF" &&
               String.fromCharCode(...prefix.slice(8, 12)) === "WEBP") {
      type = "image/webp";
    }
    return new Blob([data], { type });
  }

  return {
    invoke,
    message,
    itemImage: (key, thumb = false) => image("get_item_image", { ...key, thumb }),
    candidateImage: candidate_id => image("get_candidate_image", { candidate_id }),
    async onCloseRequested(handler) {
      return window.__TAURI__.window.getCurrentWindow().onCloseRequested(handler);
    },
  };
})();
