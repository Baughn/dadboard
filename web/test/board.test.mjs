import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import vm from "node:vm";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const rootDir = path.resolve(__dirname, "..");

import Core from "../app/board.js";
import Sudoku from "../app/sudoku.js";

test("clock-skew guard switches from relative countdown to literal Norwegian dates when RTC < BUILD_EPOCH", () => {
  // Event: 2026-12-28T12:00:00Z
  const eventSec = Math.floor(Date.UTC(2026, 11, 28, 12, 0, 0) / 1000);

  // Trusted clock (2026-12-23T12:00:00Z -> 5 days before)
  const trustedNowMs = Date.UTC(2026, 11, 23, 12, 0, 0);
  assert.equal(Core.isClockTrusted(trustedNowMs), true);
  const rel = Core.formatEventWhen(eventSec, trustedNowMs);
  assert.match(rel, /^Om 5 dager/);

  // Untrusted RTC reset (2020-01-01)
  const resetNowMs = Date.UTC(2020, 0, 1, 0, 0, 0);
  assert.equal(Core.isClockTrusted(resetNowMs), false);
  const literal = Core.formatEventWhen(eventSec, resetNowMs);
  assert.doesNotMatch(literal, /Om \d+ dager/);
  assert.match(literal, /28\. desember/);
});

test("night dim schedule activates strictly between 23:00 and 06:30", () => {
  const mk = (h, m) => new Date(2026, 11, 23, h, m, 0);
  assert.equal(Core.isNightDimTime(mk(22, 59), 23, 6, 30), false);
  assert.equal(Core.isNightDimTime(mk(23, 0), 23, 6, 30), true);
  assert.equal(Core.isNightDimTime(mk(3, 15), 23, 6, 30), true);
  assert.equal(Core.isNightDimTime(mk(6, 29), 23, 6, 30), true);
  assert.equal(Core.isNightDimTime(mk(6, 30), 23, 6, 30), false);
  assert.equal(Core.isNightDimTime(mk(14, 0), 23, 6, 30), false);
});

test("validateBoardSnapshot rejects malformed or partial payloads (two-phase JSON protection)", () => {
  assert.equal(Core.validateBoardSnapshot(null).ok, false);
  assert.equal(Core.validateBoardSnapshot({}).ok, false);
  assert.equal(Core.validateBoardSnapshot({ content_hash: "short", situations: [], events: [], messages: [], tv_channels: [] }).ok, false);
  assert.equal(Core.validateBoardSnapshot({ content_hash: "0123456789abcdef", situations: "bad", events: [], messages: [], tv_channels: [] }).ok, false);
  assert.equal(Core.validateBoardSnapshot({ content_hash: "0123456789abcdef", situations: [], events: [], messages: [], tv_channels: [] }).ok, true);
});

test("formatTvStatus maps every state to calm Norwegian copy", () => {
  assert.equal(Core.formatTvStatus({ state: "live_tv" }), "Vanlig TV");
  assert.equal(Core.formatTvStatus({ state: "app", package: "no.nrk.tv", label: "NRK TV" }), "I app: NRK TV");
  assert.equal(Core.formatTvStatus({ state: "unreachable", detail: "timeout" }), "TV-boksen svarer ikke akkurat nå");
});

