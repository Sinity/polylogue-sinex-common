import { LatestRequest, shouldHold, nearEnd, matchScore, pointerRange, sameOrigin, copyText, windowTrim } from "./core";
import { SHARED_KEYS } from "./types";
import type { Action, Completion, CopyTarget, FragmentUpdate, KeyAction } from "./types";

const requests = new LatestRequest();
function status(message: string): void { const line = document.getElementById("shell-status"); if (line) line.textContent = message; }
function report(error: unknown): void { status(error instanceof Error ? error.message : String(error)); }
function url(value: string): URL { return sameOrigin(value, location.href); }
function one<T extends Element = HTMLElement>(selector: string, root: ParentNode = document): T | null { return root.querySelector<T>(selector); }
function all<T extends Element = HTMLElement>(selector: string, root: ParentNode = document): T[] { return Array.from(root.querySelectorAll<T>(selector)); }
function target(event: Event): HTMLElement | null { return event.target instanceof Element ? event.target.closest<HTMLElement>("*") : null; }
function dialog(id: string): HTMLDialogElement | null { return document.getElementById(id) as HTMLDialogElement | null; }
function activeContent(fragment: ParentNode): boolean { return Boolean(fragment.querySelector("script,style,[style],iframe,object,embed")); }
let lastFocusedRow: HTMLElement | null = null;
let heldRow: HTMLElement | null = null;
export function openDialog(id: string): void {
  const element = dialog(id);
  if (!element || element.open) return;
  heldRow = focusedRow() ?? lastFocusedRow;
  element.addEventListener("close", () => { heldRow = null; requests.cancel("palette"); }, { once: true });
  // Actions fetched for an earlier selection carry that selection's request;
  // none stays available until this selection's actions arrive.
  const route = id === "palette" ? actionsRoute() : undefined;
  if (route) one<HTMLElement>("[data-palette-actions]")?.replaceChildren();
  element.showModal();
  if (route) void refreshActions(route).catch(report);
}
function actionsRoute(): string | undefined { return heldRow?.dataset.actionsRoute ?? document.body.dataset.actionsRoute; }
async function refreshActions(route: string): Promise<void> {
  const references = all<HTMLElement>('[data-row][aria-selected="true"]').map(row => row.dataset.reference ?? row.id);
  if (!references.length && heldRow) references.push(heldRow.dataset.reference ?? heldRow.id);
  const address = url(route); address.searchParams.set("references", JSON.stringify(references));
  await requests.run("palette", async signal => {
    const response = await fetch(address, { signal, credentials: "same-origin", headers: { Accept: "text/html" } });
    if (!response.ok) throw new Error(`Actions unavailable (${response.status})`);
    return response.text();
  }, html => {
    const container = one<HTMLElement>("[data-palette-actions]");
    const template = document.createElement("template"); template.innerHTML = html;
    if (activeContent(template.content)) throw new Error("Actions contain unsupported active content");
    container?.replaceChildren(template.content); paletteFilter();
  });
}
function selectedText(): boolean { return Boolean(document.getSelection()?.toString()); }
export function protectedTarget(element: HTMLElement): boolean {
  const active = document.activeElement;
  return Boolean(heldRow && (element === heldRow || element.contains(heldRow))) || (active !== document.body && active !== element && Boolean(active && element.contains(active))) || active === element ||
    element.getAttribute("aria-selected") === "true" || Boolean(one('[aria-selected="true"]', element)) ||
    Boolean(selectedText() && document.getSelection()?.containsNode(element, true));
}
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

