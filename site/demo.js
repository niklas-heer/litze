const byId = (id) => document.getElementById(id);
const retry = byId("retry");
const trace = byId("trace");
const fix = byId("fix");
let separate = false;

function combine() {
  const shipments = new Set();
  const attempts = retry.checked ? 2 : 1;
  for (let attempt = 1; attempt <= attempts; attempt++) {
    const shipmentId = trace.checked && !separate ? "42-" + attempt : "42";
    shipments.add(shipmentId);
  }
  const duplicate = shipments.size > 1;
  byId("first").textContent = "Shipment " + shipments.values().next().value;
  byId("extra").hidden = !duplicate;
  byId("quantity").textContent = duplicate ? "2 boxes packed" : "1 box packed";
  byId("verdict").textContent = duplicate ? "✕ Fail" : "✓ Pass";
  byId("verdict").classList.toggle("pass", !duplicate);
  byId("policy").textContent = separate
    ? "Give each attempt its own trace ID"
    : "Give each request a new ID";
  fix.textContent = separate ? "Undo the fix" : "Try the fix";
  byId("why").textContent = duplicate
    ? "The shop uses one ID for both logging and shipping. The retry gets a new ID, so the warehouse thinks it’s a second order."
    : !retry.checked
      ? "The shop sends the order once. The warehouse packs one box, but the shop never gets confirmation."
      : trace.checked
        ? "Each attempt has its own trace ID. The shipment ID stays the same, so the warehouse recognizes the retry and skips the second box."
        : "Both attempts use the same shipment ID. The warehouse recognizes the retry and skips the second box.";
}
retry.addEventListener("change", combine);
trace.addEventListener("change", combine);
fix.addEventListener("click", () => {
  retry.checked = trace.checked = true;
  separate = !separate;
  combine();
});
byId("reset").addEventListener("click", () => {
  retry.checked = trace.checked = true;
  separate = false;
  combine();
});
window.addEventListener("pageshow", combine);
combine();
byId("selection").disabled = false;
