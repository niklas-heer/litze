const byId = id => document.getElementById(id);
function combine() {
  const attempts = byId("a").checked ? 3 : 2;
  const seconds = byId("b").checked ? 3 : 2;
  const total = attempts * seconds;
  byId("formula").textContent = attempts + " attempts × " + seconds + "s";
  byId("total").textContent = total + "s";
  byId("used").style.width = (total / 9 * 100) + "%";
  byId("verdict").textContent = total > 6
    ? "Fail. The files merge cleanly, but the client can wait 3s too long."
    : total === 6 ? "Pass. This edit uses all six seconds."
    : "Pass. The original settings leave two seconds to spare.";
}
document.querySelector("fieldset").addEventListener("change", combine);
window.addEventListener("pageshow", combine);
combine();
