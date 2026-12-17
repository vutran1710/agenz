//! Mermaid flowchart of a program: steps, cases, calls and loop limits.

use std::fmt::Write as _;

use agenz_model::{OnLimit, Program, StepKind, Target};

fn esc(s: &str) -> String {
    s.replace('"', "#quot;")
}

fn node_id(step: &str) -> String {
    format!("s_{step}")
}

/// Render `program` as a Mermaid `flowchart TD`.
pub fn graph(program: &Program) -> String {
    let mut out = String::from("flowchart TD\n");
    let mut uses_end = false;
    let mut uses_ret = false;
    let _ = writeln!(out, "  start([\"{}\"]) --> {}", esc(&program.name), node_id(program.entry.as_str()));
    for (id, step) in &program.steps {
        let mut label = format!("{id}<br/><i>{}</i>", step.type_name());
        if let Some(l) = &step.loop_spec {
            let _ = write!(label, "<br/>max {} visits", l.max_visits);
        }
        let shape = match &step.kind {
            StepKind::Match(_) | StepKind::Classify(_) => format!("{{\"{}\"}}", esc(&label)),
            StepKind::Parallel(_) | StepKind::Map(_) => format!("[[\"{}\"]]", esc(&label)),
            StepKind::End(_) => format!("([\"{}\"])", esc(&label)),
            _ => format!("[\"{}\"]", esc(&label)),
        };
        let _ = writeln!(out, "  {}{shape}", node_id(id.as_str()));
    }
    let mut edge = |out: &mut String, from: &str, t: &Target, label: Option<&str>| {
        let lbl = |l: Option<&str>| l.map(|l| format!("|\"{}\"|", esc(l))).unwrap_or_default();
        match t {
            Target::Step { step } => {
                let _ = writeln!(out, "  {} -->{} {}", node_id(from), lbl(label), node_id(step.as_str()));
            }
            Target::End => {
                uses_end = true;
                let _ = writeln!(out, "  {} -->{} end_((end))", node_id(from), lbl(label));
            }
            Target::Return => {
                uses_ret = true;
                let _ = writeln!(out, "  {} -->{} ret_((return))", node_id(from), lbl(label));
            }
            Target::Call { target, then } => {
                let call_label = match label {
                    Some(l) => format!("{l}: call"),
                    None => "call".into(),
                };
                let _ =
                    writeln!(out, "  {} -.->|\"{}\"| {}", node_id(from), esc(&call_label), node_id(target.as_str()));
                if let Some(t) = then {
                    let _ = writeln!(out, "  {} -->|\"then\"| {}", node_id(from), node_id(t.as_str()));
                }
            }
        }
    };
    for (id, step) in &program.steps {
        let from = id.as_str();
        match &step.kind {
            StepKind::Match(m) => {
                for (k, t) in &m.cases.arms {
                    edge(&mut out, from, t, Some(k));
                }
                if let Some(t) = &m.cases.wildcard {
                    edge(&mut out, from, t, Some("_"));
                }
            }
            StepKind::Classify(c) => {
                for (k, t) in &c.cases.arms {
                    edge(&mut out, from, t, Some(k));
                }
                if let Some(t) = &c.cases.wildcard {
                    edge(&mut out, from, t, Some("_"));
                }
                if let Some(t) = &c.on_low_confidence {
                    edge(&mut out, from, t, Some("low confidence"));
                }
            }
            StepKind::Parallel(p) => {
                for (i, b) in p.branches.iter().enumerate() {
                    edge(&mut out, from, b, Some(&format!("branch {}", i + 1)));
                }
            }
            StepKind::Map(m) => edge(&mut out, from, &m.body, Some(&format!("each ${}", m.binding))),
            _ => {}
        }
        match &step.next {
            Some(t) => edge(&mut out, from, t, None),
            None => {
                if !matches!(step.kind, StepKind::Match(_) | StepKind::Classify(_) | StepKind::End(_)) {
                    edge(&mut out, from, &Target::End, None);
                }
            }
        }
        if let Some(l) = &step.loop_spec
            && let OnLimit::Goto(t) = &l.on_limit
        {
            let _ =
                writeln!(out, "  {} -. \"after {} visits\" .-> {}", node_id(from), l.max_visits, node_id(t.as_str()));
        }
        if let Some(OnLimit::Goto(t)) = &step.on_timeout {
            let _ = writeln!(out, "  {} -. \"timeout\" .-> {}", node_id(from), node_id(t.as_str()));
        }
    }
    let _ = (uses_end, uses_ret);
    out
}
