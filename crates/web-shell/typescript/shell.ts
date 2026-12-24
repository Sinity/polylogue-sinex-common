import { LatestRequest, matchScore, sameOrigin, copyText } from "./core";
import { SHARED_KEYS } from "./types";
import type { Completion, CopyTarget, KeyAction } from "./types";

const requests = new LatestRequest();
function status(message: string): void { const line = document.getElementById("shell-status"); if (line) line.textContent = message; }
function report(error: unknown): void { status(error instanceof Error ? error.message : String(error)); }
function url(value: string): URL { return sameOrigin(value, location.href); }
function one<T extends Element = HTMLElement>(selector: string, root: ParentNode = document): T | null { return root.querySelector<T>(selector); }
function all<T extends Element = HTMLElement>(selector: string, root: ParentNode = document): T[] { return Array.from(root.querySelectorAll<T>(selector)); }
function target(event: Event): HTMLElement | null { return event.target instanceof Element ? event.target.closest<HTMLElement>("*") : null; }
function dialog(id: string): HTMLDialogElement | null { return document.getElementById(id) as HTMLDialogElement | null; }
export function openDialog(id: string): void {
  const element = dialog(id);
  if (element && !element.open) element.showModal();
}
function selectedText(): boolean { return Boolean(document.getSelection()?.toString()); }
function rows(root: ParentNode = document): HTMLElement[] { return all<HTMLElement>("[data-row]", root).filter(row => !row.hidden); }
function focusedRow(): HTMLElement | null { return document.activeElement?.closest<HTMLElement>("[data-row]") ?? null; }
function focusRow(index: number, candidates = rows()): void {
  const row = candidates[Math.max(0, Math.min(index, candidates.length - 1))];
  if (!row) return;
  if (!row.hasAttribute("tabindex")) row.tabIndex = -1;
  row.focus({ preventScroll: true }); row.scrollIntoView({ block: "nearest" });
}
function toggleRow(row: HTMLElement | null): void { if (row) row.setAttribute("aria-selected", row.getAttribute("aria-selected") === "true" ? "false" : "true"); }
function openRow(): void { const row = focusedRow(); one<HTMLAnchorElement>("a[data-open], a", row ?? document)?.click(); }

let copySource: HTMLElement | null = null;
export async function copyTarget(source: HTMLElement, formIndex: number): Promise<void> {
  const value = JSON.parse(source.dataset.copy ?? "null") as CopyTarget | null;
  const form = value?.forms[formIndex]; if (!value || !form) return;
  const result = await copyText(form.text, navigator.clipboard);
  const feedback = one<HTMLElement>("[data-copy-feedback]", source) ?? source;
  source.querySelector(".copy-fallback")?.remove();
  if (result.copied) feedback.textContent = `${value.label} as ${form.label} copied · ${result.characters.toLocaleString()} characters`;
  else {
    feedback.textContent = "Clipboard unavailable. Select and copy the text below.";
    const box = document.createElement("textarea"); box.className = "copy-fallback"; box.readOnly = true; box.value = form.text;
    box.setAttribute("aria-label", `${value.label} as ${form.label}`); source.append(box); box.focus(); box.select();
  }
}
function copyMenu(source: HTMLElement): void {
  copySource = source;
  const value = JSON.parse(source.dataset.copy ?? "null") as CopyTarget | null;
  const forms = one<HTMLElement>("[data-copy-forms]"); if (!forms || !value) return;
  forms.replaceChildren();
  value.forms.forEach((form, index) => {
    const button = document.createElement("button"); button.type = "button"; button.textContent = form.label;
    button.addEventListener("click", () => { dialog("copy-menu")?.close(); if (copySource) void copyTarget(copySource, index).catch(report); }); forms.append(button);
  });
  openDialog("copy-menu");
}
function currentCopy(): HTMLElement | null { return focusedRow()?.closest<HTMLElement>("[data-copy]") ?? one<HTMLElement>("[data-copy]", focusedRow() ?? document); }
// Opening the key help moves focus into it, so it is read where it opens and Esc or `?` closes it from there.
function toggleHelp(): void { const help = one<HTMLDetailsElement>("#key-help"); if (!help) return; help.open = !help.open; if (help.open) help.querySelector<HTMLElement>("summary")?.focus(); }
function copyCommand(): void { dialog("copy-menu")?.close(); const source = document.getElementById("page-command")?.closest<HTMLElement>("[data-copy]"); if (source) void copyTarget(source, 0).catch(report); }
function paletteFilter(): void {
  const query = one<HTMLInputElement>("#palette-query")?.value ?? "";
  for (const item of all<HTMLElement>("[data-palette-navigation]", dialog("palette") ?? document)) item.hidden = matchScore(query, item.textContent ?? "") === null;
}

