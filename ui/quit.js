$("cancel").addEventListener("click", () => call("close_window"));
$("stay").addEventListener("click", () => call("quit_choice", { choice: "stay" }));
$("off").addEventListener("click", async () => {
  $("off").disabled = true;
  show("msg", "Clocking off...");
  await call("quit_choice", { choice: "clock_off" });
});
