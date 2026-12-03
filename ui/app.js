// Shared helpers. Tauri injects window.__TAURI__ (app.withGlobalTauri).
const $ = (id) => document.getElementById(id);
const call = (cmd, args) => window.__TAURI__.core.invoke(cmd, args || {});
function show(id, text, kind) {
  const el = $(id);
  el.textContent = String(text || "");
  el.className = "msg" + (kind ? " " + kind : "");
}
