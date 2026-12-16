import { readFileSync } from "node:fs";
import test from "node:test";
import assert from "node:assert/strict";
import { pathToFileURL } from "node:url";
const core = await import(pathToFileURL(process.env.CORE_MODULE));
const { FragmentController, copyTarget, boardPointers, resolveKey, bindFeed, protectedTarget, pruneWindow, keydown, presentSnapshot, openDialog, refreshKey, editorKeydown, submitAction, clickedAction, withFields, restoreShortcuts, rememberShortcuts } = await import(pathToFileURL(process.env.SHELL_MODULE));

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
test("append is held outside follow-at-end and protected replacement always waits", () => {
  for (const following of [false, true]) for (const atEnd of [false, true]) for (const protectedRow of [false, true]) {
    const state = { following, atEnd, protected: protectedRow };
    assert.equal(core.shouldHold("append", state), protectedRow || !following || !atEnd);
    assert.equal(core.shouldHold("replace", state), protectedRow);
  }
  assert.equal(core.nearEnd(50, 50, 101), true);
  assert.equal(core.nearEnd(45, 50, 101), false);
});
test("pointer zoom fixes the time under the pointer and pan preserves span", () => {
  const zoom = core.pointerRange(100, 200, 400, 0, 2, .25);
  assert.deepEqual(zoom, [112.5, 162.5]);
  assert.equal(zoom[0] + .25 * (zoom[1] - zoom[0]), 125);
  assert.deepEqual(core.pointerRange(100, 200, 400, 40, 1, .5), [90, 190]);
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

// Minimal DOM port: the assertions concern mutations, focus and scroll, not source text.
class Element {
  constructor(id = "", tagName = "div") { this.tagName = tagName.toUpperCase(); this.id = id; this.dataset = {}; this.children = []; this.html = "old"; this.scrollTop = 17; this.clientHeight = 100; this.scrollHeight = 300; this.attributes = new Map(); this.listeners = new Map(); this.events = []; this.scrollLeft = 0; }
  closest(selector) {
    if (selector === this.tagName.toLowerCase()) return this;
    if (selector === "*" || (selector === "[data-row]" && "row" in this.dataset) || (selector === "[data-follow]" && "follow" in this.dataset)) return this;
    return this.parent?.closest(selector) ?? null;
  }
  contains(element) { return element?.parent === this; }
  querySelector(selector) {
    if (selector.includes("aria-selected")) return this.selected ?? null;
    if (selector === "a[data-open], a") return this.primary ?? null;
    return this.querySelectorAll(selector)[0] ?? null;
  }
  querySelectorAll(selector) {
    if (selector === "[data-row]") return this.children.filter(child => "row" in child.dataset);
    if (selector === "[data-card-key]") return this.children.filter(child => "cardKey" in child.dataset);
    if (/^[a-z]+-[a-z]+$/.test(selector)) return this.children.filter(child => child.tagName?.toLowerCase() === selector);
    if (selector === "[data-window-before]") return this.children.filter(child => "windowBefore" in child.dataset);
    if (selector === "[data-window-after]") return this.children.filter(child => "windowAfter" in child.dataset);
    return [];
  }
  addEventListener(name, callback) { this.listeners.set(name, callback); }
  dispatchEvent(event) { this.events.push(event); return true; }
  setPointerCapture(id) { this.capture = id; }
  getBoundingClientRect() { return { left: 0, top: 0, width: 400, bottom: 300 }; }
  setAttribute(name, value) { this.attributes.set(name, value); }
  removeAttribute(name) { this.attributes.delete(name); }
  getAttribute(name) { return this.attributes.get(name) ?? null; }
  hasAttribute(name) { return this.attributes.has(name); }
  click() { this.clicks = (this.clicks ?? 0) + 1; this.listeners.get("click")?.(); }
  scrollIntoView() {}
  focus() { document.activeElement = this; }
  select() { this.textSelected = true; }
  after(element) { document.notices.push(element); }
  replaceChildren(fragment) { this.html = fragment.html; this.scrollHeight += 25; }
  append(fragment) { if (fragment instanceof Element) this.children.push(fragment); else { this.html += fragment.html; this.scrollHeight += 25; } }
  prepend(child) { this.children.unshift(child); child.parent = this; }
  remove() { if (this.parent) this.parent.children = this.parent.children.filter(child => child !== this); document.notices = document.notices.filter(element => element !== this); }
}
function dom() {
  const reader = new Element("reader"); reader.dataset.follow = "false";
  const doc = {
    notices: [], rows: [], body: new Element("body"), activeElement: null,
    getElementById(id) { return id === "reader" ? reader : id === "shell-status" ? this.status : null; },
    status: { textContent: "" },
    getSelection() { return { toString: () => "", rangeCount: 0 }; },
    querySelector(selector) { return this.querySelectorAll(selector)[0] ?? null; },
    querySelectorAll(selector) { return selector === "[data-updates]" ? this.notices : selector === "[data-row]" ? this.rows : []; },
    createElement(tag) {
      if (tag === "template") {
        const content = { html: "", querySelector: () => null, querySelectorAll: () => [] };
        return { content, set innerHTML(value) { content.html = value; } };
      }
      return new Element();
    }
  };
  globalThis.Element = Element; globalThis.HTMLElement = Element; globalThis.document = doc; globalThis.location = { href: "https://example.test/reader" };
  return { doc, reader, controller: new FragmentController(doc) };
}
test("update-never-moves-reader: append leaves DOM, scroll and focus unchanged until apply", () => {
  const { doc, reader, controller } = dom(); const focus = new Element("focused"); focus.parent = reader; doc.activeElement = focus;
  controller.receive({ kind: "append", target: "reader", html: "new" });
  assert.equal(reader.html, "old"); assert.equal(reader.scrollTop, 17); assert.equal(doc.activeElement, focus);
  assert.equal(doc.notices[0].textContent, "1 new ↓");
  controller.flush("reader"); assert.equal(reader.html, "old");
  doc.activeElement = doc.body; controller.flush("reader");
  assert.equal(reader.html, "oldnew"); assert.equal(reader.scrollTop, reader.scrollHeight); assert.equal(doc.notices.length, 0);
});
test("selected rows survive replacement; newest queued replacement wins", () => {
  const { doc, reader, controller } = dom(); reader.selected = {};
  controller.receive({ kind: "replace", target: "reader", html: "first" });
  controller.receive({ kind: "replace", target: "reader", html: "second" });
  assert.equal(reader.html, "old"); assert.equal(reader.scrollTop, 17);
  delete reader.selected; doc.activeElement = doc.body; controller.flush("reader");
  assert.equal(reader.html, "second"); assert.equal(reader.scrollTop, 17);
});
test("live follow-at-end appends without taking focus", () => {
  const { doc, reader, controller } = dom(); reader.dataset.follow = "true"; reader.scrollTop = 200; doc.activeElement = doc.body;
  controller.receive({ kind: "append", target: "reader", html: "new" });
  assert.equal(reader.html, "oldnew"); assert.equal(reader.scrollTop, reader.scrollHeight); assert.equal(doc.activeElement, doc.body);
});

test("palette and terminal picker run the same independent matcher vectors", () => {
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
test("board pointer capture pans the native surface and emits domain range", () => {
  dom();
  const board = new Element("board"); board.dataset = { pointer: "board", start: "0", end: "100" }; board.scrollLeft = 100; board.scrollTop = 100;
  boardPointers(board);
  board.listeners.get("pointerdown")({ target: board, pointerId: 3, clientX: 100, clientY: 20 });
  board.listeners.get("pointermove")({ pointerId: 3, clientX: 140, clientY: 40 });
  board.listeners.get("pointerup")({ pointerId: 3 });
  assert.equal(board.capture, 3); assert.equal(board.scrollLeft, 60); assert.equal(board.scrollTop, 80);
  assert.deepEqual(board.events[0].detail, { kind: "board", start: -10, end: 90, deltaY: 20, phase: "preview" });
  assert.equal(board.events[1].detail.phase, "commit"); assert.equal(board.dataset.start, "-10");
});

test("generated key declaration drives browser dispatch including sequences and modifiers", () => {
  assert.equal(resolveKey("j", false), "next"); assert.equal(resolveKey("k", false), "previous");
  assert.equal(resolveKey("k", true), "palette"); assert.equal(resolveKey("g", false, "g"), "first");
  assert.equal(resolveKey("c", false, "y"), "copy_command"); assert.equal(resolveKey("Y", false), "copy_default");
  assert.equal(resolveKey("y", false), "copy_menu"); assert.equal(resolveKey("z", false), null);
});


test("oversized windows trim contiguous edges and keep every next row reachable", () => {
  const rows = Array.from({ length: 1000 }, (_, key) => ({ key, visible: key >= 10 && key < 20, protected: false }));
  const plan = core.windowTrim(rows, 50, "before");
  const removed = new Set(plan.remove);
  const retained = rows.filter(row => !removed.has(row.key)).map(row => row.key);
  assert.deepEqual(retained, Array.from({ length: 50 }, (_, index) => index + 10));
  assert.equal(plan.before, true); assert.equal(plan.after, true);
  // Directional links can fetch before first and after last; there is no middle hole.
  for (let index = 1; index < retained.length; index++) assert.equal(retained[index], retained[index - 1] + 1);
});
test("a protected window boundary stops pruning and preserves the interval to visible rows", () => {
  const rows = Array.from({ length: 1000 }, (_, key) => ({ key, visible: key >= 10 && key < 20, protected: key === 100 }));
  const plan = core.windowTrim(rows, 50, "before");
  const removed = new Set(plan.remove);
  const retained = rows.filter(row => !removed.has(row.key)).map(row => row.key);
  assert.deepEqual(retained, Array.from({ length: 91 }, (_, index) => index + 10));
  assert.ok(retained.includes(100));
  assert.ok(retained.length > 50, "preserving focus/selection takes precedence over nominal capacity");
});

class Feed {
  constructor() { this.listeners = new Map(); this.closed = false; }
  addEventListener(type, callback) { this.listeners.set(type, callback); }
  emit(type, data, lastEventId = "") { this.listeners.get(type)?.({ data, lastEventId }); }
  close() { this.closed = true; }
}
const turn = () => new Promise(resolve => setImmediate(resolve));
function liveReader() {
  const state = dom(); state.reader.dataset.follow = "true"; state.reader.scrollTop = 200; state.doc.activeElement = state.doc.body;
  const feed = new Feed(), positions = [], statuses = [];
  const bound = bindFeed(feed, update => state.controller.receive(update), position => positions.push(position), message => statuses.push(message));
  return { ...state, feed, positions, statuses, bound };
}
function fragment(feed, position, ...updates) { feed.emit("fragment", JSON.stringify(updates.map(update => ({ target: "reader", ...update }))), position); }

test("shared Resume reload frame closes the stream and explains that the view needs reload", async () => {
  dom(); const feed = new Feed(), statuses = [], positions = [], received = [];
  const bound = bindFeed(feed, async value => { received.push(value); }, value => positions.push(value), value => statuses.push(value));
  const fixture = readFileSync(new URL("reload.sse", import.meta.url), "utf8");
  const event = fixture.split("\n").find(line => line.startsWith("event: ")).slice(7);
  const data = fixture.split("\n").filter(line => line.startsWith("data: ")).map(line => line.slice(6)).join("\n");
  feed.emit(event, data);
  assert.equal(feed.closed, true); assert.equal(bound.requiresReload(), true); assert.match(statuses.at(-1), /position no longer retained.*Reload the view/);
  assert.equal(feed.listeners.has("gap"), false);
  fragment(feed, "later", { kind: "append", html: "late" }); await bound.settled();
  assert.deepEqual(received, []); assert.deepEqual(positions, []);
});
test("a delayed ref retains following appends and the stream cursor waits for their order", async () => {
  const state = liveReader(); let reply, signal;
  globalThis.fetch = async (_url, options) => { signal = options.signal; return new Promise(resolve => { reply = resolve; }); };
  fragment(state.feed, "p1", { kind: "ref", url: "/fragment?at=p1" }); await turn();
  fragment(state.feed, "p2", { kind: "append", html: "B" });
  fragment(state.feed, "p3", { kind: "append", html: "C" }); await turn();
  assert.equal(signal.aborted, false); assert.equal(state.reader.html, "old"); assert.deepEqual(state.positions, []);
  reply({ ok: true, text: async () => "newA" }); await state.bound.settled();
  assert.equal(state.reader.html, "newABC"); assert.deepEqual(state.positions, ["p1", "p2", "p3"]); assert.equal(state.feed.closed, false);
});
test("a newer inline replacement supersedes a ref even if its cancelled transport replies late", async () => {
  const state = liveReader(); let reply, signal;
  globalThis.fetch = async (_url, options) => { signal = options.signal; return new Promise(resolve => { reply = resolve; }); };
  fragment(state.feed, "p1", { kind: "ref", url: "/fragment?at=p1" }); await turn();
  fragment(state.feed, "p2", { kind: "replace", html: "newC" });
  fragment(state.feed, "p3", { kind: "append", html: "B" });
  assert.equal(signal.aborted, true); assert.equal(state.reader.html, "newCB");
  reply({ ok: true, text: async () => "staleA" }); await state.bound.settled();
  assert.equal(state.reader.html, "newCB"); assert.deepEqual(state.positions, ["p1", "p2", "p3"]);
});
test("a newer ref supersedes an older snapshot and keeps its own following append", async () => {
  const state = liveReader(); let oldReply, oldSignal;
  globalThis.fetch = async (address, options) => {
    if (address.searchParams.get("at") === "p1") { oldSignal = options.signal; return new Promise(resolve => { oldReply = resolve; }); }
    return { ok: true, text: async () => "newC" };
  };
  fragment(state.feed, "p1", { kind: "ref", url: "/fragment?at=p1" }); await turn();
  fragment(state.feed, "p2", { kind: "ref", url: "/fragment?at=p2" });
  fragment(state.feed, "p3", { kind: "append", html: "B" }); await turn();
  assert.equal(oldSignal.aborted, true); assert.equal(state.reader.html, "newCB");
  oldReply({ ok: true, text: async () => "staleA" }); await state.bound.settled();
  assert.equal(state.reader.html, "newCB"); assert.deepEqual(state.positions, ["p1", "p2", "p3"]);
});
test("a failed reference stops the feed without acknowledging it or later buffered appends", async () => {
  const state = liveReader();
  globalThis.fetch = async () => ({ ok: false, status: 503 });
  fragment(state.feed, "p1", { kind: "ref", url: "/fragment?at=p1" });
  fragment(state.feed, "p2", { kind: "append", html: "B" }); await state.bound.settled();
  assert.equal(state.reader.html, "old"); assert.deepEqual(state.positions, []); assert.equal(state.feed.closed, true);
  assert.match(state.statuses.at(-1), /503.*Reload the view/);
});
test("window pruning keeps the selected row itself after focus leaves it", () => {
  const { doc } = dom(); doc.activeElement = doc.body;
  const list = new Element("list"); list.dataset.size = "1";
  const items = Array.from({ length: 4 }, (_, index) => {
    const row = new Element(`r${index}`); row.dataset.row = ""; row.parent = list;
    row.getBoundingClientRect = () => index === 2 ? { top: 10, bottom: 20 } : { top: -20, bottom: -10 };
    return row;
  });
  list.children = [...items]; items[0].setAttribute("aria-selected", "true");
  assert.equal(protectedTarget(items[0]), true);
  pruneWindow(list, "https://example.test/window", "before");
  assert.ok(list.children.includes(items[0])); assert.ok(list.children.includes(items[2]));
  assert.equal(items[0].getAttribute("aria-selected"), "true");
});
test("alternating touch moves use each pointer's own delta and pinch the actual distance", () => {
  dom(); const board = new Element("board"); board.dataset = { pointer: "board", start: "0", end: "100" }; board.scrollLeft = 100;
  boardPointers(board);
  const down = (pointerId, clientX) => board.listeners.get("pointerdown")({ target: board, pointerId, clientX, clientY: 20 });
  const move = (pointerId, clientX) => board.listeners.get("pointermove")({ pointerId, clientX, clientY: 20 });
  down(1, 100); down(2, 300); move(1, 90);
  assert.equal(board.scrollLeft, 110);
  const first = board.events[0].detail;
  assert.ok(Math.abs(first.start - 25 / 7) < 1e-10); assert.ok(Math.abs(first.end - 2075 / 21) < 1e-10);
  move(2, 310); assert.equal(board.scrollLeft, 100);
  const second = board.events[1].detail;
  assert.ok(Math.abs((second.end - second.start) - 100 * 200 / 220) < 1e-10);
  board.listeners.get("pointerup")({ pointerId: 1 }); move(2, 320);
  assert.equal(board.scrollLeft, 90);
  const final = board.events.at(-1).detail;
  assert.ok(Math.abs((final.end - final.start) - (second.end - second.start)) < 1e-10, "remaining finger pans without stale pinch distance");
});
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


test("closing a hidden feed prevents late work from overwriting the next connection's cursor", async () => {
  const feed = new Feed(), positions = [], statuses = []; let finish;
  const bound = bindFeed(feed, () => new Promise(resolve => { finish = resolve; }), position => positions.push(position), message => statuses.push(message));
  fragment(feed, "old-connection", { kind: "append", html: "A" });
  bound.close(); finish(); await bound.settled();
  assert.equal(feed.closed, true); assert.equal(bound.requiresReload(), false); assert.deepEqual(positions, []); assert.deepEqual(statuses, []);
});


test("a rejected event with no error value still closes the feed without acknowledging it", async () => {
  const feed = new Feed(), positions = [], statuses = [];
  const bound = bindFeed(feed, () => Promise.reject(undefined), position => positions.push(position), message => statuses.push(message));
  fragment(feed, "failed", { kind: "append", html: "A" }); await bound.settled();
  assert.equal(feed.closed, true); assert.deepEqual(positions, []); assert.match(statuses.at(-1), /Reload the view/);
});


test("a superseded visibility snapshot cannot commit its position after its reference finishes", async () => {
  let generation = 1, hidden = false, finish;
  const positions = [];
  const first = presentSnapshot({ position: "old", fragments: [{ kind: "ref", target: "reader", url: "/fragment?at=old" }] },
    () => new Promise(resolve => { finish = resolve; }), () => generation === 1 && !hidden, position => positions.push(position));
  generation = 2;
  assert.equal(await presentSnapshot({ position: "new", fragments: [] }, async () => {}, () => generation === 2 && !hidden, position => positions.push(position)), true);
  finish(); assert.equal(await first, false); assert.deepEqual(positions, ["new"]);
  let finishHidden;
  const next = presentSnapshot({ position: "hidden", fragments: [{ kind: "ref", target: "reader", url: "/fragment?at=hidden" }] },
    () => new Promise(resolve => { finishHidden = resolve; }), () => generation === 2 && !hidden, position => positions.push(position));
  hidden = true; finishHidden(); assert.equal(await next, false); assert.deepEqual(positions, ["new"]);
});

function press(doc, element, key) {
  doc.activeElement = element;
  const event = { target: element, key, ctrlKey: false, preventDefault() { this.defaultPrevented = true; } };
  keydown(event);
  return event;
}
test("card-keys-need-an-entered-card: no keystroke while moving through a list reaches a card's action", () => {
  const { doc } = dom();
  const row = new Element("waiting-row"); row.dataset.row = ""; doc.rows = [row];
  const card = new Element("card", "shell-card"); card.parent = row; row.children.push(card);
  const approve = new Element("approve", "button"); approve.dataset.cardKey = "a"; approve.parent = card; card.children.push(approve);
  press(doc, row, "a"); assert.equal(approve.clicks ?? 0, 0);
  press(doc, row, "Enter");
  assert.equal(card.hasAttribute("data-entered"), true); assert.equal(doc.activeElement, card);
  assert.match(doc.status.textContent, /Card keys: a/);
  assert.equal(press(doc, card, "a").defaultPrevented, true); assert.equal(approve.clicks, 1);
  press(doc, card, "Escape");
  assert.equal(card.hasAttribute("data-entered"), false); assert.equal(doc.activeElement, row);
  press(doc, card, "a"); assert.equal(approve.clicks, 1, "a card left with Esc no longer takes its keys");
  // A disabled action is visible but never runs.
  press(doc, row, "Enter"); approve.disabled = true; press(doc, card, "a"); assert.equal(approve.clicks, 1);
});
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
test("timeline keys act only inside a timeline; elsewhere the browser keeps them", () => {
  const { doc } = dom();
  assert.equal(resolveKey("ArrowLeft", false), "pan_earlier"); assert.equal(resolveKey("=", false), "zoom_in");
  for (const key of ["ArrowLeft", "ArrowRight", "-", "="]) assert.equal(press(doc, doc.body, key).defaultPrevented, undefined, key);
  const calls = [];
  const element = new Element("timeline", "shell-timeline");
  Object.assign(element, { stepShape: direction => calls.push(["step", direction]), panBy: fraction => calls.push(["pan", fraction]), zoomBy: factor => calls.push(["zoom", factor]), openShape: () => calls.push(["open"]) });
  for (const key of ["ArrowLeft", "=", "j", "Enter"]) assert.equal(press(doc, element, key).defaultPrevented, true);
  assert.deepEqual(calls, [["pan", -.25], ["zoom", 2], ["step", 1], ["open"]]);
});

test("a commit's updates arrive together and its position waits for all of them", async () => {
  const state = liveReader(); let reply;
  globalThis.fetch = async () => new Promise(resolve => { reply = resolve; });
  fragment(state.feed, "p1", { kind: "ref", url: "/fragment?at=p1" }, { kind: "append", html: "B" }); await turn();
  assert.deepEqual(state.positions, [], "the position is not delivered before every update of its commit");
  reply({ ok: true, text: async () => "newA" }); await state.bound.settled();
  assert.equal(state.reader.html, "newAB"); assert.deepEqual(state.positions, ["p1"]);
  const failing = liveReader();
  globalThis.fetch = async () => ({ ok: false, status: 503 });
  fragment(failing.feed, "p2", { kind: "append", html: "B" }, { kind: "ref", url: "/fragment?at=p2" }); await failing.bound.settled();
  assert.deepEqual(failing.positions, [], "a commit with a failed update is not acknowledged"); assert.equal(failing.feed.closed, true);
  const malformed = liveReader();
  malformed.feed.emit("fragment", JSON.stringify({ target: "reader", kind: "append", html: "A" }), "p3"); await malformed.bound.settled();
  assert.equal(malformed.feed.closed, true); assert.deepEqual(malformed.positions, []);
});
test("two feeds of one reference refresh independently", () => {
  const first = new Element("first", "shell-feed"), second = new Element("second", "shell-feed");
  first.dataset.reference = second.dataset.reference = "session:a";
  assert.notEqual(refreshKey(first), refreshKey(second));
  assert.equal(refreshKey(first), refreshKey(first), "a feed's newer refresh still supersedes its older one");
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
test("Ctrl-Enter and the button submit an editor's form the same way", async () => {
  const { doc } = dom();
  const button = new Element("send", "button");
  button.dataset.action = JSON.stringify({ label: "Send", operation: "note", route: "/v1/note", request: "{}", write: true, availability: { state: "disabled", reason: "read-only session" } });
  const form = new Element("form", "form"); let submitter;
  form.querySelector = selector => selector.includes('button[type="submit"]') ? button : null;
  form.requestSubmit = value => { submitter = value; };
  button.form = form; button.type = "submit"; button.parent = form;
  const text = new Element("text", "textarea"); text.parent = form;
  const event = { key: "Enter", ctrlKey: true, target: text, preventDefault() { this.defaultPrevented = true; } };
  editorKeydown(event, new Element("editor", "shell-editor"));
  assert.equal(event.defaultPrevented, true); assert.equal(submitter, button, "the keyboard submits through the form's own button");
  button.closest = () => button;
  assert.equal(clickedAction(button), null, "a click on the button also submits through the form");
  const submit = { submitter: button, preventDefault() { this.defaultPrevented = true; } };
  submitAction(submit); await turn();
  assert.equal(submit.defaultPrevented, true); assert.equal(doc.status.textContent, "Send: read-only session");
  const loose = new Element("loose", "button"); loose.dataset.action = button.dataset.action; loose.closest = () => loose;
  assert.equal(clickedAction(loose).label, "Send", "an action outside a form still runs on click");
});
test("an editor's fields travel as the action's arguments", () => {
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
