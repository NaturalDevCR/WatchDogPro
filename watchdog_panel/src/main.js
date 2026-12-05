"use strict";

// ------------------------------------------------------------------ backend

const TAURI = window.__TAURI__;
const invoke = TAURI ? TAURI.core.invoke : mockInvoke;

// ------------------------------------------------------------------ i18n

let lang = localStorage.getItem("lang") ||
  ((navigator.language || "es").toLowerCase().startsWith("es") ? "es" : "en");

function t(key, vars = {}) {
  const dict = window.I18N[lang] || window.I18N.es;
  let s = dict[key] ?? window.I18N.en[key] ?? key;
  for (const [k, v] of Object.entries(vars)) s = s.replaceAll(`{${k}}`, v);
  return s;
}

function applyI18n() {
  document.documentElement.lang = lang;
  document.querySelectorAll("[data-i18n]").forEach((el) => {
    el.textContent = t(el.dataset.i18n);
  });
  invoke("tray_set_labels", {
    labels: { open: t("tray.open"), autostart: t("tray.autostart"), quit: t("tray.quit") },
  }).catch(() => {});
  lastTooltip = null;
}

// ------------------------------------------------------------------ helpers

const $ = (id) => document.getElementById(id);

function esc(value) {
  return String(value ?? "").replace(/[&<>"']/g, (c) => ({
    "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;",
  })[c]);
}

function toast(message, kind = "ok") {
  const el = document.createElement("div");
  el.className = `toast ${kind}`;
  el.textContent = message;
  $("toasts").appendChild(el);
  setTimeout(() => el.classList.add("hide"), 3500);
  setTimeout(() => el.remove(), 4000);
}

function toastError(e) {
  toast(t("common.error", { error: String(e) }), "error");
}

function duration(secs) {
  secs = Math.max(0, Math.floor(secs));
  if (secs < 60) return t("time.s", { n: secs });
  const m = Math.floor(secs / 60);
  if (m < 60) return t("time.m", { n: m });
  const h = Math.floor(m / 60);
  if (h < 24) return t("time.h", { h, m: m % 60 });
  return t("time.d", { d: Math.floor(h / 24), h: h % 24 });
}

function newId() {
  if (crypto.randomUUID) return crypto.randomUUID();
  return `p-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 8)}`;
}

let confirmResolve = null;
function confirmDialog(title, text, yesLabel) {
  $("confirm-title").textContent = title;
  $("confirm-text").textContent = text;
  $("confirm-yes").textContent = yesLabel;
  $("confirm-overlay").classList.add("open");
  return new Promise((resolve) => { confirmResolve = resolve; });
}
function closeConfirm(answer) {
  $("confirm-overlay").classList.remove("open");
  if (confirmResolve) confirmResolve(answer);
  confirmResolve = null;
}

async function busy(button, fn) {
  if (button) button.disabled = true;
  try {
    return await fn();
  } finally {
    if (button) button.disabled = false;
  }
}

// ------------------------------------------------------------------ state

let config = { check_interval_secs: 2, processes: [] };
let status = { service_state: "unknown", reachable: false, processes: [] };
let editingId = null;
let editingHasPassword = false;

async function loadConfig() {
  try {
    config = await invoke("get_config");
    $("config-error").hidden = true;
  } catch (e) {
    $("config-error").hidden = false;
    $("config-error").textContent = t("common.error", { error: e });
  }
  $("set-interval").value = config.check_interval_secs;
  render();
}

async function saveConfig(next) {
  await invoke("save_config", { config: next });
  await loadConfig();
  await refreshStatus();
}

async function refreshStatus() {
  try {
    status = await invoke("get_status");
  } catch (e) {
    status = { service_state: "unknown", reachable: false, processes: [], error: String(e) };
  }
  render();
}

// ------------------------------------------------------------------ rendering

const PROBLEM_STATES = new Set(["error", "backoff"]);