let prefix = "";
let prefixExpires = 0;
export function resolveKey(key: string, ctrl: boolean, prefix: string = ""): KeyAction | null {
  return SHARED_KEYS.find(binding => binding.key === key && binding.ctrl === ctrl && (binding.prefix ?? "") === prefix)?.action ?? null;
}
export function keydown(event: KeyboardEvent): void {
  const element = target(event);
  if (event.isComposing || event.altKey || event.metaKey) return;
  if (resolveKey(event.key, event.ctrlKey) === "close") {
    const activeDialog = element?.closest<HTMLDialogElement>("dialog"); activeDialog?.close();
    const disclosure = element?.closest<HTMLDetailsElement>("details"); if (disclosure) { disclosure.open = false; one<HTMLElement>("summary", disclosure)?.focus(); }
    for (const row of all<HTMLElement>('[aria-selected="true"]')) row.setAttribute("aria-selected", "false");
    prefix = ""; return;
  }
  const directAction = resolveKey(event.key, event.ctrlKey);
  // In the query field only named keys (Enter, ArrowDown) navigate; letters type.
  if (element?.id === "palette-query" && event.key.length > 1 && (directAction === "open" || directAction === "next")) {
    const item = all<HTMLElement>("[data-palette-navigation]", dialog("palette") ?? document).find(item => !item.hidden);
    if (item) { event.preventDefault(); if (directAction === "open") item.click(); else item.focus(); } return;
  }
  if (element?.closest("input,textarea,select,[contenteditable]:not([contenteditable=false])") || selectedText()) return;
  if (event.ctrlKey && directAction === "palette") { event.preventDefault(); openDialog("palette"); return; }
  if (event.ctrlKey) return;
  if (one<HTMLInputElement>("[data-shortcuts]")?.checked === false && event.key.length === 1) return;
  if (Date.now() > prefixExpires) prefix = "";
  const wasPrefix = prefix; prefix = "";
  // A shared sequence (`g g`, `g n`, `g o`, `y c`) comes before a product's navigation letter.
  const sequence = wasPrefix ? resolveKey(event.key, event.ctrlKey, wasPrefix) : null;
  const keyAction = sequence ?? directAction;
  if (resolveKey(wasPrefix, false) === "go_prefix" && sequence === null) {
    const link = all<HTMLAnchorElement>("[data-go]").find(link => link.dataset.go === event.key);
    if (link) { event.preventDefault(); link.click(); return; }
  }
  const palette = element?.closest<HTMLDialogElement>("#palette");
  const candidates = palette ? all<HTMLElement>("[data-palette-navigation]", palette).filter(item => !item.hidden) : rows();
  const index = candidates.indexOf((palette ? document.activeElement : focusedRow()) as HTMLElement);
  switch (keyAction) {
    case "focus_query": event.preventDefault(); one<HTMLInputElement>("[data-query]")?.focus(); break;
    case "palette": event.preventDefault(); openDialog("palette"); break;
    case "help": event.preventDefault(); toggleHelp(); break;
    case "go_prefix": prefix = event.key; prefixExpires = Date.now() + 1000; break;
    case "go_notices": {
      event.preventDefault();
      const notices = one<HTMLAnchorElement>("[data-notices]");
      if (notices) notices.click(); else status("This view has no notices list.");
      break;
    }
    case "go_counterpart": {
      event.preventDefault();
      const counterpart = one<HTMLElement>("[data-counterpart]");
      if (counterpart?.getAttribute("href")) counterpart.click();
      else status(counterpart?.dataset.reason ?? "No other product is configured.");
      break;
    }
    case "next": case "previous": {
      event.preventDefault();
      const direction = keyAction === "next" ? 1 : -1;
      focusRow(direction > 0 ? index + 1 : index < 0 ? candidates.length - 1 : index - 1, candidates);
      break;
    }
    case "first": event.preventDefault(); focusRow(0, candidates); break;
    case "last": event.preventDefault(); focusRow(candidates.length - 1, candidates); break;
    case "copy_command": event.preventDefault(); copyCommand(); break;
    case "open": {
      const row = focusedRow();
      if (row && element === row) { event.preventDefault(); openRow(); }
      break;
    }
    case "toggle_selection": event.preventDefault(); toggleRow(focusedRow()); break;
    case "select_visible": event.preventDefault(); candidates.filter(row => { const rect = row.getBoundingClientRect(); return rect.bottom > 0 && rect.top < innerHeight; }).forEach(row => row.setAttribute("aria-selected", "true")); break;
    case "copy_menu": { event.preventDefault(); prefix = event.key; prefixExpires = Date.now() + 1000; const source = currentCopy(); if (source) copyMenu(source); break; }
    case "copy_default": { event.preventDefault(); const source = currentCopy(); if (source) void copyTarget(source, 0).catch(report); break; }
    case "next_match": case "previous_match": { event.preventDefault(); const matches = all<HTMLElement>("[data-find-match]"); const index = matches.findIndex(item => item === document.activeElement); focusRow((index + (keyAction === "next_match" ? 1 : -1) + matches.length) % matches.length, matches); break; }
  }
}

