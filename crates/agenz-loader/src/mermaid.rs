//! Mermaid flowchart of a program: default edges, case labels, parallel groups and
//! their joins, and the `max_runs` bound of each step in a cycle.

use std::fmt::Write as _;

use agenz_model::{Action, Next, OnError, OnMax, Program, ReadyKind, SayHook, Step, Target};

/// `tells customer, lead`: who a hook list tells.
fn tells(says: &[SayHook]) -> Option<String> {
    let mut who: Vec<&str> = vec![];
    for h in says {
        if !who.contains(&h.to.as_str()) {
            who.push(&h.to);
        }
    }
    (!who.is_empty()).then(|| format!("tells {}", who.join(", ")))
}

fn esc(s: &str) -> String {
    s.replace('"', "#quot;")
}

fn node_id(step: &str) -> String {
    format!("s_{step}")
}

const END: &str = "end_((end))";

fn node(id: &str, step: &Step) -> String {
    let mut label = format!("{id}<br/><i>{}</i>", step.kind_name());
    if let Some(m) = &step.max_runs {
        let _ = write!(label, "<br/>max {} runs", m.max);
    }
    let hooks: Vec<SayHook> = step.say_before.iter().chain(&step.say).cloned().collect();
    if let Some(t) = tells(&hooks) {
        let _ = write!(label, "<br/>{t}");
    }
    let l = esc(&label);
    match &step.action {
        Action::Route => format!("{{\"{l}\"}}"),
        Action::Ready(r) => match r.kind.kind() {
            ReadyKind::Classify | ReadyKind::Guard => format!("{{\"{l}\"}}"),
            ReadyKind::Extract | ReadyKind::Reply | ReadyKind::Summarize => format!("[\"{l}\"]"),
        },
        Action::Ask(_) => format!("[/\"{l}\"/]"),
        Action::Tool(_) => format!("[[\"{l}\"]]"),
        Action::Return { .. } => format!("([\"{l}\"])"),
        Action::Prompt(_) | Action::Run(_) => format!("[\"{l}\"]"),
    }
}

/// Render `program` as a Mermaid `flowchart TD`.
pub fn graph(program: &Program) -> String {
    let mut out = String::from("flowchart TD\n");
    let _ = writeln!(out, "  start([\"{}\"]) --> {}", esc(&program.name), node_id(program.first_step().as_str()));
    for (id, step) in &program.steps {
        let _ = writeln!(out, "  {}{}", node_id(id.as_str()), node(id.as_str(), step));
    }
    let edge = |out: &mut String, from: &str, t: &Target, label: Option<&str>| {
        let lbl = |l: Option<&str>| l.map(|l| format!("|\"{}\"|", esc(l))).unwrap_or_default();
        match t {
            Target::Step { step } => {
                let _ = writeln!(out, "  {} -->{} {}", node_id(from), lbl(label), node_id(step.as_str()));
            }
            Target::End => {
                let _ = writeln!(out, "  {} -->{} {END}", node_id(from), lbl(label));
            }
            Target::Parallel { branches, join, .. } => {
                let tag = match label {
                    Some(l) => format!("{l} · parallel"),
                    None => "parallel".into(),
                };
                for b in branches {
                    let _ = writeln!(out, "  {} ==>|\"{}\"| {}", node_id(from), esc(&tag), node_id(b.as_str()));
                }
                if !join.as_str().is_empty() {
                    let _ = writeln!(out, "  {} -. \"joins at\" .-> {}", node_id(from), node_id(join.as_str()));
                }
            }
        }
    };
    for (id, step) in &program.steps {
        let from = id.as_str();
        if matches!(step.action, Action::Return { .. }) {
            let _ = writeln!(out, "  {} --> {END}", node_id(from));
        } else {
            match &step.next {
                Next::Default { to: Some(t) } => edge(&mut out, from, &Target::step(t.clone()), None),
                Next::Default { to: None } => edge(&mut out, from, &Target::End, None),
                Next::To { target } => edge(&mut out, from, target, None),
                Next::Cases { cases } => {
                    for c in cases {
                        let label = match tells(&c.say) {
                            Some(t) => format!("{} ({t})", c.label),
                            None => c.label.clone(),
                        };
                        edge(&mut out, from, &c.target, Some(&label));
                    }
                }
            }
        }
        if let OnError::Goto(t) = &step.on_error {
            let label = match tells(&step.on_error_say) {
                Some(w) => format!("on error ({w})"),
                None => "on error".into(),
            };
            let _ = writeln!(out, "  {} -. \"{}\" .-> {}", node_id(from), esc(&label), node_id(t.as_str()));
        }
        if let Some(m) = &step.max_runs {
            match &m.on_max {
                OnMax::Goto(t) => {
                    let _ =
                        writeln!(out, "  {} -. \"after {} runs\" .-> {}", node_id(from), m.max, node_id(t.as_str()));
                }
                OnMax::Stop => {
                    let _ = writeln!(out, "  {} -. \"after {} runs: stop\" .-> {END}", node_id(from), m.max);
                }
                OnMax::Fail => {}
            }
        }
    }
    out
}