function renderService() {
  const st = status.service_state || "unknown";
  const label = t(`service.${st}`);
  $("svc-state").textContent = label;
  $("svc-pill-text").textContent = label;
  for (const el of [$("svc-dot"), $("svc-pill")]) {
    el.dataset.state = st;
  }
  $("svc-start").disabled = st === "running" || st === "not_installed" || st.endsWith("pending");
  $("svc-stop").disabled = st !== "running";
  $("svc-restart").disabled = st !== "running";

  const warn = $("svc-warning");
  if (st === "not_installed") {
    warn.textContent = t("service.notInstalledWarn");
  } else if (st === "stopped") {
    warn.textContent = t("service.notRunningWarn");
  } else if (st === "running" && !status.reachable && status.error) {
    warn.textContent = t("service.unreachable", { error: status.error });
  } else {
    warn.textContent = "";
  }
  warn.hidden = !warn.textContent;

  const cfgErr = status.config_error;
  if (cfgErr) {
    $("config-error").hidden = false;
    $("config-error").textContent = cfgErr;
  }
  $("info-svc-version").textContent = status.service_version || "—";
}

function render() {
  renderService();
  const byId = new Map((status.processes || []).map((p) => [p.id, p]));
  const list = $("process-list");
  const now = Date.now() / 1000;

  let running = 0, problems = 0, restarts = 0;
  const cards = config.processes.map((p) => {
    const s = byId.get(p.id);
    const state = !p.enabled ? "disabled" : (s ? s.state : "unknown");
    if (state === "running") running++;
    if (PROBLEM_STATES.has(state)) problems++;
    restarts += s ? s.restarts : 0;

    const facts = [];
    const live_s = state === "disabled" ? null : s;
    if (live_s && live_s.pid) facts.push([t("card.pid"), live_s.pid]);
    if (live_s && live_s.started_at) facts.push([t("card.uptime"), duration(now - live_s.started_at)]);
    if (s) facts.push([t("card.restarts"), s.restarts]);
    if (s && s.last_exit_code !== null && s.last_exit_code !== undefined) {
      const code = s.last_exit_code;
      // NTSTATUS-style codes (crashes) read better in hex, e.g. 0xC0000005.
      facts.push([t("card.exitCode"), code > 0xffff ? `0x${code.toString(16).toUpperCase()}` : code]);
    }
    const next = s && s.next_attempt_at && state !== "running"
      ? `<div class="note">${esc(t("card.nextAttempt", { s: Math.max(0, Math.round(s.next_attempt_at - now)) }))}</div>`
      : "";
    const err = s && s.last_error ? `<div class="error-text">${esc(s.last_error)}</div>` : "";
    const live = status.reachable && p.enabled;
    const paused = state === "paused";

    return `
      <article class="card process-card" data-id="${esc(p.id)}" data-state="${state}">
        <div class="card-header">
          <div class="title-block">
            <div class="process-name" title="${esc(p.name)}">${esc(p.name)}</div>
            <span class="badge" data-state="${state}">${esc(t(`state.${state}`))}</span>
          </div>
          <label class="switch small" title="${esc(t("card.enabled"))}">
            <input type="checkbox" data-action="toggle" ${p.enabled ? "checked" : ""} /><span></span>
          </label>
        </div>
        <div class="path mono" title="${esc(p.path)} ${esc(p.args || "")}">${esc(p.path)}${p.args ? ` <span class="args">${esc(p.args)}</span>` : ""}</div>
        <div class="run-as">${esc(t(`runAs.${p.run_as}`))}${p.run_as === "user" && p.username ? ` · ${esc(p.username)}` : ""}${p.run_as === "session" && p.elevated ? ` · <span class="tag-admin">${esc(t("card.admin"))}</span>` : ""}</div>
        <dl class="facts">${facts.map(([k, v]) => `<div><dt>${esc(k)}</dt><dd>${esc(v)}</dd></div>`).join("")}</dl>
        ${next}${err}
        <div class="card-actions">
          <button class="btn small" data-action="restart" ${live ? "" : "disabled"}>${esc(t("card.restart"))}</button>
          ${paused
            ? `<button class="btn small" data-action="start" ${live ? "" : "disabled"}>${esc(t("card.start"))}</button>`
            : `<button class="btn small" data-action="stop" ${live ? "" : "disabled"}>${esc(t("card.stop"))}</button>`}
          <span class="spacer"></span>
          <button class="btn small ghost" data-action="edit">${esc(t("card.edit"))}</button>
          <button class="btn small ghost danger" data-action="delete">${esc(t("card.delete"))}</button>
        </div>
      </article>`;
  });

  list.innerHTML = cards.join("");
  $("empty-state").hidden = config.processes.length > 0;
  $("stat-total").textContent = config.processes.length;
  $("stat-running").textContent = running;
  $("stat-problems").textContent = problems;
  $("stat-restarts").textContent = restarts;
  updateTooltip(running);
}