/** A pending update belongs to a target and never replaces a focused/selected tree. */
export class FragmentController {
  private pending = new Map<string, FragmentUpdate[]>();
  private revisions = new Map<string, number>();
  private resolving = new Map<string, Promise<void>>();
  constructor(private readonly doc: Document = document) {}
  receive(update: FragmentUpdate): Promise<void> {
    const element = this.doc.getElementById(update.target);
    if (!(element instanceof HTMLElement)) return Promise.resolve();
    let revision = this.revisions.get(update.target) ?? 0;
    if (update.kind !== "append") {
      // A later full snapshot includes preceding events for this target. It can
      // supersede an older snapshot, while appends after it must wait for it.
      this.revisions.set(update.target, ++revision);
      requests.cancel(`fragment:${update.target}`);
      this.resolving.delete(update.target);
    }
    const preceding = this.resolving.get(update.target);
    if (update.kind === "ref" || preceding) {
      const currentRevision = revision;
      const current = () => (this.revisions.get(update.target) ?? 0) === currentRevision;
      const work = (preceding ?? Promise.resolve()).then(async () => {
        if (!current()) return;
        if (update.kind === "ref") {
          const applied = await requests.run(`fragment:${update.target}`, async signal => {
            const response = await fetch(url(update.url), { signal, credentials: "same-origin", headers: { Accept: "text/html" } });
            if (!response.ok) throw new Error(`Fragment unavailable (${response.status})`);
            return response.text();
          }, html => { if (current()) this.rendered(element, { kind: "replace", target: update.target, html }); });
          if (!applied && current()) throw new Error("Fragment request interrupted. Reload the view.");
        } else this.rendered(element, update);
      }).catch(error => { if (current()) throw error; });
      const finished = work.finally(() => {
        if (this.resolving.get(update.target) === finished) this.resolving.delete(update.target);
      });
      this.resolving.set(update.target, finished);
      return finished;
    }
    this.rendered(element, update);
    return Promise.resolve();
  }
  private rendered(element: HTMLElement, update: Exclude<FragmentUpdate, { kind: "ref" }>): void {
    const reader = element.closest<HTMLElement>("[data-follow]") ?? element;
    const state = { following: reader.dataset.follow === "true", atEnd: nearEnd(reader.scrollTop, reader.clientHeight, reader.scrollHeight), protected: protectedTarget(element) };
    if (this.pending.has(update.target) || shouldHold(update.kind, state)) {
      const pending = this.pending.get(update.target) ?? [];
      // A full replacement supersedes older replacements but never drops appends.
      if (update.kind === "replace") {
        const previous = pending.findIndex(item => item.kind === "replace");
        if (previous >= 0) pending.splice(previous, 1);
      }
      pending.push(update); this.pending.set(update.target, pending);
      this.notice(element, pending.length, update.kind === "append");
    } else this.apply(element, update, state.following && state.atEnd);
  }
  private notice(element: HTMLElement, count: number, append: boolean): void {
    let button = all<HTMLButtonElement>("[data-updates]").find(button => button.dataset.updates === element.id);
    if (!button) {
      button = this.doc.createElement("button"); button.type = "button"; button.dataset.updates = element.id;
      button.addEventListener("click", () => this.flush(element.id)); element.after(button);
    }
    button.textContent = append ? `${count} new ↓` : `${count} updates · apply`;
  }
  flush(id: string): void {
    const element = this.doc.getElementById(id);
    if (!(element instanceof HTMLElement)) return;
    // Explicit apply preserves protected rows and leaves the notice until focus/selection leaves.
    if (protectedTarget(element)) { status("Move focus out of the updated item and clear its selection to apply updates."); return; }
    for (const update of this.pending.get(id) ?? []) {
      if (update.kind !== "ref") this.apply(element, update, update.kind === "append");
    }
    this.pending.delete(id);
    all<HTMLElement>("[data-updates]").find(button => button.dataset.updates === id)?.remove();
  }
  /** Inserted shell elements connect themselves. */
  private apply(element: HTMLElement, update: Exclude<FragmentUpdate, { kind: "ref" }>, follow: boolean): void {
    const reader = element.closest<HTMLElement>("[data-follow]") ?? element;
    const scroll = reader.scrollTop;
    const template = this.doc.createElement("template"); template.innerHTML = update.html;
    if (activeContent(template.content)) { status("Fragment contains unsupported active content."); return; }
    if (update.kind === "append") element.append(template.content);
    else element.replaceChildren(template.content);
    reader.scrollTop = follow ? reader.scrollHeight : scroll;
  }
}
const fragments = typeof document === "undefined" ? null : new FragmentController();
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
  for (const item of all<HTMLElement>("[data-action], [data-palette-navigation]", dialog("palette") ?? document)) {
    const action = item.dataset.action ? JSON.parse(item.dataset.action) as Action : null;
    const score = matchScore(query, `${item.textContent ?? ""} ${action?.cli ?? ""}`);
    const wrapper = item.closest<HTMLElement>("[data-action-item]") ?? item;
    wrapper.hidden = score === null;
  }
}
/** POST the operation request; the answer is a rendered fragment or nothing. */
/** The action's request with a form's named fields as its arguments; a field
 * replaces the argument of its name as text, and a name given twice, or one
 * the request already holds as a list, is a list. */
