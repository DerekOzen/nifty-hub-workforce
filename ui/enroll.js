(async () => {
  const device = $("device");
  const code = $("code");
  const submit = $("submit");

  try {
    const info = await call("get_setup_info");
    device.value = info.device_name || "";
  } catch (_) { /* leave blank */ }
  code.focus();

  // Format as WF-XXXX-XXXX while typing.
  code.addEventListener("input", () => {
    const raw = code.value.toUpperCase().replace(/[^A-Z0-9]/g, "");
    let body = raw.startsWith("WF") ? raw.slice(2) : raw;
    body = body.slice(0, 8);
    let out = "WF";
    if (body.length) out += "-" + body.slice(0, 4);
    if (body.length > 4) out += "-" + body.slice(4);
    code.value = raw.length ? out : "";
  });

  async function go() {
    if (!/^WF-[A-Z0-9]{4}-[A-Z0-9]{4}$/.test(code.value)) {
      show("msg", "Enter the full code, for example WF-7K2M-QP4D.", "err");
      return;
    }
    submit.disabled = true;
    show("msg", "Connecting to Nifty Hub...");
    try {
      const name = await call("enroll", { code: code.value, deviceName: device.value });
      $("form-view").classList.add("hidden");
      $("done-view").classList.remove("hidden");
      $("done-title").textContent = name ? `You're set up, ${name}.` : "You're set up.";
      submit.classList.add("hidden");
      $("clockon").classList.remove("hidden");
    } catch (e) {
      show("msg", e, "err");
      submit.disabled = false;
    }
  }

  submit.addEventListener("click", go);
  code.addEventListener("keydown", (e) => { if (e.key === "Enter") go(); });
  $("cancel").addEventListener("click", () => call("close_window"));
  $("clockon").addEventListener("click", async () => {
    $("clockon").disabled = true;
    try {
      await call("clock_on_now");
      call("close_window");
    } catch (e) {
      show("msg2", e, "err");
      $("clockon").disabled = false;
    }
  });
})();