let lastTooltip = null;
function updateTooltip(running) {
  const text = status.service_state === "running"
    ? t("tray.tooltip", { running, total: config.processes.filter((p) => p.enabled).length })
    : t("tray.tooltipStopped");
  if (text === lastTooltip) return;
  lastTooltip = text;
  invoke("tray_set_tooltip", { text }).catch(() => {});
}

// ------------------------------------------------------------------ process actions

async function onCardClick(event) {
  const target = event.target.closest("[data-action]");
  if (!target) return;
  const card = target.closest(".process-card");
  const id = card.dataset.id;
  const proc = config.processes.find((p) => p.id === id);
  if (!proc) return;
  const action = target.dataset.action;
  // The enable switch is handled by its change event, not by click.
  if (action === "toggle" && event.type !== "change") return;

  try {
    if (action === "edit") return openEditor(proc);
    if (action === "delete") {
      const yes = await confirmDialog(
        t("process.confirmDeleteTitle", { name: proc.name }),
        t("process.confirmDelete"),
        t("common.delete"),
      );
      if (!yes) return;
      await saveConfig({ ...config, processes: config.processes.filter((p) => p.id !== id) });
      toast(t("process.deleted"));
      return;
    }
    if (action === "toggle") {
      const enabled = target.checked;
      await saveConfig({
        ...config,
        processes: config.processes.map((p) => (p.id === id ? { ...p, enabled } : p)),
      });
      return;
    }
    if (["restart", "stop", "start"].includes(action)) {
      await busy(target, () => invoke("process_action", { id, action }));
      const key = { restart: "process.restarted", stop: "process.stopped", start: "process.started" }[action];
      toast(t(key, { name: proc.name }));
      await refreshStatus();
    }
  } catch (e) {
    toastError(e);
    await loadConfig();
  }
}

// ------------------------------------------------------------------ editor

function selectedRunAs() {
  return document.querySelector('input[name="run_as"]:checked').value;
}

function updateRunAsFields() {
  const runAs = selectedRunAs();
  document.querySelectorAll(".user-only").forEach((el) => { el.hidden = runAs !== "user"; });
  document.querySelectorAll(".session-only").forEach((el) => { el.hidden = runAs !== "session"; });
  $("p-pass-help").textContent = editingHasPassword ? t("form.passwordKeep") : t("form.passwordNew");
}

function openEditor(proc) {
  editingId = proc ? proc.id : null;
  editingHasPassword = !!(proc && proc.has_password);
  $("modal-title").textContent = proc ? t("form.editTitle") : t("form.addTitle");
  $("p-name").value = proc ? proc.name : "";
  $("p-path").value = proc ? proc.path : "";
  $("p-args").value = proc ? proc.args || "" : "";
  $("p-workdir").value = proc ? proc.work_dir || "" : "";
  $("p-user").value = proc && proc.username
    ? (proc.domain ? `${proc.domain}\\${proc.username}` : proc.username)
    : "";
  $("p-pass").value = "";
  $("p-delay").value = proc ? proc.restart_delay_secs : 5;
  $("p-enabled").checked = proc ? proc.enabled : true;
  $("p-elevated").checked = !!(proc && proc.elevated);
  const runAs = proc ? proc.run_as : "session";
  document.querySelectorAll('input[name="run_as"]').forEach((r) => { r.checked = r.value === runAs; });
  $("form-error").hidden = true;
  $("p-path-warn").hidden = true;
  updateRunAsFields();
  $("modal-overlay").classList.add("open");
  setTimeout(() => $("p-name").focus(), 50);
}