export function withFields(request: string, fields: Iterable<[string, string]>): string {
  const value = JSON.parse(request) as { arguments?: unknown };
  const given = new Map<string, string[]>();
  for (const [name, text] of fields) given.set(name, [...(given.get(name) ?? []), text]);
  if (!given.size) return request;
  const base = typeof value.arguments === "object" && value.arguments !== null && !Array.isArray(value.arguments) ? value.arguments as Record<string, unknown> : {};
  const merged: Record<string, unknown> = { ...base };
  // A list argument stays a list even when the form gives it one value.
  for (const [name, texts] of given) merged[name] = texts.length === 1 && !Array.isArray(base[name]) ? texts[0] : texts;
  return JSON.stringify({ ...value, arguments: merged });
}
async function submit(action: Action, signal?: AbortSignal, fields: Iterable<[string, string]> = []): Promise<string> {
  const response = await fetch(url(action.route), { method: "POST", signal, credentials: "same-origin", headers: { "Content-Type": "application/json", Accept: "text/html" }, body: withFields(action.request, fields) });
  if (!response.ok) throw new Error(`${action.label} failed (${response.status}). Editor text is retained.`);
  return await response.text();
}
async function runAction(action: Action, fields: Array<[string, string]> = []): Promise<void> {
  const reason = "reason" in action.availability ? action.availability.reason : action.availability.state;
  if (!["enabled", "partial"].includes(action.availability.state)) { status(`${action.label}: ${reason}`); return; }
  // A read navigates to the link the server built from the operation table.
  if (!action.write) { location.assign(url(action.href ?? action.route).href); return; }
  await requests.run(`operation:${action.operation}`, signal => submit(action, signal, fields), html => {
    status(`${action.label} completed`);
    // The operation may return a server-rendered fragment; an opaque typed JSON answer
    // is never assembled into a browser view.
    if (html.trimStart().startsWith("<")) {
      const selected = heldRow ?? focusedRow();
      if (selected?.id) void fragments?.receive({ kind: "replace", target: selected.id, html }).catch(report);
    }
    dialog("palette")?.close();
  });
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
    element?.closest<HTMLElement>("shell-editor")?.setAttribute("hidden", "");
    prefix = ""; return;
  }
  const directAction = resolveKey(event.key, event.ctrlKey);
  // In the query field only named keys (Enter, ArrowDown) navigate; letters type.
  if (element?.id === "palette-query" && event.key.length > 1 && (directAction === "open" || directAction === "next")) {
    const item = all<HTMLElement>("[data-action], [data-palette-navigation]", dialog("palette") ?? document).find(item => !item.closest("[hidden]") && !item.hasAttribute("disabled"));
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
  const candidates = palette ? all<HTMLElement>("[data-action], [data-palette-navigation]", palette).filter(item => !item.closest("[hidden]") && !item.hasAttribute("disabled")) : rows();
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
    default: {
      const action = all<HTMLButtonElement>("[data-action]").find(button => {
        const action = JSON.parse(button.dataset.action ?? "null") as Action | null;
        return action?.key === event.key;
      }); action?.click();
    }
  }
}

