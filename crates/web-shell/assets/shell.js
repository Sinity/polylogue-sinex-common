// typescript/core.ts
var LatestRequest = class {
  current = /* @__PURE__ */ new Map();
  generation = 0;
  async run(key, read, apply) {
    this.current.get(key)?.controller.abort();
    const request = { controller: new AbortController(), generation: ++this.generation };
    this.current.set(key, request);
    try {
      const value = await read(request.controller.signal);
      if (request.controller.signal.aborted || this.current.get(key) !== request) return false;
      apply(value);
      return true;
    } catch (error) {
      if (request.controller.signal.aborted) return false;
      throw error;
    } finally {
      if (this.current.get(key) === request) this.current.delete(key);
    }
  }
  abortAll() {
    for (const request of this.current.values()) request.controller.abort();
    this.current.clear();
  }
};
function matchScore(query, label) {
  const needle = Array.from(query.toLowerCase());
  const haystack = Array.from(label.toLowerCase());
  let next = 0, score = 0, previous = -2;
  for (const character of needle) {
    let found = -1;
    for (let index = next; index < haystack.length; index++) {
      if (haystack[index] === character) {
        found = index;
        break;
      }
    }
    if (found < 0) return null;
    score += found === previous + 1 ? 8 : 1;
    if (found === 0 || /[ \t\n\r\v\f_/-]/u.test(haystack[found - 1] ?? "")) score += 4;
    previous = found;
    next = found + 1;
  }
  return score - (haystack.length - needle.length) / 1e3;
}
function sameOrigin(value, base) {
  const url2 = new URL(value, base);
  if (url2.origin !== new URL(base).origin || !["http:", "https:"].includes(url2.protocol)) throw new Error("Completion URL must be on this origin");
  return url2;
}
async function copyText(text, clipboard) {
  try {
    if (!clipboard) return { copied: false, characters: Array.from(text).length };
    await clipboard.writeText(text);
    return { copied: true, characters: Array.from(text).length };
  } catch {
    return { copied: false, characters: Array.from(text).length };
  }
}

// typescript/types.ts
var SHARED_KEYS = [{ "key": "/", "prefix": null, "ctrl": false, "action": "focus_query", "picker": null, "label": "Focus query" }, { "key": ":", "prefix": null, "ctrl": false, "action": "palette", "picker": null, "label": "Actions palette" }, { "key": "k", "prefix": null, "ctrl": true, "action": "palette", "picker": null, "label": "Actions palette" }, { "key": "?", "prefix": null, "ctrl": false, "action": "help", "picker": null, "label": "Key help" }, { "key": "g", "prefix": null, "ctrl": false, "action": "go_prefix", "picker": null, "label": "Go to section (then a letter)" }, { "key": "n", "prefix": "g", "ctrl": false, "action": "go_notices", "picker": null, "label": "Go to notices" }, { "key": "o", "prefix": "g", "ctrl": false, "action": "go_counterpart", "picker": null, "label": "Go to this view in the other product" }, { "key": "j", "prefix": null, "ctrl": false, "action": "next", "picker": "Ctrl-j", "label": "Next item" }, { "key": "ArrowDown", "prefix": null, "ctrl": false, "action": "next", "picker": "ArrowDown", "label": "Next item" }, { "key": "k", "prefix": null, "ctrl": false, "action": "previous", "picker": "Ctrl-k", "label": "Previous item" }, { "key": "ArrowUp", "prefix": null, "ctrl": false, "action": "previous", "picker": "ArrowUp", "label": "Previous item" }, { "key": "g", "prefix": "g", "ctrl": false, "action": "first", "picker": null, "label": "First item" }, { "key": "G", "prefix": null, "ctrl": false, "action": "last", "picker": "Ctrl-Shift-g", "label": "Last item" }, { "key": "Enter", "prefix": null, "ctrl": false, "action": "open", "picker": "Enter", "label": "Open focused item" }, { "key": "x", "prefix": null, "ctrl": false, "action": "toggle_selection", "picker": "Ctrl-x", "label": "Toggle selection" }, { "key": "*", "prefix": null, "ctrl": false, "action": "select_visible", "picker": null, "label": "Select visible items" }, { "key": "y", "prefix": null, "ctrl": false, "action": "copy_menu", "picker": "Ctrl-y", "label": "Copy menu" }, { "key": "Y", "prefix": null, "ctrl": false, "action": "copy_default", "picker": "Ctrl-Shift-y", "label": "Copy default form" }, { "key": "c", "prefix": "y", "ctrl": false, "action": "copy_command", "picker": null, "label": "Copy CLI command" }, { "key": "n", "prefix": null, "ctrl": false, "action": "next_match", "picker": "Ctrl-n", "label": "Next find match" }, { "key": "N", "prefix": null, "ctrl": false, "action": "previous_match", "picker": "Ctrl-Shift-n", "label": "Previous find match" }, { "key": "Escape", "prefix": null, "ctrl": false, "action": "close", "picker": "Escape", "label": "Close and clear selection" }];