function closeEditor() {
  $("modal-overlay").classList.remove("open");
}

async function checkPath() {
  const path = $("p-path").value.trim();
  if (!path || !TAURI) { $("p-path-warn").hidden = true; return; }
  try {
    $("p-path-warn").hidden = await invoke("path_exists", { path });
  } catch { /* ignore */ }
}

async function browse(target, directory) {
  if (!TAURI || !TAURI.dialog) return;
  const options = directory
    ? { directory: true }
    : { filters: [
        { name: t("form.exeFilter"), extensions: ["exe", "bat", "cmd", "com"] },
        { name: t("form.allFilter"), extensions: ["*"] },
      ] };
  const picked = await TAURI.dialog.open({ multiple: false, ...options });
  if (typeof picked === "string") {
    $(target).value = picked;
    if (target === "p-path") {
      if (!$("p-name").value.trim()) {
        $("p-name").value = picked.split(/[\\/]/).pop().replace(/\.[^.]+$/, "");
      }
      checkPath();
    }
  }
}

function formError(message) {
  $("form-error").textContent = message;
  $("form-error").hidden = false;
}

async function submitEditor(event) {
  event.preventDefault();
  const runAs = selectedRunAs();
  const name = $("p-name").value.trim();
  const path = $("p-path").value.trim();
  let userRaw = $("p-user").value.trim();
  const password = $("p-pass").value;
  if (!name) return formError(t("form.errName"));
  if (!path) return formError(t("form.errPath"));
  let domain = null, username = null;
  if (runAs === "user") {
    if (!userRaw) return formError(t("form.errUser"));
    if (!password && !editingHasPassword) return formError(t("form.errPass"));
    const slash = userRaw.indexOf("\\");
    if (slash > 0) { domain = userRaw.slice(0, slash); username = userRaw.slice(slash + 1); }
    else { username = userRaw; }
  }
  const proc = {
    id: editingId || newId(),
    name,
    path,
    args: $("p-args").value.trim() || null,
    work_dir: $("p-workdir").value.trim() || null,
    run_as: runAs,
    domain,
    username,
    enabled: $("p-enabled").checked,
    restart_delay_secs: Math.min(3600, Math.max(1, parseInt($("p-delay").value, 10) || 5)),
    elevated: runAs === "session" && $("p-elevated").checked,
    has_password: editingHasPassword,
    password: password || null,
  };
  const processes = editingId
    ? config.processes.map((p) => (p.id === editingId ? proc : p))
    : [...config.processes, proc];
  try {
    await saveConfig({ ...config, processes });
    closeEditor();
    toast(t("process.saved"));
  } catch (e) {
    formError(String(e));
  }
}

// ------------------------------------------------------------------ service

async function serviceAction(action, button) {
  if (action === "stop") {
    const yes = await confirmDialog(t("service.stop") + "?", t("service.confirmStop"), t("common.stop"));
    if (!yes) return;
  }
  try {
    await busy(button, () => invoke("service_control", { action }));
    toast(t({ start: "service.started", stop: "service.stoppedToast", restart: "service.restarted" }[action]));
  } catch (e) {
    toastError(e);
  }
  await refreshStatus();
}

// ------------------------------------------------------------------ logs

async function refreshLogs() {
  try {
    const text = await invoke("read_log", { lines: 800 });
    const view = $("log-view");
    const atBottom = view.scrollTop + view.clientHeight >= view.scrollHeight - 30;
    view.textContent = text || t("logs.empty");
    if (atBottom) view.scrollTop = view.scrollHeight;
  } catch (e) {
    $("log-view").textContent = t("common.error", { error: e });
  }
}