export function enhanceWindow(list: HTMLElement): void {
  let previousScroll = list.scrollTop;
  list.addEventListener("scroll", () => {
    const direction = list.scrollTop >= previousScroll ? "after" : "before";
    previousScroll = list.scrollTop;
    const route = list.dataset.windowRoute ?? one<HTMLAnchorElement>("[data-window-before], [data-window-after]", list)?.href;
    if (route) pruneWindow(list, route, direction === "after" ? "before" : "after");
    if (list.scrollTop < list.clientHeight / 2) void windowPage(list, "before").catch(report);
    else if (list.scrollHeight - list.scrollTop - list.clientHeight < list.clientHeight / 2) void windowPage(list, "after").catch(report);
  }, { passive: true });
}
const paging = new WeakSet<HTMLElement>();
async function windowPage(list: HTMLElement, direction: "before" | "after"): Promise<void> {
  if (paging.has(list)) return;
  const link = one<HTMLAnchorElement>(`[data-window-${direction}]`, list);
  if (!link) return;
  paging.add(list);
  try {
    const existing = rows(list);
    const anchor = direction === "before" ? existing[0] : existing.at(-1);
    if (!anchor?.dataset.anchor) return;
    const address = url(link.href); address.searchParams.set("anchor", anchor.dataset.anchor); address.searchParams.set("direction", direction);
    await requests.run(`window:${list.id}`, async signal => {
      const response = await fetch(address, { signal, credentials: "same-origin", headers: { Accept: "text/html" } });
      if (!response.ok) throw new Error(`Window unavailable (${response.status})`);
      return await response.text();
    }, html => {
      const top = anchor.getBoundingClientRect().top;
      const template = document.createElement("template"); template.innerHTML = html;
      if (activeContent(template.content)) throw new Error("Window contains unsupported active content");
      const incoming = rows(template.content);
      const known = new Set(rows(list).map(row => row.dataset.anchor));
      for (const row of incoming) if (known.has(row.dataset.anchor)) row.remove();
      if (direction === "before") list.prepend(template.content); else list.append(template.content);
      link.remove();
      // Restore the old anchor before choosing visible rows to prune. In a prepend,
      // the incoming rows otherwise temporarily occupy the old viewport.
      list.scrollTop += anchor.getBoundingClientRect().top - top;
      list.dataset.windowRoute = link.href;
      pruneWindow(list, link.href, direction === "after" ? "before" : "after");
    });
  } finally { paging.delete(list); }
}

export function pruneWindow(list: HTMLElement, route: string, preferred: "before" | "after"): void {
  const box = list.getBoundingClientRect();
  const candidates = rows(list).map(row => {
    const rect = row.getBoundingClientRect();
    return { key: row, visible: rect.bottom > box.top && rect.top < box.bottom, protected: protectedTarget(row) };
  });
  const anchor = candidates.find(row => row.visible)?.key;
  const top = anchor?.getBoundingClientRect().top;
  const maximum = Math.max(1, Number(list.dataset.size) || 200);
  const plan = windowTrim(candidates, maximum, preferred);
  plan.remove.forEach(row => row.remove());
  for (const edge of ["before", "after"] as const) {
    if (!plan[edge] || one(`[data-window-${edge}]`, list)) continue;
    const link = document.createElement("a"); link.href = route;
    link.dataset[edge === "before" ? "windowBefore" : "windowAfter"] = "";
    link.dataset.windowSentinel = ""; link.textContent = `Load ${edge}`;
    if (edge === "before") list.prepend(link); else list.append(link);
  }
  if (anchor && top !== undefined) list.scrollTop += anchor.getBoundingClientRect().top - top;
}

