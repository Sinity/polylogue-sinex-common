import { readFileSync } from "node:fs";
import test from "node:test";
import assert from "node:assert/strict";
import { pathToFileURL } from "node:url";
const core = await import(pathToFileURL(process.env.CORE_MODULE));
const { copyTarget, resolveKey, keydown, openDialog, submitAction, clickedAction, withFields, restoreShortcuts, rememberShortcuts } = await import(pathToFileURL(process.env.SHELL_MODULE));

test("stale-reply-never-overwrites even when transport ignores cancellation", async () => {
  const requests = new core.LatestRequest();
  const displayed = [];
  let oldReply;
  let oldSignal;
  const first = requests.run("inspector", signal => { oldSignal = signal; return new Promise(resolve => { oldReply = resolve; }); }, value => displayed.push(value));
  const second = requests.run("inspector", async () => "new", value => displayed.push(value));
  assert.equal(await second, true);
  assert.equal(oldSignal.aborted, true);
  oldReply("old");
  assert.equal(await first, false);
  assert.deepEqual(displayed, ["new"]);
});
test("hidden tab aborts in-flight results and independent targets do not supersede", async () => {
  const requests = new core.LatestRequest();
  const shown = [];
  let finish;
  const pending = requests.run("reader", () => new Promise(resolve => { finish = resolve; }), value => shown.push(value));
  await requests.run("inspector", async () => "facts", value => shown.push(value));
  requests.abortAll(); finish("hidden"); await pending;
  assert.deepEqual(shown, ["facts"]);
});
test("denied-clipboard-is-honest and character count uses Unicode characters", async () => {
  assert.deepEqual(await core.copyText("A🦋", { writeText: async () => { throw new Error("denied"); } }), { copied: false, characters: 2 });
  assert.deepEqual(await core.copyText("abc", undefined), { copied: false, characters: 3 });
  let copied;
  assert.deepEqual(await core.copyText("A🦋", { writeText: async value => { copied = value; } }), { copied: true, characters: 2 });
  assert.equal(copied, "A🦋");
});
test("palette matcher preserves letters and ranks a word boundary above an interior match", () => {
  assert.equal(core.matchScore("zz", "Read result"), null);
  assert.ok(core.matchScore("rr", "Read result") > core.matchScore("rr", "arbitrary result"));
  assert.notEqual(core.matchScore("CLI", "copy as cli command"), null);
});
test("operation URLs reject foreign origins and active URL schemes", () => {
  assert.equal(core.sameOrigin("/v1/read", "https://example.test/home").pathname, "/v1/read");
  assert.throws(() => core.sameOrigin("https://other.test/", "https://example.test/"));
  assert.throws(() => core.sameOrigin("javascript:alert(1)", "https://example.test/"));
});

// Minimal DOM port: the assertions concern focus, clicks and text, not source text.
class Element {
  constructor(id = "", tagName = "div") { this.tagName = tagName.toUpperCase(); this.id = id; this.dataset = {}; this.children = []; this.attributes = new Map(); this.listeners = new Map(); }
  closest(selector) {
    if (selector === this.tagName.toLowerCase()) return this;
    if (selector === "*" || (selector === "[data-row]" && "row" in this.dataset)) return this;
    return this.parent?.closest(selector) ?? null;
  }
  querySelector(selector) {
    if (selector.includes("aria-selected")) return this.selected ?? null;
    if (selector === "a[data-open], a") return this.primary ?? null;
    return this.querySelectorAll(selector)[0] ?? null;
  }
  querySelectorAll(selector) {
    if (selector === "[data-row]") return this.children.filter(child => "row" in child.dataset);
    if (/^[a-z]+-[a-z]+$/.test(selector)) return this.children.filter(child => child.tagName?.toLowerCase() === selector);
    return [];
  }
  addEventListener(name, callback) { this.listeners.set(name, callback); }
  getBoundingClientRect() { return { left: 0, top: 0, width: 400, bottom: 300 }; }
  setAttribute(name, value) { this.attributes.set(name, value); }
  removeAttribute(name) { this.attributes.delete(name); }
  getAttribute(name) { return this.attributes.get(name) ?? null; }
  hasAttribute(name) { return this.attributes.has(name); }
  click() { this.clicks = (this.clicks ?? 0) + 1; this.listeners.get("click")?.(); }
  scrollIntoView() {}
  focus() { document.activeElement = this; }
  select() { this.textSelected = true; }
  append(child) { this.children.push(child); }
}
function dom() {
  const reader = new Element("reader");
  const doc = {
    rows: [], body: new Element("body"), activeElement: null,
    getElementById(id) { return id === "reader" ? reader : id === "shell-status" ? this.status : null; },
    status: { textContent: "" },
    getSelection() { return { toString: () => "", rangeCount: 0 }; },
    querySelector(selector) { return this.querySelectorAll(selector)[0] ?? null; },
    querySelectorAll(selector) { return selector === "[data-row]" ? this.rows : []; },
    createElement: () => new Element()
  };
  globalThis.Element = Element; globalThis.HTMLElement = Element; globalThis.document = doc; globalThis.location = { href: "https://example.test/reader" };
  return { doc, reader };
}

