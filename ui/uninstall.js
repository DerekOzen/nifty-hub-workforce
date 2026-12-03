$("cancel").addEventListener("click", () => call("close_window"));
$("go").addEventListener("click", async () => {
  $("go").disabled = true;
  $("cancel").disabled = true;
  show("msg", "Removing...");
  try {
    await call("uninstall_app");
  } catch (e) {
    show("msg", e, "err");
    $("go").disabled = false;
    $("cancel").disabled = false;
  }
});