/** Drag scroll and pinch or Control-wheel zoom over a board's domain range. */
export function boardPointers(element: HTMLElement): void {
  const positions = new Map<number, { x: number; y: number }>();
  let start = 0, end = 1;
  const distance = () => {
    const [first, second] = [...positions.values()];
    return first && second ? Math.hypot(first.x - second.x, first.y - second.y) : undefined;
  };
  const range = () => { start = Number(element.dataset.start ?? 0); end = Number(element.dataset.end ?? 1); };
  const publish = (phase: "preview" | "commit", deltaY = 0) => {
    element.dispatchEvent(new CustomEvent("shell:pointer", { bubbles: true, detail: { kind: "board", start, end, deltaY, phase } }));
    if (phase === "commit" && element.dataset.route && element.id) {
      const address = url(element.dataset.route); address.searchParams.set("start", String(start)); address.searchParams.set("end", String(end));
      void fragments?.receive({ kind: "ref", target: element.id, url: address.href }).catch(report);
    }
  };
  element.addEventListener("pointerdown", event => {
    if ((event.target as HTMLElement).closest("a,button,input,textarea,select,[contenteditable], [data-row]")) return;
    if (positions.size === 0) range(); positions.set(event.pointerId, { x: event.clientX, y: event.clientY });
    element.setPointerCapture(event.pointerId);
  });
  element.addEventListener("pointermove", event => {
    const previous = positions.get(event.pointerId); if (!previous) return;
    const previousDistance = distance();
    positions.set(event.pointerId, { x: event.clientX, y: event.clientY });
    const nextDistance = distance();
    const scale = nextDistance && previousDistance ? nextDistance / previousDistance : 1;
    const deltaX = event.clientX - previous.x;
    const deltaY = event.clientY - previous.y;
    const box = element.getBoundingClientRect();
    [start, end] = pointerRange(start, end, box.width, deltaX, scale, (event.clientX - box.left) / Math.max(1, box.width));
    element.scrollLeft -= deltaX; element.scrollTop -= deltaY;
    publish("preview", deltaY);
  });
  const finish = (event: PointerEvent) => {
    if (!positions.has(event.pointerId)) return;
    positions.delete(event.pointerId);
    element.dataset.start = String(start); element.dataset.end = String(end); publish("commit");
  };
  element.addEventListener("pointerup", finish); element.addEventListener("pointercancel", finish);
  element.addEventListener("wheel", event => {
    if (!event.ctrlKey) return;
    event.preventDefault(); range();
    const box = element.getBoundingClientRect();
    [start, end] = pointerRange(start, end, box.width, 0, Math.exp(Math.max(-4, Math.min(4, -event.deltaY / 500))), (event.clientX - box.left) / Math.max(1, box.width));
    element.dataset.start = String(start); element.dataset.end = String(end); publish("commit");
  }, { passive: false });
}

/** Previews fetch a fragment of the same view. */
function previewElement(): CustomElementConstructor {
  return class ShellPreview extends HTMLElement {
    private timer: number | undefined;
    private panel: HTMLElement | null = null;
    connectedCallback(): void {
      const show = () => { clearTimeout(this.timer); this.timer = setTimeout(() => void this.show().catch(report), 350); };
      const hide = () => { clearTimeout(this.timer); this.timer = setTimeout(() => this.hide(), 150); };
      this.addEventListener("pointerenter", show); this.addEventListener("focusin", show);
      this.addEventListener("pointerleave", hide); this.addEventListener("focusout", hide);
    }
    disconnectedCallback(): void { clearTimeout(this.timer); this.hide(); }
    private async show(): Promise<void> {
      const route = this.dataset.route; if (!route) return;
      await requests.run(`preview:${route}`, async signal => {
        const response = await fetch(url(route), { signal, credentials: "same-origin", headers: { Accept: "text/html" } });
        if (!response.ok) throw new Error(`Preview unavailable (${response.status})`);
        return await response.text();
      }, html => {
        const template = document.createElement("template"); template.innerHTML = html;
        if (activeContent(template.content)) throw new Error("Preview contains unsupported active content");
        const panel = this.panel ?? document.createElement("div");
        panel.className = "preview-panel"; panel.setAttribute("popover", "manual");
        panel.replaceChildren(template.content);
        if (!this.panel) { this.append(panel); this.panel = panel; }
        const box = this.getBoundingClientRect();
        panel.style.left = `${Math.max(8, Math.min(box.left, innerWidth - 400))}px`; panel.style.top = `${box.bottom + 4}px`;
        panel.showPopover();
      });
    }
    private hide(): void { if (this.panel?.matches(":popover-open")) this.panel.hidePopover(); }
  };
}