test("the palette matches as the independent vectors say", () => {
  const vectors = JSON.parse(readFileSync(new URL("matcher.json", import.meta.url), "utf8"));
  for (const vector of vectors) assert.equal(core.matchScore(vector.query, vector.label), vector.score, JSON.stringify(vector));
});

test("clipboard denial exposes selected text beside target and never reports copied", async () => {
  const { doc } = dom();
  Object.defineProperty(globalThis, "navigator", { configurable: true, value: { clipboard: { writeText: async () => { throw new Error("denied"); } } } });
  const source = new Element("copy"); source.dataset.copy = JSON.stringify({ label: "message", forms: [{ label: "Markdown", text: "A🦋" }] });
  const feedback = new Element(); source.querySelector = selector => selector === "[data-copy-feedback]" ? feedback : null;
  await copyTarget(source, 0);
  assert.equal(feedback.textContent, "Clipboard unavailable. Select and copy the text below.");
  assert.equal(source.children[0].value, "A🦋");
  assert.equal(source.children[0].textSelected, true); assert.equal(doc.activeElement, source.children[0]);
});

test("generated key declaration drives browser dispatch including sequences and modifiers", () => {
  assert.equal(resolveKey("j", false), "next"); assert.equal(resolveKey("k", false), "previous");
  assert.equal(resolveKey("k", true), "palette"); assert.equal(resolveKey("g", false, "g"), "first");
  assert.equal(resolveKey("c", false, "y"), "copy_command"); assert.equal(resolveKey("Y", false), "copy_default");
  assert.equal(resolveKey("y", false), "copy_menu"); assert.equal(resolveKey("z", false), null);
});

const turn = () => new Promise(resolve => setImmediate(resolve));
test("Enter keeps native row button and secondary-link actions; only row focus opens the primary link", () => {
  const { doc, reader } = dom(); reader.dataset.row = ""; doc.rows = [reader];
  const primary = new Element("primary"); primary.parent = reader; reader.primary = primary;
  const button = new Element("copy-button"); button.dataset.copyMenu = ""; button.parent = reader;
  const secondary = new Element("secondary"); secondary.parent = reader;
  for (const control of [button, secondary]) {
    doc.activeElement = control;
    const event = { target: control, key: "Enter", ctrlKey: false, preventDefault() { this.defaultPrevented = true; } };
    keydown(event);
    assert.equal(Boolean(event.defaultPrevented), false); if (!event.defaultPrevented) control.click();
    assert.equal(control.clicks, 1); assert.equal(primary.clicks ?? 0, 0);
  }
  doc.activeElement = reader;
  const event = { target: reader, key: "Enter", ctrlKey: false, preventDefault() { this.defaultPrevented = true; } };
  keydown(event); assert.equal(event.defaultPrevented, true); assert.equal(primary.clicks, 1);
});

