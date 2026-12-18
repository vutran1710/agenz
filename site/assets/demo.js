// The landing page demo: plays back a recorded run of the refund-desk agent
// (assets/demo-run.js, written by site/record_demo.py). A customer's message starts the
// run, the train follows it along the route map while its events stream in below, and
// at `decide` the run pauses until the visitor answers. Nothing here invents an event;
// it only paces the recorded ones so they can be watched.

(() => {
  const root = document.querySelector("[data-demo]");
  const D = window.AGENZ_DEMO;
  if (!root || !D) return;

  const reduce = matchMedia("(prefers-reduced-motion: reduce)").matches;
  const $ = (sel) => root.querySelector(sel);
  const chat = $(".chat");
  const log = $(".events");
  const field = $(".field");
  const typed = $(".field .typed");
  const send = $(".send");
  const form = $(".composer");
  const replay = $(".replay");
  const svg = $(".route-map svg");
  const train = svg.querySelector(".train");
  const note = svg.querySelector(".ask-note");
  const NOTE = note.textContent;
  const stops = {};
  for (const g of svg.querySelectorAll("[data-step]")) stops[g.dataset.step] = g;
  const trails = {};
  for (const p of svg.querySelectorAll(".trail")) trails[p.dataset.to] = p;
  const LINE = { refund: "approve", approved: "approve", rejected: "reject" };

  // Milliseconds to hold after each kind of event, so a person can follow it.
  const HOLD = reduce
    ? { call: 250, run_started: 250, step_started: 250, tool_called: 450, state_updated: 350, step_ended: 200, ask_pending: 300, run_ended: 0 }
    : { call: 450, run_started: 550, step_started: 450, tool_called: 1000, state_updated: 750, step_ended: 380, ask_pending: 500, run_ended: 0 };
  const AUTO_ANSWER_MS = 6500;

  const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
  const el = (tag, cls, text) => {
    const n = document.createElement(tag);
    if (cls) n.className = cls;
    if (text != null) n.textContent = text;
    return n;
  };

  // JSON as the stream carries it, with long strings cut short.
  const fmt = (v, max = 34) => {
    if (typeof v === "string") return JSON.stringify(v.length > max ? v.slice(0, max - 1).trimEnd() + "…" : v);
    if (Array.isArray(v)) return `[${v.map((x) => fmt(x, max)).join(", ")}]`;
    if (v && typeof v === "object") return `{${Object.entries(v).map(([k, x]) => `${JSON.stringify(k)}: ${fmt(x, max)}`).join(", ")}}`;
    return String(v);
  };

  // --- the event log -------------------------------------------------------------------
  const step = (name) => [name, `s-${LINE[name] || "main"}`];
  function line(type, parts, cls) {
    log.querySelector(".idle")?.remove();
    const li = el("li", cls);
    const d = el("span", "d");
    for (const part of [].concat(parts)) d.append(typeof part === "string" ? part : el("span", part[1], part[0]));
    li.append(el("span", "t", type), d);
    if (!reduce) li.classList.add("new");
    log.append(li);
    log.scrollTop = log.scrollHeight;
  }
  function logEvent(ev) {
    switch (ev.type) {
      case "run_started": return line(ev.type, `${ev.agent}, run ${ev.run_id.slice(0, 8)}`);
      case "step_started":
      case "step_ended": return line(ev.type, [step(ev.step)]);
      case "tool_called": return line(ev.type, [`${ev.tool}(${fmt(ev.input)}) → ${fmt(ev.output)}`]);
      case "state_updated": return line(ev.type, `${ev.field} = ${fmt(ev.value)}`);
      case "ask_pending": return line(ev.type, `${ev.request.key}: ${fmt(ev.request.question, 60)}`);
      case "run_ended": {
        const r = ev.result;
        return line(ev.type, r.status === "paused" ? "paused, checkpoint saved" : `${r.status}, output ${fmt(r.output, 24)}`);
      }
      default: return line(ev.type, "");
    }
  }

  // --- the route map -------------------------------------------------------------------
  let at = null;
  const place = (x, y) => train.setAttribute("transform", `translate(${x} ${y})`);
  const ease = (k) => (k < 0.5 ? 4 * k * k * k : 1 - Math.pow(-2 * k + 2, 3) / 2);

  async function moveTo(name) {
    if (name === at) return;
    const path = trails[name];
    if (!path) {
      // The entry stop: the train appears there.
      const c = stops[name].querySelector("circle");
      place(+c.getAttribute("cx"), +c.getAttribute("cy"));
      train.style.visibility = "visible";
      at = name;
      return;
    }
    const len = path.getTotalLength();
    const dur = reduce ? 0 : 300 + len * 3.4;
    path.style.opacity = "1";
    await new Promise((done) => {
      const t0 = performance.now();
      const frame = (now) => {
        const k = dur ? Math.min(1, (now - t0) / dur) : 1;
        const e = ease(k);
        const pt = path.getPointAtLength(e * len);
        place(pt.x, pt.y);
        path.style.strokeDashoffset = String(1 - e);
        if (k < 1) requestAnimationFrame(frame);
        else done();
      };
      requestAnimationFrame(frame);
    });
    at = name;
  }

  // --- your app ------------------------------------------------------------------------
  let working = null;
  function setWorking(on) {
    if (on && !working) {
      working = el("li", "working");
      working.setAttribute("aria-label", "The agent is working");
      working.append(el("i"), el("i"), el("i"));
      chat.append(working);
    } else if (!on && working) {
      working.remove();
      working = null;
    }
  }

  async function typeMessage(text) {
    field.classList.add("active", "has-text");
    if (reduce) {
      typed.textContent = text;
      return;
    }
    for (let i = 1; i <= text.length; i++) {
      typed.textContent = text.slice(0, i);
      await sleep(text[i - 1] === " " ? 70 : 38);
    }
  }

  // The question card. Resolves with the branch the visitor (or the countdown) picks.
  function askCard(request, draft, auto) {
    const card = el("li", "ask");
    card.append(el("p", "from", `The run paused at ${request.step} and asks you`), el("p", "q", request.question));
    if (draft) {
      const d = el("p", "draft");
      d.append(el("b", null, "Drafted reply"), draft);
      card.append(d);
    }
    const row = el("div", "choices");
    const hint = el("p", "hint", "The run is saved while it waits. Answer to resume it.");
    const buttons = {};
    let resolve;
    const picked = new Promise((r) => (resolve = r));
    const choose = (branch) => {
      if (card.classList.contains("answered")) return;
      card.classList.add("answered");
      for (const [b, btn] of Object.entries(buttons)) {
        btn.disabled = true;
        btn.classList.remove("counting");
        btn.setAttribute("aria-pressed", String(b === branch));
      }
      resolve(branch);
    };
    for (const c of request.choices) {
      const branch = String(c.value).toLowerCase();
      if (!D[branch]) continue;
      const label = c.label === c.value ? c.label.charAt(0).toUpperCase() + c.label.slice(1) : c.label;
      const b = el("button", `choice ${branch}`, label);
      b.type = "button";
      b.setAttribute("aria-pressed", "false");
      b.addEventListener("click", () => choose(branch));
      b.addEventListener("animationend", () => choose(branch));
      buttons[branch] = b;
      row.append(b);
    }
    card.append(row, hint);
    setWorking(false);
    chat.append(card);
    return {
      startCountdown() {
        if (reduce || !buttons[auto]) return;
        buttons[auto].style.setProperty("--wait", `${AUTO_ANSWER_MS}ms`);
        buttons[auto].classList.add("counting");
      },
      picked,
      answered(text) { hint.textContent = text; },
    };
  }

  // --- one playback --------------------------------------------------------------------
  const state = {};
  let runs = 0;

  function reset() {
    chat.replaceChildren();
    working = null;
    log.replaceChildren(el("li", "idle", "The run’s events appear here as it emits them."));
    for (const g of Object.values(stops)) g.classList.remove("visited", "waiting", "reached");
    for (const p of Object.values(trails)) {
      p.style.opacity = "0";
      p.style.strokeDashoffset = "1";
    }
    train.style.visibility = "hidden";
    note.classList.remove("show");
    note.textContent = NOTE;
    at = null;
    typed.textContent = "";
    field.classList.remove("active", "has-text");
    for (const k of Object.keys(state)) delete state[k];
  }

  async function show(ev) {
    if (ev.type === "step_started") await moveTo(ev.step);
    logEvent(ev);
    switch (ev.type) {
      case "state_updated":
        state[ev.field] = ev.value;
        break;
      case "step_ended":
        stops[ev.step]?.classList.add("visited");
        break;
      case "ask_pending":
        stops[ev.request.step]?.classList.add("waiting");
        state.ask = ev.request;
        break;
      case "run_ended":
        if (ev.result.status === "paused") {
          note.textContent = "paused, waiting for an answer";
          note.classList.add("show");
        } else {
          stops[at]?.classList.add("reached");
          setWorking(false);
          const reply = el("li", "msg agent", ev.result.output.reply);
          reply.append(el("span", "out", `refunded: ${ev.result.output.refunded}`));
          chat.append(reply);
        }
        break;
    }
    await sleep(HOLD[ev.type] ?? 300);
  }

  async function play() {
    runs += 1;
    replay.hidden = true;
    send.disabled = true;
    reset();
    await sleep(reduce ? 0 : 500);
    await typeMessage(D.input);
    await sleep(reduce ? 150 : 450);

    send.classList.add("pressed");
    await sleep(160);
    send.classList.remove("pressed");
    field.classList.remove("active", "has-text");
    typed.textContent = "";
    chat.append(el("li", "msg customer", D.input));
    line("app", `desk.stream(${fmt(D.input, 21)}, context=${fmt(D.context)})`, "call");
    setWorking(true);
    await sleep(HOLD.call);

    let card = null;
    for (const ev of D.start) {
      if (ev.type === "ask_pending") card = askCard(ev.request, state.draft, runs % 2 ? "approve" : "reject");
      await show(ev);
    }
    card.startCountdown();
    const branch = await card.picked;
    const answer = D[branch].find((e) => e.type === "state_updated" && e.field === state.ask.step)?.value;
    card.answered(answer?.reject ? `Rejected: ${answer.reject.reason}.` : "Approved.");
    stops.decide.classList.remove("waiting");
    note.classList.remove("show");
    note.textContent = NOTE;
    line("app", `desk.resume(run, {${JSON.stringify(state.ask.key)}: ${fmt(answer)}})`, "call");
    setWorking(true);
    await sleep(HOLD.call);
    for (const ev of D[branch]) await show(ev);

    replay.hidden = false;
  }

  form.addEventListener("submit", (e) => e.preventDefault());
  replay.addEventListener("click", () => play());

  if (reduce) {
    // No autoplay: the message is ready and Send starts the run.
    typed.textContent = D.input;
    field.classList.add("has-text");
    send.disabled = false;
    form.addEventListener("submit", () => { if (!send.disabled) play(); });
    return;
  }
  const io = new IntersectionObserver((entries) => {
    if (entries.some((e) => e.isIntersecting)) {
      io.disconnect();
      play();
    }
  }, { threshold: 0.35 });
  io.observe(root);
})();
