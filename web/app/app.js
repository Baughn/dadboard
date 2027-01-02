(function () {
  var BUNDLE_VERSION = (typeof window !== "undefined" &&
    window.location &&
    typeof window.location.hostname === "string" &&
    window.location.hostname.indexOf(".appassets.dadboard.internal") !== -1)
      ? window.location.hostname.split(".")[0]
      : "v1";
  var DEBOUNCE_MS = 400;
  var SUDOKU_DEBOUNCE_MS = 120;
  var IDLE_OVERVIEW_MS = 90000;
  var IDLE_TV_MS = 60000;
  var IDLE_CHAT_MS = 300000;
  var IDLE_SUDOKU_MS = 900000;
  var TV_LOCK_MS = 2500;
  var SUDOKU_STORAGE_KEY = "dadboard_sudoku_v1";

  var Core = window.DadboardCore;
  var Sudoku = window.DadboardSudoku || null;
  var sudokuScriptQueue = {};
  var state = {
    board: {
      generated_at: Math.floor(Date.now() / 1000),
      content_hash: "bootstrap",
      night_dim_start_hour: 23,
      night_dim_end_hour: 6,
      night_dim_end_minute: 30,
      situations: [],
      events: [],
      messages: [],
      chat_messages: [],
      tv_channels: [
        { number: 1, name: "NRK1", logo_key: "nrk1" },
        { number: 2, name: "NRK2", logo_key: "nrk2" },
        { number: 3, name: "TV 2", logo_key: "tv2" },
        { number: 4, name: "TVNorge", logo_key: "tvnorge" },
        { number: 5, name: "NRK3", logo_key: "nrk3" }
      ]
    },
    online: true,
    lastSyncMs: Date.now(),
    lastRenderedDayKey: "",
    focusZone: null, // null = Overview; 'situations' | 'schedule' | 'messages' | 'tv' | 'chat'
    focusPage: 0,
    tvStatus: { state: "live_tv" },
    tvLockedUntilMs: 0,
    tvBusyLabel: null,
    tvTuningChannel: null,
    tvTuningEscape: false,
    lastTapMs: 0,
    idleTimer: null,
    nightAwakeUntilMs: 0,
    chatDraft: "",
    chatSending: false,
    chatOptimistic: null,
    chatNotice: null,
    serverHasChat: false,
    voiceAvailable: false,
    voiceListening: false,
    sudoku: {
      diff: "easy",
      loading: false,
      error: null,
      dayKey: null,
      puzzle: null,
      solution: null,
      values: [],
      notes: [],
      undoStack: [],
      selected: null,
      pencilMode: false,
      solved: false,
      resetArmedUntilMs: 0,
      notice: null,
      completedToday: { easy: false, medium: false, hard: false }
    }
  };

  var ZONE_TITLES = {
    situations: "Pågående & Viktig",
    schedule: "I dag & Uken",
    messages: "Meldinger & E-post",
    tv: "TV",
    sudoku: "Dagens Sudoku",
    chat: "Spør hjelperen"
  };

  function bridge() {
    return window.Dadboard || null;
  }

  function isChatReady() {
    return Boolean(bridge() && typeof bridge().sendChat === "function" && state.serverHasChat);
  }

  function debouncedTap(customMs) {
    var now = Date.now();
    var windowMs = customMs != null ? customMs : DEBOUNCE_MS;
    if (now - state.lastTapMs < windowMs) return false;
    state.lastTapMs = now;
    if (bridge() && typeof bridge().onUserTap === "function") {
      try { bridge().onUserTap(); } catch (_) {}
    }
    resetIdleTimer();
    return true;
  }

  function stopVoiceIfActive() {
    if (!state.voiceListening) return;
    state.voiceListening = false;
    if (bridge() && typeof bridge().stopVoice === "function") {
      try { bridge().stopVoice(); } catch (_) {}
    }
  }

  function resetIdleTimer() {
    if (state.idleTimer) {
      clearTimeout(state.idleTimer);
      state.idleTimer = null;
    }
    if (state.focusZone) {
      var timeoutMs = IDLE_OVERVIEW_MS;
      if (state.focusZone === "tv") timeoutMs = IDLE_TV_MS;
      else if (state.focusZone === "chat") timeoutMs = IDLE_CHAT_MS;
      else if (state.focusZone === "sudoku") timeoutMs = IDLE_SUDOKU_MS;
      state.idleTimer = setTimeout(function () {
        stopVoiceIfActive();
        state.focusZone = null;
        state.focusPage = 0;
        renderAll();
      }, timeoutMs);
    }
  }

  function renderClockAndNight() {
    var now = new Date();
    document.getElementById("ambient-date").textContent = Core.formatAmbientDate(now);
    document.getElementById("ambient-time").textContent = Core.formatClock(now);

    var pill = document.getElementById("sync-pill");
    var syncTime = Core.formatClock(new Date(state.lastSyncMs));
    if (state.online) {
      pill.textContent = "Oppdatert kl. " + syncTime + " · " + BUNDLE_VERSION;
      pill.classList.remove("offline");
    } else {
      pill.textContent = "Sist oppdatert kl. " + syncTime + " · Venter på nett · " + BUNDLE_VERSION;
      pill.classList.add("offline");
    }

    var shouldDim = Core.isNightDimTime(
      now,
      state.board.night_dim_start_hour,
      state.board.night_dim_end_hour,
      state.board.night_dim_end_minute
    ) && Date.now() >= state.nightAwakeUntilMs;

    var overlay = document.getElementById("night-dim");
    if (shouldDim) {
      overlay.classList.remove("hidden");
    } else {
      overlay.classList.add("hidden");
    }
    if (bridge() && typeof bridge().setNightDim === "function") {
      try { bridge().setNightDim(shouldDim); } catch (_) {}
    }
    if (state.focusZone === "chat") {
      refreshChatStatusDom();
    }
    var nowDayKey = now.getFullYear() + "-" + (now.getMonth() + 1) + "-" + now.getDate();
    if (state.lastRenderedDayKey && state.lastRenderedDayKey !== nowDayKey) {
      state.lastRenderedDayKey = nowDayKey;
      if (state.focusZone !== "sudoku" && state.focusZone !== "chat") {
        renderAll();
      }
    } else if (!state.lastRenderedDayKey) {
      state.lastRenderedDayKey = nowDayKey;
    }
    if (state.focusZone === "sudoku" && Sudoku) {
      var nowMs = now.getTime();
      var currentDayKey = Sudoku.getLocalDayKey(nowMs, Core.isClockTrusted(nowMs));
      if (state.sudoku.dayKey && state.sudoku.dayKey !== currentDayKey) {
        openSudokuDifficulty(state.sudoku.diff);
      } else if (state.sudoku.resetArmedUntilMs && Date.now() >= state.sudoku.resetArmedUntilMs) {
        state.sudoku.resetArmedUntilMs = 0;
        syncSudokuInPlace();
      }
    }
  }

  // Per-quadrant independent error boundaries:
  // If one quadrant throws on corrupt data, the other 3 still render cleanly.
  function renderBoundary(elId, fn) {
    var el = document.getElementById(elId);
    if (!el) return false;
    try {
      el.innerHTML = fn();
      return true;
    } catch (err) {
      el.innerHTML = '<div class="empty-calm">Kunne ikke vise dette feltet akkurat nå.</div>';
      return false;
    }
  }

  function isUrgentSituation(s) {
    if (!s) return false;
    if (Number(s.priority) > 0) return true;
    return typeof s.status_badge === "string" && s.status_badge.trim().indexOf("⚠") === 0;
  }

  function renderSituationsHtml(limit, page) {
    var list = state.board.situations || [];
    if (!list.length) {
      return '<div class="empty-calm">Alt er i orden — ingen pågående saker.</div>';
    }
    var start = (page || 0) * limit;
    var slice = list.slice(start, start + limit);
    return slice.map(function (s) {
      if (typeof s.title !== "string" || typeof s.status_badge !== "string") {
        throw new Error("invalid situation item");
      }
      var acked = Boolean(s.acked_at);
      var urgent = isUrgentSituation(s);
      return (
        '<div class="card-sit' + (urgent ? " card-sit-warn" : "") + '">' +
          '<div class="sit-top">' +
            '<span class="sit-title">' + Core.escapeHtml(s.title) + '</span>' +
            (acked ? "" : '<span class="badge-new">NY</span>') +
          '</div>' +
          '<div><span class="' + (urgent ? "badge-warn" : "badge-ok") + '">' + Core.escapeHtml(s.status_badge) + '</span></div>' +
          '<div class="sit-reassurance">' + Core.escapeHtml(s.reassurance || "") + '</div>' +
          '<button class="btn-ack ' + (acked ? "acked" : "") + '" data-ack-kind="situation" data-ack-id="' + s.id + '" type="button">' +
            (acked ? "✓ Sett" : "✓ Fint, har sett det") +
          '</button>' +
        '</div>'
      );
    }).join("");
  }

  function renderScheduleHtml(limit, page) {
    var list = state.board.events || [];
    if (!list.length) {
      return '<div class="empty-calm">Ingen avtaler registrert de neste dagene.</div>';
    }
    var nowMs = Date.now();
    var clockOk = Core.isClockTrusted(nowMs);
    var start = (page || 0) * limit;
    var slice = list.slice(start, start + limit);
    return slice.map(function (ev) {
      if (typeof ev.title !== "string" || typeof ev.starts_at !== "number") {
        throw new Error("invalid event item");
      }
      var isBirthday = ev.kind === "birthday";
      var isAllDay = Boolean(ev.all_day || isBirthday);
      var isBirthdayToday = isBirthday && clockOk && Core.eventDayDiff(ev.starts_at, nowMs) === 0;
      var rowClass = "list-row" +
        (isBirthday ? " list-row-birthday" : "") +
        (isBirthdayToday ? " list-row-birthday-today" : "");
      return (
        '<div class="' + rowClass + '">' +
          '<div>' +
            '<div class="row-main">' + Core.escapeHtml(ev.title) + '</div>' +
            '<div class="row-sub">' + Core.escapeHtml(Core.formatEventWhen(ev.starts_at, nowMs, isAllDay)) +
              (ev.notes ? " · " + Core.escapeHtml(ev.notes) : "") + '</div>' +
          '</div>' +
          (isBirthdayToday ? '<span class="badge-birthday-today">🎉 I dag!</span>' : '') +
        '</div>'
      );
    }).join("");
  }

  function renderMessagesHtml(limit, page, showBody) {
    var list = state.board.messages || [];
    if (!list.length) {
      return '<div class="empty-calm">Ingen nye meldinger akkurat nå.</div>';
    }
    var start = (page || 0) * limit;
    var slice = list.slice(start, start + limit);
    return slice.map(function (m) {
      if (typeof m.summary !== "string") {
        throw new Error("invalid message item");
      }
      var acked = Boolean(m.acked_at);
      return (
        '<div class="list-row">' +
          '<div style="flex:1">' +
            '<div class="row-main">' + Core.escapeHtml(m.sender || "Familie") +
              (acked ? "" : ' <span class="badge-new">NY</span>') + '</div>' +
            '<div class="row-sub">' + Core.escapeHtml(m.summary) + '</div>' +
            (showBody && m.body && m.body !== m.summary
              ? '<div class="row-sub" style="margin-top:8px">' + Core.escapeHtml(m.body) + '</div>'
              : "") +
          '</div>' +
          '<button class="btn-ack ' + (acked ? "acked" : "") + '" data-ack-kind="message" data-ack-id="' + m.id + '" type="button">' +
            (acked ? "✓ Sett" : "✓ Fint, har sett det") +
          '</button>' +
        '</div>'
      );
    }).join("");
  }

  function renderTvHtml() {
    var channels = state.board.tv_channels || [];
    var locked = Date.now() < state.tvLockedUntilMs;
    var disabledAttr = locked ? " disabled" : "";
    var tiles = channels.slice(0, 6).map(function (ch) {
      var tuningThis = locked && String(state.tvTuningChannel) === String(ch.number);
      return (
        '<button class="tv-btn' + (tuningThis ? " is-tuning" : "") + '" data-tv-ch="' + ch.number + '" data-tv-name="' + Core.escapeHtml(ch.name) + '"' + disabledAttr + ' type="button">' +
          '<span>' + Core.escapeHtml(tuningThis ? (ch.name + " …") : ch.name) + '</span>' +
          '<span class="ch-num">' + (tuningThis ? "Bytter kanal…" : ("Kanal " + ch.number)) + '</span>' +
        '</button>'
      );
    }).join("");
    return (
      '<div class="tv-grid">' + tiles + '</div>' +
      '<button class="tv-escape' + (locked && state.tvTuningEscape ? " is-tuning" : "") + '" data-tv-escape="1"' + disabledAttr + ' type="button">' +
        (locked && state.tvBusyLabel ? Core.escapeHtml(state.tvBusyLabel) : "Tilbake til vanlig TV") +
      '</button>'
    );
  }

  function effectiveChatMessages() {
    var list = (state.board.chat_messages || []).slice();
    if (state.chatOptimistic) {
      var dup = list.length > 0 && list[0].sender === "dad" && list[0].body === state.chatOptimistic.body;
      if (!dup) {
        list.unshift(state.chatOptimistic);
      }
    }
    return list;
  }

  function renderChatStatusHtml() {
    if (state.voiceListening) {
      return '<div class="chat-banner is-ok">Lytter… snakk rolig nå (TV-en er dempet).</div>';
    }
    if (state.chatNotice) {
      return '<div class="chat-banner">' + Core.escapeHtml(state.chatNotice) + '</div>';
    }
    var list = effectiveChatMessages();
    var copy = Core.chatWaitingCopy(list[0], Date.now(), state.chatSending);
    if (copy) {
      return '<div class="chat-banner">' + Core.escapeHtml(copy) + '</div>';
    }
    return "";
  }

  function refreshChatStatusDom() {
    var statusEl = document.getElementById("chat-status");
    if (statusEl) {
      statusEl.innerHTML = renderChatStatusHtml();
    }
  }

  function renderChatHistoryHtml(page) {
    var list = effectiveChatMessages();
    if (!list.length) {
      return '<div class="empty-calm">Skriv eller snakk i feltet over for å legge inn en avtale eller stille et spørsmål.</div>';
    }
    var pageSize = 3;
    var nowMs = Date.now();
    var start = (page || 0) * pageSize;
    var slice = list.slice(start, start + pageSize);
    var rows = slice.map(function (m) {
      if (typeof m.body !== "string") {
        throw new Error("invalid chat message");
      }
      var isDad = m.sender === "dad";
      var who = isDad ? "Du" : "Hjelper";
      var when = Core.formatChatTime(m.created_at, nowMs);
      return (
        '<div class="chat-bubble ' + (isDad ? "chat-bubble-dad" : "chat-bubble-assistant") + '">' +
          '<div class="chat-meta"><span>' + who + '</span><span>' + Core.escapeHtml(when) + '</span></div>' +
          '<div class="chat-body">' + Core.escapeHtml(m.body) + '</div>' +
        '</div>'
      );
    }).join("");
    return rows + renderPager(list.length, pageSize);
  }

  function renderChatFullHtml(page) {
    var canChat = Boolean(bridge() && typeof bridge().sendChat === "function");
    var voiceBtn = (canChat && state.voiceAvailable && typeof bridge().startVoice === "function")
      ? '<button id="chat-voice-btn" class="btn-chat-voice' + (state.voiceListening ? " is-listening" : "") + '" data-chat-voice="1" type="button">' +
          (state.voiceListening ? "⏹ Stopp" : "🎤 Snakk") +
        '</button>'
      : "";
    var sendDisabled = (!canChat || state.chatSending || !state.chatDraft.trim()) ? " disabled" : "";
    var composerHtml = canChat
      ? (
        '<div id="chat-composer" class="chat-composer">' +
          '<input id="chat-input" class="chat-input" type="text" placeholder="Skriv her, f.eks. Legg til legetime torsdag kl. 14…" value="' + Core.escapeHtml(state.chatDraft) + '" />' +
          voiceBtn +
          '<button id="chat-send-btn" class="btn-chat-send" data-chat-send="1"' + sendDisabled + ' type="button">Send</button>' +
        '</div>' +
        '<div class="chat-chips">' +
          '<button class="chat-chip" data-chat-chip="Legg til i kalenderen: " type="button">📅 Legg til avtale</button>' +
          '<button class="chat-chip" data-chat-chip="Når skjer neste reise?" type="button">✈️ Neste reise</button>' +
          '<button class="chat-chip" data-chat-chip="Gi beskjed til Svein: " type="button">💬 Beskjed til Svein</button>' +
        '</div>'
      )
      : '<div id="chat-composer" class="chat-banner">Oppdatering av tavlen trengs før du kan skrive meldinger her.</div>';

    return (
      composerHtml +
      '<div id="chat-status" class="chat-status">' + renderChatStatusHtml() + '</div>' +
      '<div id="chat-history" class="chat-history">' + renderChatHistoryHtml(page) + '</div>'
    );
  }

  function syncChatInPlace() {
    var statusEl = document.getElementById("chat-status");
    var histEl = document.getElementById("chat-history");
    if (!statusEl || !histEl) return false;
    try {
      statusEl.innerHTML = renderChatStatusHtml();
      histEl.innerHTML = renderChatHistoryHtml(state.focusPage);
      var sendBtn = document.getElementById("chat-send-btn");
      if (sendBtn) {
        sendBtn.disabled = state.chatSending || !state.chatDraft.trim();
      }
      var voiceBtn = document.getElementById("chat-voice-btn");
      if (voiceBtn) {
        voiceBtn.classList.toggle("is-listening", state.voiceListening);
        voiceBtn.textContent = state.voiceListening ? "⏹ Stopp" : "🎤 Snakk";
      }
      return true;
    } catch (_) {
      histEl.innerHTML = '<div class="empty-calm">Kunne ikke vise samtalen akkurat nå.</div>';
      return false;
    }
  }

  function submitChat() {
    var inputEl = document.getElementById("chat-input");
    var text = (inputEl ? inputEl.value : state.chatDraft).trim();
    if (!text || state.chatSending) return;
    stopVoiceIfActive();
    if (!bridge() || typeof bridge().sendChat !== "function") {
      state.chatNotice = "Oppdatering av tavlen trengs før du kan sende meldinger.";
      syncChatInPlace();
      return;
    }
    state.chatSending = true;
    state.chatNotice = null;
    state.chatDraft = "";
    state.focusPage = 0;
    state.chatOptimistic = {
      id: -Date.now(),
      sender: "dad",
      body: text,
      created_at: Math.floor(Date.now() / 1000)
    };
    if (inputEl) {
      inputEl.value = "";
    }
    syncChatInPlace();
    try {
      bridge().sendChat(text);
    } catch (_) {
      state.chatSending = false;
      state.chatOptimistic = null;
      state.chatNotice = "Kunne ikke sende akkurat nå — prøv igjen om litt.";
      syncChatInPlace();
    }
  }

  function renderPager(totalItems, pageSize) {
    var totalPages = Math.max(1, Math.ceil(totalItems / pageSize));
    if (totalPages <= 1) return "";
    return (
      '<div class="pager-bar">' +
        '<button class="btn-page" data-page-delta="-1"' + (state.focusPage <= 0 ? " disabled" : "") + ' type="button">← Forrige</button>' +
        '<span style="font-size:22px">Side ' + (state.focusPage + 1) + ' av ' + totalPages + '</span>' +
        '<button class="btn-page" data-page-delta="1"' + (state.focusPage >= totalPages - 1 ? " disabled" : "") + ' type="button">Neste →</button>' +
      '</div>'
    );
  }

  function loadSudokuStore() {
    try {
      if (typeof window.localStorage === "undefined") return { lastDiff: "easy", days: {} };
      var raw = window.localStorage.getItem(SUDOKU_STORAGE_KEY);
      if (!raw) return { lastDiff: "easy", days: {} };
      var parsed = JSON.parse(raw);
      if (!parsed || typeof parsed !== "object") return { lastDiff: "easy", days: {} };
      if (!parsed.days || typeof parsed.days !== "object") parsed.days = {};
      return parsed;
    } catch (_) {
      return { lastDiff: "easy", days: {} };
    }
  }

  function saveSudokuStore(store) {
    try {
      if (typeof window.localStorage === "undefined") return;
      var keys = Object.keys(store.days || {}).sort();
      while (keys.length > 7) {
        delete store.days[keys.shift()];
      }
      window.localStorage.setItem(SUDOKU_STORAGE_KEY, JSON.stringify(store));
    } catch (_) {}
  }

  function persistCurrentSudoku() {
    var sdk = state.sudoku;
    if (!sdk.dayKey || !sdk.puzzle) return;
    var store = loadSudokuStore();
    store.lastDiff = sdk.diff;
    if (!store.days[sdk.dayKey]) store.days[sdk.dayKey] = {};
    store.days[sdk.dayKey][sdk.diff] = {
      puzzle: sdk.puzzle,
      values: sdk.values.slice(),
      notes: sdk.notes.slice(),
      solved: Boolean(sdk.solved)
    };
    saveSudokuStore(store);
    sdk.completedToday[sdk.diff] = Boolean(sdk.solved);
  }

  function refreshSudokuCompletedToday(dayKey) {
    var store = loadSudokuStore();
    var dayData = (store.days && store.days[dayKey]) || {};
    state.sudoku.completedToday = {
      easy: Boolean(dayData.easy && dayData.easy.solved),
      medium: Boolean(dayData.medium && dayData.medium.solved),
      hard: Boolean(dayData.hard && dayData.hard.solved)
    };
  }

  function ensureSudokuBank(diff, onDone) {
    if (window.DadboardSudokuBanks && typeof window.DadboardSudokuBanks[diff] === "string") {
      onDone(null, window.DadboardSudokuBanks[diff]);
      return;
    }
    if (sudokuScriptQueue[diff]) {
      sudokuScriptQueue[diff].push(onDone);
      return;
    }
    var meta = null;
    for (var i = 0; i < Sudoku.DIFFICULTIES.length; i++) {
      if (Sudoku.DIFFICULTIES[i].key === diff) meta = Sudoku.DIFFICULTIES[i];
    }
    if (!meta || !document.createElement) {
      onDone(new Error("missing puzzle bank"));
      return;
    }
    sudokuScriptQueue[diff] = [onDone];
    var script = document.createElement("script");
    script.src = meta.file;
    script.onload = function () {
      var cbs = sudokuScriptQueue[diff] || [];
      delete sudokuScriptQueue[diff];
      var bank = window.DadboardSudokuBanks && window.DadboardSudokuBanks[diff];
      for (var k = 0; k < cbs.length; k++) {
        cbs[k](bank ? null : new Error("empty bank"), bank || null);
      }
    };
    script.onerror = function () {
      var cbs = sudokuScriptQueue[diff] || [];
      delete sudokuScriptQueue[diff];
      for (var k = 0; k < cbs.length; k++) {
        cbs[k](new Error("load error"), null);
      }
    };
    (document.head || document.body).appendChild(script);
  }

  function sudokuDiffLabel(diff) {
    if (diff === "medium") return "Middels";
    if (diff === "hard") return "Vanskelig";
    return "Lett";
  }

  function openSudokuDifficulty(diff) {
    if (!Sudoku) {
      state.sudoku.error = "Sudoku er ikke klar akkurat nå.";
      syncSudokuInPlace();
      return;
    }
    var targetDiff = (diff === "medium" || diff === "hard") ? diff : "easy";
    var nowMs = Date.now();
    var trusted = Core.isClockTrusted(nowMs);
    var dayKey = Sudoku.getLocalDayKey(nowMs, trusted);
    refreshSudokuCompletedToday(dayKey);

    state.sudoku.diff = targetDiff;
    state.sudoku.dayKey = dayKey;
    state.sudoku.loading = true;
    state.sudoku.error = null;
    state.sudoku.resetArmedUntilMs = 0;
    state.sudoku.notice = null;
    syncSudokuInPlace();

    ensureSudokuBank(targetDiff, function (err, bankStr) {
      // Ignore stale callback if user switched difficulty before load completed
      if (state.sudoku.diff !== targetDiff) return;
      state.sudoku.loading = false;
      if (err || !bankStr) {
        state.sudoku.error = "Kunne ikke åpne dagens Sudoku akkurat nå.";
        syncSudokuInPlace();
        return;
      }
      var count = Math.floor(bankStr.length / 81);
      var dailyIdx = Sudoku.getDailyIndex(nowMs, count, trusted);
      var puzzle = Sudoku.extractPuzzle(bankStr, dailyIdx);
      var solution = puzzle ? Sudoku.solveSudoku(puzzle) : null;
      if (!puzzle || !solution) {
        state.sudoku.error = "Kunne ikke lese dagens brett.";
        syncSudokuInPlace();
        return;
      }

      var store = loadSudokuStore();
      var saved = store.days && store.days[dayKey] && store.days[dayKey][targetDiff];
      var values = new Array(81);
      var notes = new Array(81);
      var solved = false;
      if (saved && saved.puzzle === puzzle && Array.isArray(saved.values) && saved.values.length === 81) {
        for (var i = 0; i < 81; i++) {
          values[i] = Number(saved.values[i]) || 0;
          notes[i] = (Array.isArray(saved.notes) && Number(saved.notes[i])) || 0;
        }
        solved = Boolean(saved.solved) || Sudoku.isSolved(values, solution);
      } else {
        for (var j = 0; j < 81; j++) {
          values[j] = Number(puzzle.charAt(j)) || 0;
          notes[j] = 0;
        }
      }

      state.sudoku.puzzle = puzzle;
      state.sudoku.solution = solution;
      state.sudoku.values = values;
      state.sudoku.notes = notes;
      state.sudoku.undoStack = [];
      state.sudoku.solved = solved;
      state.sudoku.pencilMode = false;
      state.sudoku.resetArmedUntilMs = 0;
      state.sudoku.selected = null;
      if (!solved) {
        for (var e = 0; e < 81; e++) {
          if (values[e] === 0) {
            state.sudoku.selected = e;
            break;
          }
        }
      }
      persistCurrentSudoku();
      syncSudokuInPlace();
    });
  }

  function pushSudokuUndo() {
    var sdk = state.sudoku;
    sdk.undoStack.push({
      values: sdk.values.slice(),
      notes: sdk.notes.slice()
    });
    if (sdk.undoStack.length > 100) {
      sdk.undoStack.shift();
    }
  }

  function handleSudokuDigit(digit) {
    var sdk = state.sudoku;
    if (!sdk.puzzle || sdk.loading) return;
    sdk.resetArmedUntilMs = 0;
    if (sdk.selected == null) {
      sdk.notice = "Trykk på en rute i brettet først.";
      syncSudokuInPlace();
      return;
    }
    var idx = sdk.selected;
    if (sdk.puzzle.charAt(idx) !== "0") {
      sdk.notice = "Fast rute — velg en annen rute for å skrive.";
      syncSudokuInPlace();
      return;
    }

    if (sdk.pencilMode) {
      if (sdk.values[idx] !== 0) {
        sdk.notice = "Trykk Visk ut hvis du vil legge inn blyantnotater i ruten.";
        syncSudokuInPlace();
        return;
      }
      pushSudokuUndo();
      sdk.notes[idx] = (sdk.notes[idx] || 0) ^ (1 << digit);
      sdk.notice = null;
      persistCurrentSudoku();
      syncSudokuInPlace();
      return;
    }

    if (sdk.values[idx] === digit && sdk.notes[idx] === 0) {
      sdk.notice = null;
      syncSudokuInPlace();
      return;
    }
    pushSudokuUndo();
    sdk.values[idx] = digit;
    sdk.notes[idx] = 0;
    Sudoku.prunePeerNotes(sdk.notes, idx, digit);
    sdk.solved = Sudoku.isSolved(sdk.values, sdk.solution);
    sdk.notice = null;
    persistCurrentSudoku();
    syncSudokuInPlace();
  }

  function handleSudokuErase() {
    var sdk = state.sudoku;
    if (!sdk.puzzle || sdk.loading) return;
    sdk.resetArmedUntilMs = 0;
    if (sdk.selected == null) {
      sdk.notice = "Trykk på en rute du vil tømme først.";
      syncSudokuInPlace();
      return;
    }
    var idx = sdk.selected;
    if (sdk.puzzle.charAt(idx) !== "0") {
      sdk.notice = "Fast rute kan ikke viskes ut.";
      syncSudokuInPlace();
      return;
    }
    if (sdk.values[idx] === 0 && sdk.notes[idx] === 0) return;
    pushSudokuUndo();
    sdk.values[idx] = 0;
    sdk.notes[idx] = 0;
    sdk.solved = false;
    sdk.notice = null;
    persistCurrentSudoku();
    syncSudokuInPlace();
  }

  function handleSudokuUndo() {
    var sdk = state.sudoku;
    if (!sdk.puzzle || !sdk.undoStack.length) return;
    sdk.resetArmedUntilMs = 0;
    var prev = sdk.undoStack.pop();
    sdk.values = prev.values;
    sdk.notes = prev.notes;
    sdk.solved = Sudoku.isSolved(sdk.values, sdk.solution);
    sdk.notice = "Angret siste trekk.";
    persistCurrentSudoku();
    syncSudokuInPlace();
  }

  function handleSudokuHint() {
    var sdk = state.sudoku;
    if (!sdk.puzzle || !sdk.solution || sdk.loading) return;
    sdk.resetArmedUntilMs = 0;
    if (sdk.solved) return;

    var target = null;
    if (sdk.selected != null && sdk.puzzle.charAt(sdk.selected) === "0") {
      var expected = Number(sdk.solution.charAt(sdk.selected));
      if (sdk.values[sdk.selected] !== expected) {
        target = sdk.selected;
      }
    }
    if (target == null) {
      for (var i = 0; i < 81; i++) {
        if (sdk.puzzle.charAt(i) === "0" && sdk.values[i] !== Number(sdk.solution.charAt(i))) {
          target = i;
          break;
        }
      }
    }
    if (target == null) return;

    pushSudokuUndo();
    var answer = Number(sdk.solution.charAt(target));
    sdk.selected = target;
    sdk.values[target] = answer;
    sdk.notes[target] = 0;
    Sudoku.prunePeerNotes(sdk.notes, target, answer);
    sdk.solved = Sudoku.isSolved(sdk.values, sdk.solution);
    sdk.notice = sdk.solved ? null : "La inn riktig tall i ruten.";
    persistCurrentSudoku();
    syncSudokuInPlace();
  }

  function handleSudokuReset() {
    var sdk = state.sudoku;
    if (!sdk.puzzle || sdk.loading) return;
    var now = Date.now();
    if (!sdk.resetArmedUntilMs || now >= sdk.resetArmedUntilMs) {
      sdk.resetArmedUntilMs = now + 5000;
      sdk.notice = "Trykk «Trykk igjen» innen 5 sek for å tømme brettet.";
      syncSudokuInPlace();
      setTimeout(function () {
        if (state.sudoku.resetArmedUntilMs && Date.now() >= state.sudoku.resetArmedUntilMs) {
          state.sudoku.resetArmedUntilMs = 0;
          if (state.focusZone === "sudoku") syncSudokuInPlace();
        }
      }, 5100);
      return;
    }
    sdk.resetArmedUntilMs = 0;
    pushSudokuUndo();
    for (var i = 0; i < 81; i++) {
      sdk.values[i] = Number(sdk.puzzle.charAt(i)) || 0;
      sdk.notes[i] = 0;
    }
    sdk.solved = false;
    sdk.notice = "Brettet er startet på nytt.";
    persistCurrentSudoku();
    syncSudokuInPlace();
  }

  function renderSudokuHtml() {
    var sdk = state.sudoku;
    if (sdk.error) {
      return '<div id="sudoku-root" class="empty-calm">' + Core.escapeHtml(sdk.error) + '</div>';
    }
    if (sdk.loading || !sdk.puzzle) {
      return '<div id="sudoku-root" class="empty-calm">Laster dagens Sudoku…</div>';
    }

    var conflicts = Sudoku.findConflicts(sdk.values);
    var remaining = Sudoku.countRemainingDigits(sdk.values);
    var sel = sdk.selected;
    var selDigit = (sel != null && sdk.values[sel] > 0) ? sdk.values[sel] : 0;

    var cellsHtml = "";
    for (var i = 0; i < 81; i++) {
      var r = Math.floor(i / 9);
      var c = i % 9;
      var val = sdk.values[i];
      var isGiven = sdk.puzzle.charAt(i) !== "0";
      var cls = "sdk-cell";
      if (isGiven) cls += " is-given";
      if (c === 2 || c === 5) cls += " box-right";
      if (r === 2 || r === 5) cls += " box-bottom";
      if (c === 8) cls += " col-last";
      if (r === 8) cls += " row-last";
      if (i === sel) {
        cls += " is-selected";
      } else if (selDigit && val === selDigit) {
        cls += " is-same-digit";
      } else if (sel != null && Sudoku.isPeer(sel, i)) {
        cls += " is-peer";
      }
      if (conflicts[i]) cls += " is-conflict";

      var inner = "";
      if (val > 0) {
        inner = String(val);
      } else if (sdk.notes[i]) {
        var mask = sdk.notes[i];
        var noteParts = '<span class="sdk-notes">';
        for (var d = 1; d <= 9; d++) {
          var has = (mask & (1 << d)) !== 0;
          noteParts += '<span class="sdk-note' + (has && selDigit === d ? " is-match" : "") + '">' + (has ? String(d) : "") + '</span>';
        }
        noteParts += '</span>';
        inner = noteParts;
      }

      cellsHtml += '<button class="' + cls + '" data-sdk-cell="' + i + '" type="button">' + inner + '</button>';
    }

    var diffBtns = Sudoku.DIFFICULTIES.map(function (d) {
      var done = Boolean(sdk.completedToday[d.key]);
      var active = sdk.diff === d.key;
      var cls = "sdk-diff-btn" + (active ? " active" : "") + (done ? " is-done" : "");
      return (
        '<button class="' + cls + '" data-sdk-diff="' + d.key + '" type="button">' +
          Core.escapeHtml(d.label + (done ? " ✓" : "")) +
        '</button>'
      );
    }).join("");

    var numBtns = "";
    for (var n = 1; n <= 9; n++) {
      var rem = remaining[n];
      var doneNum = rem <= 0 && !sdk.pencilMode;
      var nCls = "sdk-num-btn" + (doneNum ? " is-complete" : "") + (sdk.pencilMode ? " is-pencil-on" : "");
      var subLabel = sdk.pencilMode ? "notat" : (rem > 0 ? (rem + " igjen") : "✓");
      numBtns += (
        '<button class="' + nCls + '" data-sdk-digit="' + n + '" type="button">' +
          '<span>' + n + '</span>' +
          '<span class="sdk-rem">' + subLabel + '</span>' +
        '</button>'
      );
    }

    var resetArmed = sdk.resetArmedUntilMs && Date.now() < sdk.resetArmedUntilMs;
    var hasConflicts = Object.keys(conflicts).length > 0;
    var statusCls = "sdk-status";
    var statusText = "";
    if (sdk.solved) {
      statusCls += " is-solved";
      statusText = "✓ Flott jobbet! Du løste dagens " + sudokuDiffLabel(sdk.diff).toLowerCase() + "-sudoku.";
    } else if (sdk.notice) {
      if (resetArmed) statusCls += " is-warn";
      statusText = sdk.notice;
    } else if (hasConflicts) {
      statusCls += " is-warn";
      statusText = "To like tall i samme rad, kolonne eller boks er markert.";
    } else if (sdk.pencilMode) {
      statusText = "Blyant er på — trykk tall for å sette små notater i ruten.";
    } else {
      statusText = "Dagens " + sudokuDiffLabel(sdk.diff) + " · Trykk en rute og deretter et tall.";
    }

    return (
      '<div id="sudoku-root" class="sudoku-layout">' +
        '<div class="sudoku-board-wrap">' +
          '<div class="sudoku-grid">' + cellsHtml + '</div>' +
        '</div>' +
        '<div class="sudoku-panel">' +
          '<div class="sdk-diff-row">' + diffBtns + '</div>' +
          '<div class="sdk-numpad">' + numBtns + '</div>' +
          '<div class="sdk-actions-primary">' +
            '<button class="sdk-action-btn' + (sdk.pencilMode ? " is-pencil-active" : "") + '" data-sdk-pencil="1" type="button">' +
              (sdk.pencilMode ? "✏️ Blyant: På" : "✏️ Blyant: Av") +
            '</button>' +
            '<button class="sdk-action-btn" data-sdk-erase="1" type="button">⌫ Visk ut</button>' +
          '</div>' +
          '<div class="sdk-actions-secondary">' +
            '<button class="sdk-action-btn" data-sdk-undo="1"' + (sdk.undoStack.length ? "" : " disabled") + ' type="button">↩ Angre</button>' +
            '<button class="sdk-action-btn" data-sdk-hint="1"' + (sdk.solved ? " disabled" : "") + ' type="button">💡 Hint</button>' +
            '<button class="sdk-action-btn' + (resetArmed ? " is-reset-armed" : "") + '" data-sdk-reset="1" type="button">' +
              (resetArmed ? "Trykk igjen" : "↺ På nytt") +
            '</button>' +
          '</div>' +
          '<div class="' + statusCls + '">' + Core.escapeHtml(statusText) + '</div>' +
        '</div>' +
      '</div>'
    );
  }

  function syncSudokuInPlace() {
    if (state.focusZone !== "sudoku") return false;
    var el = document.getElementById("focus-content");
    if (!el) return false;
    try {
      el.innerHTML = renderSudokuHtml();
      return true;
    } catch (_) {
      el.innerHTML = '<div id="sudoku-root" class="empty-calm">Kunne ikke vise Sudoku akkurat nå.</div>';
      return false;
    }
  }

  function renderAll() {
    renderClockAndNight();

    var chatReady = isChatReady();
    var topChatBtn = document.getElementById("btn-open-chat");
    if (topChatBtn) topChatBtn.classList.toggle("hidden", !chatReady);
    var railChatBtn = document.getElementById("rail-tab-chat");
    if (railChatBtn) railChatBtn.classList.toggle("hidden", !chatReady);
    if (state.focusZone === "chat" && !chatReady) {
      stopVoiceIfActive();
      state.focusZone = null;
      state.focusPage = 0;
    }

    var tvPill = document.getElementById("tv-status-pill");
    tvPill.textContent = (Date.now() < state.tvLockedUntilMs && state.tvBusyLabel)
      ? state.tvBusyLabel
      : Core.formatTvStatus(state.tvStatus);

    var overviewEl = document.getElementById("overview-grid");
    var focusEl = document.getElementById("focus-shell");
    var stageEl = document.querySelector && document.querySelector(".focus-stage");
    if (stageEl) {
      stageEl.classList.toggle("is-sudoku", state.focusZone === "sudoku");
    }

    if (!state.focusZone) {
      overviewEl.classList.remove("hidden");
      focusEl.classList.add("hidden");
      var sits = state.board.situations || [];
      var msgs = state.board.messages || [];
      var evCount = (state.board.events || []).length;
      var unseenSits = sits.filter(function (s) { return !s.acked_at; }).length;
      var hiddenUnseenSits = sits.slice(1).filter(function (s) { return !s.acked_at; }).length;
      var unseenMsgs = msgs.filter(function (m) { return !m.acked_at; }).length;
      var hiddenUnseenMsgs = msgs.slice(2).filter(function (m) { return !m.acked_at; }).length;
      var expSit = document.getElementById("btn-expand-situations");
      if (expSit) expSit.textContent = hiddenUnseenSits > 0 ? ("Åpne (" + unseenSits + ")") : "Åpne";
      var expMsg = document.getElementById("btn-expand-messages");
      if (expMsg) expMsg.textContent = hiddenUnseenMsgs > 0 ? ("Åpne (" + unseenMsgs + ")") : "Åpne";
      var expEv = document.getElementById("btn-expand-schedule");
      if (expEv) expEv.textContent = evCount > 3 ? ("Åpne (" + evCount + ")") : "Åpne";
      var ok1 = renderBoundary("zone-situations", function () { return renderSituationsHtml(1, 0); });
      var ok2 = renderBoundary("zone-schedule", function () { return renderScheduleHtml(3, 0); });
      var ok3 = renderBoundary("zone-messages", function () { return renderMessagesHtml(2, 0, false); });
      var ok4 = renderBoundary("zone-tv", function () { return renderTvHtml(); });
      return ok1 && ok2 && ok3 && ok4;
    } else {
      overviewEl.classList.add("hidden");
      focusEl.classList.remove("hidden");
      document.getElementById("focus-title").textContent = ZONE_TITLES[state.focusZone] || "";
      document.querySelectorAll(".rail-tab").forEach(function (btn) {
        btn.classList.toggle("active", btn.getAttribute("data-focus") === state.focusZone);
      });
      if (state.focusZone === "chat" && document.getElementById("chat-composer")) {
        return syncChatInPlace();
      }
      if (state.focusZone === "sudoku" && document.getElementById("sudoku-root")) {
        return true;
      }
      var okFocus = renderBoundary("focus-content", function () {
        if (state.focusZone === "situations") {
          return renderSituationsHtml(2, state.focusPage) + renderPager((state.board.situations || []).length, 2);
        }
        if (state.focusZone === "schedule") {
          return renderScheduleHtml(4, state.focusPage) + renderPager((state.board.events || []).length, 4);
        }
        if (state.focusZone === "messages") {
          return renderMessagesHtml(2, state.focusPage, true) + renderPager((state.board.messages || []).length, 2);
        }
        if (state.focusZone === "sudoku") {
          return renderSudokuHtml();
        }
        if (state.focusZone === "chat") {
          return renderChatFullHtml(state.focusPage);
        }
        return renderTvHtml();
      });
      return okFocus;
    }
  }

  function handleAck(kind, id) {
    var list = kind === "situation" ? state.board.situations : state.board.messages;
    var nowSec = Math.floor(Date.now() / 1000);
    for (var i = 0; i < list.length; i++) {
      if (String(list[i].id) === String(id)) {
        list[i].acked_at = list[i].acked_at || nowSec;
      }
    }
    renderAll();
    var ackBtn = document.querySelector('[data-ack-kind="' + kind + '"][data-ack-id="' + id + '"]');
    if (ackBtn) {
      ackBtn.classList.add("just-acked");
    }
    if (bridge() && typeof bridge().ackItem === "function") {
      try { bridge().ackItem(kind, Number(id)); } catch (_) {}
    }
  }

  function lockTvButtons(label, channelNum, isEscape) {
    state.tvLockedUntilMs = Date.now() + 4500;
    state.tvBusyLabel = label;
    state.tvTuningChannel = channelNum || null;
    state.tvTuningEscape = Boolean(isEscape);
    renderAll();
    setTimeout(function () {
      if (Date.now() >= state.tvLockedUntilMs - 50) {
        state.tvLockedUntilMs = 0;
        state.tvBusyLabel = null;
        state.tvTuningChannel = null;
        state.tvTuningEscape = false;
        renderAll();
      }
    }, 4500);
  }

  // Instant tactile visual feedback on first finger contact (touchstart + pointerdown)
  // Kept visible for >=220ms so even a brief dry-finger tap is unmistakably confirmed.
  function markPressed(ev) {
    var btn = ev.target && ev.target.closest && ev.target.closest("button");
    if (btn && !btn.disabled) {
      btn.classList.add("is-pressed");
      setTimeout(function () {
        btn.classList.remove("is-pressed");
      }, 220);
    }
  }
  document.addEventListener("pointerdown", markPressed, { passive: true });
  document.addEventListener("touchstart", markPressed, { passive: true });

  document.addEventListener("input", function (ev) {
    if (ev.target && ev.target.id === "chat-input") {
      state.chatDraft = ev.target.value || "";
      state.chatNotice = null;
      resetIdleTimer();
      var sendBtn = document.getElementById("chat-send-btn");
      if (sendBtn) {
        sendBtn.disabled = state.chatSending || !state.chatDraft.trim();
      }
    }
  });

  document.addEventListener("keydown", function (ev) {
    if (ev.target && ev.target.id === "chat-input") {
      resetIdleTimer();
      if (ev.key === "Enter") {
        ev.preventDefault();
        submitChat();
      }
      return;
    }
    if (state.focusZone === "sudoku" && state.sudoku.puzzle && !state.sudoku.loading) {
      if (ev.key >= "1" && ev.key <= "9") {
        ev.preventDefault();
        resetIdleTimer();
        handleSudokuDigit(Number(ev.key));
      } else if (ev.key === "Backspace" || ev.key === "Delete" || ev.key === "0") {
        ev.preventDefault();
        resetIdleTimer();
        handleSudokuErase();
      } else if (ev.key === "ArrowUp" || ev.key === "ArrowDown" || ev.key === "ArrowLeft" || ev.key === "ArrowRight") {
        ev.preventDefault();
        resetIdleTimer();
        var cur = state.sudoku.selected != null ? state.sudoku.selected : 0;
        var r = Math.floor(cur / 9);
        var c = cur % 9;
        if (ev.key === "ArrowUp") r = (r + 8) % 9;
        if (ev.key === "ArrowDown") r = (r + 1) % 9;
        if (ev.key === "ArrowLeft") c = (c + 8) % 9;
        if (ev.key === "ArrowRight") c = (c + 1) % 9;
        state.sudoku.selected = r * 9 + c;
        state.sudoku.resetArmedUntilMs = 0;
        syncSudokuInPlace();
      }
    }
  });

  document.addEventListener("click", function (ev) {
    if (ev.target && ev.target.id === "night-dim") {
      // Tap-to-wake during night mode for 2 minutes
      state.nightAwakeUntilMs = Date.now() + 120000;
      renderClockAndNight();
      return;
    }
    var target = ev.target.closest("button");
    if (!target) return;

    var isFastSudokuTap =
      target.getAttribute("data-sdk-cell") != null ||
      target.getAttribute("data-sdk-digit") != null ||
      target.getAttribute("data-sdk-pencil") != null ||
      target.getAttribute("data-sdk-erase") != null ||
      target.getAttribute("data-sdk-undo") != null ||
      target.getAttribute("data-sdk-hint") != null;
    if (!debouncedTap(isFastSudokuTap ? SUDOKU_DEBOUNCE_MS : DEBOUNCE_MS)) return;

    if (target.id === "btn-back-overview") {
      stopVoiceIfActive();
      setTimeout(function () {
        state.focusZone = null;
        state.focusPage = 0;
        resetIdleTimer();
        renderAll();
      }, 90);
      return;
    }
    var focus = target.getAttribute("data-focus");
    if (focus) {
      if (focus !== "chat") stopVoiceIfActive();
      setTimeout(function () {
        state.focusZone = focus;
        state.focusPage = 0;
        resetIdleTimer();
        if (focus === "sudoku") {
          var nowMs = Date.now();
          var todayKey = Sudoku ? Sudoku.getLocalDayKey(nowMs, Core.isClockTrusted(nowMs)) : "default";
          var store = loadSudokuStore();
          var preferredDiff = state.sudoku.puzzle && state.sudoku.dayKey === todayKey
            ? state.sudoku.diff
            : (store.lastDiff || "easy");
          renderAll();
          if (!state.sudoku.puzzle || state.sudoku.dayKey !== todayKey) {
            openSudokuDifficulty(preferredDiff);
          } else {
            refreshSudokuCompletedToday(todayKey);
            syncSudokuInPlace();
          }
        } else {
          renderAll();
        }
      }, 90);
      return;
    }
    var sdkDiff = target.getAttribute("data-sdk-diff");
    if (sdkDiff) {
      openSudokuDifficulty(sdkDiff);
      return;
    }
    var sdkCell = target.getAttribute("data-sdk-cell");
    if (sdkCell != null) {
      state.sudoku.selected = Number(sdkCell);
      state.sudoku.resetArmedUntilMs = 0;
      state.sudoku.notice = null;
      syncSudokuInPlace();
      return;
    }
    var sdkDigit = target.getAttribute("data-sdk-digit");
    if (sdkDigit != null) {
      handleSudokuDigit(Number(sdkDigit));
      return;
    }
    if (target.getAttribute("data-sdk-pencil")) {
      state.sudoku.pencilMode = !state.sudoku.pencilMode;
      state.sudoku.resetArmedUntilMs = 0;
      state.sudoku.notice = null;
      syncSudokuInPlace();
      return;
    }
    if (target.getAttribute("data-sdk-erase")) {
      handleSudokuErase();
      return;
    }
    if (target.getAttribute("data-sdk-undo")) {
      handleSudokuUndo();
      return;
    }
    if (target.getAttribute("data-sdk-hint")) {
      handleSudokuHint();
      return;
    }
    if (target.getAttribute("data-sdk-reset")) {
      handleSudokuReset();
      return;
    }
    var delta = target.getAttribute("data-page-delta");
    if (delta) {
      state.focusPage = Math.max(0, state.focusPage + Number(delta));
      renderAll();
      return;
    }
    if (target.getAttribute("data-chat-send")) {
      submitChat();
      return;
    }
    if (target.getAttribute("data-chat-voice")) {
      if (state.voiceListening) {
        stopVoiceIfActive();
        state.chatNotice = null;
        syncChatInPlace();
      } else if (bridge() && typeof bridge().startVoice === "function") {
        state.voiceListening = true;
        state.chatNotice = null;
        syncChatInPlace();
        try {
          bridge().startVoice();
        } catch (_) {
          state.voiceListening = false;
          state.chatNotice = "Kunne ikke starte mikrofonen akkurat nå.";
          syncChatInPlace();
        }
      }
      return;
    }
    var chipText = target.getAttribute("data-chat-chip");
    if (chipText) {
      state.chatDraft = chipText;
      state.chatNotice = null;
      var inputEl = document.getElementById("chat-input");
      if (inputEl) {
        inputEl.value = chipText;
        if (typeof inputEl.focus === "function") inputEl.focus();
      }
      syncChatInPlace();
      return;
    }
    var ackKind = target.getAttribute("data-ack-kind");
    if (ackKind) {
      handleAck(ackKind, target.getAttribute("data-ack-id"));
      return;
    }
    var tvCh = target.getAttribute("data-tv-ch");
    if (tvCh) {
      var name = target.getAttribute("data-tv-name") || ("kanal " + tvCh);
      lockTvButtons("Bytter til " + name + "…", tvCh, false);
      if (bridge() && typeof bridge().tvTune === "function") {
        try { bridge().tvTune(Number(tvCh)); } catch (_) {}
      }
      return;
    }
    if (target.getAttribute("data-tv-escape")) {
      lockTvButtons("Går til vanlig TV…", null, true);
      if (bridge() && typeof bridge().tvEscape === "function") {
        try { bridge().tvEscape(); } catch (_) {}
      }
    }
  });

  // Two-phase JSON commit entrypoint invoked by native :ops -> WebView
  window.DadboardApp = {
    receiveBoardJson: function (rawJson) {
      var parsed;
      try {
        parsed = typeof rawJson === "string" ? JSON.parse(rawJson) : rawJson;
      } catch (_) {
        // Poison JSON: preserve existing board and do NOT ackDataRender!
        return false;
      }
      var check = Core.validateBoardSnapshot(parsed);
      if (!check.ok) {
        return false;
      }
      var prevBoard = state.board;
      var prevServerHasChat = state.serverHasChat;
      state.serverHasChat = Array.isArray(parsed.chat_messages);
      state.board = parsed;
      if (!Array.isArray(state.board.chat_messages)) {
        state.board.chat_messages = [];
      }
      if (state.chatOptimistic && state.board.chat_messages.length > 0) {
        var top = state.board.chat_messages[0];
        if (top.sender === "assistant" || top.body === state.chatOptimistic.body) {
          state.chatOptimistic = null;
          state.chatSending = false;
        }
      }
      state.lastSyncMs = Date.now();
      var allClean = renderAll();
      if (allClean) {
        if (bridge() && typeof bridge().ackDataRender === "function") {
          bridge().ackDataRender(parsed.content_hash);
        }
        return true;
      } else {
        // One or more quadrants failed to render cleanly -> do NOT overwrite last_good_data.json
        state.board = prevBoard;
        state.serverHasChat = prevServerHasChat;
        return false;
      }
    },
    onChatSendResult: function (ok) {
      state.chatSending = false;
      if (!ok) {
        if (state.chatOptimistic && state.chatOptimistic.body && !state.chatDraft) {
          state.chatDraft = state.chatOptimistic.body;
          var inputEl = document.getElementById("chat-input");
          if (inputEl) inputEl.value = state.chatDraft;
        }
        state.chatOptimistic = null;
        state.chatNotice = "Venter på nett — prøv å sende igjen om litt.";
      }
      if (state.focusZone === "chat") {
        syncChatInPlace();
      }
    },
    setVoiceAvailable: function (avail) {
      state.voiceAvailable = Boolean(avail);
      if (state.focusZone === "chat") {
        var el = document.getElementById("focus-content");
        if (el) el.innerHTML = renderChatFullHtml(state.focusPage);
      }
    },
    onVoicePartial: function (text) {
      if (typeof text !== "string") return;
      state.chatDraft = text;
      resetIdleTimer();
      var inputEl = document.getElementById("chat-input");
      if (inputEl) inputEl.value = text;
      var sendBtn = document.getElementById("chat-send-btn");
      if (sendBtn) sendBtn.disabled = state.chatSending || !text.trim();
    },
    onVoiceResult: function (text) {
      state.voiceListening = false;
      if (typeof text === "string" && text.trim()) {
        state.chatDraft = text.trim();
        state.chatNotice = "Hørte deg! Trykk Send hvis teksten ser riktig ut.";
        var inputEl = document.getElementById("chat-input");
        if (inputEl) inputEl.value = state.chatDraft;
      } else {
        state.chatNotice = "Hørte ikke noe tydelig — prøv igjen eller skriv i feltet.";
      }
      resetIdleTimer();
      if (state.focusZone === "chat") {
        syncChatInPlace();
      }
    },
    onVoiceError: function () {
      state.voiceListening = false;
      state.chatNotice = "Hørte ikke helt — prøv igjen eller skriv i feltet.";
      resetIdleTimer();
      if (state.focusZone === "chat") {
        syncChatInPlace();
      }
    },
    setOnline: function (isOnline) {
      state.online = Boolean(isOnline);
      renderClockAndNight();
    },
    setTvStatus: function (statusObj) {
      state.tvStatus = statusObj || { state: "unreachable" };
      state.tvLockedUntilMs = 0;
      state.tvBusyLabel = null;
      state.tvTuningChannel = null;
      state.tvTuningEscape = false;
      renderAll();
    },
    getState: function () {
      return state;
    }
  };

  if (bridge() && typeof bridge().isVoiceAvailable === "function") {
    try { state.voiceAvailable = Boolean(bridge().isVoiceAvailable()); } catch (_) {}
  }

  renderAll();
  setInterval(renderClockAndNight, 5000);

  if (bridge() && typeof bridge().ready === "function") {
    bridge().ready(BUNDLE_VERSION);
  }
  setInterval(function () {
    if (bridge() && typeof bridge().heartbeat === "function") {
      bridge().heartbeat();
    }
  }, 10000);
})();
