(function () {
  var BUNDLE_VERSION = (typeof window !== "undefined" &&
    window.location &&
    typeof window.location.hostname === "string" &&
    window.location.hostname.indexOf(".appassets.dadboard.internal") !== -1)
      ? window.location.hostname.split(".")[0]
      : "v1";
  var DEBOUNCE_MS = 400;
  var IDLE_OVERVIEW_MS = 90000;
  var IDLE_TV_MS = 60000;
  var IDLE_CHAT_MS = 300000;
  var TV_LOCK_MS = 2500;

  var Core = window.DadboardCore;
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
    voiceListening: false
  };

  var ZONE_TITLES = {
    situations: "Pågående & Viktig",
    schedule: "I dag & Uken",
    messages: "Meldinger & E-post",
    tv: "TV",
    chat: "Spør hjelperen"
  };

  function bridge() {
    return window.Dadboard || null;
  }

  function isChatReady() {
    return Boolean(bridge() && typeof bridge().sendChat === "function" && state.serverHasChat);
  }

  function debouncedTap() {
    var now = Date.now();
    if (now - state.lastTapMs < DEBOUNCE_MS) return false;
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
      var timeoutMs = state.focusZone === "tv"
        ? IDLE_TV_MS
        : (state.focusZone === "chat" ? IDLE_CHAT_MS : IDLE_OVERVIEW_MS);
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
      return (
        '<div class="card-sit">' +
          '<div class="sit-top">' +
            '<span class="sit-title">' + Core.escapeHtml(s.title) + '</span>' +
            (acked ? "" : '<span class="badge-new">NY</span>') +
          '</div>' +
          '<div><span class="badge-ok">' + Core.escapeHtml(s.status_badge) + '</span></div>' +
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
    var start = (page || 0) * limit;
    var slice = list.slice(start, start + limit);
    return slice.map(function (ev) {
      if (typeof ev.title !== "string" || typeof ev.starts_at !== "number") {
        throw new Error("invalid event item");
      }
      return (
        '<div class="list-row">' +
          '<div>' +
            '<div class="row-main">' + Core.escapeHtml(ev.title) + '</div>' +
            '<div class="row-sub">' + Core.escapeHtml(Core.formatEventWhen(ev.starts_at, nowMs)) +
              (ev.notes ? " · " + Core.escapeHtml(ev.notes) : "") + '</div>' +
          '</div>' +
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

    if (!state.focusZone) {
      overviewEl.classList.remove("hidden");
      focusEl.classList.add("hidden");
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
    if (!debouncedTap()) return;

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
        renderAll();
      }, 90);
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