// ------------------------------------------------------------------ navigation

let currentView = "dashboard";
function showView(name) {
  currentView = name;
  document.querySelectorAll(".nav-item").forEach((b) => b.classList.toggle("active", b.dataset.view === name));
  document.querySelectorAll(".view").forEach((v) => v.classList.toggle("active", v.id === `view-${name}`));
  if (name === "logs") refreshLogs();
  if (name === "settings") refreshAutostart();
}

async function refreshAutostart() {
  try {
    $("set-autostart").checked = await invoke("get_autostart");
  } catch { /* ignore */ }
}

// ------------------------------------------------------------------ init

window.addEventListener("DOMContentLoaded", async () => {
  applyI18n();
  $("set-lang").value = lang;

  document.querySelectorAll(".nav-item").forEach((b) => b.addEventListener("click", () => showView(b.dataset.view)));
  $("btn-add").addEventListener("click", () => openEditor(null));
  $("btn-add-empty").addEventListener("click", () => openEditor(null));
  $("process-list").addEventListener("click", onCardClick);
  $("process-list").addEventListener("change", (e) => {
    if (e.target.dataset.action === "toggle") onCardClick(e);
  });

  $("process-form").addEventListener("submit", submitEditor);
  $("modal-cancel").addEventListener("click", closeEditor);
  $("p-path").addEventListener("change", checkPath);
  $("p-path-browse").addEventListener("click", () => browse("p-path", false));
  $("p-workdir-browse").addEventListener("click", () => browse("p-workdir", true));
  document.querySelectorAll('input[name="run_as"]').forEach((r) => r.addEventListener("change", updateRunAsFields));

  $("confirm-yes").addEventListener("click", () => closeConfirm(true));
  $("confirm-no").addEventListener("click", () => closeConfirm(false));
  document.addEventListener("keydown", (e) => {
    if (e.key !== "Escape") return;
    if ($("confirm-overlay").classList.contains("open")) closeConfirm(false);
    else if ($("modal-overlay").classList.contains("open")) closeEditor();
  });

  $("svc-start").addEventListener("click", (e) => serviceAction("start", e.currentTarget));
  $("svc-stop").addEventListener("click", (e) => serviceAction("stop", e.currentTarget));
  $("svc-restart").addEventListener("click", (e) => serviceAction("restart", e.currentTarget));

  $("logs-refresh").addEventListener("click", refreshLogs);
  for (const id of ["logs-open", "set-open-folder"]) {
    $(id).addEventListener("click", () => invoke("open_data_dir").catch(toastError));
  }

  $("set-lang").addEventListener("change", (e) => {
    lang = e.target.value;
    localStorage.setItem("lang", lang);
    applyI18n();
    render();
  });
  $("set-autostart").addEventListener("change", async (e) => {
    const wanted = e.target.checked;
    try {
      const now = await invoke("set_autostart", { enabled: wanted });
      e.target.checked = now;
      toast(t(now ? "settings.autostartOn" : "settings.autostartOff"));
    } catch (err) {
      toastError(err);
      refreshAutostart();
    }
  });
  $("set-quit").addEventListener("click", () => invoke("quit_app").catch(toastError));
  if (TAURI && TAURI.event) {
    TAURI.event.listen("autostart-changed", (ev) => { $("set-autostart").checked = !!ev.payload; });
    TAURI.event.listen("tray-error", (ev) => toastError(ev.payload));
  }

  $("set-interval-save").addEventListener("click", async () => {
    const value = Math.min(60, Math.max(1, parseInt($("set-interval").value, 10) || 2));
    try {
      await saveConfig({ ...config, check_interval_secs: value });
      toast(t("settings.saved"));
    } catch (e) {
      toastError(e);
    }
  });

  try {
    const info = await invoke("app_info");
    $("app-version").textContent = `v${info.version}`;
    $("info-version").textContent = info.version;
    $("info-config").textContent = info.config_path;
    $("info-logs").textContent = info.log_dir;
  } catch { /* ignore */ }

  await loadConfig();
  await refreshStatus();
  setInterval(refreshStatus, 2000);
  setInterval(() => {
    if (currentView === "logs" && $("logs-auto").checked) refreshLogs();
  }, 3000);
});

