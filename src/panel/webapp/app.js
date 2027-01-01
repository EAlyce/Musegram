/**
 * Musegram Panel — WebApp frontend.
 * Material Design 3 SPA, talks to the panel HTTP API.
 */
(function () {
  "use strict";

  /* ===== Config ===== */
  const API = window.location.origin + "/api";
  let TOKEN = "";

  /* ===== Telegram WebApp ===== */
  const tg = window.Telegram?.WebApp;
  if (tg) {
    tg.ready();
    tg.expand();
    // Native APK shell already pads the root by the status-bar inset;
    // only the TG mini-app / browser need CSS safe-area on the app bar.
    if (!window.MusegramNative) document.body.classList.add("css-safe-top");
    const syncTgChrome = () => {
      const dark = tg.colorScheme === "dark";
      document.body.classList.toggle("tg-dark", dark);
      // Keep TG header/status area the same colour as the panel bg so
      // the clock/battery stay readable instead of washed out.
      try { tg.setHeaderColor(dark ? "#000000" : "#f2f2f7"); } catch {}
      try { tg.setBackgroundColor(dark ? "#000000" : "#f2f2f7"); } catch {}
      const sa = tg.safeAreaInset || {};
      const csa = tg.contentSafeAreaInset || {};
      const top = Math.max(sa.top || 0, csa.top || 0);
      if (top) document.documentElement.style.setProperty("--tg-safe-top", top + "px");
    };
    syncTgChrome();
    tg.onEvent("themeChanged", syncTgChrome);
    try { tg.onEvent("safeAreaChanged", syncTgChrome); } catch {}
    try { tg.onEvent("contentSafeAreaChanged", syncTgChrome); } catch {}
    try { tg.onEvent("viewportChanged", syncTgChrome); } catch {}
  } else if (!window.MusegramNative) {
    document.body.classList.add("css-safe-top");
  }

  /* ===== DOM shortcuts ===== */
  const $ = (s) => document.querySelector(s);
  const $$ = (s) => [...document.querySelectorAll(s)];
  const show = (el) => el.classList.remove("hidden");
  const hide = (el) => el.classList.add("hidden");

  function view(id) {
    $("#view-boot").classList.remove("active");
    $("#view-main").classList.remove("active");
    $("#" + id).classList.add("active");
  }

  function page(name) {
    const prev = $$(".page").find((p) => !p.classList.contains("hidden"));
    $$(".page").forEach((p) => p.classList.add("hidden"));
    const el = $(`.page[data-page="${name}"]`);
    if (el) {
      el.classList.remove("hidden");
      if (prev !== el) {
        el.classList.remove("page-enter");
        requestAnimationFrame(() => {
          el.classList.add("page-enter");
          // Release the will-change compositor layer when done; a
          // permanent layer over a 123-row page repaints on scroll.
          el.addEventListener("animationend",
            () => el.classList.remove("page-enter"), { once: true });
        });
      }
    }
    const content = $("#content");
    if (content) content.scrollTop = 0;
  }

  function haptic(style) {
    try { tg?.HapticFeedback?.impactOccurred(style || "light"); } catch {}
  }

  /* ===== Token masking: masked by default everywhere, tap to reveal ===== */
  function maskSecret(v) {
    const t = String(v || "");
    if (!t) return "";
    if (t.length <= 10) return "••••••••";
    return t.slice(0, 4) + "••••••••" + t.slice(-4);
  }
  function maskSecretsInText(text) {
    return String(text == null ? "" : text)
      .replace(/bot\d+:[A-Za-z0-9_-]{20,}/g, "bot[已遮罩]")
      .replace(/\b\d{6,}:[A-Za-z0-9_-]{30,}\b/g, "[已遮罩]")
      .replace(/\bgh[pousr]_[A-Za-z0-9]{20,}\b/g, "[已遮罩]")
      .replace(/\bgithub_pat_[A-Za-z0-9_]{20,}\b/g, "[已遮罩]")
      .replace(/\bsk-[A-Za-z0-9_-]{16,}\b/g, "[已遮罩]")
      .replace(/(Bearer\s+)[A-Za-z0-9._~+/=-]{12,}/gi, "$1[已遮罩]")
      .replace(/((?:token|api[_-]?key|secret|password)\s*[:=]\s*)\S+/gi, "$1[已遮罩]");
  }

  /* iOS segmented control: sliding thumb follows the active segment */
  function moveSegmentThumb(btn) {
    const thumb = $("#tpm-thumb");
    if (!thumb || !btn) return;
    thumb.style.width = btn.offsetWidth + "px";
    thumb.style.transform = `translateX(${btn.offsetLeft - 3}px)`;
  }
  function setTpmSegment(tab) {
    let activeBtn = null;
    $$("#tpm-segmented .segment").forEach((b) => {
      const on = b.dataset.tpmTab === tab;
      b.classList.toggle("active", on);
      b.setAttribute("aria-selected", on ? "true" : "false");
      if (on) activeBtn = b;
    });
    if (activeBtn) requestAnimationFrame(() => moveSegmentThumb(activeBtn));
  }
  function animateListIn(list, dir) {
    if (!list) return;
    list.classList.remove("list-enter-left", "list-enter-right", "list-enter-fade");
    const cls = dir > 0 ? "list-enter-left" : dir < 0 ? "list-enter-right" : "list-enter-fade";
    requestAnimationFrame(() => {
      list.classList.add(cls);
      list.addEventListener("animationend",
        () => list.classList.remove(cls), { once: true });
    });
  }

  /* Chunked list rendering: first screenful synchronously, the rest
     appended in per-frame time slices (<=8ms of string building per
     frame) so a 123-plugin shop / 300-line log / 200-file directory
     never becomes one long task that drops scroll/tap frames.
     A per-container token cancels stale chunks when a newer render
     (search, tab switch, navigation) supersedes this one. Rows are
     variable-height with live buttons, so true windowing would break
     scroll position and action state; chunking + content-visibility
     gets the same frame budget without that risk. */
  const chunkTokens = new WeakMap();
  function renderChunked(container, items, mapFn, opts) {
    const o = opts || {};
    const first = o.first || 14;
    const token = (chunkTokens.get(container) || 0) + 1;
    chunkTokens.set(container, token);
    let i = Math.min(first, items.length);
    container.innerHTML = items.slice(0, i).map(mapFn).join("");
    if (o.onChunk) o.onChunk();
    if (i >= items.length) { if (o.onDone) o.onDone(); return; }
    const step = () => {
      if (chunkTokens.get(container) !== token || !container.isConnected) return;
      const deadline = performance.now() + 8;
      let html = "";
      while (i < items.length && performance.now() < deadline) {
        const end = Math.min(i + 32, items.length);
        for (; i < end; i++) html += mapFn(items[i], i);
      }
      container.insertAdjacentHTML("beforeend", html);
      if (o.onChunk) o.onChunk();
      if (i < items.length) requestAnimationFrame(step);
      else if (o.onDone) o.onDone();
    };
    requestAnimationFrame(step);
  }
  function cancelChunked(container) {
    if (container) chunkTokens.set(container, (chunkTokens.get(container) || 0) + 1);
  }

  /* ===== HTTP ===== */
  async function api(method, path, body) {
    const opts = {
      method,
      headers: { "Content-Type": "application/json" },
    };
    if (TOKEN) opts.headers["Authorization"] = "Bearer " + TOKEN;
    if (body !== undefined) opts.body = JSON.stringify(body);
    let res;
    try { res = await fetch(API + path, opts); }
    catch { throw new Error("网络连接失败，请稍后重试"); }
    const text = await res.text();
    let data = null;
    try { data = text ? JSON.parse(text) : null; } catch { /* 非 JSON */ }
    if (!data || typeof data !== "object") {
      throw new Error(res.status >= 502 ? "服务正在重载，请稍后刷新" : "服务器返回异常（" + res.status + "），请稍后重试");
    }
    if (!res.ok) throw new Error(data.error || ("请求失败（" + res.status + "）"));
    return data;
  }

  const get = (p) => api("GET", p);
  const post = (p, b) => api("POST", p, b);
  const put = (p, b) => api("PUT", p, b);
  const del = (p) => api("DELETE", p);


  /* ===== Optimistic cache (shell via Service Worker, home data here) =====
   * Telegram mini-app and browser open from cache instantly; fresh
   * data replaces it in the background. The Android app uses its
   * native PanelCache instead, so SW registration is skipped there. */
  const HOME_CACHE_KEY = "panel_cache_home_v1";
  function readHomeCache() {
    try {
      const raw = localStorage.getItem(HOME_CACHE_KEY);
      if (!raw) return null;
      const d = JSON.parse(raw);
      if (!d || !d.status || !d.me || !d.config) return null;
      if (Date.now() - (d.at || 0) > 7 * 24 * 3600_000) return null;
      return d;
    } catch { return null; }
  }
  function saveHomeCache(status, me, config) {
    try {
      const pick = (o, keys) => Object.fromEntries(
        keys.filter((k) => o && o[k] !== undefined).map((k) => [k, o[k]]));
      localStorage.setItem(HOME_CACHE_KEY, JSON.stringify({
        at: Date.now(),
        status: pick(status, ["enabled", "botRunning", "httpRunning", "version",
          "pluginCount", "commandCount", "builtinCount", "prefixes", "adminCount",
          "displayName", "bind", "publicBaseUrl", "botConfigured", "ownerId",
          "uptimeSec", "mtproto", "resources"]),
        me: pick(me, ["id", "username", "isOwner"]),
        config: pick(config, ["tunnelRunning", "tunnelCurrentUrl", "tunnelUrl", "tunnelMode"]),
      }));
    } catch { /* storage full/unavailable: cache is best-effort */ }
  }
  function registerServiceWorker() {
    try {
      if (window.MusegramNative) return; // APK: native optimistic cache
      if (!("serviceWorker" in navigator)) return;
      if (location.protocol !== "https:" && location.hostname !== "localhost") return;
      navigator.serviceWorker.addEventListener("message", (e) => {
        if (!e.data || e.data.type !== "shell-updated") return;
        const last = Number(sessionStorage.getItem("sw_reloaded_at") || 0);
        if (Date.now() - last < 60_000) return;
        sessionStorage.setItem("sw_reloaded_at", String(Date.now()));
        toast("面板已更新，正在刷新…");
        setTimeout(() => location.reload(), 600);
      });
      navigator.serviceWorker.register("/sw.js", { updateViaCache: "none" })
        .then((reg) => reg.update().catch(() => {}))
        .catch(() => {});
    } catch { /* SW unsupported (some mini-app webviews): HTTP ETag still applies */ }
  }


  /* Long-open sessions (APK kept in background, mini-app not closed)
   * never re-ran the launch-time cache check, so a deployed panel
   * update stayed invisible until force-stop. Poll the manifest and
   * apply the update in place when it changes. */
  let shellBaseline = null;
  async function checkShellUpdate() {
    try {
      const res = await fetch("/app-manifest.json", { cache: "no-cache" });
      if (!res.ok) return;
      const m = await res.json();
      const sig = m.version + "|" + (m.files || []).map((f) => f.sha256).join(",");
      // Embedded shell signature (server-injected into index.html):
      // if the running shell already differs from the server, refresh
      // immediately instead of adopting the new sig as baseline and
      // staying on the old shell forever.
      const embedded = document.querySelector('meta[name="mg-shell"]')?.content || "";
      if (embedded) {
        const byPath = Object.fromEntries((m.files || []).map((f) => [f.path, f.sha256]));
        const serverSig = [m.version, byPath["/app.js"] || "", byPath["/styles.css"] || ""].join("|");
        if (serverSig !== embedded) {
          const key = "shell_reloaded_for";
          if (sessionStorage.getItem(key) === sig) return;
          sessionStorage.setItem(key, sig);
          toast("面板已更新，正在刷新…");
          if (window.MusegramNative && window.MusegramNative.forceShellUpdate) {
            window.MusegramNative.forceShellUpdate();
          } else {
            setTimeout(() => location.reload(), 600);
          }
          return;
        }
        shellBaseline = sig;
        return;
      }
      if (!shellBaseline) { shellBaseline = sig; return; }
      if (sig === shellBaseline) return;
      const key = "shell_reloaded_for";
      if (sessionStorage.getItem(key) === sig) return;
      sessionStorage.setItem(key, sig);
      toast("面板已更新，正在刷新…");
      if (window.MusegramNative && window.MusegramNative.forceShellUpdate) {
        window.MusegramNative.forceShellUpdate();
      } else {
        setTimeout(() => location.reload(), 600);
      }
    } catch { /* offline: keep current shell */ }
  }
  function watchShellUpdates() {
    checkShellUpdate();
    setInterval(checkShellUpdate, 45_000);
    document.addEventListener("visibilitychange", () => {
      if (!document.hidden) checkShellUpdate();
    });
    window.addEventListener("focus", checkShellUpdate);
  }

  /* ===== Toast ===== */
  let toastTimer;

  function toast(msg, dur) {
    const el = $("#toast");
    el.textContent = msg;
    show(el);
    clearTimeout(toastTimer);
    toastTimer = setTimeout(() => hide(el), dur || 3000);
  }

  /* 描述清洗（与服务端一致，双保险） */
  function cleanDesc(raw) {
    if (!raw) return "";
    let t = String(raw).replace(/\\n/g, "\n").replace(/<br\s*\/?>/gi, "\n")
      .replace(/<[^>]+>/g, "").replace(/&lt;/g,"<").replace(/&gt;/g,">")
      .replace(/&amp;/g,"&").replace(/&quot;/g,'"').replace(/&#39;/g,"'")
      .replace(/[ \t]+/g, " ").trim();
    t = t.split("\n").map((x) => x.trim()).filter(Boolean)[0] || "";
    return t.length > 120 ? t.slice(0, 120) + "…" : t;
  }
  function setBtnLoading(btn, label) {
    if (!btn) return () => {};
    const old = btn.innerHTML;
    const oldMinWidth = btn.style.minWidth;
    // Narrow / icon-only buttons (e.g. the 38px file-row menu) must never
    // receive a text label: it wraps vertically and overflows the circle.
    // They show the spinner only; the label goes to aria-label instead.
    const narrow = btn.offsetWidth > 0 && btn.offsetWidth < 76;
    if (btn.offsetWidth > 0) btn.style.minWidth = btn.offsetWidth + "px";
    btn.disabled = true; btn.classList.add("loading");
    if (label && !narrow) btn.textContent = label;
    if (label) btn.setAttribute("aria-label", label);
    let restored = false;
    return () => {
      if (restored) return;
      restored = true;
      btn.disabled = false;
      btn.classList.remove("loading");
      btn.removeAttribute("aria-label");
      btn.style.minWidth = oldMinWidth;
      btn.innerHTML = old;
    };
  }
  /* ===== 流式进度弹窗：居中，内框显示五条可上下滑动查阅全部日志，可关闭，关闭不中断后台任务 ===== */
  function createStreamBox(title) {
    document.querySelectorAll(".stream-box").forEach((el) => el.remove());
    const box = document.createElement("div");
    box.className = "stream-box";
    box.setAttribute("role", "status");
    box.innerHTML =
      '<div class="stream-head">' +
        '<span class="stream-dot" aria-hidden="true"></span>' +
        '<span class="stream-title"></span>' +
        '<span class="stream-count"></span>' +
        '<button class="stream-close" type="button" aria-label="关闭">✕</button>' +
      "</div>" +
      '<div class="stream-bar"><div class="stream-fill indeterminate"></div></div>' +
      '<div class="stream-lines" tabindex="0" aria-label="日志，可上下滑动查阅"></div>';
    box.querySelector(".stream-title").textContent = title;
    document.body.appendChild(box);
    requestAnimationFrame(() => box.classList.add("stream-in"));
    const linesEl = box.querySelector(".stream-lines");
    const fillEl = box.querySelector(".stream-fill");
    const countEl = box.querySelector(".stream-count");
    let closed = false;
    let finished = false;
    function close() {
      if (closed) return;
      closed = true;
      box.classList.remove("stream-in");
      box.classList.add("stream-out");
      setTimeout(() => box.remove(), 220);
    }
    box.querySelector(".stream-close").onclick = () => {
      close();
      if (!finished) toast(title + "在后台继续，完成会提示");
    };
    // 用户上滑查阅时暂停自动滚底，回到底部附近恢复跟随
    let stickBottom = true;
    let scrollQueued = false;
    linesEl.addEventListener("scroll", () => {
      stickBottom = linesEl.scrollHeight - linesEl.scrollTop - linesEl.clientHeight < 24;
    }, { passive: true });
    return {
      push(line) {
        if (closed) return;
        const div = document.createElement("div");
        div.className = "stream-line";
        div.textContent = line;
        linesEl.appendChild(div);
        if (stickBottom && !scrollQueued) {
          scrollQueued = true;
          requestAnimationFrame(() => { scrollQueued = false; linesEl.scrollTop = linesEl.scrollHeight; });
        }
      },
      updateLast(line) {
        if (closed) return;
        const last = linesEl.lastElementChild;
        if (last) last.textContent = line;
        else this.push(line);
      },
      setProgress(done, total) {
        if (closed || !total) return;
        fillEl.classList.remove("indeterminate");
        fillEl.style.transform = "scaleX(" + Math.min(1, done / total) + ")";
        countEl.textContent = done + "/" + total;
      },
      finish(summary) {
        finished = true;
        if (closed) { toast(summary, 4500); return; }
        this.push(summary);
        fillEl.classList.remove("indeterminate");
        fillEl.style.transform = "scaleX(1)";
        box.classList.add("stream-done");
        setTimeout(close, 3500);
      },
      get closed() { return closed; },
    };
  }
  /* 操作后回拉校验：增量加载已同步完成，立即刷新；失败才短重试 */
  async function refreshAfterOp(tab) {
    for (const wait of [0, 700, 1500]) {
      if (wait) await new Promise((r) => setTimeout(r, wait));
      try { await loadTpm(tab || tpmTab); await loadHome(); return; }
      catch { /* 短暂不可用，继续等 */ }
    }
  }

  /* ===== Layered back (APK gesture / back key / Telegram) =====
     Back means one level up, never straight to exit:
     fullscreen video -> modal/sheet -> registered layers (OpenList
     directory, select mode, search) -> settings subpage (incl. logs) -> non-home
     tab -> home root (return false; native shows exit dialog). */
  const backLayers = [];
  let pickerBack = null; // OpenList dir picker: {parent, go}
  function pushBackLayer(fn) {
    backLayers.push(fn);
    return () => {
      const i = backLayers.indexOf(fn);
      if (i >= 0) backLayers.splice(i, 1);
    };
  }
  function currentPageName() {
    const vis = $$(".page").find((el) => !el.classList.contains("hidden"));
    return vis ? vis.dataset.page : "home";
  }
  function handleBack() {
    if (document.fullscreenElement) {
      document.exitFullscreen().catch(() => {});
      return true;
    }
    const m = $("#modal");
    if (m && !m.classList.contains("hidden")) {
      if (pickerBack && pickerBack.parent) {
        const go = pickerBack.go;
        go(pickerBack.parent);
        return true;
      }
      pickerBack = null;
      closeModal();
      return true;
    }
    for (let i = backLayers.length - 1; i >= 0; i--) {
      try { if (backLayers[i]()) return true; } catch {}
    }
    const name = currentPageName();
    if (name === "settings-detail" || name === "settings-admin" || name === "logs") {
      navigate("settings");
      return true;
    }
    if (name !== "home") {
      navigate("home");
      return true;
    }
    return false;
  }
  window.__mgHandleBack = handleBack;
  window.__mgPushBack = pushBackLayer;
  // Browser / Telegram mini-app: hardware back via history sentinel.
  try {
    history.pushState({ mg: 1 }, "");
    window.addEventListener("popstate", () => {
      if (handleBack()) history.pushState({ mg: 1 }, "");
    });
  } catch {}
  // Keyboard: hide tab bar while typing so inputs are never covered;
  // native side pads the WebView by IME height in the APK.
  try {
    const vv = window.visualViewport;
    if (vv) {
      const onKb = () => {
        const kb = Math.max(0, window.innerHeight - vv.height);
        document.body.classList.toggle("kb-open", kb > 120);
        document.documentElement.style.setProperty("--kb", kb + "px");
      };
      vv.addEventListener("resize", onKb);
      onKb();
    }
  } catch {}

  /* ===== Modal helper ===== */
  let modalOnClose = null;
  function closeModal() {
    pickerBack = null;
    const m = $("#modal");
    m.classList.add("closing");
    setTimeout(() => { if (m.classList.contains("closing")) { hide(m); m.classList.remove("closing"); } }, 160);
    if (modalOnClose) { const cb = modalOnClose; modalOnClose = null; cb(); }
  }
  function modal(title, bodyHTML, actions, onClose, opts) {
    modalOnClose = onClose || null;
    const sheet = !!(opts && opts.sheet);
    $("#modal-title").textContent = title;
    $("#modal-body").innerHTML = bodyHTML;
    const $actions = $("#modal-actions");
    $actions.innerHTML = "";
    const list = actions || [{ label: "关闭", primary: false }];
    // Confirm dialog (Ar 2026-12-24): exactly two actions, one of them
    // 取消 -> iOS 18 two-button row, confirm LEFT, cancel RIGHT,
    // regardless of the order callers passed them in. Back gesture /
    // backdrop tap close the modal, which resolves as cancel via onClose.
    const cancelAction = list.find((a) => a.cancel || a.label === "取消");
    const confirmAction = list.find((a) => a !== cancelAction);
    const isConfirm = list.length === 2 && !!cancelAction && !!confirmAction;
    const renderList = isConfirm ? [confirmAction, cancelAction] : list;
    // iOS action sheet: one full-width row per action, cancel in its own group.
    // Plain modals with 3+ actions also stack vertically so labels never
    // squeeze into vertical text.
    $actions.className = "modal-actions" +
      (isConfirm ? " confirm-actions" : sheet ? " sheet-actions" : list.length >= 3 ? " modal-actions-stack" : "");
    renderList.forEach((a) => {
      const btn = document.createElement("button");
      if (isConfirm) {
        const destructive = a.danger ||
          /删除|卸载|移除|清空|撤销|彻底|覆盖|解除|关闭|停用/.test(a.label || "");
        btn.className = "btn confirm-btn " + (a === cancelAction
          ? "confirm-cancel"
          : destructive ? "confirm-danger" : "confirm-primary");
        btn.textContent = a.label;
      } else if (sheet) {
        btn.className = "sheet-row" + (a.danger ? " sheet-row-danger" : "") +
          (a.cancel ? " sheet-row-cancel" : "");
        btn.innerHTML =
          `<span class="sheet-row-label"></span>`;
        btn.querySelector(".sheet-row-label").textContent = a.label;
      } else {
        btn.className = "btn " + (a.danger ? "text btn-danger-text" : a.primary ? "filled" : "text");
        btn.textContent = a.label;
      }
      btn.onclick = () => {
        if (a.action) a.action();
        if (!a.keepOpen) closeModal();
      };
      $actions.appendChild(btn);
    });
    const m = $("#modal");
    wireModalGestures(m);
    m.classList.toggle("modal-sheet", sheet);
    m.classList.toggle("modal-confirm", isConfirm);
    m.classList.remove("closing");
    show(m);
    m.classList.remove("modal-enter");
    void m.offsetWidth;
    m.classList.add("modal-enter");
  }

  /* Modal gestures: tap backdrop to close; drag the card down
     (sheet always, dialog from its top area / when body not scrolled)
     following the finger via transform only, release past 90px or
     with velocity closes, otherwise springs back. */
  let modalGesturesWired = false;
  function wireModalGestures(m) {
    if (modalGesturesWired || !m) return;
    modalGesturesWired = true;
    const card = m.querySelector(".modal-card");
    if (!card) return;
    if (!card.querySelector(".modal-handle")) {
      const handle = document.createElement("div");
      handle.className = "modal-handle";
      card.prepend(handle);
    }
    m.addEventListener("click", (e) => {
      if (e.target === m) closeModal();
    });
    let startY = 0, dy = 0, dragging = false, lastT = 0, vel = 0, raf = 0;
    const apply = () => {
      raf = 0;
      card.style.transform = dy > 0 ? `translateY(${dy}px)` : "";
      m.style.opacity = dy > 0 ? String(Math.max(0.35, 1 - dy / 420)) : "";
    };
    card.addEventListener("pointerdown", (e) => {
      const body = m.querySelector(".modal-body");
      const fromTop = e.clientY - card.getBoundingClientRect().top < 72;
      if (!fromTop && body && body.scrollTop > 0) return;
      if (e.target.closest("button,input,textarea,select,a,video")) return;
      startY = e.clientY; dy = 0; vel = 0; lastT = e.timeStamp;
      dragging = true;
      card.style.transition = "none";
    });
    card.addEventListener("pointermove", (e) => {
      if (!dragging) return;
      const next = Math.max(0, e.clientY - startY);
      const dt = Math.max(1, e.timeStamp - lastT);
      vel = (next - dy) / dt;
      dy = next; lastT = e.timeStamp;
      if (dy > 4 && !raf) raf = requestAnimationFrame(apply);
    });
    const end = () => {
      if (!dragging) return;
      dragging = false;
      card.style.transition = "transform .22s cubic-bezier(.32,.72,.24,1)";
      m.style.opacity = "";
      if (dy > 90 || vel > 0.55) {
        card.style.transform = `translateY(${Math.max(dy, 140)}px)`;
        setTimeout(() => { card.style.transform = ""; closeModal(); }, 120);
      } else {
        card.style.transform = "";
      }
      dy = 0;
    };
    card.addEventListener("pointerup", end);
    card.addEventListener("pointercancel", end);
  }

  function escape(s) {
    const d = document.createElement("div");
    d.textContent = s;
    return d.innerHTML;
  }

  function escapeAttr(s) {
    return escape(String(s ?? "")).replace(/"/g, "&quot;");
  }

  /* ===== iOS picker sheet (replaces every native <select>) =====
     Bottom sheet, rounded, search, chunked list, single-check mark;
     backdrop tap / drag down / back gesture close it (modal layer). */
  /* Manual-entry fallback for pickers: one input, confirm left /
     cancel right (modal helper orders them). */
  function manualEntrySheet(title, current, placeholder, onDone) {
    modal(title, `<input type="text" class="manual-entry-input" maxlength="500"
      value="${escapeAttr(current || "")}" placeholder="${escapeAttr(placeholder || "")}"
      style="width:100%" />`,
      [{ label: "确定", action: () => {
          const v = document.querySelector(".manual-entry-input")?.value.trim() ?? "";
          onDone(v);
        } },
       { label: "取消", cancel: true }], null, { sheet: true });
    setTimeout(() => document.querySelector(".manual-entry-input")?.focus(), 60);
  }

  /* Dynamic picker options from the account's dialogs (pickSource).
     Cached per kind for the session; refresh by reopening after 60s. */
  const entityPickCache = {};
  async function fetchPickOptions(kind) {
    const hit = entityPickCache[kind];
    if (hit && Date.now() - hit.at < 60_000) return hit.items;
    const data = await get("/tools/entities?kind=" + encodeURIComponent(kind));
    const items = Array.isArray(data.items) ? data.items : [];
    entityPickCache[kind] = { at: Date.now(), items };
    return items;
  }

  function openPickerSheet(title, options, current, onPick, opts) {
    const o = opts || {};
    const showSearch = o.search !== false && options.length > 8;
    modal(title, `
      ${showSearch ? `<div class="picker-search"><span class="material-icons-round" aria-hidden="true">search</span><input type="search" class="picker-search-input" placeholder="${escapeAttr(o.searchPlaceholder || "搜索")}" /></div>` : ""}
      ${o.hint ? `<div class="hint picker-hint">${escape(o.hint)}</div>` : ""}
      <div class="picker-list"></div>
      ${o.manual ? `<button type="button" class="picker-row picker-manual-row">
          <span class="picker-main"><span class="picker-label">${escape(o.manual.label || "手动输入…")}</span>
          ${o.manual.hint ? `<span class="picker-sub">${escape(o.manual.hint)}</span>` : ""}</span>
        </button>` : ""}`,
      [{ label: "取消", cancel: true }], null, { sheet: true });
    const body = $("#modal-body");
    const listEl = body.querySelector(".picker-list");
    const searchEl = body.querySelector(".picker-search-input");
    const render = () => {
      const q = (searchEl?.value || "").trim().toLowerCase();
      const filtered = q
        ? options.filter((it) => (String(it.label) + " " + String(it.sub || "")).toLowerCase().includes(q))
        : options;
      if (!filtered.length) {
        listEl.innerHTML = `<div class="empty">${escape(o.emptyText || "没有符合条件的选项")}</div>`;
        return;
      }
      renderChunked(listEl, filtered, (it) => `
        <button type="button" class="picker-row${String(it.value) === String(current) ? " on" : ""}${it.disabled ? " disabled" : ""}"
          data-picker-value="${escapeAttr(it.value)}" ${it.disabled ? "disabled" : ""}>
          <span class="picker-main">
            <span class="picker-label">${escape(it.label)}</span>
            ${it.sub ? `<span class="picker-sub">${escape(it.sub)}</span>` : ""}
          </span>
          ${it.badge ? `<span class="picker-badge">${escape(it.badge)}</span>` : ""}
          <span class="material-icons-round picker-check">check</span>
        </button>`, { first: 40 });
    };
    let timer;
    searchEl?.addEventListener("input", () => {
      clearTimeout(timer);
      timer = setTimeout(render, 100);
    });
    listEl.addEventListener("click", (e) => {
      const row = e.target.closest("[data-picker-value]");
      if (!row || row.disabled) return;
      const picked = options.find((it) => String(it.value) === row.dataset.pickerValue);
      closeModal();
      if (picked) onPick(picked);
    });
    body.querySelector(".picker-manual-row")?.addEventListener("click", () => {
      closeModal();
      manualEntrySheet(title, o.manual.current ?? current, o.manual.placeholder, (v) => {
        onPick({ value: v, label: v || (o.manual.emptyLabel || "未设置") });
      });
    });
    render();
  }

  /* Picker field: iOS-style button + hidden input carrying the value,
     so existing form collection / hot-save change wiring is unchanged. */
  function pickerFieldHTML(cfg) {
    const options = cfg.options || [];
    const cur = options.find((it) => String(it.value) === String(cfg.value)) ||
      { value: cfg.value ?? "", label: cfg.value ? String(cfg.value) : (cfg.placeholder || "请选择") };
    return `<span class="picker-field ${cfg.className || ""}">
      <input type="hidden" ${cfg.inputAttrs || ""} value="${escapeAttr(cur.value)}" />
      <button type="button" class="picker-btn" data-picker-btn
        data-picker-title="${escapeAttr(cfg.title || "请选择")}"
        data-picker-options="${escapeAttr(JSON.stringify(options))}"
        ${cfg.source ? `data-picker-source="${escapeAttr(cfg.source)}"` : ""}
        ${cfg.manual ? `data-picker-manual="${escapeAttr(JSON.stringify(cfg.manual))}"` : ""}
        aria-label="${escapeAttr(cfg.title || "请选择")}">
        <span class="picker-btn-label">${escape(cur.label)}</span>
        <span class="material-icons-round picker-btn-chevron">unfold_more</span>
      </button>
    </span>`;
  }
  document.addEventListener("click", async (e) => {
    const btn = e.target.closest?.("[data-picker-btn]");
    if (!btn || btn.disabled) return;
    const field = btn.closest(".picker-field");
    const input = field?.querySelector('input[type="hidden"]');
    if (!input) return;
    let options = [];
    try { options = JSON.parse(btn.dataset.pickerOptions || "[]"); } catch {}
    let manual = null;
    try { manual = btn.dataset.pickerManual ? JSON.parse(btn.dataset.pickerManual) : null; } catch {}
    if (btn.dataset.pickerSource) {
      const done = setBtnLoading(btn, "加载中…");
      try { options = await fetchPickOptions(btn.dataset.pickerSource); }
      catch (err) { toast("❌ " + err.message, 4500); }
      finally { done(); }
    }
    openPickerSheet(btn.dataset.pickerTitle || "请选择", options, input.value, (picked) => {
      input.value = picked.value;
      const label = btn.querySelector(".picker-btn-label");
      if (label) label.textContent = picked.label;
      input.dispatchEvent(new Event("input", { bubbles: true }));
      input.dispatchEvent(new Event("change", { bubbles: true }));
    }, { manual: manual ? { ...manual, current: input.value } : null,
         emptyText: btn.dataset.pickerSource ? "没有可选对话，可手动输入" : undefined });
  });

  /* iOS confirm sheet (replaces native confirm()) */
  function confirmSheet(text, opts) {
    const o = opts || {};
    return new Promise((resolve) => {
      let settled = false;
      const done = (v) => { if (!settled) { settled = true; resolve(v); } };
      modal(o.title || "请确认", `<div class="confirm-text">${escape(text)}</div>`, [
        { label: o.confirmLabel || "确定", danger: o.danger !== false, action: () => done(true) },
        { label: "取消", cancel: true, action: () => done(false) },
      ], () => done(false), { sheet: true });
    });
  }

  /* ===== Hot save: every control applies immediately, no save button ===== */
  const hotQueues = {};
  function hotSave(id, patch, el, label) {
    const host = el?.closest?.(".field-group,.switch,.alias-editor,.prefix-editor,.sudo-editor,.card") || el;
    host?.classList?.add("hot-saving");
    const run = async () => {
      try {
        await put("/settings/" + encodeURIComponent(id), patch);
        host?.classList?.remove("hot-saving");
        host?.classList?.add("hot-saved");
        setTimeout(() => host?.classList?.remove("hot-saved"), 900);
        toast("✅ " + (label || "已生效"), 1600);
        try { tg?.HapticFeedback?.notificationOccurred("success"); } catch {}
        return true;
      } catch (e) {
        host?.classList?.remove("hot-saving");
        toast("❌ " + e.message, 4000);
        try { tg?.HapticFeedback?.notificationOccurred("error"); } catch {}
        return false;
      }
    };
    hotQueues[id] = (hotQueues[id] || Promise.resolve()).then(run, run);
    return hotQueues[id];
  }
  const hotTimers = {};
  function hotSaveDebounced(key, fn, ms) {
    clearTimeout(hotTimers[key]);
    hotTimers[key] = setTimeout(fn, ms || 800);
  }
  /* Bounds + defaults for every fillable field: no overflow, ever. */
  function fieldBounds(f) {
    const min = f.min != null ? f.min : -1000000000;
    const max = f.max != null ? f.max : 1000000000;
    const step = f.step != null ? f.step : (max - min <= 10 ? 0.1 : 1);
    const def = f.default != null ? f.default : min;
    return { min, max, step, def };
  }
  function clampNumber(f, raw) {
    const b = fieldBounds(f);
    let n = Number(raw);
    if (!isFinite(n)) n = Number(b.def);
    n = Math.min(b.max, Math.max(b.min, n));
    if (Number.isInteger(b.step)) n = Math.round(n);
    else n = Math.round((Math.round(n / b.step) * b.step) * 1e6) / 1e6;
    return n;
  }
  function fieldValue(f, values) {
    const v = values[f.key];
    if (f.type === "number") return clampNumber(f, v == null || v === "" ? fieldBounds(f).def : v);
    if (v != null && v !== "") return v;
    return f.default != null ? f.default : "";
  }
  function numberAttrs(f) {
    const b = fieldBounds(f);
    return `type="number" inputmode="decimal" min="${b.min}" max="${b.max}" step="${b.step}"`;
  }
  function rangeHint(f) {
    if (f.type !== "number") return "";
    const b = fieldBounds(f);
    return `范围 ${b.min} ~ ${b.max}，默认 ${b.def}`;
  }
  function hideSettingsSave() {}
  function showSettingsSave() {}

  /* ===== Auth ===== */
  async function doAuth() {
    const msg = $("#boot-msg");
    const spinner = $("#boot-spinner");
    msg.textContent = "正在验证身份…";
    show(spinner);

    try {
      let initData = "";
      if (tg && tg.initData) {
        initData = tg.initData;
      } else {
        initData = new URLSearchParams(location.search).get("tgWebAppData") || "";
      }
      if (!initData) {
        msg.textContent = "请在 Telegram 小程序中打开";
        hide(spinner);
        show($("#btn-retry"));
        return;
      }
      const res = await post("/auth/telegram", { initData });
      if (!res.token) throw new Error("认证失败");
      TOKEN = res.token;
      localStorage.setItem("panel_token", res.token);
      msg.textContent = "登录成功！";
      hide(spinner);
      await initApp();
    } catch (e) {
      msg.textContent = "❌ " + (e.message || "认证失败");
      hide(spinner);
      show($("#btn-retry"));
    }
  }

  async function tryStoredToken() {
    let stored = null;
    try { stored = localStorage.getItem("panel_token"); } catch {}
    if (!stored) return false;
    TOKEN = stored;
    if (readHomeCache()) {
      // Optimistic: open now (home renders from cache), validate behind.
      initApp();
      get("/me").catch((e) => {
        if (/未授权|401|登录|token/i.test(e.message || "")) {
          try { localStorage.removeItem("panel_token"); } catch {}
          TOKEN = "";
          location.reload();
        }
      });
      return true;
    }
    try {
      const me = await get("/me");
      if (me.id) {
        await initApp();
        return true;
      }
      return false;
    } catch {
      try { localStorage.removeItem("panel_token"); } catch {}
      TOKEN = "";
      return false;
    }
  }

  /* ===== Navigation ===== */
  const NAV_PAGES = ["home", "tpm", "settings"];
  function navigate(pageName) {
    // Legacy deep link / stale tab state: "logs" is a settings subpage,
    // "plugins" (former help tab) lands on the shop; unknown -> home.
    if (pageName === "plugins") pageName = "tpm";
    if (!NAV_PAGES.includes(pageName) && pageName !== "logs") pageName = "home";
    if (pageName !== "home") stopHomeAutoRefresh();
    page(pageName);
    const navName = pageName === "logs" ? "settings" : pageName;
    $$(".nav-item").forEach((n) => n.classList.toggle("active", n.dataset.go === navName));
    // Let the tap feedback + page switch paint before fetch/render work
    // competes for the main thread (plugin tab was the worst offender).
    requestAnimationFrame(() => setTimeout(() => {
      switch (pageName) {
        case "home": loadHome(); startHomeAutoRefresh(); break;
        case "tpm": loadTpm(tpmTab || "remote"); break;
        case "logs": loadLogs(); break;
        case "settings": loadSettings(); break;
      }
    }, 0));
  }

  /* ===== Logs: one merged page, level filter + search ===== */
  let logLevel = "ALL";
  async function loadLogs(opts) {
    try {
      const q = ($("#logs-q")?.value || "").trim();
      const data = await get("/logs?limit=300&level=" + logLevel + (q ? "&q=" + encodeURIComponent(q) : ""));
      const c = data.counts || {};
      $("#logs-stats").textContent =
        `${data.file || "musegram.log"} · INFO ${c.INFO || 0} · WARN ${c.WARN || 0} · ERROR ${c.ERROR || 0} · DEBUG ${c.DEBUG || 0}`;
      const view = $("#logs-view");
      if ((data.lines || []).length) {
        renderChunked(view, data.lines,
          (l) => `<div class="log-line log-${l.level}">${escape(maskSecretsInText(l.text))}</div>`,
          { first: 80, onDone: () => { view.scrollTop = view.scrollHeight; } });
      } else {
        cancelChunked(view);
        view.innerHTML = '<div class="muted">暂无匹配日志</div>';
      }
    } catch (e) {
      if (opts?.rethrow) throw e;
      toast("❌ " + e.message);
    }
  }

  /* Log export: always redacted before it leaves the page. */
  async function fetchLogExport() {
    const q = ($("#logs-q")?.value || "").trim();
    const data = await get("/logs?limit=1000&level=" + logLevel + (q ? "&q=" + encodeURIComponent(q) : ""));
    const lines = (data.lines || []).map((l) => maskSecretsInText(l.text));
    const stamp = new Date().toISOString().slice(0, 19).replace(/[:T]/g, "-");
    return { name: "musegram-log-" + stamp + ".log", text: lines.join("\n") + "\n", count: lines.length };
  }
  async function exportLogsPreview(btn) {
    const done = setBtnLoading(btn, "导出中…");
    try {
      const f = await fetchLogExport();
      modal("导出日志（已脱敏）",
        `<div class="cmd-result">${escape(f.text.slice(0, 20000))}</div>` +
        (f.text.length > 20000 ? '<div class="muted small">预览仅显示前 20000 字，下载 / 分享为完整内容。</div>' : ""),
        [
          { label: "复制全文", primary: false, keepOpen: true, action: async () => {
              try { await navigator.clipboard.writeText(f.text); toast("✅ 已复制 " + f.count + " 行"); }
              catch { toast("复制失败，请用下载"); }
            } },
          { label: "关闭", primary: true },
        ]);
    } catch (e) { toast("❌ " + e.message); }
    finally { done(); }
  }
  async function downloadLogs(btn) {
    const done = setBtnLoading(btn, "下载中…");
    try {
      const f = await fetchLogExport();
      if (window.MusegramNative && window.MusegramNative.downloadTextFile) {
        window.MusegramNative.downloadTextFile(f.name, f.text);
        toast("✅ 已保存到下载目录 " + f.name, 3400);
      } else {
        const blob = new Blob([f.text], { type: "text/plain;charset=utf-8" });
        const url = URL.createObjectURL(blob);
        const a = document.createElement("a");
        a.href = url; a.download = f.name;
        document.body.appendChild(a); a.click(); a.remove();
        setTimeout(() => URL.revokeObjectURL(url), 4000);
        toast("✅ 已开始下载 " + f.name, 3400);
      }
    } catch (e) { toast("❌ " + e.message); }
    finally { done(); }
  }
  async function shareLogs(btn) {
    const done = setBtnLoading(btn, "分享中…");
    try {
      const f = await fetchLogExport();
      if (window.MusegramNative && window.MusegramNative.shareTextFile) {
        window.MusegramNative.shareTextFile(f.name, f.text);
      } else if (navigator.share) {
        const file = new File([f.text], f.name, { type: "text/plain" });
        if (navigator.canShare && navigator.canShare({ files: [file] })) {
          await navigator.share({ title: f.name, files: [file] });
        } else {
          await navigator.share({ title: f.name, text: f.text.slice(0, 50000) });
        }
      } else {
        try { await navigator.clipboard.writeText(f.text); toast("当前环境不支持系统分享，日志已复制"); }
        catch { toast("当前环境不支持分享，请用下载"); }
      }
    } catch (e) {
      if (!e || e.name !== "AbortError") toast("❌ " + (e.message || e));
    } finally { done(); }
  }

  /* ===== Home ===== */
  // 主页资源占用：手动刷新现场采样；页面可见且停留在主页时每 10 秒自动刷新，
  // 离开主页或小程序切后台立即停。bot 聊天框状态消息不自动刷新（点击采样一次）。
  let homeTimer = null;
  let homeLoading = false;
  let homeRendered = false;

  function isHomeVisible() {
    const el = $('.page[data-page="home"]');
    return !document.hidden && !!el && !el.classList.contains("hidden");
  }
  function stopHomeAutoRefresh() {
    if (homeTimer) { clearInterval(homeTimer); homeTimer = null; }
  }
  function startHomeAutoRefresh() {
    stopHomeAutoRefresh();
    homeTimer = setInterval(() => {
      if (!isHomeVisible()) { stopHomeAutoRefresh(); return; }
      loadHome({ silent: true });
    }, 10000);
  }
  document.addEventListener("visibilitychange", () => {
    if (document.hidden) stopHomeAutoRefresh();
    else if (isHomeVisible()) { loadHome({ silent: true }); startHomeAutoRefresh(); }
  });

  function fmtBytes(bytes) {
    if (bytes == null || !isFinite(bytes)) return "-";
    if (bytes >= 1024 ** 3) return (bytes / 1024 ** 3).toFixed(1) + " GB";
    if (bytes >= 1024 ** 2) return (bytes / 1024 ** 2).toFixed(0) + " MB";
    return (bytes / 1024).toFixed(0) + " KB";
  }
  function fmtUptime(sec) {
    const v = Math.max(0, Math.floor(sec || 0));
    const d = Math.floor(v / 86400), h = Math.floor((v % 86400) / 3600);
    const m = Math.floor((v % 3600) / 60), ss = v % 60;
    if (d > 0) return `${d}天${h}小时${m}分`;
    if (h > 0) return `${h}小时${m}分`;
    return `${m}分${ss}秒`;
  }
  function pct1(v) { return v == null || !isFinite(v) ? "-" : v.toFixed(1) + "%"; }

  function resRow(id, label) {
    return `
      <div class="res-row">
        <div class="res-head"><span class="res-label">${label}</span><span class="res-value" id="dyn-${id}">-</span></div>
        <div class="res-bar"><div class="res-fill" id="dyn-${id}-bar"></div></div>
        <div class="res-detail" id="dyn-${id}-detail"></div>
      </div>`;
  }
  function setRes(id, percent, valueText, detailText) {
    const v = document.getElementById("dyn-" + id);
    const bar = document.getElementById("dyn-" + id + "-bar");
    const d = document.getElementById("dyn-" + id + "-detail");
    if (v) v.textContent = valueText;
    if (bar) {
      const p = Math.min(100, Math.max(0, percent || 0));
      bar.style.transform = "scaleX(" + (p / 100) + ")";
      bar.classList.toggle("hot", p >= 85);
      bar.classList.toggle("warm", p >= 65 && p < 85);
    }
    if (d) d.textContent = detailText || "";
  }
  function setText(id, text) {
    const el = document.getElementById(id);
    if (el) el.textContent = text;
  }

  /* 只更新动态数值，不重绘整页（自动刷新不闪、不丢滚动位置） */
  function updateHomeDynamic(status) {
    const r = status.resources || {};
    setText("dyn-uptime", fmtUptime(status.uptimeSec));
    setText("dyn-mtproto", status.mtproto?.label || "未知");
    if (r.cpu) setRes("cpu", r.cpu.percent, pct1(r.cpu.percent), `${r.cpu.cores} 核总和`);
    if (r.memory) setRes("mem", r.memory.percent, pct1(r.memory.percent), `${fmtBytes(r.memory.used)} / ${fmtBytes(r.memory.total)}`);
    if (r.disk) setRes("disk", r.disk.percent, pct1(r.disk.percent), `${fmtBytes(r.disk.used)} / ${fmtBytes(r.disk.total)}`);
    if (r.process) {
      setRes("proc-cpu", r.process.cpuPercent, pct1(r.process.cpuPercent), "全部核心总和口径");
      setRes("proc-mem", r.process.memoryPercent, fmtBytes(r.process.rss),
        `占系统内存 ${pct1(r.process.memoryPercent)} · 堆 ${fmtBytes(r.process.heapUsed)} / ${fmtBytes(r.process.heapTotal)} · PID ${r.process.pid}`);
    }
    renderHomeWorkbench(status);
    if (r.sampledAt) {
      setText("dyn-sampled", "更新于 " + new Date(r.sampledAt).toLocaleTimeString("zh-CN", { hour12: false }) + " · 每 10 秒自动刷新");
    }
    $("#app-title").textContent = status.displayName || "Musegram Panel";
    $("#app-sub").textContent = `v${status.version}`;
  }

  /* 主页工作台队列窗口（ALAS 风格 Pending/Running/Waiting + NextRun）：
     无任务留空，不堆占位文案；随主页 10 秒轮询实时刷新。 */
  function workbenchBucketHTML(tasks) {
    const groups = ["Running", "Pending", "Waiting", "Paused"];
    return groups.map((g) => {
      const items = tasks.filter((t) => t.bucket === g);
      if (!items.length) return "";
      return `<div class="wb-group"><div class="wb-group-title">${g}（${items.length}）</div>` +
        items.map((t) => `<div class="wb-row">
          <span class="wb-main">${escape(t.label)}<span class="wb-sub">${t.lane === "long" ? "长任务道" : t.lane === "inbox" ? "收件箱道" : "交互道"} · 优先级 ${t.priority}${t.nextRunAt ? " · NextRun " + escape(new Date(t.nextRunAt).toLocaleString("zh-CN", { hour12: false })) : ""}${t.needsHuman ? " · 需人工处理" : ""}</span></span>
        </div>`).join("") + `</div>`;
    }).join("");
  }
  function renderHomeWorkbench(status) {
    const el = $("#home-workbench");
    if (!el) return;
    const tasks = Array.isArray(status.workbench) ? status.workbench : [];
    // 常驻可见入口：无任务时内容区留空，但标题行保留「空闲」，
    // 让用户能确认工作台功能存在；有任务显示分组与 NextRun。
    el.innerHTML = `<div class="card info-card home-card">
      <div class="info-section-title">工作台队列${status.workbenchFloodWait ? ` · 限流等待 ${status.workbenchFloodWait} 秒` : tasks.length ? "" : " · 空闲"}</div>
      ${workbenchBucketHTML(tasks)}
    </div>`;
  }

  async function wireAppTokenCard() {
    const val = $("#app-token-value");
    if (!val) return;
    let revealed = false;
    const render = () => {
      const t = val.dataset.token || "";
      val.textContent = t ? (revealed ? t : maskSecret(t)) : "未生成，点「重新生成」创建";
      const btn = $("#app-token-toggle");
      if (btn) btn.textContent = revealed ? "隐藏" : "查看";
    };
    const show = (d) => {
      val.dataset.token = d && d.configured ? d.pairingToken : "";
      revealed = false;
      render();
    };
    val.style.cursor = "pointer";
    val.title = "点击查看 / 隐藏";
    val.onclick = () => { if (val.dataset.token) { revealed = !revealed; render(); } };
    const toggleBtn = $("#app-token-toggle");
    if (toggleBtn) toggleBtn.onclick = () => val.onclick();
    try { show(await get("/app-token")); }
    catch (e) { val.textContent = "仅 Owner 可见"; }
    const copyBtn = $("#app-token-copy");
    if (copyBtn) copyBtn.onclick = async () => {
      const t = val.dataset.token || "";
      if (!t) { toast("暂无 Token"); return; }
      try { await navigator.clipboard.writeText(t); toast("✅ Token 已复制"); }
      catch { toast("复制失败，请长按手动复制"); }
    };
    const rotBtn = $("#app-token-rotate");
    if (rotBtn) rotBtn.onclick = async () => {
      if (!(await confirmSheet("重新生成后，旧 Token 和已登录 App 将失效，确定？"))) return;
      try { show(await post("/app-token", {})); toast("✅ 已生成新 Token"); }
      catch (e) { toast("❌ " + e.message); }
    };
    const revBtn = $("#app-token-revoke");
    if (revBtn) revBtn.onclick = async () => {
      if (!(await confirmSheet("撤销后 App 将无法登录，确定？"))) return;
      try { show(await api("DELETE", "/app-token")); toast("✅ 已撤销"); }
      catch (e) { toast("❌ " + e.message); }
    };
  }

  function renderHome(status, me, config) {
    const card = $("#home-status");

    let statusClass = "err", statusText = "关闭";
    if (status.enabled) {
      if (status.botRunning && status.httpRunning) { statusClass = "ok"; statusText = "全部运行中"; }
      else if (status.botRunning) { statusClass = "warn"; statusText = "Bot运行 / HTTP停止"; }
      else if (status.httpRunning) { statusClass = "warn"; statusText = "HTTP运行 / Bot停止"; }
      else { statusClass = "err"; statusText = "已启用但服务未运行"; }
    }

    let tunnelText = "关闭";
    if (config.tunnelRunning && (config.tunnelCurrentUrl || config.tunnelUrl)) {
      tunnelText = config.tunnelCurrentUrl || config.tunnelUrl;
    } else if (config.tunnelMode === "cloudflare") {
      tunnelText = "启动中…";
    } else if (config.tunnelMode === "manual") {
      tunnelText = "手动模式";
    }

    const stats = [
      { label: "版本", value: escape(status.version || "-") },
      { label: "插件", value: status.pluginCount ?? "-" },
      { label: "命令", value: status.commandCount ?? "-" },
      { label: "内置", value: status.builtinCount ?? "-" },
      { label: "前缀", value: escape((status.prefixes || ["."]).join(" ")) },
      { label: "管理员", value: status.adminCount ?? "-" },
    ].map(s => `<div class="home-stat"><div class="home-stat-label">${s.label}</div><div class="home-stat-value">${s.value}</div></div>`).join("");

    card.innerHTML = `
      <div class="home-head">
        <div class="home-head-main">
          <div class="home-title">${escape(status.displayName || "Musegram Panel")}</div>
          <div class="home-sub">@${escape(me.username || "-")} · ${me.isOwner ? "Owner" : "Admin"} · v${escape(status.version || "-")}</div>
        </div>
        <span class="home-status"><span class="status-dot ${statusClass}"></span>${escape(statusText)}</span>
      </div>

      <div class="card info-card home-card">
        <div class="home-stats">${stats}</div>
        <div class="info-rows">
          <div class="info-row">
            <div class="info-label">运行时长</div>
            <div class="info-value" id="dyn-uptime">-</div>
          </div>
          <div class="info-row">
            <div class="info-label">MTProto</div>
            <div class="info-value" id="dyn-mtproto">-</div>
          </div>
          ${(window.MusegramNative && window.MusegramNative.getVersion) ? `
          <div class="info-row">
            <div class="info-label">客户端版本</div>
            <div class="info-value">${escape(window.MusegramNative.getVersion() || "-")}</div>
          </div>` : ""}
        </div>
      </div>

      <div id="home-workbench"></div>

      <div class="card info-card home-card">
        <div class="info-section-title">资源占用</div>
        ${resRow("cpu", "CPU")}
        ${resRow("mem", "内存")}
        ${resRow("disk", "硬盘")}
        ${resRow("proc-cpu", "进程 CPU")}
        ${resRow("proc-mem", "进程内存")}
        <div class="res-sampled" id="dyn-sampled"></div>
      </div>

      <div class="card info-card home-card">
        <div class="info-section-title">服务状态</div>
        <div class="info-rows">
          <div class="info-row">
            <div class="info-label">HTTP</div>
            <div class="info-value mono">${escape(status.bind || "-")}</div>
          </div>
          <div class="info-row">
            <div class="info-label">公网</div>
            <div class="info-value mono">${escape(status.publicBaseUrl || "-")}</div>
          </div>
          <div class="info-row">
            <div class="info-label">Bot</div>
            <div class="info-value">${status.botConfigured ? "已配置" : "未配置"} · ${status.botRunning ? '<span class="badge ok">运行中</span>' : '<span class="badge err">停止</span>'}</div>
          </div>
          <div class="info-row">
            <div class="info-label">Tunnel</div>
            <div class="info-value mono">${escape(config.tunnelMode || "-")} · ${escape(tunnelText)}</div>
          </div>
          <div class="info-row">
            <div class="info-label">用户</div>
            <div class="info-value">@${escape(me.username || "-")} <span class="muted">(${escape(String(me.id))})</span> · ${me.isOwner ? '<span class="badge ok">Owner</span>' : '<span class="badge">Admin</span>'}</div>
          </div>
          <div class="info-row">
            <div class="info-label">Owner</div>
            <div class="info-value mono">${status.ownerId ? escape(String(status.ownerId)) : "未知"}</div>
          </div>
        </div>
      </div>

      <div class="card info-card home-card" id="app-token-card">
        <div class="info-section-title">App 登录 Token</div>
        <div class="muted home-token-note">默认遮罩，点击查看；复制无需展开。持有 Token 等于 Owner 登录，勿外泄；轮换后旧 Token 立即失效。</div>
        <div class="mono home-token-value" id="app-token-value">加载中…</div>
        <div class="home-token-actions">
          <button class="btn filled" id="app-token-copy" style="flex:1">复制 Token</button>
          <button class="btn" id="app-token-toggle">查看</button>
          <button class="btn" id="app-token-rotate">重新生成</button>
          <button class="btn" id="app-token-revoke" style="color:#e5484d">撤销</button>
        </div>
      </div>
    `;
    homeRendered = true;
    updateHomeDynamic(status);
    wireAppTokenCard();
  }

  async function loadHome(opts) {
    if (homeLoading && opts?.silent) return;
    homeLoading = true;
    try {
      const statusPath = "/status" + (opts?.manual ? "?manual=1" : "");
      if (opts?.silent && homeRendered) {
        updateHomeDynamic(await get(statusPath));
        return;
      }
      const cached = (!opts?.manual && !homeRendered) ? readHomeCache() : null;
      if (cached) renderHome(cached.status, cached.me, cached.config);
      const [status, me, config] = await Promise.all([get(statusPath), get("/me"), get("/config")]);
      saveHomeCache(status, me, config);
      renderHome(status, me, config);
    } catch (e) {
      if (opts?.rethrow) throw e;
      if (!opts?.silent && !homeRendered) toast("加载首页失败: " + e.message);
      else if (!opts?.silent && homeRendered) toast("网络异常，显示缓存数据");
    } finally {
      homeLoading = false;
    }
  }

  /* ===== TPM ===== */
  let tpmTab = "remote";
  let tpmSourceId = "official";
  let tpmSources = [];
  let tpmItems = [];
  const PERMISSION_LABELS = {
    network: "网络",
    filesystem: "本地文件",
    exec: "执行命令",
    "telegram-admin": "群管理",
    credentials: "需填密钥",
  };
  function permissionText(p) {
    return (p.permissions || [])
      .map((x) => PERMISSION_LABELS[x] || x)
      .join(" / ");
  }
  function pluginMetaLine(p) {
    const parts = [];
    if (p.author) parts.push("作者 " + p.author);
    const perms = permissionText(p);
    if (perms) parts.push("权限：" + perms);
    if (p.conflictWithOfficial) parts.push("与官方源同名，安装将使用本源版本");
    if (p.thirdParty && p.remoteVersion) parts.push("更新将备份本地版本");
    if (p.minMusegramVersion) parts.push("需 Musegram ≥ v" + p.minMusegramVersion);
    return parts.length
      ? `<div class="plugin-meta">${escape(parts.join(" · "))}</div>`
      : "";
  }
  function renderSourceTabs() {
    const bar = $("#tpm-source-tabs");
    if (!bar) return;
    bar.classList.toggle("hidden", tpmTab !== "remote" || !tpmSources.length);
    bar.innerHTML = tpmSources.map((src) => `
      <button class="source-tab ${src.id === tpmSourceId ? "active" : ""}"
        data-source-tab="${escape(src.id)}" role="tab"
        aria-selected="${src.id === tpmSourceId ? "true" : "false"}">
        ${src.official ? "" : '<span class="src-dot" aria-hidden="true"></span>'}
        ${escape(src.name)}<span class="src-count">${src.pluginCount}</span>
      </button>`).join("");
    $$("[data-source-tab]").forEach((b) => {
      b.onclick = () => {
        if (b.dataset.sourceTab === tpmSourceId) return;
        haptic();
        tpmSourceId = b.dataset.sourceTab;
        renderSourceTabs();
        renderSourceInfo();
        renderTpmRemoteList();
      };
    });
    const active = bar.querySelector(".source-tab.active");
    if (active) active.scrollIntoView({ block: "nearest", inline: "nearest" });
  }
  function renderSourceInfo() {
    const box = $("#tpm-source-info");
    if (!box) return;
    const src = tpmSources.find((x) => x.id === tpmSourceId);
    if (tpmTab !== "remote" || !src) { box.innerHTML = ""; return; }
    const badge = src.official
      ? '<span class="badge ok">官方源</span>'
      : '<span class="badge err">第三方源 · 非官方</span>';
    const legacy = src.legacy && !src.official
      ? ' <span class="badge warn">旧格式源</span>' : "";
    const home = src.homepage
      ? ` · <a href="${escapeAttr(src.homepage)}" target="_blank" rel="noopener">主页</a>` : "";
    const desc = src.description ? `<div>${escape(src.description)}</div>` : "";
    const err = src.error ? `<div>⚠️ 拉取失败：${escape(src.error)}</div>` : "";
    box.innerHTML = `<div class="source-info ${src.official ? "" : "third-party"}">
      <div class="src-title">${escape(src.name)} ${badge}${legacy}</div>
      <div>作者 ${escape(src.author)} · ${src.pluginCount} 个插件${home}</div>
      ${desc}${err}
    </div>`;
  }
  function renderTpmRemoteList() {
    const list = $("#tpm-list");
    const stats = $("#tpm-stats");
    const src = tpmSources.find((x) => x.id === tpmSourceId);
    const items = tpmItems.filter((x) => (x.sourceId || "official") === tpmSourceId);
    const enabledN = items.filter((x) => x.status === "installed" || x.status === "local").length;
    const disabledN = items.filter((x) => x.status === "disabled").length;
    stats.innerHTML = `${escape(src ? src.name : "")} · 共 ${items.length} 个 | 已启用 ${enabledN} | 已装未启用 ${disabledN} | 未安装 ${items.length - enabledN - disabledN}${src && !src.official ? " | ⚠️ 第三方源" : ""}`;
    if (!items.length) {
      list.innerHTML = `<div class="empty">${src && src.error ? "❌ 该源拉取失败" : "无结果"}</div>`;
      return;
    }
    renderChunked(list, items, (p) => pluginCard(p, `
          <div class="title">${escape(p.name)} ${pluginBadges(p)}</div>
          <div class="desc">${escape(cleanDesc(p.desc))}</div>
          ${pluginVersionLine(p)}
          ${pluginMetaLine(p)}`, pluginActionButtons(p)),
      { first: 20, onChunk: () => { wireTpmButtons("remote"); wirePluginDetails(); } });
    animateListIn(list, 0);
  }
  let currentSettingsId = "";

  function pluginBadges(p) {
    // Single state machine: 未安装 -> 已安装·未启用 -> 已启用.
    const statusBadge = p.status === "installed" || p.status === "local"
      ? '<span class="badge ok status-badge">已启用</span>'
      : p.status === "disabled"
        ? '<span class="badge warn status-badge">已安装 · 未启用</span>'
        : '<span class="badge status-badge">未安装</span>';
    const lazyBadge = (p.status === "installed" || p.status === "local") && p.lazy && !p.loaded
      ? ' <span class="badge">待首次调用</span>' : "";
    const autoBadge = p.auto
      ? ` <span class="badge warn">自动${p.autoKinds && p.autoKinds.length ? " · " + escape(p.autoKinds.join("/")) : ""}</span>`
      : "";
    const thirdPartyBadge = p.thirdParty
      ? ' <span class="badge err">第三方</span>'
      : "";
    const updateBadge = p.hasUpdate
      ? ' <span class="badge warn">有更新</span>'
      : "";
    return statusBadge + lazyBadge + autoBadge + thirdPartyBadge + updateBadge;
  }

  function pluginVersionLine(p) {
    const parts = [];
    if (p.localVersion) parts.push("本地 v" + p.localVersion);
    if (p.remoteVersion) parts.push("远程 v" + p.remoteVersion);
    return parts.length ? `<div class="desc">${escape(parts.join(" · "))}</div>` : "";
  }

  function pluginActionButtons(p) {
    if (p.status === "disabled") {
      const updateBtn = p.hasUpdate
        ? `<button class="btn sm filled" data-tpm-update="${escape(p.name)}">更新</button>`
        : "";
      return updateBtn +
        `<button class="btn sm filled" data-tpm-enable="${escape(p.name)}">启用</button>` +
        `<button class="btn sm outlined" data-tpm-uninstall="${escape(p.name)}">卸载</button>`;
    }
    const enabled = p.status === "installed" || p.status === "local";
    if (!enabled) {
      return `<button class="btn sm filled" data-tpm-install="${escape(p.name)}">安装</button>`;
    }
    const canUpdate = p.hasUpdate || (p.thirdParty && p.remoteVersion);
    const updateBtn = canUpdate
      ? `<button class="btn sm filled" data-tpm-update="${escape(p.name)}">更新</button>`
      : "";
    return updateBtn +
      `<button class="btn sm outlined" data-tpm-disable="${escape(p.name)}">停用</button>` +
      `<button class="btn sm outlined" data-tpm-uninstall="${escape(p.name)}">卸载</button>`;
  }

  function installToast(name, r) {
    const d = (r.details || [])[0] || {};
    let msg = "✅ 已安装 " + name + (d.version ? " v" + d.version : "");
    if (d.action === "local") msg = "✅ 已用本地副本启用 " + name + (d.version ? " v" + d.version : "");
    if (d.action === "local-newer") msg = "✅ 本地版本更高，未覆盖，已启用 " + name + (d.version ? " v" + d.version : "");
    if (d.action === "updated") msg = "✅ 已更新 " + name + (d.version ? " v" + d.version : "");
    if (d.action === "installed-disabled" || d.enabled === false) {
      msg = "✅ 已安装 " + name + "，自动类插件默认关闭，点「启用」或发 .tpm enable " + name + " 后生效";
    }
    if (d.backupPath) {
      toast(msg + "；第三方原版本已备份到 " + d.backupPath, 8000);
    } else {
      toast(msg);
    }
  }

  function wireTpmButtons(tab) {
    $$("[data-tpm-install]").forEach((btn) => {
      if (btn.dataset.wiredFor === "install") return;
      btn.dataset.wiredFor = "install";
      btn.onclick = async () => {
        const name = btn.dataset.tpmInstall;
        const item = tpmItems.find(
          (x) => x.name === name && (tpmTab === "thirdparty"
            ? (x.thirdParty || (x.sourceId && x.sourceId !== "official"))
            : (x.sourceId || "official") === tpmSourceId),
        );
        if (item && item.thirdParty) {
          const perms = permissionText(item);
          const ok = await new Promise((resolve) => {
            modal("安装第三方插件",
              `插件 <b>${escape(name)}</b> 来自第三方源 <b>${escape(item.sourceName || "第三方")}</b>${item.author ? `（作者 ${escape(item.author)}）` : ""}。` +
              (perms ? `<br>声明权限：${escape(perms)}。` : "") +
              `<br>第三方插件可访问你的 Telegram 账号与服务器，框架不做代码审查。确认安装？`,
              [
                { label: "取消", primary: false, action: () => resolve(false) },
                { label: "确认安装", primary: true, action: () => resolve(true) },
              ],
              () => resolve(false));
          });
          if (!ok) return;
        }
        const done = setBtnLoading(btn, "安装中…");
        try {
          const r = await post("/tpm/install", { names: [name] });
          if (r.failed?.length) { toast("❌ " + r.failed[0].error); done(); loadTpm(tab); }
          else {
            const d = (r.details || [])[0] || {};
            if (d.enabled === false) {
              installToast(name, r);
              loadTpm(tab);
              return;
            }
            const item = btn.closest(".list-item");
            if (item) {
              const badge = item.querySelector(".status-badge");
              if (badge) { badge.className = "badge ok status-badge"; badge.textContent = "已装"; }
              btn.className = "btn sm outlined"; btn.textContent = "卸载";
              btn.removeAttribute("data-tpm-install");
              btn.setAttribute("data-tpm-uninstall", name);
              btn.disabled = false; btn.classList.remove("loading");
              wireTpmButtons(tab);
            }
            installToast(name, r);
            refreshAfterOp(tab);
          }
        } catch (e) { toast("❌ " + e.message); done(); }
      };
    });
    $$("[data-tpm-update]").forEach((btn) => {
      if (btn.dataset.wiredFor === "update") return;
      btn.dataset.wiredFor = "update";
      btn.onclick = async () => {
        const name = btn.dataset.tpmUpdate;
        const done = setBtnLoading(btn, "更新中…");
        try {
          const r = await post("/tpm/install", { names: [name] });
          if (r.failed?.length) { toast("❌ " + r.failed[0].error); done(); loadTpm(tab); }
          else {
            installToast(name, r);
            refreshAfterOp(tab);
          }
        } catch (e) { toast("❌ " + e.message); done(); }
      };
    });
    $$("[data-tpm-enable]").forEach((btn) => {
      if (btn.dataset.wiredFor === "enable") return;
      btn.dataset.wiredFor = "enable";
      btn.onclick = async () => {
        const name = btn.dataset.tpmEnable;
        const done = setBtnLoading(btn, "启用中…");
        try {
          const r = await post("/tpm/enable", { names: [name] });
          if (r.failed?.length) { toast("❌ " + r.failed[0].error); done(); }
          else { toast("✅ 已启用 " + name); loadTpm(tab); }
        } catch (e) { toast("❌ " + e.message); done(); }
      };
    });
    $$("[data-tpm-disable]").forEach((btn) => {
      if (btn.dataset.wiredFor === "disable") return;
      btn.dataset.wiredFor = "disable";
      btn.onclick = async () => {
        const name = btn.dataset.tpmDisable;
        const done = setBtnLoading(btn, "停用中…");
        try {
          const r = await post("/tpm/disable", { names: [name] });
          if (r.failed?.length) { toast("❌ " + r.failed[0].error); done(); }
          else { toast("✅ 已停用 " + name + "，文件保留，可随时启用"); loadTpm(tab); }
        } catch (e) { toast("❌ " + e.message); done(); }
      };
    });
    $$("[data-tpm-uninstall]").forEach((btn) => {
      if (btn.dataset.wiredFor === "uninstall") return;
      btn.dataset.wiredFor = "uninstall";
      btn.onclick = () => {
        const name = btn.dataset.tpmUninstall;
        modal("卸载插件", `确定卸载 <b>${escape(name)}</b>？官方插件移回 plugins-available，第三方插件移入 backups 备份，不直接删除。`, [
          { label: "取消", primary: false },
          { label: "卸载", primary: true, action: async () => {
            const done = setBtnLoading(btn, "卸载中…");
            try {
              const r = await post("/tpm/uninstall", { names: [name] });
              if (r.ok?.length) {
                const d = (r.details || [])[0] || {};
                if (tab === "installed") {
                  btn.closest(".list-item")?.remove();
                } else {
                  const item = btn.closest(".list-item");
                  if (item) {
                    const badge = item.querySelector(".status-badge");
                    if (badge) { badge.className = "badge err status-badge"; badge.textContent = "未装"; }
                    btn.className = "btn sm filled"; btn.textContent = "安装";
                    btn.removeAttribute("data-tpm-uninstall");
                    btn.setAttribute("data-tpm-install", name);
                    btn.disabled = false; btn.classList.remove("loading");
                    wireTpmButtons(tab);
                  }
                }
                toast("✅ 已卸载 " + name + (d.movedTo ? "，文件已移至 " + d.movedTo : ""), d.movedTo ? 8000 : 3000);
                refreshAfterOp(tab);
              } else { toast("❌ " + (r.failed?.[0]?.error || "失败")); done(); loadTpm(tab); }
            } catch (e) { toast("❌ " + e.message); done(); }
          }},
        ]);
      };
    });
  }

  const TPM_TAB_ORDER = { remote: 0, installed: 1, thirdparty: 2, builtin: 3 };
  async function loadTpm(tab, isRetry, opts) {
    const prevTab = tpmTab;
    tpmTab = tab || tpmTab;
    const dir = (TPM_TAB_ORDER[tpmTab] ?? 0) - (TPM_TAB_ORDER[prevTab] ?? 0);
    setTpmSegment(tpmTab);
    const list = $("#tpm-list");
    const stats = $("#tpm-stats");
    list.classList.add("list-loading");
    list.setAttribute("aria-busy", "true");
    try {
      await ensureHelpData();
      if (tpmTab === "remote") {
        const q = $("#tpm-q").value.trim();
        const data = await get("/tpm/search?q=" + encodeURIComponent(q));
        tpmSources = data.sources || [];
        tpmItems = data.items || [];
        if (!tpmSources.some((x) => x.id === tpmSourceId)) {
          tpmSourceId = tpmSources.length ? tpmSources[0].id : "official";
        }
        renderSourceTabs();
        renderSourceInfo();
        renderTpmRemoteList();
      } else if (tpmTab === "thirdparty") {
        renderSourceTabs();
        renderSourceInfo();
        const q = $("#tpm-q").value.trim();
        const data = await get("/tpm/search?q=" + encodeURIComponent(q));
        tpmSources = data.sources || [];
        tpmItems = data.items || [];
        const items = tpmItems.filter((x) => x.thirdParty || (x.sourceId && x.sourceId !== "official"));
        const installed = items.filter((x) => x.status === "installed" || x.status === "local" || x.status === "disabled").length;
        stats.innerHTML = `第三方插件共 ${items.length} 个 | ✅ ${installed} 已装 | ❌ ${items.length - installed} 未装 | ⚠️ 非官方源，安装前请确认来源`;
        if (!items.length) {
          list.innerHTML = '<div class="empty">暂无第三方插件，可在设置里添加第三方源</div>';
          return;
        }
        renderChunked(list, items, (p) => pluginCard(p, `
              <div class="title">${escape(p.name)} ${pluginBadges(p)}</div>
              <div class="desc">${escape(cleanDesc(p.desc))}</div>
              ${pluginVersionLine(p)}
              ${pluginMetaLine(p)}`, pluginActionButtons(p)),
          { first: 20, onChunk: () => { wireTpmButtons("remote"); wirePluginDetails(); } });
      } else if (tpmTab === "builtin") {
        renderSourceTabs();
        renderSourceInfo();
        const data = await get("/tpm/builtin");
        const q = $("#tpm-q").value.trim().toLowerCase();
        const items = (data.items || []).filter((p) =>
          !q || p.name.toLowerCase().includes(q) ||
          (p.label || "").toLowerCase().includes(q) ||
          (p.desc || "").toLowerCase().includes(q));
        stats.innerHTML = `官方内置 ${data.count} 个插件 · 只读展示，不能安装/卸载，开关在设置页「内置插件」`;
        if (!items.length) {
          list.innerHTML = '<div class="empty">无结果</div>';
          return;
        }
        renderChunked(list, items, (p) => pluginCard(p, `
              <div class="title">${escape(p.label)} · ${escape(p.name)}
                <span class="badge ok">内置</span>${p.core ? '<span class="badge warn">核心</span>' : ""}${p.selfUse ? '<span class="badge warn">自用</span>' : ""}${p.auto ? '<span class="badge warn">自动</span>' : ""}<span class="badge ${p.enabled ? "ok" : "err"}">${p.enabled ? "已启用" : "已关闭"}</span>
              </div>
              <div class="desc">${escape(cleanDesc(p.desc))}</div>
              ${p.commands && p.commands.length ? `<div class="plugin-meta">${p.commands.map((c) => "." + escape(c)).join("  ")}</div>` : ""}`, ""),
          { first: 20, onChunk: () => wirePluginDetails() });
      } else {
        renderSourceTabs();
        renderSourceInfo();
        const data = await get("/tpm/installed?verbose=1");
        const iq = $("#tpm-q").value.trim().toLowerCase();
        const installedItems = (data.items || []).filter((p) => !iq ||
          p.name.toLowerCase().includes(iq) || (p.desc || "").toLowerCase().includes(iq) ||
          (helpGroupFor(p.name)?.commands || []).some((c) => c.name.toLowerCase().includes(iq) || (c.usage || "").toLowerCase().includes(iq)));
        stats.innerHTML = `已安装 ${data.count} 个插件`;
        if (!installedItems.length) {
          list.innerHTML = '<div class="empty">暂无已安装插件</div>';
          return;
        }
        renderChunked(list, installedItems, (p) => {
          const size = p.fileSize ? ` ${(p.fileSize / 1024).toFixed(1)}KB` : "";
          const installedAt = p.updatedAt ? new Date(p.updatedAt).toLocaleString("zh-CN") : "";
          const view = { ...p, status: p.enabled === false ? "disabled" : p.thirdParty ? "local" : "installed" };
          return pluginCard(p, `
              <div class="title">${escape(p.name)} ${pluginBadges(view)}</div>
              <div class="desc">${p.desc ? escape(cleanDesc(p.desc)) : ""}${installedAt ? " · 安装于 " + installedAt : ""}</div>
              ${pluginVersionLine(p)}
              ${pluginMetaLine(p)}`,
            `<span class="badge">${size}</span>` + pluginActionButtons(view));
        }, { first: 20, onChunk: () => { wireTpmButtons("installed"); wirePluginDetails(); } });
      }
    } catch (e) {
      if (opts?.rethrow) throw e;
      if (list.querySelector(".list-item") && !isRetry) {
        toast("⏳ " + e.message + "，自动重试中…");
        setTimeout(() => { loadTpm(tpmTab, true).catch(() => {}); }, 1500);
      } else {
        list.innerHTML = `<div class="empty">❌ ${escape(e.message)}</div>`;
      }
    } finally {
      list.classList.remove("list-loading");
      list.removeAttribute("aria-busy");
      animateListIn(list, dir);
      stats.classList.remove("stats-enter");
      requestAnimationFrame(() => stats.classList.add("stats-enter"));
    }
  }


  /* ===== Install all (current source, not-yet-installed) ===== */
  async function startTpmInstallAll() {
    const btn = $("#tpm-install-all");
    if (!btn || btn.disabled) return;
    haptic();
    if (tpmTab === "builtin") {
      toast("官方内置插件无需安装，在设置页「内置插件」开关");
      return;
    }
    if (tpmTab !== "remote") {
      toast("切到「远程」标签页后可全部安装当前源插件");
      return;
    }
    // 先刷新商城数据，避免用旧列表装已删除插件
    await loadTpm("remote").catch(() => {});
    const targets = tpmItems.filter(
      (x) => (x.sourceId || "official") === tpmSourceId && x.status === "remote",
    );
    if (!targets.length) {
      toast("当前源没有未安装的插件");
      return;
    }
    const src = tpmSources.find((x) => x.id === tpmSourceId);
    const ok = await new Promise((resolve) => {
      modal("全部安装",
        `将安装当前源 <b>${escape(src ? src.name : "")}</b> 未安装的 <b>${targets.length}</b> 个插件。` +
        `<br>带自动监听/定时副作用的插件安装后默认关闭，不会自动启用，需逐个点「启用」或发 .tpm enable 插件名。确认继续？`,
        [
          { label: "取消", primary: false, action: () => resolve(false) },
          { label: "全部安装", primary: true, action: () => resolve(true) },
        ],
        () => resolve(false));
    });
    if (!ok) return;
    const doneBtn = setBtnLoading(btn, "安装中…");
    const stream = createStreamBox("全部安装");
    stream.push(`开始安装 ${targets.length} 个插件…`);
    let okCount = 0;
    const disabledNames = [];
    const failed = [];
    for (let i = 0; i < targets.length; i++) {
      const name = targets[i].name;
      stream.setProgress(i, targets.length);
      stream.push(`⏳ 安装 ${name}…`);
      try {
        const r = await post("/tpm/install", { names: [name] });
        if (r.failed?.length) {
          failed.push(name + "：" + r.failed[0].error);
          stream.push(`❌ 失败 ${name}：${r.failed[0].error}`);
        } else {
          okCount++;
          const d = (r.details || [])[0] || {};
          if (d.enabled === false) {
            disabledNames.push(name);
            stream.push(`✅ 已安装 ${name}（自动类默认关闭）`);
          } else {
            stream.push(`✅ 已安装并启用 ${name}`);
          }
        }
      } catch (e) {
        failed.push(name + "：" + e.message);
        stream.push(`❌ 失败 ${name}：${e.message}`);
      }
      stream.setProgress(i + 1, targets.length);
    }
    let summary = `📊 全部安装完成：成功 ${okCount}/${targets.length}，失败 ${failed.length}`;
    if (disabledNames.length) summary += `；${disabledNames.length} 个自动类已安装未启用`;
    if (failed.length) summary += `；失败：${failed.join("；")}`;
    stream.finish(summary);
    doneBtn();
    loadTpm("remote");
  }

  /* ===== Uninstall all installed feature plugins (config in assets/ untouched) ===== */
  async function startTpmUninstallAll() {
    const btn = $("#tpm-uninstall-all");
    if (!btn || btn.disabled) return;
    haptic();
    let targets = [];
    try {
      const data = await get("/tpm/installed");
      targets = (data.items || data.plugins || [])
        .map((x) => x.name)
        .filter(Boolean);
    } catch (e) {
      toast("❌ 读取已安装列表失败：" + e.message);
      return;
    }
    if (!targets.length) {
      toast("没有已安装的功能插件");
      return;
    }
    const ok = await new Promise((resolve) => {
      modal("全部卸载",
        `将卸载全部 <b>${targets.length}</b> 个已安装功能插件（官方移回可用目录，第三方移入备份）。` +
        `<br>插件配置保留不变，重装即可恢复；内置插件不受影响。确认继续？`,
        [
          { label: "取消", primary: false, action: () => resolve(false) },
          { label: "全部卸载", primary: true, action: () => resolve(true) },
        ],
        () => resolve(false));
    });
    if (!ok) return;
    const doneBtn = setBtnLoading(btn, "卸载中…");
    const stream = createStreamBox("全部卸载");
    stream.push(`开始卸载 ${targets.length} 个插件…`);
    let okCount = 0;
    const failed = [];
    for (let i = 0; i < targets.length; i++) {
      const name = targets[i];
      stream.setProgress(i, targets.length);
      stream.push(`⏳ 卸载 ${name}…`);
      try {
        const r = await post("/tpm/uninstall", { names: [name] });
        if (r.failed?.length) {
          failed.push(name + "：" + r.failed[0].error);
          stream.push(`❌ 失败 ${name}：${r.failed[0].error}`);
        } else {
          okCount++;
          stream.push(`✅ 已卸载 ${name}（配置保留）`);
        }
      } catch (e) {
        failed.push(name + "：" + e.message);
        stream.push(`❌ 失败 ${name}：${e.message}`);
      }
      stream.setProgress(i + 1, targets.length);
    }
    let summary = `📊 全部卸载完成：成功 ${okCount}/${targets.length}，失败 ${failed.length}；配置保留，重装可恢复`;
    if (failed.length) summary += `；失败：${failed.join("；")}`;
    stream.finish(summary);
    doneBtn();
    loadTpm(tpmTab === "builtin" ? "remote" : tpmTab);
  }

  /* ===== Batch upload install: pick .ts files -> 检测 -> candidates -> install ===== */
  const UPLOAD_MAX_FILES = 50;
  const UPLOAD_MAX_BYTES = 2 * 1024 * 1024;
  let uploadBusy = false;

  function uploadCandidateRow(item, index) {
    const badges = [];
    if (!item.isPlugin) badges.push('<span class="badge err">非插件文件</span>');
    else if (item.installable) badges.push('<span class="badge ok">可安装</span>');
    else badges.push('<span class="badge err">不可安装</span>');
    if (item.auto) {
      badges.push(`<span class="badge warn">自动${item.autoKinds?.length ? " · " + escape(item.autoKinds.join("/")) : ""} · 默认不启用</span>`);
    }
    if (item.existing === "enabled") badges.push('<span class="badge warn">覆盖已启用</span>');
    else if (item.existing === "disabled") badges.push('<span class="badge warn">覆盖未启用副本</span>');
    else if (item.existing === "available") badges.push('<span class="badge warn">与官方源同名</span>');
    else if (item.existing === "builtin") badges.push('<span class="badge err">内置同名</span>');
    const meta = [];
    if (item.version) meta.push("v" + item.version);
    if (item.catalogVersion) meta.push("清单 v" + item.catalogVersion);
    meta.push((item.sizeBytes / 1024).toFixed(1) + " KB");
    if (item.commands?.length) meta.push("命令 " + item.commands.map((c) => "." + c).join(" "));
    const notes = [...(item.reasons || []), ...(item.conflicts || [])]
      .map((x) => `<div class="upload-note">${escape(x)}</div>`).join("");
    return `<label class="upload-candidate ${item.installable ? "" : "upload-disabled"}">
      <input type="checkbox" data-upload-index="${index}" ${item.installable ? "checked" : "disabled"} />
      <span class="upload-main">
        <span class="upload-title">${escape(item.name || item.fileName)} ${badges.join(" ")}</span>
        <span class="upload-meta">${escape(item.fileName)} · ${escape(meta.join(" · "))}</span>
        ${item.desc ? `<span class="upload-meta">${escape(cleanDesc(item.desc))}</span>` : ""}
        ${notes}
      </span>
    </label>`;
  }

  async function startTpmUploadInstall(picked, candidates, btn) {
    const selected = candidates.filter((item, i) => {
      const box = document.querySelector(`[data-upload-index="${i}"]`);
      return item.installable && box && box.checked;
    });
    if (!selected.length) { toast("请先勾选要安装的插件"); return; }
    if (uploadBusy) return;
    uploadBusy = true;
    const doneBtn = setBtnLoading(btn, "安装中…");
    closeModal();
    const stream = createStreamBox("批量上传安装");
    let okCount = 0;
    const failed = [];
    try {
      for (let i = 0; i < selected.length; i++) {
        const item = selected[i];
        const file = picked.find((f) => f.fileName === item.fileName && f.name === item.name)
          || picked.find((f) => f.fileName === item.fileName);
        stream.push(`⏳ 正在安装 ${item.name}（${i + 1}/${selected.length}）…`);
        try {
          if (!file) throw new Error("文件内容丢失，请重新选择");
          const r = await post("/tpm/upload/install", {
            files: [{ fileName: file.fileName, content: file.content }],
          });
          if (r.failed?.length) throw new Error(r.failed[0].error);
          const d = (r.details || [])[0] || {};
          okCount++;
          let line = d.enabled === false
            ? `✅ 已安装 ${item.name}，自动类默认不启用，点「启用」或发 .tpm enable ${item.name} 后生效`
            : `✅ 已安装并启用 ${item.name}${d.version ? " v" + d.version : ""}`;
          if (d.backupPath) line += `；原文件已备份到 ${d.backupPath}`;
          stream.updateLast(line);
        } catch (e) {
          failed.push(item.name + "：" + e.message);
          stream.updateLast(`❌ 失败 ${item.name}：${e.message}`);
        }
        stream.setProgress(i + 1, selected.length);
      }
    } finally {
      uploadBusy = false;
      doneBtn();
    }
    let summary = `📊 批量上传安装完成：成功 ${okCount}/${selected.length}，失败 ${failed.length}`;
    if (failed.length) summary += `；失败：${failed.join("；")}`;
    stream.finish(summary);
    refreshAfterOp(tpmTab === "builtin" ? "remote" : tpmTab);
  }

  async function handleTpmUploadPick(fileList) {
    const files = [...(fileList || [])];
    if (!files.length || uploadBusy) return;
    if (files.length > UPLOAD_MAX_FILES) {
      toast(`单批最多 ${UPLOAD_MAX_FILES} 个文件，本次选了 ${files.length} 个，请分批上传`, 4500);
      return;
    }
    haptic();
    // Read locally first; oversize files are listed but never sent.
    const picked = [];
    const localRejected = [];
    for (const file of files) {
      if (file.size > UPLOAD_MAX_BYTES) {
        localRejected.push({
          fileName: file.name, name: file.name.replace(/\.ts$/i, ""),
          sizeBytes: file.size, isPlugin: false, installable: false,
          reasons: [`文件 ${(file.size / 1024 / 1024).toFixed(2)} MB 超过单文件 2 MB 上限`],
          version: null, desc: "", commands: [], auto: false, autoKinds: [],
          conflicts: [], existing: "none", catalogVersion: null, landsAs: null,
        });
        continue;
      }
      try {
        const content = await file.text();
        picked.push({
          fileName: file.name,
          name: file.name.replace(/\.ts$/i, ""),
          content,
        });
      } catch {
        localRejected.push({
          fileName: file.name, name: file.name.replace(/\.ts$/i, ""),
          sizeBytes: file.size, isPlugin: false, installable: false,
          reasons: ["文件读取失败，请重新选择"],
          version: null, desc: "", commands: [], auto: false, autoKinds: [],
          conflicts: [], existing: "none", catalogVersion: null, landsAs: null,
        });
      }
    }
    const listHtml = files.map((f) =>
      `<div class="upload-note">${escape(f.name)} · ${(f.size / 1024).toFixed(1)} KB</div>`).join("");
    let candidates = null;
    modal("批量上传插件",
      `<div class="upload-intro">已选 ${files.length} 个文件（单文件上限 2 MB，单批上限 ${UPLOAD_MAX_FILES} 个）。点「检测」识别插件、版本、命令与冲突，再勾选安装。自动类插件安装后默认不启用。</div>` +
      `<div class="upload-list">${listHtml}</div><div id="upload-candidates"></div>`,
      [
        { label: "取消", primary: false },
        {
          label: "检测", primary: true, keepOpen: true,
          action: async () => {
            const btn = [...document.querySelectorAll("#modal-actions .btn")]
              .find((b) => b.textContent.includes("检测"));
            if (!btn || btn.disabled || uploadBusy) return;
            const doneBtn = setBtnLoading(btn, "检测中…");
            try {
              const data = picked.length
                ? await post("/tpm/upload/inspect", {
                    files: picked.map((f) => ({ fileName: f.fileName, content: f.content })),
                  })
                : { items: [] };
              candidates = [...(data.items || []), ...localRejected];
              const box = $("#upload-candidates");
              if (box) {
                box.innerHTML =
                  `<div class="upload-intro">检测完成：${candidates.length} 个文件，${candidates.filter((x) => x.installable).length} 个可安装。勾选后点「安装所选」，逐个增量安装，覆盖前自动备份。</div>` +
                  `<div class="upload-list">${candidates.map(uploadCandidateRow).join("")}</div>`;
              }
              btn.textContent = "安装所选";
              btn.onclick = () => startTpmUploadInstall(picked, candidates || [], btn);
            } catch (e) {
              toast("❌ 检测失败：" + e.message, 4500);
            } finally {
              if (btn.textContent !== "安装所选") doneBtn();
              else { btn.disabled = false; btn.classList.remove("loading"); }
            }
          },
        },
      ]);
  }

  /* ===== SSE-based TPM update all (stream box, 5 visible lines, scrollable log) ===== */
  function startTpmUpdateStream() {
    const btn = $("#tpm-update-all");
    if (!btn || btn.disabled) return;
    haptic();
    const doneBtn = setBtnLoading(btn, "更新中…");
    const stream = createStreamBox("更新全部插件");
    stream.push("正在连接更新服务…");
    let total = 0;
    let done = 0;
    let updated = 0;
    let failedCount = 0;
    let settled = false;
    const settle = (summary) => {
      if (settled) return;
      settled = true;
      stream.finish(summary);
      doneBtn();
      if (tpmTab === "remote") loadTpm("remote");
      else loadTpm("installed");
    };
    fetch(API + "/tpm/update/stream", {
      headers: { "Authorization": "Bearer " + TOKEN },
    }).then(async (response) => {
      if (!response.ok) {
        settle("❌ 更新连接失败：" + (await response.text()));
        return;
      }
      const reader = response.body.getReader();
      const decoder = new TextDecoder();
      let buffer = "";
      while (true) {
        const { done: eof, value } = await reader.read();
        if (eof) break;
        buffer += decoder.decode(value, { stream: true });
        const parts = buffer.split("\n\n");
        buffer = parts.pop();
        for (const part of parts) {
          let eventType = "message";
          let data = "";
          for (const line of part.split("\n")) {
            if (line.startsWith("event: ")) eventType = line.slice(7);
            else if (line.startsWith("data: ")) data = line.slice(6);
          }
          if (eventType === "progress" && data) {
            try {
              const ev = JSON.parse(data);
              switch (ev.type) {
                case "start":
                  total = ev.total || 0;
                  stream.setProgress(0, total);
                  stream.push(`开始检查 ${total} 个插件…`);
                  break;
                case "checking":
                  if (ev.total) total = ev.total;
                  stream.push(`⏳ 检查 ${ev.name}…`);
                  break;
                case "updated":
                  done++; updated++;
                  stream.setProgress(done, total);
                  stream.push(`✅ 已更新 ${ev.name}${ev.version ? " v" + ev.version : ""}`);
                  break;
                case "unchanged":
                  done++;
                  stream.setProgress(done, total);
                  stream.push(`⏸ 未变 ${ev.name}`);
                  break;
                case "failed":
                  done++; failedCount++;
                  stream.setProgress(done, total);
                  stream.push(`❌ 失败 ${ev.name}：${ev.error}`);
                  break;
                case "end":
                  settle(`✅ 全部更新完成：更新 ${updated} 个，失败 ${failedCount} 个`);
                  break;
                default:
                  stream.push(`📋 ${ev.type}：${ev.name || ""}`);
              }
            } catch { /* ignore parse error */ }
          } else if (eventType === "done") {
            settle(`✅ 全部更新完成：更新 ${updated} 个，失败 ${failedCount} 个`);
          } else if (eventType === "error") {
            let msg = "未知";
            try { msg = JSON.parse(data).error || msg; } catch { /* keep default */ }
            settle("❌ 更新出错：" + msg);
          }
        }
      }
      settle(`✅ 全部更新完成：更新 ${updated} 个，失败 ${failedCount} 个`);
    }).catch((err) => {
      settle("❌ 更新连接失败：" + err.message);
    });
  }

  /* ===== Plugin help (merged into shop): expand a card for the full
     command help; 配置 jumps to its settings page when it has one. ===== */
  let helpGroups = [];
  let helpPrefix = ".";
  let helpLoaded = false;
  let helpLoading = null;

  async function ensureHelpData(force) {
    if (helpLoaded && !force) return helpGroups;
    if (helpLoading) return helpLoading;
    helpLoading = (async () => {
      try {
        const allData = await get("/help/all");
        helpGroups = allData.groups || [];
        helpPrefix = allData.prefix || ".";
        helpLoaded = true;
      } catch { /* detail falls back to card description */ }
      helpLoading = null;
      return helpGroups;
    })();
    return helpLoading;
  }
  function helpGroupFor(name) {
    return helpGroups.find((g) => g.name === name) || null;
  }
  function pluginDetailHTML(p) {
    const g = helpGroupFor(p.name);
    const cmds = g && (g.commands || []).length ? g.commands : null;
    const notes = g ? (g.notes || "").trim() : "";
    let html = "";
    // Header: command count + 配置 (only place; card trailing no longer repeats it)
    html += `<div class="plugin-detail-head"><span class="plugin-detail-title">${cmds ? "指令 " + cmds.length : "详情"}</span>` +
      (g && g.hasSettings
        ? `<button class="btn sm tonal" data-go-settings="${escape(g.settingsId || g.name)}">配置</button>` : "") +
      `</div>`;
    if (cmds) {
      html += `<div class="help-cmd-list">` + cmds.map((c) => {
        const run = g.hasSettings ? "" :
          `<button class="btn sm tonal help-run" data-run-cmd="${escape(c.name)}" data-args-hint="${escape(c.argsHint || "")}" data-needs-args="${c.needsArgs ? "1" : ""}" data-dangerous="${c.dangerous ? "1" : ""}">运行</button>`;
        return `<div class="help-cmd-row"><code class="help-cmd-name">${escape(c.display || c.usage)}</code>` +
          `<span class="help-cmd-help">${escape(c.help || "")}${c.dangerous ? ' <span class="badge err">危险</span>' : ""}</span>${run}</div>`;
      }).join("") + `</div>`;
    } else if (p.commands && p.commands.length) {
      html += `<div class="help-cmd-list">` + p.commands.map((c) =>
        `<div class="help-cmd-row"><code class="help-cmd-name">${escape(helpPrefix + (typeof c === "string" ? c : c.name))}</code><span class="help-cmd-help"></span></div>`).join("") + `</div>`;
    } else if (!notes && !(p.desc || "").trim()) {
      html += `<div class="muted small">${p.status === "remote" || (!g && p.status !== "installed" && p.status !== "local") ? "安装并启用后可查看指令帮助。" : "暂无指令帮助。"}</div>`;
    }
    const noteText = notes || (!cmds ? (p.desc || "").trim() : "");
    if (noteText) html += `<div class="plugin-notes">${escape(noteText)}</div>`;
    return html;
  }
  function pluginCard(p, bodyHTML, trailingHTML) {
    return `<div class="plugin-wrap" data-plugin-name="${escape(p.name)}">
      <div class="list-item plugin-item">
        <div class="body" data-toggle-detail style="cursor:pointer">${bodyHTML}</div>
        <div class="trailing">${trailingHTML || ""}<button class="btn sm outlined" data-toggle-detail>详情</button></div>
      </div>
      <div class="plugin-detail hidden"></div>
    </div>`;
  }
  function wirePluginDetails() {
    $$("[data-toggle-detail]:not([data-wired])").forEach((el) => {
      el.dataset.wired = "1";
      el.onclick = async (e) => {
        if (e.target.closest("button") && !e.target.closest("[data-toggle-detail]")) return;
        const wrap = el.closest(".plugin-wrap");
        if (!wrap) return;
        const detail = wrap.querySelector(".plugin-detail");
        const opening = detail.classList.contains("hidden");
        detail.classList.toggle("hidden");
        wrap.querySelectorAll("button[data-toggle-detail]").forEach((b) => b.textContent = opening ? "收起" : "详情");
        if (opening && !detail.dataset.filled) {
          detail.innerHTML = '<div class="muted small">加载帮助…</div>';
          await ensureHelpData();
          const name = wrap.dataset.pluginName;
          const p = tpmItems.find((x) => x.name === name) || { name, desc: wrap.querySelector(".desc")?.textContent || "" };
          detail.innerHTML = pluginDetailHTML(p);
          detail.dataset.filled = "1";
          wireDetailActions(detail);
        }
      };
    });
    wireDetailActions(document);
  }
  function wireDetailActions(root) {
    root.querySelectorAll("[data-run-cmd]:not([data-wired])").forEach((btn) => {
      btn.dataset.wired = "1";
      btn.onclick = (e) => { e.stopPropagation(); runHelpCommandUi(btn); };
    });
    root.querySelectorAll("[data-go-settings]:not([data-wired])").forEach((btn) => {
      btn.dataset.wired = "1";
      btn.onclick = (e) => {
        e.stopPropagation();
        haptic();
        $$(".nav-item").forEach((n) =>
          n.classList.toggle("active", n.dataset.go === "settings"));
        loadSettingsDetail(btn.dataset.goSettings);
      };
    });
  }

  async function runHelpCommandUi(btn) {
    if (btn.disabled) return;
    const name = btn.dataset.runCmd;
    const hint = btn.dataset.argsHint || "";
    const dangerous = btn.dataset.dangerous === "1";
    let args = "";
    if (btn.dataset.needsArgs === "1") {
      const prefill = /^[<\[(]/.test(hint) ? "" : hint;
      const filled = await new Promise((resolve) => {
        modal("运行指令 " + helpPrefix + name,
          `<div class="plugin-meta">用法：<code>${escape(helpPrefix + name + (hint ? " " + hint : ""))}</code></div>
           <input type="text" maxlength="2000" id="run-cmd-args" value="${escape(prefill)}"
             placeholder="${escape(hint || "参数")}" style="width:100%;margin-top:10px" />` +
          (dangerous ? '<div class="plugin-meta">⚠️ 危险指令，确认后以主人身份执行。</div>' : ""),
          [
            { label: "取消", primary: false, action: () => resolve(null) },
            { label: dangerous ? "确认运行" : "运行", primary: true,
              action: () => resolve(($("#run-cmd-args")?.value || "").trim()) },
          ],
          () => resolve(null));
      });
      if (filled === null) return;
      args = filled;
    } else if (dangerous) {
      const ok = await new Promise((resolve) => {
        modal("确认运行危险指令",
          `指令 <b>${escape(helpPrefix + name)}</b> 可能修改状态或难以撤销，确认以主人身份执行？`,
          [
            { label: "取消", primary: false, action: () => resolve(false) },
            { label: "确认运行", primary: true, action: () => resolve(true) },
          ],
          () => resolve(false));
      });
      if (!ok) return;
    }
    const done = setBtnLoading(btn, "运行中…");
    try {
      const out = await post("/help/run", { command: name, args, confirm: dangerous });
      const resultText = out.result || "指令已执行，无输出（结果见收藏夹）";
      modal("指令结果 " + out.text,
        `<div class="cmd-result">${escape(maskSecretsInText(resultText))}</div>` + resultFilesHTML(out.files),
        [
          { label: "复制输出", primary: false, keepOpen: true, action: async () => {
              try { await navigator.clipboard.writeText(resultText); toast("✅ 已复制"); }
              catch {
                const ta = document.createElement("textarea");
                ta.value = resultText; document.body.appendChild(ta);
                ta.select(); document.execCommand("copy"); ta.remove();
                toast("✅ 已复制");
              }
            } },
          { label: "关闭", primary: true },
        ]);
      wireResultFiles($("#modal-body"), out.files);
      toast("✅ 已运行 " + out.text);
    } catch (e) {
      toast("❌ " + e.message);
    } finally {
      done();
    }
  }

  /* ===== Settings ===== */
  async function loadSettings(opts) {
    try {
      const data = await get("/settings");
      const list = $("#settings-list");
      const groups = {};
      (data.items || []).forEach((s) => {
        const cat = s.category || "其他";
        if (!groups[cat]) groups[cat] = [];
        groups[cat].push(s);
      });
      // 系统组末尾追加「日志」入口（原底部 tab，现为设置二级页）
      if (!groups["系统"]) groups["系统"] = [];
      if (!groups["系统"].some((s) => s.id === "__logs__")) {
        groups["系统"].push({
          id: "__logs__",
          title: "日志",
          description: "查看运行日志",
          category: "系统",
        });
      }
      // 权限组末尾追加「管理员」入口（与 Sudo 同级）
      if (!groups["权限"]) groups["权限"] = [];
      if (!groups["权限"].some((s) => s.id === "__admins__")) {
        groups["权限"].push({
          id: "__admins__",
          title: "管理员",
          description: "管理 Panel 管理员名单",
          category: "权限",
        });
      }
      // Sort categories: 系统 first, 插件配置 second, 权限 third, others after
      const catOrder = { "系统": 0, "插件配置": 1, "权限": 2 };
      const sortedCats = Object.keys(groups).sort((a, b) => (catOrder[a] ?? 99) - (catOrder[b] ?? 99));
      list.innerHTML = sortedCats.map((cat) => {
        const items = groups[cat];
        return `<div class="settings-group">
          <div class="settings-group-title">${escape(cat)}</div>
          ${items.map((s) => `<div class="list-item" style="cursor:pointer" data-settings-id="${escape(s.id)}">
            <div class="body">
              <div class="title">${escape(s.title)}</div>
              <div class="desc">${escape(s.description || "")}</div>
            </div>
            <span class="material-icons-round chevron">chevron_right</span>
          </div>`).join("")}
        </div>`;
      }).join("");
      $$("[data-settings-id]").forEach((el) => {
        el.onclick = () => {
          if (el.dataset.settingsId === "__logs__") {
            haptic();
            navigate("logs");
            return;
          }
          if (el.dataset.settingsId === "__admins__") {
            page("settings-admin");
            loadAdminsTab();
            return;
          }
          loadSettingsDetail(el.dataset.settingsId);
        };
      });
    } catch (e) {
      if (opts?.rethrow) throw e;
      $("#settings-list").innerHTML = `<div class="empty">❌ ${escape(e.message)}</div>`;
    }
    // 权限组下方不再内嵌管理员卡片
  }

  /* disabledWhen: the field is temporarily inactive while a controlling
     field matches (e.g. pmcaptcha zen mode on -> verification settings
     inactive; zen mode off -> zen sub-settings inactive). Inactive
     fields of every type fold away (animated) and their controls are
     disabled — not just numeric ones, and not merely greyed out.
     collapseWhen: same folding, declared separately (array = fold on
     any match). The controlling switch itself has neither condition
     and stays operable. Folding is presentational only; values are
     kept, and the backend still intercepts writes to inactive fields. */
  function fieldControlValue(form, key) {
    const el = form.elements[key];
    if (!el) return undefined;
    return el.type === "checkbox" ? el.checked : el.value;
  }
  function conditionMatches(form, cond) {
    if (!cond) return false;
    const equals = cond.equals === undefined ? true : cond.equals;
    return fieldControlValue(form, cond.key) === equals;
  }
  function setFieldFolded(group, folded) {
    const prev = group.dataset.collapsed; // "1" folded, "0" shown, undefined = first paint
    const want = folded ? "1" : "0";
    if (prev === want) return;
    group.dataset.collapsed = want;
    group.setAttribute("aria-hidden", folded ? "true" : "false");
    const reduceMotion = window.matchMedia?.("(prefers-reduced-motion: reduce)")?.matches;
    if (prev === undefined || reduceMotion) {
      group.style.display = folded ? "none" : "";
      group.style.height = "";
      group.style.opacity = "";
      group.classList.remove("field-collapsing");
      return;
    }
    // Animate height + opacity; display:none at the end so the form gap closes.
    group.classList.add("field-collapsing");
    if (folded) {
      group.style.height = group.scrollHeight + "px";
      group.style.opacity = "1";
      void group.offsetHeight; // reflow so the transition runs
      group.style.height = "0px";
      group.style.opacity = "0";
    } else {
      group.style.display = "";
      group.style.height = "0px";
      group.style.opacity = "0";
      void group.offsetHeight;
      group.style.height = group.scrollHeight + "px";
      group.style.opacity = "1";
    }
    const finish = () => {
      if (group.dataset.collapsed !== want) return; // superseded mid-animation
      group.classList.remove("field-collapsing");
      group.style.height = "";
      group.style.opacity = "";
      group.style.display = folded ? "none" : "";
    };
    group.addEventListener("transitionend", function onEnd(e) {
      if (e.propertyName !== "height") return;
      group.removeEventListener("transitionend", onEnd);
      finish();
    });
    setTimeout(finish, 400); // fallback if transitionend never fires
  }
  function applyDisabledState(schema, form) {
    schema.forEach((f) => {
      if (!f.disabledWhen && !f.collapseWhen) return;
      const group = form.querySelector(`.field-group[data-field-key="${f.key}"]`);
      if (!group) return;
      const off = f.disabledWhen ? conditionMatches(form, f.disabledWhen) : false;
      const conds = Array.isArray(f.collapseWhen) ? f.collapseWhen
        : f.collapseWhen ? [f.collapseWhen] : [];
      // Temporarily inactive (disabledWhen) folds too, every field type.
      const folded = off || conds.some((c) => conditionMatches(form, c));
      // Perf: this runs on every keystroke (input event). When the
      // field's state is unchanged, skip the subtree scan + attribute
      // writes below — typing in a many-field form (pmcaptcha/shift)
      // otherwise re-queries every control per character.
      const stateKey = (off ? "1" : "0") + (folded ? "1" : "0");
      if (group.dataset.disabledState === stateKey) return;
      group.dataset.disabledState = stateKey;
      group.classList.toggle("field-disabled", off && !folded);
      group.setAttribute("aria-disabled", off || folded ? "true" : "false");
      group.querySelectorAll("input,select,textarea,button").forEach((el) => {
        el.disabled = off || folded;
        if (folded && document.activeElement === el) el.blur();
      });
      let note = group.querySelector(".field-disabled-note");
      if (off && !folded && f.disabledWhen.hint) {
        if (!note) {
          note = document.createElement("div");
          note.className = "hint field-disabled-note";
          group.appendChild(note);
        }
        note.textContent = f.disabledWhen.hint;
      } else if (note) note.remove();
      setFieldFolded(group, folded);
    });
  }
  function wireDisabledState(schema, form) {
    if (!schema.some((f) => f.disabledWhen || f.collapseWhen)) return;
    applyDisabledState(schema, form);
    form.addEventListener("change", () => applyDisabledState(schema, form));
    form.addEventListener("input", () => applyDisabledState(schema, form));
  }

  function renderGenericField(f, values) {
    const val = fieldValue(f, values);
    const hints = [f.description, rangeHint(f)].filter(Boolean).join(" · ");
    const hint = hints ? `<div class="hint">${escape(hints)}</div>` : "";
    const group = (inner) =>
      `<div class="field-group" data-field-key="${escape(f.key)}">${inner}${hint}</div>`;
    if (f.type === "section") {
      return `<div class="field-group field-section" data-field-key="${escape(f.key)}"><div class="field-section-title">${escape(f.label)}</div>${f.description ? `<div class="hint">${escape(f.description)}</div>` : ""}</div>`;
    }
    // Status list row: current state on the left, value on the right.
    if (f.type === "status") {
      return group(`<div class="status-row"><span class="status-label">${escape(f.label)}</span><span class="status-value">${escape(String(val == null || val === "" ? "—" : val))}</span></div>`);
    }
    if (f.type === "action") {
      return group(`<div class="status-row"><span class="status-label">${escape(f.label)}</span><button type="button" class="btn sm tonal action-btn${f.actionDanger ? " ol-danger-btn" : ""}" data-action-key="${escape(f.key)}">${escape(f.actionLabel || "运行")}</button></div>`);
    }
    if (f.type === "boolean") {
      return group(`<div class="switch"><span>${escape(f.label)}</span><input type="checkbox" name="${escape(f.key)}" ${val ? "checked" : ""} /></div>`);
    }
    if (f.type === "textarea") {
      if (f.readonly) {
        // Read-only summaries are lists, not editable boxes: one row
        // per line, no textarea affordance.
        const lines = String(val || "").split("\n").map((s) => s.trim()).filter(Boolean);
        const rows = lines.length
          ? lines.map((l) => `<div class="readonly-list-row">${escape(l)}</div>`).join("")
          : `<div class="readonly-list-row readonly-list-empty">暂无</div>`;
        return group(`<label>${escape(f.label)}</label><div class="readonly-list">${rows}</div>`);
      }
      return group(`<label>${escape(f.label)}</label><textarea name="${escape(f.key)}" maxlength="${f.maxLength || 10000}" placeholder="${escape(f.placeholder || "")}">${escape(String(val))}</textarea>`);
    }
    // Single-line controls share the status-list row shape: label left,
    // input / picker right — never stacked, never vertical text.
    let input = "";
    if (f.type === "select" && f.options?.length) {
      const cur = f.options.some((o) => o.value === String(val)) ? String(val) : (f.default != null ? String(f.default) : f.options[0].value);
      input = pickerFieldHTML({
        title: f.label, value: cur,
        inputAttrs: `name="${escapeAttr(f.key)}"`,
        options: f.options.map((o) => ({ value: o.value, label: o.label })),
      });
    } else if ((f.pickOptions?.length || f.pickSource) && !f.readonly) {
      // Choice-like string field: tap to pick from a bottom sheet,
      // manual entry stays as the fallback row inside the sheet.
      input = pickerFieldHTML({
        title: f.label, value: String(val ?? ""), placeholder: f.placeholder || "请选择",
        inputAttrs: `name="${escapeAttr(f.key)}"`,
        options: f.pickOptions || [], source: f.pickSource || null,
        manual: { label: f.pickManualLabel || "手动输入…", placeholder: f.placeholder || "" },
      });
    } else if (f.type === "number") {
      input = `<input ${numberAttrs(f)} name="${escape(f.key)}" value="${escape(String(val))}" placeholder="${escape(f.placeholder || String(fieldBounds(f).def))}" />`;
    } else {
      const ro = f.readonly ? " readonly" : "";
      input = `<input type="${f.secret ? "password" : "text"}" name="${escape(f.key)}" maxlength="${f.maxLength || 500}" value="${escape(String(val))}" placeholder="${escape(f.placeholder || "")}"${ro} />`;
    }
    return group(`<div class="field-row"><label>${escape(f.label)}</label>${input}</div>`);
  }

  /* Every control hot-applies: switches/selects instantly, text/number debounced. */
  function wireHotFields(id, schema, form) {
    schema.forEach((f) => {
      if (f.type === "action") {
        const btn = form.querySelector(`[data-action-key="${f.key}"]`);
        if (!btn || btn.dataset.hotWired) return;
        btn.dataset.hotWired = "1";
        btn.onclick = async () => {
          const runAction = async (payload) => {
          const done = setBtnLoading(btn, "运行中…");
          try {
            const data = await put("/settings/" + encodeURIComponent(id), payload);
            const values = data.values || {};
            schema.forEach((sf) => {
              if (sf.type !== "status") return;
              const el = form.querySelector(`.field-group[data-field-key="${sf.key}"] .status-value`);
              if (el && values[sf.key] != null) el.textContent = String(values[sf.key] === "" ? "—" : values[sf.key]);
            });
            toast(values.__action_result ? String(values.__action_result) : "✅ " + f.label + "完成", 4500);
            // Actions may change the schema itself (e.g. git check
            // fills the repo picker): re-render the whole page.
            if (values.__reload_schema) await loadSettingsDetail(id);
          } catch (e) { toast("❌ " + e.message, 4500); }
          finally { done(); }
          };
          // Dangerous targeted action: pick the target from a bottom
          // sheet, then type its exact value to confirm (e.g. deleting
          // a GitHub repo). Backend re-validates __action_confirm.
          if (f.actionPickOptions?.length) {
            openPickerSheet(f.actionPickTitle || f.label, f.actionPickOptions, "", (picked) => {
              if (!f.actionConfirmInput) { runAction({ __action: f.key, __action_arg: picked.value }); return; }
              const text = String(f.actionConfirmInput).replaceAll("{value}", picked.value);
              modal(f.label, `<div class="confirm-text">${escape(text)}</div>
                <input type="text" class="manual-entry-input action-confirm-input" maxlength="500"
                  placeholder="${escapeAttr(picked.value)}" autocomplete="off" style="width:100%;margin-top:12px" />`,
                [{ label: f.actionLabel || "确定", danger: true, keepOpen: true, action: () => {
                    const v = document.querySelector(".action-confirm-input")?.value.trim() ?? "";
                    if (v !== picked.value) { toast("❌ 输入与目标不一致，已取消", 4500); return; }
                    closeModal();
                    runAction({ __action: f.key, __action_arg: picked.value, __action_confirm: v });
                  } },
                 { label: "取消", cancel: true }], null, { sheet: true });
              setTimeout(() => document.querySelector(".action-confirm-input")?.focus(), 60);
            }, { emptyText: "没有可选目标，先点检测刷新列表" });
            return;
          }
          if (f.actionConfirm && !(await confirmSheet(f.actionConfirm))) return;
          await runAction({ __action: f.key });
        };
        return;
      }
      if (f.type === "status" || f.type === "section" || f.readonly) return;
      const el = form.elements[f.key];
      if (!el || el.dataset.hotWired) return;
      el.dataset.hotWired = "1";
      const apply = () => {
        // Secret fields show a masked placeholder: only save after the
        // user actually typed, so tapping in and out never clears or
        // overwrites the stored secret with the mask.
        if (f.secret && !el.dataset.hotDirty) return;
        let v;
        if (f.type === "boolean") v = el.checked;
        else if (f.type === "number") { v = clampNumber(f, el.value); el.value = v; }
        else v = String(el.value).slice(0, f.maxLength || (f.type === "textarea" ? 10000 : 500));
        if (f.secret) delete el.dataset.hotDirty;
        hotSave(id, { [f.key]: v }, el, f.label + " 已生效");
      };
      if (f.type === "boolean" || f.type === "select" || f.pickOptions?.length || f.pickSource) {
        el.addEventListener("change", apply);
      } else {
        el.addEventListener("input", () => {
          el.dataset.hotDirty = "1";
          if (f.secret && String(el.value).includes("••••")) {
            // Typing over the masked placeholder: drop the mask prefix
            // so the new secret replaces it instead of appending to it.
            el.value = String(el.value).replace(/^[^•]*•+/, "");
          }
          hotSaveDebounced(id + ":" + f.key, apply);
        });
        el.addEventListener("blur", () => { clearTimeout(hotTimers[id + ":" + f.key]); apply(); });
      }
    });
  }

  /* ===== OpenList: test connection + directory picker + multi-file upload ===== */
  let openlistBusy = false;

  function renderOpenListUploadSection(values) {
    const dir = values.defaultPath || "/";
    return `<div class="field-group openlist-upload" id="openlist-upload">
      <label>上传文件到 OpenList</label>
      <div class="ol-card">
        <div class="openlist-row">
          <button type="button" class="btn sm tonal ol-tool-btn" id="openlist-test"><span class="material-icons-round">wifi_tethering</span>测试连接</button>
          <span class="hint" id="openlist-test-result"></span>
        </div>
        <div class="openlist-row">
          <input type="text" id="openlist-dir" maxlength="500" value="${escape(dir)}" placeholder="/" aria-label="目标目录" />
          <button type="button" class="btn sm tonal ol-tool-btn" id="openlist-pick-dir"><span class="material-icons-round">folder_open</span>选择目录</button>
        </div>
        <div class="openlist-row">
          <input type="file" id="openlist-files" multiple aria-label="选择要上传的文件" />
        </div>
        <button type="button" class="btn filled ol-upload-btn" id="openlist-upload-btn"><span class="material-icons-round">cloud_upload</span>上传所选文件</button>
        <div class="hint">多选文件逐个上传到目标目录，进度在弹窗显示；失败会给出具体原因</div>
      </div>
    </div>`;
  }

  async function openOpenListDirPicker(currentPath, onPick, opts) {
    const options = opts || {};
    let data;
    try {
      data = await get("/openlist/dirs?path=" + encodeURIComponent(currentPath || "/"));
    } catch (e) {
      toast("❌ 列目录失败：" + e.message, 4500);
      return;
    }
    const dirs = (data.dirs || []).filter((d) => d.name !== ".musegram-trash");
    const rows = dirs.map((d) =>
      `<button type="button" class="openlist-dir-row" data-openlist-dir="${escape(d.path)}">${olIcon({ isDir: true, name: d.name })}<span class="ol-dir-name">${escape(d.name)}</span><span class="material-icons-round ol-chevron">chevron_right</span></button>`).join("");
    const parts = String(data.path || "/").split("/").filter(Boolean);
    let acc = "";
    let crumbs = `<button type="button" class="ol-crumb" data-ol-pick-crumb="/">根目录</button>`;
    parts.forEach((part) => {
      acc += "/" + part;
      crumbs += `<span class="ol-crumb-sep">›</span><button type="button" class="ol-crumb" data-ol-pick-crumb="${escape(acc)}">${escape(part)}</button>`;
    });
    modal(options.title || "选择 OpenList 目录",
      `<div class="ol-crumbs">${crumbs}</div>` +
      `<div class="upload-intro">目标目录：<b>${escape(data.path)}</b></div>` +
      `<div class="upload-list">${rows || '<div class="upload-note">此目录下没有子目录</div>'}</div>`,
      [
        ...(data.parent ? [{
          label: "上级目录", primary: false, keepOpen: true,
          action: () => openOpenListDirPicker(data.parent, onPick, options),
        }] : []),
        {
          label: "新建文件夹", primary: false, keepOpen: true,
          action: () => {
            modal("新建文件夹",
              `<div class="upload-intro">在 ${escape(data.path)} 下新建</div>` +
              `<div class="openlist-row"><input type="text" id="ol-pick-mkdir-input" maxlength="255" aria-label="文件夹名称" /></div>`,
              [
                { label: "返回", primary: false, keepOpen: true,
                  action: () => openOpenListDirPicker(data.path, onPick, options) },
                { label: "创建", primary: true, keepOpen: true, action: async () => {
                  const input = $("#ol-pick-mkdir-input");
                  const name = input ? input.value.trim() : "";
                  if (!name) { toast("名称不能为空"); return; }
                  if (name.includes("/") || name.includes("\\")) { toast("名称不能包含 / 或 \\"); return; }
                  try {
                    const r = await post("/openlist/mkdir", { path: data.path, name });
                    toast("✅ 已创建文件夹 " + name, 2000);
                    await openOpenListDirPicker(r.path || data.path, onPick, options);
                  } catch (e) {
                    toast("❌ 创建失败：" + e.message, 5000);
                  }
                } },
              ]);
            setTimeout(() => { const i = $("#ol-pick-mkdir-input"); if (i) i.focus(); }, 60);
          },
        },
        { label: "取消", primary: false },
        {
          label: options.confirmLabel || "使用此目录", primary: true, keepOpen: true,
          action: async () => {
            const err = options.validate ? options.validate(data.path) : null;
            if (err) { toast("❌ " + err, 4500); return; }
            closeModal();
            await onPick(data.path);
          },
        },
      ]);
    pickerBack = {
      parent: data.parent || null,
      go: (path) => openOpenListDirPicker(path, onPick, options),
    };
    $$("[data-openlist-dir]").forEach((b) => {
      b.onclick = () => openOpenListDirPicker(b.dataset.openlistDir, onPick, options);
    });
    $$("[data-ol-pick-crumb]").forEach((b) => {
      b.onclick = () => openOpenListDirPicker(b.dataset.olPickCrumb, onPick, options);
    });
  }

  function uploadOneToOpenList(file, dir, onProgress) {
    return new Promise((resolve, reject) => {
      const xhr = new XMLHttpRequest();
      const qs = "?dir=" + encodeURIComponent(dir) + "&name=" + encodeURIComponent(file.name);
      xhr.open("PUT", API + "/openlist/upload" + qs);
      if (TOKEN) xhr.setRequestHeader("Authorization", "Bearer " + TOKEN);
      xhr.setRequestHeader("Content-Type", "application/octet-stream");
      xhr.upload.onprogress = (e) => {
        if (e.lengthComputable && onProgress) onProgress(e.loaded, e.total);
      };
      xhr.onload = () => {
        let data = null;
        try { data = JSON.parse(xhr.responseText || "null"); } catch { /* 非 JSON */ }
        if (xhr.status >= 200 && xhr.status < 300 && data && data.ok) resolve(data);
        else reject(new Error((data && data.error) || ("上传失败（HTTP " + xhr.status + "）")));
      };
      xhr.onerror = () => reject(new Error("网络连接失败，上传中断"));
      xhr.onabort = () => reject(new Error("上传已取消"));
      xhr.send(file);
    });
  }

  function wireOpenListUploadSection(form) {
    const section = form.querySelector("#openlist-upload");
    if (!section) return;
    const dirInput = section.querySelector("#openlist-dir");
    const filesInput = section.querySelector("#openlist-files");
    const testBtn = section.querySelector("#openlist-test");
    const testResult = section.querySelector("#openlist-test-result");
    // Editing 默认上传路径 above retargets the upload directory live.
    const defaultPathInput = form.elements.defaultPath;
    if (defaultPathInput) {
      defaultPathInput.addEventListener("input", () => {
        dirInput.value = defaultPathInput.value.trim() || "/";
      });
    }
    testBtn.onclick = async () => {
      if (testBtn.disabled) return;
      haptic();
      const doneBtn = setBtnLoading(testBtn, "测试中…");
      testResult.textContent = "";
      try {
        const r = await post("/openlist/test", {});
        testResult.textContent = "✅ " + (r.message || "连接正常");
        toast("✅ OpenList " + (r.message || "连接正常"), 3500);
      } catch (e) {
        testResult.textContent = "❌ " + e.message;
        toast("❌ OpenList 测试失败：" + e.message, 5000);
      } finally {
        doneBtn();
      }
    };
    section.querySelector("#openlist-pick-dir").onclick = async (e) => {
      const btn = e.currentTarget;
      if (btn.disabled) return;
      haptic();
      const doneBtn = setBtnLoading(btn, "读取中…");
      try {
        await openOpenListDirPicker(dirInput.value.trim() || "/", (picked) => {
          dirInput.value = picked;
          toast("目标目录已改为 " + picked, 2000);
        });
      } finally {
        doneBtn();
      }
    };
    section.querySelector("#openlist-upload-btn").onclick = async (e) => {
      const btn = e.currentTarget;
      const files = [...(filesInput.files || [])];
      if (openlistBusy || btn.disabled) return;
      if (!files.length) { toast("请先选择要上传的文件"); return; }
      const dir = dirInput.value.trim() || "/";
      openlistBusy = true;
      haptic();
      const doneBtn = setBtnLoading(btn, "上传中…");
      const stream = createStreamBox("上传到 OpenList");
      let okCount = 0;
      const failed = [];
      try {
        for (let i = 0; i < files.length; i++) {
          const file = files[i];
          stream.push(`⏳ 正在上传 ${file.name}（${i + 1}/${files.length}）到 ${dir} … 0%`);
          try {
            const r = await uploadOneToOpenList(file, dir, (loaded, total) => {
              const pct = total ? Math.round((loaded / total) * 100) : 0;
              stream.updateLast(`⏳ 正在上传 ${file.name}（${i + 1}/${files.length}）到 ${dir} … ${pct}%`);
            });
            okCount++;
            stream.updateLast(`✅ 已上传 ${file.name} → ${r.path}（${(file.size / 1024).toFixed(1)} KB）`);
          } catch (err) {
            failed.push(file.name + "：" + err.message);
            stream.updateLast(`❌ 上传失败 ${file.name}：${err.message}`);
          }
          stream.setProgress(i + 1, files.length);
        }
      } finally {
        openlistBusy = false;
        doneBtn();
        filesInput.value = "";
      }
      let summary = `📊 OpenList 上传完成：成功 ${okCount}/${files.length}，失败 ${failed.length}`;
      if (failed.length) summary += `；失败：${failed.join("；")}`;
      stream.finish(summary);
    };
  }

  /* ===== OpenList file browser + preview (P1, read-only) ===== */
  const OL_TEXT_EXT = ["txt","log","md","json","js","ts","css","html","htm","xml","yml","yaml","csv","ini","conf","sh","py","java","c","cpp","h","go","rs","sql","env","toml"];
  const OL_IMG_EXT = ["png","jpg","jpeg","gif","webp","bmp","svg","avif","ico"];
  const OL_VIDEO_EXT = ["mp4","webm","mov","m4v","mkv","avi"];
  const OL_AUDIO_EXT = ["mp3","m4a","aac","ogg","wav","flac","opus"];

  function olExt(name) {
    const i = String(name || "").lastIndexOf(".");
    return i >= 0 ? String(name).slice(i + 1).toLowerCase() : "";
  }
  function olIcon(entry) {
    const ext = olExt(entry.name);
    let icon = "insert_drive_file", tint = "gray";
    if (entry.isDir) { icon = "folder"; tint = "blue"; }
    else if (OL_IMG_EXT.includes(ext)) { icon = "image"; tint = "purple"; }
    else if (OL_VIDEO_EXT.includes(ext)) { icon = "movie"; tint = "pink"; }
    else if (OL_AUDIO_EXT.includes(ext)) { icon = "audiotrack"; tint = "orange"; }
    else if (ext === "pdf") { icon = "picture_as_pdf"; tint = "red"; }
    else if (OL_TEXT_EXT.includes(ext)) { icon = "description"; tint = "teal"; }
    else if (["zip","rar","7z","tar","gz","xz"].includes(ext)) { icon = "archive"; tint = "brown"; }
    else if (ext === "apk") { icon = "android"; tint = "green"; }
    return `<span class="ol-icon-tile ol-tint-${tint}" aria-hidden="true"><span class="material-icons-round">${icon}</span></span>`;
  }
  function olKind(entry) {
    const ext = olExt(entry.name);
    if (OL_IMG_EXT.includes(ext)) return "image";
    if (OL_VIDEO_EXT.includes(ext)) return "video";
    if (OL_AUDIO_EXT.includes(ext)) return "audio";
    if (ext === "pdf") return "pdf";
    if (OL_TEXT_EXT.includes(ext)) return "text";
    return "other";
  }
  function olFmtTime(iso) {
    if (!iso) return "";
    const d = new Date(iso);
    if (isNaN(d)) return String(iso).slice(0, 16).replace("T", " ");
    const pad = (n) => String(n).padStart(2, "0");
    return d.getFullYear() + "-" + pad(d.getMonth() + 1) + "-" + pad(d.getDate()) +
      " " + pad(d.getHours()) + ":" + pad(d.getMinutes());
  }

  function renderOpenListBrowserSection(values) {
    return `<div class="field-group openlist-browser" id="openlist-browser">
      <label>文件浏览、预览与下载</label>
      <div class="ol-crumbs" id="ol-crumbs"></div>
      <div class="ol-toolbar">
        <button type="button" class="btn sm tonal ol-tool-btn" id="ol-up"><span class="material-icons-round">keyboard_arrow_up</span>上级</button>
        <button type="button" class="btn sm tonal ol-tool-btn" id="ol-refresh"><span class="material-icons-round">refresh</span>刷新</button>
        <button type="button" class="btn sm tonal ol-tool-btn" id="ol-mkdir"><span class="material-icons-round">create_new_folder</span>新建</button>
        <button type="button" class="btn sm tonal ol-tool-btn" id="ol-trash-open"><span class="material-icons-round">delete_outline</span>回收站</button>
        <button type="button" class="btn sm tonal ol-tool-btn" id="ol-select-toggle"><span class="material-icons-round">check_circle_outline</span>选择</button>
      </div>
      <div class="ol-search-row">
        <label class="ol-search-field">
          <span class="material-icons-round" aria-hidden="true">search</span>
          <input type="text" id="ol-search-input" maxlength="200" placeholder="在当前目录下搜索文件名" aria-label="搜索文件名" />
        </label>
        ${pickerFieldHTML({
          title: "排序方式", value: "name:asc", className: "ol-sort-field",
          inputAttrs: `id="ol-sort"`,
          options: [
            { value: "name:asc", label: "名称 ↑" }, { value: "name:desc", label: "名称 ↓" },
            { value: "size:desc", label: "大小 ↓" }, { value: "size:asc", label: "大小 ↑" },
            { value: "modified:desc", label: "时间 ↓" }, { value: "modified:asc", label: "时间 ↑" },
          ],
        })}
        <button type="button" class="btn sm filled ol-search-btn" id="ol-search-btn">搜索</button>
      </div>
      <div class="hint ol-status" id="ol-status">打开后自动加载默认路径</div>
      <div class="ol-trash hidden" id="ol-trash"></div>
      <div class="ol-list" id="ol-list"></div>
      <div class="ol-select-bar hidden" id="ol-select-bar">
        <div class="ol-select-info" id="ol-select-info">已选 0 项</div>
        <div class="ol-select-actions">
          <button type="button" class="btn sm filled ol-batch-download" id="ol-batch-download"><span class="material-icons-round">download</span>下载所选（打包 zip）</button>
          <button type="button" class="btn sm tonal" id="ol-select-all">全选</button>
          <button type="button" class="btn sm tonal" id="ol-select-invert">反选</button>
          <button type="button" class="btn sm tonal" id="ol-batch-move"><span class="material-icons-round">drive_file_move</span>移动</button>
          <button type="button" class="btn sm tonal" id="ol-batch-copy"><span class="material-icons-round">content_copy</span>复制</button>
          <button type="button" class="btn sm tonal ol-danger-btn" id="ol-batch-remove"><span class="material-icons-round">delete_outline</span>删除</button>
          <button type="button" class="btn sm tonal" id="ol-select-cancel">取消</button>
        </div>
      </div>
      <button type="button" class="btn sm tonal ol-more hidden" id="ol-more">加载更多</button>
    </div>`;
  }

  function wireOpenListBrowserSection(form, values) {
    const section = form.querySelector("#openlist-browser");
    if (!section) return;
    const crumbsEl = section.querySelector("#ol-crumbs");
    const listEl = section.querySelector("#ol-list");
    const statusEl = section.querySelector("#ol-status");
    const upBtn = section.querySelector("#ol-up");
    const refreshBtn = section.querySelector("#ol-refresh");
    const sortSel = section.querySelector("#ol-sort");
    const searchInput = section.querySelector("#ol-search-input");
    const searchBtn = section.querySelector("#ol-search-btn");
    const moreBtn = section.querySelector("#ol-more");
    const mkdirBtn = section.querySelector("#ol-mkdir");
    const trashOpenBtn = section.querySelector("#ol-trash-open");
    const trashEl = section.querySelector("#ol-trash");
    const selectToggleBtn = section.querySelector("#ol-select-toggle");
    const selectBar = section.querySelector("#ol-select-bar");
    const selectInfo = section.querySelector("#ol-select-info");
    const trashEnabled = values.trashEnabled !== false;
    const trashRetentionDays = Number(values.trashRetentionDays) || 30;

    let currentPath = values.defaultPath || "/";
    let parentPath = null;
    let entries = [];
    let total = 0;
    let page = 1;
    let searching = false;
    let keyword = "";
    let loading = false;
    let selecting = false;
    const selected = new Map(); // path -> entry
    const PER_PAGE = 200;
    // Back walks: select mode -> search -> parent directory -> (false:
    // settings list). Only while this browser is the visible page.
    pushBackLayer(() => {
      if (!section.isConnected || currentPageName() !== "settings-detail") return false;
      if (selecting) { setSelecting(false); return true; }
      if (searching) { loadDir(currentPath); return true; }
      if (parentPath) { loadDir(parentPath); return true; }
      return false;
    });

    function sortedEntries() {
      const [key, dir] = String(sortSel.value || "name:asc").split(":");
      const mul = dir === "desc" ? -1 : 1;
      return [...entries].sort((a, b) => {
        if (a.isDir !== b.isDir) return a.isDir ? -1 : 1;
        if (key === "size") return mul * ((a.size || 0) - (b.size || 0));
        if (key === "modified") return mul * String(a.modified || "").localeCompare(String(b.modified || ""));
        return mul * String(a.name).localeCompare(String(b.name), "zh-CN");
      });
    }

    function renderCrumbs() {
      if (searching) {
        crumbsEl.innerHTML = `<span class="ol-crumb ol-crumb-current"><span class="material-icons-round">search</span>搜索「${escape(keyword)}」</span>` +
          `<span class="ol-crumb-sep">·</span><span class="ol-crumb">${escape(currentPath)}</span>`;
        return;
      }
      const parts = currentPath.split("/").filter(Boolean);
      let acc = "";
      let html = `<button type="button" class="ol-crumb${parts.length ? "" : " ol-crumb-current"}" data-ol-crumb="/"><span class="material-icons-round">folder</span>根目录</button>`;
      parts.forEach((part, i) => {
        acc += "/" + part;
        html += `<span class="ol-crumb-sep">›</span><button type="button" class="ol-crumb${i === parts.length - 1 ? " ol-crumb-current" : ""}" data-ol-crumb="${escape(acc)}">${escape(part)}</button>`;
      });
      crumbsEl.innerHTML = html;
      crumbsEl.querySelectorAll("[data-ol-crumb]").forEach((b) => {
        b.onclick = () => loadDir(b.dataset.olCrumb);
      });
    }

    function selectable(entry) {
      return entry.name !== ".musegram-trash" && !olInTrash(entry.path);
    }
    function renderSelectBar() {
      selectBar.classList.toggle("hidden", !selecting);
      section.classList.toggle("ol-selecting", selecting);
      selectToggleBtn.innerHTML = selecting
        ? '<span class="material-icons-round">close</span>退出选择'
        : '<span class="material-icons-round">check_circle_outline</span>选择';
      if (!selecting) return;
      let fileBytes = 0;
      let dirCount = 0;
      selected.forEach((e) => {
        if (e.isDir) dirCount++;
        else fileBytes += Number(e.size) || 0;
      });
      selectInfo.textContent = "已选 " + selected.size + " 项 · 文件共 " +
        fmtBytes(fileBytes) + (dirCount ? "（含 " + dirCount + " 个目录，大小未计）" : "");
      const has = selected.size > 0;
      ["#ol-batch-download", "#ol-batch-move", "#ol-batch-copy", "#ol-batch-remove"].forEach((sel) => {
        const b = section.querySelector(sel);
        if (b) b.disabled = !has;
      });
    }
    function setSelecting(on) {
      selecting = !!on;
      if (!selecting) selected.clear();
      renderList();
    }
    function toggleSelected(entry) {
      if (!selectable(entry)) { toast("回收站目录不能选择"); return; }
      const on = !selected.has(entry.path);
      if (on) selected.set(entry.path, entry);
      else selected.delete(entry.path);
      // Update the one row in place: re-rendering up to 200 rows per
      // tap was the select-mode jank.
      const btn = listEl.querySelector(`.ol-entry[data-ol-path="${CSS.escape(entry.path)}"]`);
      const row = btn && btn.closest(".ol-entry-row");
      if (row) {
        row.classList.toggle("ol-entry-selected", on);
        const check = row.querySelector(".ol-check");
        if (check) { check.classList.toggle("ol-check-on", on); check.textContent = on ? "✓" : ""; }
        renderSelectBar();
      } else renderList();
    }

    function renderList() {
      renderCrumbs();
      upBtn.disabled = loading || (!searching && !parentPath);
      if (!entries.length) {
        cancelChunked(listEl);
        listEl.innerHTML = `<div class="ol-empty"><span class="material-icons-round">${searching ? "search_off" : "folder_open"}</span>${searching ? "没有搜到匹配的文件" : "此目录为空"}</div>`;
      } else {
        renderChunked(listEl, sortedEntries(), (e) => {
          const meta = e.isDir
            ? olFmtTime(e.modified)
            : fmtBytes(e.size) + (e.modified ? " · " + olFmtTime(e.modified) : "");
          const sub = searching ? `<span class="ol-entry-path">${escape(e.path)}</span>` : "";
          const checked = selected.has(e.path);
          const check = selecting
            ? `<span class="ol-check${checked ? " ol-check-on" : ""}" aria-hidden="true">${checked ? "✓" : ""}</span>`
            : "";
          return `<div class="ol-entry-row${checked ? " ol-entry-selected" : ""}">
            <button type="button" class="ol-entry" data-ol-path="${escape(e.path)}" data-ol-dir="${e.isDir ? "1" : ""}">
              ${check}
              ${olIcon(e)}
              <span class="ol-entry-main"><span class="ol-entry-name">${escape(e.name)}</span>${sub}<span class="ol-entry-meta">${escape(meta)}</span></span>
              ${!selecting && e.isDir ? '<span class="material-icons-round ol-chevron">chevron_right</span>' : ""}
            </button>
            ${selecting ? "" : `<button type="button" class="ol-entry-menu" data-ol-menu="${escape(e.path)}" aria-label="操作 ${escape(e.name)}"><span class="material-icons-round">more_horiz</span></button>`}
          </div>`;
        }, { first: 40, onChunk: wireOlEntries });
      }
      moreBtn.classList.toggle("hidden", entries.length >= total);
      statusEl.textContent = searching
        ? `搜索「${keyword}」：已显示 ${entries.length} / 共 ${total} 项`
        : `${currentPath}：已显示 ${entries.length} / 共 ${total} 项`;
      renderSelectBar();
    }
    function wireOlEntries() {
        listEl.querySelectorAll(".ol-entry:not([data-wired])").forEach((btn) => {
          btn.dataset.wired = "1";
          let pressTimer = null;
          let longPressed = false;
          btn.addEventListener("pointerdown", () => {
            longPressed = false;
            pressTimer = setTimeout(() => {
              const entry = entries.find((x) => x.path === btn.dataset.olPath);
              if (!entry || !selectable(entry)) return;
              longPressed = true;
              haptic();
              if (!selecting) selecting = true;
              if (!selected.has(entry.path)) selected.set(entry.path, entry);
              renderList();
            }, 500);
          });
          ["pointerup", "pointerleave", "pointercancel"].forEach((ev) =>
            btn.addEventListener(ev, () => { if (pressTimer) clearTimeout(pressTimer); }));
          btn.onclick = () => {
            if (longPressed) { longPressed = false; return; }
            const entry = entries.find((x) => x.path === btn.dataset.olPath);
            if (!entry) return;
            haptic();
            if (selecting) { toggleSelected(entry); return; }
            if (entry.isDir) loadDir(entry.path);
            else previewEntry(entry, btn);
          };
        });
        listEl.querySelectorAll("[data-ol-menu]:not([data-wired])").forEach((btn) => {
          btn.dataset.wired = "1";
          btn.onclick = () => {
            const entry = entries.find((x) => x.path === btn.dataset.olMenu);
            if (entry) openEntryMenu(entry, btn);
          };
        });
    }

    async function loadDir(path, opts) {
      if (loading) return;
      loading = true;
      const append = !!(opts && opts.append);
      const doneBtn = opts && opts.btn ? setBtnLoading(opts.btn, "读取中…") : null;
      statusEl.textContent = "读取中…";
      try {
        const nextPage = append ? page + 1 : 1;
        const qs = "?path=" + encodeURIComponent(path || "/") +
          "&page=" + nextPage + "&per_page=" + PER_PAGE +
          (opts && opts.refresh ? "&refresh=1" : "");
        const data = await get("/openlist/list" + qs);
        searching = false;
        keyword = "";
        if (!append) { selecting = false; selected.clear(); }
        currentPath = data.path;
        parentPath = data.parent;
        page = data.page;
        total = data.total;
        entries = append ? entries.concat(data.entries || []) : (data.entries || []);
        if (opts && opts.refresh && !opts.silent) toast("✅ 已刷新 " + currentPath, 1800);
      } catch (e) {
        statusEl.textContent = "❌ " + e.message;
        toast("❌ 列目录失败：" + e.message, 4500);
      } finally {
        loading = false;
        if (doneBtn) doneBtn();
        renderList();
      }
    }

    async function runSearch(append, btn) {
      if (loading) return;
      const kw = searchInput.value.trim();
      if (!kw) { toast("请先输入搜索关键词"); return; }
      loading = true;
      const doneBtn = btn ? setBtnLoading(btn, "搜索中…") : null;
      statusEl.textContent = "搜索中…";
      try {
        const nextPage = append ? page + 1 : 1;
        const qs = "?parent=" + encodeURIComponent(currentPath) +
          "&keyword=" + encodeURIComponent(kw) +
          "&page=" + nextPage + "&per_page=" + PER_PAGE;
        const data = await get("/openlist/search" + qs);
        searching = true;
        keyword = kw;
        if (!append) { selecting = false; selected.clear(); }
        page = data.page;
        total = data.total;
        entries = append ? entries.concat(data.entries || []) : (data.entries || []);
      } catch (e) {
        statusEl.textContent = "❌ " + e.message;
        toast("❌ 搜索失败：" + e.message, 4500);
      } finally {
        loading = false;
        if (doneBtn) doneBtn();
        renderList();
      }
    }

    /* ===== Download: single file direct, folder / batch as one zip =====
       Trigger order inside Telegram: native downloadFile popup
       (Bot API 8.0+, hands the signed URL to the system downloader),
       then openLink (system browser downloads the attachment), then
       a plain a[download] click outside Telegram. a[download] alone
       is unreliable in the mini-app webview, so it is only a fallback. */
    function triggerDownload(url, name) {
      return new Promise((resolve) => {
        if (tg && typeof tg.downloadFile === "function") {
          try {
            tg.downloadFile({ url, file_name: name }, (accepted) =>
              resolve(accepted ? "accepted" : "cancelled"));
            return;
          } catch { /* fall through to openLink */ }
        }
        if (tg && typeof tg.openLink === "function") {
          try { tg.openLink(url); resolve("opened"); return; } catch { /* fall through */ }
        }
        const a = document.createElement("a");
        a.href = url;
        a.download = name || "";
        document.body.appendChild(a);
        a.click();
        a.remove();
        resolve("opened");
      });
    }
    async function startDownload(url, name, packed, count) {
      const result = await triggerDownload(url, name);
      if (result === "cancelled") { toast("已取消下载", 2000); return false; }
      try { tg?.HapticFeedback?.notificationOccurred("success"); } catch {}
      toast(packed
        ? "✅ 已开始下载 " + name + "（" + count + " 项打包，链接 30 分钟内有效）"
        : "✅ 已开始下载 " + name, 3400);
      return true;
    }
    async function downloadPaths(paths, btn) {
      if (!paths.length) { toast("请先选择要下载的文件"); return; }
      if (btn && btn.disabled) return;
      const done = btn ? setBtnLoading(btn, "准备下载…") : null;
      try {
        const r = await post("/openlist/download-link", { paths });
        await startDownload(window.location.origin + r.url, r.name, r.packed, r.count);
      } catch (e) {
        toast("❌ 下载失败：" + e.message, 5200);
        try { tg?.HapticFeedback?.notificationOccurred("error"); } catch {}
      } finally {
        if (done) done();
      }
    }

    async function previewEntry(entry, btn) {
      if (btn && btn.disabled) return;
      const doneBtn = btn ? setBtnLoading(btn, "") : null;
      try {
        const detail = await get("/openlist/get?path=" + encodeURIComponent(entry.path));
        const url = window.location.origin + detail.previewUrl;
        const downloadUrl = window.location.origin + detail.downloadUrl;
        const previewActions = [
          { label: "关闭", primary: false },
          { label: "下载", primary: true, keepOpen: true, action: async () => {
            try { await startDownload(downloadUrl, detail.downloadName || entry.name, false, 1); }
            catch (e) { toast("❌ 下载失败：" + e.message, 5200); }
          } },
        ];
        const kind = olKind(entry);
        if (kind === "video") {
          // 全屏播放三端一致：App 内走原生 FFmpeg 播放器，面板
          // （Telegram 小程序/浏览器）走 HTML5 全屏，横屏锁定尽力而为。
          previewActions.splice(1, 0, { label: "全屏播放", primary: true, keepOpen: true, action: async () => {
            const v = $("#modal-body video");
            if (window.MusegramNative && window.MusegramNative.playVideo) {
              if (v) v.pause();
              window.MusegramNative.playVideo(url, entry.name);
              return;
            }
            if (!v) return;
            try {
              if (v.requestFullscreen) await v.requestFullscreen();
              else if (v.webkitEnterFullscreen) v.webkitEnterFullscreen();
              else if (v.webkitRequestFullscreen) v.webkitRequestFullscreen();
              if (screen.orientation && screen.orientation.lock) {
                try { await screen.orientation.lock("landscape"); } catch (_) {}
              }
              await v.play();
            } catch (e) { toast("❌ 全屏失败：" + e.message, 4200); }
          } });
        }
        const meta = fmtBytes(entry.size) + (entry.modified ? " · " + olFmtTime(entry.modified) : "");
        if (kind === "image") {
          modal(entry.name,
            `<div class="ol-preview-meta">${escape(meta)}</div><img class="ol-preview-media" decoding="async" src="${escapeAttr(url)}" alt="${escapeAttr(entry.name)}" />`,
            previewActions);
        } else if (kind === "video") {
          modal(entry.name,
            `<div class="ol-preview-meta">${escape(meta)}</div><video class="ol-preview-media" src="${escapeAttr(url)}" controls playsinline preload="metadata"></video>`,
            previewActions,
            () => { const v = $("#modal-body video"); if (v) { v.pause(); v.removeAttribute("src"); v.load(); } });
        } else if (kind === "audio") {
          modal(entry.name,
            `<div class="ol-preview-meta">${escape(meta)}</div><audio class="ol-preview-audio" src="${escapeAttr(url)}" controls preload="metadata"></audio>`,
            previewActions,
            () => { const a = $("#modal-body audio"); if (a) { a.pause(); a.removeAttribute("src"); a.load(); } });
        } else if (kind === "pdf") {
          modal(entry.name,
            `<div class="ol-preview-meta">${escape(meta)}</div><iframe class="ol-preview-pdf" src="${escapeAttr(url)}" title="${escapeAttr(entry.name)}"></iframe>`,
            previewActions);
        } else if (kind === "text") {
          const LIMIT = 2 * 1024 * 1024;
          const res = await fetch(url, { headers: { Range: "bytes=0-" + (LIMIT - 1) } });
          if (!res.ok && res.status !== 206) throw new Error("读取文本失败（HTTP " + res.status + "）");
          const text = await res.text();
          const truncated = entry.size > LIMIT;
          modal(entry.name,
            `<div class="ol-preview-meta">${escape(meta)}${truncated ? " · 文件较大，只预览前 2 MB" : ""}</div>` +
            `<pre class="ol-preview-text">${escape(text)}</pre>`,
            previewActions);
        } else {
          modal(entry.name,
            `<div class="upload-intro">${escape(meta)}<br />此类型暂不支持内嵌预览，可直接下载，或复制下载链接到浏览器打开（30 分钟内有效）。</div>`,
            [
              { label: "关闭", primary: false },
              { label: "复制下载链接", primary: false, keepOpen: true, action: async () => {
                try { await navigator.clipboard.writeText(downloadUrl); toast("✅ 下载链接已复制", 2000); }
                catch { toast("复制失败，请长按链接手动复制：" + downloadUrl, 6000); }
              } },
              previewActions[1],
            ]);
        }
      } catch (e) {
        toast("❌ 预览失败：" + e.message, 4500);
      } finally {
        if (doneBtn) doneBtn();
      }
    }


    /* ===== P2: mkdir / rename / delete-to-trash / trash page ===== */
    function olParentOf(path) {
      const i = String(path || "").lastIndexOf("/");
      return i <= 0 ? "/" : String(path).slice(0, i);
    }
    function olInTrash(path) {
      return String(path || "").split("/").includes(".musegram-trash");
    }
    async function reloadCurrent() {
      if (searching) await runSearch(false, null);
      else await loadDir(currentPath, { refresh: true, silent: true });
    }
    function promptNameModal(title, initial, confirmLabel, onConfirm) {
      modal(title,
        `<div class="openlist-row"><input type="text" id="ol-name-input" maxlength="255" value="${escape(initial || "")}" aria-label="名称" /></div>`,
        [
          { label: "取消", primary: false },
          { label: confirmLabel, primary: true, keepOpen: true, action: async () => {
            const input = $("#ol-name-input");
            const name = input ? input.value.trim() : "";
            if (!name) { toast("名称不能为空"); return; }
            if (name.includes("/") || name.includes("\\")) { toast("名称不能包含 / 或 \\"); return; }
            await onConfirm(name);
          } },
        ]);
      setTimeout(() => { const i = $("#ol-name-input"); if (i) { i.focus(); i.select(); } }, 60);
    }
    /* ===== P3: move / copy / batch selection ===== */
    function groupByParent(list) {
      const groups = new Map();
      list.forEach((e) => {
        const dir = olParentOf(e.path);
        if (!groups.has(dir)) groups.set(dir, []);
        groups.get(dir).push(e);
      });
      return groups;
    }
    function validateTransferTarget(dstDir, list) {
      if (olInTrash(dstDir)) return "不能把文件移动/复制到回收站目录";
      for (const e of list) {
        if (e.isDir && (dstDir === e.path || dstDir.startsWith(e.path + "/"))) {
          return "不能把目录「" + e.name + "」移动/复制到自身或其子目录";
        }
        if (olParentOf(e.path) === dstDir) {
          return "目标目录与「" + e.name + "」所在目录相同";
        }
      }
      return null;
    }
    async function doTransfer(kind, list, dstDir, btn) {
      const verb = kind === "move" ? "移动" : "复制";
      const done = btn ? setBtnLoading(btn, verb + "中…") : null;
      const failed = [];
      let okCount = 0;
      try {
        for (const [srcDir, group] of groupByParent(list)) {
          try {
            await post("/openlist/" + kind, {
              srcDir,
              dstDir,
              names: group.map((e) => e.name),
            });
            okCount += group.length;
            group.forEach((e) => selected.delete(e.path));
          } catch (e) {
            group.forEach((entry) => failed.push(entry.name + "：" + e.message));
          }
        }
        if (okCount) {
          toast("✅ 已" + verb + " " + okCount + " 项到 " + dstDir, 3000);
        }
        if (failed.length) {
          toast("❌ " + verb + "失败 " + failed.length + " 项：" + failed.join("；"), 6000);
        }
        if (!failed.length) setSelecting(false);
        else renderList();
        await reloadCurrent();
        // reloadCurrent clears selection on fresh load; restore failed picks.
        if (failed.length) {
          selecting = true;
          list.forEach((e) => {
            if (failed.some((f) => f.startsWith(e.name + "："))) selected.set(e.path, e);
          });
          renderList();
        }
      } finally {
        if (done) done();
      }
    }
    function pickTransferTarget(kind, list, btn) {
      const verb = kind === "move" ? "移动" : "复制";
      if (!list.length) { toast("请先选择要" + verb + "的文件"); return; }
      openOpenListDirPicker(currentPath, async (dstDir) => {
        await doTransfer(kind, list, dstDir, btn);
      }, {
        title: verb + " " + list.length + " 项到…",
        confirmLabel: "确认" + verb + "到此目录",
        validate: (dstDir) => validateTransferTarget(dstDir, list),
      });
    }
    function confirmBatchRemove(btn) {
      const list = [...selected.values()];
      if (!list.length) { toast("请先选择要删除的文件"); return; }
      const body = trashEnabled
        ? `<div class="upload-intro">删除已选 ${list.length} 项？<br />文件将移入回收站，保留 ${trashRetentionDays} 天，期间可在回收站恢复；超过 ${trashRetentionDays} 天自动彻底删除。</div>`
        : `<div class="upload-intro">回收站已关闭。删除已选 ${list.length} 项将<b>彻底删除、无法恢复</b>，确定吗？</div>`;
      modal("批量删除确认", body, [
        { label: "取消", primary: false },
        { label: trashEnabled ? "移入回收站" : "彻底删除", danger: true, keepOpen: true, action: async () => {
          const done = setBtnLoading(btn, "删除中…");
          const failed = [];
          let okCount = 0;
          try {
            for (const [dir, group] of groupByParent(list)) {
              try {
                const r = await post("/openlist/remove", {
                  dir,
                  names: group.map((e) => e.name),
                });
                const failedNames = new Set((r.failed || []).map((f) => f.name));
                group.forEach((e) => {
                  if (failedNames.has(e.name)) {
                    const f = r.failed.find((x) => x.name === e.name);
                    failed.push(e.name + "：" + (f ? f.error : "删除失败"));
                  } else {
                    okCount++;
                    selected.delete(e.path);
                  }
                });
              } catch (e) {
                group.forEach((entry) => failed.push(entry.name + "：" + e.message));
              }
            }
            closeModal();
            if (okCount) {
              toast(trashEnabled
                ? "✅ 已移入回收站 " + okCount + " 项，保留 " + trashRetentionDays + " 天"
                : "✅ 已彻底删除 " + okCount + " 项", 3000);
            }
            if (failed.length) toast("❌ 删除失败：" + failed.join("；"), 6000);
            if (!failed.length) setSelecting(false);
            await reloadCurrent();
            if (failed.length) {
              selecting = true;
              list.forEach((e) => {
                if (failed.some((f) => f.startsWith(e.name + "："))) selected.set(e.path, e);
              });
              renderList();
            }
          } finally { done(); }
        } },
      ]);
    }

    function openEntryMenu(entry, btn) {
      haptic();
      if (entry.name === ".musegram-trash" || olInTrash(entry.path)) {
        modal(entry.name,
          `<div class="upload-intro">回收站目录不能重命名或删除。里面的文件请在回收站页恢复或彻底删除。</div>`,
          [{ label: "关闭", primary: true }]);
        return;
      }
      const menuMeta = entry.isDir
        ? olFmtTime(entry.modified)
        : fmtBytes(entry.size) + (entry.modified ? " · " + olFmtTime(entry.modified) : "");
      modal(entry.name,
        `<div class="ol-sheet-path">${escape(entry.path)}${menuMeta ? " · " + escape(menuMeta) : ""}</div>`,
        [
          { label: entry.isDir ? "下载（打包 zip）" : "下载", icon: "download", keepOpen: true, action: async () => {
            closeModal();
            await downloadPaths([entry.path], btn);
          } },
          { label: "重命名", icon: "edit", keepOpen: true, action: () => {
            promptNameModal("重命名", entry.name, "保存", async (name) => {
              if (name === entry.name) { closeModal(); return; }
              const done = setBtnLoading(btn, "");
              try {
                await post("/openlist/rename", { path: entry.path, name });
                closeModal();
                toast("✅ 已重命名为 " + name, 2200);
                await reloadCurrent();
              } catch (e) {
                toast("❌ 重命名失败：" + e.message, 4500);
              } finally { done(); }
            });
          } },
          { label: "移动", icon: "drive_file_move", keepOpen: true, action: () => pickTransferTarget("move", [entry], btn) },
          { label: "复制", icon: "content_copy", keepOpen: true, action: () => pickTransferTarget("copy", [entry], btn) },
          { label: trashEnabled ? "删除（移入回收站）" : "删除", icon: "delete_outline", danger: true, keepOpen: true, action: () => confirmRemove(entry, btn) },
          { label: "取消", cancel: true },
        ], null, { sheet: true });
    }
    function confirmRemove(entry, btn) {
      const body = trashEnabled
        ? `<div class="upload-intro">删除「${escape(entry.name)}」？<br />文件将移入回收站，保留 ${trashRetentionDays} 天，期间可在回收站恢复；超过 ${trashRetentionDays} 天自动彻底删除。</div>`
        : `<div class="upload-intro">回收站已关闭。删除「${escape(entry.name)}」将<b>彻底删除、无法恢复</b>，确定吗？</div>`;
      modal("删除确认", body, [
        { label: "取消", primary: false },
        { label: trashEnabled ? "移入回收站" : "彻底删除", danger: true, keepOpen: true, action: async () => {
          const done = setBtnLoading(btn, "");
          try {
            const r = await post("/openlist/remove", {
              dir: olParentOf(entry.path),
              names: [entry.name],
            });
            closeModal();
            if (r.failed && r.failed.length) {
              toast("❌ 删除失败：" + r.failed.map((f) => f.error).join("；"), 5000);
            } else {
              toast(trashEnabled
                ? "✅ 已移入回收站，保留 " + trashRetentionDays + " 天"
                : "✅ 已彻底删除", 2600);
            }
            await reloadCurrent();
          } catch (e) {
            toast("❌ 删除失败：" + e.message, 5000);
          } finally { done(); }
        } },
      ]);
    }
    async function renderTrash(btn) {
      const done = btn ? setBtnLoading(btn, "读取中…") : null;
      try {
        const data = await get("/openlist/trash");
        const list = data.entries || [];
        trashEl.classList.remove("hidden");
        listEl.classList.add("hidden");
        moreBtn.classList.add("hidden");
        statusEl.textContent = "回收站：共 " + list.length + " 项，保留 " +
          (data.trashRetentionDays || trashRetentionDays) + " 天后自动彻底删除";
        const rows = list.length ? list.map((e) => `
          <div class="ol-trash-row">
            ${olIcon(e)}
            <span class="ol-entry-main">
              <span class="ol-entry-name">${escape(e.name)}</span>
              <span class="ol-entry-path">原路径 ${escape(e.originalPath)}</span>
              <span class="ol-entry-meta">删除于 ${escape(olFmtTime(e.deletedAt))} · 剩余 ${e.remainingDays} 天${e.isDir ? "" : " · " + fmtBytes(e.size)}</span>
            </span>
            <span class="ol-trash-actions">
              <button type="button" class="btn sm tonal" data-ol-restore="${escape(e.id)}">恢复</button>
              <button type="button" class="btn sm tonal ol-danger-btn" data-ol-purge="${escape(e.id)}">彻底删除</button>
            </span>
          </div>`).join("")
          : `<div class="ol-empty"><span class="material-icons-round">delete_outline</span>回收站为空</div>`;
        trashEl.innerHTML = `
          <div class="ol-toolbar">
            <button type="button" class="btn sm tonal ol-tool-btn" id="ol-trash-back"><span class="material-icons-round">keyboard_arrow_left</span>返回文件列表</button>
            <button type="button" class="btn sm tonal ol-tool-btn ol-danger-btn" id="ol-trash-empty" ${list.length ? "" : "disabled"}><span class="material-icons-round">delete_sweep</span>清空回收站</button>
          </div>
          <div class="ol-list">${rows}</div>`;
        trashEl.querySelector("#ol-trash-back").onclick = () => {
          trashEl.classList.add("hidden");
          listEl.classList.remove("hidden");
          renderList();
        };
        trashEl.querySelector("#ol-trash-empty").onclick = (ev) => {
          modal("清空回收站",
            `<div class="upload-intro">将彻底删除回收站内全部 ${list.length} 项，<b>无法恢复</b>，确定吗？</div>`,
            [
              { label: "取消", primary: false },
              { label: "全部彻底删除", danger: true, keepOpen: true, action: async () => {
                const d2 = setBtnLoading(ev.currentTarget, "清理中…");
                try {
                  const r = await post("/openlist/trash/empty", {});
                  closeModal();
                  toast("✅ 回收站已清空 " + r.purged + " 项" +
                    (r.failed && r.failed.length ? "，失败 " + r.failed.length + " 项" : ""), 3000);
                  await renderTrash(null);
                } catch (e) {
                  toast("❌ 清空失败：" + e.message, 5000);
                } finally { d2(); }
              } },
            ]);
        };
        trashEl.querySelectorAll("[data-ol-restore]").forEach((b) => {
          b.onclick = async () => {
            const entry = list.find((x) => x.id === b.dataset.olRestore);
            const d2 = setBtnLoading(b, "恢复中…");
            try {
              const r = await post("/openlist/trash/restore", { id: b.dataset.olRestore });
              toast("✅ 已恢复到 " + r.path + (r.renamed ? "（同名已自动改名）" : ""), 3200);
              await renderTrash(null);
              if (!searching) await loadDir(currentPath, { refresh: true, silent: true });
            } catch (e) {
              toast("❌ 恢复失败：" + e.message, 5000);
            } finally { d2(); }
            void entry;
          };
        });
        trashEl.querySelectorAll("[data-ol-purge]").forEach((b) => {
          b.onclick = () => {
            const entry = list.find((x) => x.id === b.dataset.olPurge);
            modal("彻底删除",
              `<div class="upload-intro">彻底删除「${escape(entry ? entry.name : "")}」？<b>无法恢复</b>。</div>`,
              [
                { label: "取消", primary: false },
                { label: "彻底删除", danger: true, keepOpen: true, action: async () => {
                  const d2 = setBtnLoading(b, "删除中…");
                  try {
                    await post("/openlist/trash/purge", { id: b.dataset.olPurge });
                    closeModal();
                    toast("✅ 已彻底删除", 2200);
                    await renderTrash(null);
                  } catch (e) {
                    toast("❌ 彻底删除失败：" + e.message, 5000);
                  } finally { d2(); }
                } },
              ]);
          };
        });
      } catch (e) {
        toast("❌ 读取回收站失败：" + e.message, 5000);
      } finally {
        if (done) done();
      }
    }
    selectToggleBtn.onclick = () => { haptic(); setSelecting(!selecting); };
    section.querySelector("#ol-select-all").onclick = () => {
      entries.forEach((e) => { if (selectable(e)) selected.set(e.path, e); });
      renderList();
    };
    section.querySelector("#ol-select-invert").onclick = () => {
      entries.forEach((e) => {
        if (!selectable(e)) return;
        if (selected.has(e.path)) selected.delete(e.path);
        else selected.set(e.path, e);
      });
      renderList();
    };
    section.querySelector("#ol-select-cancel").onclick = () => setSelecting(false);
    section.querySelector("#ol-batch-download").onclick = (ev) =>
      downloadPaths([...selected.values()].map((e) => e.path), ev.currentTarget);
    section.querySelector("#ol-batch-move").onclick = (ev) =>
      pickTransferTarget("move", [...selected.values()], ev.currentTarget);
    section.querySelector("#ol-batch-copy").onclick = (ev) =>
      pickTransferTarget("copy", [...selected.values()], ev.currentTarget);
    section.querySelector("#ol-batch-remove").onclick = (ev) =>
      confirmBatchRemove(ev.currentTarget);
    mkdirBtn.onclick = () => {
      if (searching) { toast("搜索结果页不能新建，请先返回目录"); return; }
      if (olInTrash(currentPath)) { toast("回收站目录内不能新建文件夹"); return; }
      promptNameModal("新建文件夹", "", "创建", async (name) => {
        const done = setBtnLoading(mkdirBtn, "创建中…");
        try {
          await post("/openlist/mkdir", { path: currentPath, name });
          closeModal();
          toast("✅ 已创建文件夹 " + name, 2200);
          await reloadCurrent();
        } catch (e) {
          toast("❌ 创建失败：" + e.message, 5000);
        } finally { done(); }
      });
    };
    trashOpenBtn.onclick = () => renderTrash(trashOpenBtn);

    upBtn.onclick = () => {
      if (searching) { loadDir(currentPath, { btn: upBtn }); return; }
      if (parentPath) loadDir(parentPath, { btn: upBtn });
    };
    refreshBtn.onclick = () => {
      if (searching) runSearch(false, refreshBtn);
      else loadDir(currentPath, { refresh: true, btn: refreshBtn });
    };
    sortSel.onchange = () => renderList();
    searchBtn.onclick = () => runSearch(false, searchBtn);
    searchInput.addEventListener("keydown", (e) => {
      if (e.key === "Enter") { e.preventDefault(); runSearch(false, searchBtn); }
    });
    moreBtn.onclick = () => {
      if (searching) runSearch(true, moreBtn);
      else loadDir(currentPath, { append: true, btn: moreBtn });
    };

    loadDir(currentPath);
  }

  /* ===== name 自动昵称：实时预览（与插件 generateNewName 同规则模拟） ===== */
  /* name-preview:start */
  function namePreviewStylize(text, style) {
    if (!text || !style || style === "normal") return text || "";
    const dblUpper = { A:"𝔸",B:"𝔹",C:"ℂ",D:"𝔻",E:"𝔼",F:"𝔽",G:"𝔾",H:"ℍ",I:"𝕀",J:"𝕁",K:"𝕂",L:"𝕃",M:"𝕄",N:"ℕ",O:"𝕆",P:"ℙ",Q:"ℚ",R:"ℝ",S:"𝕊",T:"𝕋",U:"𝕌",V:"𝕍",W:"𝕎",X:"𝕏",Y:"𝕐",Z:"ℤ" };
    const bases = {
      italic: [0x1D7CE, 0x1D400, 0x1D41A],
      double: [0x1D7D8, null, 0x1D552],
      sans: [0x1D7EC, 0x1D5D4, 0x1D5EE],
      mono: [0x1D7F6, 0x1D670, 0x1D68A],
      outline: [0x1D7E2, 0x1D5A0, 0x1D5BA],
    };
    const b = bases[style];
    if (!b) return text;
    return Array.from(text).map((ch) => {
      if (ch >= "0" && ch <= "9") return String.fromCodePoint(b[0] + ch.charCodeAt(0) - 0x30);
      if (ch >= "A" && ch <= "Z") return b[1] == null ? (dblUpper[ch] || ch) : String.fromCodePoint(b[1] + ch.charCodeAt(0) - 0x41);
      if (ch >= "a" && ch <= "z") return String.fromCodePoint(b[2] + ch.charCodeAt(0) - 0x61);
      return ch;
    }).join("");
  }
  function namePreviewCompute(st, nowMs) {
    const now = new Date(nowMs || Date.now());
    const notes = [];
    let tz = st.timezone || "Asia/Shanghai";
    try { new Intl.DateTimeFormat("en", { timeZone: tz }); }
    catch { notes.push("时区标识符无效，预览按 Asia/Shanghai 计算，保存会被拒绝"); tz = "Asia/Shanghai"; }
    let timeStr = "";
    let hour = 0;
    try {
      timeStr = now.toLocaleTimeString("zh-CN", { timeZone: tz, hour12: false, hour: "2-digit", minute: "2-digit" });
      if (timeStr.startsWith("24:")) timeStr = "00:" + timeStr.slice(3);
      hour = parseInt(now.toLocaleTimeString("zh-CN", { timeZone: tz, hour12: false, hour: "2-digit" }).split(":")[0], 10) || 0;
    } catch { timeStr = ""; }
    const clocks = ["🕛","🕐","🕑","🕒","🕓","🕔","🕕","🕖","🕗","🕘","🕙","🕚"];
    let tzDisplay = "";
    const fmt = st.timezone_format || "GMT";
    if (fmt === "custom") {
      tzDisplay = (st.timezone_custom || "").trim() || "北京时间";
    } else if (fmt === "SIMP") {
      tzDisplay = (st.tzSimp && st.tzSimp[tz]) || "";
      if (!tzDisplay) {
        try {
          const parts = new Intl.DateTimeFormat("en", { timeZone: tz, timeZoneName: "short" }).formatToParts(now);
          tzDisplay = (parts.find((p) => p.type === "timeZoneName") || {}).value || "GMT+8";
        } catch { tzDisplay = "GMT+8"; }
      }
    } else {
      let sign = "+", hh = 8, mm = 0;
      try {
        const parts = new Intl.DateTimeFormat("en", { timeZone: tz, timeZoneName: "longOffset" }).formatToParts(now);
        const v = (parts.find((p) => p.type === "timeZoneName") || {}).value || "";
        const m = v.match(/GMT([+-])(\d{2}):(\d{2})/);
        if (m) { sign = m[1]; hh = parseInt(m[2], 10); mm = parseInt(m[3], 10); }
      } catch { /* 默认 +8 */ }
      const pad = (n) => String(n).padStart(2, "0");
      if (fmt === "offset") tzDisplay = `${sign}${pad(hh)}:${pad(mm)}`;
      else tzDisplay = mm > 0 ? `${fmt}${sign}${pad(hh)}:${pad(mm)}` : `${fmt}${sign}${hh}`;
    }
    const lines = String(st.texts || "").split(/\r?\n/).map((t) => t.trim()).filter((t) => t && t.length <= 50).slice(0, 100);
    const idx = lines.length ? ((st.textIndex || 0) % lines.length + lines.length) % lines.length : 0;
    // 面板改模式/时间开关后后端清除 displayComponents 门控，预览同步忽略
    const comps = (st.lastChanged === "mode" || st.lastChanged === "show_time")
      ? null : st.displayComponents;
    const hasComp = Array.isArray(comps) && comps.length > 0;
    const inComp = (c) => !hasComp || comps.includes(c);
    const wantTime = !!st.show_time && inComp("time");
    const wantText = hasComp ? comps.includes("text") : (st.mode === "text" || st.mode === "both");
    // 选天气地点后端自动开启天气；单独拨开关以开关为准
    const weatherOn = st.lastChanged === "weather_location"
      ? !!String(st.weather_location || "").trim()
      : !!st.weather_enabled;
    const wantWeather = weatherOn && !!String(st.weather_location || "").trim();
    let weatherVal = "";
    if (wantWeather) {
      if (st.weatherCached && !st.weatherStale) weatherVal = st.weatherCached;
      else { weatherVal = "🌤️ --°C"; notes.push("天气保存后按所选地点刷新，预览先占位"); }
    } else if (weatherOn && !String(st.weather_location || "").trim()) {
      notes.push("天气已开启但未选地点，实际昵称不显示天气");
    }
    if (wantText && !lines.length) notes.push("随机文案为空，实际昵称不显示文案");
    const components = {
      name: st.baseFirst || "",
      time: wantTime ? timeStr : "",
      text: wantText && lines.length ? lines[idx] : "",
      emoji: st.show_clock_emoji ? clocks[hour % 12] : "",
      timezone: st.show_timezone ? tzDisplay : "",
      weather: weatherVal,
    };
    const enabled = ["name"];
    if (wantText) enabled.push("text");
    if (wantTime) enabled.push("time");
    if (wantWeather) enabled.push("weather");
    if (st.show_clock_emoji) enabled.push("emoji");
    if (st.show_timezone) enabled.push("timezone");
    let order;
    const rawOrder = String(st.display_order || "").trim();
    if (rawOrder) {
      const seen = new Set();
      order = rawOrder.split(",").map((s) => s.trim().toLowerCase()).filter((c) => {
        if (!c || seen.has(c)) return false;
        seen.add(c);
        return true;
      }).filter((c) => enabled.includes(c));
      for (const c of enabled) if (!seen.has(c)) { order.push(c); seen.add(c); }
    } else {
      order = enabled.slice();
    }
    const parts = order.map((c) => {
      const v = components[c];
      if (!v) return "";
      return c === "name" ? v : namePreviewStylize(v, st.text_style || "normal");
    }).filter(Boolean);
    let firstName = parts.join(" ") || (st.baseFirst || "");
    if (firstName.length > 64) {
      notes.push(`名超过 64 字，实际将截断（当前 ${firstName.length} 字）`);
      firstName = firstName.substring(0, 64);
    }
    const lastName = st.baseLast || "";
    if (!st.is_enabled) notes.push("自动更新未开启，预览仅模拟，不会改名");
    return {
      firstName,
      lastName,
      display: lastName ? `${firstName} ${lastName}` : firstName,
      notes,
    };
  }
  /* name-preview:end */

  const NAME_TEXT_TEMPLATES = ["摸鱼中", "忙碌中", "在线", "学习中", "干饭中", "睡觉中", "打游戏中", "勿扰"];
  function renderNamePreviewCard() {
    return `<div class="field-group name-preview" data-name-preview>
      <div class="status-row"><span class="status-label">实时预览</span><span class="status-value name-preview-state">模拟</span></div>
      <div class="name-preview-name">—</div>
      <div class="hint name-preview-note"></div>
    </div>`;
  }
  function wireNamePreview(form, values) {
    const card = form.querySelector("[data-name-preview]");
    if (!card) return;
    const meta = { ...values };
    const initialWeatherLocation = String(values.weather_location || "");
    let lastChanged = "";
    const el = (k) => form.elements[k];
    const readState = () => ({
      baseFirst: (el("original_first_name")?.value || "").trim() || meta.__preview_base_first || "",
      baseLast: (el("original_last_name")?.value || "").trim(),
      is_enabled: !!el("is_enabled")?.checked,
      mode: el("mode")?.value || "time",
      show_time: !!el("show_time")?.checked,
      show_clock_emoji: !!el("show_clock_emoji")?.checked,
      show_timezone: !!el("show_timezone")?.checked,
      timezone: el("timezone")?.value || "Asia/Shanghai",
      timezone_format: el("timezone_format")?.value || "GMT",
      timezone_custom: el("timezone_custom")?.value || "",
      text_style: el("text_style")?.value || "normal",
      display_order: el("display_order")?.value || "name,time",
      weather_enabled: !!el("weather_enabled")?.checked,
      weather_location: el("weather_location")?.value || "",
      texts: el("texts")?.value || "",
      textIndex: meta.__preview_text_index || 0,
      displayComponents: meta.__preview_display_components || null,
      tzSimp: meta.__preview_tz_simp || {},
      weatherCached: meta.__preview_weather || "",
      weatherStale: String(el("weather_location")?.value || "") !== initialWeatherLocation
        && !meta.__preview_weather_fresh,
      lastChanged,
    });
    const update = () => {
      const r = namePreviewCompute(readState());
      card.querySelector(".name-preview-name").textContent = r.display || "—";
      card.querySelector(".name-preview-state").textContent =
        el("is_enabled")?.checked ? "自动更新开" : "模拟";
      card.querySelector(".name-preview-note").textContent = r.notes.join("；");
    };
    // 保存后回读真实天气/状态并刷新预览（不覆盖正在编辑的字段）
    let syncTimer = null;
    const scheduleSync = () => {
      clearTimeout(syncTimer);
      syncTimer = setTimeout(async () => {
        try {
          const data = await get("/settings/name");
          const v = data.values || {};
          meta.__preview_weather = v.__preview_weather || "";
          meta.__preview_weather_fresh = true;
          meta.__preview_text_index = v.__preview_text_index || 0;
          meta.__preview_display_components = v.__preview_display_components || null;
          meta.__preview_base_first = v.__preview_base_first || meta.__preview_base_first;
          ["status", "enabled_users"].forEach((k) => {
            const node = form.querySelector(`.field-group[data-field-key="${k}"] .status-value`);
            if (node && v[k] != null) node.textContent = String(v[k] === "" ? "—" : v[k]);
          });
          update();
        } catch { /* 预览保留本地模拟 */ }
      }, 1500);
    };
    const onChange = (e) => {
      if (e.target?.name) lastChanged = e.target.name;
      update();
      scheduleSync();
    };
    form.addEventListener("input", onChange);
    form.addEventListener("change", onChange);
    // 常用文案点选：追加到随机文案并触发热保存
    const textsGroup = form.querySelector('.field-group[data-field-key="texts"]');
    if (textsGroup && !textsGroup.querySelector(".name-text-chips")) {
      const chips = document.createElement("div");
      chips.className = "name-text-chips";
      chips.innerHTML = `<span class="hint">常用文案点选添加：</span>` +
        NAME_TEXT_TEMPLATES.map((t) =>
          `<button type="button" class="btn sm tonal name-text-chip" data-name-chip="${escapeAttr(t)}">${escape(t)}</button>`).join("");
      const hint = textsGroup.querySelector(".hint");
      if (hint) textsGroup.insertBefore(chips, hint); else textsGroup.appendChild(chips);
      chips.addEventListener("click", (e) => {
        const btn = e.target.closest("[data-name-chip]");
        if (!btn) return;
        const ta = el("texts");
        if (!ta) return;
        const lines = ta.value.split(/\r?\n/).map((s) => s.trim()).filter(Boolean);
        if (lines.includes(btn.dataset.nameChip)) { toast("该文案已在列表中", 1600); return; }
        lines.push(btn.dataset.nameChip);
        ta.value = lines.join("\n");
        lastChanged = "texts";
        ta.dispatchEvent(new Event("input", { bubbles: true }));
      });
    }
    update();
    if (form._namePreviewTimer) clearInterval(form._namePreviewTimer);
    form._namePreviewTimer = setInterval(() => {
      if (!document.body.contains(form) || !form.querySelector("[data-name-preview]")) {
        clearInterval(form._namePreviewTimer);
        form._namePreviewTimer = null;
        return;
      }
      update();
    }, 15000);
  }

  async function loadSettingsDetail(id, opts) {
    currentSettingsId = id;
    page("settings-detail");
    try {
      const data = await get("/settings/" + encodeURIComponent(id));
      $("#settings-detail-title").textContent = data.title;
      $("#settings-detail-desc").textContent = data.description || "";

      const form = $("#settings-form");
      form.onsubmit = (e) => e.preventDefault();
      const schema = data.schema || [];
      const values = data.values || {};

      // Custom renderers for special setting types
      if (id === "alias") {
        form.innerHTML = renderAliasEditor(values);
        wireAliasEditor(id, form);
        hideSettingsSave();
        return;
      }
      if (id === "prefix") {
        form.innerHTML = renderPrefixEditor(values);
        wirePrefixEditor(id, form);
        hideSettingsSave();
        return;
      }
      if (id === "sudo") {
        form.innerHTML = renderSudoEditor(values);
        wireSudoEditor(id, form);
        hideSettingsSave();
        return;
      }
      if (id === "speedtest") {
        form.innerHTML = renderSpeedtestEditor(values);
        wireSpeedtestEditor(id, form);
        hideSettingsSave();
        return;
      }
      if (id === "ssh") {
        form.innerHTML = renderSshEditor(values);
        wireSshEditor(id, form);
        hideSettingsSave();
        return;
      }
      if (id === "sub") {
        form.innerHTML = renderSubEditor(values);
        wireSubEditor(id, form);
        hideSettingsSave();
        return;
      }
      if (id === "sunremove") {
        form.innerHTML = renderSunremoveEditor(values);
        wireSunremoveEditor(id, form);
        hideSettingsSave();
        return;
      }
      if (id === "workbench") {
        form.innerHTML = renderWorkbenchEditor(values);
        wireWorkbenchEditor(id, form);
        hideSettingsSave();
        return;
      }
      if (id === "shift") {
        form.innerHTML = renderShiftEditor(values);
        wireShiftEditor(id, form);
        hideSettingsSave();
        return;
      }
      if (id === "status") {
        form.innerHTML = renderStatusEditor(values);
        wireStatusEditor(id, form);
        hideSettingsSave();
        return;
      }

      // Generic renderer
      showSettingsSave();
      
      // Check for custom renderer types
      const hasCustomRenderer = schema.some((f) => 
        ["provider-list", "prompt-map", "tag-list", "user-list"].includes(f.type)
      );
      if (hasCustomRenderer) {
        form.innerHTML = schema.map((f) => renderCustomField(f, values)).join("");
        wireCustomFields(id, schema, form);
        wireDisabledState(schema, form);
        return;
      }
      
      form.innerHTML = (id === "name" ? renderNamePreviewCard() : "") +
        schema.map((f) => renderGenericField(f, values)).join("") +
        (id === "openlist" ? renderOpenListUploadSection(values) + renderOpenListBrowserSection(values) : "");
      wireHotFields(id, schema, form);
      if (id === "name") wireNamePreview(form, values);
      wireDisabledState(schema, form);
      if (id === "openlist") { wireOpenListUploadSection(form); wireOpenListBrowserSection(form, values); }
    } catch (e) {
      if (opts?.rethrow) throw e;
      $("#settings-form").innerHTML = `<div class="empty">❌ ${escape(e.message)}</div>`;
    }
  }

  /* ===== Custom editor renderers ===== */


  /* ===== Command result files =====
     File results of panel-run commands (sub backup, ssh key export,
     speedtest photo…) arrive as metadata; show a file dialog with a
     ⋯ menu: download / share / delete. Same in panel, APK, mini-app. */
  function resultFileTime(mtime) {
    if (!mtime) return "";
    const d = new Date(mtime);
    const p = (n) => String(n).padStart(2, "0");
    return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}`;
  }
  function resultFilesHTML(files) {
    if (!files || !files.length) return "";
    return `<div class="rfile-list">${files.map((file) => `
      <div class="rfile" data-rfile="${escape(file.id)}">
        <span class="rfile-icon material-icons-round">description</span>
        <div class="rfile-main">
          <div class="rfile-name">${escape(file.name)}</div>
          <div class="rfile-meta">${escape(fmtBytes(file.size))}${file.mtime ? " · " + resultFileTime(file.mtime) : ""}${file.caption ? " · " + escape(file.caption) : ""}</div>
        </div>
        <button type="button" class="rfile-more" data-rfile-more aria-label="更多操作">
          <span class="material-icons-round">more_horiz</span></button>
        <div class="rfile-menu hidden">
          <button type="button" data-rfile-act="download">下载</button>
          <button type="button" data-rfile-act="share">分享</button>
          <button type="button" class="rfile-danger" data-rfile-act="delete">删除</button>
        </div>
      </div>`).join("")}</div>`;
  }
  async function resultFileLink(file) {
    const r = await post("/tools/files/link", { id: file.id });
    return window.location.origin + r.url;
  }
  function wireResultFiles(root, files) {
    if (!root || !files || !files.length) return;
    const byId = new Map(files.map((x) => [String(x.id), x]));
    root.querySelectorAll("[data-rfile]").forEach((row) => {
      const file = byId.get(row.dataset.rfile);
      if (!file) return;
      const menu = row.querySelector(".rfile-menu");
      row.querySelector("[data-rfile-more]").onclick = (ev) => {
        ev.stopPropagation();
        root.querySelectorAll(".rfile-menu").forEach((m) => { if (m !== menu) m.classList.add("hidden"); });
        menu.classList.toggle("hidden");
      };
      menu.querySelectorAll("[data-rfile-act]").forEach((btn) => {
        btn.onclick = async () => {
          menu.classList.add("hidden");
          const act = btn.dataset.rfileAct;
          try {
            if (act === "delete") {
              if (!(await confirmSheet(`删除面板侧文件「${file.name}」？收藏夹里的原件不受影响。`))) return;
              const done = setBtnLoading(btn, "删除中…");
              try { await post("/tools/files/delete", { id: file.id }); }
              finally { done(); }
              row.remove();
              toast("✅ 已删除");
              return;
            }
            const url = await resultFileLink(file);
            if (act === "download") {
              if (tg && typeof tg.downloadFile === "function") {
                tg.downloadFile({ url, file_name: file.name }, (accepted) =>
                  toast(accepted ? "✅ 已开始下载 " + file.name : "已取消下载"));
              } else if (tg && typeof tg.openLink === "function") {
                tg.openLink(url);
                toast("✅ 已开始下载 " + file.name);
              } else {
                const a = document.createElement("a");
                a.href = url; a.download = file.name;
                document.body.appendChild(a); a.click(); a.remove();
                toast("✅ 已开始下载 " + file.name);
              }
            } else if (act === "share") {
              if (navigator.share) {
                await navigator.share({ title: file.name, text: file.name, url });
              } else {
                try { await navigator.clipboard.writeText(url); toast("✅ 下载链接已复制（30 分钟内有效）"); }
                catch { toast("复制失败，链接：" + url, 6000); }
              }
            }
          } catch (e) {
            if (e && e.name === "AbortError") return;
            toast("❌ " + e.message, 5000);
          }
        };
      });
    });
  }
  function showResultFilesModal(files, title) {
    if (!files || !files.length) return;
    modal(title || "指令结果文件", resultFilesHTML(files),
      [{ label: "关闭", primary: true }]);
    wireResultFiles($("#modal-body"), files);
  }

  /* ===== Plugin tools visual UIs: speedtest / ssh / sub / sunremove =====
     Actions run the real plugin commands via /tools/run (owner only,
     same semantics as chat); structured status comes from /tools/*. */
  function toolResultBox(form) {
    return form.querySelector("[data-tool-result]");
  }
  function toolShowResult(form, text, files) {
    const box = toolResultBox(form);
    if (box) {
      box.classList.remove("hidden");
      box.textContent = maskSecretsInText(text || "已执行，无输出");
    }
    const holder = form.querySelector("[data-tool-files]");
    if (holder) {
      holder.innerHTML = resultFilesHTML(files);
      wireResultFiles(holder, files);
    }
    if (files && files.length) showResultFilesModal(files);
  }
  async function toolRun(form, btn, command, args, opts) {
    const o = opts || {};
    if (o.confirmText && !(await confirmSheet(o.confirmText))) return null;
    const done = setBtnLoading(btn, o.loading || "执行中…");
    try {
      const out = await post("/tools/run", {
        command, args: args || "", confirm: !!o.confirmText,
      });
      toolShowResult(form, out.result, out.files);
      toast("✅ 已执行");
      if (o.after) await o.after(out);
      return out;
    } catch (e) {
      toolShowResult(form, "❌ " + e.message);
      toast("❌ " + e.message, 5000);
      return null;
    } finally { done(); }
  }
  function toolStat(label, value) {
    return `<div class="tool-stat"><div class="tool-stat-label">${escape(label)}</div><div class="tool-stat-value">${escape(String(value ?? "-"))}</div></div>`;
  }
  function toolSection(title, inner) {
    return `<div class="card tool-card"><div class="card-title">${escape(title)}</div>${inner}</div>`;
  }
  const TOOL_RESULT = `<pre class="tool-result hidden" data-tool-result></pre><div data-tool-files></div>`;

  /* Status list rows: label + current value on the left, a run button or
     switch on the right — one row per status/function, no button piles. */
  function tRow(label, sub, ctl) {
    return `<div class="trow"><div class="trow-main"><div class="trow-label">${escape(label)}</div>${sub ? `<div class="trow-sub">${sub}</div>` : ""}</div><div class="trow-ctl">${ctl || ""}</div></div>`;
  }
  function tVal(attr, text) {
    return `<span class="trow-val" ${attr}>${escape(text || "读取中…")}</span>`;
  }
  function tRunBtn(attr, label, cls) {
    return `<button type="button" class="btn ${cls || "tonal sm"}" ${attr}>${escape(label || "运行")}</button>`;
  }
  function tSwitch(attr) {
    return `<input type="checkbox" ${attr} disabled />`;
  }
  const yesNo = (v) => v === "yes" ? "开启" : v === "no" ? "关闭" : (v || "-");

  /* ---- speedtest ---- */
  function renderSpeedtestEditor(values) {
    const v = values || {};
    return `
    ${toolSection("状态", `<div class="trows">
      ${tRow("内置 CLI", "", tVal("data-st-cli"))}
      ${tRow("系统 CLI", "", tVal("data-st-syscli"))}
      ${tRow("下载", "", tVal("data-st-down", "-"))}
      ${tRow("上传", "", tVal("data-st-up", "-"))}
      ${tRow("延迟", "", tVal("data-st-ping", "-"))}
    </div>`)}
    ${toolSection("测速", `<div class="trows">
      ${tRow("服务器 ID", "留空自动多候选实测取最优", `<input type="number" class="trow-input" data-st-server inputmode="numeric" placeholder="自动" />`)}
      ${tRow("使用系统 speedtest", "--system", `<input type="checkbox" data-st-system />`)}
      ${tRow("开始测速", "", tRunBtn("data-st-run", "运行", "filled sm"))}
      ${tRow("最佳服务器", "查找延迟最低的服务器", tRunBtn("data-st-best"))}
      ${tRow("服务器列表", "", tRunBtn("data-st-list"))}
      ${tRow("测试指定服务器", "用上方服务器 ID", tRunBtn("data-st-test"))}
      ${tRow("网络检查", "", tRunBtn("data-st-check"))}
      ${tRow("查看配置", "", tRunBtn("data-st-config"))}
    </div>`)}
    ${toolSection("默认与展示", `<div class="trows">
      ${tRow("默认服务器 ID", "留空自动", `<input type="number" class="trow-input" data-st-default inputmode="numeric" value="${escape(String(v.default_server_id ?? ""))}" />${tRunBtn("data-st-set", "设为默认")}${tRunBtn("data-st-clear", "清除")}`)}
      ${tRow("候选实测次数", "自动模式 1-5 次，改完即生效", `<input type="number" class="trow-input" data-st-attempts min="1" max="5" value="${escape(String(v.attempts ?? 3))}" />`)}
      ${tRow("首选消息类型", "改完即生效", pickerFieldHTML({
          title: "首选消息类型", value: v.preferred_type || "photo", className: "trow-picker",
          inputAttrs: "data-st-type",
          options: [["photo", "图片"], ["sticker", "贴纸"], ["file", "文件"], ["txt", "文本"]]
            .map(([value, label]) => ({ value, label })),
        }))}
    </div>`)}
    ${toolSection("维护", `<div class="trows">
      ${tRow("诊断 CLI", "", tRunBtn("data-st-diagnose"))}
      ${tRow("自动修复", "修复 speedtest 安装问题", tRunBtn("data-st-fix"))}
      ${tRow("更新 CLI", "", tRunBtn("data-st-update"))}
    </div>`)}
    ${TOOL_RESULT}`;
  }
  function wireSpeedtestEditor(id, form) {
    const q = (s) => form.querySelector(s);
    const serverArgs = () => {
      const sid = q("[data-st-server]").value.trim();
      const sys = q("[data-st-system]").checked ? "--system " : "";
      return (sys + sid).trim();
    };
    get("/tools/speedtest/status").then((s) => {
      q("[data-st-cli]").textContent = s.cliInstalled ? (s.cliVersion || "已安装") : "未安装";
      q("[data-st-syscli]").textContent = s.systemCli || "无";
    }).catch((e) => { q("[data-st-cli]").textContent = "❌ " + e.message; });
    q("[data-st-run]").onclick = async (ev) => {
      const out = await toolRun(form, ev.currentTarget, "speedtest", serverArgs(), { loading: "测速中…" });
      if (out) {
        const t = out.result || "";
        const down = t.match(/下载[^0-9]*([\d.]+)\s*Mbps/i) || t.match(/Download[^0-9]*([\d.]+)/i);
        const up = t.match(/上传[^0-9]*([\d.]+)\s*Mbps/i) || t.match(/Upload[^0-9]*([\d.]+)/i);
        const ping = t.match(/(?:延迟|Ping)[^0-9]*([\d.]+)\s*ms/i);
        q("[data-st-down]").textContent = down ? down[1] + " Mbps" : "-";
        q("[data-st-up]").textContent = up ? up[1] + " Mbps" : "-";
        q("[data-st-ping]").textContent = ping ? ping[1] + " ms" : "-";
      }
    };
    q("[data-st-best]").onclick = (ev) => toolRun(form, ev.currentTarget, "speedtest", "best", { loading: "查找中…" });
    q("[data-st-list]").onclick = (ev) => toolRun(form, ev.currentTarget, "speedtest", "list", { loading: "读取中…" });
    q("[data-st-test]").onclick = (ev) => {
      const sid = q("[data-st-server]").value.trim();
      toolRun(form, ev.currentTarget, "speedtest", ("test " + sid).trim(), { loading: "测试中…" });
    };
    q("[data-st-check]").onclick = (ev) => toolRun(form, ev.currentTarget, "speedtest", "check", { loading: "检查中…" });
    q("[data-st-config]").onclick = (ev) => toolRun(form, ev.currentTarget, "speedtest", "config", { loading: "读取中…" });
    q("[data-st-set]").onclick = (ev) => {
      const sid = q("[data-st-default]").value.trim();
      if (!sid) { toast("先填默认服务器 ID"); return; }
      toolRun(form, ev.currentTarget, "speedtest", "set " + sid);
    };
    q("[data-st-clear]").onclick = (ev) => {
      q("[data-st-default]").value = "";
      toolRun(form, ev.currentTarget, "speedtest", "clear");
    };
    q("[data-st-attempts]").onchange = (ev) =>
      hotSave(id, { attempts: Number(ev.target.value) }, ev.target, "候选次数");
    q("[data-st-type]").onchange = (ev) =>
      hotSave(id, { preferred_type: ev.target.value }, ev.target, "消息类型");
    q("[data-st-diagnose]").onclick = (ev) => toolRun(form, ev.currentTarget, "speedtest", "diagnose", { loading: "诊断中…" });
    q("[data-st-fix]").onclick = (ev) => toolRun(form, ev.currentTarget, "speedtest", "fix",
      { loading: "修复中…", confirmText: "自动修复 speedtest 安装问题？" });
    q("[data-st-update]").onclick = (ev) => toolRun(form, ev.currentTarget, "speedtest", "update",
      { loading: "更新中…", confirmText: "更新 Speedtest CLI？" });
  }

  /* ---- ssh ---- */
  function renderSshEditor() {
    return `
    ${toolSection("SSH 状态", `<div class="trows">
      ${tRow("服务", tVal("data-ssh-service"), tRunBtn("data-ssh-restart", "重启"))}
      ${tRow("端口", tVal("data-ssh-port-val"), `<input type="number" class="trow-input" data-ssh-port inputmode="numeric" placeholder="新端口" />${tRunBtn("data-ssh-port-btn", "修改")}`)}
      ${tRow("密码登录", tVal("data-ssh-pwauth-val"), tSwitch("data-ssh-pwauth"))}
      ${tRow("密钥登录", tVal("data-ssh-keyauth-val"), tSwitch("data-ssh-keyauth"))}
      ${tRow("root 登录", tVal("data-ssh-root-val"), `<div class="tseg" data-ssh-root-seg>
        <button type="button" data-root-mode="on">允许</button>
        <button type="button" data-root-mode="keyonly">仅密钥</button>
        <button type="button" data-root-mode="off">禁止</button></div>`)}
      ${tRow("root 密码", "不经过 Telegram 消息", `<input type="password" class="trow-input" data-ssh-passwd autocomplete="new-password" placeholder="至少 8 位" />${tRunBtn("data-ssh-passwd-btn", "修改", "filled sm")}`)}
      ${tRow("fail2ban 封禁", tVal("data-ssh-banned"), tRunBtn("data-ssh-refresh", "刷新"))}
      ${tRow("详细配置", "info", tRunBtn("data-ssh-info"))}
    </div>`)}
    ${toolSection("授权密钥", `
      <div data-ssh-keys><div class="tool-note">读取中…</div></div>
      <div class="trows">
      ${tRow("查看授权密钥", "", tRunBtn("data-ssh-cmd=\"keys\""))}
      ${tRow("导出密钥包", "发送到收藏夹，面板不显示私钥", tRunBtn("data-ssh-cmd=\"keys export\""))}
      ${tRow("生成新密钥", "追加到现有密钥", tRunBtn("data-ssh-gen"))}
      ${tRow("生成并替换", "旧密钥立即失效", tRunBtn("data-ssh-gen-replace"))}
      ${tRow("清空全部密钥", "之后只能密码或控制台登录", tRunBtn("data-ssh-keys-clear", "运行", "tonal sm btn-danger-text"))}
      </div>`)}
    ${toolSection("防火墙端口", `<div class="trows">
      ${tRow("端口", "开放或关闭防火墙端口", `<input type="number" class="trow-input" data-ssh-fwport inputmode="numeric" placeholder="如 8443" />${tRunBtn("data-ssh-open", "开放")}${tRunBtn("data-ssh-close", "关闭")}`)}
    </div>`)}
    ${TOOL_RESULT}`;
  }
  function wireSshEditor(id, form) {
    const q = (s) => form.querySelector(s);
    const refresh = async () => {
      try {
        const s = await get("/tools/ssh/status");
        q("[data-ssh-service]").textContent = s.service || "-";
        q("[data-ssh-port-val]").textContent = s.port || "-";
        q("[data-ssh-pwauth-val]").textContent = yesNo(s.passwordAuth);
        q("[data-ssh-keyauth-val]").textContent = yesNo(s.pubkeyAuth);
        const rootMode = s.permitRootLogin === "yes" ? "on"
          : s.permitRootLogin === "no" ? "off" : "keyonly";
        q("[data-ssh-root-val]").textContent =
          rootMode === "on" ? "允许" : rootMode === "off" ? "禁止" : "仅密钥";
        q("[data-ssh-banned]").textContent = (s.bannedCount ?? "-") + " 个 IP";
        const pw = q("[data-ssh-pwauth]"), key = q("[data-ssh-keyauth]");
        pw.checked = s.passwordAuth === "yes"; pw.disabled = false;
        key.checked = s.pubkeyAuth === "yes"; key.disabled = false;
        form.querySelectorAll("[data-root-mode]").forEach((b) =>
          b.classList.toggle("on", b.dataset.rootMode === rootMode));
        q("[data-ssh-keys]").innerHTML = (s.keys || []).length
          ? `<div class="tool-list">${s.keys.map((k) =>
              `<div class="tool-row"><span>${escape(k.type)}</span><span class="tool-row-sub">${escape(k.comment || "")} ${escape(k.fingerprint || "")}</span></div>`).join("")}</div>`
          : `<div class="tool-note">无授权密钥</div>`;
      } catch (e) {
        q("[data-ssh-service]").textContent = "❌ " + e.message;
      }
    };
    refresh();
    q("[data-ssh-refresh]").onclick = async (ev) => {
      const done = setBtnLoading(ev.currentTarget, "刷新中…");
      await refresh(); done(); toast("✅ 已刷新");
    };
    q("[data-ssh-info]").onclick = (ev) => toolRun(form, ev.currentTarget, "ssh", "info", { loading: "读取中…" });
    q("[data-ssh-restart]").onclick = (ev) => toolRun(form, ev.currentTarget, "ssh", "restart",
      { loading: "重启中…", confirmText: "重启 SSH 服务？现有连接可能断开。", after: refresh });
    const wireSwitch = (sel, cmd, label) => {
      const el = q(sel);
      el.onchange = async () => {
        const on = el.checked;
        if (!on && !(await confirmSheet(`关闭${label}？`))) { el.checked = true; return; }
        el.disabled = true;
        const out = await toolRun(form, el, "ssh", `${cmd} ${on ? "on" : "off"}`, { after: refresh });
        if (!out) el.checked = !on;
        el.disabled = false;
      };
    };
    wireSwitch("[data-ssh-pwauth]", "pwauth", "密码登录");
    wireSwitch("[data-ssh-keyauth]", "keyauth", "密钥登录");
    form.querySelectorAll("[data-root-mode]").forEach((btn) => {
      btn.onclick = () => {
        if (btn.classList.contains("on")) return;
        const label = btn.textContent;
        toolRun(form, btn, "ssh", "rootlogin " + btn.dataset.rootMode,
          { confirmText: `root 登录改为「${label}」？`, after: refresh });
      };
    });
    form.querySelectorAll("[data-ssh-cmd]").forEach((btn) => {
      btn.onclick = () => toolRun(form, btn, "ssh", btn.dataset.sshCmd, { after: refresh });
    });
    q("[data-ssh-passwd-btn]").onclick = async (ev) => {
      const input = q("[data-ssh-passwd]");
      const pw = input.value;
      if (pw.length < 8) { toast("密码至少 8 位"); return; }
      if (!(await confirmSheet("修改 root 密码？"))) return;
      const done = setBtnLoading(ev.currentTarget, "修改中…");
      try {
        await post("/tools/ssh/passwd", { password: pw });
        input.value = "";
        toolShowResult(form, "✅ root 密码已修改");
        toast("✅ 密码已修改");
      } catch (e) {
        toolShowResult(form, "❌ " + e.message);
        toast("❌ " + e.message, 5000);
      } finally { done(); }
    };
    q("[data-ssh-port-btn]").onclick = (ev) => {
      const port = q("[data-ssh-port]").value.trim();
      if (!port) { toast("先填端口号"); return; }
      toolRun(form, ev.currentTarget, "ssh", "port " + port,
        { confirmText: `SSH 端口改为 ${port}？改错可能登不上服务器。`, after: refresh });
    };
    q("[data-ssh-gen]").onclick = (ev) => toolRun(form, ev.currentTarget, "ssh", "gen",
      { loading: "生成中…", confirmText: "生成新密钥并追加？密钥包发到收藏夹。", after: refresh });
    q("[data-ssh-gen-replace]").onclick = (ev) => toolRun(form, ev.currentTarget, "ssh", "gen replace confirm",
      { loading: "生成中…", confirmText: "替换全部旧密钥？旧密钥立即失效。", after: refresh });
    q("[data-ssh-keys-clear]").onclick = (ev) => toolRun(form, ev.currentTarget, "ssh", "keys clear confirm",
      { confirmText: "清空全部授权密钥？之后只能用密码或控制台登录。", after: refresh });
    q("[data-ssh-open]").onclick = (ev) => {
      const port = q("[data-ssh-fwport]").value.trim();
      if (!port) { toast("先填端口号"); return; }
      toolRun(form, ev.currentTarget, "ssh", "open " + port);
    };
    q("[data-ssh-close]").onclick = (ev) => {
      const port = q("[data-ssh-fwport]").value.trim();
      if (!port) { toast("先填端口号"); return; }
      toolRun(form, ev.currentTarget, "ssh", "close " + port,
        { confirmText: `关闭防火墙端口 ${port}？` });
    };
  }

  /* ---- sub ---- */
  function renderSubEditor() {
    return `
    ${toolSection("Sub-Store 状态", `<div class="trows">
      ${tRow("运行模式", tVal("data-sub-mode"), tRunBtn("data-sub-refresh", "刷新"))}
      ${tRow("版本", "", tVal("data-sub-version"))}
      ${tRow("前端 3001", "", tVal("data-sub-front"))}
      ${tRow("后端 3000", "", tVal("data-sub-back"))}
      ${tRow("数据大小", "", tVal("data-sub-size"))}
      ${tRow("定时更新", "每天凌晨 4 点", tSwitch("data-sub-auto-switch"))}
      ${tRow("综合信息", "info", tRunBtn("data-sub-info"))}
      ${tRow("今日日志", "导出到收藏夹", tRunBtn("data-sub-logs"))}
    </div>`)}
    ${toolSection("安装与更新", `<div class="trows">
      ${tRow("Node 版", "安装", tRunBtn("data-sub-node-up"))}
      ${tRow("Node 版更新", "", tRunBtn("data-sub-node-update"))}
      ${tRow("卸载 Node 版", "保留数据", tRunBtn("data-sub-node-clean"))}
      ${tRow("Docker 版", "安装，会停 Node 版", tRunBtn("data-sub-up"))}
      ${tRow("Docker 版更新", "", tRunBtn("data-sub-update"))}
      ${tRow("重装 Docker", "危险操作", tRunBtn("data-sub-fix-docker"))}
    </div>`)}
    ${toolSection("备份与恢复", `<div class="trows">
      ${tRow("备份", "备份到收藏夹", tRunBtn("data-sub-backup"))}
      ${tRow("恢复备份", ".tgz，校验后替换数据", `<input type="file" class="trow-file" data-sub-restore-file accept=".tgz,.tar.gz" />${tRunBtn("data-sub-restore", "运行", "filled sm")}`)}
      ${tRow("卸载并删除数据", "建议先备份", tRunBtn("data-sub-clean", "运行", "tonal sm btn-danger-text"))}
    </div>`)}
    ${TOOL_RESULT}`;
  }
  function wireSubEditor(id, form) {
    const q = (s) => form.querySelector(s);
    const refresh = async () => {
      try {
        const s = await get("/tools/sub/status");
        q("[data-sub-mode]").textContent = s.mode || "-";
        q("[data-sub-version]").textContent = s.version || "-";
        q("[data-sub-front]").textContent = s.frontend === 200 ? "正常" : (s.frontend || "无响应");
        q("[data-sub-back]").textContent = s.backend === 200 ? "正常" : (s.backend || "无响应");
        q("[data-sub-size]").textContent = s.dataSize || "-";
        const sw = q("[data-sub-auto-switch]");
        sw.checked = !!s.autoupdate; sw.disabled = false;
      } catch (e) {
        q("[data-sub-mode]").textContent = "❌ " + e.message;
      }
    };
    refresh();
    q("[data-sub-refresh]").onclick = async (ev) => {
      const done = setBtnLoading(ev.currentTarget, "刷新中…");
      await refresh(); done(); toast("✅ 已刷新");
    };
    const run = (sel, args, opts) => {
      q(sel).onclick = (ev) => toolRun(form, ev.currentTarget, "sub", args,
        { ...(opts || {}), after: refresh });
    };
    q("[data-sub-auto-switch]").onchange = async (ev) => {
      const el = ev.target, on = el.checked;
      el.disabled = true;
      const out = await toolRun(form, el, "sub", "autoupdate " + (on ? "on" : "off"), { after: refresh });
      if (!out) el.checked = !on;
      el.disabled = false;
    };
    run("[data-sub-info]", "info", { loading: "读取中…" });
    run("[data-sub-logs]", "logs", { loading: "导出中…" });
    run("[data-sub-node-up]", "node-up", { loading: "安装中…", confirmText: "安装 Node 版 Sub-Store？" });
    run("[data-sub-node-update]", "node-update", { loading: "更新中…", confirmText: "更新 Node 版 Sub-Store？" });
    run("[data-sub-node-clean]", "node-clean", { confirmText: "卸载 Node 版（保留数据）？" });
    run("[data-sub-up]", "up", { loading: "安装中…", confirmText: "安装 Docker 版 Sub-Store？会停 Node 版。" });
    run("[data-sub-update]", "update", { loading: "更新中…", confirmText: "更新 Docker 版 Sub-Store？" });
    run("[data-sub-fix-docker]", "fix-docker confirm", { loading: "重装中…", confirmText: "重装 Docker？危险操作。" });
    run("[data-sub-backup]", "backup", { loading: "备份中…" });
    run("[data-sub-clean]", "clean confirm", { confirmText: "卸载并删除 Sub-Store 全部数据？建议先备份。" });
    q("[data-sub-restore]").onclick = async (ev) => {
      const file = q("[data-sub-restore-file]").files?.[0];
      if (!file) { toast("先选备份文件"); return; }
      if (!(await confirmSheet("恢复备份并替换现有数据？"))) return;
      const done = setBtnLoading(ev.currentTarget, "恢复中…");
      try {
        const res = await fetch(API + "/tools/sub/restore", {
          method: "POST",
          headers: TOKEN ? { Authorization: "Bearer " + TOKEN } : {},
          body: file,
        });
        const data = await res.json().catch(() => null);
        if (!res.ok) throw new Error((data && data.error) || ("请求失败（" + res.status + "）"));
        toolShowResult(form, "✅ 已恢复");
        toast("✅ 已恢复");
        await refresh();
      } catch (e) {
        toolShowResult(form, "❌ " + e.message);
        toast("❌ " + e.message, 5000);
      } finally { done(); }
    };
  }

  /* ---- sunremove ---- */
  function renderSunremoveEditor() {
    return `
    ${toolSection("解除封禁", `<div class="trows">
      ${tRow("群组 / 频道", "仅列有封禁管理权限的", `<span class="picker-field trow-picker trow-picker-wide"><input type="hidden" data-sun-group value="" /><button type="button" class="picker-btn" data-sun-group-btn disabled><span class="picker-btn-label">读取中…</span><span class="material-icons-round picker-btn-chevron">unfold_more</span></button></span>`)}
      ${tRow("刷新群组", "", tRunBtn("data-sun-refresh"))}
      ${tRow("待解除人数", tVal("data-sun-count", "未预览"), tRunBtn("data-sun-preview", "预览名单"))}
      ${tRow("一键解除", "解除被你踢掉的用户", `<button type="button" class="btn filled sm" data-sun-run disabled>运行</button>`)}
    </div>
    <div data-sun-list></div>`)}
    ${TOOL_RESULT}`;
  }
  function wireSunremoveEditor(id, form) {
    const q = (s) => form.querySelector(s);
    let previewCount = null;
    let sunGroups = [];
    // NOTE: ev.currentTarget is null after any await (event dispatch has
    // ended) — always capture the button element synchronously first.
    // Elements are also re-queried after awaits: a hot-update reload or
    // editor re-render may have replaced the DOM meanwhile.
    const setRunDisabled = (v) => { const b = q("[data-sun-run]"); if (b) b.disabled = v; };
    const loadGroups = async () => {
      try {
        const data = await get("/tools/sunremove/groups");
        sunGroups = data.items || [];
        const input = q("[data-sun-group]");
        const btn = q("[data-sun-group-btn]");
        const label = btn?.querySelector(".picker-btn-label");
        if (!input || !btn) return;
        btn.disabled = !sunGroups.length;
        if (!sunGroups.length) {
          input.value = "";
          if (label) label.textContent = "无有管理权限的群组";
          previewCount = null;
          setRunDisabled(true);
          return;
        }
        const cur = sunGroups.find((g) => String(g.id) === input.value);
        if (!cur) {
          input.value = String(sunGroups[0].id);
          if (label) label.textContent = sunGroups[0].title;
          input.dispatchEvent(new Event("change", { bubbles: true }));
        } else if (label) {
          label.textContent = cur.title;
        }
      } catch (e) {
        const btn = q("[data-sun-group-btn]");
        const label = btn?.querySelector(".picker-btn-label");
        if (btn) btn.disabled = true;
        if (label) label.textContent = "❌ " + e.message;
        throw e;
      }
    };
    const groupBtn = q("[data-sun-group-btn]");
    if (groupBtn) groupBtn.onclick = () => {
      const input = q("[data-sun-group]");
      if (!input) return;
      openPickerSheet("选择群组 / 频道", sunGroups.map((g) => ({
        value: String(g.id), label: g.title,
        sub: `${g.kind}${g.members != null ? " · " + g.members + "人" : ""} · ${g.id}`,
        badge: g.creator ? "创建者" : "管理员",
      })), input.value, (picked) => {
        const inp = q("[data-sun-group]");
        const lbl = q("[data-sun-group-btn] .picker-btn-label");
        if (!inp) return;
        inp.value = picked.value;
        if (lbl) lbl.textContent = picked.label;
        inp.dispatchEvent(new Event("change", { bubbles: true }));
      }, { hint: "仅列你有封禁管理权限的群组 / 频道", searchPlaceholder: "搜索群组 / 频道" });
    };
    loadGroups().catch(() => {});
    const refreshBtn = q("[data-sun-refresh]");
    if (refreshBtn) refreshBtn.onclick = async (ev) => {
      const btn = ev.currentTarget;
      const done = setBtnLoading(btn, "刷新中…");
      try {
        await loadGroups();
        toast("✅ 已刷新");
      } catch (e) {
        toast("❌ " + e.message, 5000);
      } finally { done(); }
    };
    const groupInput = q("[data-sun-group]");
    if (groupInput) groupInput.onchange = () => {
      previewCount = null;
      setRunDisabled(true);
      const count = q("[data-sun-count]");
      if (count) count.textContent = "未预览";
      const list = q("[data-sun-list]");
      if (list) list.innerHTML = "";
    };
    const previewBtn = q("[data-sun-preview]");
    if (previewBtn) previewBtn.onclick = async (ev) => {
      const btn = ev.currentTarget;
      const chatId = q("[data-sun-group]")?.value;
      if (!chatId) { toast("先选群组"); return; }
      const done = setBtnLoading(btn, "预览中…");
      try {
        const data = await get("/tools/sunremove/preview?chatId=" + encodeURIComponent(chatId));
        previewCount = data.count;
        const count = q("[data-sun-count]");
        if (count) count.textContent = data.count + " 人" + (data.truncated ? "（仅显示前 200）" : "");
        const list = q("[data-sun-list]");
        if (list) list.innerHTML = data.count
          ? `<div class="tool-list">${data.items.map((u) =>
              `<div class="tool-row"><span>${escape(u.name || u.id)}</span><span class="tool-row-sub">${u.username ? "@" + escape(u.username) + " " : ""}${escape(u.id)}</span></div>`).join("")}</div>`
          : `<div class="tool-note">没有被你踢掉的用户</div>`;
        setRunDisabled(!data.count);
        toast(data.count ? `待解除 ${data.count} 人` : "名单为空");
      } catch (e) {
        toolShowResult(form, "❌ " + e.message);
        toast("❌ " + e.message, 5000);
      } finally { done(); }
    };
    const runBtn = q("[data-sun-run]");
    if (runBtn) runBtn.onclick = async (ev) => {
      const btn = ev.currentTarget;
      const chatId = q("[data-sun-group]")?.value;
      if (!chatId || !previewCount) return;
      if (!(await confirmSheet(`解除 ${previewCount} 个被你踢掉的用户？`, { danger: false }))) return;
      const done = setBtnLoading(btn, "解除中…");
      try {
        const data = await post("/tools/sunremove/run", { chatId });
        toolShowResult(form, `搞定，解除了 ${data.count} 个${data.failed ? `，失败 ${data.failed} 个` : ""}`);
        toast("✅ 已解除 " + data.count + " 个");
        previewCount = null;
        const count = q("[data-sun-count]");
        if (count) count.textContent = "0 人";
        const list = q("[data-sun-list]");
        if (list) list.innerHTML = "";
        // done() in finally re-enables the button; disable after it.
        setTimeout(() => setRunDisabled(true), 0);
      } catch (e) {
        toolShowResult(form, "❌ " + e.message);
        toast("❌ " + e.message, 5000);
      } finally { done(); }
    };
  }

  /* ===== 工作台队列页 ===== */
  function renderWorkbenchEditor(values) {
    const tasks = Array.isArray(values.workbench_tasks) ? values.workbench_tasks : [];
    const active = tasks.filter((t) => ["queued", "running", "paused"].includes(t.status));
    const done = tasks.filter((t) => !["queued", "running", "paused"].includes(t.status)).slice(0, 20);
    const row = (t) => {
      const btns = [];
      if (t.status === "queued" || t.status === "running")
        btns.push(`<button type="button" class="btn tonal sm" data-wb-action="pause" data-wb-id="${escape(t.id)}">暂停</button>`);
      if (t.status === "paused" || t.status === "failed")
        btns.push(`<button type="button" class="btn tonal sm" data-wb-action="retry" data-wb-id="${escape(t.id)}">重试</button>`);
      if (["queued", "running", "paused"].includes(t.status))
        btns.push(`<button type="button" class="btn tonal sm" data-wb-action="cancel" data-wb-id="${escape(t.id)}">取消</button>`);
      if (t.status !== "running")
        btns.push(`<button type="button" class="btn text sm btn-danger-text" data-wb-action="delete" data-wb-id="${escape(t.id)}">删除</button>`);
      return `<div class="shift-backup-task">
        <div class="shift-backup-main">
          <div class="shift-backup-title">[${escape(t.bucket)}] ${escape(t.label)}</div>
          <div class="shift-backup-sub">${t.lane === "long" ? "长任务道" : t.lane === "inbox" ? "收件箱道" : "交互道"} · 状态 ${escape(t.status)} · 优先级 ${t.effectivePriority}${t.nextRunAt ? " · NextRun " + escape(new Date(t.nextRunAt).toLocaleString("zh-CN", { hour12: false })) : ""}${t.needsHuman ? " · 连续失败熔断，需人工处理" : ""}</div>
          <div class="shift-backup-sub">${escape(t.id)}${t.error ? " · " + escape(t.error) : ""}${t.result ? " · " + escape(t.result) : ""}</div>
        </div>
        <div class="shift-backup-btns">${btns.join("")}</div>
      </div>`;
    };
    return `<div class="shift-editor" id="workbench-editor">
      <div class="card shift-card">
        <div class="card-title">工作台队列${values.workbench_flood_wait ? ` · 限流等待 ${values.workbench_flood_wait} 秒` : ""}</div>
        <div class="shift-backup-tasks">${active.length ? active.map(row).join("") : ""}</div>
        <button type="button" class="btn tonal shift-wide" id="wb-refresh">刷新队列</button>
        <div class="hint">交互指令与长任务（shift 定向备份）双道串行；Pending 按优先级+aging 排序，Waiting 按 NextRun 到点执行，连续失败 3 次熔断暂停</div>
      </div>
      ${done.length ? `<div class="card shift-card"><div class="card-title">最近结果</div>
        <div class="shift-backup-tasks">${done.map(row).join("")}</div></div>` : ""}
    </div>`;
  }
  function wireWorkbenchEditor(id, form) {
    const root = form.querySelector("#workbench-editor");
    if (!root) return;
    root.addEventListener("click", async (e) => {
      if (e.target.closest("#wb-refresh")) {
        const btn = e.target.closest("#wb-refresh");
        const done = setBtnLoading(btn, "刷新中…");
        try { await loadSettingsDetail(id); } finally { done(); }
        return;
      }
      const btn = e.target.closest("[data-wb-action]");
      if (!btn) return;
      const labels = { pause: "已暂停", retry: "已重新排队", cancel: "已取消", delete: "已删除" };
      const done = setBtnLoading(btn, "处理中…");
      try {
        const ok = await hotSave(id, {
          workbench_action: btn.dataset.wbAction + ":" + btn.dataset.wbId,
        }, btn, labels[btn.dataset.wbAction] || "已处理");
        if (ok) await loadSettingsDetail(id);
      } finally { done(); }
    });
  }

  /* ===== shift 转发方案编辑器 =====
     添加方案：源 + 目标 + 转发类型 + 处理方案，点「添加方案」一次提交保存。
     方案列表：点卡片展开详情，在展开区修改设置后点「保存修改」。 */
  const SHIFT_TYPES = [
    ["all", "全部"], ["text", "文本"], ["photo", "图片"], ["document", "文件"],
    ["video", "视频"], ["sticker", "贴纸"], ["animation", "动图"],
    ["voice", "语音"], ["audio", "音频"],
  ];
  function shiftTypeChips(selected) {
    const sel = new Set(selected && selected.length ? selected : ["all"]);
    return `<div class="shift-chips" data-shift-types>${SHIFT_TYPES.map(([v, label]) =>
      `<button type="button" class="shift-chip${sel.has(v) ? " on" : ""}" data-shift-type="${v}">${label}</button>`).join("")}</div>`;
  }
  function shiftSwitch(name, label, on) {
    return `<div class="switch shift-switch"><span>${escape(label)}</span><input type="checkbox" data-shift-field="${name}" ${on ? "checked" : ""} /></div>`;
  }
  function shiftSelect(name, label, value, options) {
    return `<div class="field-group"><label>${label}</label>${pickerFieldHTML({
      title: label, value: String(value || options[0][0]),
      inputAttrs: `data-shift-field="${name}"`,
      options: options.map(([v, l]) => ({ value: v, label: l })),
    })}</div>`;
  }
  function shiftPlanForm(prefix, plan) {
    const p = plan || {};
    const opts = p.options || [];
    const types = opts.filter((o) => SHIFT_TYPES.some(([v]) => v === o));
    const topic = (opts.find((o) => String(o).startsWith("replyTo:")) || "").slice(8);
    return `
      ${prefix === "new" ? `
      <div class="field-group"><label>源</label>
        <div class="shift-pick-row"><input type="text" data-shift-field="source" maxlength="500" placeholder="@频道用户名 / -100… ID / t.me 链接（含邀请链接）" /><button type="button" class="btn tonal sm shift-pick-btn" data-shift-pick="source">选择</button></div></div>
      <div class="field-group"><label>目标</label>
        <div class="shift-pick-row"><input type="text" data-shift-field="target" maxlength="500" placeholder="@群组用户名 / -100… ID / t.me 链接" /><button type="button" class="btn tonal sm shift-pick-btn" data-shift-pick="target">选择</button></div></div>` : `
      <div class="field-group"><label>目标</label>
        <div class="shift-pick-row"><input type="text" data-shift-field="target" maxlength="500" value="${escape(String(p.targetId ?? ""))}" placeholder="@群组用户名 / -100… ID / t.me 链接" /><button type="button" class="btn tonal sm shift-pick-btn" data-shift-pick="target">选择</button></div>
        <div class="hint">当前目标：${escape(p.targetLabel || "")}（ID ${escape(String(p.targetId ?? ""))}），改成新目标后点保存修改</div></div>
      ${shiftSwitch("paused", "暂停此方案", p.paused)}`}
      <div class="field-group"><label>转发类型</label>${shiftTypeChips(types)}
        <div class="hint">点选要转发的消息类型；选「全部」转发所有类型</div></div>
      <div class="field-group"><label>处理方案</label>
        ${shiftSwitch("silent", "静音转发（silent）", opts.includes("silent"))}
        ${shiftSwitch("handle_edited", "监听编辑（handle_edited）", opts.includes("handle_edited"))}
        ${shiftSwitch("whitelist", "白名单模式（仅转发匹配正则）", p.whitelistMode)}
      </div>
      <div class="field-group"><label>话题 ID（可选）</label>
        <input type="text" data-shift-field="topic" maxlength="20" inputmode="numeric" value="${escape(topic)}" placeholder="留空 = 不指定话题" /></div>
      <div class="field-group"><label>细致筛选（多条件同时满足才转发，默认不限）</label>
        ${shiftSelect("linkMode", "链接消息", p.linkMode, [["any", "不限"], ["only", "仅转发包含链接的消息"], ["exclude", "排除包含链接的消息"]])}
        ${shiftSelect("senderKind", "发送者类型", p.senderKind, [["any", "不限"], ["human", "仅人类用户"], ["bot", "仅机器人"], ["channel", "仅频道发布"], ["self", "仅自己发的"]])}
        ${shiftSelect("senderMode", "发送者名单", p.senderMode, [["any", "不限"], ["include", "仅名单内"], ["exclude", "排除名单内"]])}
        <textarea data-shift-field="senderList" maxlength="10000" placeholder="发送者名单，每行一个：用户 ID 或 @用户名">${escape((p.senderList || []).join("\n"))}</textarea>
        ${shiftSelect("originMode", "消息来源", p.originMode, [["any", "不限"], ["original", "仅原创（非转发）"], ["forwarded", "仅转发来的"]])}
        <input type="text" data-shift-field="onlyExts" maxlength="500" value="${escape((p.onlyExts || []).join(" "))}" placeholder="仅转发这些文件后缀，如 apk zip（空格分隔，留空不限）" />
        <input type="text" data-shift-field="excludeExts" maxlength="500" value="${escape((p.excludeExts || []).join(" "))}" placeholder="排除这些文件后缀，如 exe bat（留空不限）" />
        <div class="shift-pick-row"><input type="number" data-shift-field="minSizeMB" min="0" step="0.1" value="${escape(String(p.minSizeMB || 0))}" placeholder="最小 MB" /><input type="number" data-shift-field="maxSizeMB" min="0" step="0.1" value="${escape(String(p.maxSizeMB || 0))}" placeholder="最大 MB（0=不限）" /></div>
        <div class="hint">文件大小/后缀条件只对文件类消息生效；设了大小范围时无文件消息不转发</div>
      </div>
      <div class="field-group"><label>自定义文件后缀（留空不改名）</label>
        <div class="shift-pick-row"><input type="text" data-shift-field="customExt" maxlength="20" value="${escape(p.customExt || "")}" placeholder="如 zip（不用加点）" />
        ${pickerFieldHTML({ title: "后缀模式", value: p.customExtMode === "append" ? "append" : "replace", className: "shift-ext-picker", inputAttrs: `data-shift-field="customExtMode"`, options: [{ value: "replace", label: "换后缀" }, { value: "append", label: "追加后缀" }] })}</div>
        <div class="hint">下载后以新文件名重传，只改文件名不转码；图片无文件名不改；相册会逐个发送</div>
      </div>
      <div class="field-group"><label>过滤词（黑名单，每行一个）</label>
        <textarea data-shift-field="filters" maxlength="10000" placeholder="包含任一关键词的消息不转发">${escape((p.filters || []).join("\n"))}</textarea></div>
      <div class="field-group"><label>白名单正则（每行一个）</label>
        <textarea data-shift-field="patterns" maxlength="10000" placeholder="白名单模式开启时，任一正则匹配才转发">${escape((p.whitelistPatterns || []).join("\n"))}</textarea></div>`;
  }
  function shiftCollectForm(root) {
    const get = (name) => root.querySelector(`[data-shift-field="${name}"]`);
    const types = [...root.querySelectorAll("[data-shift-type].on")].map((b) => b.dataset.shiftType);
    return {
      source: get("source")?.value.trim() || "",
      target: get("target")?.value.trim() || "",
      paused: !!get("paused")?.checked,
      silent: !!get("silent")?.checked,
      handleEdited: !!get("handle_edited")?.checked,
      whitelist: !!get("whitelist")?.checked,
      topic: get("topic")?.value.trim() || "",
      filters: get("filters")?.value || "",
      patterns: get("patterns")?.value || "",
      types,
      extras: {
        linkMode: get("linkMode")?.value || "any",
        senderKind: get("senderKind")?.value || "any",
        senderMode: get("senderMode")?.value || "any",
        senderList: (get("senderList")?.value || "").split(/\r?\n/).map((x) => x.trim()).filter(Boolean),
        originMode: get("originMode")?.value || "any",
        onlyExts: (get("onlyExts")?.value || "").split(/[\s,，]+/).filter(Boolean),
        excludeExts: (get("excludeExts")?.value || "").split(/[\s,，]+/).filter(Boolean),
        minSizeMB: Number(get("minSizeMB")?.value) || 0,
        maxSizeMB: Number(get("maxSizeMB")?.value) || 0,
        customExt: (get("customExt")?.value || "").trim().replace(/^\.+/, ""),
        customExtMode: get("customExtMode")?.value || "replace",
      },
    };
  }
  /* 可选实体列表：后端检测对话列表 + 发送权限，缓存 10 分钟；
     选择弹窗内刷新按钮强制重检。源列可读对话，目标只列有发送权限的。 */
  const shiftEntityState = { items: null, at: 0, truncated: false, loading: false };
  function shiftSeedEntities(values) {
    if (Array.isArray(values.dialog_entities)) {
      shiftEntityState.items = values.dialog_entities;
      shiftEntityState.at = Number(values.dialog_entities_at) || 0;
      shiftEntityState.truncated = !!values.dialog_entities_truncated;
    }
  }
  function openShiftPicker(id, mode, input) {
    const isTarget = mode === "target";
    modal(isTarget ? "选择目标" : "选择源", `
      <div class="shift-entity-tools">
        <input type="search" class="shift-entity-search" placeholder="搜索名称 / @用户名 / ID" />
        <button type="button" class="btn tonal shift-entity-refresh" aria-label="刷新检测"><span class="material-icons-round">refresh</span></button>
      </div>
      <div class="hint shift-entity-hint"></div>
      <div class="shift-entity-list"></div>`,
      [{ label: "取消", cancel: true }], null, { sheet: true });
    const body = $("#modal-body");
    const searchEl = body.querySelector(".shift-entity-search");
    const refreshBtn = body.querySelector(".shift-entity-refresh");
    const hintEl = body.querySelector(".shift-entity-hint");
    const listEl = body.querySelector(".shift-entity-list");
    const renderList = () => {
      const items = shiftEntityState.items || [];
      const q = searchEl.value.trim().toLowerCase();
      const filtered = items.filter((it) => {
        if (isTarget ? !it.canSend : !it.canRead) return false;
        if (!q) return true;
        return String(it.name || "").toLowerCase().includes(q) ||
          String(it.username || "").toLowerCase().includes(q.replace(/^@/, "")) ||
          String(it.id).includes(q);
      });
      const atText = shiftEntityState.at
        ? " · 检测于 " + new Date(shiftEntityState.at).toLocaleTimeString()
        : "";
      hintEl.textContent =
        (isTarget ? "只列有发送权限的对话" : "列出可读的对话") +
        ` · 共 ${filtered.length} 个` +
        (shiftEntityState.truncated ? "（对话过多，已达上限未全部列出）" : "") + atText;
      if (!filtered.length) {
        listEl.innerHTML = `<div class="empty">没有符合条件的对话，点右上刷新重新检测</div>`;
        return;
      }
      renderChunked(listEl, filtered, (it) => `
        <button type="button" class="shift-entity-row" data-shift-entity-id="${escape(String(it.id))}">
          <span class="shift-entity-main">
            <span class="shift-entity-name">${escape(it.name || String(it.id))}</span>
            <span class="shift-entity-sub">${escape(it.typeLabel || "")}${it.username ? " · @" + escape(it.username) : ""} · ${escape(String(it.id))}${it.archived ? " · 归档" : ""}${!isTarget && it.canSend ? " · 可发送" : ""}</span>
          </span>
        </button>`, { first: 30 });
    };
    const refreshEntities = async (manual) => {
      if (shiftEntityState.loading) return;
      shiftEntityState.loading = true;
      const done = setBtnLoading(refreshBtn, "检测中…");
      hintEl.textContent = "正在检测对话列表与发送权限…";
      if (!shiftEntityState.items) listEl.innerHTML = `<div class="empty">检测中…</div>`;
      try {
        const resp = await put("/settings/" + encodeURIComponent(id), { entities_refresh: true });
        shiftSeedEntities(resp.values || {});
        renderList();
        if (manual) toast(`检测完成：${(shiftEntityState.items || []).length} 个对话`, 1800);
      } catch (e) {
        toast("❌ " + e.message, 4000);
        if (shiftEntityState.items) renderList();
        else {
          hintEl.textContent = "检测失败，点右上刷新重试";
          listEl.innerHTML = `<div class="empty">暂无可选列表</div>`;
        }
      } finally {
        shiftEntityState.loading = false;
        done();
      }
    };
    let searchTimer;
    searchEl.addEventListener("input", () => {
      clearTimeout(searchTimer);
      searchTimer = setTimeout(renderList, 120);
    });
    refreshBtn.addEventListener("click", () => refreshEntities(true));
    listEl.addEventListener("click", (e) => {
      const row = e.target.closest("[data-shift-entity-id]");
      if (!row) return;
      const picked = (shiftEntityState.items || []).find(
        (it) => String(it.id) === row.dataset.shiftEntityId
      );
      input.value = row.dataset.shiftEntityId;
      closeModal();
      toast("已选择 " + (picked?.name || row.dataset.shiftEntityId), 1600);
    });
    if (!shiftEntityState.items || Date.now() - shiftEntityState.at > 10 * 60 * 1000) {
      refreshEntities(false);
    } else {
      renderList();
    }
  }
  function shiftBackupTasksHTML(tasks) {
    const list = Array.isArray(tasks) ? tasks : [];
    if (!list.length) return `<div class="empty">暂无定向备份任务</div>`;
    return list.map((t) => {
      const pct = t.total > 0 ? Math.round((t.processed / t.total) * 100) : 0;
      const btns = [];
      if (t.status === "running" || t.status === "queued")
        btns.push(`<button type="button" class="btn tonal sm" data-backup-action="pause" data-backup-id="${escape(t.id)}">暂停</button>`);
      if (t.status === "paused" || t.status === "failed")
        btns.push(`<button type="button" class="btn tonal sm" data-backup-action="resume" data-backup-id="${escape(t.id)}">继续</button>`);
      if (["queued", "running", "paused"].includes(t.status))
        btns.push(`<button type="button" class="btn tonal sm" data-backup-action="cancel" data-backup-id="${escape(t.id)}">取消</button>`);
      if ((t.failedIds || []).length && t.status !== "running")
        btns.push(`<button type="button" class="btn tonal sm" data-backup-action="retry" data-backup-id="${escape(t.id)}">重试失败项</button>`);
      if (t.status !== "running")
        btns.push(`<button type="button" class="btn text sm btn-danger-text" data-backup-action="delete" data-backup-id="${escape(t.id)}">删除</button>`);
      return `<div class="shift-backup-task">
        <div class="shift-backup-main">
          <div class="shift-backup-title">${escape(t.sourceLabel)} → ${escape(t.targetLabel)}</div>
          <div class="shift-backup-sub">${escape(t.statusLabel)} · ${pct}%（${t.processed}/${t.total || "?"}）· 失败 ${t.failed} · ${escape(t.typesLabel)} · 数量 ${escape(String(t.limit))}</div>
          <div class="shift-backup-sub">${escape(t.id)} · 游标 ${t.cursor ?? "-"}${t.error ? " · " + escape(t.error) : ""}</div>
          <div class="shift-backup-bar"><span style="width:${pct}%"></span></div>
        </div>
        <div class="shift-backup-btns">${btns.join("")}</div>
      </div>`;
    }).join("");
  }
  function renderShiftEditor(values) {
    shiftSeedEntities(values);
    const plans = Array.isArray(values.rules_detail) ? values.rules_detail : [];
    const planCards = plans.length ? plans.map((p, i) => `
      <div class="shift-plan" data-shift-plan="${escape(String(p.sourceId))}">
        <button type="button" class="shift-plan-head" data-shift-toggle>
          <span class="shift-plan-main">
            <span class="shift-plan-title">方案 ${i + 1}：${escape(p.sourceLabel)} → ${escape(p.targetLabel)}</span>
            <span class="shift-plan-sub">${escape(p.summary || "")}</span>
          </span>
          <span class="material-icons-round shift-chevron">expand_more</span>
        </button>
        <div class="shift-plan-body hidden">
          <div class="shift-detail">
            <div><span>源</span><b>${escape(p.sourceLabel)}（ID ${escape(String(p.sourceId))}）</b></div>
            <div><span>目标</span><b>${escape(p.targetLabel)}（ID ${escape(String(p.targetId))}）</b></div>
            <div><span>状态</span><b>${p.paused ? "已暂停" : "运行中"}</b></div>
            <div><span>选项</span><b>${escape((p.options || []).join(" ") || "all")}</b></div>
            <div><span>过滤</span><b>${p.whitelistMode ? `白名单 ${(p.whitelistPatterns || []).length} 个正则` : `黑名单 ${(p.filters || []).length} 个关键词`}</b></div>
            ${p.extrasSummary ? `<div><span>细致筛选</span><b>${escape(p.extrasSummary)}</b></div>` : ""}
            <div><span>创建</span><b>${escape(userListTime(p.created_at) || "—")}</b></div>
          </div>
          <div class="shift-edit-title">设置修改</div>
          <div data-shift-edit-form>${shiftPlanForm("edit", p)}</div>
          <button type="button" class="btn filled shift-wide" data-shift-save>保存修改</button>
          <button type="button" class="btn text btn-danger-text shift-wide" data-shift-delete>删除此方案</button>
        </div>
      </div>`).join("") : `<div class="empty">暂无转发方案，在上方填写后点「添加方案」</div>`;
    return `<div class="shift-editor" id="shift-editor">
      <div class="card shift-card">
        <div class="card-title">添加方案</div>
        <div data-shift-new-form>${shiftPlanForm("new", null)}</div>
        <button type="button" class="btn filled shift-wide" id="shift-add">添加方案</button>
        <div class="hint">源/目标可点「选择」从对话列表挑（目标只列有发送权限的）；同源已有方案时将覆盖为新方案；所有方案禁止循环转发</div>
      </div>
      <div class="info-section-title">方案列表（共 ${plans.length} 个，点开查看与修改）</div>
      <div class="shift-plans">${planCards}</div>
      <details class="card shift-card">
        <summary class="card-title">全局配置与统计</summary>
        ${shiftSwitch("cfg_auto_clean", "自动清理旧统计", values.cfg_auto_clean)}
        <div class="field-group"><label>统计保留天数</label>
          <input type="number" data-shift-field="cfg_retention_days" min="1" max="365" value="${escape(String(values.cfg_retention_days ?? 30))}" /></div>
        ${shiftSwitch("cfg_chain", "链式转发", values.cfg_chain)}
        <div class="field-group"><label>转发统计（只读）</label>
          <textarea readonly maxlength="20000">${escape(String(values.stats_overview || ""))}</textarea></div>
        <div class="field-group"><label>备份任务状态（只读）</label>
          <textarea readonly maxlength="20000">${escape(String(values.backups_overview || ""))}</textarea></div>
      </details>
      <details class="card shift-card" open>
        <summary class="card-title">定向备份</summary>
        <div class="field-group"><label>来源</label>
          <div class="shift-pick-row"><input type="text" data-shift-field="backup_source" maxlength="500" value="${escape(String(values.backup_source || ""))}" placeholder="@频道用户名 / -100… ID / t.me 链接，或点选择" /><button type="button" class="btn tonal sm shift-pick-btn" data-shift-pick="source">选择</button></div>
          <div class="hint">可从已加入的频道/群/用户中搜索点选，也可手动输入实体 ID / @用户名</div></div>
        <div class="field-group"><label>目标</label>
          <div class="shift-pick-row"><input type="text" data-shift-field="backup_target" maxlength="500" value="${escape(String(values.backup_target || ""))}" placeholder="@群组用户名 / -100… ID / me（收藏夹），或点选择" /><button type="button" class="btn tonal sm shift-pick-btn" data-shift-pick="target">选择</button></div>
          <div class="hint">收藏夹在选择列表中，也可直接填 me；来源与目标不能相同</div></div>
        <div class="field-group"><label>消息类型（多选）</label>
          ${shiftTypeChips(String(values.backup_types || "all").split(/\s+/).filter(Boolean))}
          <div class="hint">全部/文本/图片/视频/文件/音频/语音/贴纸/动图，点选切换</div></div>
        <div class="field-group"><label>数量</label>
          <input type="text" data-shift-field="backup_count" maxlength="20" inputmode="numeric" value="${escape(String(values.backup_count || "all"))}" placeholder="all（全部历史）或数字（最近 N 条符合类型的）" />
          <div class="hint">数字为最近 N 条符合类型的消息，all 为全部历史；一律按旧→新转发，队列串行、断点续传、限流自动等待</div></div>
        <button type="button" class="btn filled shift-wide" id="shift-backup-start">创建定向备份任务</button>
        <div class="field-group"><label>任务列表</label>
          <div class="shift-backup-tasks">${shiftBackupTasksHTML(values.backup_tasks)}</div>
          <button type="button" class="btn tonal shift-wide" id="shift-backup-refresh">刷新任务状态</button></div>
      </details>
      <details class="card shift-card">
        <summary class="card-title">导入 / 导出 / 清理</summary>
        <div class="field-group"><label>导出规则（Base64，只读）</label>
          <textarea readonly maxlength="200000">${escape(String(values.export_data || ""))}</textarea></div>
        <div class="field-group"><label>导入规则（Base64，覆盖全部）</label>
          <textarea data-shift-field="import_data" maxlength="200000" placeholder="粘贴导出的 Base64"></textarea></div>
        <button type="button" class="btn tonal shift-wide" id="shift-import">导入并覆盖全部方案</button>
        <button type="button" class="btn text shift-wide" id="shift-clean">清理损坏规则</button>
        <button type="button" class="btn text shift-wide" id="shift-migrate">迁移到 lowdb</button>
      </details>
    </div>`;
  }
  function wireShiftEditor(id, form) {
    const root = form.querySelector("#shift-editor");
    if (!root) return;
    const ruleKey = (sourceId, field) => `rule_${String(sourceId).replace("-", "m")}_${field}`;
    const busy = async (btn, label, patch, doneLabel) => {
      if (btn.disabled) return false;
      const done = setBtnLoading(btn, label);
      try {
        const ok = await hotSave(id, patch, btn, doneLabel);
        if (ok) await loadSettingsDetail(id);
        return ok;
      } finally { done(); }
    };
    root.addEventListener("click", async (e) => {
      const pickBtn = e.target.closest("[data-shift-pick]");
      if (pickBtn) {
        const input = pickBtn.closest(".field-group")?.querySelector("input[data-shift-field]");
        if (input) openShiftPicker(id, pickBtn.dataset.shiftPick, input);
        return;
      }
      const chip = e.target.closest("[data-shift-type]");
      if (chip) {
        const box = chip.closest("[data-shift-types]");
        if (chip.dataset.shiftType === "all") {
          box.querySelectorAll("[data-shift-type]").forEach((b) => b.classList.toggle("on", b === chip));
        } else {
          chip.classList.toggle("on");
          box.querySelector('[data-shift-type="all"]')?.classList.remove("on");
          if (!box.querySelector("[data-shift-type].on")) {
            box.querySelector('[data-shift-type="all"]')?.classList.add("on");
          }
        }
        return;
      }
      const toggle = e.target.closest("[data-shift-toggle]");
      if (toggle) {
        const plan = toggle.closest(".shift-plan");
        const body = plan.querySelector(".shift-plan-body");
        const open = body.classList.toggle("hidden") === false;
        plan.classList.toggle("open", open);
        return;
      }
      if (e.target.closest("#shift-add")) {
        const btn = e.target.closest("#shift-add");
        const v = shiftCollectForm(root.querySelector("[data-shift-new-form]"));
        if (!v.source || !v.target) { toast("请先填写源和目标"); return; }
        if (v.source === v.target) { toast("源和目标不能是同一个对话"); return; }
        if (v.topic && !/^\d+$/.test(v.topic)) { toast("话题 ID 必须是数字"); return; }
        await busy(btn, "保存中…", {
          new_source: v.source, new_target: v.target,
          new_silent: v.silent, new_handle_edited: v.handleEdited,
          new_types: v.types.join(" "), new_topic: v.topic,
          new_filters: v.filters, new_whitelist: v.whitelist,
          new_patterns: v.patterns, new_extras: JSON.stringify(v.extras), new_create: true,
        }, "方案已保存");
        return;
      }
      const saveBtn = e.target.closest("[data-shift-save]");
      if (saveBtn) {
        const plan = saveBtn.closest(".shift-plan");
        const sourceId = plan.dataset.shiftPlan;
        const v = shiftCollectForm(plan.querySelector("[data-shift-edit-form]"));
        if (!v.target) { toast("目标不能为空"); return; }
        if (v.target === String(sourceId)) { toast("目标不能是源自己（不能自己转自己）"); return; }
        if (v.topic && !/^\d+$/.test(v.topic)) { toast("话题 ID 必须是数字"); return; }
        const options = [...v.types];
        if (v.silent) options.push("silent");
        if (v.handleEdited) options.push("handle_edited");
        if (v.topic) options.push("replyTo:" + v.topic);
        await busy(saveBtn, "保存中…", {
          [ruleKey(sourceId, "target")]: v.target,
          [ruleKey(sourceId, "paused")]: v.paused,
          [ruleKey(sourceId, "options")]: options.join(" "),
          [ruleKey(sourceId, "filters")]: v.filters,
          [ruleKey(sourceId, "whitelist")]: v.whitelist,
          [ruleKey(sourceId, "patterns")]: v.patterns,
          [ruleKey(sourceId, "extras")]: JSON.stringify(v.extras),
        }, "方案修改已保存");
        return;
      }
      const delBtn = e.target.closest("[data-shift-delete]");
      if (delBtn) {
        const plan = delBtn.closest(".shift-plan");
        const sourceId = plan.dataset.shiftPlan;
        const title = plan.querySelector(".shift-plan-title")?.textContent || "此方案";
        modal("删除方案", `确定删除 <b>${escape(title)}</b>？删除后不再转发。`, [
          { label: "取消", primary: false },
          { label: "删除", primary: true, danger: true, action: async () => {
            await busy(delBtn, "删除中…", { [ruleKey(sourceId, "delete")]: true }, "方案已删除");
          } },
        ]);
        return;
      }
      const backupBtn = e.target.closest("[data-backup-action]");
      if (backupBtn) {
        const labels = { pause: "已暂停", resume: "已继续", cancel: "已取消", retry: "失败项已重新排队", delete: "已删除" };
        await busy(backupBtn, "处理中…", {
          backup_action: backupBtn.dataset.backupAction + ":" + backupBtn.dataset.backupId,
        }, labels[backupBtn.dataset.backupAction] || "已处理");
        return;
      }
      if (e.target.closest("#shift-backup-refresh")) {
        const btn = e.target.closest("#shift-backup-refresh");
        const done = setBtnLoading(btn, "刷新中…");
        try { await loadSettingsDetail(id); } finally { done(); }
        return;
      }
      const simple = [
        ["#shift-backup-start", "创建中…", () => {
          const card = root.querySelector("#shift-backup-start").closest(".shift-card");
          const types = [...card.querySelectorAll("[data-shift-type].on")].map((b) => b.dataset.shiftType);
          return {
            backup_source: root.querySelector('[data-shift-field="backup_source"]').value.trim(),
            backup_target: root.querySelector('[data-shift-field="backup_target"]').value.trim(),
            backup_types: (types.length ? types : ["all"]).join(" "),
            backup_count: root.querySelector('[data-shift-field="backup_count"]').value.trim() || "all",
            backup_start: true,
          };
        }, "定向备份任务已创建"],
        ["#shift-clean", "清理中…", () => ({ clean_broken: true }), "损坏规则已清理"],
        ["#shift-migrate", "迁移中…", () => ({ migrate_lowdb: true }), "已迁移到 lowdb"],
      ];
      for (const [sel, label, make, doneLabel] of simple) {
        const btn = e.target.closest(sel);
        if (btn) { await busy(btn, label, make(), doneLabel); return; }
      }
      const importBtn = e.target.closest("#shift-import");
      if (importBtn) {
        const data = root.querySelector('[data-shift-field="import_data"]').value.trim();
        if (!data) { toast("请先粘贴导入数据"); return; }
        modal("导入覆盖", "导入将覆盖现有全部方案，不可撤销。确定继续？", [
          { label: "取消", primary: false },
          { label: "导入覆盖", primary: true, danger: true, action: async () => {
            await busy(importBtn, "导入中…", { import_data: data, import_confirm: true }, "规则已导入");
          } },
        ]);
      }
    });
    // 全局配置热生效
    root.querySelectorAll('[data-shift-field^="cfg_"]').forEach((el) => {
      el.addEventListener("change", () => {
        const key = el.dataset.shiftField;
        const v = el.type === "checkbox" ? el.checked : Number(el.value) || 30;
        hotSave(id, { [key]: v }, el, "全局配置已生效");
      });
    });
  }

  function renderAliasEditor(values) {
    const entries = valueJsonObject(values.entries);
    const keys = Object.keys(entries);
    if (!keys.length) {
      return `<div class="alias-editor" id="alias-editor">
        <div class="hint">目标命令可点选已加载指令 <button type="button" class="btn sm tonal pick-alias-target">选择目标命令</button></div>
        <div class="alias-empty">暂无别名，添加一个</div>
        <div class="alias-entry">
          <input type="text" maxlength="64" placeholder="原命令" class="alias-from" />
          <span class="material-icons-round">arrow_forward</span>
          <input type="text" maxlength="64" placeholder="目标命令" class="alias-to" />
          <button class="btn sm filled add-alias-row">+</button>
        </div>
      </div>`;
    }
    let html = `<div class="alias-editor" id="alias-editor">
      <div class="hint">目标命令可点选已加载指令 <button type="button" class="btn sm tonal pick-alias-target">选择目标命令</button></div>`;
    keys.forEach((k) => {
      html += `<div class="alias-entry">
        <input type="text" maxlength="64" value="${escape(k)}" class="alias-from" />
        <span class="material-icons-round">arrow_forward</span>
        <input type="text" maxlength="64" value="${escape(entries[k])}" class="alias-to" />
        <button class="btn sm text remove-alias-row"><span class="material-icons-round">close</span></button>
      </div>`;
    });
    html += `<div class="alias-entry">
      <input type="text" maxlength="64" placeholder="原命令" class="alias-from" />
      <span class="material-icons-round">arrow_forward</span>
      <input type="text" maxlength="64" placeholder="目标命令" class="alias-to" />
      <button class="btn sm filled add-alias-row">+</button>
    </div>
    </div>`;
    return html;
  }

  function wireAliasEditor(id) {
    const container = $("#alias-editor");
    container.addEventListener("click", (e) => {
      const addBtn = e.target.closest(".add-alias-row");
      if (addBtn) {
        const entry = addBtn.closest(".alias-entry");
        const newEntry = entry.cloneNode(true);
        newEntry.querySelector(".alias-from").value = "";
        newEntry.querySelector(".alias-to").value = "";
        entry.after(newEntry);
        newEntry.querySelector(".alias-from").focus();
        return;
      }
      const rmBtn = e.target.closest(".remove-alias-row");
      if (rmBtn) {
        const entry = rmBtn.closest(".alias-entry");
        if (container.querySelectorAll(".alias-entry").length > 1) {
          entry.remove();
        }
        return;
      }
    });
    const applyAlias = () => {
      const entries = {};
      container.querySelectorAll(".alias-entry").forEach((row) => {
        const from = row.querySelector(".alias-from").value.trim().slice(0, 64);
        const to = row.querySelector(".alias-to").value.trim().slice(0, 64);
        if (from && to) entries[from] = to;
      });
      hotSave(id, { entries: JSON.stringify(entries) }, container, "命令别名已生效");
    };
    container.addEventListener("click", async (e) => {
      if (!e.target.closest(".pick-alias-target")) return;
      try {
        const data = await get("/plugins");
        const options = (data.items || []).flatMap((pl) =>
          (pl.commands || []).map((cmd) => ({ value: cmd, label: cmd, sub: pl.name })));
        openPickerSheet("选择目标命令", options, "", (picked) => {
          const rows = [...container.querySelectorAll(".alias-entry")];
          const row = rows.find((r) => !r.querySelector(".alias-to").value.trim()) || rows[rows.length - 1];
          if (row) { row.querySelector(".alias-to").value = picked.value; applyAlias(); }
        }, { emptyText: "暂无已加载指令" });
      } catch (err) { toast("❌ " + err.message, 4500); }
    });
    container.addEventListener("input", () => hotSaveDebounced(id + ":alias", applyAlias));
    container.addEventListener("click", (e) => {
      if (e.target.closest(".remove-alias-row")) setTimeout(applyAlias, 0);
    });
  }

  function renderPrefixEditor(values) {
    const prefixList = valueStringList(values.prefixes);
    const prefixes = prefixList.length ? prefixList : [".", "！"];
    let html = `<div class="prefix-editor" id="prefix-editor">`;
    html += `<div class="prefix-tags">`;
    prefixes.forEach((p) => {
      html += `<span class="prefix-tag"><span>${escape(p)}</span><span class="material-icons-round remove-prefix">close</span></span>`;
    });
    html += `</div>`;
    html += `<div class="prefix-input-row">
      <button type="button" class="btn sm tonal" id="pick-prefix-btn">选择常用</button>
      <input type="text" id="prefix-new-input" placeholder="或手动输入" maxlength="2" />
      <button class="btn sm filled" id="add-prefix-btn">添加</button>
    </div>`;
    html += `<div class="hint">至少保留一个前缀，最后一个不能删除；最多 10 个，每个 1~2 个字符</div>`;
    html += `</div>`;
    return html;
  }

  function wirePrefixEditor(id) {
    const container = $("#prefix-editor");
    const tagContainer = container.querySelector(".prefix-tags");

    const applyPrefixes = () => {
      const prefixes = [...tagContainer.querySelectorAll(".prefix-tag")].map((t) => t.querySelector("span").textContent).join(" ");
      if (!prefixes) { toast("至少保留一个前缀"); return; }
      hotSave(id, { prefixes }, container, "命令前缀已生效");
    };
    const syncPrefixLocks = () => {
      const tags = [...tagContainer.querySelectorAll(".prefix-tag")];
      tags.forEach((t) => t.classList.toggle("locked", tags.length <= 1));
    };
    syncPrefixLocks();
    // Remove prefix tag (the last one can never be removed)
    container.addEventListener("click", (e) => {
      const rm = e.target.closest(".remove-prefix");
      if (rm) {
        if (tagContainer.querySelectorAll(".prefix-tag").length <= 1) {
          toast("至少保留一个前缀，最后一个不能删除");
          try { tg?.HapticFeedback?.notificationOccurred("error"); } catch {}
          return;
        }
        rm.closest(".prefix-tag").remove();
        syncPrefixLocks();
        applyPrefixes();
      }
    });

    // Add prefix
    $("#add-prefix-btn").onclick = () => {
      const input = $("#prefix-new-input");
      const val = input.value.trim().slice(0, 2);
      if (!val || /\s/.test(val)) { toast("前缀不能包含空格"); return; }
      if (tagContainer.querySelectorAll(".prefix-tag").length >= 10) { toast("最多 10 个前缀"); return; }
      // Check duplicate
      const existing = [...tagContainer.querySelectorAll(".prefix-tag span:first-child")].map(s => s.textContent);
      if (existing.includes(val)) { toast("已存在"); return; }
      const tag = document.createElement("span");
      tag.className = "prefix-tag";
      tag.innerHTML = `<span>${escape(val)}</span><span class="material-icons-round remove-prefix">close</span>`;
      tagContainer.appendChild(tag);
      input.value = "";
      input.focus();
      syncPrefixLocks();
      applyPrefixes();
    };
    $("#prefix-new-input").onkeydown = (e) => { if (e.key === "Enter") $("#add-prefix-btn").click(); };
    $("#pick-prefix-btn").onclick = () => {
      const options = [".", "!", "/", "#", "~", "。", "！", "、", "-", "_", "+", "="]
        .map((v) => ({ value: v, label: v }));
      openPickerSheet("选择常用前缀", options, "", (picked) => {
        $("#prefix-new-input").value = picked.value;
        $("#add-prefix-btn").click();
      });
    };


  }

  function renderSudoEditor(values) {
    const users = valueJsonArray(values.users);
    const chats = valueJsonArray(values.chats);
    let html = `<div class="sudo-editor" id="sudo-editor">`;

    // Users
    html += `<div class="sudo-section"><div class="sudo-section-title">Sudo 用户 <button type="button" class="btn sm tonal pick-sudo-user">选择添加</button></div>`;
    if (!users.length) html += `<div class="sudo-empty">暂无 Sudo 用户</div>`;
    users.forEach((u) => {
      html += `<div class="sudo-entry"><input type="number" value="${u.uid}" class="sudo-uid" min="1" max="99999999999" step="1" placeholder="UID" /><input type="text" value="${escape(u.username || "")}" class="sudo-name" placeholder="用户名" /><button class="btn sm text remove-sudo-user"><span class="material-icons-round">close</span></button></div>`;
    });
    html += `<div class="sudo-entry"><input type="number" class="sudo-uid" min="1" max="99999999999" step="1" placeholder="Telegram UID" /><input type="text" class="sudo-name" placeholder="用户名" /><button class="btn sm filled add-sudo-user">+</button></div>`;
    html += `</div>`;

    // Chats
    html += `<div class="sudo-section"><div class="sudo-section-title">对话白名单 <button type="button" class="btn sm tonal pick-sudo-chat">选择添加</button></div>`;
    if (!chats.length) html += `<div class="sudo-empty">暂无白名单对话</div>`;
    chats.forEach((c) => {
      html += `<div class="sudo-entry"><input type="number" value="${c.id}" class="sudo-chat-id" min="-9999999999999" max="99999999999" step="1" placeholder="Chat ID" /><input type="text" value="${escape(c.name || "")}" class="sudo-chat-name" placeholder="名称" /><button class="btn sm text remove-sudo-chat"><span class="material-icons-round">close</span></button></div>`;
    });
    html += `<div class="sudo-entry"><input type="number" class="sudo-chat-id" min="-9999999999999" max="99999999999" step="1" placeholder="Chat ID" /><input type="text" class="sudo-chat-name" placeholder="名称" /><button class="btn sm filled add-sudo-chat">+</button></div>`;
    html += `</div>`;

    html += `</div>`;
    return html;
  }

  function wireSudoEditor(id) {
    const container = $("#sudo-editor");

    // Add user
    container.addEventListener("click", (e) => {
      const add = e.target.closest(".add-sudo-user");
      if (add) {
        const entry = add.closest(".sudo-entry");
        const clone = entry.cloneNode(true);
        clone.querySelector(".sudo-uid").value = "";
        clone.querySelector(".sudo-name").value = "";
        const btn = clone.querySelector(".add-sudo-user");
        btn.className = "btn sm text remove-sudo-user";
        btn.innerHTML = '<span class="material-icons-round">close</span>';
        entry.after(clone);
        clone.querySelector(".sudo-uid").focus();
        return;
      }
      const rm = e.target.closest(".remove-sudo-user");
      if (rm) {
        const section = rm.closest(".sudo-section");
        const entries = section.querySelectorAll(".sudo-entry");
        if (entries.length > 1) rm.closest(".sudo-entry").remove();
        return;
      }
      const addChat = e.target.closest(".add-sudo-chat");
      if (addChat) {
        const entry = addChat.closest(".sudo-entry");
        const clone = entry.cloneNode(true);
        clone.querySelector(".sudo-chat-id").value = "";
        clone.querySelector(".sudo-chat-name").value = "";
        const btn = clone.querySelector(".add-sudo-chat");
        btn.className = "btn sm text remove-sudo-chat";
        btn.innerHTML = '<span class="material-icons-round">close</span>';
        entry.after(clone);
        clone.querySelector(".sudo-chat-id").focus();
        return;
      }
      const rmChat = e.target.closest(".remove-sudo-chat");
      if (rmChat) {
        const section = rmChat.closest(".sudo-section");
        const entries = section.querySelectorAll(".sudo-entry");
        if (entries.length > 1) rmChat.closest(".sudo-entry").remove();
        return;
      }
    });

    const pickSudo = async (kind, title, onPick) => {
      try {
        const options = await fetchPickOptions(kind);
        openPickerSheet(title, options, "", onPick, { emptyText: "没有可选对话，可手动输入" });
      } catch (err) { toast("❌ " + err.message, 4500); }
    };
    container.addEventListener("click", (e) => {
      if (e.target.closest(".pick-sudo-user")) {
        pickSudo("users", "选择 Sudo 用户", (picked) => {
          const section = container.querySelectorAll(".sudo-section")[0];
          const row = document.createElement("div");
          row.className = "sudo-entry";
          row.innerHTML = `<input type="number" value="${escapeAttr(picked.value)}" class="sudo-uid" /><input type="text" value="${escapeAttr(picked.label)}" class="sudo-name" /><button class="btn sm text remove-sudo-user"><span class="material-icons-round">close</span></button>`;
          section.appendChild(row);
          applySudo();
        });
      }
      if (e.target.closest(".pick-sudo-chat")) {
        pickSudo("chats", "选择白名单对话", (picked) => {
          const section = container.querySelectorAll(".sudo-section")[1];
          const row = document.createElement("div");
          row.className = "sudo-entry";
          row.innerHTML = `<input type="number" value="${escapeAttr(picked.value)}" class="sudo-chat-id" /><input type="text" value="${escapeAttr(picked.label)}" class="sudo-chat-name" /><button class="btn sm text remove-sudo-chat"><span class="material-icons-round">close</span></button>`;
          section.appendChild(row);
          applySudo();
        });
      }
    });

    const applySudo = () => {
      const users = [];
      container.querySelectorAll(".sudo-section:first-child .sudo-entry").forEach((row) => {
        const uid = Math.min(99999999999, Math.max(1, parseInt(row.querySelector(".sudo-uid").value) || 0));
        const name = row.querySelector(".sudo-name").value.trim();
        if (uid) users.push({ uid, username: name });
      });
      const chats = [];
      const sections = container.querySelectorAll(".sudo-section");
      if (sections.length > 1) {
        sections[1].querySelectorAll(".sudo-entry").forEach((row) => {
          const id = Math.min(99999999999, Math.max(-9999999999999, parseInt(row.querySelector(".sudo-chat-id").value) || 0));
          const name = row.querySelector(".sudo-chat-name").value.trim();
          if (id) chats.push({ id, name });
        });
      }
      hotSave(id, { users: JSON.stringify(users), chats: JSON.stringify(chats) }, container, "Sudo 已生效");
    };
    container.addEventListener("input", () => hotSaveDebounced(id + ":sudo", applySudo));
    container.addEventListener("click", (e) => {
      if (e.target.closest(".remove-sudo-user,.remove-sudo-chat")) setTimeout(applySudo, 0);
    });
  }

  function renderStatusEditor(values) {
    const tmpl = values.template || "";
    const tags = ["{cpu}", "{mem}", "{uptime}", "{musegram}", "{process}", "{node}", "{proxy}", "{platform}", "{os}", "{disk}", "{network}", "{plugins}", "{commands}", "{prefixes}", "{version}", "{session}", "{dc}", "{ping}"];
    let html = `<div class="field-group"><label>状态模板</label><textarea name="template" maxlength="2000" placeholder="输入模板文本">${escape(tmpl)}</textarea></div>`;
    html += `<div class="status-tags"><div class="status-tags-title">可用标签（点击复制）</div>`;
    tags.forEach((t) => { html += `<span class="status-tag" onclick="navigator.clipboard?.writeText('${t}'); toast('已复制 ${t}')">${escape(t)}</span>`; });
    html += `</div>`;
    return html;
  }

  function wireStatusEditor(id) {
    const ta = document.querySelector("#settings-form textarea[name='template']");
    if (!ta) return;
    const apply = () => hotSave(id, { template: ta.value.slice(0, 2000) }, ta, "状态模板已生效");
    ta.addEventListener("input", () => hotSaveDebounced(id + ":template", apply));
    ta.addEventListener("blur", () => { clearTimeout(hotTimers[id + ":template"]); apply(); });
  }

  async function loadAdminsTab(opts) {
      try {
        const data = await get("/admins");
        const list = $("#admins-list");
        const items = data.admins || [];
        const rows = items.map((a) => `<div class="list-item">
          <div class="body">
            <div class="title">${escape(String(a.userId))}</div>
            <div class="desc">${a.note ? escape(a.note) : ""} · 添加于 ${new Date(a.addedAt).toLocaleString("zh-CN")}</div>
          </div>
          <div class="trailing">
            <button class="btn sm outlined" data-admin-del="${a.userId}">移除</button>
          </div>
        </div>`).join("");

        const ownerRow = `<div class="list-item" style="opacity:0.7">
          <div class="body">
            <div class="title">${escape(String(data.ownerId))}</div>
            <div class="desc">Owner · 始终允许</div>
          </div>
        </div>`;

        list.innerHTML = ownerRow + (items.length ? rows : '<div class="empty">暂无额外管理员</div>');

        $$("[data-admin-del]").forEach((btn) => {
          btn.onclick = async () => {
            const uid = btn.dataset.adminDel;
            modal("移除管理员", `确定移除 <b>${escape(uid)}</b>？`, [
              { label: "取消", primary: false },
              { label: "移除", primary: true, action: async () => {
                await del("/admins/" + encodeURIComponent(uid));
                toast("✅ 已移除");
                loadAdminsTab();
              }},
            ]);
          };
        });
      } catch (e) {
        if (opts?.rethrow) throw e;
        $("#admins-list").innerHTML = `<div class="empty">❌ ${escape(e.message)}</div>`;
      }
    }

  // ============ Custom editor renderers for new field types ============

  /* Settings values arrive in their stored JSON shape: tag-list is an
     array of strings, prompt-map/alias/sudo payloads may already be
     parsed objects/arrays. Normalize defensively so a shape mismatch
     can never throw and blank the whole settings page. Legacy string
     shapes (space-joined tags, JSON text) still parse. */
  function valueStringList(raw) {
    if (Array.isArray(raw)) return raw.map((x) => String(x ?? "")).filter((x) => x.trim());
    if (typeof raw === "string") return raw.split(/\s+/).filter(Boolean);
    if (raw == null) return [];
    return [String(raw)];
  }
  function valueJson(raw, fallback) {
    if (raw == null || raw === "") return fallback;
    if (typeof raw === "string") {
      try { return JSON.parse(raw); } catch { return fallback; }
    }
    return raw;
  }
  function valueJsonObject(raw) {
    const v = valueJson(raw, {});
    return v && typeof v === "object" && !Array.isArray(v) ? v : {};
  }
  function valueJsonArray(raw) {
    const v = valueJson(raw, []);
    return Array.isArray(v) ? v : [];
  }

  function providerKeyColumn(field) {
    const columns = (field.providerColumns || "name|url|key|model|type").split("|");
    return columns.findIndex((c) => /key|token|secret/i.test(c));
  }
  function maskProviderList(value, field) {
    const ki = providerKeyColumn(field);
    if (ki < 0) return value || "";
    return String(value || "").split("\n").map((line) => {
      if (!line.trim()) return line;
      const parts = line.split("|");
      if (parts[ki] && parts[ki].trim()) parts[ki] = maskSecret(parts[ki].trim());
      return parts.join("|");
    }).join("\n");
  }
  function renderProviderListEditor(values, field) {
    const columns = (field.providerColumns || "name|url|key|model|type").split("|");
    const headers = columns.map(c => c.charAt(0).toUpperCase() + c.slice(1).replace("_", " ")).join(" | ");

    let html = `<div class="provider-list-editor" data-field-key="${escape(field.key)}">`;
    html += `<div class="provider-list-header">${escape(headers)}</div>`;
    html += `<textarea maxlength="20000" class="provider-list-textarea" placeholder="每行一个供应商，用 | 分隔${field.description ? ` — ${escape(field.description)}` : ''}">${escape(maskProviderList(Array.isArray(values[field.key]) ? values[field.key].join("\n") : values[field.key] || "", field))}</textarea>`;
    html += `<div class="provider-list-hint">列顺序: ${escape(field.providerColumns || "name|base_url|api_key|model|type")} | Key 默认遮罩，留空或保持遮罩即保持原值，填新 Key 才替换</div>`;
    html += `</div>`;
    return html;
  }

  function wireProviderListEditor(form, field) {
    const textarea = form.querySelector(`.provider-list-textarea[data-field-key="${field.key}"]`);
    if (!textarea) return;
    // Real-time validation could be added here
  }

  function renderPromptMapEditor(values, field) {
    try {
      const obj = valueJsonObject(values[field.key]);
      const entries = Object.entries(obj);
      let html = `<div class="prompt-map-editor" data-field-key="${escape(field.key)}">`;
      if (entries.length === 0) {
        html += `<div class="prompt-map-empty">暂无预设，添加一个</div>`;
      } else {
        entries.forEach(([k, v]) => {
          html += `<div class="prompt-map-entry"><input maxlength="100" class="prompt-map-key" value="${escape(k)}" placeholder="${escape(field.promptKeyPlaceholder || "简写")}" /><span class="material-icons-round">arrow_forward</span><textarea maxlength="5000" class="prompt-map-value" placeholder="${escape(field.promptValuePlaceholder || "Prompt 文本")}">${escape(String(v ?? ""))}</textarea><button class="btn sm text remove-prompt-map"><span class="material-icons-round">close</span></button></div>`;
        });
      }
      html += `<div class="prompt-map-entry"><input maxlength="100" class="prompt-map-key" placeholder="${escape(field.promptKeyPlaceholder || "简写")}" /><span class="material-icons-round">arrow_forward</span><textarea maxlength="5000" class="prompt-map-value" placeholder="${escape(field.promptValuePlaceholder || "Prompt 文本")}"></textarea><button class="btn sm filled add-prompt-map">+</button></div>`;
      html += `</div>`;
      return html;
    } catch {
      return `<div class="prompt-map-editor" data-field-key="${escape(field.key)}"><textarea maxlength="20000" class="prompt-map-textarea" placeholder="JSON 格式: {\"简写\": \"prompt文本\"}">${escape(typeof values[field.key] === "string" ? values[field.key] : JSON.stringify(values[field.key] ?? ""))}</textarea></div>`;
    }
  }

  function wirePromptMapEditor(form, field) {
    const container = form.querySelector(`.prompt-map-editor[data-field-key="${field.key}"]`);
    if (!container) return;
    container.addEventListener("click", (e) => {
      const addBtn = e.target.closest(".add-prompt-map");
      if (addBtn) {
        const entry = addBtn.closest(".prompt-map-entry");
        const newEntry = entry.cloneNode(true);
        newEntry.querySelector(".prompt-map-key").value = "";
        newEntry.querySelector(".prompt-map-value").value = "";
        const btn = newEntry.querySelector(".add-prompt-map");
        btn.className = "btn sm text remove-prompt-map";
        btn.innerHTML = '<span class="material-icons-round">close</span>';
        entry.after(newEntry);
        newEntry.querySelector(".prompt-map-key").focus();
        return;
      }
      const rmBtn = e.target.closest(".remove-prompt-map");
      if (rmBtn) {
        const entry = rmBtn.closest(".prompt-map-entry");
        if (container.querySelectorAll(".prompt-map-entry").length > 1) entry.remove();
        return;
      }
    });
  }

  function renderTagListEditor(values, field) {
    const tags = valueStringList(values[field.key]);
    let html = `<div class="tag-list-editor" data-field-key="${escape(field.key)}">`;
    html += `<div class="tag-list-tags">`;
    tags.forEach(t => {
      html += `<span class="tag-item"><span>${escape(t)}</span><span class="material-icons-round remove-tag">close</span></span>`;
    });
    html += `</div>`;
    const pickBtn = (field.pickOptions?.length || field.pickSource)
      ? `<button type="button" class="btn sm tonal pick-tag">选择添加</button>` : "";
    html += `<div class="tag-list-input-row">${pickBtn}<input type="text" class="tag-list-input" placeholder="${escape(field.tagPlaceholder || "添加标签")}" maxlength="64" /><button class="btn sm filled add-tag">添加</button></div>`;
    html += `</div>`;
    return html;
  }

  function wireTagListEditor(form, field) {
    const container = form.querySelector(`.tag-list-editor[data-field-key="${field.key}"]`);
    if (!container) return;
    const input = container.querySelector(".tag-list-input");
    const tagContainer = container.querySelector(".tag-list-tags");
    
    container.addEventListener("click", (e) => {
      const rm = e.target.closest(".remove-tag");
      if (rm) {
        rm.closest(".tag-item").remove();
        return;
      }
      const add = e.target.closest(".add-tag");
      if (add) {
        const val = input.value.trim();
        if (!val) return;
        const existing = [...tagContainer.querySelectorAll(".tag-item span:first-child")].map(s => s.textContent);
        if (!field.tagAllowDuplicates && existing.includes(val)) { toast("已存在"); return; }
        const tag = document.createElement("span");
        tag.className = "tag-item";
        tag.innerHTML = `<span>${escape(val)}</span><span class="material-icons-round remove-tag">close</span>`;
        tagContainer.appendChild(tag);
        input.value = "";
        input.focus();
      }
    });
    input.onkeydown = (e) => { if (e.key === "Enter") { e.preventDefault(); container.querySelector(".add-tag")?.click(); } };
    container.querySelector(".pick-tag")?.addEventListener("click", async (e) => {
      const btn = e.currentTarget;
      let options = field.pickOptions || [];
      if (field.pickSource) {
        const done = setBtnLoading(btn, "加载中…");
        try { options = await fetchPickOptions(field.pickSource); }
        catch (err) { toast("❌ " + err.message, 4500); return; }
        finally { done(); }
      }
      const existing = [...tagContainer.querySelectorAll(".tag-item span:first-child")].map((s) => s.textContent);
      openPickerSheet(field.label, options, "", (picked) => {
        if (!picked.value) return;
        if (!field.tagAllowDuplicates && existing.includes(String(picked.value))) { toast("已存在"); return; }
        const tag = document.createElement("span");
        tag.className = "tag-item";
        tag.innerHTML = `<span>${escape(String(picked.value))}</span><span class="material-icons-round remove-tag">close</span>`;
        tagContainer.appendChild(tag);
        container.dispatchEvent(new Event("change", { bubbles: true }));
      }, { emptyText: "没有可选对话，可手动输入添加" });
    });
  }


  /* user-list: visual user list with refresh + per-item remove.
     Value shape: [{ id, name, username, avatar, time }] from getValues;
     avatar is a data URL (absent -> Musegram official icon), time is the
     earliest private-chat / whitelist-added ISO time. Remove PUTs
     { [key]: remainingIds } and the provider applies it. Fields with
     userListAvatarCheck PUT { __avatar_refresh: key } on refresh instead
     of GET: backend force-rechecks avatars of members without one and
     returns values.avatar_refresh_stats for the hit-count toast. */
  function userListTime(iso) {
    if (!iso) return "";
    const d = new Date(iso);
    if (isNaN(d.getTime())) return "";
    const pad = (n) => String(n).padStart(2, "0");
    return d.getFullYear() + "-" + pad(d.getMonth() + 1) + "-" + pad(d.getDate()) +
      " " + pad(d.getHours()) + ":" + pad(d.getMinutes());
  }
  function userListRows(users, readonly) {
    if (!Array.isArray(users) || !users.length) {
      return `<div class="user-list-empty">列表为空</div>`;
    }
    return users.map((u) => {
      const name = u.name || String(u.id);
      const sub = [u.username ? "@" + u.username : "", "ID " + u.id, userListTime(u.time), u.result || ""].filter(Boolean).join(" · ");
      const avatar = typeof u.avatar === "string" && u.avatar.startsWith("data:image/") ? u.avatar : "/logo-circle.png";
      return `<div class="user-list-row" data-user-id="${escape(String(u.id))}">
        <img class="user-list-avatar" src="${escapeAttr(avatar)}" alt="" width="40" height="40" loading="lazy" decoding="async" onerror="this.onerror=null;this.src='/logo-circle.png'" />
        <div class="user-list-main"><div class="user-list-name">${escape(name)}</div><div class="user-list-sub">${escape(sub)}</div></div>
        ${readonly ? "" : `<button type="button" class="btn sm text remove-user" title="移除"><span class="material-icons-round">close</span></button>`}
      </div>`;
    }).join("");
  }
  function renderUserListEditor(values, field) {
    const users = Array.isArray(values[field.key]) ? values[field.key] : [];
    const unit = field.userListCountUnit || "人";
    const clearBtn = field.userListClearable && !field.userListReadonly
      ? `<button type="button" class="btn sm text clear-user-list" ${users.length ? "" : "disabled"}><span class="material-icons-round">delete_sweep</span>一键清空</button>` : "";
    return `<div class="user-list-editor" data-field-key="${escape(field.key)}">
      <div class="user-list-head"><span class="user-list-count">共 ${users.length} ${escape(unit)}</span><span class="user-list-actions">${clearBtn}<button type="button" class="btn sm filled refresh-user-list"><span class="material-icons-round">refresh</span>刷新</button></span></div>
      <div class="user-list-rows">${userListRows(users, field.userListReadonly)}</div>
    </div>`;
  }
  function wireUserListEditor(id, form, field) {
    const container = form.querySelector(`.user-list-editor[data-field-key="${field.key}"]`);
    if (!container || container.dataset.wired) return;
    container.dataset.wired = "1";
    const rowsEl = container.querySelector(".user-list-rows");
    const countEl = container.querySelector(".user-list-count");
    const refreshBtn = container.querySelector(".refresh-user-list");
    const clearBtn = container.querySelector(".clear-user-list");
    const unit = field.userListCountUnit || "人";
    const applyUsers = (users) => {
      rowsEl.innerHTML = userListRows(users, field.userListReadonly);
      countEl.textContent = "共 " + users.length + " " + unit;
      if (clearBtn) clearBtn.disabled = !users.length;
    };
    refreshBtn.addEventListener("click", async () => {
      if (refreshBtn.disabled) return;
      refreshBtn.disabled = true;
      refreshBtn.classList.add("spinning");
      try {
        const data = field.userListAvatarCheck
          ? await put("/settings/" + encodeURIComponent(id), { __avatar_refresh: field.key })
          : await get("/settings/" + encodeURIComponent(id));
        const users = Array.isArray(data.values?.[field.key]) ? data.values[field.key] : [];
        applyUsers(users);
        const s = data.values?.avatar_refresh_stats;
        const rs = data.values?.realtime_refresh_stats;
        if (field.userListAvatarCheck && rs && rs.field === field.key && rs.pending) {
          toast("✅ " + field.label + " 已刷新（" + users.length + " " + unit +
            "）；实时检测已触发，稍后再点刷新查看检测结果", 4000);
        } else if (field.userListAvatarCheck && (s || rs)) {
          let msg = "";
          if (rs && rs.field === field.key) {
            msg += "实时检测 " + rs.checked + " 人：已屏蔽 " + rs.blocked +
              "，实际未屏蔽 " + rs.notBlocked + "，外部屏蔽 " + rs.externalBlocked +
              "，已注销 " + rs.deleted;
            if (rs.usernameChanged > 0) msg += "，用户名变更 " + rs.usernameChanged;
            if (rs.error) msg += "（部分失败：" + rs.error + "）";
            if (rs.floodWaitSec > 0) msg += "（限流冷却 " + rs.floodWaitSec + " 秒）";
          }
          if (s && s.field === field.key) {
            msg += (msg ? "；" : "") + "头像检测 " + s.checked + " 人，命中 " + s.hit + "，仍缺失 " + s.missing;
            if (s.pending > 0) msg += "，" + s.pending + " 人后台继续检测";
            if (s.floodWaitSec > 0) msg += "（限流冷却 " + s.floodWaitSec + " 秒，已停）";
          }
          toast("✅ " + msg, 5500);
        } else {
          toast("✅ " + field.label + " 已刷新（" + users.length + " " + unit + "）", 1600);
        }
        try { tg?.HapticFeedback?.notificationOccurred("success"); } catch {}
      } catch (e) {
        toast("❌ 刷新失败：" + e.message, 4000);
      } finally {
        refreshBtn.disabled = false;
        refreshBtn.classList.remove("spinning");
      }
    });
    if (clearBtn) clearBtn.addEventListener("click", () => {
      if (clearBtn.disabled) return;
      const n = rowsEl.querySelectorAll(".user-list-row").length;
      if (!n) return;
      const hint = field.userListClearHint || "清空后列表记录全部删除。";
      modal("清空" + field.label,
        `确定一键清空 <b>${escape(field.label)}</b>？共 <b>${n} ${escape(unit)}</b>。<br>${escape(hint)}`,
        [
          { label: "取消", primary: false },
          { label: "清空", primary: true, action: async () => {
            clearBtn.disabled = true;
            const labelEl = clearBtn.lastChild;
            const prevLabel = labelEl ? labelEl.textContent : "";
            if (labelEl) labelEl.textContent = "清空中…";
            const ok = await hotSave(id, { [field.key]: [] }, container,
              field.label + " 已清空（" + n + " " + unit + "）");
            if (labelEl) labelEl.textContent = prevLabel;
            if (ok) applyUsers([]);
            else clearBtn.disabled = false;
          }},
        ]);
    });
    container.addEventListener("click", async (e) => {
      const rm = e.target.closest(".remove-user");
      if (!rm || rm.disabled) return;
      const row = rm.closest(".user-list-row");
      const uid = Number(row?.dataset.userId);
      if (!uid) return;
      rm.disabled = true;
      const remaining = [...rowsEl.querySelectorAll(".user-list-row")]
        .map((r) => Number(r.dataset.userId)).filter((x) => x && x !== uid);
      const ok = await hotSave(id, { [field.key]: remaining }, container, "已从" + field.label + "移除");
      if (ok) {
        row.remove();
        const n = rowsEl.querySelectorAll(".user-list-row").length;
        countEl.textContent = "共 " + n + " " + unit;
        if (clearBtn) clearBtn.disabled = !n;
        if (!n) rowsEl.innerHTML = userListRows([], field.userListReadonly);
      } else {
        rm.disabled = false;
      }
    });
  }

  /* ===== Generic custom field renderer ===== */
  
  function renderCustomField(field, values) {
    const val = values[field.key];
    let hint = field.description ? `<div class="hint">${escape(field.description)}</div>` : "";
    
    if (field.type === "provider-list") {
      return `<div class="field-group" data-field-key="${escape(field.key)}"><label>${escape(field.label)}</label>${renderProviderListEditor(values, field)}${hint}</div>`;
    }
    if (field.type === "prompt-map") {
      return `<div class="field-group" data-field-key="${escape(field.key)}"><label>${escape(field.label)}</label>${renderPromptMapEditor(values, field)}${hint}</div>`;
    }
    if (field.type === "tag-list") {
      return `<div class="field-group" data-field-key="${escape(field.key)}"><label>${escape(field.label)}</label>${renderTagListEditor(values, field)}${hint}</div>`;
    }
    if (field.type === "user-list") {
      return `<div class="field-group" data-field-key="${escape(field.key)}"><label>${escape(field.label)}</label>${renderUserListEditor(values, field)}${hint}</div>`;
    }
    return renderGenericField(field, values);
  }
  
  function collectCustomValue(f, form) {
    if (f.type === "provider-list") {
      const ta = form.querySelector(`.provider-list-textarea[data-field-key="${f.key}"]`);
      if (!ta) return undefined;
      const ki = providerKeyColumn(f);
      const text = ki < 0 ? ta.value : ta.value.split("\n").map((line) => {
        if (!line.trim()) return line;
        const parts = line.split("|");
        if (parts[ki] && parts[ki].includes("••••")) parts[ki] = "";
        return parts.join("|");
      }).join("\n");
      return text.slice(0, 20000);
    }
    if (f.type === "prompt-map") {
      const c = form.querySelector(`.prompt-map-editor[data-field-key="${f.key}"]`);
      if (!c) return undefined;
      const obj = {};
      c.querySelectorAll(".prompt-map-entry").forEach((entry) => {
        const key = entry.querySelector(".prompt-map-key").value.trim().slice(0, 100);
        const val = entry.querySelector(".prompt-map-value").value.trim().slice(0, 5000);
        if (key && val) obj[key] = val;
      });
      return JSON.stringify(obj);
    }
    if (f.type === "tag-list") {
      const c = form.querySelector(`.tag-list-editor[data-field-key="${f.key}"]`);
      if (!c) return undefined;
      return [...c.querySelectorAll(".tag-item span:first-child")].map((x) => x.textContent).filter(Boolean);
    }
    return undefined;
  }

  function wireCustomFields(id, schema, form) {
    schema.forEach((f) => {
      if (f.type === "provider-list") wireProviderListEditor(form, f);
      else if (f.type === "prompt-map") wirePromptMapEditor(form, f);
      else if (f.type === "tag-list") wireTagListEditor(form, f);
      else if (f.type === "user-list") wireUserListEditor(id, form, f);
    });
    // Generic fields hot-apply; custom editors hot-apply on any edit.
    wireHotFields(id, schema.filter((f) => !["provider-list", "prompt-map", "tag-list", "user-list"].includes(f.type)), form);
    schema.filter((f) => ["provider-list", "prompt-map", "tag-list"].includes(f.type)).forEach((f) => {
      const apply = (el) => {
        const v = collectCustomValue(f, form);
        if (v !== undefined) hotSave(id, { [f.key]: v }, el || form, f.label + " 已生效");
      };
      form.addEventListener("input", (e) => {
        if (e.target.closest(`[data-field-key="${f.key}"]`)) {
          hotSaveDebounced(id + ":" + f.key, () => apply(e.target));
        }
      });
      form.addEventListener("click", (e) => {
        if (e.target.closest(`[data-field-key="${f.key}"] .remove-tag, [data-field-key="${f.key}"] .add-tag, [data-field-key="${f.key}"] .remove-prompt-map, [data-field-key="${f.key}"] .add-prompt-map`)) {
          setTimeout(() => apply(e.target), 0);
        }
      });
      // Picker-sheet tag adds happen outside the form (modal): the
      // editor re-dispatches change on its container to hot-save.
      form.addEventListener("change", (e) => {
        if (e.target.closest?.(`.tag-list-editor[data-field-key="${f.key}"]`)) apply(e.target);
      });
    });
  }

  /* ===== Wiring ===== */
  async function initApp() {
    view("view-main");
    page("home");
    navigate("home");

    // Nav
    $$(".nav-item").forEach((n) => {
      n.onclick = () => {
        if (n.classList.contains("active")) {
          const content = $("#content");
          if (content) content.scrollTo({ top: 0, behavior: "smooth" });
          return;
        }
        haptic();
        navigate(n.dataset.go);
      };
    });

    // Chips
    $$("[data-go]").forEach((el) => {
      el.onclick = () => navigate(el.dataset.go);
    });

    // TPM tabs — segmented control with sliding thumb
    $$("[data-tpm-tab]").forEach((b) => {
      b.onclick = () => { haptic(); loadTpm(b.dataset.tpmTab); };
    });
    window.addEventListener("resize", () => setTpmSegment(tpmTab));
    setTpmSegment(tpmTab);
    const doTpmSearch = async () => {
      haptic();
      const done = setBtnLoading($("#tpm-search-btn"), "搜索中…");
      try { await loadTpm(tpmTab); } finally { done(); }
    };
    $("#tpm-search-btn").onclick = doTpmSearch;
    $("#tpm-q").onkeydown = (e) => { if (e.key === "Enter") doTpmSearch(); };

    // TPM update all — SSE streaming
    $("#tpm-update-all").onclick = startTpmUpdateStream;
    $("#tpm-install-all").onclick = startTpmInstallAll;
    $("#tpm-uninstall-all").onclick = startTpmUninstallAll;
    $("#tpm-upload-btn").onclick = () => {
      if (uploadBusy) { toast("批量上传安装进行中，请稍候"); return; }
      haptic();
      $("#tpm-upload-input").click();
    };
    $("#tpm-upload-input").onchange = (e) => {
      const files = e.target.files;
      handleTpmUploadPick(files);
      e.target.value = "";
    };

    // TPM source
    $("#tpm-source-btn").onclick = async () => {
      haptic();
      const srcBtn = $("#tpm-source-btn");
      // Slide the thumb to 插件源 while its view is open, restore on close
      $$("#tpm-segmented .segment").forEach((b) => {
        const on = b === srcBtn;
        b.classList.toggle("active", on);
        b.setAttribute("aria-selected", on ? "true" : "false");
      });
      moveSegmentThumb(srcBtn);
      srcBtn.classList.add("segment-loading");
      try {
        const data = await get("/tpm/source");
        const rows = (data.sources || []).map((src) => `
          <div class="source-manage-row">
            <div class="grow">
              <b>${escape(src.name)}</b>
              ${src.official ? '<span class="badge ok">官方源</span>' : '<span class="badge err">第三方源</span>'}
              ${src.legacy && !src.official ? '<span class="badge warn">旧格式</span>' : ""}
              <div class="plugin-meta">作者 ${escape(src.author)} · ${src.pluginCount} 个插件${src.error ? " · 拉取失败" : ""}</div>
              <div class="plugin-meta">${escape(src.url)}</div>
            </div>
            ${src.official ? "" : `<button class="btn sm outlined" data-remove-source="${escape(src.id)}">移除</button>`}
          </div>`).join("");
        modal("插件源",
          rows +
          `<div style="margin-top:12px">
             <input type="text" maxlength="500" id="new-source-url" placeholder="添加第三方源：GitHub 仓库或清单 URL" style="width:100%" />
             <div class="plugin-meta">标准格式见仓库 docs/third-party-plugin-source.md；添加前会校验清单。</div>
           </div>`,
          [
            { label: "关闭", primary: false },
            { label: "添加第三方源", primary: true, action: async () => {
                const url = ($("#new-source-url")?.value || "").trim();
                if (!url) { toast("请先填写第三方源 URL"); return; }
                try {
                  await post("/tpm/source", { url });
                  toast("✅ 第三方源已添加");
                  loadTpm("remote");
                } catch (e) { toast("❌ " + e.message); }
              } },
          ], () => setTpmSegment(tpmTab));
        $$("[data-remove-source]").forEach((b) => {
          b.onclick = async () => {
            const done = setBtnLoading(b, "移除中…");
            try {
              await post("/tpm/source", { action: "remove", id: b.dataset.removeSource });
              toast("✅ 已移除该第三方源");
              closeModal();
              loadTpm("remote");
            } catch (e) { toast("❌ " + e.message); done(); }
          };
        });
      } catch (e) {
        toast("❌ " + e.message);
        setTpmSegment(tpmTab);
      } finally {
        srcBtn.classList.remove("segment-loading");
      }
    };

    // Refresh — immediate spin + disable, reload current page in place, toast result
    let refreshing = false;
    $("#btn-refresh").onclick = async () => {
      if (refreshing) return;
      refreshing = true;
      const btn = $("#btn-refresh");
      btn.disabled = true;
      btn.classList.add("refreshing");
      btn.setAttribute("aria-busy", "true");
      try { tg?.HapticFeedback?.impactOccurred("light"); } catch {}
      const started = Date.now();
      try {
        const visible = $$(".page").find((el) => !el.classList.contains("hidden"));
        const current = visible?.dataset.page || $(".nav-item.active")?.dataset.go || "home";
        const opts = { rethrow: true };
        if (current === "tpm") await loadTpm(tpmTab, false, opts);
        else if (current === "plugins") await loadTpm(tpmTab, false, opts);
        else if (current === "logs") await loadLogs(opts);
        else if (current === "settings") await loadSettings(opts);
        else if (current === "settings-detail" && currentSettingsId) await loadSettingsDetail(currentSettingsId, opts);
        else if (current === "settings-admin") await loadAdminsTab(opts);
        else await loadHome({ ...opts, manual: true });
        // Keep the spin visible briefly even on a fast local response
        const elapsed = Date.now() - started;
        if (elapsed < 450) await new Promise((r) => setTimeout(r, 450 - elapsed));
        const time = new Date().toLocaleTimeString("zh-CN", { hour12: false });
        toast("✅ 已刷新 · " + time, 2000);
        try { tg?.HapticFeedback?.notificationOccurred("success"); } catch {}
      } catch (e) {
        toast("❌ 刷新失败：" + (e.message || "请稍后重试"), 4000);
        try { tg?.HapticFeedback?.notificationOccurred("error"); } catch {}
      } finally {
        refreshing = false;
        btn.disabled = false;
        btn.classList.remove("refreshing");
        btn.removeAttribute("aria-busy");
      }
    };

    // Logs level chips + search
    $$("[data-log-level]").forEach((b) => {
      b.onclick = () => {
        haptic();
        logLevel = b.dataset.logLevel;
        $$("[data-log-level]").forEach((x) => x.classList.toggle("filled", x === b));
        loadLogs();
      };
    });
    $("#logs-search-btn").onclick = () => { haptic(); loadLogs(); };
    $("#logs-export-btn").onclick = (e) => { haptic(); exportLogsPreview(e.currentTarget); };
    $("#logs-download-btn").onclick = (e) => { haptic(); downloadLogs(e.currentTarget); };
    $("#logs-share-btn").onclick = (e) => { haptic(); shareLogs(e.currentTarget); };
    $("#logs-q").onkeydown = (e) => { if (e.key === "Enter") loadLogs(); };

    // Retry auth
    $("#btn-retry").onclick = doAuth;

    // Admins page (embedded in settings)
    $("#admin-add").onclick = async () => {
      const uid = $("#admin-uid").value.trim();
      const note = $("#admin-note").value.trim();
      const uidNum = Math.min(99999999999, Math.max(1, Math.floor(Number(uid)) || 0));
      if (!uidNum) { toast("请输入有效的 userId"); return; }
      const done = setBtnLoading($("#admin-add"), "添加中…");
      try {
        await post("/admins", { userId: uidNum, note: note.slice(0, 100) });
        toast("✅ 已添加");
        $("#admin-uid").value = "";
        $("#admin-note").value = "";
        loadAdminsTab();
      } catch (e) { toast("❌ " + e.message); }
      finally { done(); }
    };
  }

  /* ===== Boot ===== */
  async function boot() {
    registerServiceWorker();
    watchShellUpdates();
    view("view-boot");
    // APK hands the session token over via URL fragment (never sent to server).
    try {
      const m = /[#&]panel_token=([^&]+)/.exec(location.hash || "");
      if (m) {
        localStorage.setItem("panel_token", decodeURIComponent(m[1]));
        history.replaceState(null, "", location.pathname + location.search);
      }
    } catch {}
    if (await tryStoredToken()) return;
    doAuth();
  }

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", boot);
  } else {
    boot();
  }
})();