test("factory/index.html obeys zero-storage zero-network invariant", () => {
  const html = fs.readFileSync(path.join(rootDir, "factory", "index.html"), "utf8");
  assert.doesNotMatch(html, /localStorage|sessionStorage|indexedDB|fetch\(|XMLHttpRequest|WebSocket|http:\/\/|https:\/\//);
  assert.match(html, /Tavlen oppdaterer seg — alt er i orden/);
  assert.match(html, /Dadboard\.ready\("factory"\)/);
  assert.match(html, /Dadboard\.heartbeat\(\)/);
});

test("property test: formatEventWhen never throws or emits NaN/undefined for arbitrary timestamps", () => {
  let seed = 0x51a7c0de;
  const nextRand = () => {
    seed = (seed * 1664525 + 1013904223) >>> 0;
    return seed;
  };
  for (let i = 0; i < 500; i++) {
    const nowMs = (nextRand() % 2_500_000_000) * 1000;
    const evSec = nextRand() % 2_500_000_000;
    const out = Core.formatEventWhen(evSec, nowMs);
    assert.equal(typeof out, "string");
    assert.ok(out.length > 0);
    assert.doesNotMatch(out, /NaN|undefined|null/);
  }
});

test("app.js HTML has zero external CDN dependencies and obeys >=64px / >=80px CSS target sizes", () => {
  const html = fs.readFileSync(path.join(rootDir, "app", "index.html"), "utf8");
  const css = fs.readFileSync(path.join(rootDir, "app", "style.css"), "utf8");
  assert.doesNotMatch(html, /https?:\/\//);
  assert.doesNotMatch(css, /https?:\/\//);
  assert.match(css, /\.tv-btn\s*\{[^}]*min-height:\s*(6[4-9]|7[0-9]|8[0-9])px/);
  assert.match(css, /\.tv-escape\s*\{[^}]*min-height:\s*(6[4-9]|7[0-9]|8[0-9])px/);
  assert.match(css, /\.rail-tab\s*\{[^}]*min-height:\s*8[0-9]px/);
  assert.match(css, /\.btn-ack\s*\{[^}]*min-height:\s*6[4-9]px/);
  assert.match(css, /\.btn-chat-top\s*\{[^}]*min-height:\s*6[4-9]px/);
  assert.match(css, /\.btn-sudoku-top\s*\{[^}]*min-height:\s*6[4-9]px/);
  assert.match(css, /\.sdk-diff-btn\s*\{[^}]*min-height:\s*6[4-9]px/);
  assert.match(css, /\.sdk-num-btn\s*\{[^}]*min-height:\s*(6[4-9]|7[0-9]|8[0-9])px/);
  assert.match(css, /\.sdk-action-btn\s*\{[^}]*min-height:\s*6[4-9]px/);
  assert.match(css, /\.btn-chat-send\s*\{[^}]*min-height:\s*6[4-9]px/);
  assert.match(css, /\.btn-chat-voice\s*\{[^}]*min-height:\s*6[4-9]px/);
  assert.match(css, /input,\s*textarea\s*\{[^}]*user-select:\s*text/);
});

test("chatWaitingCopy transitions calmly after 2 minutes and handles clock skew", () => {
  const nowSec = Math.floor(Date.UTC(2026, 11, 27, 15, 0, 0) / 1000);
  const nowMs = nowSec * 1000;
  assert.equal(Core.chatWaitingCopy(null, nowMs, false), null);
  assert.equal(Core.chatWaitingCopy({ sender: "assistant", created_at: nowSec }, nowMs, false), null);
  assert.equal(Core.chatWaitingCopy(null, nowMs, true), "Sender meldingen…");
  assert.equal(
    Core.chatWaitingCopy({ sender: "dad", created_at: nowSec - 30 }, nowMs, false),
    "Hjelperen tenker og svarer straks…"
  );
  assert.equal(
    Core.chatWaitingCopy({ sender: "dad", created_at: nowSec - 125 }, nowMs, false),
    "Meldingen er lagret, svaret kommer litt senere."
  );
  // Untrusted RTC falls back calmly to short waiting copy rather than negative/bogus elapsed time
  assert.equal(
    Core.chatWaitingCopy({ sender: "dad", created_at: nowSec - 500 }, Date.UTC(2020, 0, 1), false),
    "Hjelperen tenker og svarer straks…"
  );
});

test("two-phase JSON commit and per-quadrant error boundary in simulated DOM", () => {
  const elements = new Map();
  const mkEl = (id) => ({
    id,
    innerHTML: "",
    textContent: "",
    classes: new Set(),
    classList: {
      add(c) { this._s.add(c); },
      remove(c) { this._s.delete(c); },
      toggle(c, f) { if (f) this._s.add(c); else this._s.delete(c); },
      contains(c) { return this._s.has(c); }
    }
  });
  for (const id of [
    "night-dim", "ambient-date", "ambient-time", "sync-pill", "tv-status-pill",
    "btn-open-chat", "rail-tab-chat",
    "overview-grid", "focus-shell", "zone-situations", "zone-schedule",
    "zone-messages", "zone-tv", "focus-title", "focus-content"
  ]) {
    const el = mkEl(id);
    el.classList._s = el.classes;
    elements.set(id, el);
  }

  const ackedHashes = [];
  let readyVersion = null;
  const ctx = {
    Date,
    Math,
    Number,
    String,
    Boolean,
    Array,
    Object,
    Error,
    JSON,
    location: { hostname: "v9.appassets.dadboard.internal" },
    setTimeout: () => 1,
    clearTimeout: () => {},
    setInterval: () => 1,
    document: {
      getElementById: (id) => elements.get(id) || null,
      querySelectorAll: () => [],
      addEventListener: () => {}
    },
    Dadboard: {
      ready: (v) => { readyVersion = v; },
      heartbeat: () => {},
      ackDataRender: (h) => { ackedHashes.push(h); },
      setNightDim: () => {}
    }
  };
  ctx.window = ctx;
  ctx.globalThis = ctx;

  vm.runInNewContext(fs.readFileSync(path.join(rootDir, "app", "board.js"), "utf8"), ctx);
  vm.runInNewContext(fs.readFileSync(path.join(rootDir, "app", "app.js"), "utf8"), ctx);

  assert.equal(readyVersion, "v9");
  assert.match(elements.get("sync-pill").textContent, /· v9$/);

  // 1. Valid snapshot -> ackDataRender MUST fire
  const valid = {
    generated_at: 1798000000,
    content_hash: "aaaa1111bbbb2222cccc3333dddd4444",
    night_dim_start_hour: 23,
    night_dim_end_hour: 6,
    night_dim_end_minute: 30,
    situations: [{ id: 1, title: "Oslo-tur 28. des", status_badge: "✓ Billett er allerede kjøpt", reassurance: "Alt er ordnet.", acked_at: null }],
    events: [{ id: 1, title: "Fly til Oslo", starts_at: 1798459200, notes: "" }],
    messages: [{ id: 1, sender: "Svein", summary: "Ringer kl. 19", body: "", acked_at: null }],
    tv_channels: [{ number: 1, name: "NRK1", logo_key: "nrk1" }]
  };
  assert.equal(ctx.DadboardApp.receiveBoardJson(JSON.stringify(valid)), true);
  assert.deepEqual(ackedHashes, ["aaaa1111bbbb2222cccc3333dddd4444"]);
  assert.match(elements.get("zone-situations").innerHTML, /Oslo-tur 28\. des/);
  // Without Dadboard.sendChat AND board.chat_messages, chat entry buttons stay hidden
  assert.equal(elements.get("btn-open-chat").classList.contains("hidden"), true);
  assert.equal(elements.get("rail-tab-chat").classList.contains("hidden"), true);

  // When both APK sendChat and server chat_messages are present, chat buttons appear
  ctx.Dadboard.sendChat = () => {};
  const withChat = structuredClone(valid);
  withChat.content_hash = "cccc1111dddd2222eeee3333ffff4444";
  withChat.chat_messages = [];
  assert.equal(ctx.DadboardApp.receiveBoardJson(JSON.stringify(withChat)), true);
  assert.equal(elements.get("btn-open-chat").classList.contains("hidden"), false);
  assert.equal(elements.get("rail-tab-chat").classList.contains("hidden"), false);
  ackedHashes.pop();

  // 2. Unparseable poison JSON -> MUST NOT ackDataRender, preserves previous board
  assert.equal(ctx.DadboardApp.receiveBoardJson("{broken json"), false);
  assert.equal(ackedHashes.length, 1);

  // 3. Single-quadrant corrupt item (non-string summary in messages) ->
  //    situations/schedule/tv STILL render cleanly, messages shows calm fallback,
  //    and ackDataRender MUST NOT fire so last_good_data.json is NOT overwritten!
  const partialBad = structuredClone(valid);
  partialBad.content_hash = "badbadbadbadbadbad";
  partialBad.messages = [{ id: 9, sender: "X", summary: 12345 }];
  assert.equal(ctx.DadboardApp.receiveBoardJson(JSON.stringify(partialBad)), false);
  assert.equal(ackedHashes.length, 1);
  assert.match(elements.get("zone-messages").innerHTML, /Kunne ikke vise dette feltet/);
  assert.match(elements.get("zone-situations").innerHTML, /Oslo-tur 28\. des/);
});

test("Sudoku puzzle banks contain 5,000 valid unique-solution puzzles per difficulty and zero external URLs", () => {
  for (const diff of ["easy", "medium", "hard"]) {
    const filePath = path.join(rootDir, "app", "puzzles", `${diff}.js`);
    const src = fs.readFileSync(filePath, "utf8");
    assert.doesNotMatch(src, /https?:\/\//, `${diff}.js must not contain external URLs`);
    const sandbox = { window: {} };
    vm.runInNewContext(src, sandbox);
    const bank = sandbox.window.DadboardSudokuBanks?.[diff];
    assert.equal(typeof bank, "string");
    assert.equal(bank.length, 5000 * 81, `${diff}.js must hold exactly 5,000 81-char puzzles`);
    assert.match(bank, /^[0-9]+$/);

    // Verify start, middle, and end puzzles all have unique solutions and solve cleanly
    for (const idx of [0, 1, 42, 1234, 2500, 4999]) {
      const p = Sudoku.extractPuzzle(bank, idx);
      assert.equal(p.length, 81);
      assert.equal(Sudoku.hasUniqueSolution(p), true, `${diff}[${idx}] must have unique solution`);
      const sol = Sudoku.solveSudoku(p);
      assert.equal(sol.length, 81);
      assert.equal(Sudoku.isSolved(sol.split("").map(Number), sol), true);
    }
  }
});

test("Sudoku daily index advances deterministically by local calendar date and guards untrusted clocks", () => {
  const day0 = new Date(2026, 11, 29, 10, 0, 0).getTime();
  const day1 = new Date(2026, 11, 30, 8, 30, 0).getTime();
  const day10 = new Date(2027, 0, 8, 22, 15, 0).getTime();

  assert.equal(Sudoku.getLocalDayKey(day0, true), "2026-12-29");
  assert.equal(Sudoku.getLocalDayKey(day1, true), "2026-12-30");
  assert.equal(Sudoku.getDailyIndex(day0, 5000, true), 0);
  assert.equal(Sudoku.getDailyIndex(day1, 5000, true), 1);
  assert.equal(Sudoku.getDailyIndex(day10, 5000, true), 10);

  // Untrusted RTC falls back cleanly without negative/bogus dates
  assert.equal(Sudoku.getLocalDayKey(Date.UTC(2020, 0, 1), false), "default");
  assert.equal(Sudoku.getDailyIndex(Date.UTC(2020, 0, 1), 5000, false), 0);
});

test("Sudoku conflict detection, peer note pruning, and remaining digit counts", () => {
  const vals = new Array(81).fill(0);
  vals[0] = 5;
  vals[8] = 5; // Same row conflict
  const conflicts = Sudoku.findConflicts(vals);
  assert.equal(conflicts[0], true);
  assert.equal(conflicts[8], true);
  assert.equal(Boolean(conflicts[1]), false);

  const notes = new Array(81).fill(0);
  notes[1] = (1 << 5) | (1 << 7); // Same row peer
  notes[9] = (1 << 5) | (1 << 3); // Same col + box peer
  notes[80] = (1 << 5);           // Non-peer
  Sudoku.prunePeerNotes(notes, 0, 5);
  assert.equal(notes[1], 1 << 7);
  assert.equal(notes[9], 1 << 3);
  assert.equal(notes[80], 1 << 5);

  const rem = Sudoku.countRemainingDigits(vals);
  assert.equal(rem[5], 7);
  assert.equal(rem[1], 9);
});

test("Daily Sudoku interactive flow in simulated DOM preserves state across background board sync", () => {
  const elements = new Map();
  const mkEl = (id) => ({
    id,
    innerHTML: "",
    textContent: "",
    classes: new Set(),
    classList: {
      add(c) { this._s.add(c); },
      remove(c) { this._s.delete(c); },
      toggle(c, f) { if (f) this._s.add(c); else this._s.delete(c); },
      contains(c) { return this._s.has(c); }
    }
  });
  for (const id of [
    "night-dim", "ambient-date", "ambient-time", "sync-pill", "tv-status-pill",
    "btn-open-chat", "rail-tab-chat", "btn-open-sudoku", "rail-tab-sudoku",
    "overview-grid", "focus-shell", "zone-situations", "zone-schedule",
    "zone-messages", "zone-tv", "focus-title", "focus-content"
  ]) {
    const el = mkEl(id);
    el.classList._s = el.classes;
    elements.set(id, el);
  }
  const focusStage = mkEl("focus-stage");
  focusStage.classList._s = focusStage.classes;

  const listeners = {};
  const storageMap = new Map();
  let fakeNow = Date.UTC(2026, 11, 29, 14, 0, 0);
  class FakeDate extends Date {
    constructor(...args) { super(...(args.length ? args : [fakeNow])); }
    static now() { return fakeNow; }
  }

  const ctx = {
    Date: FakeDate,
    Math, Number, String, Boolean, Array, Object, Error, JSON,
    Int8Array, Int16Array,
    location: { hostname: "v8.appassets.dadboard.internal" },
    setTimeout: (fn, ms) => { if ((ms || 0) <= 500) fn(); return 1; },
    clearTimeout: () => {},
    setInterval: () => 1,
    localStorage: {
      getItem: (k) => (storageMap.has(k) ? storageMap.get(k) : null),
      setItem: (k, v) => { storageMap.set(k, String(v)); }
    },
    document: {
      getElementById: (id) => {
        if (id === "sudoku-root" && elements.get("focus-content").innerHTML.includes('id="sudoku-root"')) {
          return { id: "sudoku-root" };
        }
        return elements.get(id) || null;
      },
      querySelector: (sel) => (sel === ".focus-stage" ? focusStage : null),
      querySelectorAll: () => [],
      addEventListener: (type, fn) => {
        listeners[type] = listeners[type] || [];
        listeners[type].push(fn);
      }
    },
    Dadboard: {
      ready: () => {},
      heartbeat: () => {},
      ackDataRender: () => {},
      setNightDim: () => {}
    }
  };
  ctx.window = ctx;
  ctx.globalThis = ctx;

  vm.runInNewContext(fs.readFileSync(path.join(rootDir, "app", "board.js"), "utf8"), ctx);
  vm.runInNewContext(fs.readFileSync(path.join(rootDir, "app", "sudoku.js"), "utf8"), ctx);
  vm.runInNewContext(fs.readFileSync(path.join(rootDir, "app", "puzzles", "easy.js"), "utf8"), ctx);
  vm.runInNewContext(fs.readFileSync(path.join(rootDir, "app", "app.js"), "utf8"), ctx);

  const clickButton = (attrs) => {
    fakeNow += 500;
    const btn = {
      id: attrs.id || "",
      getAttribute: (k) => (k in attrs ? attrs[k] : null),
      closest: (sel) => (sel === "button" ? btn : null)
    };
    for (const fn of listeners.click || []) {
      fn({ target: btn });
    }
  };

  // Open Sudoku
  clickButton({ "data-focus": "sudoku" });
  assert.equal(ctx.DadboardApp.getState().focusZone, "sudoku");
  assert.equal(focusStage.classList.contains("is-sudoku"), true);
  assert.match(elements.get("focus-content").innerHTML, /data-sdk-cell="80"/);

  const sdk = ctx.DadboardApp.getState().sudoku;
  assert.equal(sdk.puzzle.length, 81);
  assert.equal(sdk.solution.length, 81);
  const firstEmpty = sdk.selected;
  assert.equal(sdk.puzzle.charAt(firstEmpty), "0");

  // Use Hint to fill selected empty cell with verified answer
  clickButton({ "data-sdk-hint": "1" });
  assert.equal(sdk.values[firstEmpty], Number(sdk.solution.charAt(firstEmpty)));
  assert.equal(sdk.undoStack.length, 1);

  // Background board sync must NOT wipe Sudoku screen or state
  const validBoard = {
    generated_at: 1798550000,
    content_hash: "aaaa1111bbbb2222cccc3333dddd4444",
    night_dim_start_hour: 23,
    night_dim_end_hour: 6,
    night_dim_end_minute: 30,
    situations: [], events: [], messages: [], tv_channels: []
  };
  assert.equal(ctx.DadboardApp.receiveBoardJson(JSON.stringify(validBoard)), true);
  assert.equal(ctx.DadboardApp.getState().focusZone, "sudoku");
  assert.equal(sdk.values[firstEmpty], Number(sdk.solution.charAt(firstEmpty)));

  // Undo restores empty cell
  clickButton({ "data-sdk-undo": "1" });
  assert.equal(sdk.values[firstEmpty], 0);

  // Pencil notes toggle & persistence
  clickButton({ "data-sdk-pencil": "1" });
  assert.equal(sdk.pencilMode, true);
  clickButton({ "data-sdk-digit": "4" });
  assert.equal((sdk.notes[firstEmpty] & (1 << 4)) !== 0, true);
  clickButton({ "data-sdk-pencil": "1" });
  assert.equal(sdk.pencilMode, false);

  // Solve entire puzzle via digits & verify completion banner + completedToday badge
  for (let i = 0; i < 81; i++) {
    if (sdk.puzzle.charAt(i) === "0") {
      clickButton({ "data-sdk-cell": String(i) });
      clickButton({ "data-sdk-digit": sdk.solution.charAt(i) });
    }
  }
  assert.equal(sdk.solved, true);
  assert.equal(sdk.completedToday.easy, true);
  assert.match(elements.get("focus-content").innerHTML, /Flott jobbet/);
  assert.match(elements.get("focus-content").innerHTML, /Lett ✓/);
});

test("urgent situations render calm amber badge-warn and expand buttons show hidden-item counts", () => {
  const elements = new Map();
  const mkEl = (id) => {
    const classes = new Set();
    return {
      id,
      innerHTML: "",
      textContent: "",
      classList: {
        add(c) { classes.add(c); },
        remove(c) { classes.delete(c); },
        toggle(c, f) { if (f) classes.add(c); else classes.delete(c); },
        contains(c) { return classes.has(c); }
      }
    };
  };
  for (const id of [
    "night-dim", "ambient-date", "ambient-time", "sync-pill", "tv-status-pill",
    "btn-open-chat", "rail-tab-chat", "btn-expand-situations", "btn-expand-messages",
    "btn-expand-schedule", "overview-grid", "focus-shell", "zone-situations",
    "zone-schedule", "zone-messages", "zone-tv", "focus-title", "focus-content"
  ]) {
    elements.set(id, mkEl(id));
  }

  const ctx = {
    Date, Math, Number, String, Boolean, Array, Object, Error, JSON,
    location: { hostname: "v9.appassets.dadboard.internal" },
    setTimeout: () => 1,
    clearTimeout: () => {},
    setInterval: () => 1,
    clearInterval: () => {},
    document: {
      getElementById: (id) => elements.get(id) || null,
      querySelector: () => null,
      querySelectorAll: () => [],
      addEventListener: () => {}
    },
    DadboardCore: Core,
    DadboardSudoku: Sudoku,
    Dadboard: {
      ready: () => {},
      heartbeat: () => {},
      ackDataRender: () => {},
      ackItem: () => {},
      triggerTv: () => {}
    }
  };
  ctx.window = ctx;
  vm.createContext(ctx);
  vm.runInContext(fs.readFileSync(path.join(rootDir, "app", "app.js"), "utf8"), ctx);

  // Two situations (first urgent via priority=1), three messages -> Åpne (2) and Åpne (3)
  const board = {
    generated_at: 1798632000,
    content_hash: "11112222333344445555666677778888",
    night_dim_start_hour: 23,
    night_dim_end_hour: 6,
    night_dim_end_minute: 30,
    situations: [
      { id: 10, title: "Viktig beskjed", status_badge: "⚠ Sjekk dette", reassurance: "Rolig tekst.", priority: 1, acked_at: null },
      { id: 11, title: "Vanlig sak", status_badge: "✓ Ordnet", reassurance: "Alt OK.", priority: 0, acked_at: null }
    ],
    events: [
      { id: 1, title: "Avtale 1", starts_at: 1798640000, notes: "" }
    ],
    messages: [
      { id: 1, sender: "A", summary: "1", acked_at: null },
      { id: 2, sender: "B", summary: "2", acked_at: null },
      { id: 3, sender: "C", summary: "3", acked_at: null }
    ],
    tv_channels: []
  };
  assert.equal(ctx.DadboardApp.receiveBoardJson(JSON.stringify(board)), true);
  assert.match(elements.get("zone-situations").innerHTML, /card-sit-warn/);
  assert.match(elements.get("zone-situations").innerHTML, /badge-warn/);
  assert.equal(elements.get("btn-expand-situations").textContent, "Åpne (2)");
  assert.equal(elements.get("btn-expand-messages").textContent, "Åpne (3)");
  assert.equal(elements.get("btn-expand-schedule").textContent, "Åpne");

  // Routine situation renders badge-ok and single item drops count
  const board2 = {
    ...board,
    content_hash: "99998888777766665555444433332222",
    situations: [board.situations[1]],
    messages: board.messages.slice(0, 2)
  };
  assert.equal(ctx.DadboardApp.receiveBoardJson(JSON.stringify(board2)), true);
  assert.doesNotMatch(elements.get("zone-situations").innerHTML, /card-sit-warn/);
  assert.match(elements.get("zone-situations").innerHTML, /badge-ok/);
  assert.equal(elements.get("btn-expand-situations").textContent, "Åpne");
  assert.equal(elements.get("btn-expand-messages").textContent, "Åpne");

  // Acked (seen) items must NOT be counted on Åpne buttons:
  // - 2 situations: #1 seen, #2 unseen -> hidden unseen exists -> "Åpne (1)"
  // - 3 messages: #1 unseen, #2 seen, #3 unseen -> 2 unseen total -> "Åpne (2)"
  const board3 = {
    ...board,
    content_hash: "33334444555566667777888899990000",
    situations: [
      { ...board.situations[0], acked_at: 1798632100 },
      { ...board.situations[1], acked_at: null }
    ],
    messages: [
      { id: 1, sender: "A", summary: "1", acked_at: null },
      { id: 2, sender: "B", summary: "2", acked_at: 1798632100 },
      { id: 3, sender: "C", summary: "3", acked_at: null }
    ]
  };
  assert.equal(ctx.DadboardApp.receiveBoardJson(JSON.stringify(board3)), true);
  assert.equal(elements.get("btn-expand-situations").textContent, "Åpne (1)");
  assert.equal(elements.get("btn-expand-messages").textContent, "Åpne (2)");

  // When all hidden items are already seen, Åpne drops the count even with many old messages
  const board4 = {
    ...board,
    content_hash: "44445555666677778888999900001111",
    situations: [
      { ...board.situations[0], acked_at: null },
      { ...board.situations[1], acked_at: 1798632200 }
    ],
    messages: [
      { id: 1, sender: "A", summary: "1", acked_at: null },
      { id: 2, sender: "B", summary: "2", acked_at: 1798632100 },
      { id: 3, sender: "C", summary: "3", acked_at: 1798632200 },
      { id: 4, sender: "D", summary: "4", acked_at: 1798632200 }
    ]
  };
  assert.equal(ctx.DadboardApp.receiveBoardJson(JSON.stringify(board4)), true);
  assert.equal(elements.get("btn-expand-situations").textContent, "Åpne");
  assert.equal(elements.get("btn-expand-messages").textContent, "Åpne");
});

test("all-day birthdays format without clock times and render festive border + today badge", () => {
  // Birthday on 2027-02-26 (12:00 UTC)
  const bdaySec = Math.floor(Date.UTC(2027, 1, 26, 12, 0, 0) / 1000);
  const now14DaysBefore = Date.UTC(2027, 1, 12, 12, 0, 0);
  const now1DayBefore = Date.UTC(2027, 1, 25, 12, 0, 0);
  const nowSameDay = Date.UTC(2027, 1, 26, 10, 0, 0);

  assert.equal(Core.formatEventWhen(bdaySec, now14DaysBefore, true), "Om 14 dager (26. feb)");
  assert.equal(Core.formatEventWhen(bdaySec, now1DayBefore, true), "I morgen · 26. feb");
  assert.equal(Core.formatEventWhen(bdaySec, nowSameDay, true), "I dag · 26. feb");
  // Untrusted RTC falls back to literal date without clock time
  const untrusted = Core.formatEventWhen(bdaySec, Date.UTC(2020, 0, 1), true);
  assert.equal(untrusted, "26. februar");
  assert.doesNotMatch(untrusted, /kl\./);

  // Simulated DOM render check
  const elements = new Map();
  const mkEl = (id) => {
    const classes = new Set();
    return {
      id,
      innerHTML: "",
      textContent: "",
      classList: {
        add(c) { classes.add(c); },
        remove(c) { classes.delete(c); },
        toggle(c, f) { if (f) classes.add(c); else classes.delete(c); },
        contains(c) { return classes.has(c); }
      }
    };
  };
  for (const id of [
    "night-dim", "ambient-date", "ambient-time", "sync-pill", "tv-status-pill",
    "btn-open-chat", "rail-tab-chat", "btn-expand-situations", "btn-expand-messages",
    "btn-expand-schedule", "overview-grid", "focus-shell", "zone-situations",
    "zone-schedule", "zone-messages", "zone-tv", "focus-title", "focus-content"
  ]) {
    elements.set(id, mkEl(id));
  }

  class FakeDate extends Date {
    constructor(...args) { super(...(args.length ? args : [nowSameDay])); }
    static now() { return nowSameDay; }
  }

  const ctx = {
    Date: FakeDate, Math, Number, String, Boolean, Array, Object, Error, JSON,
    location: { hostname: "v10.appassets.dadboard.internal" },
    setTimeout: () => 1,
    clearTimeout: () => {},
    setInterval: () => 1,
    clearInterval: () => {},
    document: {
      getElementById: (id) => elements.get(id) || null,
      querySelector: () => null,
      querySelectorAll: () => [],
      addEventListener: () => {}
    },
    DadboardCore: Core,
    DadboardSudoku: Sudoku,
    Dadboard: {
      ready: () => {},
      heartbeat: () => {},
      ackDataRender: () => {},
      ackItem: () => {},
      triggerTv: () => {}
    }
  };
  ctx.window = ctx;
  vm.createContext(ctx);
  vm.runInContext(fs.readFileSync(path.join(rootDir, "app", "app.js"), "utf8"), ctx);

  const upcomingSec = Math.floor(Date.UTC(2027, 2, 1, 12, 0, 0) / 1000);
  const board = {
    generated_at: Math.floor(nowSameDay / 1000),
    content_hash: "aaaa2222bbbb3333cccc4444dddd5555",
    night_dim_start_hour: 23,
    night_dim_end_hour: 6,
    night_dim_end_minute: 30,
    situations: [],
    events: [
      { id: -1, title: "🎂 Kari har bursdag", starts_at: bdaySec, notes: "", kind: "birthday", all_day: true },
      { id: -2, title: "🎂 Ola fyller 50 år", starts_at: upcomingSec, notes: "", kind: "birthday", all_day: true }
    ],
    messages: [],
    tv_channels: []
  };
  assert.equal(ctx.DadboardApp.receiveBoardJson(JSON.stringify(board)), true);
  const html = elements.get("zone-schedule").innerHTML;
  assert.match(html, /list-row-birthday-today/);
  assert.match(html, /badge-birthday-today/);
  assert.match(html, /🎉 I dag!/);
  assert.match(html, /I dag · 26\. feb/);
  assert.match(html, /Om 3 dager \(1\. mar\)/);
  assert.doesNotMatch(html, /kl\./);
});