// ------------------------------------------------------------------ browser preview
// Lets the UI be opened in a normal browser (outside Tauri) with demo data.

function mockInvoke(cmd, args = {}) {
  const m = (window.__mock ||= {
    config: {
      check_interval_secs: 2,
      processes: [
        { id: "1", name: "Servidor POS", path: "C:\\POS\\pos-server.exe", args: "--port 8080", work_dir: null,
          run_as: "system", domain: null, username: null, enabled: true, restart_delay_secs: 5, has_password: false },
        { id: "2", name: "Kiosko", path: "C:\\Kiosk\\kiosk.exe", args: null, work_dir: null,
          run_as: "session", domain: null, username: null, enabled: true, restart_delay_secs: 5, has_password: false, elevated: true },
        { id: "3", name: "Sincronizador", path: "C:\\Sync\\sync.exe", args: null, work_dir: null,
          run_as: "user", domain: "CORP", username: "svc_sync", enabled: true, restart_delay_secs: 10, has_password: true },
        { id: "4", name: "Reportes", path: "C:\\Reports\\reports.exe", args: null, work_dir: null,
          run_as: "system", domain: null, username: null, enabled: false, restart_delay_secs: 5, has_password: false },
      ],
    },
    paused: new Set(),
    svc: "running",
  });
  const now = Math.floor(Date.now() / 1000);
  const fake = {
    get_config: () => structuredClone(m.config),
    save_config: () => { m.config = structuredClone(args.config); },
    get_status: () => ({
      service_state: m.svc,
      reachable: m.svc === "running",
      service_version: "1.0.0",
      processes: m.svc !== "running" ? [] : m.config.processes.map((p, i) => ({
        id: p.id, name: p.name,
        state: !p.enabled ? "disabled" : m.paused.has(p.id) ? "paused"
          : ["running", "running", "backoff", "running"][i % 4],
        pid: i === 2 || m.paused.has(p.id) ? null : 4100 + i * 12,
        started_at: i === 2 ? null : now - 3600 * (i + 1) - 125,
        restarts: [0, 2, 7, 0][i % 4],
        last_exit_code: i === 2 ? 3221225477 : null,
        last_error: i === 2 ? "LogonUser: The user name or password is incorrect. (0x8007052E)" : null,
        next_attempt_at: i === 2 ? now + 40 : null,
      })),
    }),
    service_control: () => { m.svc = args.action === "stop" ? "stopped" : "running"; },
    process_action: () => { if (args.action === "stop") m.paused.add(args.id); else m.paused.delete(args.id); },
    read_log: () => "2026-12-05 10:00:00 INFO  WatchDogPro 1.0.0 starting\n2026-12-05 10:00:00 INFO  loaded config: 4 process(es)\n2026-12-05 10:00:01 INFO  Servidor POS: started (pid 4100)",
    open_data_dir: () => {},
    path_exists: () => true,
    get_autostart: () => !!m.autostart,
    set_autostart: () => { m.autostart = args.enabled; return m.autostart; },
    tray_set_labels: () => {},
    tray_set_tooltip: () => {},
    quit_app: () => {},
    app_info: () => ({ version: "1.0.0", config_path: "C:\\ProgramData\\WatchDogPro\\config.json",
      log_dir: "C:\\ProgramData\\WatchDogPro\\logs", data_dir: "C:\\ProgramData\\WatchDogPro" }),
  };
  return new Promise((resolve) => setTimeout(() => resolve(fake[cmd] ? fake[cmd]() : null), 80));
}
