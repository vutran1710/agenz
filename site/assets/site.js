// Tabs (install commands, code samples) and the route map's replay button.

for (const group of document.querySelectorAll("[data-tabs]")) {
  const tabs = [...group.querySelectorAll('[role="tab"]')];
  const select = (tab) => {
    for (const t of tabs) {
      const on = t === tab;
      t.setAttribute("aria-selected", String(on));
      t.tabIndex = on ? 0 : -1;
      document.getElementById(t.getAttribute("aria-controls")).hidden = !on;
    }
  };
  for (const tab of tabs) {
    tab.addEventListener("click", () => select(tab));
    tab.addEventListener("keydown", (e) => {
      const i = tabs.indexOf(tab);
      const next = { ArrowRight: i + 1, ArrowLeft: i - 1, Home: 0, End: tabs.length - 1 }[e.key];
      if (next === undefined) return;
      e.preventDefault();
      const t = tabs[(next + tabs.length) % tabs.length];
      select(t);
      t.focus();
    });
  }
}

const ride = document.getElementById("ride");
const replay = document.querySelector(".replay");
if (ride && replay && !matchMedia("(prefers-reduced-motion: reduce)").matches) {
  ride.addEventListener("endEvent", () => { replay.hidden = false; });
  replay.addEventListener("click", () => {
    replay.hidden = true;
    ride.beginElement();
  });
}