function defineElements(): void {
  const define = (name: string, constructor: CustomElementConstructor) => { if (!customElements.get(name)) customElements.define(name, constructor); };
  define("shell-copy", class extends HTMLElement {
    private started = false;
    connectedCallback(): void {
      if (this.started) return; this.started = true;
      one<HTMLButtonElement>("[data-copy-menu]", this)?.addEventListener("click", event => { event.preventDefault(); try { copyMenu(this); } catch (error) { report(error); } });
    }
  });
}

const SHORTCUTS_KEY = "web-shell:shortcuts";
type PreferenceStorage = Pick<Storage, "getItem" | "setItem">;
function safeStorage(): PreferenceStorage | null { try { return localStorage; } catch { return null; } }
/** The viewer's choice about single-character shortcuts, kept in this
 * browser across pages; without storage the page's own setting applies. */
export function restoreShortcuts(checkbox: HTMLInputElement, storage: PreferenceStorage | null): void {
  let stored: string | null = null;
  try { stored = storage?.getItem(SHORTCUTS_KEY) ?? null; } catch { stored = null; }
  if (stored === "true" || stored === "false") checkbox.checked = stored === "true";
  document.body.dataset.shortcuts = String(checkbox.checked);
}
export function rememberShortcuts(checkbox: HTMLInputElement, storage: PreferenceStorage | null): void {
  document.body.dataset.shortcuts = String(checkbox.checked);
  try { storage?.setItem(SHORTCUTS_KEY, String(checkbox.checked)); } catch { /* The choice still holds for this page. */ }
}

function boot(): void {
  document.addEventListener("keydown", keydown);
  document.addEventListener("click", event => {
    const element = target(event);
    if (element?.closest("[data-open-palette]")) openDialog("palette");
    if (element?.closest("[data-open-help]")) toggleHelp();
    if (element?.closest("[data-close-dialog]")) element.closest<HTMLDialogElement>("dialog")?.close();
  });
  one<HTMLInputElement>("#palette-query")?.addEventListener("input", paletteFilter);
  const query = one<HTMLInputElement>("[data-query]");
  query?.addEventListener("input", () => {
    if (!query.dataset.completion) return;
    const address = url(query.dataset.completion); address.searchParams.set("q", query.value); address.searchParams.set("position", String(query.selectionStart ?? query.value.length));
    void requests.run("completion", async signal => {
      const response = await fetch(address, { signal, credentials: "same-origin" });
      if (!response.ok) throw new Error(`Completion unavailable (${response.status})`);
      return await response.json() as Completion[];
    }, completions => {
      const list = one<HTMLDataListElement>("#query-completions");
      list?.replaceChildren(...completions.map(completion => { const option = document.createElement("option"); option.value = completion.value; option.label = completion.label; return option; }));
    }).catch(report);
  });
  const shortcuts = one<HTMLInputElement>("[data-shortcuts]");
  if (shortcuts) {
    restoreShortcuts(shortcuts, safeStorage());
    shortcuts.addEventListener("change", () => rememberShortcuts(shortcuts, safeStorage()));
  }
  const narrow = matchMedia("(max-width: 899px)");
  const rails = () => all<HTMLDetailsElement>(".rail").forEach(rail => { rail.open = !narrow.matches; });
  rails(); narrow.addEventListener("change", rails);
  document.addEventListener("visibilitychange", () => { if (document.hidden) requests.abortAll(); });
  window.addEventListener("pagehide", () => requests.abortAll());
  defineElements();
}
if (typeof document !== "undefined") {
  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", boot, { once: true }); else boot();
}