function press(doc, element, key) {
  doc.activeElement = element;
  const event = { target: element, key, ctrlKey: false, preventDefault() { this.defaultPrevented = true; } };
  keydown(event);
  return event;
}
test("g n and g o are shared sequences that come before a product's navigation letters", () => {
  const { doc } = dom();
  const notices = new Element("notices", "a"), section = new Element("section", "a"); section.dataset.go = "n";
  let counterpart = new Element("counterpart", "span"); counterpart.dataset.reason = "no counterpart for a library item";
  doc.querySelectorAll = selector => selector === "[data-notices]" ? [notices] : selector === "[data-go]" ? [section] : selector === "[data-counterpart]" ? [counterpart] : [];
  press(doc, doc.body, "g"); press(doc, doc.body, "n");
  assert.equal(notices.clicks, 1); assert.equal(section.clicks ?? 0, 0);
  press(doc, doc.body, "g"); press(doc, doc.body, "o");
  assert.equal(doc.status.textContent, "no counterpart for a library item");
  counterpart = new Element("counterpart", "a"); counterpart.setAttribute("href", "https://sinex.test/day/2026-10-07");
  press(doc, doc.body, "g"); press(doc, doc.body, "o");
  assert.equal(counterpart.clicks, 1);
  assert.equal(resolveKey("n", false, "g"), "go_notices"); assert.equal(resolveKey("o", false, "g"), "go_counterpart");
});
test("letters type into the palette query; only named keys move to an action", () => {
  const { doc } = dom();
  const query = new Element("palette-query", "input");
  query.closest = selector => selector === "*" || selector.startsWith("input") ? query : null;
  const item = new Element("action", "button"); item.dataset.action = "{}";
  doc.querySelectorAll = selector => selector.includes("[data-action]") ? [item] : [];
  const typed = press(doc, query, "j");
  assert.equal(typed.defaultPrevented, undefined); assert.equal(doc.activeElement, query);
  assert.equal(press(doc, query, "ArrowDown").defaultPrevented, true); assert.equal(doc.activeElement, item);
});
test("reopening the palette never offers the previous selection's actions", () => {
  const { doc } = dom();
  const palette = new Element("palette", "dialog"); palette.open = false; palette.showModal = () => { palette.open = true; };
  const actions = new Element("palette-actions"); actions.html = "actions for row A";
  actions.replaceChildren = (...children) => { actions.html = children.map(child => child.html).join(""); };
  doc.body.dataset.actionsRoute = "/actions";
  doc.getElementById = id => id === "palette" ? palette : id === "shell-status" ? doc.status : null;
  doc.querySelectorAll = selector => selector === "[data-palette-actions]" ? [actions] : [];
  let replied = false;
  globalThis.fetch = () => new Promise(() => { replied = true; });
  openDialog("palette");
  assert.equal(palette.open, true); assert.equal(replied, true);
  assert.equal(actions.html, "", "row A's actions are gone while row B's are fetched");
});
test("a form's submit button runs its action through the form, and a loose one on click", async () => {
  const { doc } = dom();
  const button = new Element("send", "button");
  button.dataset.action = JSON.stringify({ label: "Send", operation: "note", route: "/v1/note", request: "{}", write: true, availability: { state: "disabled", reason: "read-only session" } });
  button.form = new Element("form", "form"); button.type = "submit";
  button.closest = () => button;
  assert.equal(clickedAction(button), null, "a click on the button submits through the form");
  const submit = { submitter: button, preventDefault() { this.defaultPrevented = true; } };
  submitAction(submit); await turn();
  assert.equal(submit.defaultPrevented, true); assert.equal(doc.status.textContent, "Send: read-only session");
  const loose = new Element("loose", "button"); loose.dataset.action = button.dataset.action; loose.closest = () => loose;
  assert.equal(clickedAction(loose).label, "Send", "an action outside a form still runs on click");
});
test("a form's fields travel as the action's arguments", () => {
  const request = JSON.stringify({ operation: "note", arguments: { target: "row-1", text: "" }, request_id: "r1" });
  const sent = JSON.parse(withFields(request, [["text", "typed words"], ["tags", "a"], ["tags", "b"]]));
  assert.deepEqual(sent.arguments, { target: "row-1", text: "typed words", tags: ["a", "b"] });
  assert.equal(sent.request_id, "r1");
  assert.equal(withFields(request, []), request, "a form without fields sends the action's own request");
  const listed = JSON.stringify({ operation: "tag", arguments: { names: [] } });
  assert.deepEqual(JSON.parse(withFields(listed, [["names", "one"]])).arguments, { names: ["one"] }, "a list argument stays a list with one value");
});
test("the shortcut opt-out outlives the page and survives missing storage", () => {
  dom();
  const store = new Map();
  const storage = { getItem: key => store.get(key) ?? null, setItem: (key, value) => store.set(key, value) };
  const checkbox = { checked: false };
  rememberShortcuts(checkbox, storage);
  const next = { checked: true };
  restoreShortcuts(next, storage);
  assert.equal(next.checked, false); assert.equal(document.body.dataset.shortcuts, "false");
  const throwing = { getItem() { throw new Error("blocked"); }, setItem() { throw new Error("blocked"); } };
  const fresh = { checked: true };
  restoreShortcuts(fresh, throwing); rememberShortcuts(fresh, throwing);
  assert.equal(fresh.checked, true);
  restoreShortcuts(fresh, null); assert.equal(document.body.dataset.shortcuts, "true");
});