function defineElements(): void {
  const define = (name: string, constructor: CustomElementConstructor) => { if (!customElements.get(name)) customElements.define(name, constructor); };
  define("shell-window", class extends HTMLElement { private started = false; connectedCallback(): void { if (!this.started) { this.started = true; enhanceWindow(this); } } });
  define("shell-board", class extends HTMLElement { private started = false; connectedCallback(): void { if (!this.started) { this.started = true; boardPointers(this); } } });
  define("shell-copy", class extends HTMLElement {
    private started = false;
    connectedCallback(): void {
      if (this.started) return; this.started = true;
      one<HTMLButtonElement>("[data-copy-menu]", this)?.addEventListener("click", event => { event.preventDefault(); try { copyMenu(this); } catch (error) { report(error); } });
    }
  });
  define("shell-editor", class extends HTMLElement {
    private started = false;
    connectedCallback(): void {
      if (this.started) return; this.started = true;
      this.addEventListener("keydown", event => editorKeydown(event, this));
    }
  });
  define("shell-preview", previewElement());
}

/** The button a form's implicit submission uses: its first submit button. */
const DEFAULT_SUBMIT = 'button:not([type]),button[type="submit"],input[type="submit"]';
/** Ctrl-Enter in an editor or composer submits its form as its default button
 * would, so the keyboard and the button run the same submission. */
export function editorKeydown(event: Pick<KeyboardEvent, "key" | "ctrlKey" | "target" | "preventDefault">, editor: HTMLElement): void {
  if (event.key !== "Enter" || !event.ctrlKey) return;
  const form = (event.target as HTMLElement).closest<HTMLFormElement>("form") ?? one<HTMLFormElement>("form", editor);
  if (!form) return;
  event.preventDefault(); form.requestSubmit(one<HTMLElement>(DEFAULT_SUBMIT, form));
}
/** A form submitted by a button carrying an action runs that action, however
 * the submission started: a click, Enter or Ctrl-Enter. */
export function submitAction(event: { submitter: HTMLElement | null; target: EventTarget | null; preventDefault(): void }): void {
  const action = event.submitter?.dataset.action;
  if (!action) return;
  event.preventDefault();
  // The form's text fields (an editor's contents) travel as the action's arguments.
  const form = event.target as HTMLFormElement | null;
  const fields: Array<[string, string]> = [];
  if (form?.tagName === "FORM") {
    for (const [name, value] of new FormData(form, event.submitter)) if (typeof value === "string") fields.push([name, value]);
  }
  void runAction(JSON.parse(action) as Action, fields).catch(report);
}
/** The action a click runs directly; a form's submit button runs through its
 * form's submission instead. */
export function clickedAction(element: HTMLElement | null): Action | null {
  const action = element?.closest<HTMLElement>("[data-action]");
  if (!action?.dataset.action) return null;
  const control = action as HTMLButtonElement;
  if (control.form && control.type === "submit") return null;
  return JSON.parse(action.dataset.action) as Action;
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
  document.addEventListener("focusin", event => { const row = target(event)?.closest<HTMLElement>("[data-row]"); if (row) lastFocusedRow = row; });
  document.addEventListener("keydown", keydown);
  document.addEventListener("submit", submitAction);
  document.addEventListener("click", event => {
    const element = target(event);
    if (element?.closest("[data-open-palette]")) openDialog("palette");
    if (element?.closest("[data-open-help]")) toggleHelp();
    if (element?.closest("[data-close-dialog]")) element.closest<HTMLDialogElement>("dialog")?.close();
    const action = clickedAction(element);
    if (action) { event.preventDefault(); void runAction(action).catch(report); }
    const follow = element?.closest<HTMLElement>("[data-toggle-follow]");
    if (follow) {
      const reader = document.getElementById(follow.dataset.toggleFollow ?? "");
      if (reader) { reader.dataset.follow = reader.dataset.follow === "true" ? "false" : "true"; follow.setAttribute("aria-pressed", String(reader.dataset.follow === "true")); if (reader.dataset.follow === "true") fragments?.flush(reader.id); }
    }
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