// typescript/shell.ts
var requests = new LatestRequest();
function status(message) {
  const line = document.getElementById("shell-status");
  if (line) line.textContent = message;
}
function report(error) {
  status(error instanceof Error ? error.message : String(error));
}
function url(value) {
  return sameOrigin(value, location.href);
}
function one(selector, root = document) {
  return root.querySelector(selector);
}
function all(selector, root = document) {
  return Array.from(root.querySelectorAll(selector));
}
function target(event) {
  return event.target instanceof Element ? event.target.closest("*") : null;
}
function dialog(id) {
  return document.getElementById(id);
}
function openDialog(id) {
  const element = dialog(id);
  if (element && !element.open) element.showModal();
}
function selectedText() {
  return Boolean(document.getSelection()?.toString());
}
function rows(root = document) {
  return all("[data-row]", root).filter((row) => !row.hidden);
}
function focusedRow() {
  return document.activeElement?.closest("[data-row]") ?? null;
}
function focusRow(index, candidates = rows()) {
  const row = candidates[Math.max(0, Math.min(index, candidates.length - 1))];
  if (!row) return;
  if (!row.hasAttribute("tabindex")) row.tabIndex = -1;
  row.focus({ preventScroll: true });
  row.scrollIntoView({ block: "nearest" });
}
function toggleRow(row) {
  if (row) row.setAttribute("aria-selected", row.getAttribute("aria-selected") === "true" ? "false" : "true");
}
function openRow() {
  const row = focusedRow();
  one("a[data-open], a", row ?? document)?.click();
}
var copySource = null;
async function copyTarget(source, formIndex) {
  const value = JSON.parse(source.dataset.copy ?? "null");
  const form = value?.forms[formIndex];
  if (!value || !form) return;
  const result = await copyText(form.text, navigator.clipboard);
  const feedback = one("[data-copy-feedback]", source) ?? source;
  source.querySelector(".copy-fallback")?.remove();
  if (result.copied) feedback.textContent = `${value.label} as ${form.label} copied \xB7 ${result.characters.toLocaleString()} characters`;
  else {
    feedback.textContent = "Clipboard unavailable. Select and copy the text below.";
    const box = document.createElement("textarea");
    box.className = "copy-fallback";
    box.readOnly = true;
    box.value = form.text;
    box.setAttribute("aria-label", `${value.label} as ${form.label}`);
    source.append(box);
    box.focus();
    box.select();
  }
}
function copyMenu(source) {
  copySource = source;
  const value = JSON.parse(source.dataset.copy ?? "null");
  const forms = one("[data-copy-forms]");
  if (!forms || !value) return;
  forms.replaceChildren();
  value.forms.forEach((form, index) => {
    const button = document.createElement("button");
    button.type = "button";
    button.textContent = form.label;
    button.addEventListener("click", () => {
      dialog("copy-menu")?.close();
      if (copySource) void copyTarget(copySource, index).catch(report);
    });
    forms.append(button);
  });
  openDialog("copy-menu");
}
function currentCopy() {
  return focusedRow()?.closest("[data-copy]") ?? one("[data-copy]", focusedRow() ?? document);
}
function toggleHelp() {
  const help = one("#key-help");
  if (!help) return;
  help.open = !help.open;
  if (help.open) help.querySelector("summary")?.focus();
}
function copyCommand() {
  dialog("copy-menu")?.close();
  const source = document.getElementById("page-command")?.closest("[data-copy]");
  if (source) void copyTarget(source, 0).catch(report);
}
function paletteFilter() {
  const query = one("#palette-query")?.value ?? "";
  for (const item of all("[data-palette-navigation]", dialog("palette") ?? document)) item.hidden = matchScore(query, item.textContent ?? "") === null;
}
var prefix = "";
var prefixExpires = 0;
function resolveKey(key, ctrl, prefix2 = "") {
  return SHARED_KEYS.find((binding) => binding.key === key && binding.ctrl === ctrl && (binding.prefix ?? "") === prefix2)?.action ?? null;
}
function keydown(event) {
  const element = target(event);
  if (event.isComposing || event.altKey || event.metaKey) return;
  if (resolveKey(event.key, event.ctrlKey) === "close") {
    const activeDialog = element?.closest("dialog");
    activeDialog?.close();
    const disclosure = element?.closest("details");
    if (disclosure) {
      disclosure.open = false;
      one("summary", disclosure)?.focus();
    }
    for (const row of all('[aria-selected="true"]')) row.setAttribute("aria-selected", "false");
    prefix = "";
    return;
  }
  const directAction = resolveKey(event.key, event.ctrlKey);
  if (element?.id === "palette-query" && event.key.length > 1 && (directAction === "open" || directAction === "next")) {
    const item = all("[data-palette-navigation]", dialog("palette") ?? document).find((item2) => !item2.hidden);
    if (item) {
      event.preventDefault();
      if (directAction === "open") item.click();
      else item.focus();
    }
    return;
  }
  if (element?.closest("input,textarea,select,[contenteditable]:not([contenteditable=false])") || selectedText()) return;
  if (event.ctrlKey && directAction === "palette") {
    event.preventDefault();
    openDialog("palette");
    return;
  }
  if (event.ctrlKey) return;
  if (one("[data-shortcuts]")?.checked === false && event.key.length === 1) return;
  if (Date.now() > prefixExpires) prefix = "";
  const wasPrefix = prefix;
  prefix = "";
  const sequence = wasPrefix ? resolveKey(event.key, event.ctrlKey, wasPrefix) : null;
  const keyAction = sequence ?? directAction;
  if (resolveKey(wasPrefix, false) === "go_prefix" && sequence === null) {
    const link = all("[data-go]").find((link2) => link2.dataset.go === event.key);
    if (link) {
      event.preventDefault();
      link.click();
      return;
    }
  }
  const palette = element?.closest("#palette");
  const candidates = palette ? all("[data-palette-navigation]", palette).filter((item) => !item.hidden) : rows();
  const index = candidates.indexOf(palette ? document.activeElement : focusedRow());
  switch (keyAction) {
    case "focus_query":
      event.preventDefault();
      one("[data-query]")?.focus();
      break;
    case "palette":
      event.preventDefault();
      openDialog("palette");
      break;
    case "help":
      event.preventDefault();
      toggleHelp();
      break;
    case "go_prefix":
      prefix = event.key;
      prefixExpires = Date.now() + 1e3;
      break;
    case "go_notices": {
      event.preventDefault();
      const notices = one("[data-notices]");
      if (notices) notices.click();
      else status("This view has no notices list.");
      break;
    }
    case "go_counterpart": {
      event.preventDefault();
      const counterpart = one("[data-counterpart]");
      if (counterpart?.getAttribute("href")) counterpart.click();
      else status(counterpart?.dataset.reason ?? "No other product is configured.");
      break;
    }
    case "next":
    case "previous": {
      event.preventDefault();
      const direction = keyAction === "next" ? 1 : -1;
      focusRow(direction > 0 ? index + 1 : index < 0 ? candidates.length - 1 : index - 1, candidates);
      break;
    }
    case "first":
      event.preventDefault();
      focusRow(0, candidates);
      break;
    case "last":
      event.preventDefault();
      focusRow(candidates.length - 1, candidates);
      break;
    case "copy_command":
      event.preventDefault();
      copyCommand();
      break;
    case "open": {
      const row = focusedRow();
      if (row && element === row) {
        event.preventDefault();
        openRow();
      }
      break;
    }
    case "toggle_selection":
      event.preventDefault();
      toggleRow(focusedRow());
      break;
    case "select_visible":
      event.preventDefault();
      candidates.filter((row) => {
        const rect = row.getBoundingClientRect();
        return rect.bottom > 0 && rect.top < innerHeight;
      }).forEach((row) => row.setAttribute("aria-selected", "true"));
      break;
    case "copy_menu": {
      event.preventDefault();
      prefix = event.key;
      prefixExpires = Date.now() + 1e3;
      const source = currentCopy();
      if (source) copyMenu(source);
      break;
    }
    case "copy_default": {
      event.preventDefault();
      const source = currentCopy();
      if (source) void copyTarget(source, 0).catch(report);
      break;
    }
    case "next_match":
    case "previous_match": {
      event.preventDefault();
      const matches = all("[data-find-match]");
      const index2 = matches.findIndex((item) => item === document.activeElement);
      focusRow((index2 + (keyAction === "next_match" ? 1 : -1) + matches.length) % matches.length, matches);
      break;
    }
  }
}
function defineElements() {
  const define = (name, constructor) => {
    if (!customElements.get(name)) customElements.define(name, constructor);
  };
  define("shell-copy", class extends HTMLElement {
    started = false;
    connectedCallback() {
      if (this.started) return;
      this.started = true;
      one("[data-copy-menu]", this)?.addEventListener("click", (event) => {
        event.preventDefault();
        try {
          copyMenu(this);
        } catch (error) {
          report(error);
        }
      });
    }
  });
}
var SHORTCUTS_KEY = "web-shell:shortcuts";
function safeStorage() {
  try {
    return localStorage;
  } catch {
    return null;
  }
}
function restoreShortcuts(checkbox, storage) {
  let stored = null;
  try {
    stored = storage?.getItem(SHORTCUTS_KEY) ?? null;
  } catch {
    stored = null;
  }
  if (stored === "true" || stored === "false") checkbox.checked = stored === "true";
  document.body.dataset.shortcuts = String(checkbox.checked);
}
function rememberShortcuts(checkbox, storage) {
  document.body.dataset.shortcuts = String(checkbox.checked);
  try {
    storage?.setItem(SHORTCUTS_KEY, String(checkbox.checked));
  } catch {
  }
}
function boot() {
  document.addEventListener("keydown", keydown);
  document.addEventListener("click", (event) => {
    const element = target(event);
    if (element?.closest("[data-open-palette]")) openDialog("palette");
    if (element?.closest("[data-open-help]")) toggleHelp();
    if (element?.closest("[data-close-dialog]")) element.closest("dialog")?.close();
  });
  one("#palette-query")?.addEventListener("input", paletteFilter);
  const query = one("[data-query]");
  query?.addEventListener("input", () => {
    if (!query.dataset.completion) return;
    const address = url(query.dataset.completion);
    address.searchParams.set("q", query.value);
    address.searchParams.set("position", String(query.selectionStart ?? query.value.length));
    void requests.run("completion", async (signal) => {
      const response = await fetch(address, { signal, credentials: "same-origin" });
      if (!response.ok) throw new Error(`Completion unavailable (${response.status})`);
      return await response.json();
    }, (completions) => {
      const list = one("#query-completions");
      list?.replaceChildren(...completions.map((completion) => {
        const option = document.createElement("option");
        option.value = completion.value;
        option.label = completion.label;
        return option;
      }));
    }).catch(report);
  });
  const shortcuts = one("[data-shortcuts]");
  if (shortcuts) {
    restoreShortcuts(shortcuts, safeStorage());
    shortcuts.addEventListener("change", () => rememberShortcuts(shortcuts, safeStorage()));
  }
  const narrow = matchMedia("(max-width: 899px)");
  const rails = () => all(".rail").forEach((rail) => {
    rail.open = !narrow.matches;
  });
  rails();
  narrow.addEventListener("change", rails);
  document.addEventListener("visibilitychange", () => {
    if (document.hidden) requests.abortAll();
  });
  window.addEventListener("pagehide", () => requests.abortAll());
  defineElements();
}
if (typeof document !== "undefined") {
  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", boot, { once: true });
  else boot();
}
export {
  copyTarget,
  keydown,
  openDialog,
  rememberShortcuts,
  resolveKey,
  restoreShortcuts
};
