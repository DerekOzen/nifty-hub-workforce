(async () => {
  try {
    const p = await call("get_policy");
    $("text").textContent = p.text || "(Your administrator has not added policy text.)";
    $("version").textContent = p.version ? `Policy version ${p.version}.` : "";
    $("accept").disabled = false;
  } catch (e) {
    $("text").textContent = "";
    show("msg", e, "err");
  }
  $("accept").addEventListener("click", async () => {
    $("accept").disabled = true;
    show("msg", "Saving...");
    try {
      await call("accept_policy");
      call("close_window");
    } catch (e) {
      show("msg", e, "err");
      $("accept").disabled = false;
    }
  });
  $("decline").addEventListener("click", async () => {
    await call("decline_policy");
    call("close_window");
  });
})();
